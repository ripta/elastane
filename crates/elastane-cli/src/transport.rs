use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::Uri;
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde::Serialize;
use tower::Service;

use elastane_core::StarterTemplate;
use elastane_protocol::{ProjectActivationDto, SessionCreateRequest, SessionCreateResponse};

use crate::instance;
use crate::project_config;
use crate::{CliError, CliResult};

pub(crate) const DEFAULT_INSTANCE: &str = "local://default";
const SERVER_POLL_INTERVAL: Duration = Duration::from_millis(50);
const SERVER_LAUNCH_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// Unix socket HTTP connector
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub(crate) struct UnixConnector {
    sock_path: PathBuf,
}

impl Service<Uri> for UnixConnector {
    type Response = hyper_util::rt::TokioIo<tokio::net::UnixStream>;
    type Error = std::io::Error;
    type Future = Pin<Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, _uri: Uri) -> Self::Future {
        let path = self.sock_path.clone();
        Box::pin(async move {
            let stream = tokio::net::UnixStream::connect(path).await?;
            Ok(hyper_util::rt::TokioIo::new(stream))
        })
    }
}

pub(crate) type UnixClient = Client<UnixConnector, Full<Bytes>>;

pub(crate) fn build_unix_client(sock_path: &Path) -> UnixClient {
    Client::builder(TokioExecutor::new()).build(UnixConnector {
        sock_path: sock_path.to_path_buf(),
    })
}

pub(crate) enum Transport {
    Unix { client: UnixClient },
    Remote { client: reqwest::Client, base_url: String, bearer_token: Option<String> },
}

// ---------------------------------------------------------------------------
// Instance resolution
// ---------------------------------------------------------------------------

pub(crate) fn resolve_instance(project_config_path: Option<&Path>) -> CliResult<String> {
    if let Ok(val) = std::env::var("ELASTANE_INSTANCE") {
        if !val.is_empty() {
            return Ok(val);
        }
    }

    if let Some(path) = project_config_path {
        if let Some(inst) = project_config::load_project_defaults(path)? {
            return Ok(inst);
        }
    }

    Ok(DEFAULT_INSTANCE.to_string())
}

#[derive(Debug)]
pub(crate) enum ResolvedInstance {
    Local { db_dir: PathBuf },
    Remote { base_url: String },
}

pub(crate) fn resolve_instance_target(instance_str: &str) -> CliResult<ResolvedInstance> {
    if let Some(slug) = instance_str.strip_prefix("local://") {
        if slug.is_empty() {
            return Err(CliError::Validation {
                reason: format!("empty database slug in instance URI `{instance_str}`"),
            });
        }
        return Ok(ResolvedInstance::Local {
            db_dir: instance::resolve_local_db_dir(slug),
        });
    }

    if instance_str.starts_with("http://") || instance_str.starts_with("https://") {
        let base_url = instance_str.trim_end_matches('/').to_string();
        return Ok(ResolvedInstance::Remote { base_url });
    }

    Err(CliError::Validation {
        reason: format!(
            "unsupported instance URI scheme: `{instance_str}` \
             (expected local://slug, http://host, or https://host)"
        ),
    })
}

// ---------------------------------------------------------------------------
// Database auto-creation
// ---------------------------------------------------------------------------

pub(crate) fn ensure_database_exists(db_dir: &Path) -> CliResult<()> {
    if db_dir.join("_registry.db").exists() {
        return Ok(());
    }

    std::fs::create_dir_all(db_dir).map_err(|e| CliError::Server {
        reason: format!("failed to create database directory `{}`: {e}", db_dir.display()),
    })?;

    let template = StarterTemplate::from_name("personal").expect("personal template exists");
    let hierarchy = template.tier_hierarchy();
    let tier_configs = template.tier_config_map();

    let manager = elastane_engine::DatabaseManager::open_with_registry(db_dir, hierarchy.clone())?;
    if let Some(registry) = manager.registry() {
        if registry.load_hierarchy()?.is_none() {
            registry.store_hierarchy(&hierarchy, &tier_configs)?;
        }
    }

    eprintln!("elastane: created database at {}", db_dir.display());
    Ok(())
}

// ---------------------------------------------------------------------------
// Server detection and auto-launch
// ---------------------------------------------------------------------------

pub(crate) async fn is_server_running(sock_path: &Path) -> bool {
    tokio::net::UnixStream::connect(sock_path).await.is_ok()
}

pub(crate) fn launch_server(db_dir: &Path) -> CliResult<()> {
    let exe = std::env::current_exe().map_err(|e| CliError::Server {
        reason: format!("failed to determine current executable path: {e}"),
    })?;

    let mut cmd = std::process::Command::new(exe);
    cmd.args(["serve", "--socket", "--db-dir"])
        .arg(db_dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());

    // Detach the server process into its own process group so SIGHUP from
    // the MCP client session does not propagate.
    cmd.process_group(0);

    cmd.spawn().map_err(|e| CliError::Server {
        reason: format!("failed to launch server: {e}"),
    })?;

    eprintln!("elastane: launched server for {}", db_dir.display());
    Ok(())
}

pub(crate) async fn wait_for_server(sock_path: &Path) -> CliResult<()> {
    let deadline = tokio::time::Instant::now() + SERVER_LAUNCH_TIMEOUT;
    loop {
        if is_server_running(sock_path).await {
            return Ok(());
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(CliError::Server {
                reason: format!(
                    "server did not start within {}s (socket: {})",
                    SERVER_LAUNCH_TIMEOUT.as_secs(),
                    sock_path.display()
                ),
            });
        }
        tokio::time::sleep(SERVER_POLL_INTERVAL).await;
    }
}

// ---------------------------------------------------------------------------
// HTTP request helpers
// ---------------------------------------------------------------------------

pub(crate) async fn post_json(
    transport: &Transport,
    path: &str,
    body: &impl Serialize,
    session_id: Option<&str>,
) -> Result<Bytes, String> {
    match transport {
        Transport::Unix { client } => {
            let body_bytes = serde_json::to_vec(body).map_err(|e| format!("serialize request: {e}"))?;

            let mut builder = http::Request::builder()
                .method(http::Method::POST)
                .uri(format!("http://localhost{path}"))
                .header(http::header::CONTENT_TYPE, "application/json");

            if let Some(sid) = session_id {
                builder = builder.header("x-elastane-session", sid);
            }

            let request = builder
                .body(Full::new(Bytes::from(body_bytes)))
                .map_err(|e| format!("build request: {e}"))?;

            let response = client.request(request).await.map_err(|e| format!("request failed: {e}"))?;

            let status = response.status();
            let body = response
                .into_body()
                .collect()
                .await
                .map_err(|e| format!("read response body: {e}"))?
                .to_bytes();

            if !status.is_success() {
                let text = String::from_utf8_lossy(&body);
                return Err(format!("server returned {status}: {text}"));
            }

            Ok(body)
        }
        Transport::Remote { client, base_url, bearer_token } => {
            let url = format!("{base_url}{path}");

            let mut request = client
                .post(&url)
                .header(http::header::CONTENT_TYPE, "application/json");

            if let Some(token) = bearer_token {
                request = request.header(http::header::AUTHORIZATION, format!("Bearer {token}"));
            }

            if let Some(sid) = session_id {
                request = request.header("x-elastane-session", sid);
            }

            let response = request
                .json(body)
                .send()
                .await
                .map_err(|e| format!("request failed: {e}"))?;

            let status = response.status();
            let body = response.bytes().await.map_err(|e| format!("read response body: {e}"))?;

            if !status.is_success() {
                let text = String::from_utf8_lossy(&body);
                return Err(format!("server returned {status}: {text}"));
            }

            Ok(body)
        }
    }
}

// ---------------------------------------------------------------------------
// Session lifecycle
// ---------------------------------------------------------------------------

pub(crate) fn resolve_user_identity() -> Option<String> {
    if let Ok(val) = std::env::var("ELASTANE_USER") {
        if !val.is_empty() {
            return Some(val);
        }
    }
    // Fall back to OS username.
    #[cfg(unix)]
    {
        std::env::var("USER").ok().filter(|s| !s.is_empty())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

pub(crate) async fn create_session(transport: &Transport, project_config_path: Option<&Path>) -> CliResult<Option<String>> {
    let (selectors, project_config, identity) = match project_config_path {
        Some(path) if path.exists() => {
            let (sel, cfg) = project_config::load_full_project_config(path)?;
            (sel, cfg, resolve_user_identity())
        }
        _ => {
            (Default::default(), Default::default(), resolve_user_identity())
        }
    };

    // Merge user identity into selectors if present and not already set.
    let mut merged_selectors = selectors;
    if let Some(ref user) = identity {
        merged_selectors
            .entry("user".to_string())
            .or_default()
            .insert(user.clone());
    }

    let request = SessionCreateRequest {
        selectors: merged_selectors,
        project: ProjectActivationDto::from(project_config),
        identity: identity.clone(),
    };

    let response_bytes = post_json(transport, "/session/create", &request, None)
        .await
        .map_err(|msg| CliError::Server {
            reason: format!("failed to create session: {msg}"),
        })?;

    let response: SessionCreateResponse = serde_json::from_slice(&response_bytes).map_err(|e| {
        CliError::Server {
            reason: format!("failed to parse session response: {e}"),
        }
    })?;

    eprintln!(
        "elastane: session {} ({} active layers)",
        response.session_id,
        response.active_layer_ids.len()
    );

    Ok(Some(response.session_id))
}

// ---------------------------------------------------------------------------
// Full transport setup
// ---------------------------------------------------------------------------

/// Resolve the instance, ensure the database exists (for local instances),
/// auto-launch the server if needed, build the transport, and create a session.
///
/// Returns `(Transport, Option<session_id>)`.
pub(crate) async fn connect_transport(
    project_config_path: Option<&Path>,
) -> CliResult<(Transport, Option<String>)> {
    connect_transport_with_instance(project_config_path, None).await
}

/// Like [`connect_transport`], but accepts an explicit instance override that
/// bypasses env-var and config-file resolution.
pub(crate) async fn connect_transport_with_instance(
    project_config_path: Option<&Path>,
    instance_override: Option<&str>,
) -> CliResult<(Transport, Option<String>)> {
    let instance_str = match instance_override {
        Some(inst) => inst.to_string(),
        None => resolve_instance(project_config_path)?,
    };
    let target = resolve_instance_target(&instance_str)?;

    let transport = match target {
        ResolvedInstance::Local { db_dir } => {
            ensure_database_exists(&db_dir)?;
            let sock_path = db_dir.join(".elastane.sock");
            if !is_server_running(&sock_path).await {
                launch_server(&db_dir)?;
                wait_for_server(&sock_path).await?;
            }
            Transport::Unix {
                client: build_unix_client(&sock_path),
            }
        }
        ResolvedInstance::Remote { base_url } => {
            eprintln!("elastane: connecting to remote instance {base_url}");
            let credential = crate::credential::resolve_remote_credential(&base_url);
            let bearer_token = credential.map(|c| match c {
                elastane_core::Credential::BearerToken(t) => t,
            });
            if bearer_token.is_some() {
                eprintln!("elastane: using credential for {base_url}");
            }
            Transport::Remote {
                client: reqwest::Client::new(),
                base_url,
                bearer_token,
            }
        }
    };

    let session_id = create_session(&transport, project_config_path).await?;
    Ok((transport, session_id))
}

/// Destroy an ephemeral session. Errors are silently ignored since this is
/// best-effort cleanup.
pub(crate) async fn destroy_session(transport: &Transport, session_id: &str) {
    let request = elastane_protocol::SessionDestroyRequest {
        session_id: session_id.to_string(),
    };
    let _ = post_json(transport, "/session/destroy", &request, None).await;
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_instance_env_var_takes_precedence() {
        let original = std::env::var("ELASTANE_INSTANCE").ok();
        unsafe { std::env::set_var("ELASTANE_INSTANCE", "local://from-env") };
        let result = resolve_instance(None).unwrap();
        assert_eq!(result, "local://from-env");
        match original {
            Some(val) => unsafe { std::env::set_var("ELASTANE_INSTANCE", val) },
            None => unsafe { std::env::remove_var("ELASTANE_INSTANCE") },
        }
    }

    #[test]
    fn resolve_instance_falls_back_to_default() {
        let original = std::env::var("ELASTANE_INSTANCE").ok();
        unsafe { std::env::remove_var("ELASTANE_INSTANCE") };
        let result = resolve_instance(None).unwrap();
        assert_eq!(result, "local://default");
        if let Some(val) = original {
            unsafe { std::env::set_var("ELASTANE_INSTANCE", val) };
        }
    }

    #[test]
    fn resolve_instance_reads_project_config() {
        let original = std::env::var("ELASTANE_INSTANCE").ok();
        unsafe { std::env::remove_var("ELASTANE_INSTANCE") };

        let dir = tempfile::tempdir().unwrap();
        let config_path = dir.path().join(".elastane.toml");
        std::fs::write(
            &config_path,
            r#"
[defaults]
instance = "local://from-config"
"#,
        )
        .unwrap();

        let result = resolve_instance(Some(&config_path)).unwrap();
        assert_eq!(result, "local://from-config");

        if let Some(val) = original {
            unsafe { std::env::set_var("ELASTANE_INSTANCE", val) };
        }
    }

    #[test]
    fn resolve_instance_target_parses_local_uri() {
        let result = resolve_instance_target("local://my-db").unwrap();
        match result {
            ResolvedInstance::Local { db_dir } => {
                assert!(db_dir.ends_with("elastane/dbs/my-db"));
            }
            _ => panic!("expected Local variant"),
        }
    }

    #[test]
    fn resolve_instance_target_parses_http_url() {
        let result = resolve_instance_target("http://localhost:9090").unwrap();
        match result {
            ResolvedInstance::Remote { base_url } => {
                assert_eq!(base_url, "http://localhost:9090");
            }
            _ => panic!("expected Remote variant"),
        }
    }

    #[test]
    fn resolve_instance_target_parses_https_url() {
        let result = resolve_instance_target("https://elastane.corp.example.com").unwrap();
        match result {
            ResolvedInstance::Remote { base_url } => {
                assert_eq!(base_url, "https://elastane.corp.example.com");
            }
            _ => panic!("expected Remote variant"),
        }
    }

    #[test]
    fn resolve_instance_target_strips_trailing_slash() {
        let result = resolve_instance_target("https://elastane.corp.example.com/").unwrap();
        match result {
            ResolvedInstance::Remote { base_url } => {
                assert_eq!(base_url, "https://elastane.corp.example.com");
            }
            _ => panic!("expected Remote variant"),
        }
    }

    #[test]
    fn resolve_instance_target_rejects_empty_slug() {
        let err = resolve_instance_target("local://").unwrap_err();
        assert!(err.to_string().contains("empty database slug"));
    }

    #[test]
    fn resolve_instance_target_rejects_unknown_scheme() {
        let err = resolve_instance_target("ftp://example.com").unwrap_err();
        assert!(err.to_string().contains("unsupported instance URI scheme"));
    }
}

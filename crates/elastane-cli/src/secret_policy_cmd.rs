//! `elastane secret-policy` get and set.
//!
//! A remote set writes the registry and updates the running server in the same request. The CLI
//! says so only when the response carries `applied_live`, and prints the restart note against an
//! older server that omits it. A local set runs only when no server holds the directory's advisory
//! lock, so the next `serve` start on that directory applies it.

use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};

use elastane_protocol::{AdminSecretPolicyGetResponse, AdminSecretPolicySetRequest, AdminSecretPolicySetResponse};
use elastane_secret_scanner::{DEFAULT_CONTEXT_CHARS, SecretScanPolicy};

use crate::transport::{AdminTarget, Transport, connect_admin_transport, open_existing, post_json};
use crate::{CliError, CliResult};

// ---------------------------------------------------------------------------
// Subcommand definitions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, ValueEnum, PartialEq, Eq)]
pub(crate) enum InfoFormat {
    #[default]
    Text,
    Json,
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
pub(crate) enum PolicyArg {
    Reject,
    Redact,
    Flag,
}

impl From<PolicyArg> for SecretScanPolicy {
    fn from(v: PolicyArg) -> Self {
        match v {
            PolicyArg::Reject => SecretScanPolicy::Reject,
            PolicyArg::Redact => SecretScanPolicy::Redact,
            PolicyArg::Flag => SecretScanPolicy::Flag,
        }
    }
}

#[derive(Debug, Subcommand)]
pub(crate) enum SecretPolicyAction {
    /// Show the current per-instance secret-scan policy.
    Get {
        /// Database directory path (local escape hatch; conflicts with --instance).
        #[arg(long, conflicts_with = "instance")]
        db_dir: Option<PathBuf>,

        /// Path to .elastane.toml for instance resolution.
        #[arg(short, long)]
        project: Option<PathBuf>,

        /// Instance URI override (e.g. local://slug, https://host:port).
        #[arg(short, long)]
        instance: Option<String>,

        /// Output format.
        #[arg(long, value_enum, default_value_t = InfoFormat::Text)]
        format: InfoFormat,
    },

    /// Update one or more fields of the per-instance secret-scan policy. At
    /// least one of `--policy`, `--scan-on-sync`, `--context-chars` is
    /// required. Unset fields are preserved.
    Set {
        /// Database directory path (local escape hatch; conflicts with --instance).
        #[arg(long, conflicts_with = "instance")]
        db_dir: Option<PathBuf>,

        /// Path to .elastane.toml for instance resolution.
        #[arg(short, long)]
        project: Option<PathBuf>,

        /// Instance URI override.
        #[arg(short, long)]
        instance: Option<String>,

        /// Action policy on a hit: `reject` (safe default), `redact`, or `flag`.
        #[arg(long, value_enum)]
        policy: Option<PolicyArg>,

        /// Toggle the per-instance opt-in for scanning on `/sync/import-subgraph`.
        #[arg(long)]
        scan_on_sync: Option<bool>,

        /// Characters of surrounding text shown in the elided context window
        /// on a rejection. Must be greater than 0.
        #[arg(long)]
        context_chars: Option<usize>,
    },
}

// ---------------------------------------------------------------------------
// Set disposition
// ---------------------------------------------------------------------------

/// What a completed set tells the operator about when the change takes effect.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SetApplied {
    /// The server that answered also updated the settings it enforces.
    Live,
    /// The server predates live reload, so it keeps enforcing its startup values.
    RestartRequired,
    /// Local write against a stopped server. The directory is named because no server is running.
    NextStart(PathBuf),
}

impl SetApplied {
    fn from_response(response: &AdminSecretPolicySetResponse) -> Self {
        if response.applied_live {
            Self::Live
        } else {
            Self::RestartRequired
        }
    }

    fn note(&self) -> String {
        match self {
            Self::Live => {
                "Note: the running `elastane serve` applied this change immediately; no restart needed.".to_string()
            }
            Self::RestartRequired => "Note: a running `elastane serve` caches these values at startup. \
         Restart the server for the change to take effect."
                .to_string(),
            Self::NextStart(dir) => format!(
                "Note: `elastane serve` reads these values at startup; the next server start on `{}` applies them.",
                dir.display()
            ),
        }
    }
}

// ---------------------------------------------------------------------------
// Entry points
// ---------------------------------------------------------------------------

pub(crate) fn run_secret_policy(action: SecretPolicyAction) -> CliResult<()> {
    let runtime = tokio::runtime::Runtime::new().map_err(|e| CliError::Server {
        reason: format!("failed to create tokio runtime: {e}"),
    })?;
    runtime.block_on(run_secret_policy_async(action))
}

async fn run_secret_policy_async(action: SecretPolicyAction) -> CliResult<()> {
    match action {
        SecretPolicyAction::Get {
            db_dir,
            project,
            instance,
            format,
        } => {
            if let Some(dir) = db_dir {
                return cmd_get_local(&dir, format);
            }
            match connect_admin_transport(project.as_deref(), instance.as_deref()).await? {
                AdminTarget::Local { db_dir } => cmd_get_local(&db_dir, format),
                AdminTarget::Remote(transport) => cmd_get_remote(&transport, format).await,
            }
        }
        SecretPolicyAction::Set {
            db_dir,
            project,
            instance,
            policy,
            scan_on_sync,
            context_chars,
        } => {
            if policy.is_none() && scan_on_sync.is_none() && context_chars.is_none() {
                return Err(CliError::Validation {
                    reason: "set requires at least one of --policy, --scan-on-sync, --context-chars".to_string(),
                });
            }
            if let Some(c) = context_chars
                && c == 0
            {
                return Err(CliError::Validation {
                    reason: "--context-chars must be greater than 0".to_string(),
                });
            }
            let policy = policy.map(SecretScanPolicy::from);
            if let Some(dir) = db_dir {
                return cmd_set_local(&dir, policy, scan_on_sync, context_chars).map(|_| ());
            }
            match connect_admin_transport(project.as_deref(), instance.as_deref()).await? {
                AdminTarget::Local { db_dir } => {
                    cmd_set_local(&db_dir, policy, scan_on_sync, context_chars).map(|_| ())
                }
                AdminTarget::Remote(transport) => cmd_set_remote(&transport, policy, scan_on_sync, context_chars)
                    .await
                    .map(|_| ()),
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Local handlers (direct DB access)
// ---------------------------------------------------------------------------

fn cmd_get_local(db_dir: &Path, format: InfoFormat) -> CliResult<()> {
    let manager = open_existing(db_dir)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;
    let policy = registry.load_secret_scan_policy().map_err(CliError::Core)?;
    let scan_on_sync = registry.load_sync_scan_enabled().map_err(CliError::Core)?;
    let context_chars = registry.load_secret_scan_context_chars().map_err(CliError::Core)?;
    print_get(policy.as_str(), scan_on_sync, context_chars, format);
    Ok(())
}

fn cmd_set_local(
    db_dir: &Path,
    policy: Option<SecretScanPolicy>,
    scan_on_sync: Option<bool>,
    context_chars: Option<usize>,
) -> CliResult<SetApplied> {
    let manager = open_existing(db_dir)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let current = crate::secret_scan::SecretScanSettings::load(registry).map_err(CliError::Core)?;
    registry
        .store_secret_scan_config(
            policy.unwrap_or(current.policy),
            context_chars.unwrap_or(current.context_chars),
            scan_on_sync.unwrap_or(current.scan_on_sync),
        )
        .map_err(CliError::Core)?;

    let effective = crate::secret_scan::SecretScanSettings::load(registry).map_err(CliError::Core)?;
    let applied = SetApplied::NextStart(db_dir.to_path_buf());
    print_set(
        effective.policy.as_str(),
        effective.scan_on_sync,
        effective.context_chars,
        &applied,
    );
    Ok(applied)
}

// ---------------------------------------------------------------------------
// Remote handlers (admin API over HTTP)
// ---------------------------------------------------------------------------

async fn cmd_get_remote(transport: &Transport, format: InfoFormat) -> CliResult<()> {
    let body = post_json(transport, "/admin/secret-policy/get", &serde_json::json!({}), None)
        .await
        .map_err(|reason| CliError::Server { reason })?;
    let response: AdminSecretPolicyGetResponse = serde_json::from_slice(&body).map_err(|e| CliError::Server {
        reason: format!("failed to parse admin secret-policy-get response: {e}"),
    })?;
    print_get(&response.policy, response.scan_on_sync, response.context_chars, format);
    Ok(())
}

async fn cmd_set_remote(
    transport: &Transport,
    policy: Option<SecretScanPolicy>,
    scan_on_sync: Option<bool>,
    context_chars: Option<usize>,
) -> CliResult<SetApplied> {
    let request = AdminSecretPolicySetRequest {
        policy: policy.map(|p| p.as_str().to_owned()),
        scan_on_sync,
        context_chars,
    };
    let body = post_json(transport, "/admin/secret-policy/set", &request, None)
        .await
        .map_err(|reason| CliError::Server { reason })?;
    let response: AdminSecretPolicySetResponse = serde_json::from_slice(&body).map_err(|e| CliError::Server {
        reason: format!("failed to parse admin secret-policy-set response: {e}"),
    })?;
    let applied = SetApplied::from_response(&response);
    print_set(
        &response.policy,
        response.scan_on_sync,
        response.context_chars,
        &applied,
    );
    Ok(applied)
}

// ---------------------------------------------------------------------------
// Output helpers
// ---------------------------------------------------------------------------

fn print_get(policy: &str, scan_on_sync: bool, context_chars: usize, format: InfoFormat) {
    match format {
        InfoFormat::Json => {
            let value = serde_json::json!({
                "policy": policy,
                "scan_on_sync": scan_on_sync,
                "context_chars": context_chars,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&value).expect("JSON serializes infallibly")
            );
        }
        InfoFormat::Text => {
            println!("Policy:        {policy}");
            println!("Scan on sync:  {scan_on_sync}");
            print!("Context chars: {context_chars}");
            if context_chars == DEFAULT_CONTEXT_CHARS {
                println!(" (default)");
            } else {
                println!();
            }
        }
    }
}

fn print_set(policy: &str, scan_on_sync: bool, context_chars: usize, applied: &SetApplied) {
    eprintln!("Updated secret-scan policy:");
    eprintln!("  policy:        {policy}");
    eprintln!("  scan_on_sync:  {scan_on_sync}");
    eprintln!("  context_chars: {context_chars}");
    eprintln!();
    eprintln!("{}", applied.note());
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::serve;
    use crate::serve::test_support::spawn_server_with_setup;
    use crate::transport::BOOTSTRAP_TOKEN_ENV;
    use crate::transport::test_support::TRANSPORT_ENV_LOCK;
    use elastane_core::PrincipalType;
    use elastane_engine::DatabaseManager;

    /// RAII helper: holds the global transport env lock and restores
    /// `ELASTANE_API_KEY` / `ELASTANE_BOOTSTRAP_TOKEN` on drop.
    struct EnvOverride {
        _lock: std::sync::MutexGuard<'static, ()>,
        prior: Vec<(&'static str, Option<String>)>,
    }

    impl EnvOverride {
        fn new() -> Self {
            let lock = TRANSPORT_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let keys = ["ELASTANE_API_KEY", BOOTSTRAP_TOKEN_ENV];
            let prior = keys
                .into_iter()
                .map(|k| {
                    let v = std::env::var(k).ok();
                    unsafe { std::env::remove_var(k) };
                    (k, v)
                })
                .collect();
            Self { _lock: lock, prior }
        }

        fn set(self, key: &'static str, value: &str) -> Self {
            unsafe { std::env::set_var(key, value) };
            self
        }
    }

    impl Drop for EnvOverride {
        fn drop(&mut self) {
            for (k, v) in self.prior.drain(..) {
                match v {
                    Some(val) => unsafe { std::env::set_var(k, val) },
                    None => unsafe { std::env::remove_var(k) },
                }
            }
        }
    }

    fn seed_db(dir: &Path) {
        crate::transport::ensure_database_exists(dir).unwrap();
    }

    fn seed_admin_token_in(dir: &Path, identity: &str) -> String {
        let hierarchy = serve::load_locked_hierarchy(dir).unwrap();
        let manager = DatabaseManager::open_with_registry(dir, hierarchy).unwrap();
        let registry = manager.registry().expect("registry");
        let raw = elastane_core::generate_token();
        let hash = elastane_core::hash_token(&raw);
        registry
            .store_token(&hash, &format!("admin-{identity}"), identity, PrincipalType::Admin)
            .unwrap();
        raw
    }

    fn build_remote_transport(base_url: String, bearer_token: Option<String>) -> Transport {
        Transport::remote_static(base_url, bearer_token)
    }

    #[test]
    fn local_get_reports_defaults_when_unset() {
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());
        // Should not error and should print the registry defaults.
        cmd_get_local(dir.path(), InfoFormat::Text).unwrap();
        cmd_get_local(dir.path(), InfoFormat::Json).unwrap();
    }

    const RESTART_NOTE: &str = "Note: a running `elastane serve` caches these values at startup. \
         Restart the server for the change to take effect.";

    fn set_response_from_json(json: &str) -> AdminSecretPolicySetResponse {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn live_note_says_no_restart_needed() {
        let response = set_response_from_json(
            r#"{"policy":"reject","scan_on_sync":false,"context_chars":20,"applied_live":true}"#,
        );
        let applied = SetApplied::from_response(&response);
        assert_eq!(applied, SetApplied::Live);
        let note = applied.note();
        assert!(note.contains("no restart needed"), "{note}");
        assert!(!note.contains("Restart the server"), "{note}");
    }

    #[test]
    fn response_without_applied_live_keeps_the_restart_note() {
        let response = set_response_from_json(r#"{"policy":"reject","scan_on_sync":false,"context_chars":20}"#);
        let applied = SetApplied::from_response(&response);
        assert_eq!(applied, SetApplied::RestartRequired);
        assert_eq!(applied.note(), RESTART_NOTE);
    }

    #[test]
    fn next_start_note_names_the_directory_and_claims_no_running_server() {
        let note = SetApplied::NextStart(PathBuf::from("/data/instance-a")).note();
        assert!(note.contains("/data/instance-a"), "{note}");
        assert!(note.contains("next server start"), "{note}");
        assert!(!note.contains("running"), "{note}");
    }

    #[test]
    fn local_set_reports_next_start_on_the_opened_directory() {
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        let applied = cmd_set_local(dir.path(), Some(SecretScanPolicy::Flag), None, None).unwrap();
        assert_eq!(applied, SetApplied::NextStart(dir.path().to_path_buf()));
        assert!(applied.note().contains(&dir.path().display().to_string()));
    }

    #[test]
    fn local_set_persists_each_field() {
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        cmd_set_local(dir.path(), Some(SecretScanPolicy::Redact), Some(true), Some(40)).unwrap();

        let hierarchy = serve::load_locked_hierarchy(dir.path()).unwrap();
        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy).unwrap();
        let registry = manager.registry().unwrap();
        assert_eq!(registry.load_secret_scan_policy().unwrap(), SecretScanPolicy::Redact);
        assert!(registry.load_sync_scan_enabled().unwrap());
        assert_eq!(registry.load_secret_scan_context_chars().unwrap(), 40);
    }

    #[test]
    fn local_set_partial_preserves_other_fields() {
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        // Seed a full config first.
        cmd_set_local(dir.path(), Some(SecretScanPolicy::Flag), Some(true), Some(30)).unwrap();
        // Update only context_chars; the other two should be preserved.
        cmd_set_local(dir.path(), None, None, Some(15)).unwrap();

        let hierarchy = serve::load_locked_hierarchy(dir.path()).unwrap();
        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy).unwrap();
        let registry = manager.registry().unwrap();
        assert_eq!(registry.load_secret_scan_policy().unwrap(), SecretScanPolicy::Flag);
        assert!(registry.load_sync_scan_enabled().unwrap());
        assert_eq!(registry.load_secret_scan_context_chars().unwrap(), 15);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn remote_round_trip_get_set() {
        let _env = EnvOverride::new();
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});
        let transport = build_remote_transport(server.base_url.clone(), Some(bearer));

        // Default state: reject, scan_on_sync=false, default context.
        let body = post_json(&transport, "/admin/secret-policy/get", &serde_json::json!({}), None)
            .await
            .unwrap();
        let initial: AdminSecretPolicyGetResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(initial.policy, "reject");
        assert!(!initial.scan_on_sync);

        // Update everything and confirm via a follow-up GET.
        let applied = cmd_set_remote(&transport, Some(SecretScanPolicy::Redact), Some(true), Some(50))
            .await
            .unwrap();
        assert_eq!(applied, SetApplied::Live);

        let body = post_json(&transport, "/admin/secret-policy/get", &serde_json::json!({}), None)
            .await
            .unwrap();
        let after: AdminSecretPolicyGetResponse = serde_json::from_slice(&body).unwrap();
        assert_eq!(after.policy, "redact");
        assert!(after.scan_on_sync);
        assert_eq!(after.context_chars, 50);

        // Exercise the print path.
        cmd_get_remote(&transport, InfoFormat::Text).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn remote_set_rejects_empty_request() {
        let _env = EnvOverride::new();
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});
        let transport = build_remote_transport(server.base_url.clone(), Some(bearer));

        let body = post_json(
            &transport,
            "/admin/secret-policy/set",
            &AdminSecretPolicySetRequest::default(),
            None,
        )
        .await;
        let err = body.unwrap_err();
        assert!(err.contains("400"), "expected 400 on empty set, got: {err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn remote_set_rejects_bad_policy_string() {
        let _env = EnvOverride::new();
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});
        let transport = build_remote_transport(server.base_url.clone(), Some(bearer));

        let bad = AdminSecretPolicySetRequest {
            policy: Some("delete".to_string()),
            scan_on_sync: None,
            context_chars: None,
        };
        let err = post_json(&transport, "/admin/secret-policy/set", &bad, None)
            .await
            .unwrap_err();
        assert!(err.contains("400"), "expected 400 on bad policy, got: {err}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn remote_set_rejects_bootstrap_token() {
        let _env = EnvOverride::new().set(BOOTSTRAP_TOKEN_ENV, "boot-secret");
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});
        let target = connect_admin_transport(None, Some(&server.base_url)).await.unwrap();
        let transport = match target {
            AdminTarget::Remote(t) => t,
            AdminTarget::Local { .. } => panic!("expected remote target"),
        };

        let err = cmd_set_remote(&transport, Some(SecretScanPolicy::Redact), None, None)
            .await
            .unwrap_err();
        let CliError::Server { reason } = &err else {
            panic!("expected CliError::Server, got {err:?}");
        };
        assert!(
            reason.contains("401"),
            "expected 401 when bootstrap token used outside token-create, got: {reason}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn remote_set_fails_without_credential() {
        let _env = EnvOverride::new();
        let dir = tempfile::tempdir().unwrap();
        seed_db(dir.path());

        let _ = seed_admin_token_in(dir.path(), "someone-else");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});
        let target = connect_admin_transport(None, Some(&server.base_url)).await.unwrap();
        let transport = match target {
            AdminTarget::Remote(t) => t,
            AdminTarget::Local { .. } => panic!("expected remote target"),
        };

        let err = cmd_set_remote(&transport, Some(SecretScanPolicy::Redact), None, None)
            .await
            .unwrap_err();
        let CliError::Server { reason } = &err else {
            panic!("expected CliError::Server, got {err:?}");
        };
        assert!(
            reason.contains("401"),
            "expected 401 when no credential present, got: {reason}"
        );
    }
}

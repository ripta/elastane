//! End-to-end test harness for the elastane CLI.
//!
//! Each test stands up a hermetic project under a tempdir-backed `HOME`,
//! invokes the real `elastane` binary via [`assert_cmd`], and asserts on
//! observable CLI output and filesystem state. Subsystem-internal semantics
//! (numeric scores, rank order, fusion weights, extraction-content shape)
//! are out of scope per the e2e scope guard.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{Read as _, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as StdCommand, ExitStatus, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use elastane_core::{LayerId, StarterTemplate};
use elastane_engine::DatabaseManager;
use insta::Settings;

/// Project slug used by the harness. Stable across all e2e tests so snapshots
/// can hard-code it; uniqueness is provided by the per-test tempdir's `HOME`.
pub const PROJECT_SLUG: &str = "e2e";

/// Cargo package name of the elastane CLI.
pub const CLI_BIN_PKG: &str = "elastane-cli";

/// Name of the binary the CLI package produces.
pub const CLI_BIN_NAME: &str = "elastane";

/// Returns the suite's prebuilt private executable, or builds the CLI once per test process.
///
/// The Makefile sets `ELASTANE_E2E_BIN` to a copy outside cargo's link destination. Parallel test
/// processes must not rebuild that executable while another process tries to launch it. Direct
/// callers without a prebuilt executable use the shared cargo output through `escargot`.
fn cli_binary_path() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        if let Some(path) = std::env::var_os("ELASTANE_E2E_BIN") {
            let path = PathBuf::from(path);
            assert!(path.is_file(), "ELASTANE_E2E_BIN is not a file: {}", path.display());
            return path;
        }
        escargot::CargoBuild::new()
            .package(CLI_BIN_PKG)
            .bin(CLI_BIN_NAME)
            .features("test-fakes")
            .run()
            .expect("build elastane-cli with test-fakes")
            .path()
            .to_path_buf()
    })
    .as_path()
}

/// A bootstrapped elastane project rooted at a tempdir.
///
/// Holds the resolved `HOME` and database directory paths. Drop the owning
/// [`tempfile::TempDir`] last; the [`DatabaseManager`] used during bootstrap
/// is dropped before [`Self`] returns, so its advisory lock is released
/// before any child process runs.
pub struct Project {
    home: PathBuf,
    db_dir: PathBuf,
    slug: String,
}

impl Project {
    /// Create a project under `tempdir`, pre-populating
    /// `<tempdir>/home/.local/share/elastane/dbs/<slug>/` with the `personal`
    /// starter template's tier hierarchy. The `DatabaseManager` is dropped
    /// before this returns so its advisory lock is released.
    pub fn bootstrap(tempdir: &Path) -> Self {
        Self::bootstrap_with_slug(tempdir, PROJECT_SLUG)
    }

    /// Like [`Self::bootstrap`] but with a caller-supplied slug. Use only
    /// when a journey needs two distinct projects under the same tempdir
    /// (e.g. the sync journey).
    pub fn bootstrap_with_slug(tempdir: &Path, slug: &str) -> Self {
        let home = tempdir.join("home");
        let db_dir = home.join(".local/share/elastane/dbs").join(slug);
        fs::create_dir_all(&db_dir).expect("create db_dir");

        let template = StarterTemplate::from_name("personal").expect("personal template exists");
        let hierarchy = template.tier_hierarchy();
        let tier_configs = template.tier_config_map();

        let mut manager =
            DatabaseManager::open_with_registry(&db_dir, hierarchy.clone()).expect("bootstrap project database");
        if let Some(registry) = manager.registry() {
            registry
                .store_hierarchy(&hierarchy, &tier_configs)
                .expect("store tier hierarchy");
        }

        // Register a default writable layer in the least-authoritative ("user")
        // tier with a `user=e2e` selector so a session created without project
        // config picks it up as the writable layer. Without this, every
        // server-backed write fails with "no writable layer in session".
        let user_tier = hierarchy
            .tiers()
            .last()
            .expect("personal hierarchy has at least one tier")
            .clone();
        let user_layer_id = LayerId::new(format!("{slug}-user")).expect("valid layer id");
        let mut selectors = BTreeMap::new();
        selectors.insert("user".to_owned(), "e2e".to_owned());
        manager
            .create_layer(&user_layer_id, "e2e user layer", &user_tier, None, &selectors)
            .expect("create default user layer");
        drop(manager);

        Self {
            home,
            db_dir,
            slug: slug.to_owned(),
        }
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn db_dir(&self) -> &Path {
        &self.db_dir
    }

    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// Pre-configured `assert_cmd::Command` pointing at the elastane binary
    /// with `HOME` set to this project's tempdir-backed home and any
    /// dev-environment instance/credential env vars cleared. `ELASTANE_USER`
    /// is pinned to `"e2e"` so session creation activates the default user
    /// layer registered by [`Self::bootstrap_with_slug`].
    pub fn cmd(&self) -> Command {
        let mut cmd = Command::new(cli_binary_path());
        cmd.env("HOME", &self.home);
        cmd.env("ELASTANE_USER", "e2e");
        cmd.env_remove("ELASTANE_INSTANCE");
        cmd.env_remove("ELASTANE_API_KEY");
        cmd.env_remove("XDG_CACHE_HOME");
        cmd
    }
}

/// Creates a tempdir suitable for [`Project::bootstrap`].
///
/// Picks `/tmp` when writable (macOS default `$TMPDIR` lives under
/// `/var/folders/...` which exceeds the 104-byte sun_path limit on Unix
/// sockets bound at `<db_dir>/.elastane.sock`). Falls back to the system
/// tempdir when `/tmp` is not writable.
pub fn tempdir() -> tempfile::TempDir {
    let short = Path::new("/tmp");
    if short.exists()
        && let Ok(td) = tempfile::Builder::new().prefix("elastane-e2e-").tempdir_in(short)
    {
        return td;
    }
    tempfile::Builder::new()
        .prefix("elastane-e2e-")
        .tempdir()
        .expect("create tempdir")
}

/// `insta::Settings` pre-loaded with the canonical e2e redaction set.
///
/// Each call returns a fresh settings clone; tests can chain
/// `.add_filter(...)` for per-journey additions before binding the settings
/// with `.bind(|| { ... })`. Path filters are keyed off the project's actual
/// `home`/`db_dir` so snapshots are stable across machines.
pub fn redact_e2e(project: &Project) -> Settings {
    let mut settings = Settings::clone_current();

    let home = project.home().display().to_string();
    let db_dir = project.db_dir().display().to_string();

    settings.add_filter(&regex_escape(&db_dir), "[DB_DIR]");
    settings.add_filter(&regex_escape(&home), "[HOME]");

    // ISO-8601 timestamps with optional fractional seconds and timezone offset.
    settings.add_filter(
        r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?",
        "[TIMESTAMP]",
    );

    // RFC-4122 UUIDs.
    settings.add_filter(
        r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
        "[UUID]",
    );

    settings
}

fn regex_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Initializes a fixture git repository at `path` with deterministic author
/// and committer identity, pinned `--initial-branch=main`, and no GPG
/// signing. Use [`commit_file`] to add commits.
pub fn git_repo(path: &Path) {
    fs::create_dir_all(path).expect("create git repo dir");
    run_git(path, ["init", "--initial-branch=main", "--quiet"]);
    run_git(path, ["config", "commit.gpgsign", "false"]);
    run_git(path, ["config", "tag.gpgsign", "false"]);
}

/// Writes `contents` to `<repo>/<name>`, stages it, and creates a commit
/// with `message`. Pins author/committer identity and timestamps via the
/// `GIT_AUTHOR_*` / `GIT_COMMITTER_*` env vars so user-global config and
/// system-clock drift cannot destabilize fixtures.
pub fn commit_file(repo: &Path, name: &str, contents: &str, message: &str) {
    let target = repo.join(name);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).expect("create commit-file parent dir");
    }
    fs::write(&target, contents).expect("write commit-file contents");

    run_git(repo, ["add", name]);
    run_git_with_identity(repo, ["commit", "--quiet", "-m", message]);
}

fn run_git<I, S>(repo: &Path, args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(repo)
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git failed in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&output.stderr),
    );
}

fn run_git_with_identity<I, S>(repo: &Path, args: I)
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = StdCommand::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Elastane Test")
        .env("GIT_AUTHOR_EMAIL", "test@elastane.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00+00:00")
        .env("GIT_COMMITTER_NAME", "Elastane Test")
        .env("GIT_COMMITTER_EMAIL", "test@elastane.invalid")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00+00:00")
        .output()
        .expect("spawn git");
    assert!(
        output.status.success(),
        "git failed in {}: {}",
        repo.display(),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// Writes a small directory tree under `root` from the given
/// `(relative_path, contents)` pairs, creating parent directories as needed.
/// Used as a fixture for `ingest docs`.
pub fn doc_tree(root: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(root).expect("create doc-tree root");
    for (rel, contents) in files {
        let target = root.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create doc-tree parent dir");
        }
        let mut handle = fs::File::create(&target).expect("create doc-tree file");
        handle.write_all(contents.as_bytes()).expect("write doc-tree contents");
    }
}

/// A running `elastane serve --socket` child for journeys that drive the
/// server lifecycle directly (currently only journey #8, which asserts on
/// SIGTERM-triggered graceful shutdown).
///
/// Other journeys talk to the server via `--instance local://<slug>`, which
/// auto-launches a server process via the production `transport::launch_server`
/// path; those tests use [`shutdown_auto_launched`] for cleanup instead of
/// owning a [`ServeChild`] directly.
pub struct ServeChild {
    child: Child,
    sock_path: PathBuf,
    stderr_collector: std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    stderr_thread: Option<thread::JoinHandle<()>>,
}

impl ServeChild {
    /// Spawns `elastane serve --db-dir <project.db_dir()> --socket --insecure`
    /// with the project's `HOME` and a piped stderr drained by a background
    /// thread (the kernel pipe would otherwise block the child once full).
    pub fn spawn(project: &Project) -> Self {
        let mut cmd = StdCommand::new(cli_binary_path());
        cmd.env("HOME", project.home());
        cmd.env_remove("ELASTANE_INSTANCE");
        cmd.env_remove("ELASTANE_API_KEY");
        cmd.env_remove("XDG_CACHE_HOME");
        cmd.args(["serve", "--db-dir"])
            .arg(project.db_dir())
            .args(["--socket", "--insecure"]);
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());

        let mut child = cmd.spawn().expect("spawn elastane serve");
        let sock_path = project.db_dir().join(".elastane.sock");

        let stderr_collector = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
        let stderr_thread = child.stderr.take().map(|mut stderr| {
            let collector = std::sync::Arc::clone(&stderr_collector);
            thread::spawn(move || {
                let mut buf = [0u8; 4096];
                loop {
                    match stderr.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if let Ok(mut g) = collector.lock() {
                                g.extend_from_slice(&buf[..n]);
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
        });

        Self {
            child,
            sock_path,
            stderr_collector,
            stderr_thread,
        }
    }

    pub fn sock_path(&self) -> &Path {
        &self.sock_path
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Polls the Unix socket via blocking `connect` every 25 ms up to
    /// `timeout` (default 5 s). Returns `Ok(())` on first successful connect.
    pub fn wait_until_ready(&self) -> std::io::Result<()> {
        self.wait_until_ready_with_timeout(Duration::from_secs(5))
    }

    pub fn wait_until_ready_with_timeout(&self, timeout: Duration) -> std::io::Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if self.sock_path.exists()
                && let Ok(stream) = UnixStream::connect(&self.sock_path)
            {
                drop(stream);
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    format!("serve did not become ready at {}", self.sock_path.display()),
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    /// Sends `SIGTERM` to the child via `libc::kill`. No `nix` dep needed.
    pub fn send_sigterm(&self) -> std::io::Result<()> {
        let rc = unsafe { libc::kill(self.child.id() as i32, libc::SIGTERM) };
        if rc != 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Polls `try_wait` until the child exits or `timeout` elapses. On exit,
    /// joins the stderr drain thread so [`Self::stderr_buffer`] reflects the
    /// final state, and returns the exit status.
    pub fn wait_with_timeout(&mut self, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return None;
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Err(_) => return None,
            }
        };
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
        status
    }

    /// Returns a snapshot of the captured stderr bytes. Safe to call any
    /// time; the drain thread runs concurrently with the child.
    pub fn stderr_buffer(&self) -> Vec<u8> {
        self.stderr_collector.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl Drop for ServeChild {
    fn drop(&mut self) {
        // Best-effort: SIGTERM, brief wait, SIGKILL on timeout.
        let _ = self.send_sigterm();
        if self.wait_with_timeout(Duration::from_secs(1)).is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Pre-configured `assert_cmd::Command` invoking `elastane init` with
/// `--project-dir <project_dir> --json` and stdin pre-filled to accept the
/// two interactive prompts (slug, instance) at their defaults.
///
/// `home` and `project_dir` must already exist. This helper does NOT call
/// [`Project::bootstrap`]: journey #1 exists to verify that `init` itself
/// creates the project database, so it must run against an empty `HOME`.
pub fn init_cmd(home: &Path, project_dir: &Path) -> Command {
    let mut cmd = Command::new(cli_binary_path());
    cmd.env("HOME", home);
    cmd.env_remove("ELASTANE_INSTANCE");
    cmd.env_remove("ELASTANE_API_KEY");
    cmd.env_remove("XDG_CACHE_HOME");
    cmd.args(["init", "--project-dir"]).arg(project_dir).arg("--json");
    cmd.write_stdin("\n\n");
    cmd
}

/// `insta::Settings` pre-loaded with the canonical e2e redaction set tuned
/// for journey #1, where no [`Project`] exists yet (journey #1 verifies
/// `init` itself creates the project database). The `home` and
/// `project_dir` paths are filtered to stable placeholders.
pub fn redact_e2e_init(home: &Path, project_dir: &Path) -> Settings {
    let mut settings = Settings::clone_current();
    settings.add_filter(&regex_escape(&project_dir.display().to_string()), "[PROJECT_DIR]");
    settings.add_filter(&regex_escape(&home.display().to_string()), "[HOME]");
    settings.add_filter(
        r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?",
        "[TIMESTAMP]",
    );
    settings.add_filter(
        r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
        "[UUID]",
    );
    settings
}

/// Sends `SIGTERM` to any `elastane serve` child that the production
/// `transport::launch_server` path may have spawned for a project, identified
/// by matching `serve --socket --db-dir <project.db_dir>` in the process
/// command line. Best-effort: failures are logged to stderr but never panic.
///
/// Tests that connect via `--instance local://<slug>` should call this before
/// the tempdir backing the project goes out of scope so the auto-launched
/// server (which detaches its process group) does not survive the test.
pub fn shutdown_auto_launched(project: &Project) {
    let needle = format!("--db-dir {}", project.db_dir().display());
    let output = StdCommand::new("pgrep").args(["-f", &needle]).output();
    let pids: Vec<i32> = match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse::<i32>().ok())
            .collect(),
        _ => return,
    };
    for pid in pids {
        unsafe {
            libc::kill(pid, libc::SIGTERM);
        }
    }
    // Brief poll so the OS can reap before tempdir cleanup runs.
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && project.db_dir().join(".elastane.sock").exists() {
        thread::sleep(Duration::from_millis(50));
    }
}

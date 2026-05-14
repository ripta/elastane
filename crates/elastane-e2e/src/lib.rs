//! End-to-end test harness for the elastane CLI.
//!
//! Each test stands up a hermetic project under a tempdir-backed `HOME`,
//! invokes the real `elastane` binary via [`assert_cmd`], and asserts on
//! observable CLI output and filesystem state. Subsystem-internal semantics
//! (numeric scores, rank order, fusion weights, extraction-content shape)
//! are out of scope per the e2e scope guard.

use std::ffi::OsStr;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::OnceLock;

use assert_cmd::Command;
use elastane_core::StarterTemplate;
use elastane_engine::DatabaseManager;
use insta::Settings;

/// Project slug used by the harness. Stable across all e2e tests so snapshots
/// can hard-code it; uniqueness is provided by the per-test tempdir's `HOME`.
pub const PROJECT_SLUG: &str = "e2e";

/// Cargo package + binary name of the elastane CLI.
pub const CLI_BIN_PKG: &str = "elastane-cli";

/// Builds (once per test process) the `elastane-cli` binary with the
/// `test-fakes` feature enabled and returns its on-disk path.
///
/// `assert_cmd::Command::cargo_bin` only finds whichever build of the
/// binary happens to be in `target/debug/`, with whatever feature set it
/// was last compiled with. Other workspace builds happily overwrite that
/// file without `test-fakes`. `escargot` sidesteps that by invoking
/// `cargo build -p elastane-cli --features test-fakes` itself, into a
/// dedicated artifact path the e2e suite owns.
fn cli_binary_path() -> &'static Path {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        escargot::CargoBuild::new()
            .package(CLI_BIN_PKG)
            .bin(CLI_BIN_PKG)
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

        let manager =
            DatabaseManager::open_with_registry(&db_dir, hierarchy.clone()).expect("bootstrap project database");
        if let Some(registry) = manager.registry() {
            registry
                .store_hierarchy(&hierarchy, &tier_configs)
                .expect("store tier hierarchy");
        }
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
    /// dev-environment instance/credential env vars cleared.
    pub fn cmd(&self) -> Command {
        let mut cmd = Command::new(cli_binary_path());
        cmd.env("HOME", &self.home);
        cmd.env_remove("ELASTANE_INSTANCE");
        cmd.env_remove("ELASTANE_API_KEY");
        cmd.env_remove("XDG_CACHE_HOME");
        cmd
    }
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

//! Multi-process advisory-lock contention tests for the elastane CLI.
//!
//! Each test pre-creates a project database, holds the advisory lock in
//! the parent via [`DatabaseManager`], then spawns the real `elastane`
//! binary against the same project directory and asserts the child
//! surfaces [`CliError::LocalDbLocked`]'s operator-readable display
//! (with the actionable `--instance` hint) — not a raw OS string.
//!
//! The CLI binary path is provided by Cargo's `CARGO_BIN_EXE_<name>`
//! env var for integration tests; `HOME` is overridden in the child so
//! `~/.local/share/elastane/dbs/<slug>` resolves under a tempdir owned
//! by the test.

use std::path::{Path, PathBuf};
use std::process::Command;

use elastane_core::StarterTemplate;
use elastane_engine::DatabaseManager;

const CLI_BIN: &str = env!("CARGO_BIN_EXE_elastane");
const SLUG: &str = "lockbusy";

fn bootstrap_project(tmp: &Path) -> (PathBuf, PathBuf) {
    let home = tmp.join("home");
    let db_dir = home.join(".local/share/elastane/dbs").join(SLUG);
    std::fs::create_dir_all(&db_dir).expect("create db_dir");

    let template = StarterTemplate::from_name("personal").expect("personal template exists");
    let hierarchy = template.tier_hierarchy();
    let tier_configs = template.tier_config_map();

    let manager = DatabaseManager::open_with_registry(&db_dir, hierarchy.clone()).expect("bootstrap project database");
    if let Some(registry) = manager.registry() {
        registry
            .store_hierarchy(&hierarchy, &tier_configs)
            .expect("store hierarchy");
    }
    drop(manager);

    (home, db_dir)
}

fn run_child(home: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(CLI_BIN);
    cmd.env("HOME", home);
    cmd.env_remove("ELASTANE_INSTANCE");
    cmd.env_remove("ELASTANE_API_KEY");
    cmd.args(args);
    cmd.output().expect("spawn elastane CLI binary")
}

fn assert_local_db_locked(output: &std::process::Output) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "expected child to fail under lock contention; stderr={stderr}"
    );
    assert!(
        stderr.contains("another process is using local database"),
        "expected LocalDbLocked display in stderr; got: {stderr}"
    );
    assert!(
        stderr.contains("--instance"),
        "expected --instance hint in stderr; got: {stderr}"
    );
    // The parent is the lock owner, so the child must name the parent's PID.
    // This is the cross-process half of the diagnostic; the same-process half
    // is covered by the engine's own lock tests.
    assert!(
        stderr.contains(&format!("pid {}", std::process::id())),
        "expected the holding parent's pid in stderr; got: {stderr}"
    );
}

#[test]
fn db_embedding_under_contention_reports_local_db_locked() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, db_dir) = bootstrap_project(tmp.path());

    // Parent holds the advisory lock for the duration of the child run.
    let _guard = DatabaseManager::open_existing(&db_dir).expect("parent acquires lock");

    let output = run_child(
        &home,
        &[
            "db",
            "embedding",
            SLUG,
            "--provider",
            "openai",
            "--model",
            "text-embedding-3-small",
            "--dimensions",
            "1536",
            "--api-key-env",
            "IGNORED_FOR_TEST",
        ],
    );
    assert_local_db_locked(&output);
}

#[test]
fn db_reembed_under_contention_reports_local_db_locked() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, db_dir) = bootstrap_project(tmp.path());

    let _guard = DatabaseManager::open_existing(&db_dir).expect("parent acquires lock");

    let output = run_child(&home, &["db", "reembed", SLUG, "--all-layers", "--dry-run"]);
    assert_local_db_locked(&output);
}

//! Journey #1 — `init` produces a project skeleton.
//!
//! Cross-crate wiring: `elastane-cli` `Init` command → `init.rs::run_init`
//! → `init::ensure_local_database` → `elastane-engine::DatabaseManager` →
//! `elastane-core::StarterTemplate::personal` registry write.
//!
//! Scope guard: this test asserts on JSON shape, exit code, and filesystem
//! state. It does NOT assert on subsystem-internal semantics (numeric
//! scores, rank order, fusion weights, extraction-content shape).

use std::fs;

use elastane_e2e::{init_cmd, redact_e2e_init, tempdir};

#[test]
fn init_bootstraps_project_and_database() {
    let tmp = tempdir();
    let home = tmp.path().join("home");
    fs::create_dir_all(&home).expect("create home");
    let project_dir = tmp.path().join("project-alpha");
    fs::create_dir_all(&project_dir).expect("create project dir");

    let assert = init_cmd(&home, &project_dir).assert().success();

    let stdout = assert.get_output().stdout.clone();
    let parsed: serde_json::Value = serde_json::from_slice(&stdout).expect("init --json output is valid JSON");

    assert_eq!(parsed["agent"], "claude-code", "agent default; got {parsed}");
    assert_eq!(
        parsed["db_slug"], "project-alpha",
        "db_slug derives from project dir name; got {parsed}"
    );
    assert_eq!(parsed["db_created"], true, "db_created should be true; got {parsed}");
    assert!(parsed["mcp_config"].is_object(), "mcp_config object; got {parsed}");

    assert!(
        project_dir.join(".elastane.toml").exists(),
        ".elastane.toml not written under {}",
        project_dir.display(),
    );
    let registry = home.join(".local/share/elastane/dbs/project-alpha/_registry.grafeo");
    assert!(registry.exists(), "registry not created at {}", registry.display(),);

    redact_e2e_init(&home, &project_dir).bind(|| {
        insta::assert_json_snapshot!("init_default", parsed);
    });
}

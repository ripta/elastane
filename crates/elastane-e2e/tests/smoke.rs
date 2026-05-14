//! Harness smoke test.
//!
//! Confirms the bootstrap path produces a project the `elastane` binary can
//! read and write — and confirms the binary picked up by the harness has the
//! `test-fakes` feature enabled (the `fake` provider arm is gated on it).
//! Not a v1 journey — exists so 53.1's harness scaffold is self-verifying
//! before journey tests start landing in 53.2.

use elastane_e2e::Project;

#[test]
fn bootstrap_then_db_embedding_succeeds() {
    let tmp = tempfile::tempdir().expect("create tempdir");
    let project = Project::bootstrap(tmp.path());

    let assert = project
        .cmd()
        .args([
            "db",
            "embedding",
            project.slug(),
            "--provider",
            "fake",
            "--model",
            "fake-embedding",
            "--dimensions",
            "16",
            "--api-key-env",
            "IGNORED_FOR_FAKE",
            "--json",
        ])
        .assert()
        .success();

    let stdout = assert.get_output().stdout.clone();
    let parsed: serde_json::Value = serde_json::from_slice(&stdout).expect("db embedding --json output is valid JSON");

    assert_eq!(
        parsed["provider"], "fake",
        "embedding provider round-trip; got {parsed}"
    );
    assert_eq!(
        parsed["dimensions"], 16,
        "embedding dimensions round-trip; got {parsed}"
    );
}

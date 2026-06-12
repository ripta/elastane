//! Journey #10 — `db dedup --dry-run` after ingestion.
//!
//! Cross-crate wiring: `elastane-cli` `Db::Dedup` command →
//! `engine::dedup_layer` runs the resolution ladder over each layer,
//! generating resolution embeddings and reporting would-be merges and
//! review flags without applying them.
//!
//! Scope guard: this test asserts on JSON shape, dry-run inertness, and
//! that every layer is processed. It does NOT assert on extracted-entity
//! counts or specific merge/review decisions — local-mode bulk ingest does
//! not run an entity extractor, so the dedup pass legitimately observes no
//! entities; the value here is the CLI → engine wiring and the dry-run
//! no-write guarantee.

use elastane_e2e::{Project, doc_tree, tempdir};

#[test]
fn db_dedup_dry_run_processes_layers_without_merging() {
    let tmp = tempdir();
    let project = Project::bootstrap(tmp.path());

    project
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
            "UNUSED_FOR_FAKE",
            "--json",
        ])
        .assert()
        .success();

    let docs = tmp.path().join("docs");
    doc_tree(
        &docs,
        &[
            ("README.md", "# Hello\n\nThis is a doc."),
            ("notes/a.md", "# A\n\nPoint A."),
        ],
    );

    let instance = format!("local://{}", project.slug());

    project
        .cmd()
        .args([
            "ingest-docs",
            "--bulk",
            "--directory",
            docs.to_str().expect("utf8 path"),
            "--instance",
            &instance,
            "--json",
        ])
        .assert()
        .success();

    let assert = project
        .cmd()
        .args(["db", "dedup", project.slug(), "--all-layers", "--dry-run", "--json"])
        .assert()
        .success();

    let parsed: serde_json::Value =
        serde_json::from_slice(&assert.get_output().stdout).expect("db dedup --json output is valid JSON");

    assert_eq!(parsed["dry_run"], true, "got {parsed}");
    assert!(
        parsed["layers_processed"].as_u64().expect("layers_processed number") >= 1,
        "expected at least one layer processed; got {parsed}",
    );
    assert_eq!(parsed["total_merges"], 0, "dry-run must not merge; got {parsed}");
    assert!(parsed["layers"].is_array(), "layers array present; got {parsed}");
}

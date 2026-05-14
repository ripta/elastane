//! Journey #4 — `ingest docs` (local mode, no embedding).
//!
//! Cross-crate wiring: `elastane-cli` `IngestDocs` command →
//! `ingest_docs::run` → `ingest_docs::run_local` (no transport layer
//! engaged) → `engine::DatabaseManager` → `layer::Layer::insert_node`
//! across the Memory nodes for each chunk.
//!
//! Local-mode ingestion takes the lock directly; no server is launched
//! or required for this journey.
//!
//! Scope guard: this test asserts on JSON shape, exit code, and counts.
//! It does NOT inspect chunk text, embedding vectors, or extracted facts.

use elastane_e2e::{Project, doc_tree, tempdir};

#[test]
fn ingest_docs_local_persists_memory_nodes() {
    let tmp = tempdir();
    let project = Project::bootstrap(tmp.path());

    let docs = tmp.path().join("docs");
    doc_tree(
        &docs,
        &[
            ("README.md", "# Hello\n\nThis is a doc."),
            ("notes/a.md", "# A\n\nPoint A."),
            ("notes/b.md", "# B\n\nPoint B."),
        ],
    );

    let instance = format!("local://{}", project.slug());

    let assert = project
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

    let parsed: serde_json::Value =
        serde_json::from_slice(&assert.get_output().stdout).expect("ingest docs --json output is valid JSON");

    assert_eq!(parsed["processed"], 3, "got {parsed}");
    assert!(
        parsed["chunks"].as_u64().expect("chunks number") >= 3,
        "expected at least 3 chunks; got {parsed}",
    );
    assert_eq!(parsed["already_ingested"], 0, "got {parsed}");
    assert!(
        parsed["errors"].as_array().expect("errors array").is_empty(),
        "no errors; got {parsed}",
    );
}

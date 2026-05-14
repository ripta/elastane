//! Journey #6 — `db reembed --dry-run` after ingestion.
//!
//! Cross-crate wiring: `elastane-cli` `Db::Reembed` command →
//! `engine::reembed::reembed_layer` walks each layer counting Memory
//! nodes that lack the current `embedding_config_id`, reporting them
//! without performing the reembedding.
//!
//! The proposal lists this journey as `serve` + remote `ingest-docs` +
//! `reembed --dry-run`, but the CLI's instance grammar only accepts
//! `local://` and `http(s)://` (`unix:` is not a supported URI form).
//! Local-mode ingest plus local-mode reembed exercises the same engine
//! path; the server-launch step is dropped.
//!
//! Scope guard: this test asserts on JSON shape and counts. It does NOT
//! assert on the per-node reembedding semantics, vector contents, or
//! ranking.

use elastane_e2e::{Project, doc_tree, tempdir};

#[test]
fn db_reembed_dry_run_reports_pending_nodes_after_ingest() {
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
            ("notes/b.md", "# B\n\nPoint B."),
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
        .args(["db", "reembed", project.slug(), "--all-layers", "--dry-run", "--json"])
        .assert()
        .success();

    let parsed: serde_json::Value =
        serde_json::from_slice(&assert.get_output().stdout).expect("db reembed --json output is valid JSON");

    assert_eq!(parsed["dry_run"], true, "got {parsed}");
    assert!(
        parsed["layers_processed"].as_u64().expect("layers_processed number") >= 1,
        "expected at least one layer processed; got {parsed}",
    );
    let layers = parsed["layers"].as_array().expect("layers array");
    let observed: u64 = layers
        .iter()
        .map(|l| {
            l["nodes_pending"].as_u64().unwrap_or(0)
                + l["nodes_skipped"].as_u64().unwrap_or(0)
                + l["nodes_migrated"].as_u64().unwrap_or(0)
        })
        .sum();
    assert!(
        observed >= 3,
        "reembed should observe the 3 ingested nodes (pending+skipped+migrated); got {parsed}",
    );
    assert_eq!(parsed["total_migrated"], 0, "dry-run must not migrate; got {parsed}");
}

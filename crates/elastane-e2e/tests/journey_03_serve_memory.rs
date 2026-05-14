//! Journey #3 — `serve` + `memory add` + `memory search` via `local://`.
//!
//! Cross-crate wiring: a real `elastane serve --insecure` binds the project
//! Unix socket; subsequent `memory add` and `memory search` invocations
//! resolve `--instance local://<slug>` to the running socket via the
//! transport detection path, exercising the axum router → engine →
//! inference (fake) → layer storage path end-to-end.
//!
//! Scope guard: this test asserts on JSON shape, exit code, and the
//! presence of a hit. It does NOT assert on the score, rank order, or
//! ranking field values.

use elastane_e2e::{Project, ServeChild, tempdir};

#[test]
fn memory_add_then_search_finds_inserted_node() {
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

    let serve = ServeChild::spawn(&project);
    serve.wait_until_ready().expect("serve becomes ready");

    let instance = format!("local://{}", project.slug());

    let add_assert = project
        .cmd()
        .args([
            "memory",
            "add",
            "the quick brown fox jumps over the lazy dog",
            "--instance",
            &instance,
            "-o",
            "json",
        ])
        .assert()
        .success();

    let add_json: serde_json::Value = serde_json::from_slice(&add_assert.get_output().stdout).expect("memory add JSON");
    let canonical_id = add_json["canonical_id"]
        .as_str()
        .expect("canonical_id present in memory add response")
        .to_owned();
    assert!(!canonical_id.is_empty(), "canonical_id is non-empty; got {add_json}");

    let search_assert = project
        .cmd()
        .args(["memory", "search", "quick fox", "--instance", &instance, "-o", "json"])
        .assert()
        .success();

    let search_json: serde_json::Value =
        serde_json::from_slice(&search_assert.get_output().stdout).expect("memory search JSON");

    let hits = search_json["hits"].as_array().expect("hits array; got {search_json}");
    assert!(!hits.is_empty(), "expected at least one hit; got {search_json}");
    let found = hits
        .iter()
        .any(|h| h["canonical_id"].as_str() == Some(canonical_id.as_str()));
    assert!(
        found,
        "added canonical_id {} should appear in search hits; got {search_json}",
        canonical_id,
    );

    drop(serve);
}

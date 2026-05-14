//! Journey #2 — `db embedding` round-trips through the registry.
//!
//! Cross-crate wiring: `elastane-cli` `Db::Embedding` command →
//! `LayerRegistry::store_embedding_config` → JSON serialization read back
//! from the registry on the same call. The single config write/read proves
//! the local CLI → engine → registry round-trip without needing a server.
//!
//! Scope guard: this test asserts on JSON shape and exit code only. No
//! subsystem-internal semantics (numeric scores, rank order, fusion
//! weights, extraction-content shape) are checked.

use elastane_e2e::{Project, redact_e2e, tempdir};

#[test]
fn db_embedding_round_trips_via_registry() {
    let tmp = tempdir();
    let project = Project::bootstrap(tmp.path());

    let embed_assert = project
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

    let embed_json: serde_json::Value =
        serde_json::from_slice(&embed_assert.get_output().stdout).expect("db embedding --json output is valid JSON");

    assert_eq!(embed_json["database"], project.slug(), "got {embed_json}");
    assert_eq!(embed_json["provider"], "fake", "got {embed_json}");
    assert_eq!(embed_json["dimensions"], 16, "got {embed_json}");
    assert_eq!(embed_json["model"], "fake-embedding", "got {embed_json}");

    let mut settings = redact_e2e(&project);
    settings.add_filter(r#""config_id":\s*\d+"#, r#""config_id": "[CONFIG_ID]""#);
    settings.bind(|| {
        insta::assert_json_snapshot!("db_embedding_fake", embed_json);
    });
}

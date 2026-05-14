//! Journey #5 — `ingest-commits` from a git fixture.
//!
//! Cross-crate wiring: `elastane-cli` `IngestCommits` command →
//! `ingest_commits::run` (which shells out to the system `git` binary) →
//! local-mode persistence path → `engine::DatabaseManager` → layer
//! storage.
//!
//! Scope guard: this test asserts on JSON shape and counts. It does NOT
//! assert on the canonical-id derivation, the commit message body, or
//! any extracted fact content.

use elastane_e2e::{Project, commit_file, git_repo, tempdir};

#[test]
fn ingest_commits_local_persists_commit_nodes() {
    let tmp = tempdir();
    let project = Project::bootstrap(tmp.path());

    let repo = tmp.path().join("repo");
    git_repo(&repo);
    commit_file(&repo, "alpha.txt", "alpha content\n", "feat: add alpha");
    commit_file(&repo, "beta.txt", "beta content\n", "fix: add beta");

    let instance = format!("local://{}", project.slug());

    let assert = project
        .cmd()
        .args([
            "ingest-commits",
            "--bulk",
            "--repo",
            repo.to_str().expect("utf8 path"),
            "--repo-name",
            "e2e-fixture",
            "--instance",
            &instance,
            "--json",
        ])
        .assert()
        .success();

    let parsed: serde_json::Value =
        serde_json::from_slice(&assert.get_output().stdout).expect("ingest-commits --json output is valid JSON");

    assert!(
        parsed["processed"].as_u64().expect("processed number") >= 2,
        "expected at least 2 commits processed; got {parsed}",
    );
    assert!(
        parsed["errors"].as_array().expect("errors array").is_empty(),
        "no errors; got {parsed}",
    );
}

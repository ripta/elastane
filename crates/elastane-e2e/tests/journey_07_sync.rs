//! Journey #7 — `sync` from project A to project B (local-only).
//!
//! Cross-crate wiring: `elastane-cli` `Sync` command → `engine::sync_local_layers`
//! reading the source layer's timeline directly and writing into the
//! target layer. This exercises the CLI's `cmd_sync` composition; the
//! direct engine path is covered separately in `engine::sync_local_layers`
//! library tests.
//!
//! `Project::bootstrap_with_slug` registers a `<slug>-user` layer in the
//! `user` tier with selector `user=e2e`. We add a memory to project A's
//! layer through a server-backed `memory add`, then sync that layer's
//! contents into the target layer registered in project B, then assert
//! the node is visible in B.
//!
//! Scope guard: this test asserts on JSON shape, exit code, and the
//! presence of the node after sync. It does NOT assert on score, fusion
//! weights, or rank order.

use elastane_e2e::{Project, ServeChild, tempdir};

#[test]
fn sync_copies_node_from_project_a_to_project_b() {
    let tmp = tempdir();
    let project_a = Project::bootstrap_with_slug(tmp.path(), "a");
    let project_b = Project::bootstrap_with_slug(tmp.path(), "b");

    // Spawn a server for project A so we can write a memory through the
    // server transport (memory add via local:// without a running server
    // would hit the auto-launch path, which doesn't pass --insecure).
    let serve_a = ServeChild::spawn(&project_a);
    serve_a.wait_until_ready().expect("serve_a ready");

    let instance_a = format!("local://{}", project_a.slug());
    let add_assert = project_a
        .cmd()
        .args([
            "memory",
            "add",
            "syncable memory",
            "--instance",
            &instance_a,
            "-o",
            "json",
        ])
        .assert()
        .success();

    let add_json: serde_json::Value = serde_json::from_slice(&add_assert.get_output().stdout).expect("memory add JSON");
    let canonical_id = add_json["canonical_id"]
        .as_str()
        .expect("canonical_id present")
        .to_owned();

    drop(serve_a);

    // sync uses direct engine access; both DBs must be quiescent.
    let source_layer = format!("{}-user", project_a.slug());
    let target_layer = format!("{}-user", project_b.slug());

    let sync_assert = project_a
        .cmd()
        .args([
            "sync",
            "--source-db-dir",
            project_a.db_dir().to_str().expect("utf8"),
            "--source-layer",
            &source_layer,
            "--target-db-dir",
            project_b.db_dir().to_str().expect("utf8"),
            "--target-layer",
            &target_layer,
            "--json",
        ])
        .assert()
        .success();

    let sync_json: serde_json::Value =
        serde_json::from_slice(&sync_assert.get_output().stdout).expect("sync --json output is valid JSON");

    assert!(
        sync_json["imported"].as_u64().expect("imported number") >= 1,
        "expected at least one node imported; got {sync_json}",
    );
    assert!(
        sync_json["scanned"].as_u64().expect("scanned number") >= 1,
        "expected at least one node scanned; got {sync_json}",
    );

    // Verify the node now lives in project B by querying through a server.
    let serve_b = ServeChild::spawn(&project_b);
    serve_b.wait_until_ready().expect("serve_b ready");
    let instance_b = format!("local://{}", project_b.slug());
    project_b
        .cmd()
        .args(["memory", "get", &canonical_id, "--instance", &instance_b, "-o", "json"])
        .assert()
        .success();
    drop(serve_b);
}

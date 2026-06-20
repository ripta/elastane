//! Integration tests for `elastane backup diff`.
//!
//! Each test spawns the real `elastane` binary (path from Cargo's
//! `CARGO_BIN_EXE_*`). `diff` reads only manifests, so archive↔archive cases are
//! crafted as manifest-only `.tar.zst` files with controlled member lists; the
//! archive↔live case bootstraps a project, creates a real backup, and diffs it
//! against the live slug. Exit status follows Unix `diff`: 0 identical, 1
//! differences, 2 error.

use std::path::{Path, PathBuf};
use std::process::Command;

use elastane_core::StarterTemplate;
use elastane_engine::DatabaseManager;
use sha2::{Digest, Sha256};

const CLI_BIN: &str = env!("CARGO_BIN_EXE_elastane");
const SLUG: &str = "diffslug";

fn fresh_home(tmp: &Path) -> PathBuf {
    let home = tmp.join("home");
    std::fs::create_dir_all(&home).expect("create home");
    home
}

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

/// Build a manifest TOML with the given members and per-database rollups. All
/// top-level scalars precede the array-of-tables and the `[databases]` table, as
/// TOML requires.
fn build_manifest(slug: &str, members: &[(&str, &str, u64)], dbs: &[(&str, &str, u64)]) -> String {
    let mut s = String::new();
    s.push_str("format_version = 1\n");
    s.push_str(&format!("source_slug = \"{slug}\"\n"));
    s.push_str("elastane_version = \"0.0.0\"\n");
    s.push_str("created_at_unix = 0\n");
    s.push_str("layers = []\n\n");
    for (path, sha, size) in members {
        s.push_str("[[members]]\n");
        s.push_str(&format!("path = \"{path}\"\n"));
        s.push_str(&format!("sha256 = \"{sha}\"\n"));
        s.push_str(&format!("size = {size}\n\n"));
    }
    s.push_str("[databases]\n");
    for (name, sha, size) in dbs {
        s.push_str(&format!("[databases.\"{name}\"]\n"));
        s.push_str(&format!("rollup_sha256 = \"{sha}\"\n"));
        s.push_str(&format!("size = {size}\n\n"));
    }
    s
}

/// Write a `.tar.zst` containing only `elastane-backup.toml` and its checksum
/// sidecar — enough for the manifest read a diff needs, with no data members.
fn write_manifest_archive(path: &Path, manifest: &str) {
    let manifest_bytes = manifest.as_bytes();
    let sidecar = format!("{:x}\n", Sha256::digest(manifest_bytes));

    let file = std::fs::File::create(path).expect("create archive");
    let encoder = zstd::Encoder::new(file, 0).expect("zstd encoder");
    let mut builder = tar::Builder::new(encoder);

    append(&mut builder, "elastane-backup.toml", manifest_bytes);
    append(&mut builder, "elastane-backup.toml.sha256", sidecar.as_bytes());

    let encoder = builder.into_inner().expect("finish tar");
    let mut file = encoder.finish().expect("finish zstd");
    std::io::Write::flush(&mut file).expect("flush");
}

fn append<W: std::io::Write>(builder: &mut tar::Builder<W>, name: &str, bytes: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, name, bytes).expect("append member");
}

#[test]
fn diff_identical_archives_exits_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let home = fresh_home(tmp.path());

    let manifest = build_manifest(
        "s",
        &[("_registry.db/data-0", "aaaa", 100)],
        &[("_registry.db", "rollup-aaaa", 100)],
    );
    let a = tmp.path().join("a.tar.zst");
    let b = tmp.path().join("b.tar.zst");
    write_manifest_archive(&a, &manifest);
    write_manifest_archive(&b, &manifest);

    let out = run_child(&home, &["backup", "diff", a.to_str().unwrap(), b.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0), "identical archives exit 0; stdout={stdout}");
    assert!(stdout.contains("no differences"), "got: {stdout}");
}

#[test]
fn diff_changed_member_exits_one() {
    let tmp = tempfile::tempdir().unwrap();
    let home = fresh_home(tmp.path());

    let a = tmp.path().join("a.tar.zst");
    let b = tmp.path().join("b.tar.zst");
    write_manifest_archive(
        &a,
        &build_manifest(
            "s",
            &[("_registry.db/data-0", "aaaa", 100)],
            &[("_registry.db", "rollup-1", 100)],
        ),
    );
    write_manifest_archive(
        &b,
        &build_manifest(
            "s",
            &[("_registry.db/data-0", "bbbb", 120)],
            &[("_registry.db", "rollup-2", 120)],
        ),
    );

    let out = run_child(&home, &["backup", "diff", a.to_str().unwrap(), b.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "differing archives exit 1; stdout={stdout}");
    assert!(stdout.contains("files:"), "files section present; got: {stdout}");
    assert!(
        stdout.contains("~ _registry.db/data-0"),
        "changed file shown; got: {stdout}"
    );
    assert!(
        stdout.contains("databases:"),
        "databases section present; got: {stdout}"
    );
    assert!(stdout.contains("(+20)"), "size delta shown; got: {stdout}");
}

#[test]
fn diff_added_removed_database_exits_one() {
    let tmp = tempfile::tempdir().unwrap();
    let home = fresh_home(tmp.path());

    let a = tmp.path().join("a.tar.zst");
    let b = tmp.path().join("b.tar.zst");
    write_manifest_archive(
        &a,
        &build_manifest(
            "s",
            &[("_registry.db/data-0", "aaaa", 100), ("extra.db/data-0", "cccc", 50)],
            &[("_registry.db", "rollup-r", 100), ("extra.db", "rollup-e", 50)],
        ),
    );
    write_manifest_archive(
        &b,
        &build_manifest(
            "s",
            &[("_registry.db/data-0", "aaaa", 100)],
            &[("_registry.db", "rollup-r", 100)],
        ),
    );

    let out = run_child(&home, &["backup", "diff", a.to_str().unwrap(), b.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "removed database exits 1; stdout={stdout}");
    assert!(stdout.contains("- extra.db"), "removed database shown; got: {stdout}");
    assert!(
        stdout.contains("- extra.db/data-0"),
        "removed file shown; got: {stdout}"
    );
}

#[test]
fn diff_archive_against_live_detects_drift() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, db_dir) = bootstrap_project(tmp.path());
    let archive = tmp.path().join("snap.tar.zst");

    let create = run_child(&home, &["backup", "create", SLUG, archive.to_str().unwrap()]);
    assert!(
        create.status.success(),
        "backup create should succeed; stderr={}",
        String::from_utf8_lossy(&create.stderr)
    );

    // Introduce drift in the live directory: a brand-new database directory.
    // (A baseline diff against an idle slug already reports registry-WAL churn,
    // since opening the registry under the lock appends to its WAL; the new
    // database is the unambiguous drift signal we assert on here.)
    let fresh_db = db_dir.join("freshlayer.db");
    std::fs::create_dir_all(&fresh_db).expect("create fresh db dir");
    std::fs::write(fresh_db.join("data-0"), b"new data").expect("write fresh member");

    // Auto-detect: first operand is a file (archive), second is a slug (live).
    let drift = run_child(&home, &["backup", "diff", archive.to_str().unwrap(), SLUG]);
    let drift_out = String::from_utf8_lossy(&drift.stdout);
    assert_eq!(drift.status.code(), Some(1), "drift exits 1; stdout={drift_out}");
    assert!(
        drift_out.contains("+ freshlayer.db"),
        "added database shown; got: {drift_out}"
    );
    assert!(
        drift_out.contains("+ freshlayer.db/data-0"),
        "added file shown; got: {drift_out}"
    );
}

#[test]
fn diff_unknown_operand_exits_two() {
    let tmp = tempfile::tempdir().unwrap();
    let home = fresh_home(tmp.path());

    let out = run_child(&home, &["backup", "diff", "nope-one", "nope-two"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "unknown operand exits 2");
    assert!(
        stderr.contains("neither an existing archive file nor a known slug"),
        "got: {stderr}"
    );
}

#[test]
fn diff_refuses_newer_format_version() {
    let tmp = tempfile::tempdir().unwrap();
    let home = fresh_home(tmp.path());

    let future = tmp.path().join("future.tar.zst");
    let future_manifest = "\
format_version = 9999
source_slug = \"future\"
elastane_version = \"99.0.0\"
created_at_unix = 0
layers = []
members = []

[databases]
";
    write_manifest_archive(&future, future_manifest);

    let other = tmp.path().join("other.tar.zst");
    write_manifest_archive(
        &other,
        &build_manifest(
            "s",
            &[("_registry.db/data-0", "aaaa", 100)],
            &[("_registry.db", "r", 100)],
        ),
    );

    let out = run_child(
        &home,
        &["backup", "diff", future.to_str().unwrap(), other.to_str().unwrap()],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "newer format version exits 2");
    assert!(stderr.contains("newer than this binary supports"), "got: {stderr}");
}

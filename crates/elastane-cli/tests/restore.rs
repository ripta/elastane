//! Integration tests for `elastane restore`.
//!
//! Each test bootstraps a project database under a tempdir-owned `HOME`, takes
//! a real backup with the `elastane` binary, then exercises `restore` against
//! it. Restored directory contents are compared independently of the
//! production code by hashing every file under each slug directory.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use elastane_core::StarterTemplate;
use elastane_engine::DatabaseManager;
use sha2::{Digest, Sha256};

const CLI_BIN: &str = env!("CARGO_BIN_EXE_elastane");
const SLUG: &str = "restoresrc";

fn dbs_root(home: &Path) -> PathBuf {
    home.join(".local/share/elastane/dbs")
}

fn bootstrap_project(tmp: &Path, slug: &str) -> (PathBuf, PathBuf) {
    let home = tmp.join("home");
    let db_dir = dbs_root(&home).join(slug);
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

/// Map of slug-relative file path -> SHA-256, ignoring the runtime `.lock` and
/// any leftover `.partial` staging directory.
fn fingerprint(dir: &Path) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    collect(dir, dir, &mut out);
    out
}

fn collect(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("entry");
        let path = entry.path();
        let name = entry.file_name();
        if dir == base && name == ".lock" {
            continue;
        }
        if entry.file_type().expect("file_type").is_dir() {
            collect(base, &path, out);
        } else {
            let rel = path
                .strip_prefix(base)
                .expect("relative")
                .to_string_lossy()
                .into_owned();
            let bytes = std::fs::read(&path).expect("read file");
            out.insert(rel, format!("{:x}", Sha256::digest(&bytes)));
        }
    }
}

/// Map of `data/`-relative member path -> SHA-256 for the archive's contents.
/// A faithful restore reproduces exactly these files (the live source database
/// may diverge afterwards as its WAL is checkpointed on open/close).
fn archive_fingerprint(archive: &Path) -> BTreeMap<String, String> {
    use std::io::Read as _;
    let file = std::fs::File::open(archive).expect("open archive");
    let decoder = zstd::Decoder::new(file).expect("zstd decoder");
    let mut tar = tar::Archive::new(decoder);

    let mut out = BTreeMap::new();
    for entry in tar.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let path = entry.path().expect("path").to_string_lossy().into_owned();
        if let Some(rel) = path.strip_prefix("data/") {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).expect("read member");
            out.insert(rel.to_owned(), format!("{:x}", Sha256::digest(&buf)));
        }
    }
    out
}

#[test]
fn restore_roundtrips_into_new_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _src_dir) = bootstrap_project(tmp.path(), SLUG);
    let archive = tmp.path().join("snap.tar.zst");

    let backup = run_child(&home, &["backup", "create", SLUG, archive.to_str().unwrap()]);
    assert!(
        backup.status.success(),
        "backup should succeed; stderr={}",
        String::from_utf8_lossy(&backup.stderr)
    );

    let restore = run_child(
        &home,
        &["restore", archive.to_str().unwrap(), "--target-slug", "restoredst"],
    );
    let stderr = String::from_utf8_lossy(&restore.stderr);
    assert!(restore.status.success(), "restore should succeed; stderr={stderr}");

    let dst_dir = dbs_root(&home).join("restoredst");
    assert!(dst_dir.exists(), "target slug directory should exist");
    assert_eq!(
        archive_fingerprint(&archive),
        fingerprint(&dst_dir),
        "restored contents should match the archive byte-for-byte"
    );
    assert!(
        !dst_dir.with_file_name("restoredst.partial").exists(),
        "no staging directory should remain"
    );

    // The restored database is usable: its locked hierarchy loads.
    DatabaseManager::open_existing(&dst_dir).expect("restored database opens");
}

#[test]
fn restore_refuses_nonempty_target_without_force() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, src_dir) = bootstrap_project(tmp.path(), SLUG);
    let archive = tmp.path().join("snap.tar.zst");

    assert!(
        run_child(&home, &["backup", "create", SLUG, archive.to_str().unwrap()])
            .status
            .success()
    );
    let before = fingerprint(&src_dir);

    // In-place restore over the (non-empty) source slug without --force.
    let refused = run_child(&home, &["restore", archive.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        !refused.status.success(),
        "should refuse a non-empty target; stderr={stderr}"
    );
    assert!(
        stderr.contains("is not empty"),
        "expected non-empty error; got: {stderr}"
    );
    assert_eq!(before, fingerprint(&src_dir), "source left untouched on refusal");

    // With --force the in-place restore proceeds, replacing the directory with
    // exactly the archived contents.
    let forced = run_child(&home, &["restore", archive.to_str().unwrap(), "--force"]);
    let stderr = String::from_utf8_lossy(&forced.stderr);
    assert!(forced.status.success(), "--force should overwrite; stderr={stderr}");
    assert_eq!(
        archive_fingerprint(&archive),
        fingerprint(&src_dir),
        "restored contents identical to the archive"
    );
}

#[test]
fn restore_refuses_when_target_lock_held() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _src_dir) = bootstrap_project(tmp.path(), SLUG);
    let archive = tmp.path().join("snap.tar.zst");
    assert!(
        run_child(&home, &["backup", "create", SLUG, archive.to_str().unwrap()])
            .status
            .success()
    );

    // Create and hold the advisory lock on a fresh target directory.
    let target_dir = dbs_root(&home).join("lockeddst");
    let held = DatabaseManager::open(&target_dir).expect("hold target lock");

    let restore = run_child(
        &home,
        &["restore", archive.to_str().unwrap(), "--target-slug", "lockeddst"],
    );
    let stderr = String::from_utf8_lossy(&restore.stderr);
    assert!(
        !restore.status.success(),
        "restore should fail under lock contention; stderr={stderr}"
    );
    assert!(
        stderr.contains("another process is using local database"),
        "expected LocalDbLocked display; got: {stderr}"
    );

    drop(held);
}

#[test]
fn restore_aborts_on_corrupt_archive_without_writing() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _src_dir) = bootstrap_project(tmp.path(), SLUG);
    let archive = tmp.path().join("snap.tar.zst");
    assert!(
        run_child(&home, &["backup", "create", SLUG, archive.to_str().unwrap()])
            .status
            .success()
    );

    // Corrupt a window of bytes inside the compressed member region (before the
    // trailing manifest), so verification fails.
    let mut bytes = std::fs::read(&archive).unwrap();
    let start = bytes.len() / 3;
    for b in bytes.iter_mut().skip(start).take(32) {
        *b ^= 0xff;
    }
    std::fs::write(&archive, &bytes).unwrap();

    let restore = run_child(
        &home,
        &["restore", archive.to_str().unwrap(), "--target-slug", "corruptdst"],
    );
    assert!(!restore.status.success(), "restore of a corrupt archive should fail");

    let dst_dir = dbs_root(&home).join("corruptdst");
    assert!(
        !dst_dir.exists(),
        "no target directory should be created when verification fails"
    );
}

#[test]
fn restore_refuses_newer_format_version() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // Craft a manifest-only archive whose envelope version is from the future.
    let archive = tmp.path().join("future.tar.zst");
    let manifest = "\
format_version = 9999
source_slug = \"future\"
elastane_version = \"99.0.0\"
created_at_unix = 0
layers = []
members = []

[databases]
";
    write_manifest_archive(&archive, manifest);

    let restore = run_child(
        &home,
        &["restore", archive.to_str().unwrap(), "--target-slug", "futuredst"],
    );
    let stderr = String::from_utf8_lossy(&restore.stderr);
    assert!(!restore.status.success(), "should refuse a newer format version");
    assert!(stderr.contains("newer than this binary supports"), "got: {stderr}");
    assert!(
        !dbs_root(&home).join("futuredst").exists(),
        "no target directory should be created"
    );
}

/// Write a `.tar.zst` containing only `elastane-backup.toml` and its checksum
/// sidecar — enough for the manifest read / version check, with no members.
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
    file.flush().expect("flush");
}

fn append<W: std::io::Write>(builder: &mut tar::Builder<W>, name: &str, bytes: &[u8]) {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, name, bytes).expect("append member");
}

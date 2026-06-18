//! Integration tests for `elastane backup`.
//!
//! Each test bootstraps a project database under a tempdir-owned `HOME`, then
//! spawns the real `elastane` binary (path from Cargo's `CARGO_BIN_EXE_*`).
//! The happy-path test re-reads the produced `.tar.zst` independently of the
//! production code and recomputes every member SHA-256 against the manifest.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use elastane_core::StarterTemplate;
use elastane_engine::DatabaseManager;
use sha2::{Digest, Sha256};

const CLI_BIN: &str = env!("CARGO_BIN_EXE_elastane");
const SLUG: &str = "backupslug";

#[derive(serde::Deserialize)]
struct Manifest {
    format_version: u32,
    source_slug: String,
    elastane_version: String,
    #[allow(dead_code)]
    created_at_unix: i64,
    layers: Vec<ManifestLayer>,
    members: Vec<ManifestMember>,
    databases: BTreeMap<String, Rollup>,
}

#[derive(serde::Deserialize)]
struct ManifestLayer {
    #[allow(dead_code)]
    layer_id: String,
    #[allow(dead_code)]
    tier: String,
    filename: String,
}

#[derive(serde::Deserialize)]
struct ManifestMember {
    path: String,
    sha256: String,
    size: u64,
}

#[derive(serde::Deserialize)]
struct Rollup {
    #[allow(dead_code)]
    rollup_sha256: String,
    #[allow(dead_code)]
    size: u64,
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

/// Decode the archive and return (manifest bytes, sidecar checksum, map of
/// `data/`-relative member path -> (sha256 hex, size)).
fn read_archive(archive: &Path) -> (Vec<u8>, String, BTreeMap<String, (String, u64)>) {
    let file = std::fs::File::open(archive).expect("open archive");
    let decoder = zstd::Decoder::new(file).expect("zstd decoder");
    let mut tar = tar::Archive::new(decoder);

    let mut manifest = Vec::new();
    let mut sidecar = String::new();
    let mut members = BTreeMap::new();

    for entry in tar.entries().expect("entries") {
        let mut entry = entry.expect("entry");
        let path = entry.path().expect("path").to_string_lossy().into_owned();
        if path == "elastane-backup.toml" {
            entry.read_to_end(&mut manifest).expect("read manifest");
        } else if path == "elastane-backup.toml.sha256" {
            entry.read_to_string(&mut sidecar).expect("read sidecar");
        } else if let Some(rel) = path.strip_prefix("data/") {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).expect("read member");
            let sha = format!("{:x}", Sha256::digest(&buf));
            members.insert(rel.to_owned(), (sha, buf.len() as u64));
        } else {
            panic!("unexpected archive member: {path}");
        }
    }
    (manifest, sidecar.trim().to_owned(), members)
}

#[test]
fn backup_produces_verified_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _db_dir) = bootstrap_project(tmp.path());
    let out = tmp.path().join("snap.tar.zst");

    let output = run_child(&home, &["backup", "create", SLUG, out.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "backup should succeed; stderr={stderr}");
    assert!(out.exists(), "archive should exist");
    assert!(
        !out.with_extension("zst.partial").exists() && !tmp.path().join("snap.tar.zst.partial").exists(),
        "no .partial should remain"
    );

    let (manifest_bytes, sidecar, members) = read_archive(&out);

    // Sidecar checksum matches the manifest bytes.
    let manifest_sha = format!("{:x}", Sha256::digest(&manifest_bytes));
    assert_eq!(manifest_sha, sidecar, "manifest self-checksum should match sidecar");

    let manifest: Manifest = toml::from_str(&String::from_utf8(manifest_bytes).unwrap()).expect("parse manifest");
    assert_eq!(manifest.format_version, 1);
    assert_eq!(manifest.source_slug, SLUG);
    assert!(!manifest.elastane_version.is_empty());

    // The load-bearing registry is captured (a fresh database has no layers
    // yet — they are created lazily when data is first written).
    assert!(!members.is_empty(), "archive should contain files");
    assert!(
        members.keys().any(|k| k.starts_with("_registry.grafeo")),
        "registry members present; got {:?}",
        members.keys().collect::<Vec<_>>()
    );
    assert!(
        manifest.databases.contains_key("_registry.grafeo"),
        "registry rollup present"
    );
    // Every registered layer's database directory is represented.
    for layer in &manifest.layers {
        assert!(
            members.keys().any(|k| k.starts_with(&format!("{}/", layer.filename))),
            "layer database {} present in archive",
            layer.filename
        );
    }

    // Independently recompute and match every manifest member.
    assert_eq!(manifest.members.len(), members.len(), "member counts match");
    for m in &manifest.members {
        let (sha, size) = members
            .get(&m.path)
            .unwrap_or_else(|| panic!("member {} in archive", m.path));
        assert_eq!(sha, &m.sha256, "sha256 matches for {}", m.path);
        assert_eq!(size, &m.size, "size matches for {}", m.path);
    }

    // Every member is covered by some database rollup group.
    for m in &manifest.members {
        let key = m.path.split('/').next().unwrap();
        assert!(manifest.databases.contains_key(key), "rollup for {key}");
    }
}

#[test]
fn backup_refuses_when_lock_held() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, db_dir) = bootstrap_project(tmp.path());
    let out = tmp.path().join("snap.tar.zst");

    // Hold the advisory lock for the duration of the child invocation.
    let held = DatabaseManager::open_locked(&db_dir).expect("hold lock");

    let output = run_child(&home, &["backup", "create", SLUG, out.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "backup should fail under lock contention; stderr={stderr}"
    );
    assert!(
        stderr.contains("another process is using local database"),
        "expected LocalDbLocked display; got: {stderr}"
    );
    assert!(stderr.contains("--instance"), "expected --instance hint; got: {stderr}");
    assert!(!out.exists(), "no archive should be produced");

    drop(held);
}

#[test]
fn backup_refuses_uninitialized_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let out = tmp.path().join("snap.tar.zst");

    let output = run_child(&home, &["backup", "create", "doesnotexist", out.to_str().unwrap()]);
    assert!(!output.status.success(), "backup of a missing slug should fail");
    assert!(!out.exists(), "no archive should be produced");
}

#[test]
fn backup_refuses_existing_output_without_force() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, _db_dir) = bootstrap_project(tmp.path());
    let out = tmp.path().join("snap.tar.zst");
    std::fs::write(&out, b"existing").unwrap();

    let output = run_child(&home, &["backup", "create", SLUG, out.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "should refuse to overwrite without --force");
    assert!(
        stderr.contains("already exists"),
        "expected already-exists error; got: {stderr}"
    );
    assert_eq!(std::fs::read(&out).unwrap(), b"existing", "output left untouched");

    // With --force the archive is overwritten with a real backup.
    let output = run_child(&home, &["backup", "create", SLUG, out.to_str().unwrap(), "--force"]);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "--force should overwrite; stderr={stderr}");
    assert_ne!(std::fs::read(&out).unwrap(), b"existing", "output replaced by archive");
}

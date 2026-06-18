//! Integration tests for `elastane backup inspect`.
//!
//! Each test bootstraps a project database under a tempdir-owned `HOME`, takes a
//! real backup with the `elastane` binary, then inspects the produced archive.
//! Inspection must print the manifest without extracting; `--verify` must
//! recompute member checksums (no writes) and fail loudly on a corrupt archive.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use elastane_core::StarterTemplate;
use elastane_engine::DatabaseManager;

const CLI_BIN: &str = env!("CARGO_BIN_EXE_elastane");
const SLUG: &str = "inspectslug";

fn bootstrap_project(tmp: &Path) -> PathBuf {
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

    home
}

fn run_child(home: &Path, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(CLI_BIN);
    cmd.env("HOME", home);
    cmd.env_remove("ELASTANE_INSTANCE");
    cmd.env_remove("ELASTANE_API_KEY");
    cmd.args(args);
    cmd.output().expect("spawn elastane CLI binary")
}

/// Take a backup and return its archive path.
fn make_backup(home: &Path, tmp: &Path) -> PathBuf {
    let out = tmp.join("snap.tar.zst");
    let output = run_child(home, &["backup", "create", SLUG, out.to_str().unwrap()]);
    assert!(
        output.status.success(),
        "backup should succeed; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    out
}

/// Names of the immediate children of `dir` (sorted), for before/after diffing.
fn dir_entries(dir: &Path) -> BTreeSet<String> {
    std::fs::read_dir(dir)
        .expect("read dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn inspect_prints_manifest() {
    let tmp = tempfile::tempdir().unwrap();
    let home = bootstrap_project(tmp.path());
    let archive = make_backup(&home, tmp.path());

    let output = run_child(&home, &["backup", "inspect", archive.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "inspect should succeed; stderr={stderr}");

    assert!(stdout.contains(SLUG), "source slug printed; got:\n{stdout}");
    assert!(
        stdout.contains("format version"),
        "format version printed; got:\n{stdout}"
    );
    assert!(
        stdout.contains(env!("CARGO_PKG_VERSION")),
        "elastane version printed; got:\n{stdout}"
    );
    assert!(
        stdout.contains("_registry.grafeo"),
        "registry database listed; got:\n{stdout}"
    );
}

#[test]
fn inspect_does_not_extract() {
    let tmp = tempfile::tempdir().unwrap();
    let home = bootstrap_project(tmp.path());
    let archive = make_backup(&home, tmp.path());

    let before = dir_entries(tmp.path());
    let output = run_child(&home, &["backup", "inspect", archive.to_str().unwrap()]);
    assert!(output.status.success(), "inspect should succeed");
    let after = dir_entries(tmp.path());

    assert_eq!(before, after, "inspect must not write anything to disk");
}

#[test]
fn inspect_verify_passes_on_intact_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let home = bootstrap_project(tmp.path());
    let archive = make_backup(&home, tmp.path());

    let before = dir_entries(tmp.path());
    let output = run_child(&home, &["backup", "inspect", archive.to_str().unwrap(), "--verify"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "verify should pass on intact archive; stderr={stderr}"
    );
    assert!(stdout.contains("verified"), "reports verification; got:\n{stdout}");

    let after = dir_entries(tmp.path());
    assert_eq!(before, after, "verify must not write anything to disk");
}

#[test]
fn inspect_verify_fails_on_corrupt_archive() {
    let tmp = tempfile::tempdir().unwrap();
    let home = bootstrap_project(tmp.path());
    let archive = make_backup(&home, tmp.path());

    // Corrupt the archive by flipping bytes in the middle of the compressed
    // stream, where the data members live.
    let mut bytes = std::fs::read(&archive).expect("read archive");
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0xff;
    std::fs::write(&archive, &bytes).expect("write corrupted archive");

    let before = dir_entries(tmp.path());
    let output = run_child(&home, &["backup", "inspect", archive.to_str().unwrap(), "--verify"]);
    assert!(
        !output.status.success(),
        "verify should fail on a corrupt archive; stdout={}",
        String::from_utf8_lossy(&output.stdout)
    );

    let after = dir_entries(tmp.path());
    assert_eq!(before, after, "a failed verify must not write anything to disk");
}

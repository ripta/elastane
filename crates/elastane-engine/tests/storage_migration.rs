//! Integration tests for the WAL-directory → single-file storage migration.
//!
//! New installs are born single-file, so these tests fabricate a legacy
//! WAL-directory slug by hand: a `_registry.db` directory whose `_LayerEntry`
//! filenames point at `<md5>.db` layer directories, plus a `_timeline.db`.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;

use elastane_core::{LayerId, LayerRegistry, TierConfigMap, TierHierarchy, TierName};
use elastane_engine::{DatabaseManager, MigrationOutcome, SlugStorage, migrate_to_single_file, probe_slug_storage};
use grafeo::{GrafeoDB, Value};

fn hierarchy(tiers: &[&str]) -> TierHierarchy {
    let names: Vec<TierName> = tiers.iter().map(|t| TierName::new(*t).unwrap()).collect();
    TierHierarchy::new(names).unwrap()
}

/// A fabricated legacy layer: its id and its `<md5>.db` filename.
struct LegacyLayer {
    id: LayerId,
    db_filename: String,
}

/// Builds a legacy WAL-directory slug under `dir`: a `_registry.db` with two
/// layers whose filenames end in `.db`, the matching `<md5>.db` layer
/// directories (each holding one `Memory` node), and a `_timeline.db`.
fn make_legacy_slug(dir: &Path) -> Vec<LegacyLayer> {
    let registry = LayerRegistry::from_db(Arc::new(GrafeoDB::open(dir.join("_registry.db")).unwrap()));
    let h = hierarchy(&["shared", "user"]);
    registry.store_hierarchy(&h, &TierConfigMap::new()).unwrap();

    let mut layers = Vec::new();
    for (id_str, name, tier_str) in [("shared", "Shared", "shared"), ("alice", "Alice", "user")] {
        let id = LayerId::new(id_str).unwrap();
        let tier = TierName::new(tier_str).unwrap();
        let reg = registry
            .register_layer(&id, name, &tier, None, &BTreeMap::new())
            .unwrap();

        // register_layer mints a single-file `<md5>.grafeo` name; rewrite the
        // stored filename to the legacy `<md5>.db` form for the fixture.
        let db_filename = format!("{}.db", reg.filename.strip_suffix(".grafeo").unwrap());
        let session = registry.db().session();
        let mut params = HashMap::new();
        params.insert("p0".to_owned(), Value::String(id.as_str().into()));
        params.insert("p1".to_owned(), Value::String(db_filename.as_str().into()));
        session
            .execute_with_params(
                "MATCH (n:_LayerEntry WHERE n.layer_id = $p0) SET n.filename = $p1",
                params,
            )
            .unwrap();

        // Create the layer database as a `.db` WAL directory with one node.
        let layer_db = GrafeoDB::open(dir.join(&db_filename)).unwrap();
        layer_db
            .session()
            .execute_with_params(
                "INSERT (:Memory {layer: $p0})",
                HashMap::from([("p0".to_owned(), Value::String(id_str.into()))]),
            )
            .unwrap();
        drop(layer_db);

        layers.push(LegacyLayer { id, db_filename });
    }

    // Timeline database (created lazily in production; present in legacy slugs).
    let timeline = GrafeoDB::open(dir.join("_timeline.db")).unwrap();
    timeline.session().execute("INSERT (:_TimelineEntry {seq: 1})").unwrap();
    drop(timeline);

    drop(registry);
    layers
}

fn count_db_dirs(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().is_dir() && e.file_name().to_str().map(|n| n.ends_with(".db")).unwrap_or(false))
        .count()
}

#[test]
fn migrate_converts_wal_directory_to_single_file() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let layers = make_legacy_slug(dir);

    assert_eq!(probe_slug_storage(dir), SlugStorage::WalDirectory);

    let report = migrate_to_single_file(dir).unwrap();
    assert_eq!(report.outcome, MigrationOutcome::Migrated);
    // Two layers plus the timeline.
    assert_eq!(report.databases_converted, layers.len() + 1);

    // Registry swapped, originals gone.
    assert!(dir.join("_registry.grafeo").exists());
    assert!(!dir.join("_registry.db").exists());
    assert!(dir.join("_timeline.grafeo").exists());
    assert!(!dir.join("_timeline.db").exists());
    assert_eq!(count_db_dirs(dir), 0, "no `.db` directories should remain");

    for layer in &layers {
        let single = format!("{}.grafeo", layer.db_filename.strip_suffix(".db").unwrap());
        assert!(
            dir.join(&single).exists(),
            "converted layer file `{single}` should exist"
        );
        assert!(!dir.join(&layer.db_filename).exists());
    }

    // The migrated slug opens cleanly and preserves graph contents.
    let mgr = DatabaseManager::open_existing(dir).unwrap();
    for reg in mgr.registry().unwrap().list_layers().unwrap() {
        assert!(
            reg.filename.ends_with(".grafeo"),
            "registry should record `.grafeo` filenames"
        );
    }
    for layer in &layers {
        let db = mgr.get_layer(&layer.id).expect("migrated layer should be open");
        let rows = db.session().execute("MATCH (n:Memory) RETURN n.layer").unwrap();
        assert_eq!(
            rows.rows().len(),
            1,
            "layer `{}` should keep its node",
            layer.id.as_str()
        );
    }
}

#[test]
fn migrate_is_idempotent_on_single_file_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    make_legacy_slug(dir);

    migrate_to_single_file(dir).unwrap();
    assert_eq!(probe_slug_storage(dir), SlugStorage::SingleFile);

    let again = migrate_to_single_file(dir).unwrap();
    assert_eq!(again.outcome, MigrationOutcome::AlreadySingleFile);
    assert_eq!(again.databases_converted, 0);
}

#[test]
fn migrate_resumes_interrupted_both_present_state() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    make_legacy_slug(dir);
    migrate_to_single_file(dir).unwrap();

    // Simulate a crash between the registry rename and the `.db` sweep: a
    // leftover `_registry.db/` and a stray layer `.db/` alongside the new
    // single-file registry.
    std::fs::create_dir(dir.join("_registry.db")).unwrap();
    std::fs::create_dir(dir.join("deadbeefdeadbeefdeadbeefdeadbeef.db")).unwrap();
    assert_eq!(probe_slug_storage(dir), SlugStorage::Interrupted);

    let report = migrate_to_single_file(dir).unwrap();
    assert_eq!(report.outcome, MigrationOutcome::Resumed);
    assert!(dir.join("_registry.grafeo").exists());
    assert!(!dir.join("_registry.db").exists());
    assert_eq!(count_db_dirs(dir), 0, "resume should sweep leftover `.db` directories");
}

#[test]
fn migrate_discards_stale_staged_registry_temp() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    make_legacy_slug(dir);

    // A prior run crashed mid-staging, leaving a partial staged registry.
    std::fs::write(dir.join(".migrate-registry.grafeo"), b"garbage").unwrap();

    let report = migrate_to_single_file(dir).unwrap();
    assert_eq!(report.outcome, MigrationOutcome::Migrated);
    assert!(
        !dir.join(".migrate-registry.grafeo").exists(),
        "stale staged temp should be gone"
    );
    assert!(dir.join("_registry.grafeo").exists());
    assert_eq!(count_db_dirs(dir), 0);
}

#[test]
fn migrate_refuses_uninitialized_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();

    assert_eq!(probe_slug_storage(dir), SlugStorage::Uninitialized);

    let err = migrate_to_single_file(dir).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains("no database to migrate"),
        "expected loud refusal, got: {msg}"
    );
}

#[test]
fn migrate_refuses_while_lock_held() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    make_legacy_slug(dir);

    // Hold the advisory lock as a server would.
    let _held = DatabaseManager::open(dir).unwrap();

    let err = migrate_to_single_file(dir).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("lock"), "expected a lock-held refusal, got: {msg}");
}

#[test]
fn open_existing_refuses_legacy_wal_directory_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    make_legacy_slug(dir);

    assert_eq!(probe_slug_storage(dir), SlugStorage::WalDirectory);

    match DatabaseManager::open_existing(dir) {
        Err(elastane_engine::Error::LegacyStorageFormat { .. }) => {}
        Err(other) => panic!("expected LegacyStorageFormat, got: {other:?}"),
        Ok(_) => panic!("expected open to refuse the legacy slug"),
    }
}

#[test]
fn open_existing_refuses_interrupted_migration_slug() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    make_legacy_slug(dir);
    migrate_to_single_file(dir).unwrap();

    // Leave both registries present, as a crash between the registry rename and
    // the `.db` sweep would.
    std::fs::create_dir(dir.join("_registry.db")).unwrap();
    assert_eq!(probe_slug_storage(dir), SlugStorage::Interrupted);

    match DatabaseManager::open_existing(dir) {
        Err(elastane_engine::Error::InterruptedMigration { .. }) => {}
        Err(other) => panic!("expected InterruptedMigration, got: {other:?}"),
        Ok(_) => panic!("expected open to refuse the interrupted slug"),
    }
}

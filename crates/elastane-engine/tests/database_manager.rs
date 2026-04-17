use elastane_core::LayerId;
use elastane_engine::DatabaseManager;

#[test]
fn open_creates_directory() {
    let tmp = tempfile::tempdir().unwrap();
    let sub = tmp.path().join("nested").join("project");

    let _mgr = DatabaseManager::open(&sub).unwrap();

    assert!(sub.exists());
    assert!(sub.is_dir());
}

#[test]
fn open_layer_creates_db_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = DatabaseManager::open(tmp.path()).unwrap();

    let id = LayerId::new("alice").unwrap();
    let _db = mgr.open_layer(&id).unwrap();

    assert!(tmp.path().join("alice.db").exists());
}

#[test]
fn get_layer_returns_none_for_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = DatabaseManager::open(tmp.path()).unwrap();

    let id = LayerId::new("unknown").unwrap();
    assert!(mgr.get_layer(&id).is_none());
}

#[test]
fn get_or_open_layer_opens_once() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = DatabaseManager::open(tmp.path()).unwrap();

    let id = LayerId::new("bob").unwrap();
    let db1 = mgr.get_or_open_layer(&id).unwrap();
    let db2 = mgr.get_or_open_layer(&id).unwrap();

    assert!(std::sync::Arc::ptr_eq(&db1, &db2));
}

#[test]
fn open_layer_duplicate_errors() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = DatabaseManager::open(tmp.path()).unwrap();

    let id = LayerId::new("alice").unwrap();
    mgr.open_layer(&id).unwrap();

    let result = mgr.open_layer(&id);
    assert!(result.is_err(), "duplicate open_layer should fail");
    let msg = match result {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected error"),
    };
    assert!(msg.contains("alice"), "error should mention the layer id: {msg}");
}

#[test]
fn open_timeline_creates_db_file() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = DatabaseManager::open(tmp.path()).unwrap();

    let _db = mgr.open_timeline().unwrap();

    assert!(tmp.path().join("_timeline.db").exists());
}

#[test]
fn get_timeline_returns_none_before_open() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = DatabaseManager::open(tmp.path()).unwrap();

    assert!(mgr.get_timeline().is_none());
}

#[test]
fn open_timeline_is_idempotent() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = DatabaseManager::open(tmp.path()).unwrap();

    let db1 = mgr.open_timeline().unwrap();
    let db2 = mgr.open_timeline().unwrap();

    assert!(std::sync::Arc::ptr_eq(&db1, &db2));
}

#[test]
fn advisory_lock_prevents_second_manager() {
    let tmp = tempfile::tempdir().unwrap();

    let _mgr1 = DatabaseManager::open(tmp.path()).unwrap();
    let result = DatabaseManager::open(tmp.path());

    assert!(result.is_err(), "second manager on same dir should fail");
    let msg = match result {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected error"),
    };
    assert!(msg.contains("lock"), "error should mention lock: {msg}");
}

#[test]
fn layer_ids_lists_opened_layers() {
    let tmp = tempfile::tempdir().unwrap();
    let mut mgr = DatabaseManager::open(tmp.path()).unwrap();

    let alice = LayerId::new("alice").unwrap();
    let bob = LayerId::new("bob").unwrap();
    let shared = LayerId::new("shared").unwrap();

    mgr.open_layer(&alice).unwrap();
    mgr.open_layer(&bob).unwrap();
    mgr.open_layer(&shared).unwrap();

    let ids = mgr.layer_ids();
    assert_eq!(ids, vec!["alice", "bob", "shared"]);
}

#[test]
fn base_dir_returns_configured_path() {
    let tmp = tempfile::tempdir().unwrap();
    let mgr = DatabaseManager::open(tmp.path()).unwrap();

    assert_eq!(mgr.base_dir(), tmp.path());
}

use std::collections::{BTreeMap, HashMap};

use grafeo::Value;

use elastane_core::{Layer, LayerId, TierHierarchy, TierName};
use elastane_engine::{DatabaseManager, Error, SyncConflictStrategy, SyncOptions, sync_local_layers};

fn hierarchy() -> TierHierarchy {
    TierHierarchy::new(
        ["shared", "user"]
            .into_iter()
            .map(|name| TierName::new(name).unwrap())
            .collect(),
    )
    .unwrap()
}

fn init_db(dir: &std::path::Path, layer_id: &str) {
    let mut manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
    let id = LayerId::new(layer_id).unwrap();
    manager
        .create_layer(
            &id,
            layer_id,
            &TierName::new("user").unwrap(),
            None,
            &BTreeMap::new(),
        )
        .unwrap();
}

fn with_layer<F>(dir: &std::path::Path, layer_id: &str, f: F)
where
    F: FnOnce(&dyn Layer),
{
    let manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
    let stack = manager.build_layer_stack().unwrap();
    let layer = stack.get_layer(layer_id).unwrap();
    f(layer);
}

fn insert_node(layer: &dyn Layer, canonical_id: &str, name: &str, updated_at: Option<i64>) {
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
    props.insert("name".to_owned(), Value::String(name.into()));
    if let Some(updated_at) = updated_at {
        props.insert("updated_at".to_owned(), Value::Int64(updated_at));
    }
    layer.insert_node("Concept", props).unwrap();
}

#[test]
fn sync_imports_all_source_only_nodes() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");
    init_db(target.path(), "shared");

    with_layer(source.path(), "alice", |layer| {
        insert_node(layer, "go-1", "golang", Some(100));
        insert_node(layer, "rs-1", "rust", Some(200));
    });

    let report = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::SourceWins,
    })
    .unwrap();

    assert_eq!(report.scanned, 2);
    assert_eq!(report.imported, 2);
    assert_eq!(report.skipped, 0);

    with_layer(target.path(), "shared", |layer| {
        assert!(layer.node_by_canonical_id("go-1").unwrap().is_some());
        assert!(layer.node_by_canonical_id("rs-1").unwrap().is_some());
    });
}

#[test]
fn sync_errors_for_missing_layer() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");
    init_db(target.path(), "shared");

    let err = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("missing").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::SourceWins,
    })
    .unwrap_err();

    assert!(matches!(err, Error::LayerNotFound { .. }));
}

#[test]
fn source_wins_overwrites_target_version() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");
    init_db(target.path(), "shared");

    with_layer(source.path(), "alice", |layer| insert_node(layer, "n-1", "source", Some(200)));
    with_layer(target.path(), "shared", |layer| insert_node(layer, "n-1", "target", Some(100)));

    let report = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::SourceWins,
    })
    .unwrap();

    assert_eq!(report.imported, 1);
    assert_eq!(report.overwritten, 1);

    with_layer(target.path(), "shared", |layer| {
        let sg = layer.export_subgraph("n-1").unwrap();
        assert_eq!(sg.properties.get("name"), Some(&Value::String("source".into())));
    });
}

#[test]
fn target_wins_preserves_target_version() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");
    init_db(target.path(), "shared");

    with_layer(source.path(), "alice", |layer| insert_node(layer, "n-1", "source", Some(200)));
    with_layer(target.path(), "shared", |layer| insert_node(layer, "n-1", "target", Some(100)));

    let report = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::TargetWins,
    })
    .unwrap();

    assert_eq!(report.imported, 0);
    assert_eq!(report.skipped, 1);

    with_layer(target.path(), "shared", |layer| {
        let sg = layer.export_subgraph("n-1").unwrap();
        assert_eq!(sg.properties.get("name"), Some(&Value::String("target".into())));
    });
}

#[test]
fn newest_wins_uses_updated_at_and_ties_keep_target() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");
    init_db(target.path(), "shared");

    with_layer(source.path(), "alice", |layer| insert_node(layer, "newer", "source-newer", Some(300)));
    with_layer(target.path(), "shared", |layer| insert_node(layer, "newer", "target-older", Some(100)));
    with_layer(source.path(), "alice", |layer| insert_node(layer, "tie", "source-tie", Some(100)));
    with_layer(target.path(), "shared", |layer| insert_node(layer, "tie", "target-tie", Some(100)));

    let report = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::NewestWins,
    })
    .unwrap();

    assert_eq!(report.imported, 1);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.overwritten, 1);

    with_layer(target.path(), "shared", |layer| {
        let newer = layer.export_subgraph("newer").unwrap();
        assert_eq!(newer.properties.get("name"), Some(&Value::String("source-newer".into())));

        let tie = layer.export_subgraph("tie").unwrap();
        assert_eq!(tie.properties.get("name"), Some(&Value::String("target-tie".into())));
    });
}

#[test]
fn sync_imports_edges_after_all_nodes_exist() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");
    init_db(target.path(), "shared");

    with_layer(source.path(), "alice", |layer| {
        insert_node(layer, "a", "alpha", Some(100));
        insert_node(layer, "b", "beta", Some(100));
        layer.insert_edge("a", "b", "LINKS_TO", HashMap::new()).unwrap();
    });

    let report = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::SourceWins,
    })
    .unwrap();

    assert_eq!(report.edges_imported, 1);
    assert!(report.dropped_edges.is_empty());

    with_layer(target.path(), "shared", |layer| {
        let sg = layer.export_subgraph("a").unwrap();
        assert_eq!(sg.edges.len(), 1);
        assert_eq!(sg.edges[0].target_canonical_id, "b");
    });
}

#[test]
fn sync_skips_retired_source_nodes() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");
    init_db(target.path(), "shared");

    with_layer(source.path(), "alice", |layer| {
        insert_node(layer, "gone", "to-retire", Some(100));
        layer.remove_node("gone").unwrap();
    });

    let report = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::SourceWins,
    })
    .unwrap();

    assert_eq!(report.scanned, 0);

    with_layer(target.path(), "shared", |layer| {
        assert!(layer.node_by_canonical_id("gone").unwrap().is_none());
    });
}

#[test]
fn sync_errors_for_uninitialized_database() {
    let source = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    init_db(source.path(), "alice");

    let err = sync_local_layers(&SyncOptions {
        source_db_dir: source.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: target.path().to_path_buf(),
        target_layer: LayerId::new("shared").unwrap(),
        conflict: SyncConflictStrategy::SourceWins,
    })
    .unwrap_err();

    assert!(matches!(err, Error::UninitializedDatabase { .. }));
}

#[test]
fn sync_errors_for_same_database_directory() {
    let db = tempfile::tempdir().unwrap();
    init_db(db.path(), "alice");

    let err = sync_local_layers(&SyncOptions {
        source_db_dir: db.path().to_path_buf(),
        source_layer: LayerId::new("alice").unwrap(),
        target_db_dir: db.path().to_path_buf(),
        target_layer: LayerId::new("alice").unwrap(),
        conflict: SyncConflictStrategy::SourceWins,
    })
    .unwrap_err();

    assert!(matches!(err, Error::InvalidSyncEndpoints { .. }));
}

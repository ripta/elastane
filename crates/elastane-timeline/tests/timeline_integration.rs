use std::collections::HashMap;
use std::sync::Arc;

use elastane_core::{Layer, LayerId, Priority};
use elastane_layer::NamedGraphLayer;
use elastane_timeline::{ChangeAction, EntityKind, Timeline};
use grafeo::{Config, GrafeoDB, Value};

fn new_cdc_db() -> Arc<GrafeoDB> {
    Arc::new(GrafeoDB::with_config(Config::in_memory().with_cdc()).unwrap())
}

fn layer(db: &Arc<GrafeoDB>, name: &str, priority: i32) -> NamedGraphLayer {
    let id = LayerId::new(name).unwrap();
    NamedGraphLayer::new(Arc::clone(db), id, Priority::new(priority)).unwrap()
}

#[test]
fn record_after_node_insert() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);
    let tl = Timeline::new(Arc::clone(&db)).unwrap();

    // Insert a node via the layer.
    let mut props = HashMap::new();
    props.insert("canonical_id".to_string(), Value::from("int-node"));
    props.insert("name".to_string(), Value::from("Integration"));
    l.insert_node("Concept", props).unwrap();

    // Record the corresponding changelog entry.
    let entry = tl
        .record(
            "test-user",
            l.id(),
            ChangeAction::Create,
            EntityKind::Node,
            "int-node",
            None,
            Some(serde_json::json!({"name": "Integration"})),
        )
        .unwrap();

    assert_eq!(entry.id, 1);
    assert_eq!(entry.actor, "test-user");
    assert_eq!(entry.entity_id, "int-node");

    // Verify the changelog entry is persisted.
    let session = db.session();
    session.use_graph("_changelog");
    let result = session
        .execute("MATCH (n:ChangelogEntry) RETURN count(n)")
        .unwrap();

    let count = match result.rows().first().and_then(|row| row.first()) {
        Some(Value::Int64(n)) => *n,
        _ => 0,
    };
    assert_eq!(count, 1);
}

#[test]
fn record_populates_epoch_map() {
    let db = new_cdc_db();
    let tl = Timeline::new(Arc::clone(&db)).unwrap();
    let layer_id = LayerId::new("scratch").unwrap();

    assert!(tl.epoch_map().lock().unwrap().is_empty());

    tl.record(
        "user",
        &layer_id,
        ChangeAction::Create,
        EntityKind::Node,
        "n1",
        None,
        None,
    )
    .unwrap();

    let map = tl.epoch_map().lock().unwrap();
    assert!(!map.is_empty());
    assert!(map.latest().is_some());
}

#[test]
fn multiple_records_are_queryable() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);
    let tl = Timeline::new(Arc::clone(&db)).unwrap();

    // Record several entries.
    for i in 0..5 {
        let cid = format!("node-{i}");
        tl.record(
            "batch-user",
            l.id(),
            ChangeAction::Create,
            EntityKind::Node,
            &cid,
            None,
            None,
        )
        .unwrap();
    }

    // Query all changelog entries.
    let session = db.session();
    session.use_graph("_changelog");
    let result = session
        .execute("MATCH (n:ChangelogEntry) RETURN count(n)")
        .unwrap();

    let count = match result.rows().first().and_then(|row| row.first()) {
        Some(Value::Int64(n)) => *n,
        _ => 0,
    };
    assert_eq!(count, 5);
}

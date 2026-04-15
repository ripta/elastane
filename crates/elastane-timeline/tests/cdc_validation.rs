use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use elastane_core::{Layer, LayerId, Priority};
use elastane_layer::NamedGraphLayer;
use elastane_timeline::EpochTimestampMap;
use grafeo::{Config, GrafeoDB, Value};
use grafeo_common::types::EpochId;

fn new_cdc_db() -> Arc<GrafeoDB> {
    Arc::new(GrafeoDB::with_config(Config::in_memory().with_cdc()).unwrap())
}

fn layer(db: &Arc<GrafeoDB>, name: &str, priority: i32) -> NamedGraphLayer {
    let id = LayerId::new(name).unwrap();
    NamedGraphLayer::new(Arc::clone(db), id, Priority::new(priority)).unwrap()
}

/// Checks if a ChangeEvent's kind Debug representation matches the expected string.
fn kind_is(event: &impl std::fmt::Debug, expected: &str) -> bool {
    let debug = format!("{:?}", event);
    debug.contains(&format!("kind: {expected}"))
}

const ALL_START: EpochId = EpochId(0);
const ALL_END: EpochId = EpochId(u64::MAX);

#[test]
fn cdc_db_returns_current_epoch() {
    let db = new_cdc_db();
    let epoch = db.current_epoch();
    assert!(epoch.0 < 1_000_000);
}

#[test]
fn node_insert_produces_create_change_event() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);

    let mut props = HashMap::new();
    props.insert("canonical_id".to_string(), Value::from("node-1"));
    props.insert("name".to_string(), Value::from("Alice"));
    l.insert_node("Person", props).unwrap();

    let changes = db.changes_between(ALL_START, ALL_END).unwrap();
    assert!(!changes.is_empty(), "expected at least one change event");

    let create_events: Vec<_> = changes
        .iter()
        .filter(|e| kind_is(e, "Create") && e.entity_id.is_node())
        .collect();
    assert!(
        !create_events.is_empty(),
        "expected a Create event for a node"
    );

    // Node Create events come in pairs: a bare Create (labels only, no properties)
    // followed by an Update that populates properties. Verify the pattern.
    let events_with_after: Vec<_> = changes
        .iter()
        .filter(|e| {
            e.entity_id.is_node()
                && e.after
                    .as_ref()
                    .map_or(false, |p| p.contains_key("canonical_id"))
        })
        .collect();
    assert!(
        !events_with_after.is_empty(),
        "at least one event should have canonical_id in its after snapshot"
    );
}

#[test]
fn node_property_update_produces_update_event() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);

    let mut props = HashMap::new();
    props.insert("canonical_id".to_string(), Value::from("node-u"));
    props.insert("name".to_string(), Value::from("Bob"));
    l.insert_node("Person", props).unwrap();

    l.execute_query(
        "MATCH (n:Person WHERE n.canonical_id = 'node-u') SET n.name = 'Robert'",
    )
    .unwrap();

    let changes = db.changes_between(ALL_START, ALL_END).unwrap();
    let update_events: Vec<_> = changes
        .iter()
        .filter(|e| kind_is(e, "Update") && e.entity_id.is_node())
        .collect();
    assert!(
        !update_events.is_empty(),
        "expected an Update event for node property change"
    );

    let has_both = update_events
        .iter()
        .any(|e| e.before.is_some() && e.after.is_some());
    assert!(
        has_both,
        "Update events should have before and after snapshots"
    );
}

#[test]
fn soft_delete_produces_update_not_delete() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);

    let mut props = HashMap::new();
    props.insert("canonical_id".to_string(), Value::from("node-d"));
    props.insert("name".to_string(), Value::from("Charlie"));
    l.insert_node("Person", props).unwrap();

    l.remove_node("node-d").unwrap();

    let changes = db.changes_between(ALL_START, ALL_END).unwrap();

    let delete_events: Vec<_> = changes.iter().filter(|e| kind_is(e, "Delete")).collect();
    assert!(
        delete_events.is_empty(),
        "soft-delete should NOT produce a Delete event"
    );

    let retired_updates: Vec<_> = changes
        .iter()
        .filter(|e| {
            kind_is(e, "Update")
                && e.entity_id.is_node()
                && e.after
                    .as_ref()
                    .map_or(false, |p| p.contains_key("retired_at"))
        })
        .collect();
    assert!(
        !retired_updates.is_empty(),
        "soft-delete should produce an Update event with retired_at"
    );
}

#[test]
fn edge_insert_produces_create_event() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);

    let mut props_a = HashMap::new();
    props_a.insert("canonical_id".to_string(), Value::from("edge-a"));
    l.insert_node("Person", props_a).unwrap();

    let mut props_b = HashMap::new();
    props_b.insert("canonical_id".to_string(), Value::from("edge-b"));
    l.insert_node("Person", props_b).unwrap();

    l.insert_edge("edge-a", "edge-b", "KNOWS", HashMap::new())
        .unwrap();

    let changes = db.changes_between(ALL_START, ALL_END).unwrap();
    let edge_creates: Vec<_> = changes
        .iter()
        .filter(|e| {
            kind_is(e, "Create") && !e.entity_id.is_node() && !e.entity_id.is_triple()
        })
        .collect();
    assert!(
        !edge_creates.is_empty(),
        "expected a Create event for the edge"
    );

    let event = &edge_creates[0];
    assert_eq!(
        event.edge_type.as_deref(),
        Some("KNOWS"),
        "edge Create event should include the edge type"
    );
}

#[test]
fn change_events_have_monotonic_epochs() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);

    let mut props = HashMap::new();
    props.insert("canonical_id".to_string(), Value::from("mono-1"));
    props.insert("name".to_string(), Value::from("First"));
    l.insert_node("Concept", props).unwrap();

    let mut props2 = HashMap::new();
    props2.insert("canonical_id".to_string(), Value::from("mono-2"));
    props2.insert("name".to_string(), Value::from("Second"));
    l.insert_node("Concept", props2).unwrap();

    l.execute_query(
        "MATCH (n:Concept WHERE n.canonical_id = 'mono-1') SET n.name = 'Updated'",
    )
    .unwrap();

    let changes = db.changes_between(ALL_START, ALL_END).unwrap();
    assert!(
        changes.len() >= 3,
        "expected at least 3 events, got {}",
        changes.len()
    );

    for window in changes.windows(2) {
        assert!(
            window[0].epoch <= window[1].epoch,
            "epochs should be non-decreasing: {:?} > {:?}",
            window[0].epoch,
            window[1].epoch,
        );
    }
}

#[test]
fn changes_between_scoped_to_epoch_range() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);

    let mut props = HashMap::new();
    props.insert("canonical_id".to_string(), Value::from("scoped-1"));
    l.insert_node("Node", props).unwrap();

    let wide = db.changes_between(ALL_START, ALL_END).unwrap();
    assert!(!wide.is_empty());

    let empty = db
        .changes_between(EpochId(u64::MAX - 1), EpochId(u64::MAX))
        .unwrap();
    assert!(empty.is_empty(), "far-future epoch range should be empty");
}

#[test]
fn epoch_map_integrates_with_cdc() {
    let db = new_cdc_db();
    let l = layer(&db, "scratch", 0);

    let mut epoch_map = EpochTimestampMap::new();

    // Record epoch-timestamp before mutation.
    let t1 = SystemTime::now();
    let e1 = db.current_epoch().0;
    epoch_map.record(e1, t1);

    // Perform a mutation.
    let mut props = HashMap::new();
    props.insert("canonical_id".to_string(), Value::from("int-1"));
    props.insert("name".to_string(), Value::from("Integration"));
    l.insert_node("Test", props).unwrap();

    // Discover the max epoch from CDC events.
    let changes = db.changes_between(ALL_START, ALL_END).unwrap();
    assert!(!changes.is_empty());
    let max_epoch = changes.iter().map(|e| e.epoch.0).max().unwrap();

    let t2 = SystemTime::now();
    epoch_map.record(max_epoch, t2);

    // Convert time range to epoch range.
    let range = epoch_map
        .epoch_range_for_time_range(t1, t2)
        .unwrap()
        .expect("should find epochs in range");

    // Use the mapped epoch range with changes_between.
    let scoped = db
        .changes_between(EpochId(range.0), EpochId(range.1))
        .unwrap();
    assert!(
        !scoped.is_empty(),
        "changes_between with mapped epoch range should return events"
    );
}

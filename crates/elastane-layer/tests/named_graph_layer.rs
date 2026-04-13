use std::collections::HashMap;
use std::sync::Arc;

use grafeo::GrafeoDB;

use elastane_core::{Layer, LayerId, Priority};
use elastane_layer::NamedGraphLayer;

fn new_db() -> Arc<GrafeoDB> {
    Arc::new(GrafeoDB::new_in_memory())
}

fn layer(db: &Arc<GrafeoDB>, name: &str, priority: i32) -> NamedGraphLayer {
    let id = LayerId::new(name).unwrap();
    NamedGraphLayer::new(Arc::clone(db), id, Priority::new(priority)).unwrap()
}

// ── Send + Sync compile-time check ──────────────────────────────

fn _assert_send_sync<T: Send + Sync>() {}

#[test]
fn named_graph_layer_is_send_sync() {
    _assert_send_sync::<NamedGraphLayer>();
}

// ── Basic creation ──────────────────────────────────────────────

#[test]
fn id_and_priority_are_correct() {
    let db = new_db();
    let layer = layer(&db, "alice", 5);

    assert_eq!(layer.id().as_str(), "alice");
    assert_eq!(layer.priority().value(), 5);
}

#[test]
fn creating_same_graph_twice_succeeds() {
    let db = new_db();
    let _a = layer(&db, "shared", 0);
    let _b = layer(&db, "shared", 1);
}

// ── Graph isolation ─────────────────────────────────────────────

#[test]
fn inserts_are_isolated_between_layers() {
    let db = new_db();
    let a = layer(&db, "alpha", 0);
    let b = layer(&db, "beta", 0);

    a.insert("INSERT (:Person {name: 'Alix'})").unwrap();

    assert_eq!(a.node_count().unwrap(), 1);
    assert_eq!(b.node_count().unwrap(), 0);
}

// ── node_count ──────────────────────────────────────────────────

#[test]
fn node_count_reflects_inserts() {
    let db = new_db();
    let l = layer(&db, "counts", 0);

    assert_eq!(l.node_count().unwrap(), 0);

    l.insert("INSERT (:A {canonical_id: 'a1'})").unwrap();
    l.insert("INSERT (:B {canonical_id: 'b1'})").unwrap();

    assert_eq!(l.node_count().unwrap(), 2);
}

// ── nodes_by_label ──────────────────────────────────────────────

#[test]
fn nodes_by_label_returns_matching_nodes() {
    let db = new_db();
    let l = layer(&db, "labels", 0);

    l.insert("INSERT (:Person {name: 'Alix'})").unwrap();
    l.insert("INSERT (:Person {name: 'Gus'})").unwrap();
    l.insert("INSERT (:Animal {species: 'Cat'})").unwrap();

    let result = l.nodes_by_label("Person").unwrap();
    assert_eq!(result.row_count(), 2);

    let result = l.nodes_by_label("Animal").unwrap();
    assert_eq!(result.row_count(), 1);

    let result = l.nodes_by_label("Missing").unwrap();
    assert_eq!(result.row_count(), 0);
}

// ── node_by_canonical_id ────────────────────────────────────────

#[test]
fn node_by_canonical_id_finds_existing() {
    let db = new_db();
    let l = layer(&db, "canonical", 0);

    l.insert("INSERT (:Concept {canonical_id: 'c-001', title: 'Rust'})")
        .unwrap();

    let result = l.node_by_canonical_id("c-001").unwrap();
    assert!(result.is_some());
    assert_eq!(result.unwrap().row_count(), 1);
}

#[test]
fn node_by_canonical_id_returns_none_for_missing() {
    let db = new_db();
    let l = layer(&db, "canonical_miss", 0);

    let result = l.node_by_canonical_id("does-not-exist").unwrap();
    assert!(result.is_none());
}

// ── list_canonical_ids ──────────────────────────────────────────

#[test]
fn list_canonical_ids_returns_all_ids() {
    let db = new_db();
    let l = layer(&db, "list_ids", 0);

    l.insert("INSERT (:A {canonical_id: 'id-1'})").unwrap();
    l.insert("INSERT (:B {canonical_id: 'id-2'})").unwrap();
    l.insert("INSERT (:C {name: 'no-canonical-id'})").unwrap();

    let mut ids = l.list_canonical_ids().unwrap();
    ids.sort();

    assert_eq!(ids, vec!["id-1", "id-2"]);
}

// ── execute_query / execute_query_with_params ───────────────────

#[test]
fn execute_query_runs_gql() {
    let db = new_db();
    let l = layer(&db, "raw_query", 0);

    l.insert("INSERT (:Item {val: 42})").unwrap();

    let result = l.execute_query("MATCH (n:Item) RETURN n.val").unwrap();
    assert_eq!(result.row_count(), 1);
}

#[test]
fn execute_query_with_params_works() {
    let db = new_db();
    let l = layer(&db, "params_query", 0);

    l.insert("INSERT (:Item {name: 'widget'})").unwrap();
    l.insert("INSERT (:Item {name: 'gadget'})").unwrap();

    let mut params = HashMap::new();
    params.insert("target".to_owned(), grafeo::Value::String("widget".into()));

    let result = l
        .execute_query_with_params("MATCH (n:Item {name: $target}) RETURN n", params)
        .unwrap();
    assert_eq!(result.row_count(), 1);
}

// ── Concurrent sessions (validation task) ───────────────────────

#[test]
fn concurrent_reads_from_different_threads() {
    let db = new_db();
    let l = layer(&db, "concurrent_read", 0);

    // Seed data from the main thread.
    for i in 0..10 {
        l.insert(&format!("INSERT (:N {{idx: {i}}})")).unwrap();
    }

    let l = Arc::new(l);
    let mut handles = vec![];

    for _ in 0..4 {
        let l2 = Arc::clone(&l);
        handles.push(std::thread::spawn(move || l2.node_count().unwrap()));
    }

    for h in handles {
        assert_eq!(h.join().unwrap(), 10);
    }
}

// ── insert_node ────────────────────────────────────────────────

#[test]
fn insert_node_persists_with_correct_label_and_properties() {
    let db = new_db();
    let l = layer(&db, "insert_node", 0);

    let mut props = HashMap::new();
    props.insert(
        "canonical_id".to_owned(),
        grafeo::Value::String("n-001".into()),
    );
    props.insert("title".to_owned(), grafeo::Value::String("Rust".into()));

    let cid = l.insert_node("Concept", props).unwrap();
    assert_eq!(cid, "n-001");

    let result = l.node_by_canonical_id("n-001").unwrap();
    assert!(result.is_some());

    let result = l.nodes_by_label("Concept").unwrap();
    assert_eq!(result.row_count(), 1);
}

#[test]
fn insert_node_requires_canonical_id() {
    let db = new_db();
    let l = layer(&db, "insert_node_no_cid", 0);

    let mut props = HashMap::new();
    props.insert("title".to_owned(), grafeo::Value::String("Orphan".into()));

    let result = l.insert_node("Thing", props);
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("canonical_id"));
}

#[test]
fn insert_node_is_isolated_between_layers() {
    let db = new_db();
    let a = layer(&db, "iso_a", 0);
    let b = layer(&db, "iso_b", 0);

    let mut props = HashMap::new();
    props.insert(
        "canonical_id".to_owned(),
        grafeo::Value::String("x-1".into()),
    );

    a.insert_node("Item", props).unwrap();

    assert_eq!(a.node_count().unwrap(), 1);
    assert_eq!(b.node_count().unwrap(), 0);
}

// ── insert_edge ────────────────────────────────────────────────

#[test]
fn insert_edge_connects_two_nodes() {
    let db = new_db();
    let l = layer(&db, "insert_edge", 0);

    l.insert("INSERT (:Person {canonical_id: 'p-1', name: 'Alice'})")
        .unwrap();
    l.insert("INSERT (:Person {canonical_id: 'p-2', name: 'Bob'})")
        .unwrap();

    l.insert_edge("p-1", "p-2", "KNOWS", HashMap::new())
        .unwrap();

    let result = l
        .execute_query("MATCH (a)-[:KNOWS]->(b) RETURN a.name, b.name")
        .unwrap();
    assert_eq!(result.row_count(), 1);
}

#[test]
fn insert_edge_with_properties() {
    let db = new_db();
    let l = layer(&db, "edge_props", 0);

    l.insert("INSERT (:Node {canonical_id: 'a'})").unwrap();
    l.insert("INSERT (:Node {canonical_id: 'b'})").unwrap();

    let mut props = HashMap::new();
    props.insert("weight".to_owned(), grafeo::Value::Int64(42));

    l.insert_edge("a", "b", "LINKS_TO", props).unwrap();

    let result = l
        .execute_query("MATCH ()-[r:LINKS_TO]->() RETURN r.weight")
        .unwrap();
    assert_eq!(result.row_count(), 1);
}

// ── remove_node (soft delete) ──────────────────────────────────

#[test]
fn remove_node_sets_retired_at() {
    let db = new_db();
    let l = layer(&db, "remove_node", 0);

    l.insert("INSERT (:Item {canonical_id: 'rm-1', title: 'Gone'})")
        .unwrap();

    let removed = l.remove_node("rm-1").unwrap();
    assert!(removed);

    // Node is invisible to read methods.
    assert!(l.node_by_canonical_id("rm-1").unwrap().is_none());
    assert_eq!(l.node_count().unwrap(), 0);

    // But the node still exists with retired_at set.
    let result = l
        .execute_query("MATCH (n {canonical_id: 'rm-1'}) RETURN n.retired_at")
        .unwrap();
    assert_eq!(result.row_count(), 1);
}

#[test]
fn remove_node_returns_false_for_missing() {
    let db = new_db();
    let l = layer(&db, "remove_miss", 0);

    let removed = l.remove_node("does-not-exist").unwrap();
    assert!(!removed);
}

#[test]
fn removed_node_excluded_from_counts_and_lists() {
    let db = new_db();
    let l = layer(&db, "remove_filter", 0);

    l.insert("INSERT (:A {canonical_id: 'keep-1'})").unwrap();
    l.insert("INSERT (:A {canonical_id: 'drop-1'})").unwrap();

    assert_eq!(l.node_count().unwrap(), 2);
    assert_eq!(l.list_canonical_ids().unwrap().len(), 2);

    l.remove_node("drop-1").unwrap();

    assert_eq!(l.node_count().unwrap(), 1);

    let ids = l.list_canonical_ids().unwrap();
    assert_eq!(ids, vec!["keep-1"]);

    let result = l.nodes_by_label("A").unwrap();
    assert_eq!(result.row_count(), 1);
}

// ── list_graphs reflects created layers ─────────────────────────

#[test]
fn list_graphs_includes_layer_graphs() {
    let db = new_db();
    let _a = layer(&db, "gamma", 0);
    let _b = layer(&db, "delta", 0);

    let graphs = db.list_graphs();
    assert!(graphs.contains(&"gamma".to_owned()));
    assert!(graphs.contains(&"delta".to_owned()));
}

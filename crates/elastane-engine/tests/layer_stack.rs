use std::collections::HashMap;
use std::sync::Arc;

use grafeo::{GrafeoDB, Value};

use elastane_core::{Layer, LayerId, Priority};
use elastane_engine::LayerStack;
use elastane_layer::NamedGraphLayer;

fn new_db() -> Arc<GrafeoDB> {
    Arc::new(GrafeoDB::new_in_memory())
}

fn layer(db: &Arc<GrafeoDB>, name: &str, priority: i32) -> NamedGraphLayer {
    let id = LayerId::new(name).unwrap();
    NamedGraphLayer::new(Arc::clone(db), id, Priority::new(priority)).unwrap()
}

/// Builds a stack with "shared" (priority=0) and "private" (priority=10).
fn build_stack(db: &Arc<GrafeoDB>) -> LayerStack {
    let mut stack = LayerStack::new();
    stack.add_layer(Box::new(layer(db, "shared", 0)));
    stack.add_layer(Box::new(layer(db, "private", 10)));
    stack
}

/// Inserts a node into a layer via the Layer trait.
fn insert_node(layer: &dyn Layer, canonical_id: &str, label: &str) {
    let mut props = HashMap::new();
    props.insert(
        "canonical_id".to_owned(),
        Value::String(canonical_id.into()),
    );
    props.insert("name".to_owned(), Value::String("test-node".into()));
    layer.insert_node(label, props).unwrap();
}

// ── Promote tests ────────────────────────────────────────────────

#[test]
fn promote_copies_node_to_target() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "node-1", "Concept");

    let result = stack
        .promote("node-1", "private", "shared", "alice")
        .unwrap();
    assert_eq!(result.canonical_id, "node-1");

    // Node exists in target.
    let shared = stack.get_layer("shared").unwrap();
    assert!(shared.node_by_canonical_id("node-1").unwrap().is_some());

    // Node still exists in source (copy semantics).
    assert!(private.node_by_canonical_id("node-1").unwrap().is_some());
}

#[test]
fn promote_sets_provenance_fields() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "node-2", "Concept");

    stack
        .promote("node-2", "private", "shared", "alice")
        .unwrap();

    let shared = stack.get_layer("shared").unwrap();
    let subgraph = shared.export_subgraph("node-2").unwrap();

    let props = &subgraph.properties;
    assert_eq!(
        props.get("_provenance_origin_layer"),
        Some(&Value::String("private".into()))
    );
    assert_eq!(
        props.get("_provenance_promoted_from"),
        Some(&Value::String("private".into()))
    );
    assert_eq!(
        props.get("_provenance_promoted_by"),
        Some(&Value::String("alice".into()))
    );
    assert!(props.contains_key("_provenance_transferred_at"));
    assert!(props.contains_key("_provenance_created_at"));
    assert_eq!(
        props.get("_provenance_created_by"),
        Some(&Value::String("alice".into()))
    );
    // Demotion fields should not be present.
    assert!(!props.contains_key("_provenance_demoted_from"));
    assert!(!props.contains_key("_provenance_demoted_by"));
}

#[test]
fn promote_wrong_direction_errors() {
    let db = new_db();
    let stack = build_stack(&db);

    let shared = stack.get_layer("shared").unwrap();
    insert_node(shared, "node-3", "Concept");

    let err = stack
        .promote("node-3", "shared", "private", "alice")
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid transfer direction"), "got: {msg}");
}

#[test]
fn promote_nonexistent_source_layer_errors() {
    let db = new_db();
    let stack = build_stack(&db);

    let err = stack
        .promote("node-4", "nonexistent", "shared", "alice")
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("layer not found in stack"), "got: {msg}");
}

#[test]
fn promote_nonexistent_target_layer_errors() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "node-5", "Concept");

    let err = stack
        .promote("node-5", "private", "nonexistent", "alice")
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("layer not found in stack"), "got: {msg}");
}

#[test]
fn promote_nonexistent_node_errors() {
    let db = new_db();
    let stack = build_stack(&db);

    let err = stack
        .promote("no-such-node", "private", "shared", "alice")
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("node not found"), "got: {msg}");
}

#[test]
fn promote_reports_dropped_edges() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "src-node", "Concept");
    insert_node(private, "tgt-node", "Concept");
    private
        .insert_edge("src-node", "tgt-node", "RELATES_TO", HashMap::new())
        .unwrap();

    // Target node does not exist in "shared", so edge should be dropped.
    let result = stack
        .promote("src-node", "private", "shared", "alice")
        .unwrap();
    assert_eq!(result.edges_imported, 0);
    assert_eq!(result.dropped_edges.len(), 1);
    assert_eq!(result.dropped_edges[0].0, "tgt-node");
    assert_eq!(result.dropped_edges[0].1, "RELATES_TO");
}

#[test]
fn promote_imports_edges_to_existing_targets() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "a", "Concept");
    insert_node(private, "b", "Concept");
    private
        .insert_edge("a", "b", "LINKS_TO", HashMap::new())
        .unwrap();

    // Pre-create target "b" in shared so edge can be imported.
    let shared = stack.get_layer("shared").unwrap();
    insert_node(shared, "b", "Concept");

    let result = stack.promote("a", "private", "shared", "alice").unwrap();
    assert_eq!(result.edges_imported, 1);
    assert!(result.dropped_edges.is_empty());
}

// ── Demote tests ─────────────────────────────────────────────────

#[test]
fn demote_copies_node_to_target() {
    let db = new_db();
    let stack = build_stack(&db);

    let shared = stack.get_layer("shared").unwrap();
    insert_node(shared, "node-d1", "Concept");

    let result = stack
        .demote("node-d1", "shared", "private", "bob")
        .unwrap();
    assert_eq!(result.canonical_id, "node-d1");

    // Node exists in target.
    let private = stack.get_layer("private").unwrap();
    assert!(private.node_by_canonical_id("node-d1").unwrap().is_some());

    // Node still exists in source.
    assert!(shared.node_by_canonical_id("node-d1").unwrap().is_some());
}

#[test]
fn demote_sets_provenance_fields() {
    let db = new_db();
    let stack = build_stack(&db);

    let shared = stack.get_layer("shared").unwrap();
    insert_node(shared, "node-d2", "Concept");

    stack
        .demote("node-d2", "shared", "private", "bob")
        .unwrap();

    let private = stack.get_layer("private").unwrap();
    let subgraph = private.export_subgraph("node-d2").unwrap();

    let props = &subgraph.properties;
    assert_eq!(
        props.get("_provenance_origin_layer"),
        Some(&Value::String("shared".into()))
    );
    assert_eq!(
        props.get("_provenance_demoted_from"),
        Some(&Value::String("shared".into()))
    );
    assert_eq!(
        props.get("_provenance_demoted_by"),
        Some(&Value::String("bob".into()))
    );
    assert!(props.contains_key("_provenance_transferred_at"));
    // Promotion fields should not be present.
    assert!(!props.contains_key("_provenance_promoted_from"));
    assert!(!props.contains_key("_provenance_promoted_by"));
}

#[test]
fn demote_wrong_direction_errors() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "node-d3", "Concept");

    let err = stack
        .demote("node-d3", "private", "shared", "bob")
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("invalid transfer direction"), "got: {msg}");
}

#[test]
fn demote_reports_dropped_edges() {
    let db = new_db();
    let stack = build_stack(&db);

    let shared = stack.get_layer("shared").unwrap();
    insert_node(shared, "d-src", "Concept");
    insert_node(shared, "d-tgt", "Concept");
    shared
        .insert_edge("d-src", "d-tgt", "DEPENDS_ON", HashMap::new())
        .unwrap();

    // Target does not exist in "private", so edge should be dropped.
    let result = stack
        .demote("d-src", "shared", "private", "bob")
        .unwrap();
    assert_eq!(result.edges_imported, 0);
    assert_eq!(result.dropped_edges.len(), 1);
    assert_eq!(result.dropped_edges[0].0, "d-tgt");
    assert_eq!(result.dropped_edges[0].1, "DEPENDS_ON");
}

// ── Transaction safety tests ────────────────────────────────────

#[test]
fn double_promote_succeeds() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "dp-1", "Concept");

    let r1 = stack.promote("dp-1", "private", "shared", "alice").unwrap();
    assert_eq!(r1.canonical_id, "dp-1");

    // Second promotion of the same node should also succeed.
    let r2 = stack.promote("dp-1", "private", "shared", "alice").unwrap();
    assert_eq!(r2.canonical_id, "dp-1");

    let shared = stack.get_layer("shared").unwrap();
    assert!(shared.node_by_canonical_id("dp-1").unwrap().is_some());
}

#[test]
fn promote_then_demote_roundtrip_preserves_data() {
    let db = new_db();
    let mut stack = LayerStack::new();
    stack.add_layer(Box::new(layer(&db, "shared", 0)));
    stack.add_layer(Box::new(layer(&db, "private_a", 10)));
    stack.add_layer(Box::new(layer(&db, "private_b", 20)));

    // Insert in private_a and promote to shared.
    let pa = stack.get_layer("private_a").unwrap();
    insert_node(pa, "rt-1", "Concept");

    stack
        .promote("rt-1", "private_a", "shared", "alice")
        .unwrap();

    // Demote from shared to private_b.
    stack
        .demote("rt-1", "shared", "private_b", "bob")
        .unwrap();

    // Node exists in all three layers.
    assert!(
        stack
            .get_layer("private_a")
            .unwrap()
            .node_by_canonical_id("rt-1")
            .unwrap()
            .is_some()
    );
    assert!(
        stack
            .get_layer("shared")
            .unwrap()
            .node_by_canonical_id("rt-1")
            .unwrap()
            .is_some()
    );
    assert!(
        stack
            .get_layer("private_b")
            .unwrap()
            .node_by_canonical_id("rt-1")
            .unwrap()
            .is_some()
    );

    // Demoted copy carries demotion provenance from the latest transfer.
    let pb = stack.get_layer("private_b").unwrap();
    let sg = pb.export_subgraph("rt-1").unwrap();
    let props = &sg.properties;
    assert_eq!(
        props.get("_provenance_demoted_from"),
        Some(&Value::String("shared".into()))
    );
    assert_eq!(
        props.get("_provenance_demoted_by"),
        Some(&Value::String("bob".into()))
    );
    // The promoted_from field is inherited from the shared-layer copy's
    // properties (set during the first promote). import_subgraph merges
    // exported properties with the new provenance, so both are present.
    assert_eq!(
        props.get("_provenance_promoted_from"),
        Some(&Value::String("private_a".into()))
    );
}

#[test]
fn promote_after_edge_target_retired() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "ret-a", "Concept");
    insert_node(private, "ret-b", "Concept");
    private
        .insert_edge("ret-a", "ret-b", "LINKS_TO", HashMap::new())
        .unwrap();

    // Soft-delete the edge target.
    private.remove_node("ret-b").unwrap();

    // Promote the source node. The edge to the retired target should be
    // excluded at export time, so no dropped edges are reported either.
    let result = stack
        .promote("ret-a", "private", "shared", "alice")
        .unwrap();
    assert_eq!(result.edges_imported, 0);
    assert!(result.dropped_edges.is_empty());
}

#[test]
fn promote_retired_node_errors() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "gone-1", "Concept");
    private.remove_node("gone-1").unwrap();

    let err = stack
        .promote("gone-1", "private", "shared", "alice")
        .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("node not found"), "got: {msg}");
}

#[test]
fn concurrent_promotions_from_different_sources() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    for i in 0..8 {
        insert_node(private, &format!("cp-{i}"), "Concept");
    }

    std::thread::scope(|s| {
        for i in 0..8 {
            let stack = &stack;
            s.spawn(move || {
                stack
                    .promote(&format!("cp-{i}"), "private", "shared", "alice")
                    .unwrap();
            });
        }
    });

    let shared = stack.get_layer("shared").unwrap();
    for i in 0..8 {
        assert!(
            shared
                .node_by_canonical_id(&format!("cp-{i}"))
                .unwrap()
                .is_some(),
            "cp-{i} missing from shared"
        );
    }
}

#[test]
fn concurrent_promote_same_node() {
    let db = new_db();
    let stack = build_stack(&db);

    let private = stack.get_layer("private").unwrap();
    insert_node(private, "race-1", "Concept");

    std::thread::scope(|s| {
        for _ in 0..4 {
            let stack = &stack;
            s.spawn(move || {
                stack
                    .promote("race-1", "private", "shared", "alice")
                    .unwrap();
            });
        }
    });

    let shared = stack.get_layer("shared").unwrap();
    assert!(shared.node_by_canonical_id("race-1").unwrap().is_some());

    // Provenance should be valid regardless of which thread won.
    let sg = shared.export_subgraph("race-1").unwrap();
    assert_eq!(
        sg.properties.get("_provenance_origin_layer"),
        Some(&Value::String("private".into()))
    );
}

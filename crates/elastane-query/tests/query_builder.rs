use std::collections::HashMap;
use std::sync::Arc;

use grafeo::{GrafeoDB, Value};

use elastane_core::{Layer, LayerId, Priority};
use elastane_layer::NamedGraphLayer;
use elastane_query::{Expr, Query};

fn new_layer(name: &str) -> NamedGraphLayer {
    let db = Arc::new(GrafeoDB::new_in_memory());
    let id = LayerId::new(name).unwrap();
    NamedGraphLayer::new(db, id, Priority::new(0)).unwrap()
}

fn insert_concept(layer: &dyn Layer, cid: &str, name: &str) {
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(cid.into()));
    props.insert("name".to_owned(), Value::String(name.into()));
    layer.insert_node("Concept", props).unwrap();
}

// ── Match queries against a real GrafeoDB ────────────────────────

#[test]
fn match_nodes_returns_results() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");

    let q = Query::match_nodes("Concept")
        .returning(&["n.canonical_id", "n.name"])
        .build()
        .unwrap();

    let result = layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();
    assert_eq!(result.rows().len(), 2);
}

#[test]
fn match_by_canonical_id_returns_one() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");

    let q = Query::match_by_canonical_id("c-1")
        .returning(&["n.name"])
        .build()
        .unwrap();

    let result = layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();
    assert_eq!(result.rows().len(), 1);
    assert_eq!(result.rows()[0][0], Value::String("Alpha".into()));
}

#[test]
fn match_nodes_excludes_retired() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");
    layer.remove_node("c-1").unwrap();

    let q = Query::match_nodes("Concept")
        .returning(&["n.canonical_id"])
        .build()
        .unwrap();

    let result = layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();
    assert_eq!(result.rows().len(), 1);
    assert_eq!(result.rows()[0][0], Value::String("c-2".into()));
}

#[test]
fn match_nodes_include_retired_returns_all() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");
    layer.remove_node("c-1").unwrap();

    let q = Query::match_nodes("Concept")
        .include_retired()
        .returning(&["n.canonical_id"])
        .build()
        .unwrap();

    let result = layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();
    assert_eq!(result.rows().len(), 2);
}

#[test]
fn count_query() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");
    insert_concept(&layer, "c-3", "Gamma");

    let q = Query::match_nodes("Concept")
        .returning(&["count(n)"])
        .build()
        .unwrap();

    let result = layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();
    assert_eq!(result.rows()[0][0], Value::Int64(3));
}

// ── Insert queries ───────────────────────────────────────────────

#[test]
fn insert_node_via_builder() {
    let layer = new_layer("test");

    let q = Query::insert_node(
        "Concept",
        vec![
            ("canonical_id".to_owned(), Value::String("c-1".into())),
            ("name".to_owned(), Value::String("Built".into())),
        ],
    )
    .build()
    .unwrap();

    layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();

    let found = layer.node_by_canonical_id("c-1").unwrap();
    assert!(found.is_some());
}

#[test]
fn insert_edge_via_builder() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");

    let q = Query::insert_edge("c-1", "c-2", "RELATED_TO")
        .build()
        .unwrap();

    layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();

    // Verify edge exists by querying the path.
    let verify = Query::match_path_by_canonical_id("a", "c-1")
        .edge_to(None, "RELATED_TO")
        .node("b", None)
        .include_retired()
        .returning(&["b.canonical_id"])
        .build()
        .unwrap();

    let result = layer
        .execute_query_with_params(&verify.gql, verify.params)
        .unwrap();
    assert_eq!(result.rows().len(), 1);
    assert_eq!(result.rows()[0][0], Value::String("c-2".into()));
}

#[test]
fn insert_edge_with_props_via_builder() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");

    let q = Query::insert_edge("c-1", "c-2", "LINKS_TO")
        .with_edge_props(vec![("weight".to_owned(), Value::Int64(42))])
        .build()
        .unwrap();

    layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();

    // Verify edge and its property.
    let verify = layer
        .execute_query_with_params(
            "MATCH (a {canonical_id: $cid})-[r:LINKS_TO]->(b) RETURN r.weight",
            HashMap::from([("cid".to_owned(), Value::String("c-1".into()))]),
        )
        .unwrap();
    assert_eq!(verify.rows().len(), 1);
    assert_eq!(verify.rows()[0][0], Value::Int64(42));
}

// ── Match-set queries ────────────────────────────────────────────

#[test]
fn match_set_updates_property() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");

    let q = Query::match_set("c-1")
        .set("retired_at", Value::Int64(1_700_000_000_000))
        .build()
        .unwrap();

    layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();

    // Node should be "retired" — node_by_canonical_id excludes retired.
    let found = layer.node_by_canonical_id("c-1").unwrap();
    assert!(found.is_none());
}

// ── Raw passthrough ──────────────────────────────────────────────

#[test]
fn raw_passthrough_executes() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");

    let q = Query::raw("MATCH (n:Concept) RETURN n.name").build().unwrap();

    let result = layer.execute_query(&q.gql).unwrap();
    assert_eq!(result.rows().len(), 1);
    assert_eq!(result.rows()[0][0], Value::String("Alpha".into()));
}

// ── Where expressions ────────────────────────────────────────────

#[test]
fn where_is_not_null_filter() {
    let layer = new_layer("test");
    insert_concept(&layer, "c-1", "Alpha");
    insert_concept(&layer, "c-2", "Beta");

    // Match all nodes where canonical_id IS NOT NULL (should match both).
    let q = Query::match_nodes("Concept")
        .where_expr(Expr::IsNotNull("n.canonical_id".into()))
        .returning(&["n.canonical_id"])
        .build()
        .unwrap();

    let result = layer
        .execute_query_with_params(&q.gql, q.params)
        .unwrap();
    assert_eq!(result.rows().len(), 2);
}

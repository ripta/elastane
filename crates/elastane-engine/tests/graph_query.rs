//! Verifies the node-centric structural traversal behind `graph neighbors` and
//! `graph path`: multihop reach and depth cutoff, the `retired_at` filter on
//! every hop, `entity_type`/`relation_type` operator filters, shortest-path
//! reconstruction and bounds, and cross-layer min-depth merge.

use std::collections::HashMap;

use grafeo::Value;

use elastane_core::{Layer, LayerId, Priority};
use elastane_engine::{AggregateDirection, LayerStack};
use elastane_layer::SeparateDbLayer;

const LAYER: &str = "team";

fn build_stack() -> LayerStack {
    let mut stack = LayerStack::new();
    let id = LayerId::new(LAYER).unwrap();
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(id, Priority::new(5))));
    stack
}

fn layer<'a>(stack: &'a LayerStack, id: &str) -> &'a dyn Layer {
    stack.get_layer(id).unwrap()
}

fn insert_entity(stack: &LayerStack, layer_id: &str, cid: &str, name: &str, entity_type: &str) {
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(cid.into()));
    props.insert("name".to_owned(), Value::String(name.into()));
    props.insert("entity_type".to_owned(), Value::String(entity_type.into()));
    layer(stack, layer_id).insert_node("Entity", props).unwrap();
}

fn insert_fact(stack: &LayerStack, layer_id: &str, cid: &str) {
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(cid.into()));
    props.insert("body".to_owned(), Value::String(cid.into()));
    layer(stack, layer_id).insert_node("Memory", props).unwrap();
}

fn mention(stack: &LayerStack, layer_id: &str, fact: &str, entity: &str) {
    layer(stack, layer_id)
        .insert_edge(fact, entity, "MENTIONS", HashMap::new())
        .unwrap();
}

fn relate(stack: &LayerStack, layer_id: &str, from: &str, to: &str, relation_type: &str) {
    let mut props = HashMap::new();
    props.insert("relation_type".to_owned(), Value::String(relation_type.into()));
    layer(stack, layer_id)
        .insert_edge(from, to, "RELATES_TO", props)
        .unwrap();
}

fn retire(stack: &LayerStack, layer_id: &str, cid: &str) {
    assert!(
        layer(stack, layer_id).remove_node(cid).unwrap(),
        "node to retire exists"
    );
}

/// Neighbor `(canonical_id, depth)` pairs, sorted by id for stable assertions.
fn neighbors(
    stack: &LayerStack,
    anchor: &str,
    depth: usize,
    entity_type: Option<&str>,
    relation_type: Option<&str>,
) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = stack
        .graph_neighbors(anchor, depth, entity_type, relation_type, 50)
        .unwrap()
        .into_iter()
        .map(|n| (n.node.canonical_id, n.depth))
        .collect();
    out.sort();
    out
}

/// A chain `fact:1 -MENTIONS-> entity:a -RELATES_TO[owns]-> entity:b
/// <-MENTIONS- fact:2` for the multihop/path tests.
fn chain_stack() -> LayerStack {
    let stack = build_stack();
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    mention(&stack, LAYER, "fact:1", "entity:a");
    relate(&stack, LAYER, "entity:a", "entity:b", "owns");
    mention(&stack, LAYER, "fact:2", "entity:b");
    stack
}

// ── Multihop reach + depth cutoff ────────────────────────────

#[test]
fn one_hop_returns_only_direct_neighbors() {
    let stack = chain_stack();
    assert_eq!(
        neighbors(&stack, "fact:1", 1, None, None),
        vec![("entity:a".to_string(), 1)]
    );
}

#[test]
fn multihop_reaches_further_nodes_at_increasing_depth() {
    let stack = chain_stack();
    assert_eq!(
        neighbors(&stack, "fact:1", 3, None, None),
        vec![
            ("entity:a".to_string(), 1),
            ("entity:b".to_string(), 2),
            ("fact:2".to_string(), 3),
        ]
    );
}

#[test]
fn depth_cutoff_excludes_nodes_beyond_the_bound() {
    let stack = chain_stack();
    // fact:2 sits three hops out; depth 2 must not reach it.
    assert_eq!(
        neighbors(&stack, "fact:1", 2, None, None),
        vec![("entity:a".to_string(), 1), ("entity:b".to_string(), 2)]
    );
}

#[test]
fn anchor_with_no_edges_has_no_neighbors() {
    let stack = build_stack();
    insert_fact(&stack, LAYER, "fact:lonely");
    assert!(neighbors(&stack, "fact:lonely", 3, None, None).is_empty());
}

// ── Retired filter at every hop ──────────────────────────────

#[test]
fn retired_intermediate_blocks_the_walk() {
    let stack = chain_stack();
    retire(&stack, LAYER, "entity:a");
    // entity:a is the only edge out of fact:1; retiring it severs the walk.
    assert!(neighbors(&stack, "fact:1", 3, None, None).is_empty());
}

#[test]
fn retired_leaf_neighbor_is_not_surfaced() {
    let stack = chain_stack();
    retire(&stack, LAYER, "fact:2");
    assert_eq!(
        neighbors(&stack, "fact:1", 3, None, None),
        vec![("entity:a".to_string(), 1), ("entity:b".to_string(), 2)]
    );
}

// ── Operator filters ─────────────────────────────────────────

#[test]
fn entity_type_filter_prunes_entities_but_keeps_facts() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:svc", "Svc", "Service");
    insert_entity(&stack, LAYER, "entity:thing", "T", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    mention(&stack, LAYER, "fact:1", "entity:a");
    relate(&stack, LAYER, "entity:a", "entity:svc", "uses");
    relate(&stack, LAYER, "entity:a", "entity:thing", "uses");

    // Anchored on entity:a: the Service entity is kept, the Thing entity is
    // dropped, and the mentioning fact (not an entity) passes through.
    let got = neighbors(&stack, "entity:a", 1, Some("Service"), None);
    assert_eq!(
        got,
        vec![("entity:svc".to_string(), 1), ("fact:1".to_string(), 1)],
        "Service entity + fact kept, Thing entity pruned"
    );
}

#[test]
fn relation_type_filter_narrows_relates_to_but_keeps_mentions() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:owned", "O", "Thing");
    insert_entity(&stack, LAYER, "entity:used", "U", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    mention(&stack, LAYER, "fact:1", "entity:a");
    relate(&stack, LAYER, "entity:a", "entity:owned", "owns");
    relate(&stack, LAYER, "entity:a", "entity:used", "uses");

    let got = neighbors(&stack, "entity:a", 1, None, Some("owns"));
    assert_eq!(
        got,
        vec![("entity:owned".to_string(), 1), ("fact:1".to_string(), 1)],
        "owns edge + mentions fact kept, uses edge pruned"
    );
}

#[test]
fn limit_truncates_deepest_first_preserving_parents() {
    let stack = chain_stack();
    let got = stack.graph_neighbors("fact:1", 3, None, None, 2).unwrap();
    let cids: Vec<&str> = got.iter().map(|n| n.node.canonical_id.as_str()).collect();
    // The two shallowest nodes survive; the depth-3 fact is dropped.
    assert_eq!(cids, vec!["entity:a", "entity:b"]);
}

// ── Shortest path ────────────────────────────────────────────

#[test]
fn shortest_path_reconstructs_the_connecting_chain() {
    let stack = chain_stack();
    let path = stack.graph_shortest_path("fact:1", "fact:2", 5).unwrap().unwrap();
    let cids: Vec<&str> = path.nodes.iter().map(|n| n.canonical_id.as_str()).collect();
    assert_eq!(cids, vec!["fact:1", "entity:a", "entity:b", "fact:2"]);
    assert_eq!(path.edges.len(), 3);
    assert_eq!(path.edges[1].edge_type, "RELATES_TO");
    assert_eq!(path.edges[1].relation_type.as_deref(), Some("owns"));
}

#[test]
fn shortest_path_returns_none_beyond_the_depth_bound() {
    let stack = chain_stack();
    // fact:1 -> fact:2 needs three hops.
    assert!(stack.graph_shortest_path("fact:1", "fact:2", 2).unwrap().is_none());
}

#[test]
fn shortest_path_returns_none_for_disconnected_nodes() {
    let stack = chain_stack();
    insert_fact(&stack, LAYER, "fact:island");
    assert!(stack.graph_shortest_path("fact:1", "fact:island", 5).unwrap().is_none());
}

#[test]
fn shortest_path_does_not_cross_a_retired_node() {
    let stack = chain_stack();
    retire(&stack, LAYER, "entity:b");
    assert!(stack.graph_shortest_path("fact:1", "fact:2", 5).unwrap().is_none());
}

// ── Cross-layer fan-out ──────────────────────────────────────

#[test]
fn cross_layer_merge_keeps_minimum_depth() {
    let mut stack = LayerStack::new();
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new("near").unwrap(),
        Priority::new(5),
    )));
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new("far").unwrap(),
        Priority::new(9),
    )));

    // `near`: fact:1 mentions entity:shared directly (depth 1).
    insert_fact(&stack, "near", "fact:1");
    insert_entity(&stack, "near", "entity:shared", "S", "Thing");
    mention(&stack, "near", "fact:1", "entity:shared");

    // `far`: fact:1 reaches entity:shared through a longer chain (depth 2).
    insert_fact(&stack, "far", "fact:1");
    insert_entity(&stack, "far", "entity:mid", "M", "Thing");
    insert_entity(&stack, "far", "entity:shared", "S", "Thing");
    mention(&stack, "far", "fact:1", "entity:mid");
    relate(&stack, "far", "entity:mid", "entity:shared", "links");

    let depths: HashMap<String, usize> = stack
        .graph_neighbors("fact:1", 3, None, None, 50)
        .unwrap()
        .into_iter()
        .map(|n| (n.node.canonical_id, n.depth))
        .collect();
    assert_eq!(depths.get("entity:shared"), Some(&1), "min depth across layers wins");
}

// ── Orphans (absence) ────────────────────────────────────────

/// Orphan `canonical_id`s, sorted for stable assertions.
fn orphans(stack: &LayerStack, entity_type: Option<&str>, missing: &str) -> Vec<String> {
    let mut out: Vec<String> = stack
        .graph_orphans(entity_type, missing, 50)
        .unwrap()
        .into_iter()
        .map(|n| n.canonical_id)
        .collect();
    out.sort();
    out
}

#[test]
fn orphans_flags_entities_without_the_relation_and_excludes_those_with_it() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:owned", "Owned", "Thing");
    insert_entity(&stack, LAYER, "entity:owner", "Owner", "Person");
    insert_entity(&stack, LAYER, "entity:lonely", "Lonely", "Thing");
    relate(&stack, LAYER, "entity:owner", "entity:owned", "owns");

    // Both endpoints of the `owns` edge participate, so only the unrelated
    // entity is an orphan.
    assert_eq!(orphans(&stack, None, "owns"), vec!["entity:lonely".to_string()]);
}

#[test]
fn orphans_match_is_direction_agnostic() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    relate(&stack, LAYER, "entity:a", "entity:b", "owns");

    // The incoming endpoint (entity:b) is not an orphan even though the edge
    // points the other way.
    assert!(orphans(&stack, None, "owns").is_empty());
}

#[test]
fn orphans_match_a_raw_edge_type() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:mentioned", "M", "Thing");
    insert_entity(&stack, LAYER, "entity:unmentioned", "U", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    mention(&stack, LAYER, "fact:1", "entity:mentioned");

    // `missing` matches the grafeo edge type, not just a relation_type.
    assert_eq!(
        orphans(&stack, None, "MENTIONS"),
        vec!["entity:unmentioned".to_string()]
    );
}

#[test]
fn orphans_entity_type_filter_narrows_the_scan() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:svc", "Svc", "Service");
    insert_entity(&stack, LAYER, "entity:thing", "T", "Thing");

    // Only Service entities are scanned, so the Thing orphan is not reported.
    assert_eq!(orphans(&stack, Some("Service"), "owns"), vec!["entity:svc".to_string()]);
}

#[test]
fn orphans_skip_retired_candidates() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:live", "Live", "Thing");
    insert_entity(&stack, LAYER, "entity:gone", "Gone", "Thing");
    retire(&stack, LAYER, "entity:gone");

    assert_eq!(orphans(&stack, None, "owns"), vec!["entity:live".to_string()]);
}

#[test]
fn orphans_edge_into_retired_node_does_not_count_as_having_the_relation() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:dead", "Dead", "Thing");
    relate(&stack, LAYER, "entity:a", "entity:dead", "owns");
    retire(&stack, LAYER, "entity:dead");

    // entity:a's only `owns` edge points at a retired node, so the retired
    // filter drops it and entity:a is still an orphan.
    assert_eq!(orphans(&stack, None, "owns"), vec!["entity:a".to_string()]);
}

#[test]
fn orphans_not_reported_when_the_edge_exists_in_another_layer() {
    let mut stack = LayerStack::new();
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new("near").unwrap(),
        Priority::new(5),
    )));
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new("far").unwrap(),
        Priority::new(9),
    )));

    // entity:shared is a bare candidate in `near` but carries the `owns` edge
    // in `far`, so it is not a global orphan.
    insert_entity(&stack, "near", "entity:shared", "S", "Thing");
    insert_entity(&stack, "far", "entity:shared", "S", "Thing");
    insert_entity(&stack, "far", "entity:other", "O", "Thing");
    relate(&stack, "far", "entity:shared", "entity:other", "owns");

    assert!(!orphans(&stack, None, "owns").contains(&"entity:shared".to_string()));
}

// ── Aggregate (counting / ranking) ───────────────────────────

/// Aggregate `(canonical_id, count)` rows in the server's ranked order (count
/// descending, `canonical_id` ascending) — not re-sorted, so ordering is tested.
fn aggregate(
    stack: &LayerStack,
    relation: Option<&str>,
    direction: AggregateDirection,
    entity_type: Option<&str>,
) -> Vec<(String, u64)> {
    stack
        .graph_aggregate(relation, direction, entity_type, 50)
        .unwrap()
        .into_iter()
        .map(|e| (e.node.canonical_id, e.count))
        .collect()
}

#[test]
fn aggregate_in_ranks_by_inbound_edge_count() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:owner", "Owner", "Person");
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    relate(&stack, LAYER, "entity:owner", "entity:a", "owns");
    relate(&stack, LAYER, "entity:owner", "entity:b", "owns");

    // Inbound `owns` counts the owned things; the owner (only outbound) is absent.
    assert_eq!(
        aggregate(&stack, Some("owns"), AggregateDirection::In, None),
        vec![("entity:a".to_string(), 1), ("entity:b".to_string(), 1)]
    );
}

#[test]
fn aggregate_out_ranks_by_outbound_edge_count() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:big", "Big", "Person");
    insert_entity(&stack, LAYER, "entity:small", "Small", "Person");
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_entity(&stack, LAYER, "entity:c", "C", "Thing");
    relate(&stack, LAYER, "entity:big", "entity:a", "owns");
    relate(&stack, LAYER, "entity:big", "entity:b", "owns");
    relate(&stack, LAYER, "entity:big", "entity:c", "owns");
    relate(&stack, LAYER, "entity:small", "entity:a", "owns");

    // Outbound `owns` ranks owners by how much they own, most first.
    assert_eq!(
        aggregate(&stack, Some("owns"), AggregateDirection::Out, None),
        vec![("entity:big".to_string(), 3), ("entity:small".to_string(), 1)]
    );
}

#[test]
fn aggregate_both_sums_inbound_and_outbound() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_entity(&stack, LAYER, "entity:c", "C", "Thing");
    relate(&stack, LAYER, "entity:a", "entity:b", "owns");
    relate(&stack, LAYER, "entity:b", "entity:c", "owns");

    // entity:b is both a source and a target, so `both` sums its two edges.
    assert_eq!(
        aggregate(&stack, Some("owns"), AggregateDirection::Both, None),
        vec![
            ("entity:b".to_string(), 2),
            ("entity:a".to_string(), 1),
            ("entity:c".to_string(), 1),
        ]
    );
}

#[test]
fn aggregate_relation_none_counts_every_edge_type() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    relate(&stack, LAYER, "entity:a", "entity:b", "owns");
    mention(&stack, LAYER, "fact:1", "entity:a");

    // A relation filter counts only `owns`; `--all` (None) counts the inbound
    // MENTIONS edge into entity:a too.
    assert_eq!(
        aggregate(&stack, Some("owns"), AggregateDirection::In, None),
        vec![("entity:b".to_string(), 1)]
    );
    assert_eq!(
        aggregate(&stack, None, AggregateDirection::In, None),
        vec![("entity:a".to_string(), 1), ("entity:b".to_string(), 1)]
    );
}

#[test]
fn aggregate_entity_type_filter_constrains_only_entities() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:owner", "Owner", "Person");
    insert_entity(&stack, LAYER, "entity:svc", "Svc", "Service");
    insert_entity(&stack, LAYER, "entity:thing", "Thing", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    relate(&stack, LAYER, "entity:owner", "entity:svc", "owns");
    relate(&stack, LAYER, "entity:owner", "entity:thing", "owns");
    relate(&stack, LAYER, "entity:owner", "fact:1", "owns");

    // The Service entity is kept and the Thing entity is filtered out; the
    // non-entity (Memory) subject is unconstrained by the entity-type filter.
    assert_eq!(
        aggregate(&stack, Some("owns"), AggregateDirection::In, Some("Service")),
        vec![("entity:svc".to_string(), 1), ("fact:1".to_string(), 1)]
    );
}

#[test]
fn aggregate_edge_touching_retired_node_does_not_count() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:gone", "Gone", "Thing");
    relate(&stack, LAYER, "entity:a", "entity:gone", "owns");
    retire(&stack, LAYER, "entity:gone");

    // The only `owns` edge ends at a retired node, so the retired filter drops
    // it and nothing is counted in either direction.
    assert!(aggregate(&stack, Some("owns"), AggregateDirection::In, None).is_empty());
    assert!(aggregate(&stack, Some("owns"), AggregateDirection::Out, None).is_empty());
}

#[test]
fn aggregate_sums_counts_across_layers() {
    let mut stack = LayerStack::new();
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new("near").unwrap(),
        Priority::new(5),
    )));
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new("far").unwrap(),
        Priority::new(9),
    )));

    // entity:shared receives one `owns` edge in each layer; the global count is
    // the sum across layers.
    insert_entity(&stack, "near", "entity:shared", "S", "Thing");
    insert_entity(&stack, "near", "entity:x", "X", "Person");
    relate(&stack, "near", "entity:x", "entity:shared", "owns");
    insert_entity(&stack, "far", "entity:shared", "S", "Thing");
    insert_entity(&stack, "far", "entity:y", "Y", "Person");
    relate(&stack, "far", "entity:y", "entity:shared", "owns");

    let got = aggregate(&stack, Some("owns"), AggregateDirection::In, None);
    assert!(
        got.contains(&("entity:shared".to_string(), 2)),
        "cross-layer counts sum: {got:?}"
    );
}

#[test]
fn aggregate_limit_truncates_by_count_then_canonical_id() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:owner", "Owner", "Person");
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_entity(&stack, LAYER, "entity:c", "C", "Thing");
    relate(&stack, LAYER, "entity:owner", "entity:a", "owns");
    relate(&stack, LAYER, "entity:owner", "entity:b", "owns");
    relate(&stack, LAYER, "entity:owner", "entity:c", "owns");

    // All three tie at count 1, so the canonical_id tiebreak keeps the first two.
    let got: Vec<String> = stack
        .graph_aggregate(Some("owns"), AggregateDirection::In, None, 2)
        .unwrap()
        .into_iter()
        .map(|e| e.node.canonical_id)
        .collect();
    assert_eq!(got, vec!["entity:a".to_string(), "entity:b".to_string()]);
}

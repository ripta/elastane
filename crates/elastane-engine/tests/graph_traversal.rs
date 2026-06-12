//! Verifies the one-hop graph traversal primitive: shared-entity and relation
//! neighbors, the `retired_at` filter on every hop (so a stale edge cannot walk
//! into a retired entity), within-layer fan-out with cross-layer `canonical_id`
//! collapse, and the bar that traversal never surfaces a node a direct read of
//! the same layers would not.

use std::collections::HashMap;

use grafeo::Value;

use elastane_core::{Layer, LayerId, Priority};
use elastane_engine::LayerStack;
use elastane_engine::graph_traversal::{RelatedQuery, TraversalAnchor};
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

fn related_fact(stack: &LayerStack, fact: &str) -> Vec<String> {
    related(stack, TraversalAnchor::Fact(fact.into()), None, None)
}

fn related(
    stack: &LayerStack,
    anchor: TraversalAnchor,
    entity_type: Option<&str>,
    relation_type: Option<&str>,
) -> Vec<String> {
    let query = RelatedQuery {
        anchor,
        entity_type: entity_type.map(Into::into),
        relation_type: relation_type.map(Into::into),
        k: 50,
    };
    let mut cids: Vec<String> = stack
        .related_one_hop(&query)
        .unwrap()
        .into_iter()
        .filter_map(|hit| hit.canonical_id)
        .collect();
    cids.sort();
    cids
}

// ── Shared-entity neighbor ───────────────────────────────────

#[test]
fn returns_facts_sharing_an_entity_and_excludes_the_anchor() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    insert_fact(&stack, LAYER, "fact:3");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:a");
    mention(&stack, LAYER, "fact:3", "entity:a");

    let neighbors = related_fact(&stack, "fact:1");
    assert_eq!(neighbors, vec!["fact:2".to_string(), "fact:3".to_string()]);
    assert!(!neighbors.contains(&"fact:1".to_string()), "anchor is excluded");
}

#[test]
fn unconnected_fact_has_no_neighbors() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:b");

    assert!(related_fact(&stack, "fact:1").is_empty());
}

// ── Relation hop ─────────────────────────────────────────────

#[test]
fn reaches_facts_through_one_relation_hop_either_direction() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:b");
    relate(&stack, LAYER, "entity:a", "entity:b", "DEPENDS_ON");

    // Outbound: a -> b reaches fact:2.
    assert_eq!(related_fact(&stack, "fact:1"), vec!["fact:2".to_string()]);
    // Inbound: from fact:2's entity:b, the a->b edge is walked backward to a.
    assert_eq!(related_fact(&stack, "fact:2"), vec!["fact:1".to_string()]);
}

#[test]
fn relation_type_filter_constrains_the_hop() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:b");
    relate(&stack, LAYER, "entity:a", "entity:b", "DEPENDS_ON");

    let matching = related(&stack, TraversalAnchor::Fact("fact:1".into()), None, Some("DEPENDS_ON"));
    assert_eq!(matching, vec!["fact:2".to_string()]);

    let non_matching = related(&stack, TraversalAnchor::Fact("fact:1".into()), None, Some("OWNS"));
    assert!(
        non_matching.is_empty(),
        "wrong relation_type yields no relation-hop neighbors"
    );
}

// ── retired filter at every hop ──────────────────────────────

#[test]
fn does_not_walk_into_a_retired_bridge_entity() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:a");

    // A stale MENTIONS edge survives even though the entity is soft-marked.
    retire(&stack, LAYER, "entity:a");

    assert!(
        related_fact(&stack, "fact:1").is_empty(),
        "a retired bridge entity must not be walked into"
    );
}

#[test]
fn does_not_return_a_retired_neighbor_fact() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    insert_fact(&stack, LAYER, "fact:3");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:a");
    mention(&stack, LAYER, "fact:3", "entity:a");

    retire(&stack, LAYER, "fact:2");

    assert_eq!(related_fact(&stack, "fact:1"), vec!["fact:3".to_string()]);
}

#[test]
fn does_not_walk_into_a_retired_related_entity() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:b");
    relate(&stack, LAYER, "entity:a", "entity:b", "DEPENDS_ON");

    retire(&stack, LAYER, "entity:b");

    assert!(
        related_fact(&stack, "fact:1").is_empty(),
        "the relation hop keeps the retired filter on the far entity"
    );
}

// ── entity_type filter ───────────────────────────────────────

#[test]
fn entity_type_filter_narrows_the_bridge_set() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:tool", "Postgres", "Technology");
    insert_entity(&stack, LAYER, "entity:co", "Postgres", "Company");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:tool");
    insert_fact(&stack, LAYER, "fact:co");
    mention(&stack, LAYER, "fact:1", "entity:tool");
    mention(&stack, LAYER, "fact:1", "entity:co");
    mention(&stack, LAYER, "fact:tool", "entity:tool");
    mention(&stack, LAYER, "fact:co", "entity:co");

    let tech_only = related(&stack, TraversalAnchor::Fact("fact:1".into()), Some("Technology"), None);
    assert_eq!(tech_only, vec!["fact:tool".to_string()]);

    let all = related_fact(&stack, "fact:1");
    assert_eq!(all, vec!["fact:co".to_string(), "fact:tool".to_string()]);
}

// ── connection-count ordering ────────────────────────────────

#[test]
fn neighbors_sharing_more_entities_rank_higher() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_entity(&stack, LAYER, "entity:b", "B", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:strong");
    insert_fact(&stack, LAYER, "fact:weak");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:1", "entity:b");
    mention(&stack, LAYER, "fact:strong", "entity:a");
    mention(&stack, LAYER, "fact:strong", "entity:b");
    mention(&stack, LAYER, "fact:weak", "entity:a");

    let query = RelatedQuery {
        anchor: TraversalAnchor::Fact("fact:1".into()),
        entity_type: None,
        relation_type: None,
        k: 50,
    };
    let ordered: Vec<String> = stack
        .related_one_hop(&query)
        .unwrap()
        .into_iter()
        .filter_map(|hit| hit.canonical_id)
        .collect();
    assert_eq!(ordered, vec!["fact:strong".to_string(), "fact:weak".to_string()]);
}

// ── Entity anchor ────────────────────────────────────────────

#[test]
fn entity_anchor_returns_mentioning_facts() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:2");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:2", "entity:a");

    let neighbors = related(&stack, TraversalAnchor::Entity("entity:a".into()), None, None);
    assert_eq!(neighbors, vec!["fact:1".to_string(), "fact:2".to_string()]);
}

#[test]
fn retired_entity_anchor_returns_nothing() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    mention(&stack, LAYER, "fact:1", "entity:a");
    retire(&stack, LAYER, "entity:a");

    assert!(related(&stack, TraversalAnchor::Entity("entity:a".into()), None, None).is_empty());
}

// ── Multi-layer fan-out and collapse ─────────────────────────

const HIGH: &str = "policy";
const LOW: &str = "team";

fn build_two_layer_stack() -> LayerStack {
    let mut stack = LayerStack::new();
    // Lower priority value = higher priority.
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new(HIGH).unwrap(),
        Priority::new(1),
    )));
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(
        LayerId::new(LOW).unwrap(),
        Priority::new(5),
    )));
    stack
}

#[test]
fn shared_canonical_id_collapses_across_layers() {
    let stack = build_two_layer_stack();
    // The same fact graph exists in both layers; the neighbor shares a
    // canonical_id, so fusion must collapse it to a single hit.
    for l in [HIGH, LOW] {
        insert_entity(&stack, l, "entity:a", "A", "Thing");
        insert_fact(&stack, l, "fact:1");
        insert_fact(&stack, l, "fact:2");
        mention(&stack, l, "fact:1", "entity:a");
        mention(&stack, l, "fact:2", "entity:a");
    }

    let query = RelatedQuery {
        anchor: TraversalAnchor::Fact("fact:1".into()),
        entity_type: None,
        relation_type: None,
        k: 50,
    };
    let hits = stack.related_one_hop(&query).unwrap();
    let neighbors: Vec<String> = hits.iter().filter_map(|h| h.canonical_id.clone()).collect();
    assert_eq!(neighbors, vec!["fact:2".to_string()], "collapsed to one hit");
    assert_eq!(
        hits[0].source_layer.as_str(),
        HIGH,
        "the highest-priority layer's version wins"
    );
}

#[test]
fn edges_do_not_cross_layer_boundaries() {
    let stack = build_two_layer_stack();
    // The anchor and its entity live in LOW; a fact in HIGH mentions an entity
    // that only exists in HIGH. There is no shared canonical_id and no
    // cross-DB edge, so the HIGH fact is unreachable from the LOW anchor.
    insert_entity(&stack, LOW, "entity:a", "A", "Thing");
    insert_fact(&stack, LOW, "fact:1");
    mention(&stack, LOW, "fact:1", "entity:a");

    insert_entity(&stack, HIGH, "entity:z", "Z", "Thing");
    insert_fact(&stack, HIGH, "fact:other");
    mention(&stack, HIGH, "fact:other", "entity:z");

    assert!(
        related_fact(&stack, "fact:1").is_empty(),
        "no cross-layer edge to follow"
    );
}

// ── Bar: never surface what a direct read would hide ─────────

#[test]
fn never_surfaces_a_node_a_direct_read_would_hide() {
    let stack = build_stack();
    insert_entity(&stack, LAYER, "entity:a", "A", "Thing");
    insert_fact(&stack, LAYER, "fact:1");
    insert_fact(&stack, LAYER, "fact:live");
    insert_fact(&stack, LAYER, "fact:retired");
    mention(&stack, LAYER, "fact:1", "entity:a");
    mention(&stack, LAYER, "fact:live", "entity:a");
    mention(&stack, LAYER, "fact:retired", "entity:a");
    retire(&stack, LAYER, "fact:retired");

    for cid in related_fact(&stack, "fact:1") {
        assert!(
            layer(&stack, LAYER).node_by_canonical_id(&cid).unwrap().is_some(),
            "every traversal result is directly readable: {cid}"
        );
    }
}

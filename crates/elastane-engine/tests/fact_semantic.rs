//! Verifies the semantic fact resolution tier: candidate recall via
//! `vector_search` over the existing `(Memory, embedding)` fact-retrieval index,
//! the similarity floor, `memory_type` scoping, `embedding_config_id` binding,
//! deduplication, and recall-only output (no decision band).

use std::collections::HashMap;

use grafeo::Value;

use elastane_core::{Layer, LayerId, Priority};
use elastane_engine::{FactCandidate, FactRecallConfig, LayerStack, fact_semantic_scan_layer};
use elastane_layer::SeparateDbLayer;

const LAYER: &str = "team";
const DIMS: usize = 8;
const CONFIG: i64 = 1;

fn build_stack() -> LayerStack {
    let mut stack = LayerStack::new();
    let id = LayerId::new(LAYER).unwrap();
    stack.add_layer(Box::new(SeparateDbLayer::new_in_memory(id, Priority::new(5))));
    let l = stack.get_layer(LAYER).unwrap();
    l.create_vector_index("Memory", "embedding", Some(DIMS), Some("cosine"))
        .unwrap();
    stack
}

fn layer(stack: &LayerStack) -> &dyn Layer {
    stack.get_layer(LAYER).unwrap()
}

/// Unit vector at angle `theta` in the first two dims; cosine similarity between
/// two such vectors is `cos(theta_a - theta_b)`, so a test can engineer scores.
fn unit(theta: f32) -> Vec<f32> {
    let mut v = vec![0.0f32; DIMS];
    v[0] = theta.cos();
    v[1] = theta.sin();
    v
}

/// Inserts a `Memory` fact with an embedding of config `CONFIG`. `memory_type`
/// is omitted entirely when `None` (the untyped case).
fn insert_fact(stack: &LayerStack, cid: &str, memory_type: Option<&str>, theta: f32) {
    insert_fact_cfg(stack, cid, memory_type, CONFIG, theta);
}

/// Inserts a `Memory` fact with an explicit `embedding_config_id`.
fn insert_fact_cfg(stack: &LayerStack, cid: &str, memory_type: Option<&str>, config_id: i64, theta: f32) {
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(cid.into()));
    props.insert("body".to_owned(), Value::String(cid.into()));
    props.insert("embedding".to_owned(), Value::from(unit(theta).as_slice()));
    props.insert("embedding_config_id".to_owned(), Value::Int64(config_id));
    if let Some(mt) = memory_type {
        props.insert("memory_type".to_owned(), Value::String(mt.into()));
    }
    layer(stack).insert_node("Memory", props).unwrap();
    layer(stack).rebuild_vector_index("Memory", "embedding").unwrap();
}

fn config() -> FactRecallConfig {
    FactRecallConfig::for_config(CONFIG)
}

fn find_pair<'a>(c: &'a [FactCandidate], a: &str, b: &str) -> Option<&'a FactCandidate> {
    c.iter().find(|p| {
        (p.high_canonical_id == a && p.low_canonical_id == b) || (p.high_canonical_id == b && p.low_canonical_id == a)
    })
}

#[test]
fn recalls_near_pair_same_type_and_config() {
    let stack = build_stack();
    insert_fact(&stack, "f:a", Some("semantic"), 0.0);
    insert_fact(&stack, "f:b", Some("semantic"), 0.05); // cos(0.05) ~= 0.9988
    insert_fact(&stack, "f:far", Some("semantic"), 1.2); // cos(1.2) ~= 0.362

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();

    let pair = find_pair(&scan.candidates, "f:a", "f:b").expect("near pair recalled");
    assert!(pair.score >= 0.80, "score {} below floor", pair.score);
    assert!(find_pair(&scan.candidates, "f:a", "f:far").is_none());
    assert!(find_pair(&scan.candidates, "f:b", "f:far").is_none());
    assert_eq!(scan.facts_scanned, 3);
    assert_eq!(scan.facts_skipped_config_mismatch, 0);
}

#[test]
fn pair_emitted_once_high_to_low() {
    let stack = build_stack();
    insert_fact(&stack, "f:a", Some("semantic"), 0.0);
    insert_fact(&stack, "f:b", Some("semantic"), 0.02);

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();

    assert_eq!(scan.candidates.len(), 1);
    let p = &scan.candidates[0];
    assert!(p.high_canonical_id >= p.low_canonical_id);
}

#[test]
fn different_memory_type_not_paired() {
    let stack = build_stack();
    // Identical vectors, distinct memory_type: must not pair.
    insert_fact(&stack, "f:sem", Some("semantic"), 0.0);
    insert_fact(&stack, "f:proc", Some("procedural"), 0.0);

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();
    assert!(find_pair(&scan.candidates, "f:sem", "f:proc").is_none());
    assert!(scan.candidates.is_empty());
    assert_eq!(scan.facts_scanned, 2);
}

#[test]
fn untyped_facts_pair_only_with_untyped() {
    let stack = build_stack();
    insert_fact(&stack, "f:u1", None, 0.0);
    insert_fact(&stack, "f:u2", None, 0.02);
    insert_fact(&stack, "f:typed", Some("semantic"), 0.0); // identical vector, typed

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();

    assert!(find_pair(&scan.candidates, "f:u1", "f:u2").is_some());
    assert!(find_pair(&scan.candidates, "f:u1", "f:typed").is_none());
    assert!(find_pair(&scan.candidates, "f:u2", "f:typed").is_none());
}

#[test]
fn different_embedding_config_excluded_and_counted() {
    let stack = build_stack();
    insert_fact_cfg(&stack, "f:a", Some("semantic"), CONFIG, 0.0);
    insert_fact_cfg(&stack, "f:b", Some("semantic"), CONFIG, 0.02);
    // Identical vector + type but a different config: not comparable, excluded.
    insert_fact_cfg(&stack, "f:other", Some("semantic"), CONFIG + 1, 0.0);

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();

    assert!(find_pair(&scan.candidates, "f:a", "f:b").is_some());
    assert!(
        !scan
            .candidates
            .iter()
            .any(|p| p.high_canonical_id == "f:other" || p.low_canonical_id == "f:other")
    );
    assert_eq!(scan.facts_scanned, 2);
    assert_eq!(scan.facts_skipped_config_mismatch, 1);
}

#[test]
fn similarity_floor_excludes_below() {
    let stack = build_stack();
    // cos(0.7) ~= 0.7648, below the 0.80 default floor.
    insert_fact(&stack, "f:a", Some("semantic"), 0.0);
    insert_fact(&stack, "f:b", Some("semantic"), 0.7);

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();
    assert!(scan.candidates.is_empty(), "pair below floor should not be recalled");
}

#[test]
fn similarity_floor_includes_just_above() {
    let stack = build_stack();
    // cos(0.6) ~= 0.8253, above the 0.80 default floor.
    insert_fact(&stack, "f:a", Some("semantic"), 0.0);
    insert_fact(&stack, "f:b", Some("semantic"), 0.6);

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();
    let pair = find_pair(&scan.candidates, "f:a", "f:b").expect("pair above floor recalled");
    assert!(
        pair.score >= 0.80 && pair.score < 0.90,
        "score {} unexpected",
        pair.score
    );
}

#[test]
fn custom_threshold_is_honoured() {
    let stack = build_stack();
    insert_fact(&stack, "f:a", Some("semantic"), 0.0);
    insert_fact(&stack, "f:b", Some("semantic"), 0.6); // sim ~= 0.825

    let mut cfg = config();
    cfg.min_similarity = 0.90;
    let scan = fact_semantic_scan_layer(&stack, LAYER, &cfg).unwrap();
    assert!(scan.candidates.is_empty(), "0.825 pair excluded by 0.90 floor");
}

#[test]
fn facts_without_embedding_are_not_scanned() {
    let stack = build_stack();
    insert_fact(&stack, "f:a", Some("semantic"), 0.0);
    // A fact with no embedding at all.
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String("f:none".into()));
    props.insert("body".to_owned(), Value::String("no vector".into()));
    props.insert("memory_type".to_owned(), Value::String("semantic".into()));
    layer(&stack).insert_node("Memory", props).unwrap();

    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();
    assert_eq!(scan.facts_scanned, 1);
    assert_eq!(scan.facts_skipped_config_mismatch, 0);
}

#[test]
fn empty_layer_yields_no_candidates() {
    let stack = build_stack();
    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();
    assert!(scan.candidates.is_empty());
    assert_eq!(scan.facts_scanned, 0);
    assert_eq!(scan.facts_skipped_config_mismatch, 0);
}

#[test]
fn single_fact_yields_no_candidates() {
    let stack = build_stack();
    insert_fact(&stack, "f:only", Some("semantic"), 0.0);
    let scan = fact_semantic_scan_layer(&stack, LAYER, &config()).unwrap();
    assert!(scan.candidates.is_empty());
    assert_eq!(scan.facts_scanned, 1);
}

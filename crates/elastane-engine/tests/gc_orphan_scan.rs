use std::collections::HashMap;

use grafeo::Value;

use elastane_core::{Layer, LayerId, Priority};
use elastane_engine::gc::{OrphanScanConfig, scan_layer_orphans};
use elastane_layer::SeparateDbLayer;

fn layer(name: &str) -> SeparateDbLayer {
    let id = LayerId::new(name).unwrap();
    SeparateDbLayer::new_in_memory(id, Priority::new(0))
}

/// Insert a Memory node, optionally stamping `last_ingested_at`.
fn insert_doc_node(l: &dyn Layer, canonical_id: &str, last_ingested_at_ms: Option<i64>) {
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
    if let Some(ts) = last_ingested_at_ms {
        props.insert("last_ingested_at".to_owned(), Value::Int64(ts));
    }
    l.insert_node("Memory", props).unwrap();
}

#[test]
fn picks_stale_node_against_namespace_high_water_mark() {
    let l = layer("gc_basic");
    // Namespace A: one fresh, one stale.
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup", Some(10));
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup#deadbeef", Some(20));
    // Namespace B: both at the same timestamp, no candidates.
    insert_doc_node(&l, "ingest:doc:docs:reference.md:install", Some(5));
    insert_doc_node(&l, "ingest:doc:docs:reference.md:upgrade", Some(5));

    let result = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();

    assert_eq!(result.candidates.len(), 1);
    let c = &result.candidates[0];
    assert_eq!(c.canonical_id, "ingest:doc:docs:guide.md:setup");
    assert_eq!(c.namespace_source_dir, "docs");
    assert_eq!(c.namespace_relative_path, "guide.md");
    assert_eq!(c.node_last_ingested_at_ms, 10);
    assert_eq!(c.namespace_high_water_mark_ms, 20);
}

#[test]
fn skips_nodes_without_last_ingested_at() {
    let l = layer("gc_legacy");
    // A node with no `last_ingested_at` does not contribute evidence and is
    // never itself a candidate, even when other nodes in the same namespace
    // have been freshly ingested.
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup", None);
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup#deadbeef", Some(50));

    let result = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();

    // Only the second (timestamped) node is considered; it is the only
    // member of its namespace's high-water set and has no peer below it.
    assert!(result.candidates.is_empty());
    assert_eq!(result.ingest_doc_node_count, 1);
}

#[test]
fn excludes_soft_deleted_nodes() {
    let l = layer("gc_retired");
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup", Some(10));
    insert_doc_node(&l, "ingest:doc:docs:guide.md:install", Some(20));
    // Retire the older node. Once retired it is invisible to the scanner.
    let removed = l.remove_node("ingest:doc:docs:guide.md:setup").unwrap();
    assert!(removed);

    let result = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();

    assert!(result.candidates.is_empty());
    assert_eq!(result.ingest_doc_node_count, 1);
    assert_eq!(result.total_live_nodes, 1);
}

#[test]
fn ignores_non_doc_prefix_nodes() {
    let l = layer("gc_non_doc");
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup", Some(10));
    insert_doc_node(&l, "ingest:doc:docs:guide.md:install", Some(20));
    // A node whose canonical_id is not a document-ingest ID: it must not be
    // grouped into any document namespace.
    insert_doc_node(&l, "ingest:commit:repo:sha", Some(1));
    insert_doc_node(&l, "manual:fact:42", Some(1));

    let result = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();

    assert_eq!(result.candidates.len(), 1);
    assert_eq!(result.candidates[0].canonical_id, "ingest:doc:docs:guide.md:setup");
    assert_eq!(result.ingest_doc_node_count, 2);
}

#[test]
fn empty_layer_returns_empty_result() {
    let l = layer("gc_empty");

    let result = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();

    assert_eq!(result.total_live_nodes, 0);
    assert_eq!(result.ingest_doc_node_count, 0);
    assert!(result.candidates.is_empty());
    assert_eq!(result.threshold_count_cap, 0);
    assert!(!result.would_exceed_threshold);
}

#[test]
fn threshold_gate_fires_when_candidates_exceed_ten_percent() {
    let l = layer("gc_threshold");
    // Eleven distinct files, each with a stale predecessor and a fresh
    // successor. That makes 11 candidates against 22 live nodes — 50%,
    // well above the 10% default cap of 3.
    for i in 0..11 {
        insert_doc_node(&l, &format!("ingest:doc:docs:f{i}.md:setup"), Some(1));
        insert_doc_node(&l, &format!("ingest:doc:docs:f{i}.md:setup#fresh"), Some(2));
    }

    let result = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();

    assert_eq!(result.total_live_nodes, 22);
    assert_eq!(result.threshold_count_cap, 3); // ceil(22 * 0.10) = 3
    assert_eq!(result.candidates.len(), 11);
    assert!(result.would_exceed_threshold);
}

#[test]
fn threshold_gate_clear_when_candidates_within_cap() {
    let l = layer("gc_threshold_ok");
    // One namespace with one stale node out of 100 live nodes.
    for i in 0..99 {
        insert_doc_node(&l, &format!("ingest:doc:docs:f{i}.md:setup"), Some(10));
    }
    // Plus a single stale+fresh pair.
    insert_doc_node(&l, "ingest:doc:docs:drift.md:setup", Some(1));
    insert_doc_node(&l, "ingest:doc:docs:drift.md:setup#fresh", Some(2));

    let result = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();

    assert_eq!(result.total_live_nodes, 101);
    assert_eq!(result.threshold_count_cap, 11); // ceil(101 * 0.10) = 11
    assert_eq!(result.candidates.len(), 1);
    assert!(!result.would_exceed_threshold);
}

#[test]
fn tolerance_window_suppresses_candidates_within_window() {
    let l = layer("gc_tolerance");
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup", Some(95));
    insert_doc_node(&l, "ingest:doc:docs:guide.md:setup#fresh", Some(100));

    // Zero-tolerance default: the older node is stale.
    let strict = scan_layer_orphans(&l, &OrphanScanConfig::default()).unwrap();
    assert_eq!(strict.candidates.len(), 1);

    // Generous tolerance: 95 + 10 = 105 >= 100, so the older node is not stale.
    let lenient = scan_layer_orphans(
        &l,
        &OrphanScanConfig {
            tolerance_ms: 10,
            threshold_fraction: 0.10,
        },
    )
    .unwrap();
    assert!(lenient.candidates.is_empty());
}

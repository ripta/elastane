use std::collections::HashMap;

use grafeo::Value;

use elastane_core::{Layer, LayerId, Priority};
use elastane_engine::lineage::{
    DEFAULT_BODY_SIMILARITY_THRESHOLD, HeuristicCandidate, LineageHeuristicConfig, METHOD_ANCHOR_STEM,
    METHOD_BODY_SIMILARITY, METHOD_NO_MATCH, scan_heuristic_predecessors,
};
use elastane_layer::SeparateDbLayer;

fn layer(name: &str) -> SeparateDbLayer {
    let id = LayerId::new(name).unwrap();
    SeparateDbLayer::new_in_memory(id, Priority::new(0))
}

/// Insert a live Memory node with the given canonical_id and body.
fn insert_doc_node(l: &dyn Layer, canonical_id: &str, body: &str) {
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
    props.insert("body".to_owned(), Value::String(body.into()));
    l.insert_node("Memory", props).unwrap();
}

/// Insert a node and immediately soft-delete it.
fn insert_soft_marked_orphan(l: &dyn Layer, canonical_id: &str, body: &str) {
    insert_doc_node(l, canonical_id, body);
    let removed = l.remove_node(canonical_id).unwrap();
    assert!(removed, "test setup: orphan must be inserted before retiring");
}

/// Reads `n.retired_at` for a canonical_id directly, bypassing the auto-applied
/// `retired_at IS NULL` filter. Returns `Some(ms)` if the node has been
/// soft-deleted, `None` otherwise.
fn read_retired_at(l: &dyn Layer, canonical_id: &str) -> Option<i64> {
    let mut params = HashMap::new();
    params.insert("cid".to_owned(), Value::String(canonical_id.into()));
    let result = l
        .execute_query_with_params("MATCH (n {canonical_id: $cid}) RETURN n.retired_at", params)
        .unwrap();
    let row = result.rows().first()?;
    match row.first() {
        Some(Value::Int64(ms)) => Some(*ms),
        _ => None,
    }
}

fn find_candidate<'a>(candidates: &'a [HeuristicCandidate], orphan_cid: &str) -> &'a HeuristicCandidate {
    candidates
        .iter()
        .find(|c| c.orphan_canonical_id == orphan_cid)
        .unwrap_or_else(|| panic!("no candidate produced for orphan {orphan_cid}"))
}

#[test]
fn anchor_stem_rule_fires_on_heading_rename_with_unique_parent() {
    let l = layer("anchor_rename");
    // Orphan: old heading under `setup/`. Live: renamed heading under the
    // same parent, and unrelated leaf-level siblings whose stem differs.
    let orphan = "ingest:doc:docs:guide.md:setup/configure-db";
    let successor = "ingest:doc:docs:guide.md:setup/configure-database";
    insert_doc_node(&l, "ingest:doc:docs:guide.md:intro", "intro body");
    insert_doc_node(
        &l,
        successor,
        "Connect to the database via the configure-database step.",
    );
    insert_soft_marked_orphan(&l, orphan, "Connect to the database via the configure-db step.");

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    assert_eq!(result.len(), 1);
    let c = &result[0];
    assert_eq!(c.orphan_canonical_id, orphan);
    assert_eq!(c.successor_canonical_id.as_deref(), Some(successor));
    assert_eq!(c.method, METHOD_ANCHOR_STEM);
    assert_eq!(c.inputs.orphan_anchor_stem, "setup/");
    assert_eq!(c.inputs.anchor_stem_matches, 1);
}

#[test]
fn anchor_stem_rule_does_not_fire_when_two_siblings_share_stem() {
    let l = layer("anchor_ambiguous");
    let orphan = "ingest:doc:docs:guide.md:setup/db";
    // Two live siblings under `setup/`: rule 1 cannot disambiguate.
    let sibling_a = "ingest:doc:docs:guide.md:setup/database";
    let sibling_b = "ingest:doc:docs:guide.md:setup/storage";
    insert_doc_node(&l, sibling_a, "totally unrelated content about apples and oranges");
    insert_doc_node(&l, sibling_b, "totally unrelated content about pears and grapes");
    insert_soft_marked_orphan(&l, orphan, "totally unrelated content about kiwis");

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let c = find_candidate(&result, orphan);
    // Two stem matches => rule 1 skipped. Bodies are mutually overlapping
    // (they share "totally unrelated content about " plus filler) but
    // similarities are close enough that rule 2 also may not produce a
    // strict winner — either way, the method must not be anchor-stem.
    assert_ne!(c.method, METHOD_ANCHOR_STEM);
    assert_eq!(c.inputs.anchor_stem_matches, 2);
}

#[test]
fn body_similarity_rule_fires_on_subchunk_resplit() {
    let l = layer("subchunk_resplit");
    // Original single-chunk section retired; section re-split into two
    // sub-chunks. Both new chunks share the `setup` anchor stem (empty),
    // so rule 1 is ambiguous. Body overlap drives the pick.
    let orphan = "ingest:doc:docs:guide.md:setup";
    let close_match = "ingest:doc:docs:guide.md:setup#aaaaaaaa";
    let far_match = "ingest:doc:docs:guide.md:setup#bbbbbbbb";
    insert_doc_node(
        &l,
        close_match,
        "Run the installer. Configure the storage. Verify the connection succeeds.",
    );
    insert_doc_node(
        &l,
        far_match,
        "Discuss something entirely different with zero token overlap whatsoever beep boop.",
    );
    insert_soft_marked_orphan(
        &l,
        orphan,
        "Run the installer. Configure the storage. Verify the connection succeeds. Then ingest.",
    );

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let c = find_candidate(&result, orphan);
    assert_eq!(c.method, METHOD_BODY_SIMILARITY);
    assert_eq!(c.successor_canonical_id.as_deref(), Some(close_match));
    let top = c.inputs.body_similarity_score.expect("body score recorded");
    assert!(
        top >= DEFAULT_BODY_SIMILARITY_THRESHOLD,
        "top similarity {top} should clear the default threshold"
    );
    let runner_up = c
        .inputs
        .body_similarity_runner_up_score
        .expect("runner-up recorded when >=2 candidates exist");
    assert!(top > runner_up, "winner must strictly exceed runner-up");
}

#[test]
fn multiple_orphans_can_converge_on_the_same_successor() {
    let l = layer("converge");
    // Both orphans were previously sub-chunks of the same section that was
    // re-coalesced into a single live chunk. Each picks the same successor
    // independently.
    let orphan_a = "ingest:doc:docs:guide.md:setup#11111111";
    let orphan_b = "ingest:doc:docs:guide.md:setup#22222222";
    let successor = "ingest:doc:docs:guide.md:setup";
    insert_doc_node(
        &l,
        successor,
        "Run the installer. Configure storage. Verify connection. Then ingest documents.",
    );
    insert_soft_marked_orphan(&l, orphan_a, "Run the installer. Configure storage.");
    insert_soft_marked_orphan(&l, orphan_b, "Verify connection. Then ingest documents.");

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let ca = find_candidate(&result, orphan_a);
    let cb = find_candidate(&result, orphan_b);
    // Exactly one live node shares the orphan stem => anchor-stem fires
    // for both orphans, and both anchor on the same live successor.
    assert_eq!(ca.successor_canonical_id.as_deref(), Some(successor));
    assert_eq!(cb.successor_canonical_id.as_deref(), Some(successor));
    assert_eq!(ca.method, METHOD_ANCHOR_STEM);
    assert_eq!(cb.method, METHOD_ANCHOR_STEM);
}

#[test]
fn no_match_when_body_score_below_threshold() {
    let l = layer("no_match_below");
    let orphan = "ingest:doc:docs:guide.md:setup/old-name";
    let live = "ingest:doc:docs:guide.md:other/section";
    insert_doc_node(&l, live, "zzz zzz zzz zzz zzz zzz");
    insert_soft_marked_orphan(&l, orphan, "aaa aaa aaa aaa aaa aaa");

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let c = find_candidate(&result, orphan);
    // Stems differ (`setup/` vs `other/`) and bodies share no trigrams.
    assert_eq!(c.method, METHOD_NO_MATCH);
    assert!(c.successor_canonical_id.is_none());
    assert_eq!(c.inputs.body_similarity_score, Some(0.0));
}

#[test]
fn no_match_when_top_two_body_scores_tie() {
    let l = layer("no_match_tie");
    let orphan = "ingest:doc:docs:guide.md:setup";
    let twin_a = "ingest:doc:docs:guide.md:setup#aaaa1111";
    let twin_b = "ingest:doc:docs:guide.md:setup#bbbb2222";
    // Identical bodies on the two live candidates => exact tie on
    // similarity score. Rule 2's strict-exceed-runner-up clause fails.
    let identical = "Same body text used twice to force a tie in scoring.";
    insert_doc_node(&l, twin_a, identical);
    insert_doc_node(&l, twin_b, identical);
    // Anchor-stem rule will see two candidates with stem "" so it skips too.
    insert_soft_marked_orphan(&l, orphan, identical);

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let c = find_candidate(&result, orphan);
    assert_eq!(c.method, METHOD_NO_MATCH);
    assert!(c.successor_canonical_id.is_none());
    let top = c.inputs.body_similarity_score.unwrap();
    let runner_up = c.inputs.body_similarity_runner_up_score.unwrap();
    assert_eq!(top, runner_up);
}

#[test]
fn empty_layer_returns_empty_result() {
    let l = layer("empty");
    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();
    assert!(result.is_empty());
}

#[test]
fn orphan_with_no_live_namespace_peers_returns_no_match() {
    let l = layer("dangling_orphan");
    let orphan = "ingest:doc:docs:gone.md:setup";
    insert_soft_marked_orphan(&l, orphan, "any body text at all here");

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let c = find_candidate(&result, orphan);
    assert_eq!(c.method, METHOD_NO_MATCH);
    assert!(c.successor_canonical_id.is_none());
    assert_eq!(c.inputs.live_candidates_considered, 0);
    assert_eq!(c.inputs.anchor_stem_matches, 0);
    assert_eq!(c.inputs.body_similarity_score, None);
}

#[test]
fn skips_orphans_in_other_namespaces_when_scoring() {
    let l = layer("namespace_isolation");
    let orphan = "ingest:doc:docs:a.md:setup";
    let same_file_live = "ingest:doc:docs:a.md:install";
    let other_file_live = "ingest:doc:docs:b.md:setup";
    insert_doc_node(&l, same_file_live, "AAAAA shared trigrams BBBBB shared trigrams CCCCC");
    // Other-namespace node has identical body — must be excluded from the
    // candidate set so it does not become the successor.
    insert_doc_node(&l, other_file_live, "AAAAA shared trigrams BBBBB shared trigrams CCCCC");
    insert_soft_marked_orphan(&l, orphan, "AAAAA shared trigrams BBBBB shared trigrams CCCCC");

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let c = find_candidate(&result, orphan);
    // Only `same_file_live` is in the orphan's `(docs, a.md)` namespace.
    assert_eq!(c.successor_canonical_id.as_deref(), Some(same_file_live));
    assert_eq!(c.inputs.live_candidates_considered, 1);
}

#[test]
fn scan_is_pure_read() {
    let l = layer("pure_read");
    let orphan = "ingest:doc:docs:guide.md:setup/old";
    let live = "ingest:doc:docs:guide.md:setup/new";
    insert_doc_node(&l, live, "live body");
    insert_soft_marked_orphan(&l, orphan, "orphan body");

    let before_count = l.node_count().unwrap();
    let before_retired = read_retired_at(&l, orphan);

    let _ = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    let after_count = l.node_count().unwrap();
    let after_retired = read_retired_at(&l, orphan);

    assert_eq!(before_count, after_count, "scan must not change live node count");
    assert_eq!(before_retired, after_retired, "scan must not touch retired_at");
    // Live node must not have grown a retired_at stamp.
    assert!(read_retired_at(&l, live).is_none());
}

#[test]
fn scan_ignores_live_nodes_when_collecting_orphans() {
    let l = layer("orphan_isolation");
    let live = "ingest:doc:docs:guide.md:setup";
    insert_doc_node(&l, live, "live body");
    // No orphans inserted: live-only layer must produce no candidates.

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();
    assert!(result.is_empty());
}

#[test]
fn scan_ignores_orphans_with_non_doc_prefix() {
    let l = layer("non_doc_orphan");
    // Soft-mark a node whose canonical_id is not `ingest:doc:...`. The
    // detection pass must skip it without producing a candidate.
    let manual = "manual:fact:42";
    let mut props = HashMap::new();
    props.insert("canonical_id".to_owned(), Value::String(manual.into()));
    props.insert("body".to_owned(), Value::String("manual fact body".into()));
    l.insert_node("Memory", props).unwrap();
    l.remove_node(manual).unwrap();

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();
    assert!(result.is_empty());
}

#[test]
fn results_are_sorted_by_orphan_canonical_id() {
    let l = layer("deterministic_order");
    let orphan_z = "ingest:doc:docs:guide.md:zzz/old";
    let orphan_a = "ingest:doc:docs:guide.md:aaa/old";
    insert_doc_node(&l, "ingest:doc:docs:guide.md:zzz/new", "zzz body");
    insert_doc_node(&l, "ingest:doc:docs:guide.md:aaa/new", "aaa body");
    insert_soft_marked_orphan(&l, orphan_z, "zzz body original");
    insert_soft_marked_orphan(&l, orphan_a, "aaa body original");

    let result = scan_heuristic_predecessors(&l, &LineageHeuristicConfig::default()).unwrap();

    assert_eq!(result.len(), 2);
    assert_eq!(result[0].orphan_canonical_id, orphan_a);
    assert_eq!(result[1].orphan_canonical_id, orphan_z);
}

//! Batch deduplication sweep for facts: drives the semantic match tier over a
//! whole layer's fact set and *applies* its results, collapsing co-referent
//! claims the write-time exact tier could not reach.
//!
//! This is the fact sibling of [`crate::entity_dedup`]. The conceptual ladder is
//! exact -> semantic, but — exactly as entity resolution records — the exact tier
//! already collapsed identical content-derived keys on insert, so two distinct
//! live facts never share a `canonical_id`; the batch sweep therefore runs only
//! the semantic tier. Fuzzy has no fact rung at all (paraphrases share little
//! surface text, and high overlap can mask negation).
//!
//! The flow is:
//!
//! - [`fact_semantic_scan_layer`](crate::fact_semantic::fact_semantic_scan_layer)
//!   recalls paraphrase-level candidate pairs over the existing fact-retrieval
//!   embedding (recall only — the cosine score never decides a merge).
//! - [`verify_fact_candidates`](crate::fact_verify::verify_fact_candidates) gates
//!   every merge behind the contradiction-aware LLM-as-judge: `Same` above the
//!   confidence threshold is merge-eligible, ambiguous/low-confidence pairs become
//!   `POSSIBLE_DUPLICATE` review-band edges, contradiction/unrelated take no
//!   action.
//! - Merge-eligible pairs collapse via [`merge_facts`].
//!
//! Merges retire their loser, so a candidate found later in the sweep may name a
//! fact a prior merge already absorbed. The apply step remaps every endpoint
//! through the merge chain before acting, so chained duplicates (A~B, B~C)
//! collapse onto one survivor and no stale `canonical_id` reaches [`merge_facts`].
//!
//! The verifier writes its review edges before the merge step runs, so a review
//! edge can land on a fact a later merge retires. That is inert by design:
//! [`list_fact_duplicates`](crate::fact_review::list_fact_duplicates) filters
//! retired endpoints on read, so a stale review edge simply never lists.
//!
//! This is a local-only maintenance pass: it holds the exclusive advisory lock
//! for an unbounded bulk duration and needs multi-step whole-DB consistency, so
//! it is never served over HTTP.

use std::collections::HashMap;

use elastane_core::LayerId;
use elastane_inference::FactVerifier;

use crate::fact_merge::merge_facts;
use crate::fact_semantic::{FactRecallConfig, fact_semantic_scan_layer};
use crate::fact_verify::{FACT_DEDUP_ACTOR, FactVerifyConfig, verify_fact_candidates};
use crate::{Error, LayerStack, Result};

/// Configuration for one [`fact_dedup_layer`] sweep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FactDedupConfig {
    /// Semantic-tier recall floor, top-k, and `embedding_config_id` binding.
    pub recall: FactRecallConfig,
    /// Verifier confidence threshold and dry-run flag. `verify.dry_run` is the
    /// dry-run flag for the whole sweep: it suppresses both review-edge writes and
    /// merges.
    pub verify: FactVerifyConfig,
}

impl FactDedupConfig {
    /// Builds a config bound to `embedding_config_id` with the default recall and
    /// verification thresholds. No blanket `Default` exists because the embedding
    /// config id has no sensible default — the caller supplies the active one.
    pub fn for_config(embedding_config_id: i64) -> Self {
        Self {
            recall: FactRecallConfig::for_config(embedding_config_id),
            verify: FactVerifyConfig::default(),
        }
    }

    /// Whether this sweep previews without mutating.
    fn dry_run(&self) -> bool {
        self.verify.dry_run
    }
}

/// Report of one [`fact_dedup_layer`] sweep.
#[derive(Debug, Clone, PartialEq)]
pub struct FactDedupLayerResult {
    /// The layer that was swept.
    pub layer_id: LayerId,
    /// Live facts compared (those matching the target `embedding_config_id`).
    pub facts_scanned: u64,
    /// Candidate pairs the semantic tier recalled.
    pub candidates: u64,
    /// Candidate pairs the verifier classified (both bodies resolvable).
    pub candidates_verified: u64,
    /// Candidate pairs skipped because a fact went missing/retired between recall
    /// and verification — surfaced, not silently dropped.
    pub candidates_skipped_missing: u64,
    /// Verdict tallies.
    pub same: u64,
    pub contradiction: u64,
    pub unrelated: u64,
    pub ambiguous: u64,
    /// `Same` pairs at or above the confidence threshold (merge upper bound; some
    /// may collapse during apply when they share an endpoint).
    pub merge_eligible: u64,
    /// Merges actually applied. `0` in a dry run.
    pub merges_applied: u64,
    /// Merge-eligible pairs skipped because both endpoints remapped to the same
    /// survivor (already collapsed by an earlier merge in this sweep).
    pub merges_skipped: u64,
    /// `MENTIONS` edges re-anchored from losers onto survivors.
    pub mentions_reanchored: u64,
    /// `POSSIBLE_DUPLICATE` review edges the verifier would write.
    pub review_edges_planned: u64,
    /// `POSSIBLE_DUPLICATE` review edges actually written. `0` in a dry run.
    pub review_edges_written: u64,
    /// Whether this was a dry run.
    pub dry_run: bool,
}

/// Runs the semantic fact-resolution tier over `layer_id`'s live facts and applies
/// the result.
///
/// Recalls semantic candidates, gates each behind the verifier, records review
/// edges for ambiguous/low-confidence pairs, and merges the merge-eligible pairs —
/// remapping every endpoint through the merge chain so chained duplicates collapse
/// onto one survivor. In a dry run nothing is written: no review edges, no merges.
///
/// Propagates a loud error (before completing) if the verifier fails or a merge
/// hits an unexpected store error.
#[tracing::instrument(
    level = "info",
    skip_all,
    name = "fact_dedup_layer",
    fields(layer_id, feature = "fact-resolution-judge")
)]
pub async fn fact_dedup_layer(
    stack: &LayerStack,
    layer_id: &str,
    verifier: &dyn FactVerifier,
    config: &FactDedupConfig,
) -> Result<FactDedupLayerResult> {
    let layer = stack.get_layer(layer_id).ok_or_else(|| Error::LayerNotFound {
        id: layer_id.to_owned(),
    })?;
    let layer_id_typed = layer.id().clone();

    let scan = fact_semantic_scan_layer(stack, layer_id, &config.recall)?;
    let verify = verify_fact_candidates(stack, layer_id, &scan.candidates, verifier, &config.verify).await?;

    let mut merges_applied = 0u64;
    let mut merges_skipped = 0u64;
    let mut mentions_reanchored = 0u64;

    if !config.dry_run() {
        // Each merge retires its loser; `resolve` walks the chain so a later
        // candidate naming an absorbed fact acts on the live survivor instead.
        let mut merged_into: HashMap<String, String> = HashMap::new();
        for pair in &verify.merge_eligible {
            let high = resolve(&merged_into, &pair.high_canonical_id);
            let low = resolve(&merged_into, &pair.low_canonical_id);
            if high == low {
                merges_skipped += 1;
                continue;
            }
            let outcome = merge_facts(stack, layer_id, &high, &low, FACT_DEDUP_ACTOR)?;
            mentions_reanchored += outcome.mentions_reanchored;
            merged_into.insert(outcome.loser_canonical_id, outcome.survivor_canonical_id);
            merges_applied += 1;
        }
    }

    Ok(FactDedupLayerResult {
        layer_id: layer_id_typed,
        facts_scanned: scan.facts_scanned,
        candidates: scan.candidates.len() as u64,
        candidates_verified: verify.candidates_verified,
        candidates_skipped_missing: verify.candidates_skipped_missing,
        same: verify.same,
        contradiction: verify.contradiction,
        unrelated: verify.unrelated,
        ambiguous: verify.ambiguous,
        merge_eligible: verify.merge_eligible.len() as u64,
        merges_applied,
        merges_skipped,
        mentions_reanchored,
        review_edges_planned: verify.review_edges_planned,
        review_edges_written: verify.review_edges_written,
        dry_run: config.dry_run(),
    })
}

/// Walks the merge chain to the current live representative of `cid`. A fact that
/// was never a merge loser maps to itself.
fn resolve(merged_into: &HashMap<String, String>, cid: &str) -> String {
    let mut cur = cid.to_owned();
    while let Some(next) = merged_into.get(&cur) {
        cur = next.clone();
    }
    cur
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_walks_chain() {
        let mut m = HashMap::new();
        m.insert("c".to_owned(), "b".to_owned());
        m.insert("b".to_owned(), "a".to_owned());
        assert_eq!(resolve(&m, "c"), "a");
        assert_eq!(resolve(&m, "b"), "a");
        assert_eq!(resolve(&m, "a"), "a");
        assert_eq!(resolve(&m, "z"), "z");
    }

    #[test]
    fn for_config_binds_id_with_defaults() {
        let cfg = FactDedupConfig::for_config(42);
        assert_eq!(cfg.recall.embedding_config_id, 42);
        assert!(!cfg.dry_run());
    }
}

//! Semantic resolution tier for facts: cosine-similarity recall over the
//! existing `Memory.embedding` fact-retrieval vector, to surface paraphrase-level
//! duplicate claims the exact tier structurally cannot reach ("Postgres uses
//! MVCC" =~ "Postgres handles concurrency with MVCC").
//!
//! Unlike entity resolution, facts do not mint a separate resolution embedding: a
//! fact's body is both retrieval content and resolution subject, so the same
//! write-time vector serves recall. Nothing here runs on the hot path — the scan
//! is batch-only.
//!
//! This module performs **recall only**. It reports candidate pairs at or above a
//! similarity floor; it does not classify, merge, or write edges. The embedding
//! score is a recall knob, never a merge decision: a claim and its negation sit
//! at high cosine, so an embedding-only merge would fold a contradiction into
//! apparent agreement. A contradiction-aware verifier gates every merge in a
//! later step; here we only decide what the verifier must look at.
//!
//! Two scoping rules keep candidates meaningful:
//! - **`embedding_config_id`**: cosine similarity is only comparable within one
//!   embedding space, so the similarity floor is bound to a single config and
//!   facts of any other (or absent) config are not compared.
//! - **`memory_type`**: only facts of the same type are paired, mirroring the
//!   exact-tier identity key (which already includes `memory_type`) and keeping
//!   the conservative under-merge bias. Untyped facts pair only with other
//!   untyped facts.

use std::collections::{HashMap, HashSet};

use grafeo::Value;

use elastane_core::Layer;

use crate::entity_fuzzy::ordered_pair;
use crate::{Error, LayerStack, Result};

/// `detection_method` value for the semantic fact tier, stored on the
/// `POSSIBLE_DUPLICATE` edges the verification tier writes. Distinguishes
/// semantic fact matches during review.
pub const METHOD_SEMANTIC: &str = "semantic-cosine";

/// Node label carrying facts and their retrieval embedding.
const MEMORY_LABEL: &str = "Memory";

/// Property holding the fact-retrieval embedding reused for resolution recall.
const EMBEDDING_PROP: &str = "embedding";

/// Scope token for facts with no `memory_type` property, so they group and pair
/// only with other untyped facts (never with a typed fact).
const UNTYPED_SCOPE: &str = "_untyped";

/// Default similarity floor for fact candidate recall. Deliberately a recall
/// threshold, not an auto-merge cutoff — facts have no embedding-only merge band;
/// the verifier decides every merge.
pub const DEFAULT_FACT_RECALL: f64 = 0.80;

/// Default neighbours recalled per fact.
pub const DEFAULT_FACT_TOP_K: usize = 10;

/// Configuration for [`fact_semantic_scan_layer`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FactRecallConfig {
    /// The embedding space these candidates are drawn from. The similarity floor
    /// is only meaningful within one config, so facts of any other (or absent)
    /// `embedding_config_id` are excluded from comparison.
    pub embedding_config_id: i64,
    /// Minimum cosine similarity for a pair to be recalled as a candidate.
    pub min_similarity: f64,
    /// Neighbours recalled per fact.
    pub top_k: usize,
    /// HNSW `ef` search-quality parameter; `None` uses the index default.
    pub ef: Option<usize>,
}

impl FactRecallConfig {
    /// Builds a config bound to `embedding_config_id` with default recall floor,
    /// top-k, and `ef`. No blanket `Default` exists because the config id has no
    /// sensible default — the caller supplies the active embedding config.
    pub fn for_config(embedding_config_id: i64) -> Self {
        Self {
            embedding_config_id,
            min_similarity: DEFAULT_FACT_RECALL,
            top_k: DEFAULT_FACT_TOP_K,
            ef: None,
        }
    }
}

/// A candidate duplicate fact pair the semantic scan recalled, ordered high->low.
/// Carries the recall similarity only; classification is the verifier's job.
#[derive(Debug, Clone, PartialEq)]
pub struct FactCandidate {
    pub high_canonical_id: String,
    pub low_canonical_id: String,
    pub score: f64,
}

/// Result of one [`fact_semantic_scan_layer`] sweep.
#[derive(Debug, Clone, PartialEq)]
pub struct FactSemanticScanResult {
    /// Candidate pairs at or above the similarity floor (no mutation performed).
    pub candidates: Vec<FactCandidate>,
    /// Live facts compared (those matching the target `embedding_config_id`).
    pub facts_scanned: u64,
    /// Live facts excluded because their `embedding_config_id` differs from (or is
    /// absent against) the target — surfaced rather than silently dropped.
    pub facts_skipped_config_mismatch: u64,
}

/// A live fact carrying a retrieval embedding of the target config.
struct EmbeddedFact {
    canonical_id: String,
    /// `memory_type` property, or [`UNTYPED_SCOPE`] when absent.
    scope: String,
    vector: Vec<f32>,
}

/// Scans a layer's live facts for semantic duplicate-candidate pairs by recalling
/// each fact's nearest same-type, same-config neighbours from the existing
/// `(Memory, embedding)` fact-retrieval index.
///
/// Recall only: reports candidate pairs without classifying, merging, or writing
/// edges. `memory_type` and `embedding_config_id` are enforced as post-recall
/// filters (an absent `memory_type` cannot be expressed as an index filter, and
/// the config id is matched in Rust regardless of index filter support).
#[tracing::instrument(level = "info", skip_all, name = "fact_semantic_scan_layer", fields(layer_id, embedding_config_id = config.embedding_config_id, min_similarity = config.min_similarity))]
pub fn fact_semantic_scan_layer(
    stack: &LayerStack,
    layer_id: &str,
    config: &FactRecallConfig,
) -> Result<FactSemanticScanResult> {
    let layer = stack.get_layer(layer_id).ok_or_else(|| Error::LayerNotFound {
        id: layer_id.to_owned(),
    })?;

    let (embedded, facts_skipped_config_mismatch) = embedded_facts(layer, config.embedding_config_id)?;
    let facts_scanned = embedded.len() as u64;

    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut candidates: Vec<FactCandidate> = Vec::new();

    for fact in &embedded {
        let hits = layer.vector_search(
            MEMORY_LABEL,
            EMBEDDING_PROP,
            &fact.vector,
            config.top_k,
            config.ef,
            None,
        )?;

        for hit in hits {
            let Some(other) = hit.canonical_id.as_deref() else {
                continue;
            };
            if other == fact.canonical_id {
                continue;
            }
            // Same embedding space only: cosine is incomparable across configs.
            if hit_config_id(&hit.properties) != Some(config.embedding_config_id) {
                continue;
            }
            // Same memory_type only (untyped pairs only with untyped).
            if hit_scope(&hit.properties) != fact.scope {
                continue;
            }
            let similarity = 1.0 - hit.score;
            if similarity < config.min_similarity {
                continue;
            }
            let (high, low) = ordered_pair(&fact.canonical_id, other);
            if !seen.insert((high.to_owned(), low.to_owned())) {
                continue;
            }
            candidates.push(FactCandidate {
                high_canonical_id: high.to_owned(),
                low_canonical_id: low.to_owned(),
                score: similarity,
            });
        }
    }

    candidates.sort_by(|a, b| {
        a.high_canonical_id
            .cmp(&b.high_canonical_id)
            .then(a.low_canonical_id.cmp(&b.low_canonical_id))
    });

    Ok(FactSemanticScanResult {
        candidates,
        facts_scanned,
        facts_skipped_config_mismatch,
    })
}

/// Reads live `Memory` facts carrying a retrieval embedding, partitioning by
/// whether their `embedding_config_id` matches `target`. Returns the matching
/// facts and the count excluded for a differing/absent config.
fn embedded_facts(layer: &dyn Layer, target: i64) -> Result<(Vec<EmbeddedFact>, u64)> {
    let result = layer.execute_query(
        "MATCH (n:Memory) WHERE n.retired_at IS NULL AND n.embedding IS NOT NULL \
         RETURN n.canonical_id, n.memory_type, n.embedding, n.embedding_config_id",
    )?;

    let mut matched: Vec<EmbeddedFact> = Vec::new();
    let mut skipped: u64 = 0;
    for row in result.rows() {
        let Some(Value::String(cid)) = row.first() else {
            continue;
        };
        let Some(vector) = row.get(2).and_then(|v| v.as_vector()).map(|v| v.to_vec()) else {
            continue;
        };
        if row_config_id(row.get(3)) != Some(target) {
            skipped += 1;
            continue;
        }
        matched.push(EmbeddedFact {
            canonical_id: cid.to_string(),
            scope: scope_of(row.get(1)),
            vector,
        });
    }
    Ok((matched, skipped))
}

/// Maps a stored `memory_type` value to its scope token, defaulting an
/// absent/non-string value to [`UNTYPED_SCOPE`].
fn scope_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.to_string(),
        _ => UNTYPED_SCOPE.to_owned(),
    }
}

/// Reads the `embedding_config_id` from a query row cell.
fn row_config_id(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Int64(n)) => Some(*n),
        _ => None,
    }
}

/// Reads the `embedding_config_id` from a search hit's properties.
fn hit_config_id(properties: &HashMap<String, Value>) -> Option<i64> {
    match properties.get("embedding_config_id") {
        Some(Value::Int64(n)) => Some(*n),
        _ => None,
    }
}

/// Reads the scope token (`memory_type` or [`UNTYPED_SCOPE`]) from a hit.
fn hit_scope(properties: &HashMap<String, Value>) -> String {
    scope_of(properties.get("memory_type"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_of_defaults_absent_to_untyped() {
        assert_eq!(scope_of(Some(&Value::String("semantic".into()))), "semantic");
        assert_eq!(scope_of(None), UNTYPED_SCOPE);
        assert_eq!(scope_of(Some(&Value::Int64(3))), UNTYPED_SCOPE);
    }

    #[test]
    fn row_config_id_reads_int64_only() {
        assert_eq!(row_config_id(Some(&Value::Int64(7))), Some(7));
        assert_eq!(row_config_id(None), None);
        assert_eq!(row_config_id(Some(&Value::String("7".into()))), None);
    }

    #[test]
    fn for_config_binds_id_with_defaults() {
        let cfg = FactRecallConfig::for_config(42);
        assert_eq!(cfg.embedding_config_id, 42);
        assert_eq!(cfg.min_similarity, DEFAULT_FACT_RECALL);
        assert_eq!(cfg.top_k, DEFAULT_FACT_TOP_K);
        assert_eq!(cfg.ef, None);
    }
}

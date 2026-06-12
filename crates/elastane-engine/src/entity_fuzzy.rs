//! Fuzzy resolution tier: Jaro-Winkler string-similarity matching for entity
//! names the exact tier cannot collapse (`Postgres` vs `PostgreSQL` — distinct
//! slugs, high surface overlap).
//!
//! Two callers share one scoring/classification core but pin their candidate
//! *blocking* to their latency budget:
//!
//! - **Write-time** ([`resolve_fuzzy_write_time`]) blocks with a `LIKE`/prefix
//!   query so the candidate set is bounded by prefix-sharing — a handful,
//!   independent of total N — and fits the hot insert path. An auto-merge-grade
//!   hit collapses immediately via [`merge_entities`]; a review-band hit records
//!   a `POSSIBLE_DUPLICATE` edge; below the review cutoff the minted node stands.
//! - **Batch** ([`fuzzy_scan_layer`]) blocks by `entity_type`-partitioned
//!   brute-force (same-type entities only; per-type N is well below total N) and
//!   *reports* candidate pairs without mutating. It computes its per-type
//!   comparison budget up front and fails loudly when a type would exceed the
//!   cap, so the trigger to add a candidate-generation index is a measured
//!   signal rather than a silent quadratic blow-up. Applying the reported
//!   candidates is the batch dedup command's job, not this primitive's.
//!
//! Thresholds are per-tier and independent: fuzzy ratios are not comparable to
//! other tiers' scales, so there is no cross-tier `max()`. The boundary biases
//! toward under-merge — a wrong merge is unrecoverable corruption, a missed
//! merge is a recoverable duplicate — so an ambiguous pair surfaces for review
//! rather than auto-merging.
//!
//! The `POSSIBLE_DUPLICATE` edge is symmetric ("A is a possible duplicate of B"
//! has no direction), so it is stored once in a deterministic high->low
//! `canonical_id` direction rather than as two edges. Both endpoints stay live,
//! so the edge is inert under the default `retired_at IS NULL` read filter.

use std::collections::HashMap;

use grafeo::Value;

use elastane_core::Layer;

use crate::entity_merge::merge_entities;
use crate::{Error, LayerStack, Result};

/// Edge type linking two live entity nodes a fuzzy/semantic match flagged as a
/// possible duplicate pair awaiting review. Symmetric; stored high->low.
pub const POSSIBLE_DUPLICATE_EDGE_TYPE: &str = "POSSIBLE_DUPLICATE";

/// Edge property carrying the match score that produced the pair.
pub const EDGE_PROP_SCORE: &str = "score";

/// Edge property naming the tier/metric that flagged the pair.
pub const EDGE_PROP_DETECTION_METHOD: &str = "detection_method";

/// Edge property carrying the millisecond epoch timestamp of detection.
pub const EDGE_PROP_DETECTED_AT: &str = "detected_at";

/// `detection_method` value for the Jaro-Winkler fuzzy tier.
pub const METHOD_FUZZY: &str = "fuzzy-jaro-winkler";

/// Default auto-merge cutoff for the fuzzy tier. At or above this Jaro-Winkler
/// score two names collapse without review.
pub const DEFAULT_FUZZY_AUTO_MERGE: f64 = 0.95;

/// Default review cutoff for the fuzzy tier. Between this and the auto-merge
/// cutoff a pair is recorded for review but not merged.
pub const DEFAULT_FUZZY_REVIEW: f64 = 0.85;

/// Number of leading characters of an entity name used to build the write-time
/// `LIKE` prefix. Long enough to keep the candidate set bounded by
/// prefix-sharing, short enough to admit morphological variants of one stem.
const DEFAULT_BLOCK_PREFIX_LEN: usize = 4;

/// Default per-`entity_type` comparison-budget cap for the batch sweep. Sized so
/// a type holding roughly ten thousand entities — `n*(n-1)/2` comparisons — is
/// still admitted; beyond that brute-force blocking is pathological and the
/// sweep fails loudly.
pub const DEFAULT_MAX_COMPARISONS_PER_TYPE: u64 = 50_000_000;

/// Per-tier auto-merge / review cutoffs, calibrated to the Jaro-Winkler scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FuzzyThresholds {
    /// At or above this score, collapse the pair without review.
    pub auto_merge: f64,
    /// At or above this score (but below `auto_merge`), record for review.
    pub review: f64,
}

impl Default for FuzzyThresholds {
    fn default() -> Self {
        Self {
            auto_merge: DEFAULT_FUZZY_AUTO_MERGE,
            review: DEFAULT_FUZZY_REVIEW,
        }
    }
}

/// The decision the fuzzy tier reaches for one candidate pair.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FuzzyDecision {
    /// Score at or above the auto-merge cutoff: collapse the pair.
    AutoMerge(f64),
    /// Score in the review band: record a `POSSIBLE_DUPLICATE` edge.
    Review(f64),
    /// Score below the review cutoff: not a match.
    NoMatch,
}

impl FuzzyDecision {
    /// The match score, regardless of band; `0.0` for [`FuzzyDecision::NoMatch`].
    pub fn score(self) -> f64 {
        match self {
            FuzzyDecision::AutoMerge(s) | FuzzyDecision::Review(s) => s,
            FuzzyDecision::NoMatch => 0.0,
        }
    }
}

/// Jaro-Winkler similarity of two names, case-folded so the fuzzy tier is not
/// penalized for case variants the exact tier already collapses.
pub fn fuzzy_score(a: &str, b: &str) -> f64 {
    strsim::jaro_winkler(&a.to_lowercase(), &b.to_lowercase())
}

/// Classifies a name pair against the thresholds. Shared by both callers so the
/// boundary is applied identically at write time and in batch.
pub fn classify_pair(name_a: &str, name_b: &str, thresholds: &FuzzyThresholds) -> FuzzyDecision {
    let score = fuzzy_score(name_a, name_b);
    if score >= thresholds.auto_merge {
        FuzzyDecision::AutoMerge(score)
    } else if score >= thresholds.review {
        FuzzyDecision::Review(score)
    } else {
        FuzzyDecision::NoMatch
    }
}

/// Orders a pair of canonical IDs deterministically as `(high, low)` by
/// descending lexical order, so the symmetric `POSSIBLE_DUPLICATE` edge is
/// stored once in a reproducible direction.
pub fn ordered_pair<'a>(a: &'a str, b: &'a str) -> (&'a str, &'a str) {
    if a >= b { (a, b) } else { (b, a) }
}

/// What [`resolve_fuzzy_write_time`] did for one freshly-minted entity.
#[derive(Debug, Clone, PartialEq)]
pub enum WriteTimeOutcome {
    /// The entity collapsed into `survivor` via [`merge_entities`].
    Merged { survivor_canonical_id: String },
    /// One or more review-band `POSSIBLE_DUPLICATE` edges were recorded against
    /// the listed canonical IDs (deduped against edges already present).
    Flagged { possible_duplicates: Vec<String> },
    /// No blocked candidate cleared the review cutoff; the minted node stands.
    NoMatch,
}

/// Resolves a freshly-minted entity against existing same-type entities via the
/// write-time `LIKE`/prefix block.
///
/// Call this *after* the entity's `MENTIONS`/`RELATES_TO` edges are attached: an
/// auto-merge re-anchors those edges through [`merge_entities`], so running last
/// needs no manual remap of the caller's edge bookkeeping.
pub fn resolve_fuzzy_write_time(
    stack: &LayerStack,
    layer_id: &str,
    canonical_id: &str,
    name: &str,
    entity_type: &str,
    actor: &str,
    thresholds: &FuzzyThresholds,
) -> Result<WriteTimeOutcome> {
    let layer = stack.get_layer(layer_id).ok_or_else(|| Error::LayerNotFound {
        id: layer_id.to_owned(),
    })?;

    let candidates = block_like(layer, entity_type, name, canonical_id)?;

    // Strongest auto-merge hit wins and short-circuits; otherwise collect every
    // review-band candidate so each ambiguous pair surfaces.
    let mut best_merge: Option<(String, f64)> = None;
    let mut review: Vec<String> = Vec::new();
    for (cand_cid, cand_name) in &candidates {
        match classify_pair(name, cand_name, thresholds) {
            FuzzyDecision::AutoMerge(score) => {
                if best_merge.as_ref().is_none_or(|(_, best)| score > *best) {
                    best_merge = Some((cand_cid.clone(), score));
                }
            }
            FuzzyDecision::Review(_) => review.push(cand_cid.clone()),
            FuzzyDecision::NoMatch => {}
        }
    }

    if let Some((cand_cid, _)) = best_merge {
        let outcome = merge_entities(stack, layer_id, canonical_id, &cand_cid, actor)?;
        return Ok(WriteTimeOutcome::Merged {
            survivor_canonical_id: outcome.survivor_canonical_id,
        });
    }

    if review.is_empty() {
        return Ok(WriteTimeOutcome::NoMatch);
    }

    let mut flagged = Vec::with_capacity(review.len());
    for cand_cid in review {
        let score = fuzzy_score(name, &cand_name_for(&candidates, &cand_cid));
        if record_possible_duplicate(stack, layer_id, canonical_id, &cand_cid, score, METHOD_FUZZY, actor)? {
            flagged.push(cand_cid);
        }
    }
    Ok(WriteTimeOutcome::Flagged {
        possible_duplicates: flagged,
    })
}

fn cand_name_for(candidates: &[(String, String)], cid: &str) -> String {
    candidates
        .iter()
        .find(|(c, _)| c == cid)
        .map(|(_, n)| n.clone())
        .unwrap_or_default()
}

/// Per-`entity_type` comparison budget the batch sweep reports.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeBudget {
    pub entity_type: String,
    pub entities: u64,
    pub comparisons: u64,
}

/// A candidate duplicate pair the batch sweep found, ordered high->low.
#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyCandidate {
    pub high_canonical_id: String,
    pub low_canonical_id: String,
    pub score: f64,
    pub decision: FuzzyDecision,
}

/// Result of one [`fuzzy_scan_layer`] sweep: the per-type comparison budget and
/// the auto-merge / review candidate pairs (no mutation performed).
#[derive(Debug, Clone, PartialEq)]
pub struct FuzzyScanResult {
    pub type_budgets: Vec<TypeBudget>,
    pub candidates: Vec<FuzzyCandidate>,
}

/// Configuration for the batch fuzzy sweep.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FuzzyScanConfig {
    pub thresholds: FuzzyThresholds,
    /// Loud-error cap on brute-force comparisons within a single `entity_type`.
    pub max_comparisons_per_type: u64,
}

impl Default for FuzzyScanConfig {
    fn default() -> Self {
        Self {
            thresholds: FuzzyThresholds::default(),
            max_comparisons_per_type: DEFAULT_MAX_COMPARISONS_PER_TYPE,
        }
    }
}

/// Scans a layer's live entities for fuzzy duplicate pairs, partitioned by
/// `entity_type`.
///
/// Computes the brute-force comparison count per type and returns a loud
/// [`Error::FuzzyBudgetExceeded`] before scoring any type that would exceed the
/// cap, so a pathological set is a measured signal rather than a silent stall.
/// Reports candidate pairs without merging or writing edges; applying them is
/// the batch dedup command's responsibility.
pub fn fuzzy_scan_layer(stack: &LayerStack, layer_id: &str, config: &FuzzyScanConfig) -> Result<FuzzyScanResult> {
    let layer = stack.get_layer(layer_id).ok_or_else(|| Error::LayerNotFound {
        id: layer_id.to_owned(),
    })?;

    let mut by_type: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (cid, name, entity_type) in live_entities(layer)? {
        by_type.entry(entity_type).or_default().push((cid, name));
    }

    // Budget every type before scoring any, so the sweep fails before doing
    // partial work on a set it cannot finish.
    let mut type_budgets: Vec<TypeBudget> = Vec::with_capacity(by_type.len());
    for (entity_type, entities) in &by_type {
        let n = entities.len() as u64;
        let comparisons = pair_count(n);
        if comparisons > config.max_comparisons_per_type {
            return Err(Error::FuzzyBudgetExceeded {
                entity_type: entity_type.clone(),
                entities: n,
                comparisons,
                cap: config.max_comparisons_per_type,
            });
        }
        type_budgets.push(TypeBudget {
            entity_type: entity_type.clone(),
            entities: n,
            comparisons,
        });
    }
    type_budgets.sort_by(|a, b| a.entity_type.cmp(&b.entity_type));

    let mut candidates = Vec::new();
    for entities in by_type.values() {
        for i in 0..entities.len() {
            for j in (i + 1)..entities.len() {
                let (a_cid, a_name) = &entities[i];
                let (b_cid, b_name) = &entities[j];
                let decision = classify_pair(a_name, b_name, &config.thresholds);
                if matches!(decision, FuzzyDecision::NoMatch) {
                    continue;
                }
                let (high, low) = ordered_pair(a_cid, b_cid);
                candidates.push(FuzzyCandidate {
                    high_canonical_id: high.to_owned(),
                    low_canonical_id: low.to_owned(),
                    score: decision.score(),
                    decision,
                });
            }
        }
    }
    candidates.sort_by(|a, b| {
        a.high_canonical_id
            .cmp(&b.high_canonical_id)
            .then(a.low_canonical_id.cmp(&b.low_canonical_id))
    });

    Ok(FuzzyScanResult {
        type_budgets,
        candidates,
    })
}

/// Brute-force comparison count `n*(n-1)/2`, computed in `u128` to avoid
/// overflow on a pathological set and saturated back to `u64` for reporting.
fn pair_count(n: u64) -> u64 {
    let n = n as u128;
    let pairs = n * n.saturating_sub(1) / 2;
    pairs.min(u64::MAX as u128) as u64
}

/// Blocks write-time candidates: live `Entity` nodes of the same `entity_type`
/// whose `name` shares the incoming name's leading-character prefix, excluding
/// the entity itself. Bounded by prefix-sharing, so it fits the hot path.
fn block_like(layer: &dyn Layer, entity_type: &str, name: &str, self_cid: &str) -> Result<Vec<(String, String)>> {
    let prefix = name_prefix(name);
    if prefix.is_empty() {
        return Ok(Vec::new());
    }
    let mut params = HashMap::new();
    params.insert("etype".to_owned(), Value::String(entity_type.into()));
    params.insert("pattern".to_owned(), Value::String(format!("{prefix}%").into()));
    let result = layer.execute_query_with_params(
        "MATCH (n:Entity) WHERE n.entity_type = $etype AND n.name LIKE $pattern AND n.retired_at IS NULL \
         RETURN n.canonical_id, n.name",
        params,
    )?;
    Ok(result
        .rows()
        .iter()
        .filter_map(|row| match (row.first(), row.get(1)) {
            (Some(Value::String(cid)), Some(Value::String(name))) => Some((cid.to_string(), name.to_string())),
            _ => None,
        })
        .filter(|(cid, _)| cid != self_cid)
        .collect())
}

/// Leading alphanumeric run of `name`, capped at [`DEFAULT_BLOCK_PREFIX_LEN`].
/// Case is preserved because grafeo's `LIKE` is case-sensitive; pure case
/// variants share a slug and are already collapsed by the exact tier, so they
/// never reach the fuzzy block. Alphanumeric-only by construction, so it never
/// carries a `LIKE` wildcard (`%`/`_`) and needs no escaping.
fn name_prefix(name: &str) -> String {
    name.chars()
        .take_while(|c| c.is_alphanumeric())
        .take(DEFAULT_BLOCK_PREFIX_LEN)
        .collect()
}

/// Reads all live `(canonical_id, name, entity_type)` triples for `Entity`
/// nodes. A missing `entity_type` reads as the empty string so typeless
/// relation-endpoint entities partition together.
fn live_entities(layer: &dyn Layer) -> Result<Vec<(String, String, String)>> {
    let result = layer
        .execute_query("MATCH (n:Entity) WHERE n.retired_at IS NULL RETURN n.canonical_id, n.name, n.entity_type")?;
    Ok(result
        .rows()
        .iter()
        .filter_map(|row| {
            let cid = match row.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => return None,
            };
            let name = match row.get(1) {
                Some(Value::String(s)) => s.to_string(),
                _ => String::new(),
            };
            let entity_type = match row.get(2) {
                Some(Value::String(s)) => s.to_string(),
                _ => String::new(),
            };
            Some((cid, name, entity_type))
        })
        .collect())
}

/// Records a `POSSIBLE_DUPLICATE` edge between two live entities in the
/// canonical high->low direction, unless one already exists. Returns whether a
/// new edge was written. `method` is the tier/metric that flagged the pair (e.g.
/// [`METHOD_FUZZY`]), stored on the edge so review can tell tiers apart. Shared
/// by the fuzzy and semantic tiers so the edge writer is not duplicated.
///
/// A pair an operator has already rejected (a `NOT_DUPLICATE` edge on the
/// canonically-ordered pair) is skipped here so the suppression holds for both the
/// batch sweep and the write-time tier through this single writer.
pub(crate) fn record_possible_duplicate(
    stack: &LayerStack,
    layer_id: &str,
    cid_a: &str,
    cid_b: &str,
    score: f64,
    method: &str,
    actor: &str,
) -> Result<bool> {
    let (high, low) = ordered_pair(cid_a, cid_b);
    let layer = stack.get_layer(layer_id).ok_or_else(|| Error::LayerNotFound {
        id: layer_id.to_owned(),
    })?;
    if possible_duplicate_exists(layer, high, low)? || crate::entity_review::not_duplicate_exists(layer, high, low)? {
        return Ok(false);
    }

    let now_ms = now_millis();
    let mut props = HashMap::with_capacity(3);
    props.insert(EDGE_PROP_SCORE.to_owned(), Value::Float64(score));
    props.insert(EDGE_PROP_DETECTION_METHOD.to_owned(), Value::String(method.into()));
    props.insert(EDGE_PROP_DETECTED_AT.to_owned(), Value::Int64(now_ms));
    stack.insert_edge(layer_id, high, low, POSSIBLE_DUPLICATE_EDGE_TYPE, props, actor)?;
    Ok(true)
}

pub(crate) fn possible_duplicate_exists(layer: &dyn Layer, high: &str, low: &str) -> Result<bool> {
    let mut params = HashMap::new();
    params.insert("high".to_owned(), Value::String(high.into()));
    params.insert("low".to_owned(), Value::String(low.into()));
    let result = layer.execute_query_with_params(
        "MATCH (h {canonical_id: $high})-[r:POSSIBLE_DUPLICATE]->(l {canonical_id: $low}) RETURN count(r)",
        params,
    )?;
    Ok(matches!(
        result.rows().first().and_then(|row| row.first()),
        Some(Value::Int64(n)) if *n > 0
    ))
}

pub(crate) fn now_millis() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before Unix epoch")
        .as_millis() as i64
}

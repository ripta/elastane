//! Same-namespace heuristic predecessor detection for `SUPERSEDES` lineage
//! edges.
//!
//! Ships **detection only**: a pure-read scan that, given a single [`Layer`],
//! returns "for soft-marked orphan X, the live successor in the same
//! `(source_dir, relative_path)` namespace is Y, by rule R, with inputs I."
//! Edge insertion, CLI plumbing, and admin endpoints are layered on by
//! callers.
//!
//! Operates over the soft-marked orphans the orphan-GC scan (see
//! [`crate::gc`]) has already produced. The scan bypasses the auto-applied
//! `retired_at IS NULL` filter for orphan reads via an explicit
//! `retired_at IS NOT NULL` GQL fragment.
//!
//! Matching rule (first match wins per orphan):
//!
//! 1. **anchor-stem.** A live node in the orphan's namespace is the
//!    candidate iff exactly one such live node shares the orphan's anchor
//!    stem (the parent path of the `section_anchor`, with any `#<hash>`
//!    suffix stripped first). Catches heading-rename drift where the
//!    parent hierarchy survives.
//! 2. **body-similarity.** Jaccard similarity over byte-trigram shingles
//!    between the orphan's body and each live node's body in the same
//!    namespace. Fires only when the top score is at least the configured
//!    threshold *and* strictly exceeds the runner-up. Catches sub-chunk
//!    re-splits and ambiguous-stem cases rule 1 cannot resolve.
//! 3. **no-match.** The orphan is reported without a successor;
//!    operator-UX layers skip such orphans when emitting edges.
//!
//! `position match` is intentionally not implemented: section position is
//! not stored on nodes, and a layer-only detection pass has no source file
//! to re-read.
//!
//! Sub-chunk re-split cardinality: each orphan independently picks one
//! successor via the rule chain above. Multiple orphans may converge on
//! the same live successor (many-to-one is consistent with chain
//! transitivity, in which lineage edges point at the immediate
//! predecessor); one orphan never points to multiple successors.

use std::collections::HashMap;
use std::collections::HashSet;

use grafeo::Value;

use elastane_core::Layer;

use crate::Result;

/// Static prefix shared by every document canonical ID. Kept in sync with the
/// authoritative copy in the CLI ingestion module and the matching constant
/// in [`crate::gc`].
const DOC_CANONICAL_ID_PREFIX: &str = "ingest:doc:";

/// Default minimum Jaccard similarity for the body-similarity rule. A score
/// below this threshold causes the rule to skip the orphan.
pub const DEFAULT_BODY_SIMILARITY_THRESHOLD: f64 = 0.5;

/// Method strings recorded on [`HeuristicCandidate::method`]. Stable, lower-
/// kebab-case for operator-UX output.
pub const METHOD_ANCHOR_STEM: &str = "anchor-stem";
pub const METHOD_BODY_SIMILARITY: &str = "body-similarity";
pub const METHOD_NO_MATCH: &str = "no-match";

/// Configuration for the heuristic predecessor-detection pass.
#[derive(Debug, Clone)]
pub struct LineageHeuristicConfig {
    /// Minimum Jaccard similarity (over byte-trigram shingles) for the
    /// body-similarity rule. Below this threshold the rule does not fire.
    /// Defaults to [`DEFAULT_BODY_SIMILARITY_THRESHOLD`].
    pub body_similarity_threshold: f64,
}

impl Default for LineageHeuristicConfig {
    fn default() -> Self {
        Self {
            body_similarity_threshold: DEFAULT_BODY_SIMILARITY_THRESHOLD,
        }
    }
}

/// Per-candidate detection inputs, kept structured (rather than a free-form
/// map) so callers can render dry-run output and structured logs without
/// stringly-typed lookups.
#[derive(Debug, Clone, PartialEq)]
pub struct LineageHeuristicInputs {
    /// The orphan's `section_anchor` (third `:`-segment of the canonical
    /// ID, including any `#<hash>` suffix).
    pub orphan_section_anchor: String,
    /// The orphan's anchor stem (parent path of `orphan_section_anchor`,
    /// or `""` for leaf-level anchors).
    pub orphan_anchor_stem: String,
    /// Live candidates considered in the orphan's namespace (live nodes
    /// in the same `(source_dir, relative_path)`).
    pub live_candidates_considered: usize,
    /// Live candidates that shared the orphan's anchor stem.
    pub anchor_stem_matches: usize,
    /// Set when `method == METHOD_BODY_SIMILARITY`: the winner's Jaccard
    /// score. Also set when the rule was *considered* but did not fire
    /// (top score below threshold, or runner-up within epsilon).
    pub body_similarity_score: Option<f64>,
    /// Runner-up Jaccard score, when at least two live candidates were
    /// scored. `None` when fewer than two candidates existed.
    pub body_similarity_runner_up_score: Option<f64>,
}

/// One detection result. Either a successor was identified (with the rule
/// and inputs that fired) or the orphan was left unmatched.
#[derive(Debug, Clone, PartialEq)]
pub struct HeuristicCandidate {
    pub orphan_canonical_id: String,
    pub namespace_source_dir: String,
    pub namespace_relative_path: String,
    /// `None` when `method == METHOD_NO_MATCH`.
    pub successor_canonical_id: Option<String>,
    /// One of [`METHOD_ANCHOR_STEM`], [`METHOD_BODY_SIMILARITY`],
    /// [`METHOD_NO_MATCH`].
    pub method: &'static str,
    pub inputs: LineageHeuristicInputs,
}

/// Scans `layer` for `SUPERSEDES` candidates using the same-namespace
/// heuristic rule chain.
///
/// Pure-read: the function never calls [`Layer::insert_edge`],
/// [`Layer::remove_node`], or any other mutator.
pub fn scan_heuristic_predecessors(
    layer: &dyn Layer,
    config: &LineageHeuristicConfig,
) -> Result<Vec<HeuristicCandidate>> {
    let orphans = read_soft_marked_orphan_rows(layer)?;
    if orphans.is_empty() {
        return Ok(Vec::new());
    }

    // Group orphans by namespace so each namespace's live rows are read once.
    let mut by_namespace: HashMap<(String, String), Vec<OrphanRow>> = HashMap::new();
    for orphan in orphans {
        let key = (orphan.source_dir.clone(), orphan.relative_path.clone());
        by_namespace.entry(key).or_default().push(orphan);
    }

    let mut out = Vec::new();
    for ((source_dir, relative_path), namespace_orphans) in by_namespace {
        let live = read_live_namespace_rows(layer, &source_dir, &relative_path)?;
        for orphan in namespace_orphans {
            out.push(classify_orphan(&orphan, &live, config));
        }
    }

    // Deterministic output ordering keeps tests and dry-run output stable.
    out.sort_by(|a, b| a.orphan_canonical_id.cmp(&b.orphan_canonical_id));
    Ok(out)
}

/// Applies the rule chain to a single orphan against its namespace's live
/// candidates.
fn classify_orphan(orphan: &OrphanRow, live: &[LiveRow], config: &LineageHeuristicConfig) -> HeuristicCandidate {
    let stem = anchor_stem(&orphan.section_anchor);
    let live_candidates_considered = live.len();

    // Rule 1: anchor-stem.
    let stem_matches: Vec<&LiveRow> = live.iter().filter(|l| anchor_stem(&l.section_anchor) == stem).collect();
    let anchor_stem_matches = stem_matches.len();

    if stem_matches.len() == 1 {
        let winner = stem_matches[0];
        return HeuristicCandidate {
            orphan_canonical_id: orphan.canonical_id.clone(),
            namespace_source_dir: orphan.source_dir.clone(),
            namespace_relative_path: orphan.relative_path.clone(),
            successor_canonical_id: Some(winner.canonical_id.clone()),
            method: METHOD_ANCHOR_STEM,
            inputs: LineageHeuristicInputs {
                orphan_section_anchor: orphan.section_anchor.clone(),
                orphan_anchor_stem: stem.clone(),
                live_candidates_considered,
                anchor_stem_matches,
                body_similarity_score: None,
                body_similarity_runner_up_score: None,
            },
        };
    }

    // Rule 2: body-similarity. Score every live candidate in the namespace
    // (not just the stem-matched ones) so heading renames whose stem also
    // changed remain reachable.
    let scored = score_live_candidates(&orphan.body, live);
    let (top_score, runner_up_score) = top_and_runner_up_scores(&scored);

    let top_decisive = match (top_score, runner_up_score) {
        (Some(top), _) if top < config.body_similarity_threshold => false,
        (Some(top), Some(runner_up)) => top > runner_up,
        (Some(_), None) => true,
        (None, _) => false,
    };

    if top_decisive {
        let winner = &scored[0];
        return HeuristicCandidate {
            orphan_canonical_id: orphan.canonical_id.clone(),
            namespace_source_dir: orphan.source_dir.clone(),
            namespace_relative_path: orphan.relative_path.clone(),
            successor_canonical_id: Some(winner.0.canonical_id.clone()),
            method: METHOD_BODY_SIMILARITY,
            inputs: LineageHeuristicInputs {
                orphan_section_anchor: orphan.section_anchor.clone(),
                orphan_anchor_stem: stem,
                live_candidates_considered,
                anchor_stem_matches,
                body_similarity_score: top_score,
                body_similarity_runner_up_score: runner_up_score,
            },
        };
    }

    HeuristicCandidate {
        orphan_canonical_id: orphan.canonical_id.clone(),
        namespace_source_dir: orphan.source_dir.clone(),
        namespace_relative_path: orphan.relative_path.clone(),
        successor_canonical_id: None,
        method: METHOD_NO_MATCH,
        inputs: LineageHeuristicInputs {
            orphan_section_anchor: orphan.section_anchor.clone(),
            orphan_anchor_stem: stem,
            live_candidates_considered,
            anchor_stem_matches,
            body_similarity_score: top_score,
            body_similarity_runner_up_score: runner_up_score,
        },
    }
}

/// Scores every live candidate against the orphan body, sorted descending
/// by score. Ties are broken by `canonical_id` ascending so the runner-up
/// comparison is deterministic.
fn score_live_candidates<'a>(orphan_body: &str, live: &'a [LiveRow]) -> Vec<(&'a LiveRow, f64)> {
    let mut scored: Vec<(&LiveRow, f64)> = live
        .iter()
        .map(|l| (l, jaccard_trigram_similarity(orphan_body, &l.body)))
        .collect();
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.canonical_id.cmp(&b.0.canonical_id))
    });
    scored
}

/// Pulls the top score and the runner-up out of a sorted-descending score
/// list.
fn top_and_runner_up_scores(scored: &[(&LiveRow, f64)]) -> (Option<f64>, Option<f64>) {
    let top = scored.first().map(|(_, s)| *s);
    let runner_up = scored.get(1).map(|(_, s)| *s);
    (top, runner_up)
}

/// Returns the orphan's anchor stem: the substring up to and including the
/// final `/` in the section anchor (after stripping any `#<hash>` suffix),
/// or `""` for leaf-level anchors. The trailing `/` is preserved so callers
/// can spot "leaf-level orphan" (stem `""`) versus "nested orphan" (stem
/// ending in `/`).
fn anchor_stem(section_anchor: &str) -> String {
    let base = section_anchor.split('#').next().unwrap_or(section_anchor);
    match base.rfind('/') {
        Some(idx) => base[..=idx].to_owned(),
        None => String::new(),
    }
}

/// Byte-trigram Jaccard similarity. Strings shorter than three bytes share
/// no trigrams and therefore return 0.0; two empty bodies also return 0.0
/// (the body-similarity rule should not fire on missing content).
fn jaccard_trigram_similarity(a: &str, b: &str) -> f64 {
    let a_set = byte_trigrams(a);
    let b_set = byte_trigrams(b);
    if a_set.is_empty() || b_set.is_empty() {
        return 0.0;
    }
    let intersection = a_set.intersection(&b_set).count();
    let union = a_set.union(&b_set).count();
    if union == 0 {
        0.0
    } else {
        intersection as f64 / union as f64
    }
}

/// Collects byte-trigram shingles into a set.
fn byte_trigrams(s: &str) -> HashSet<[u8; 3]> {
    let bytes = s.as_bytes();
    if bytes.len() < 3 {
        return HashSet::new();
    }
    let mut set = HashSet::with_capacity(bytes.len() - 2);
    for window in bytes.windows(3) {
        set.insert([window[0], window[1], window[2]]);
    }
    set
}

/// One parsed soft-marked orphan row.
#[derive(Debug, Clone)]
struct OrphanRow {
    canonical_id: String,
    source_dir: String,
    relative_path: String,
    section_anchor: String,
    body: String,
}

/// One parsed live-namespace row.
#[derive(Debug, Clone)]
struct LiveRow {
    canonical_id: String,
    section_anchor: String,
    body: String,
}

/// Reads `(canonical_id, body)` for every soft-marked `Memory` node with a
/// document-ingest canonical ID. The `ingest:doc:` prefix filter happens in
/// Rust to avoid binding the scanner to any particular GQL string-operator
/// dialect, mirroring [`crate::gc`].
fn read_soft_marked_orphan_rows(layer: &dyn Layer) -> Result<Vec<OrphanRow>> {
    let result = layer.execute_query(
        "MATCH (n:Memory) WHERE n.retired_at IS NOT NULL \
         RETURN n.canonical_id, n.body",
    )?;

    let mut rows = Vec::new();
    for row in result.rows() {
        let canonical_id = match row.first() {
            Some(Value::String(s)) => s.to_string(),
            _ => continue,
        };
        let body = match row.get(1) {
            Some(Value::String(s)) => s.to_string(),
            // Nodes without a body string are still valid orphans; they
            // simply cannot win the body-similarity rule.
            _ => String::new(),
        };
        let suffix = match canonical_id.strip_prefix(DOC_CANONICAL_ID_PREFIX) {
            Some(s) => s,
            None => continue,
        };
        let (source_dir, relative_path, section_anchor) = match parse_namespace_and_anchor(suffix) {
            Some(parts) => parts,
            None => continue,
        };
        rows.push(OrphanRow {
            canonical_id,
            source_dir,
            relative_path,
            section_anchor,
            body,
        });
    }
    Ok(rows)
}

/// Reads `(canonical_id, body)` for every live `Memory` node whose
/// canonical ID falls in the orphan's namespace. The namespace prefix is
/// applied in Rust (rather than GQL `LIKE`) for the same dialect-portability
/// reason as the orphan read.
fn read_live_namespace_rows(layer: &dyn Layer, source_dir: &str, relative_path: &str) -> Result<Vec<LiveRow>> {
    let result = layer.execute_query(
        "MATCH (n:Memory) WHERE n.retired_at IS NULL \
         RETURN n.canonical_id, n.body",
    )?;

    let namespace_prefix = format!("{DOC_CANONICAL_ID_PREFIX}{source_dir}:{relative_path}:");
    let mut rows = Vec::new();
    for row in result.rows() {
        let canonical_id = match row.first() {
            Some(Value::String(s)) => s.to_string(),
            _ => continue,
        };
        if !canonical_id.starts_with(&namespace_prefix) {
            continue;
        }
        let body = match row.get(1) {
            Some(Value::String(s)) => s.to_string(),
            _ => String::new(),
        };
        let suffix = canonical_id.strip_prefix(DOC_CANONICAL_ID_PREFIX).unwrap_or("");
        let section_anchor = match parse_namespace_and_anchor(suffix) {
            Some((_, _, anchor)) => anchor,
            None => continue,
        };
        rows.push(LiveRow {
            canonical_id,
            section_anchor,
            body,
        });
    }
    Ok(rows)
}

/// Splits the post-prefix suffix on `:` and returns `(source_dir,
/// relative_path, section_anchor)`. The section anchor is returned as the
/// raw third segment (still carrying any `#<hash>` suffix); callers that
/// need the hash-stripped form pass it through [`anchor_stem`]. Returns
/// `None` when the suffix has fewer than three `:`-delimited segments or
/// any segment is empty.
fn parse_namespace_and_anchor(suffix: &str) -> Option<(String, String, String)> {
    let mut parts = suffix.splitn(3, ':');
    let source_dir = parts.next()?;
    let relative_path = parts.next()?;
    let section_anchor = parts.next()?;
    if source_dir.is_empty() || relative_path.is_empty() || section_anchor.is_empty() {
        return None;
    }
    Some((
        source_dir.to_owned(),
        relative_path.to_owned(),
        section_anchor.to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchor_stem_returns_empty_for_leaf_anchor() {
        assert_eq!(anchor_stem("setup"), "");
        assert_eq!(anchor_stem("_root"), "");
    }

    #[test]
    fn anchor_stem_returns_parent_with_trailing_slash() {
        assert_eq!(anchor_stem("setup/configure-db"), "setup/");
        assert_eq!(anchor_stem("a/b/c"), "a/b/");
    }

    #[test]
    fn anchor_stem_strips_hash_suffix_before_splitting() {
        assert_eq!(anchor_stem("setup#abcd1234"), "");
        assert_eq!(anchor_stem("setup/configure#abcd1234"), "setup/");
        assert_eq!(anchor_stem("a/b/c#deadbeef"), "a/b/");
    }

    #[test]
    fn anchor_stem_handles_empty_input() {
        assert_eq!(anchor_stem(""), "");
        assert_eq!(anchor_stem("#abcd1234"), "");
    }

    #[test]
    fn jaccard_returns_one_for_identical_nontrivial_strings() {
        let s = "lorem ipsum dolor sit amet";
        assert!((jaccard_trigram_similarity(s, s) - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn jaccard_returns_zero_for_disjoint_strings() {
        assert_eq!(jaccard_trigram_similarity("aaaaaa", "bbbbbb"), 0.0);
    }

    #[test]
    fn jaccard_returns_zero_for_short_strings() {
        assert_eq!(jaccard_trigram_similarity("ab", "ab"), 0.0);
        assert_eq!(jaccard_trigram_similarity("a", "abcdef"), 0.0);
        assert_eq!(jaccard_trigram_similarity("", ""), 0.0);
    }

    #[test]
    fn jaccard_reflects_substring_overlap() {
        let s1 = "the quick brown fox";
        let s2 = "the quick brown fox jumps";
        let score = jaccard_trigram_similarity(s1, s2);
        assert!(score > 0.5 && score < 1.0, "expected partial overlap, got {score}");
    }

    #[test]
    fn jaccard_is_symmetric() {
        let a = "alpha bravo charlie";
        let b = "bravo charlie delta";
        assert_eq!(jaccard_trigram_similarity(a, b), jaccard_trigram_similarity(b, a));
    }

    #[test]
    fn parse_namespace_and_anchor_extracts_three_segments() {
        let parts = parse_namespace_and_anchor("docs:guide/intro.md:setup").unwrap();
        assert_eq!(parts.0, "docs");
        assert_eq!(parts.1, "guide/intro.md");
        assert_eq!(parts.2, "setup");
    }

    #[test]
    fn parse_namespace_and_anchor_retains_hash_suffix_on_anchor() {
        let parts = parse_namespace_and_anchor("docs:guide.md:setup#abcd1234").unwrap();
        assert_eq!(parts.2, "setup#abcd1234");
    }

    #[test]
    fn parse_namespace_and_anchor_rejects_short_or_empty_segments() {
        assert!(parse_namespace_and_anchor("docs").is_none());
        assert!(parse_namespace_and_anchor("docs:guide.md").is_none());
        assert!(parse_namespace_and_anchor(":guide.md:setup").is_none());
        assert!(parse_namespace_and_anchor("docs::setup").is_none());
        assert!(parse_namespace_and_anchor("docs:guide.md:").is_none());
    }
}

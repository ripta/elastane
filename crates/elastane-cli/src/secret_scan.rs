//! Document-level and memory-level secret scanning for the ingest path.
//!
//! Wraps `elastane-secret-scanner` with a hybrid threading policy for the
//! document-level pass: scan synchronously on the request thread for inputs
//! at or below `LARGE_DOC_THRESHOLD_BYTES`, and run on
//! `tokio::task::spawn_blocking` above it. Inputs are never bypassed on
//! size — large logs are exactly the shape of input most likely to contain
//! a credential.
//!
//! The memory-level pass runs synchronously on the request thread regardless
//! of size: extracted memory text is small, and an `ExtractionResult` is the
//! sum of a handful of LLM-produced strings.

use elastane_inference::ExtractionResult;
use elastane_secret_scanner::{Hit, Ruleset, scan};

/// Documents at or below this size scan synchronously on the request thread;
/// larger inputs run via `tokio::task::spawn_blocking`.
///
/// The vendored gitleaks ruleset scans at ~5 MiB/s roughly flat across input
/// sizes, so at 256 KiB the sync scan blocks the request thread for ~49 ms,
/// and at 1 MiB it blocks for ~200 ms. 256 KiB keeps small-document latency
/// within the sync path while moving anything that would visibly stall the
/// runtime off-thread; revisit on deployment-class hardware or after a
/// gitleaks bump shifts the per-byte rate.
pub(crate) const LARGE_DOC_THRESHOLD_BYTES: usize = 256 * 1024;

/// Scan `text` against the vendored ruleset, choosing sync vs.
/// `spawn_blocking` based on `LARGE_DOC_THRESHOLD_BYTES`.
///
/// The off-thread path takes an owned copy so the spawned closure can outlive
/// the borrow; for inputs in the multi-hundred-KiB range the allocation is
/// ~five orders of magnitude cheaper than the scan itself, so the round-trip
/// is acceptable.
pub(crate) async fn scan_document_text(text: &str) -> Result<Vec<Hit>, String> {
    if text.len() <= LARGE_DOC_THRESHOLD_BYTES {
        Ok(scan(text, Ruleset::vendored()))
    } else {
        let owned = text.to_owned();
        tokio::task::spawn_blocking(move || scan(&owned, Ruleset::vendored()))
            .await
            .map_err(|e| format!("secret scan task failed: {e}"))
    }
}

/// A secret-scan hit produced by the memory-level pass over an
/// `ExtractionResult`.
///
/// Carries the scanner `Hit` (rule id and byte offsets *within the field*)
/// alongside a free-form `field` label identifying which extracted string
/// tripped the rule (e.g., `"fact[0].text"`, `"entity[1].name"`,
/// `"relation[3].source"`). Like `Hit`, this never carries the matched bytes
/// themselves; callers that need to surface elided context must derive it
/// from the offsets.
#[derive(Debug, Clone)]
pub(crate) struct MemoryHit {
    pub field: String,
    pub hit: Hit,
}

/// Scan every string field of an `ExtractionResult` against the vendored
/// ruleset, returning all hits in field order.
///
/// Always synchronous: an `ExtractionResult` is a small bag of LLM-produced
/// strings (facts, entity names, relation endpoints), and the cost of
/// scanning the whole structure is comparable to scanning a single small
/// document.
pub(crate) fn scan_extraction_result(result: &ExtractionResult) -> Vec<MemoryHit> {
    let ruleset = Ruleset::vendored();
    let mut out = Vec::new();
    for (i, fact) in result.facts.iter().enumerate() {
        push_hits(&mut out, format!("fact[{i}].text"), scan(&fact.text, ruleset));
    }
    for (i, entity) in result.entities.iter().enumerate() {
        push_hits(&mut out, format!("entity[{i}].name"), scan(&entity.name, ruleset));
        push_hits(
            &mut out,
            format!("entity[{i}].entity_type"),
            scan(&entity.entity_type, ruleset),
        );
    }
    for (i, relation) in result.relations.iter().enumerate() {
        push_hits(
            &mut out,
            format!("relation[{i}].source"),
            scan(&relation.source, ruleset),
        );
        push_hits(
            &mut out,
            format!("relation[{i}].target"),
            scan(&relation.target, ruleset),
        );
        push_hits(
            &mut out,
            format!("relation[{i}].relation_type"),
            scan(&relation.relation_type, ruleset),
        );
    }
    out
}

fn push_hits(out: &mut Vec<MemoryHit>, field: String, hits: Vec<Hit>) {
    out.extend(hits.into_iter().map(|hit| MemoryHit {
        field: field.clone(),
        hit,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use elastane_inference::{Entity, Fact, Relation};

    #[tokio::test]
    async fn clean_text_returns_no_hits() {
        let hits = scan_document_text("just a normal note about the weather")
            .await
            .unwrap();
        assert!(hits.is_empty());
    }

    #[tokio::test]
    async fn synthetic_aws_key_is_detected_under_threshold() {
        // AKIA-prefixed access-key-id with the right shape; gitleaks'
        // `aws-access-token` rule picks this up.
        let text = "config: aws_access_key_id = \"AKIAIOSFODNN7EXAMPLE\"";
        assert!(text.len() <= LARGE_DOC_THRESHOLD_BYTES);
        let hits = scan_document_text(text).await.unwrap();
        assert!(!hits.is_empty(), "expected scanner to detect synthetic AWS key");
    }

    #[tokio::test]
    async fn synthetic_aws_key_is_detected_over_threshold() {
        // Pad the document well beyond LARGE_DOC_THRESHOLD_BYTES so the
        // `spawn_blocking` branch runs; embed an AKIA token at the end so
        // we exercise the same scan path without truncation surprises.
        let mut text = "lorem ipsum ".repeat(LARGE_DOC_THRESHOLD_BYTES / 12 + 1);
        assert!(text.len() > LARGE_DOC_THRESHOLD_BYTES);
        text.push_str(" aws_access_key_id=\"AKIAIOSFODNN7EXAMPLE\"");
        let hits = scan_document_text(&text).await.unwrap();
        assert!(
            !hits.is_empty(),
            "expected off-thread scanner to detect synthetic AWS key"
        );
    }

    /// Synthetic AWS access key id from AWS's own documentation; gitleaks'
    /// `aws-access-token` rule detects it. Used in the memory-level scan
    /// tests below as a stable hit-producing value.
    const SYNTHETIC_AKIA_KEY: &str = "AKIAIOSFODNN7EXAMPLE";

    #[test]
    fn scan_extraction_result_empty_returns_no_hits() {
        let result = ExtractionResult::default();
        assert!(scan_extraction_result(&result).is_empty());
    }

    #[test]
    fn scan_extraction_result_clean_extraction_returns_no_hits() {
        let result = ExtractionResult {
            facts: vec![Fact {
                text: "rust is great for systems programming".to_owned(),
            }],
            entities: vec![Entity {
                name: "Rust".to_owned(),
                entity_type: "Language".to_owned(),
            }],
            relations: vec![Relation {
                source: "Rust".to_owned(),
                target: "systems programming".to_owned(),
                relation_type: "is_used_for".to_owned(),
            }],
        };
        assert!(scan_extraction_result(&result).is_empty());
    }

    #[test]
    fn scan_extraction_result_detects_secret_in_fact_text() {
        let result = ExtractionResult {
            facts: vec![Fact {
                text: format!("the API key is {SYNTHETIC_AKIA_KEY}"),
            }],
            ..ExtractionResult::default()
        };
        let hits = scan_extraction_result(&result);
        assert_eq!(hits.len(), 1, "expected one hit, got {hits:?}");
        assert_eq!(hits[0].field, "fact[0].text");
        assert!(!hits[0].hit.rule_id.is_empty());
    }

    #[test]
    fn scan_extraction_result_detects_secret_in_entity_name() {
        // Pad to entity index 2 so the field path's index marker is meaningful.
        let result = ExtractionResult {
            entities: vec![
                Entity {
                    name: "Alice".to_owned(),
                    entity_type: "Person".to_owned(),
                },
                Entity {
                    name: "Bob".to_owned(),
                    entity_type: "Person".to_owned(),
                },
                Entity {
                    name: format!("token-{SYNTHETIC_AKIA_KEY}"),
                    entity_type: "Credential".to_owned(),
                },
            ],
            ..ExtractionResult::default()
        };
        let hits = scan_extraction_result(&result);
        assert_eq!(hits.len(), 1, "expected one hit, got {hits:?}");
        assert_eq!(hits[0].field, "entity[2].name");
    }

    #[test]
    fn scan_extraction_result_detects_secret_in_relation_target() {
        let result = ExtractionResult {
            relations: vec![Relation {
                source: "Alice".to_owned(),
                target: format!("uses-{SYNTHETIC_AKIA_KEY}"),
                relation_type: "uses".to_owned(),
            }],
            ..ExtractionResult::default()
        };
        let hits = scan_extraction_result(&result);
        assert_eq!(hits.len(), 1, "expected one hit, got {hits:?}");
        assert_eq!(hits[0].field, "relation[0].target");
    }
}

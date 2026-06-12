//! Pluggable fact-verification interface: classifies whether two fact statements
//! assert the same proposition.
//!
//! Semantic candidate-generation recalls paraphrase-level duplicate-claim pairs
//! over the fact-retrieval embedding, but a claim and its negation sit at high
//! cosine, so the embedding score is a recall knob, never a merge decision. This
//! interface gates every merge: a verifier classifies each candidate pair as
//! same / contradiction / unrelated, plus an explicit `Ambiguous` escape and a
//! confidence the caller can threshold to bias toward under-merge.
//!
//! The interface is intentionally model-agnostic. The v1 implementation is an
//! LLM-as-judge reusing the configured extraction provider, but an NLI
//! cross-encoder or a tiered design can replace it without touching callers.

use async_trait::async_trait;

use crate::Result;

/// How a verifier classifies a candidate pair of fact statements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FactVerdict {
    /// The two statements assert the same proposition.
    Same,
    /// One statement negates or conflicts with the other.
    Contradiction,
    /// The statements are about different propositions.
    Unrelated,
    /// The verifier could not decide. Also the safe landing for any
    /// unrecognized label, keeping the bias toward under-merge.
    Ambiguous,
}

impl FactVerdict {
    /// Parses a verdict label (case-insensitive). Any unrecognized or empty
    /// label maps to [`FactVerdict::Ambiguous`] so an off-spec judge response
    /// never produces a false `Same`.
    pub fn from_label(label: &str) -> Self {
        match label.trim().to_ascii_lowercase().as_str() {
            "same" => Self::Same,
            "contradiction" => Self::Contradiction,
            "unrelated" => Self::Unrelated,
            _ => Self::Ambiguous,
        }
    }
}

/// A verifier's classification of one candidate pair, with the confidence it
/// assigned. `confidence` is clamped to `[0.0, 1.0]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FactJudgment {
    pub verdict: FactVerdict,
    pub confidence: f64,
}

impl FactJudgment {
    /// Builds a judgment, clamping `confidence` into `[0.0, 1.0]` (and mapping
    /// `NaN` to `0.0`, the most conservative value under the under-merge bias).
    pub fn new(verdict: FactVerdict, confidence: f64) -> Self {
        let confidence = if confidence.is_nan() {
            0.0
        } else {
            confidence.clamp(0.0, 1.0)
        };
        Self { verdict, confidence }
    }
}

/// Classifies whether two fact statements assert the same proposition.
///
/// Implementations must be safe to share across async tasks. The verdict gates
/// merges; the caller applies its own confidence threshold to bias toward
/// under-merge (a low-confidence `Same` should not auto-merge).
#[async_trait]
pub trait FactVerifier: Send + Sync {
    /// Classifies the relationship between two fact statements.
    async fn verify(&self, a: &str, b: &str) -> Result<FactJudgment>;
}

#[cfg(test)]
mod tests {
    use super::{FactJudgment, FactVerdict};

    #[test]
    fn from_label_parses_known_labels_case_insensitively() {
        assert_eq!(FactVerdict::from_label("same"), FactVerdict::Same);
        assert_eq!(FactVerdict::from_label("  SAME "), FactVerdict::Same);
        assert_eq!(FactVerdict::from_label("Contradiction"), FactVerdict::Contradiction);
        assert_eq!(FactVerdict::from_label("UNRELATED"), FactVerdict::Unrelated);
        assert_eq!(FactVerdict::from_label("ambiguous"), FactVerdict::Ambiguous);
    }

    #[test]
    fn from_label_maps_unknown_to_ambiguous() {
        assert_eq!(FactVerdict::from_label(""), FactVerdict::Ambiguous);
        assert_eq!(FactVerdict::from_label("maybe"), FactVerdict::Ambiguous);
        assert_eq!(FactVerdict::from_label("yes"), FactVerdict::Ambiguous);
    }

    #[test]
    fn new_clamps_confidence() {
        assert_eq!(FactJudgment::new(FactVerdict::Same, 1.5).confidence, 1.0);
        assert_eq!(FactJudgment::new(FactVerdict::Same, -0.2).confidence, 0.0);
        assert_eq!(FactJudgment::new(FactVerdict::Same, f64::NAN).confidence, 0.0);
        assert_eq!(FactJudgment::new(FactVerdict::Same, 0.7).confidence, 0.7);
    }
}

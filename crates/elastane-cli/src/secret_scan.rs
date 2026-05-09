//! Document-level secret scanning for the ingest path.
//!
//! Wraps `elastane-secret-scanner` with a hybrid threading policy: scan
//! synchronously on the request thread for inputs at or below
//! `LARGE_DOC_THRESHOLD_BYTES`, and run on `tokio::task::spawn_blocking`
//! above it. Inputs are never bypassed on size — large logs are exactly
//! the shape of input most likely to contain a credential.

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

#[cfg(test)]
mod tests {
    use super::*;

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
}

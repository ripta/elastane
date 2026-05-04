//! GitHub-style slugger for markdown heading hierarchies.
//!
//! Used to derive the `section_anchor` component of deterministic document
//! canonical IDs (`ingest:doc:{source_dir}:{relative_path}:{section_anchor}`).
//! The collapsing-runs behavior is what makes the slug absorb trivial heading
//! edits (extra whitespace, comma vs. em-dash, case changes, trailing
//! punctuation) so unchanged sections dedup on re-ingest.
//!
//! Recipe per heading: lowercase, collapse each run of non-`[a-z0-9]` chars
//! to a single `-`, trim leading/trailing `-`. Hierarchies join with `/`.
//!
//! ASCII-only: non-ASCII characters fail `is_ascii_alphanumeric` and are
//! treated as separators. Empty input yields an empty string; the slugger
//! does not error on emptiness — that surfaces downstream via the
//! canonical-ID length check.

#[allow(dead_code)]
pub(crate) fn slug_heading(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_dash = true;
    for ch in text.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    if out.ends_with('-') {
        out.pop();
    }
    out
}

#[allow(dead_code)]
pub(crate) fn slug_section_anchor(hierarchy: &[String]) -> String {
    hierarchy.iter().map(|h| slug_heading(h)).collect::<Vec<_>>().join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_heading_basic() {
        assert_eq!(slug_heading("Setup"), "setup");
    }

    #[test]
    fn slug_heading_lowercases() {
        assert_eq!(slug_heading("SETUP"), "setup");
        assert_eq!(slug_heading("SeTuP"), "setup");
    }

    #[test]
    fn slug_heading_collapses_run() {
        assert_eq!(slug_heading("Setup, Steps"), "setup-steps");
        assert_eq!(slug_heading("Setup—Steps"), "setup-steps");
        assert_eq!(slug_heading("Setup  Steps"), "setup-steps");
    }

    #[test]
    fn slug_heading_collapses_existing_hyphens() {
        assert_eq!(slug_heading("Setup--Steps"), "setup-steps");
        assert_eq!(slug_heading("Setup - Steps"), "setup-steps");
    }

    #[test]
    fn slug_heading_trims_edges() {
        assert_eq!(slug_heading("  Setup  "), "setup");
        assert_eq!(slug_heading("-Setup-"), "setup");
        assert_eq!(slug_heading("...Setup..."), "setup");
    }

    #[test]
    fn slug_heading_trivial_edits_match() {
        let canonical = slug_heading("Setup");
        assert_eq!(slug_heading("Setup."), canonical);
        assert_eq!(slug_heading("Setup:"), canonical);
        assert_eq!(slug_heading("Setup,"), canonical);
        assert_eq!(slug_heading("setup"), canonical);
        assert_eq!(slug_heading(" Setup "), canonical);
    }

    #[test]
    fn slug_heading_alphanumeric_only() {
        assert_eq!(slug_heading("Step 1"), "step-1");
        assert_eq!(slug_heading("v2 release"), "v2-release");
    }

    #[test]
    fn slug_heading_non_ascii_is_separator() {
        assert_eq!(slug_heading("Café Setup"), "caf-setup");
        assert_eq!(slug_heading("naïve approach"), "na-ve-approach");
    }

    #[test]
    fn slug_heading_empty_string() {
        assert_eq!(slug_heading(""), "");
    }

    #[test]
    fn slug_heading_only_separators() {
        assert_eq!(slug_heading("   ---  "), "");
        assert_eq!(slug_heading("!!!"), "");
        assert_eq!(slug_heading("日本語"), "");
    }

    #[test]
    fn slug_section_anchor_joins_with_slash() {
        let hierarchy = vec!["Setup".to_string(), "Configure DB".to_string()];
        assert_eq!(slug_section_anchor(&hierarchy), "setup/configure-db");
    }

    #[test]
    fn slug_section_anchor_empty_hierarchy() {
        assert_eq!(slug_section_anchor(&[]), "");
    }

    #[test]
    fn slug_section_anchor_preserves_empty_segments() {
        let hierarchy = vec!["Setup".to_string(), "日本語".to_string(), "Configure".to_string()];
        assert_eq!(slug_section_anchor(&hierarchy), "setup//configure");
    }

    #[test]
    fn slug_section_anchor_single_heading() {
        let hierarchy = vec!["Introduction".to_string()];
        assert_eq!(slug_section_anchor(&hierarchy), "introduction");
    }
}

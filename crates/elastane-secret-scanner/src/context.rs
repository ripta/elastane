//! Build a small, safe context window around a scanner hit.
//!
//! The matched span itself is replaced by a fixed `[...]` placeholder; the
//! returned string carries enough surrounding text for an operator to locate
//! the hit in the source, but never carries the matched bytes themselves.
//!
//! Partial reveals (first/last N bytes of the matched span) are not
//! permitted: many credential formats have predictable non-secret prefixes
//! (e.g. `AKIA`, `ghp_`), so leaking just the first N bytes is information
//! disclosure, not redaction. The entire span is replaced atomically by
//! `[...]`.
//!
//! `context_chars` is measured in *characters* rather than bytes so the
//! returned window is intelligible regardless of input encoding and so
//! slicing into a multi-byte UTF-8 sequence cannot panic.

/// Default size of the surrounding-context window, in characters, on either
/// side of the matched span. Picked to be large enough for operators to
/// recognize the surrounding identifier or assignment ("AWS_KEY = '[...]'")
/// without giving an attacker a meaningful slice of the secret material.
pub const DEFAULT_CONTEXT_CHARS: usize = 20;

/// Marker substituted in place of the matched span. Fixed placeholder;
/// partial reveals (first/last N bytes) are not permitted.
pub const ELISION_MARKER: &str = "[...]";

/// Build a context window around the byte range `[start, end)` in `text`,
/// with the matched span replaced by [`ELISION_MARKER`].
///
/// `context_chars` is the number of *characters* (not bytes) to include on
/// each side of the matched span. The window is clamped at the document
/// boundaries.
///
/// Returns `[...]` (and only that) when the inputs are degenerate (empty
/// text, span outside the text, or `start > end`); never panics.
pub fn elide_context(text: &str, start: usize, end: usize, context_chars: usize) -> String {
    if text.is_empty() || start > end || end > text.len() {
        return ELISION_MARKER.to_owned();
    }
    let lead = lead_window(text, start, context_chars);
    let trail = trail_window(text, end, context_chars);
    let mut out = String::with_capacity(lead.len() + ELISION_MARKER.len() + trail.len());
    out.push_str(lead);
    out.push_str(ELISION_MARKER);
    out.push_str(trail);
    out
}

/// Walk back at most `chars` characters from the byte boundary `end_byte`,
/// returning the slice `[start_byte, end_byte)` where `start_byte` lands on
/// a char boundary at or after the requested character count.
fn lead_window(text: &str, end_byte: usize, chars: usize) -> &str {
    if end_byte == 0 || chars == 0 {
        return "";
    }
    // Walk character by character backwards from `end_byte` so we never slice
    // mid-codepoint and so `chars` counts characters (not bytes).
    let mut start_byte = end_byte;
    let mut taken = 0;
    let prefix = &text[..end_byte];
    for (idx, _) in prefix.char_indices().rev() {
        start_byte = idx;
        taken += 1;
        if taken == chars {
            break;
        }
    }
    &text[start_byte..end_byte]
}

/// Walk forward at most `chars` characters from the byte boundary
/// `start_byte`, returning the slice `[start_byte, end_byte)` where
/// `end_byte` lands on a char boundary at or before the requested character
/// count.
fn trail_window(text: &str, start_byte: usize, chars: usize) -> &str {
    if start_byte >= text.len() || chars == 0 {
        return "";
    }
    let suffix = &text[start_byte..];
    let mut end_offset = suffix.len();
    let mut taken = 0;
    let mut indices = suffix.char_indices();
    indices.next(); // skip 0; we want the *next* boundary after each char
    for (idx, _) in indices {
        taken += 1;
        if taken == chars {
            end_offset = idx;
            return &suffix[..end_offset];
        }
    }
    // We didn't reach `chars` characters, but we did consume up to the end.
    // `taken` may still be < chars; return the whole remainder.
    if taken < chars {
        return suffix;
    }
    &suffix[..end_offset]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_midpoint_elides_match_and_keeps_context() {
        // "config: aws_access_key_id = \"AKIAIOSFODNN7EXAMPLE\""
        //  0         1         2         3         4         5
        //  0123456789012345678901234567890123456789012345678901
        let text = "config: aws_access_key_id = \"AKIAIOSFODNN7EXAMPLE\"";
        let needle = "AKIAIOSFODNN7EXAMPLE";
        let start = text.find(needle).unwrap();
        let end = start + needle.len();

        let out = elide_context(text, start, end, 20);

        assert!(out.contains(ELISION_MARKER));
        assert!(!out.contains(needle), "elision leaked matched bytes: {out:?}");
        // Surrounding context retained: the assignment leading up to the span
        // should be visible even though the matched bytes are not. With
        // `context_chars=20` the leading `a` of `aws_access_key_id` is one
        // character past the window, so check the suffix that does fit.
        assert!(out.contains("access_key_id"), "expected lead context: {out:?}");
    }

    #[test]
    fn span_at_start_yields_no_lead() {
        let text = "AKIAIOSFODNN7EXAMPLE rest of line";
        let needle = "AKIAIOSFODNN7EXAMPLE";
        let out = elide_context(text, 0, needle.len(), 10);
        // Output starts with the marker — no leading bytes.
        assert!(out.starts_with(ELISION_MARKER), "lead unexpectedly populated: {out:?}");
        assert!(out.contains(" rest of"));
        assert!(!out.contains(needle));
    }

    #[test]
    fn span_at_end_yields_no_trail() {
        let text = "preamble AKIAIOSFODNN7EXAMPLE";
        let needle = "AKIAIOSFODNN7EXAMPLE";
        let start = text.find(needle).unwrap();
        let out = elide_context(text, start, text.len(), 10);
        assert!(out.ends_with(ELISION_MARKER), "trail unexpectedly populated: {out:?}");
        assert!(out.contains("preamble"));
        assert!(!out.contains(needle));
    }

    #[test]
    fn zero_context_returns_just_marker() {
        let text = "preamble AKIAIOSFODNN7EXAMPLE trailing";
        let needle = "AKIAIOSFODNN7EXAMPLE";
        let start = text.find(needle).unwrap();
        let end = start + needle.len();
        let out = elide_context(text, start, end, 0);
        assert_eq!(out, ELISION_MARKER);
        assert!(!out.contains(needle));
    }

    #[test]
    fn empty_text_returns_marker_only() {
        let out = elide_context("", 0, 0, 20);
        assert_eq!(out, ELISION_MARKER);
    }

    #[test]
    fn out_of_range_inputs_return_marker_only() {
        // start > end
        assert_eq!(elide_context("abc", 2, 1, 5), ELISION_MARKER);
        // end past the text
        assert_eq!(elide_context("abc", 0, 99, 5), ELISION_MARKER);
    }

    #[test]
    fn multibyte_chars_in_lead_are_clamped_to_boundaries() {
        // Each 'é' is two bytes in UTF-8. With context_chars=3 we should
        // walk back exactly 3 chars from the match start, regardless of
        // their byte width.
        let text = "ééé AKIAIOSFODNN7EXAMPLE";
        let needle = "AKIAIOSFODNN7EXAMPLE";
        let start = text.find(needle).unwrap();
        let end = start + needle.len();
        let out = elide_context(text, start, end, 3);
        // Three characters of lead: the space and two 'é's, or three 'é's;
        // the implementation walks backwards from the match start, counting
        // characters, so this should not panic and should include the space.
        assert!(out.contains(ELISION_MARKER));
        assert!(!out.contains(needle));
        // Sanity: the lead must be valid UTF-8 (it is — it's a `&str`).
        assert!(out.is_char_boundary(out.find(ELISION_MARKER).unwrap()));
    }

    #[test]
    fn multibyte_chars_in_trail_are_clamped_to_boundaries() {
        let text = "AKIAIOSFODNN7EXAMPLE éééé";
        let needle = "AKIAIOSFODNN7EXAMPLE";
        let end = needle.len();
        let out = elide_context(text, 0, end, 3);
        assert!(out.starts_with(ELISION_MARKER));
        assert!(!out.contains(needle));
    }

    #[test]
    fn context_window_smaller_than_available_text_is_respected() {
        // Long surrounding text but a small window: the window must not run
        // away past `context_chars`.
        let text = "x".repeat(100) + "AKIAIOSFODNN7EXAMPLE" + &"y".repeat(100);
        let needle = "AKIAIOSFODNN7EXAMPLE";
        let start = text.find(needle).unwrap();
        let end = start + needle.len();
        let out = elide_context(&text, start, end, 5);
        // 5 chars of x, marker, 5 chars of y.
        assert_eq!(out, format!("xxxxx{ELISION_MARKER}yyyyy"));
        assert!(!out.contains(needle));
    }

    #[test]
    fn never_contains_matched_bytes_property() {
        // Property-style: across a handful of placements, the elided string
        // must never contain a contiguous copy of the matched span.
        let needle = "AKIAIOSFODNN7EXAMPLE";
        for prefix_len in [0usize, 1, 7, 50] {
            for suffix_len in [0usize, 1, 7, 50] {
                let text = format!("{}{}{}", "p".repeat(prefix_len), needle, "s".repeat(suffix_len),);
                let start = prefix_len;
                let end = start + needle.len();
                for cw in [0usize, 1, 5, 10, 100] {
                    let out = elide_context(&text, start, end, cw);
                    assert!(
                        !out.contains(needle),
                        "leaked matched bytes: prefix={prefix_len} suffix={suffix_len} cw={cw} out={out:?}"
                    );
                }
            }
        }
    }
}

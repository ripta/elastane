//! Replace matched spans in scanner output with markers.
//!
//! `redact_text` consumes a list of [`Hit`]s and produces a redacted copy of
//! the input where each matched span is replaced by `[REDACTED:<rule_id>]`.
//! The matched bytes never appear in the output, never appear in the returned
//! tuple list, and never appear in any diagnostic surface that consumes
//! either.
//!
//! Overlapping hits — two rules matching ranges that touch or overlap — are
//! coalesced into a single marker (using the leftmost rule_id), and every
//! coalesced rule_id is recorded in the returned tuple list pointing at the
//! same `redacted_offset`. This keeps the output deterministic regardless of
//! rule evaluation order and prevents the marker for one hit from being
//! re-redacted as part of an overlapping hit.

use crate::scanner::Hit;

/// A single redaction record: which rule fired at what original byte offset
/// and where the replacement marker now sits in the redacted text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionTuple {
    pub rule_id: String,
    /// Byte offset of the matched span's first byte in the *original* text.
    pub original_offset: usize,
    /// Byte offset of the replacement marker's first byte in the *redacted*
    /// text. Multiple `RedactionTuple`s may share the same `redacted_offset`
    /// when their original spans coalesced into a single marker.
    pub redacted_offset: usize,
}

/// Replace each hit's matched span with `[REDACTED:<rule_id>]`. Returns the
/// redacted string and a list of [`RedactionTuple`]s, one per input hit, in
/// hit order.
///
/// Coalescing: hits whose `[start, end)` ranges overlap or touch are merged
/// into a single span; the marker for that span uses the leftmost hit's
/// rule_id, and every merged hit's `RedactionTuple` points at the same
/// `redacted_offset`. The leftmost rule_id is the one in the marker because
/// `Hit` order is `(start, end)` after [`scan`], so the choice is stable.
///
/// The function tolerates unsorted input by sorting a working copy of hits
/// before the merge pass.
///
/// [`scan`]: crate::scan
pub fn redact_text(text: &str, hits: &[Hit]) -> (String, Vec<RedactionTuple>) {
    if hits.is_empty() {
        return (text.to_owned(), Vec::new());
    }

    let mut indexed: Vec<(usize, &Hit)> = hits.iter().enumerate().collect();
    indexed.sort_by_key(|(_, h)| (h.start, h.end));

    let mut redacted = String::with_capacity(text.len());
    let mut tuples: Vec<Option<RedactionTuple>> = vec![None; hits.len()];

    let mut cursor: usize = 0;
    let mut i = 0;
    while i < indexed.len() {
        let (orig_idx, hit) = indexed[i];
        let span_start = hit.start;
        let mut span_end = hit.end;
        let mut group: Vec<(usize, &Hit)> = vec![(orig_idx, hit)];

        let mut j = i + 1;
        while j < indexed.len() {
            let (next_orig_idx, next_hit) = indexed[j];
            if next_hit.start <= span_end {
                if next_hit.end > span_end {
                    span_end = next_hit.end;
                }
                group.push((next_orig_idx, next_hit));
                j += 1;
            } else {
                break;
            }
        }

        // Spans that already moved past `cursor` are fully covered by an
        // earlier coalesced group; the inner loop above merges adjacent and
        // overlapping spans, so reaching here with `span_start < cursor` means
        // the input had non-monotonic offsets that the sort already resolved.
        if span_start < cursor {
            // Merge this group into the previously emitted marker rather than
            // emit a new one, by attributing every tuple to the previous
            // marker's offset. The previous marker started at
            // `redacted.len() - last_marker_len`; recover it from the most
            // recent recorded tuple.
            let prev_offset = tuples
                .iter()
                .filter_map(|t| t.as_ref())
                .next_back()
                .map(|t| t.redacted_offset)
                .unwrap_or(0);
            for (orig_idx, hit) in group {
                tuples[orig_idx] = Some(RedactionTuple {
                    rule_id: hit.rule_id.clone(),
                    original_offset: hit.start,
                    redacted_offset: prev_offset,
                });
            }
            i = j;
            continue;
        }

        redacted.push_str(&text[cursor..span_start]);
        let marker_offset = redacted.len();
        let leftmost_rule = group[0].1.rule_id.as_str();
        redacted.push_str("[REDACTED:");
        redacted.push_str(leftmost_rule);
        redacted.push(']');

        for (orig_idx, hit) in group {
            tuples[orig_idx] = Some(RedactionTuple {
                rule_id: hit.rule_id.clone(),
                original_offset: hit.start,
                redacted_offset: marker_offset,
            });
        }

        cursor = span_end;
        i = j;
    }

    redacted.push_str(&text[cursor..]);

    let tuples = tuples
        .into_iter()
        .map(|t| t.expect("every input hit must produce a tuple"))
        .collect();

    (redacted, tuples)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(rule_id: &str, start: usize, end: usize) -> Hit {
        Hit {
            rule_id: rule_id.to_owned(),
            start,
            end,
        }
    }

    #[test]
    fn no_hits_returns_input_unchanged() {
        let (out, tuples) = redact_text("hello world", &[]);
        assert_eq!(out, "hello world");
        assert!(tuples.is_empty());
    }

    #[test]
    fn single_hit_replaces_with_marker() {
        let text = "key=AKIAIOSFODNN7EXAMPLE end";
        let hits = [hit("aws-access-token", 4, 24)];
        let (out, tuples) = redact_text(text, &hits);
        assert_eq!(out, "key=[REDACTED:aws-access-token] end");
        assert_eq!(tuples.len(), 1);
        assert_eq!(tuples[0].rule_id, "aws-access-token");
        assert_eq!(tuples[0].original_offset, 4);
        assert_eq!(tuples[0].redacted_offset, 4);
    }

    #[test]
    fn redacted_offset_points_at_marker_start() {
        let text = "prefix sk-12345678 suffix";
        let hits = [hit("fake", 7, 18)];
        let (out, tuples) = redact_text(text, &hits);
        let marker = "[REDACTED:fake]";
        let off = tuples[0].redacted_offset;
        assert_eq!(&out[off..off + marker.len()], marker);
    }

    #[test]
    fn redacted_text_never_contains_matched_bytes() {
        let secret = "AKIAIOSFODNN7EXAMPLE";
        let text = format!("config: aws_access_key_id = \"{secret}\"");
        let start = text.find(secret).unwrap();
        let end = start + secret.len();
        let (out, _) = redact_text(&text, &[hit("aws-access-token", start, end)]);
        assert!(!out.contains(secret), "redacted output leaked matched bytes");
    }

    #[test]
    fn multiple_disjoint_hits_each_get_their_own_marker() {
        let text = "AAAA xxxx BBBB";
        // 4-char spans at 0..4 and 10..14, separated by 6 chars.
        let hits = [hit("alpha", 0, 4), hit("beta", 10, 14)];
        let (out, tuples) = redact_text(text, &hits);
        assert_eq!(out, "[REDACTED:alpha] xxxx [REDACTED:beta]");
        assert_eq!(tuples.len(), 2);
        assert_ne!(tuples[0].redacted_offset, tuples[1].redacted_offset);
    }

    #[test]
    fn overlapping_hits_coalesce_into_single_marker() {
        // Two rules match overlapping spans. Marker uses the leftmost rule_id
        // (alpha at start=0); both tuples share `redacted_offset = 0`.
        let text = "abcdefgh trailing";
        let hits = [hit("alpha", 0, 6), hit("beta", 3, 8)];
        let (out, tuples) = redact_text(text, &hits);
        assert_eq!(out, "[REDACTED:alpha] trailing");
        assert_eq!(tuples.len(), 2);
        assert_eq!(tuples[0].redacted_offset, tuples[1].redacted_offset);
        assert_eq!(tuples[0].rule_id, "alpha");
        assert_eq!(tuples[1].rule_id, "beta");
    }

    #[test]
    fn touching_hits_coalesce() {
        // hit1 ends at 4, hit2 starts at 4 — adjacent but not overlapping.
        // Coalesce so the redacted output isn't `[REDACTED:a][REDACTED:b]`,
        // which would re-introduce a substring boundary an attacker could
        // exploit.
        let text = "abcdefgh";
        let hits = [hit("a", 0, 4), hit("b", 4, 8)];
        let (out, tuples) = redact_text(text, &hits);
        assert_eq!(out, "[REDACTED:a]");
        assert_eq!(tuples.len(), 2);
        assert_eq!(tuples[0].redacted_offset, tuples[1].redacted_offset);
    }

    #[test]
    fn unsorted_input_is_handled() {
        // Caller passes hits out of order; redact_text must sort internally.
        let text = "AAAA xxxx BBBB";
        let hits = [hit("beta", 10, 14), hit("alpha", 0, 4)];
        let (out, tuples) = redact_text(text, &hits);
        assert_eq!(out, "[REDACTED:alpha] xxxx [REDACTED:beta]");
        // Tuples are returned in input order.
        assert_eq!(tuples[0].rule_id, "beta");
        assert_eq!(tuples[1].rule_id, "alpha");
    }

    #[test]
    fn original_offsets_track_input_positions() {
        let text = "AAAA xxxx BBBB";
        let hits = [hit("alpha", 0, 4), hit("beta", 10, 14)];
        let (_, tuples) = redact_text(text, &hits);
        assert_eq!(tuples[0].original_offset, 0);
        assert_eq!(tuples[1].original_offset, 10);
    }
}

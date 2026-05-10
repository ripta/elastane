use crate::allowlist::Allowlist;
use crate::rules::{Rule, Ruleset};

/// A single secret-detection hit.
///
/// Carries the rule id and the byte offsets of the matched span in the input,
/// but never the matched bytes themselves. Avoid carrying the matched material
/// across diagnostic surfaces; keeping it out of `Hit` closes the most likely
/// accidental-leak path (logging or returning the scanner's output verbatim).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub rule_id: String,
    pub start: usize,
    pub end: usize,
}

/// Scan `text` against every rule in `ruleset`, returning all hits in the
/// order they are found.
///
/// Per-rule semantics, in order of evaluation for each rule:
///
/// 1. If the rule has a `keywords` list, skip the regex unless `text`
///    contains at least one keyword (ASCII case-insensitive substring).
/// 2. Run the regex against `text` and collect every match.
/// 3. If the rule has an `entropy` threshold, drop matches whose Shannon
///    entropy (bits per byte over the matched span) is below the threshold.
pub fn scan(text: &str, ruleset: &Ruleset) -> Vec<Hit> {
    scan_with_allowlist(text, ruleset, &Allowlist::empty())
}

/// Like [`scan`], but consults `allowlist` before producing each hit. Hits
/// whose `(rule_id, matched_bytes)` are suppressed by an in-scope entry are
/// dropped before sorting.
///
/// The allowlist is expected to carry only entries that apply to the current
/// scan's scope (see `LayerRegistry::load_active_allowlist` and the
/// scope-aware builder in the CLI for the assembly path); this function does
/// not perform scope filtering itself.
pub fn scan_with_allowlist(text: &str, ruleset: &Ruleset, allowlist: &Allowlist) -> Vec<Hit> {
    let mut hits = Vec::new();
    let lower_cache = LazyLower::new(text);
    for rule in &ruleset.rules {
        if rule.regex.is_none() {
            // Path-only rules (e.g., `pkcs12-file`) have no content pattern.
            continue;
        }
        if !keywords_present(&rule.keywords, &lower_cache) {
            continue;
        }
        scan_rule(text, rule, allowlist, &mut hits);
    }
    hits.sort_by_key(|h| (h.start, h.end));
    hits
}

fn scan_rule(text: &str, rule: &Rule, allowlist: &Allowlist, out: &mut Vec<Hit>) {
    let Some(regex) = &rule.regex else {
        return;
    };
    for m in regex.find_iter(text) {
        if let Some(threshold) = rule.entropy {
            if shannon_entropy(m.as_str().as_bytes()) < threshold {
                continue;
            }
        }
        if allowlist.suppresses(&rule.id, m.as_str()) {
            continue;
        }
        out.push(Hit {
            rule_id: rule.id.clone(),
            start: m.start(),
            end: m.end(),
        });
    }
}

fn keywords_present(keywords: &[String], lower: &LazyLower<'_>) -> bool {
    if keywords.is_empty() {
        return true;
    }
    let lowered = lower.get();
    keywords.iter().any(|k| {
        // Keywords in the gitleaks ruleset are already lowercase, but be defensive.
        let needle = k.to_ascii_lowercase();
        lowered.contains(&needle)
    })
}

/// Shannon entropy in bits per byte for the given slice. Returns 0.0 for an
/// empty slice.
fn shannon_entropy(bytes: &[u8]) -> f64 {
    if bytes.is_empty() {
        return 0.0;
    }
    let mut counts = [0u32; 256];
    for &b in bytes {
        counts[b as usize] += 1;
    }
    let len = bytes.len() as f64;
    let mut entropy = 0.0_f64;
    for &c in counts.iter() {
        if c > 0 {
            let p = c as f64 / len;
            entropy -= p * p.log2();
        }
    }
    entropy
}

/// Computes the ASCII-lowercase form of `text` lazily, so a ruleset full of
/// keyword-prefiltered rules pays the lowercase cost once instead of N times.
struct LazyLower<'a> {
    text: &'a str,
    cache: std::cell::OnceCell<String>,
}

impl<'a> LazyLower<'a> {
    fn new(text: &'a str) -> Self {
        Self {
            text,
            cache: std::cell::OnceCell::new(),
        }
    }

    fn get(&self) -> &str {
        self.cache.get_or_init(|| self.text.to_ascii_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::Ruleset;

    fn ruleset_from(toml: &str) -> Ruleset {
        Ruleset::from_toml(toml).unwrap()
    }

    #[test]
    fn empty_input_yields_no_hits() {
        let rs = ruleset_from(
            r#"
            [[rules]]
            id = "always"
            description = "always matches a token"
            regex = '''token'''
            keywords = ["token"]
        "#,
        );
        assert!(scan("", &rs).is_empty());
    }

    #[test]
    fn positive_match_returns_correct_offsets() {
        let rs = ruleset_from(
            r#"
            [[rules]]
            id = "fake-key"
            description = "Fake key"
            regex = '''sk-[a-z0-9]{8}'''
            keywords = ["sk-"]
        "#,
        );
        let text = "leading sk-abcdef12 trailing";
        let hits = scan(text, &rs);
        assert_eq!(hits.len(), 1);
        let h = &hits[0];
        assert_eq!(h.rule_id, "fake-key");
        assert_eq!(&text[h.start..h.end], "sk-abcdef12");
    }

    #[test]
    fn multiple_matches_are_returned_in_offset_order() {
        let rs = ruleset_from(
            r#"
            [[rules]]
            id = "fake-key"
            description = "Fake key"
            regex = '''sk-[a-z0-9]{8}'''
            keywords = ["sk-"]
        "#,
        );
        let text = "first sk-aaaa1111 then sk-bbbb2222";
        let hits = scan(text, &rs);
        assert_eq!(hits.len(), 2);
        assert!(hits[0].start < hits[1].start);
        assert_eq!(&text[hits[0].start..hits[0].end], "sk-aaaa1111");
        assert_eq!(&text[hits[1].start..hits[1].end], "sk-bbbb2222");
    }

    #[test]
    fn entropy_filter_drops_low_entropy_matches() {
        let rs = ruleset_from(
            r#"
            [[rules]]
            id = "fake-hex"
            description = "Hex blob"
            regex = '''[a-f0-9]{32}'''
            entropy = 3.5
        "#,
        );
        // 32 'a's: extremely low entropy (0.0), even though it matches the regex.
        let low = "padding aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa padding";
        // 32 hex chars with diverse symbols: high entropy.
        let high = "padding 9f3a7b2c4e8d1a6b5c0e9f2d3a8b7c4d padding";
        assert!(scan(low, &rs).is_empty());
        let hits = scan(high, &rs);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].rule_id, "fake-hex");
    }

    #[test]
    fn keyword_prefilter_skips_when_keyword_absent() {
        // The regex would match `token-12345678` if it were ever run, but the
        // input does not contain the keyword "token", so the regex must be
        // skipped entirely. Use a regex that would also match plain hex to
        // make the assertion strict — only the keyword filter should keep
        // this from firing.
        let rs = ruleset_from(
            r#"
            [[rules]]
            id = "kw-only"
            description = "Keyword-gated rule"
            regex = '''[a-z0-9]{8}'''
            keywords = ["token"]
        "#,
        );
        // No "token" substring; the regex `[a-z0-9]{8}` would match `aaaaaaaa`,
        // but the keyword filter should short-circuit.
        let text = "aaaaaaaa bbbbbbbb cccccccc";
        assert!(scan(text, &rs).is_empty());
    }

    #[test]
    fn keyword_prefilter_is_case_insensitive() {
        let rs = ruleset_from(
            r#"
            [[rules]]
            id = "kw-case"
            description = "Case insensitive keyword"
            regex = '''[A-Z]{4}'''
            keywords = ["token"]
        "#,
        );
        let text = "TOKEN ABCD";
        let hits = scan(text, &rs);
        assert_eq!(hits.len(), 2);
    }

    #[test]
    fn no_keywords_means_always_run_regex() {
        let rs = ruleset_from(
            r#"
            [[rules]]
            id = "no-kw"
            description = "Unconditional"
            regex = '''xyz'''
        "#,
        );
        let hits = scan("abc xyz def", &rs);
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn shannon_entropy_known_values() {
        // All same byte → 0 bits.
        assert!((shannon_entropy(b"aaaa") - 0.0).abs() < 1e-9);
        // Two equally-likely bytes → 1 bit.
        assert!((shannon_entropy(b"abab") - 1.0).abs() < 1e-9);
        // Empty → 0.
        assert_eq!(shannon_entropy(b""), 0.0);
    }

    #[test]
    fn vendored_ruleset_catches_synthetic_aws_key() {
        // AKIA-prefixed access key id with the right shape; this is a
        // canonical gitleaks-detectable pattern that should hit
        // `aws-access-token` in any recent gitleaks default config.
        let text = "config: aws_access_key_id = \"AKIAIOSFODNN7EXAMPLE\"";
        let hits = scan(text, Ruleset::vendored());
        assert!(
            !hits.is_empty(),
            "expected vendored ruleset to detect a synthetic AWS access key id"
        );
    }

    // ── scan_with_allowlist ─────────────────────────────────────────

    use crate::allowlist::{Allowlist, CompiledAllowlistEntry};

    fn fake_key_ruleset() -> Ruleset {
        ruleset_from(
            r#"
            [[rules]]
            id = "fake-key"
            description = "Fake key"
            regex = '''sk-[a-z0-9]{8}'''
            keywords = ["sk-"]
        "#,
        )
    }

    #[test]
    fn scan_with_empty_allowlist_matches_scan() {
        let rs = fake_key_ruleset();
        let text = "leading sk-abcdef12 trailing";
        let plain = scan(text, &rs);
        let with_empty = scan_with_allowlist(text, &rs, &Allowlist::empty());
        assert_eq!(plain, with_empty);
    }

    #[test]
    fn scan_with_allowlist_literal_suppresses_exact_byte_match() {
        let rs = fake_key_ruleset();
        let text = "leading sk-abcdef12 trailing";
        let allowlist = Allowlist::from_entries(vec![CompiledAllowlistEntry::literal("fake-key", "sk-abcdef12")]);
        let hits = scan_with_allowlist(text, &rs, &allowlist);
        assert!(hits.is_empty());
    }

    #[test]
    fn scan_with_allowlist_literal_keeps_non_matching_bytes() {
        let rs = fake_key_ruleset();
        let text = "leading sk-abcdef12 trailing";
        // Allowlist a different value — the actual hit's bytes don't match.
        let allowlist = Allowlist::from_entries(vec![CompiledAllowlistEntry::literal("fake-key", "sk-99999999")]);
        let hits = scan_with_allowlist(text, &rs, &allowlist);
        assert_eq!(hits.len(), 1);
        assert_eq!(&text[hits[0].start..hits[0].end], "sk-abcdef12");
    }

    #[test]
    fn scan_with_allowlist_rule_id_must_match() {
        let rs = fake_key_ruleset();
        let text = "leading sk-abcdef12 trailing";
        // Same bytes, but allowlisted under a different rule.
        let allowlist = Allowlist::from_entries(vec![CompiledAllowlistEntry::literal("other-rule", "sk-abcdef12")]);
        let hits = scan_with_allowlist(text, &rs, &allowlist);
        assert_eq!(hits.len(), 1);
    }

    #[test]
    fn scan_with_allowlist_regex_suppresses_pattern_matches() {
        let rs = fake_key_ruleset();
        let text = "alpha sk-aaaa1111 beta sk-bbbb2222 gamma";
        // Suppress only sk-aa* values.
        let allowlist = Allowlist::from_entries(vec![
            CompiledAllowlistEntry::regex("fake-key", r"^sk-aa[a-z0-9]+$").unwrap(),
        ]);
        let hits = scan_with_allowlist(text, &rs, &allowlist);
        assert_eq!(hits.len(), 1);
        assert_eq!(&text[hits[0].start..hits[0].end], "sk-bbbb2222");
    }

    #[test]
    fn scan_with_allowlist_drops_only_allowlisted_among_multiple_matches() {
        let rs = fake_key_ruleset();
        let text = "first sk-aaaa1111 second sk-bbbb2222 third sk-cccc3333";
        let allowlist = Allowlist::from_entries(vec![
            CompiledAllowlistEntry::literal("fake-key", "sk-aaaa1111"),
            CompiledAllowlistEntry::literal("fake-key", "sk-cccc3333"),
        ]);
        let hits = scan_with_allowlist(text, &rs, &allowlist);
        assert_eq!(hits.len(), 1);
        assert_eq!(&text[hits[0].start..hits[0].end], "sk-bbbb2222");
    }
}

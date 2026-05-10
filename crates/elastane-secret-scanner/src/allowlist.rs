//! Per-instance allowlist of known false-positive patterns.
//!
//! An allowlist entry suppresses a hit when (a) its rule id matches and
//! (b) its pattern matches the matched bytes. Pattern semantics:
//! - [`AllowlistPatternKind::Literal`]: matched bytes equal the pattern
//!   byte-for-byte.
//! - [`AllowlistPatternKind::Regex`]: the compiled regex matches anywhere in
//!   the matched span.
//!
//! Scope filtering (`instance` / `layer:<id>` / `canonical_id:<id>`) is the
//! caller's responsibility — by the time entries reach this module they are
//! already in-scope for the current scan. That keeps the scan-time
//! suppression check focused on `(rule_id, matched_text)`.

use std::fmt;
use std::str::FromStr;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// NFA size limit for compiling allowlist regex patterns. Mirrors the limit
/// applied to ruleset regexes in `rules.rs` so a pattern that compiles in
/// one place compiles in the other.
const REGEX_SIZE_LIMIT: usize = 64 * 1024 * 1024;

/// How an allowlist entry's `pattern` is interpreted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllowlistPatternKind {
    /// Pattern is a literal string; suppress when matched bytes equal it.
    Literal,
    /// Pattern is a regular expression; suppress when it matches the bytes.
    Regex,
}

impl AllowlistPatternKind {
    /// The canonical lowercase string for this kind. Stable across registry
    /// storage, wire serde, and the operator-facing CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Literal => "literal",
            Self::Regex => "regex",
        }
    }
}

impl fmt::Display for AllowlistPatternKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AllowlistPatternKind {
    type Err = ParsePatternKindError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "literal" => Ok(Self::Literal),
            "regex" => Ok(Self::Regex),
            other => Err(ParsePatternKindError {
                input: other.to_owned(),
            }),
        }
    }
}

/// Returned when [`AllowlistPatternKind::from_str`] receives an unrecognized value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsePatternKindError {
    pub input: String,
}

impl fmt::Display for ParsePatternKindError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unrecognized allowlist pattern kind `{}`; expected one of literal, regex",
            self.input
        )
    }
}

impl std::error::Error for ParsePatternKindError {}

/// A compiled allowlist entry — pattern parsed once at construction so the
/// scan-time suppression check is cheap.
///
/// `Clone` is cheap: regex matchers carry their compiled state behind an
/// internal `Arc`, so cloning an entry copies a string and bumps a refcount.
#[derive(Debug, Clone)]
pub struct CompiledAllowlistEntry {
    rule_id: String,
    matcher: Matcher,
}

#[derive(Debug, Clone)]
enum Matcher {
    Literal(String),
    Regex(Regex),
}

impl CompiledAllowlistEntry {
    /// Compile a literal-pattern entry. Always succeeds.
    pub fn literal(rule_id: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self {
            rule_id: rule_id.into(),
            matcher: Matcher::Literal(pattern.into()),
        }
    }

    /// Compile a regex-pattern entry. Returns `Error::RegexCompile` when the
    /// pattern fails to parse, so callers (registry add, scan-site builder)
    /// can reject malformed entries with a typed error.
    pub fn regex(rule_id: impl Into<String>, pattern: &str) -> Result<Self> {
        let rule_id = rule_id.into();
        let regex = regex::RegexBuilder::new(pattern)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map_err(|source| Error::RegexCompile {
                rule_id: rule_id.clone(),
                source,
            })?;
        Ok(Self {
            rule_id,
            matcher: Matcher::Regex(regex),
        })
    }

    /// The rule id this entry suppresses.
    pub fn rule_id(&self) -> &str {
        &self.rule_id
    }

    fn matches(&self, matched_text: &str) -> bool {
        match &self.matcher {
            Matcher::Literal(p) => matched_text == p.as_str(),
            Matcher::Regex(r) => r.is_match(matched_text),
        }
    }
}

/// A collection of compiled, in-scope allowlist entries for the current scan.
///
/// Pass via [`crate::scan_with_allowlist`] to suppress matching hits before
/// they leave the scanner.
#[derive(Debug, Default, Clone)]
pub struct Allowlist {
    entries: Vec<CompiledAllowlistEntry>,
}

impl Allowlist {
    /// Empty allowlist — suppresses nothing. Equivalent to calling `scan`
    /// rather than `scan_with_allowlist`.
    pub fn empty() -> Self {
        Self { entries: Vec::new() }
    }

    /// Build an allowlist from already-compiled entries.
    pub fn from_entries(entries: Vec<CompiledAllowlistEntry>) -> Self {
        Self { entries }
    }

    /// Returns true when at least one entry suppresses a hit on `rule_id`
    /// with the given matched bytes. Used by [`crate::scan_with_allowlist`].
    pub(crate) fn suppresses(&self, rule_id: &str, matched_text: &str) -> bool {
        self.entries
            .iter()
            .any(|e| e.rule_id == rule_id && e.matches(matched_text))
    }

    /// Returns true when the allowlist contains no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pattern_kind_display_round_trips() {
        for kind in [AllowlistPatternKind::Literal, AllowlistPatternKind::Regex] {
            let s = kind.to_string();
            let parsed: AllowlistPatternKind = s.parse().unwrap();
            assert_eq!(parsed, kind);
        }
    }

    #[test]
    fn pattern_kind_from_str_rejects_unknown_value() {
        let err = "glob".parse::<AllowlistPatternKind>().unwrap_err();
        assert_eq!(err.input, "glob");
    }

    #[test]
    fn pattern_kind_serde_uses_lowercase_strings() {
        let json = serde_json::to_string(&AllowlistPatternKind::Regex).unwrap();
        assert_eq!(json, "\"regex\"");
        let parsed: AllowlistPatternKind = serde_json::from_str("\"literal\"").unwrap();
        assert_eq!(parsed, AllowlistPatternKind::Literal);
    }

    #[test]
    fn literal_entry_matches_byte_for_byte() {
        let entry = CompiledAllowlistEntry::literal("aws-access-token", "AKIAIOSFODNN7EXAMPLE");
        assert!(entry.matches("AKIAIOSFODNN7EXAMPLE"));
        assert!(!entry.matches("AKIAIOSFODNN7EXAMPLZ"));
        assert!(!entry.matches("akiaiosfodnn7example"));
    }

    #[test]
    fn regex_entry_matches_when_regex_matches() {
        let entry = CompiledAllowlistEntry::regex("aws-access-token", r"^AKIA[A-Z0-9]+EXAMPLE$").unwrap();
        assert!(entry.matches("AKIAIOSFODNN7EXAMPLE"));
        assert!(!entry.matches("AKIAIOSFODNN7REAL"));
    }

    #[test]
    fn regex_entry_with_invalid_pattern_returns_error() {
        let err = CompiledAllowlistEntry::regex("rule", "(unclosed").unwrap_err();
        match err {
            Error::RegexCompile { rule_id, .. } => assert_eq!(rule_id, "rule"),
            other => panic!("expected RegexCompile, got {other:?}"),
        }
    }

    #[test]
    fn allowlist_suppresses_only_matching_rule_id() {
        let allowlist = Allowlist::from_entries(vec![CompiledAllowlistEntry::literal(
            "aws-access-token",
            "AKIAIOSFODNN7EXAMPLE",
        )]);
        assert!(allowlist.suppresses("aws-access-token", "AKIAIOSFODNN7EXAMPLE"));
        assert!(!allowlist.suppresses("github-pat", "AKIAIOSFODNN7EXAMPLE"));
    }

    #[test]
    fn empty_allowlist_suppresses_nothing() {
        let allowlist = Allowlist::empty();
        assert!(allowlist.is_empty());
        assert!(!allowlist.suppresses("any-rule", "anything"));
    }
}

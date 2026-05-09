use std::sync::OnceLock;

use regex::Regex;
use serde::Deserialize;

use crate::error::{Error, Result};

/// NFA size limit applied when compiling rule regexes.
///
/// Some gitleaks patterns (notably `generic-api-key`) exceed the `regex`
/// crate's default 10 MiB. 64 MiB leaves comfortable headroom for future
/// rule additions while keeping the upper bound bounded; the build-time
/// check in `build.rs` uses the same limit so a rule that compiles in the
/// build will also compile at runtime.
const REGEX_SIZE_LIMIT: usize = 64 * 1024 * 1024;

/// A single secret-detection rule, parsed from the gitleaks-style TOML
/// ruleset and ready to scan with.
///
/// `regex` is optional because some gitleaks rules (e.g., `pkcs12-file`)
/// match by file path only — they have no content pattern. Such rules are
/// retained for completeness but `scan` ignores them, since the content
/// scanner has no file-path context. A future path-aware caller can use
/// `regex.is_none()` to identify them.
#[derive(Debug)]
pub struct Rule {
    pub id: String,
    pub description: String,
    /// Compiled match regex, when the rule has a content pattern.
    pub regex: Option<Regex>,
    /// Optional substring keyword prefilter — if non-empty, the input must
    /// contain at least one of these substrings (ASCII case-insensitive)
    /// before the regex is run. gitleaks uses this to keep the regex pass
    /// off documents that obviously have no chance of matching.
    pub keywords: Vec<String>,
    /// Optional Shannon-entropy threshold (bits per byte) over the matched
    /// span; matches below the threshold are dropped.
    pub entropy: Option<f64>,
}

/// A loaded ruleset.
#[derive(Debug)]
pub struct Ruleset {
    pub rules: Vec<Rule>,
}

impl Ruleset {
    /// Parse a TOML ruleset from a string.
    pub fn from_toml(s: &str) -> Result<Self> {
        let raw: RawConfig = toml::from_str(s)?;
        let mut rules = Vec::with_capacity(raw.rules.len());
        for raw_rule in raw.rules {
            let id = raw_rule.id;
            let description = raw_rule.description.ok_or_else(|| Error::MissingRuleField {
                rule_id: id.clone(),
                field: "description",
            })?;
            let regex = raw_rule
                .regex
                .as_deref()
                .map(|pattern| {
                    regex::RegexBuilder::new(pattern)
                        .size_limit(REGEX_SIZE_LIMIT)
                        .build()
                        .map_err(|source| Error::RegexCompile {
                            rule_id: id.clone(),
                            source,
                        })
                })
                .transpose()?;
            rules.push(Rule {
                id,
                description,
                regex,
                keywords: raw_rule.keywords.unwrap_or_default(),
                entropy: raw_rule.entropy,
            });
        }
        Ok(Ruleset { rules })
    }

    /// Return the vendored gitleaks ruleset, parsed once on first call and
    /// cached for the lifetime of the process.
    ///
    /// Panics if the embedded ruleset fails to parse — but `build.rs` runs
    /// every regex through `Regex::new` and verifies the file's SHA-256, so
    /// reaching the panic implies the binary's embedded data has been
    /// tampered with after the build.
    pub fn vendored() -> &'static Ruleset {
        static VENDORED: OnceLock<Ruleset> = OnceLock::new();
        VENDORED.get_or_init(|| {
            const TOML: &str = include_str!("../vendor/gitleaks.toml");
            if TOML.is_empty() {
                panic!("vendored gitleaks ruleset is empty");
            }
            Ruleset::from_toml(TOML).unwrap_or_else(|e| {
                panic!(
                    "vendored gitleaks ruleset failed to parse at runtime; \
                     binary may have been tampered with: {e}"
                )
            })
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default)]
    rules: Vec<RawRule>,
}

#[derive(Debug, Deserialize)]
struct RawRule {
    id: String,
    description: Option<String>,
    regex: Option<String>,
    #[serde(default)]
    keywords: Option<Vec<String>>,
    entropy: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_rule() {
        let toml = r#"
            [[rules]]
            id = "test-rule"
            description = "Test rule"
            regex = '''sk-[a-z0-9]{20}'''
            keywords = ["sk-"]
            entropy = 3.5
        "#;
        let rs = Ruleset::from_toml(toml).unwrap();
        assert_eq!(rs.rules.len(), 1);
        let r = &rs.rules[0];
        assert_eq!(r.id, "test-rule");
        assert_eq!(r.description, "Test rule");
        assert_eq!(r.keywords, vec!["sk-".to_string()]);
        assert_eq!(r.entropy, Some(3.5));
    }

    #[test]
    fn missing_description_returns_typed_error() {
        let toml = r#"
            [[rules]]
            id = "no-desc"
            regex = '''abc'''
        "#;
        let err = Ruleset::from_toml(toml).unwrap_err();
        match err {
            Error::MissingRuleField { rule_id, field } => {
                assert_eq!(rule_id, "no-desc");
                assert_eq!(field, "description");
            }
            other => panic!("expected MissingRuleField, got {other:?}"),
        }
    }

    #[test]
    fn rule_without_regex_parses_as_path_only() {
        // gitleaks supports path-only rules (e.g., `pkcs12-file`) that match
        // files by path with no content pattern. They parse successfully and
        // carry `regex: None`; `scan` ignores them.
        let toml = r#"
            [[rules]]
            id = "no-regex"
            description = "Path-only rule"
            path = '''(?i)\.p(?:12|fx)$'''
        "#;
        let rs = Ruleset::from_toml(toml).unwrap();
        assert_eq!(rs.rules.len(), 1);
        assert!(rs.rules[0].regex.is_none());
    }

    #[test]
    fn malformed_toml_returns_parse_error() {
        let toml = "this is = not [valid";
        let err = Ruleset::from_toml(toml).unwrap_err();
        assert!(matches!(err, Error::TomlParse(_)));
    }

    #[test]
    fn vendored_ruleset_parses_and_has_rules() {
        let rs = Ruleset::vendored();
        assert!(
            rs.rules.len() >= 200,
            "expected at least 200 vendored rules, got {}",
            rs.rules.len()
        );
    }
}

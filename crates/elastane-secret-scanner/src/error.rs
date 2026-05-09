use thiserror::Error;

/// Alias for `Result<T, elastane_secret_scanner::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by `elastane-secret-scanner`.
#[derive(Debug, Error)]
pub enum Error {
    /// The ruleset TOML failed to parse.
    #[error("ruleset TOML parse error: {0}")]
    TomlParse(#[from] toml::de::Error),

    /// A rule's regex failed to compile at runtime.
    ///
    /// The build-time check should normally prevent this; reaching it at
    /// runtime indicates the embedded ruleset has been tampered with or the
    /// build script's compatibility check was bypassed.
    #[error("rule `{rule_id}` regex failed to compile: {source}")]
    RegexCompile {
        rule_id: String,
        #[source]
        source: regex::Error,
    },

    /// A rule definition is missing a required field.
    #[error("rule `{rule_id}` is missing required field `{field}`")]
    MissingRuleField { rule_id: String, field: &'static str },

    /// The vendored ruleset is missing entirely (e.g., the embedded TOML is empty).
    #[error("vendored ruleset is empty or missing")]
    VendoredRulesetMissing,
}

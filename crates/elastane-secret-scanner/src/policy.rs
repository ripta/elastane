//! Per-instance secret-scan action policy.
//!
//! Operators select one of three behaviors for what the ingestion pipeline
//! does when the scanner detects a hit:
//!
//! - [`SecretScanPolicy::Reject`]: refuse to ingest the offending content.
//!   The safe default — opt-out is explicit.
//! - [`SecretScanPolicy::Redact`]: ingest the content with matched bytes
//!   replaced by a marker; matched bytes are never persisted.
//! - [`SecretScanPolicy::Flag`]: ingest the content unchanged but record
//!   hit metadata so downstream queries can surface flagged items.
//!
//! The policy round-trips through `_registry.db` as a lowercase string
//! (`"reject"` | `"redact"` | `"flag"`) and over the wire via serde with the
//! same encoding.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// What the ingestion pipeline does on a secret-scan hit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretScanPolicy {
    #[default]
    Reject,
    Redact,
    Flag,
}

impl fmt::Display for SecretScanPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl SecretScanPolicy {
    /// The canonical lowercase string for this policy. Stable across
    /// `_registry.db` storage, wire serde, and the operator-facing CLI.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reject => "reject",
            Self::Redact => "redact",
            Self::Flag => "flag",
        }
    }
}

impl FromStr for SecretScanPolicy {
    type Err = ParsePolicyError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "reject" => Ok(Self::Reject),
            "redact" => Ok(Self::Redact),
            "flag" => Ok(Self::Flag),
            other => Err(ParsePolicyError {
                input: other.to_owned(),
            }),
        }
    }
}

/// Returned when [`SecretScanPolicy::from_str`] receives an unrecognized value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsePolicyError {
    pub input: String,
}

impl fmt::Display for ParsePolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unrecognized secret-scan policy `{}`; expected one of reject, redact, flag",
            self.input
        )
    }
}

impl std::error::Error for ParsePolicyError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_is_reject() {
        assert_eq!(SecretScanPolicy::default(), SecretScanPolicy::Reject);
    }

    #[test]
    fn display_round_trip_via_from_str() {
        for policy in [
            SecretScanPolicy::Reject,
            SecretScanPolicy::Redact,
            SecretScanPolicy::Flag,
        ] {
            let s = policy.to_string();
            let parsed: SecretScanPolicy = s.parse().unwrap();
            assert_eq!(parsed, policy);
        }
    }

    #[test]
    fn from_str_rejects_unknown_value() {
        let err = "delete".parse::<SecretScanPolicy>().unwrap_err();
        assert_eq!(err.input, "delete");
    }

    #[test]
    fn serde_uses_lowercase_strings() {
        let json = serde_json::to_string(&SecretScanPolicy::Redact).unwrap();
        assert_eq!(json, "\"redact\"");
        let parsed: SecretScanPolicy = serde_json::from_str("\"flag\"").unwrap();
        assert_eq!(parsed, SecretScanPolicy::Flag);
    }
}

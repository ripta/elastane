use std::collections::HashMap;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use uuid::Uuid;

/// A server-verified identity extracted from authentication middleware.
///
/// Downstream axum handlers receive this type after successful authentication.
/// The `identity` field is the primary identity string (e.g., email or username).
/// The `attributes` map carries protocol-neutral metadata (OAuth claims, mTLS
/// cert fields, etc.) — initially empty for API key auth.
#[derive(Debug, Clone)]
pub struct AuthenticatedUser {
    pub identity: String,
    pub attributes: HashMap<String, Vec<String>>,
}

/// A resolved client-side credential for authenticating to a remote server.
#[derive(Debug, Clone)]
pub enum Credential {
    /// A bearer token (API key) to send in the Authorization header.
    BearerToken(String),
}

impl Credential {
    /// Returns the value for an HTTP `Authorization` header.
    pub fn authorization_header_value(&self) -> String {
        match self {
            Credential::BearerToken(token) => format!("Bearer {token}"),
        }
    }
}

/// Resolves a credential for a remote server.
///
/// Priority: `env_var_value` (from `ELASTANE_API_KEY`) then `keychain_lookup`
/// by server URL. Returns `None` if no credential is available.
pub fn resolve_credential(
    server_url: &str,
    env_var_value: Option<&str>,
    keychain_lookup: impl FnOnce(&str) -> Option<String>,
) -> Option<Credential> {
    if let Some(token) = env_var_value {
        if !token.is_empty() {
            return Some(Credential::BearerToken(token.to_owned()));
        }
    }
    keychain_lookup(server_url).map(Credential::BearerToken)
}

/// Metadata about a stored API token (never contains the raw token material).
#[derive(Debug, Clone)]
pub struct TokenRecord {
    pub token_hash: String,
    pub label: String,
    pub identity: String,
    pub created_at: i64,
    pub revoked: bool,
}

impl fmt::Display for TokenRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hash_prefix = &self.token_hash[..self.token_hash.len().min(12)];
        let status = if self.revoked { "revoked" } else { "active" };
        write!(f, "{}  {}  {}  {}  {}", hash_prefix, self.label, self.identity, self.created_at, status)
    }
}

/// Compute the SHA-256 hex digest of a raw API token.
pub fn hash_token(raw: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(raw.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Generate a new random API token string.
///
/// Returns a hex-encoded string built from two UUIDv4 values (256 bits of
/// randomness). The token is prefixed with `elan_` for easy identification.
pub fn generate_token() -> String {
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    format!("elan_{:x}{:x}", a.as_u128(), b.as_u128())
}

/// Returns the current Unix timestamp in seconds.
pub fn now_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before epoch")
        .as_secs() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_token_is_deterministic() {
        let hash1 = hash_token("my-secret-token");
        let hash2 = hash_token("my-secret-token");
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn hash_token_is_sha256_hex() {
        let hash = hash_token("test");
        assert_eq!(hash.len(), 64); // 256 bits = 64 hex chars
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn hash_token_different_inputs_differ() {
        let h1 = hash_token("token-a");
        let h2 = hash_token("token-b");
        assert_ne!(h1, h2);
    }

    #[test]
    fn generate_token_has_prefix() {
        let token = generate_token();
        assert!(token.starts_with("elan_"));
    }

    #[test]
    fn generate_token_is_unique() {
        let t1 = generate_token();
        let t2 = generate_token();
        assert_ne!(t1, t2);
    }

    #[test]
    fn generate_token_sufficient_length() {
        let token = generate_token();
        // "elan_" (5) + 64 hex chars (2 * 32 bytes) = 69
        assert!(token.len() >= 60);
    }

    #[test]
    fn resolve_credential_prefers_env_var() {
        let cred = resolve_credential("https://example.com", Some("env-token"), |_| {
            Some("keychain-token".into())
        });
        assert!(matches!(cred, Some(Credential::BearerToken(t)) if t == "env-token"));
    }

    #[test]
    fn resolve_credential_falls_back_to_keychain() {
        let cred = resolve_credential("https://example.com", None, |_| {
            Some("keychain-token".into())
        });
        assert!(matches!(cred, Some(Credential::BearerToken(t)) if t == "keychain-token"));
    }

    #[test]
    fn resolve_credential_returns_none_when_nothing_available() {
        let cred = resolve_credential("https://example.com", None, |_| None);
        assert!(cred.is_none());
    }

    #[test]
    fn resolve_credential_ignores_empty_env_var() {
        let cred = resolve_credential("https://example.com", Some(""), |_| {
            Some("keychain-token".into())
        });
        assert!(matches!(cred, Some(Credential::BearerToken(t)) if t == "keychain-token"));
    }

    #[test]
    fn credential_authorization_header_value() {
        let cred = Credential::BearerToken("my-token".into());
        assert_eq!(cred.authorization_header_value(), "Bearer my-token");
    }
}

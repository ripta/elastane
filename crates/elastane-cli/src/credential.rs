use elastane_core::auth::{Credential, resolve_credential};

const SERVICE_NAME: &str = "elastane";
const ENV_VAR_NAME: &str = "ELASTANE_API_KEY";

/// Resolve a credential for a remote server URL.
///
/// Checks `ELASTANE_API_KEY` env var first, then the system keychain keyed by
/// the normalized server URL.
pub(crate) fn resolve_remote_credential(server_url: &str) -> Option<Credential> {
    let env_val = std::env::var(ENV_VAR_NAME).ok();
    let normalized = normalize_server_url(server_url);
    resolve_credential(&normalized, env_val.as_deref(), |url| keychain_get(url))
}

/// Store a credential in the system keychain, keyed by normalized server URL.
pub(crate) fn keychain_store(server_url: &str, token: &str) -> Result<(), String> {
    let normalized = normalize_server_url(server_url);
    let entry = keyring::Entry::new(SERVICE_NAME, &normalized)
        .map_err(|e| format!("failed to create keychain entry: {e}"))?;
    entry
        .set_password(token)
        .map_err(|e| format!("failed to store credential in keychain: {e}"))
}

/// Delete a credential from the system keychain.
pub(crate) fn keychain_delete(server_url: &str) -> Result<(), String> {
    let normalized = normalize_server_url(server_url);
    let entry = keyring::Entry::new(SERVICE_NAME, &normalized)
        .map_err(|e| format!("failed to create keychain entry: {e}"))?;
    entry
        .delete_credential()
        .map_err(|e| format!("failed to delete credential from keychain: {e}"))
}

fn keychain_get(server_url: &str) -> Option<String> {
    let entry = keyring::Entry::new(SERVICE_NAME, server_url).ok()?;
    entry.get_password().ok()
}

/// Normalize a server URL for consistent keychain keys: strip trailing slashes.
fn normalize_server_url(url: &str) -> String {
    url.trim_end_matches('/').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_trailing_slash() {
        assert_eq!(normalize_server_url("https://example.com/"), "https://example.com");
    }

    #[test]
    fn normalize_preserves_clean_url() {
        assert_eq!(normalize_server_url("https://example.com"), "https://example.com");
    }

    #[test]
    fn normalize_strips_multiple_trailing_slashes() {
        assert_eq!(normalize_server_url("https://example.com///"), "https://example.com");
    }
}

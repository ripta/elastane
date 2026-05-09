/// Provenance for the vendored ruleset embedded in this binary.
///
/// All fields are populated at build time from `vendor/metadata.toml` via
/// `build.rs`'s `cargo:rustc-env` directives, so the values are constant for
/// any given binary and free at runtime.
#[derive(Debug, Clone, Copy)]
pub struct RulesetVersion {
    /// Upstream gitleaks tag (e.g., `v8.30.1`).
    pub tag: &'static str,
    /// Commit SHA the tag points at.
    pub commit_sha: &'static str,
    /// ISO-8601 date (UTC) the file was vendored.
    pub vendor_date: &'static str,
    /// URL to the upstream file at the pinned tag.
    pub source_url: &'static str,
}

impl RulesetVersion {
    pub const fn current() -> Self {
        Self {
            tag: env!("ELASTANE_GITLEAKS_TAG"),
            commit_sha: env!("ELASTANE_GITLEAKS_COMMIT_SHA"),
            vendor_date: env!("ELASTANE_GITLEAKS_VENDOR_DATE"),
            source_url: env!("ELASTANE_GITLEAKS_SOURCE_URL"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_version_fields_are_non_empty() {
        let v = RulesetVersion::current();
        assert!(!v.tag.is_empty());
        assert!(!v.commit_sha.is_empty());
        assert!(!v.vendor_date.is_empty());
        assert!(!v.source_url.is_empty());
    }

    #[test]
    fn tag_starts_with_v() {
        assert!(RulesetVersion::current().tag.starts_with('v'));
    }
}

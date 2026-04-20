use thiserror::Error;

/// Alias for `Result<T, elastane_core::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by `elastane-core`.
#[derive(Debug, Error)]
pub enum Error {
    /// The requested layer does not exist.
    #[error("layer not found: {id}")]
    LayerNotFound { id: String },

    /// A layer ID failed validation.
    #[error("invalid layer ID `{id}`: {reason}")]
    InvalidLayerId { id: String, reason: String },

    /// A canonical ID failed validation.
    #[error("invalid canonical ID: {0}")]
    InvalidCanonicalId(String),

    /// A tier name failed validation.
    #[error("invalid tier name `{name}`: {reason}")]
    InvalidTierName { name: String, reason: String },

    /// A tier hierarchy failed validation.
    #[error("invalid tier hierarchy: {reason}")]
    InvalidTierHierarchy { reason: String },

    /// The configured tier hierarchy conflicts with the locked (persisted) hierarchy.
    #[error("tier hierarchy conflict: {reason}")]
    TierHierarchyConflict { reason: String },

    /// An error propagated from Grafeo.
    #[error(transparent)]
    Grafeo(#[from] grafeo::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_not_found_display() {
        let err = Error::LayerNotFound {
            id: "alice".to_string(),
        };
        assert_eq!(err.to_string(), "layer not found: alice");
    }

    #[test]
    fn invalid_layer_id_display() {
        let err = Error::InvalidLayerId {
            id: "".to_string(),
            reason: "must not be empty".to_string(),
        };
        assert_eq!(err.to_string(), "invalid layer ID ``: must not be empty");
    }

    #[test]
    fn invalid_canonical_id_display() {
        let err = Error::InvalidCanonicalId("bad-id".to_string());
        assert_eq!(err.to_string(), "invalid canonical ID: bad-id");
    }

    #[test]
    fn invalid_tier_name_display() {
        let err = Error::InvalidTierName {
            name: "Bad Name".to_string(),
            reason: "contains invalid characters".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "invalid tier name `Bad Name`: contains invalid characters"
        );
    }

    #[test]
    fn invalid_tier_hierarchy_display() {
        let err = Error::InvalidTierHierarchy {
            reason: "hierarchy must contain at least one tier".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "invalid tier hierarchy: hierarchy must contain at least one tier"
        );
    }

    #[test]
    fn tier_hierarchy_conflict_display() {
        let err = Error::TierHierarchyConflict {
            reason: "tier 'language' has data but is not in the configured hierarchy".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "tier hierarchy conflict: tier 'language' has data but is not in the configured hierarchy"
        );
    }

    #[test]
    fn grafeo_error_converts() {
        let grafeo_err = grafeo::Error::Internal("test".to_string());
        let err: Error = grafeo_err.into();
        assert!(matches!(err, Error::Grafeo(_)));
    }
}

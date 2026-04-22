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

    /// A layer registration failed because the MD5 filename collides with an existing layer.
    #[error(
        "filename collision: layer `{new_layer_id}` maps to filename `{filename}` which is already used by layer `{existing_layer_id}`"
    )]
    FilenameCollision {
        new_layer_id: String,
        existing_layer_id: String,
        filename: String,
    },

    /// The tier hierarchy has already been persisted in the registry.
    #[error("tier hierarchy already persisted in registry")]
    HierarchyAlreadyPersisted,

    /// A layer's tier is not present in the persisted hierarchy.
    #[error("tier `{tier}` is not in the persisted hierarchy")]
    TierNotInHierarchy { tier: String },

    /// A requested layer registration update referenced an unknown parent.
    #[error("parent layer not found: {id}")]
    ParentLayerNotFound { id: String },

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
    fn filename_collision_display() {
        let err = Error::FilenameCollision {
            new_layer_id: "bob".to_string(),
            existing_layer_id: "alice".to_string(),
            filename: "abc123.db".to_string(),
        };
        assert_eq!(
            err.to_string(),
            "filename collision: layer `bob` maps to filename `abc123.db` which is already used by layer `alice`"
        );
    }

    #[test]
    fn hierarchy_already_persisted_display() {
        let err = Error::HierarchyAlreadyPersisted;
        assert_eq!(err.to_string(), "tier hierarchy already persisted in registry");
    }

    #[test]
    fn tier_not_in_hierarchy_display() {
        let err = Error::TierNotInHierarchy {
            tier: "unknown".to_string(),
        };
        assert_eq!(err.to_string(), "tier `unknown` is not in the persisted hierarchy");
    }

    #[test]
    fn parent_layer_not_found_display() {
        let err = Error::ParentLayerNotFound {
            id: "shared".to_string(),
        };
        assert_eq!(err.to_string(), "parent layer not found: shared");
    }

    #[test]
    fn grafeo_error_converts() {
        let grafeo_err = grafeo::Error::Internal("test".to_string());
        let err: Error = grafeo_err.into();
        assert!(matches!(err, Error::Grafeo(_)));
    }
}

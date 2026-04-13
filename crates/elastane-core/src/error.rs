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
    fn grafeo_error_converts() {
        let grafeo_err = grafeo::Error::Internal("test".to_string());
        let err: Error = grafeo_err.into();
        assert!(matches!(err, Error::Grafeo(_)));
    }
}

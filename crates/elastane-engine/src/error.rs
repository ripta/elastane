use thiserror::Error;

/// Alias for `Result<T, elastane_engine::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by `elastane-engine`.
#[derive(Debug, Error)]
pub enum Error {
    /// An error propagated from `elastane-core`.
    #[error(transparent)]
    Core(#[from] elastane_core::Error),

    /// The requested layer was not found in the stack.
    #[error("layer not found in stack: {id}")]
    LayerNotFound { id: String },

    /// The transfer direction is invalid for the requested operation.
    #[error("invalid transfer direction: {reason}")]
    InvalidTransferDirection { reason: String },

    /// The node to be transferred was not found in the source layer.
    #[error("node not found in source layer: canonical_id={canonical_id}, layer={layer_id}")]
    NodeNotFound { canonical_id: String, layer_id: String },

    /// Failed to create the project database directory.
    #[error("failed to create database directory `{path}`: {reason}")]
    DirectoryCreationFailed { path: String, reason: String },

    /// Failed to acquire the advisory file lock on the project directory.
    #[error("failed to acquire lock on `{path}`: {reason}")]
    LockAcquisitionFailed { path: String, reason: String },

    /// Failed to open a per-layer or timeline database.
    #[error("failed to open database at `{path}`: {reason}")]
    DatabaseOpenFailed { path: String, reason: String },

    /// A layer database with this ID is already managed.
    #[error("layer already exists in database manager: {id}")]
    LayerAlreadyExists { id: String },
}

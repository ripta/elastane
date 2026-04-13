use thiserror::Error;

/// Alias for `Result<T, elastane_layer::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by `elastane-layer`.
#[derive(Debug, Error)]
pub enum Error {
    /// An error propagated from `elastane-core`.
    #[error(transparent)]
    Core(#[from] elastane_core::Error),

    /// Failed to create the backing named graph.
    #[error("failed to create named graph `{name}`")]
    GraphCreationFailed { name: String },
}

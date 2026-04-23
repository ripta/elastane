use thiserror::Error;

/// Alias for `Result<T, elastane_inference::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by `elastane-inference`.
#[derive(Debug, Error)]
pub enum Error {
    /// No input texts were provided.
    #[error("embedding input is empty")]
    EmptyInput,

    /// No extraction input text was provided.
    #[error("extraction input is empty")]
    EmptyExtractionInput,

    /// A progress callback requested early termination.
    #[error("embedding operation cancelled")]
    Cancelled,

    /// Failed to construct an embedding backend with invalid settings.
    #[error("invalid {provider} embedding configuration: {reason}")]
    InvalidEmbeddingConfig { provider: &'static str, reason: String },

    /// Failed to construct an extraction backend with invalid settings.
    #[error("invalid extraction configuration: {reason}")]
    InvalidExtractionConfig { reason: String },

    /// Failed to construct or use a rate-limited embedding wrapper.
    #[error("invalid rate limit configuration: {reason}")]
    InvalidRateLimitConfig { reason: String },

    /// The remote embedding API rejected the request.
    #[error("{provider} embedding API request failed with status {status}: {message}")]
    EmbeddingApi {
        provider: &'static str,
        status: u16,
        message: String,
    },

    /// The remote extraction API rejected the request.
    #[error("extraction API request failed with status {status}: {message}")]
    ExtractionApi { status: u16, message: String },

    /// The embedding response payload did not match expectations.
    #[error("unexpected {provider} embedding response: {reason}")]
    EmbeddingResponse { provider: &'static str, reason: String },

    /// The extraction response payload did not match expectations.
    #[error("unexpected extraction response: {reason}")]
    ExtractionResponse { reason: String },

    /// The HTTP request failed before a usable response was produced.
    #[error("OpenAI transport error: {0}")]
    Transport(#[from] reqwest::Error),
}

use thiserror::Error;

/// Alias for `Result<T, elastane_inference::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by `elastane-inference`.
#[derive(Debug, Error)]
pub enum Error {
    /// No input texts were provided.
    #[error("embedding input is empty")]
    EmptyInput,

    /// A progress callback requested early termination.
    #[error("embedding operation cancelled")]
    Cancelled,

    /// Failed to construct an OpenAI backend with invalid settings.
    #[error("invalid OpenAI configuration: {reason}")]
    InvalidOpenAiConfig { reason: String },

    /// The remote API rejected the request.
    #[error("OpenAI API request failed with status {status}: {message}")]
    OpenAiApi { status: u16, message: String },

    /// The response payload did not match expectations.
    #[error("unexpected OpenAI response: {reason}")]
    OpenAiResponse { reason: String },

    /// The HTTP request failed before a usable response was produced.
    #[error("OpenAI transport error: {0}")]
    Transport(#[from] reqwest::Error),
}

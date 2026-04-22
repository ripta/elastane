//! Async inference abstractions and backends for Elastane.
//!
//! This provides batch embedding support plus an OpenAI-backed provider.

mod embedding;
mod error;
pub mod openai;

pub use embedding::{EmbedProgress, EmbeddingProvider, ProgressCallback};
pub use error::{Error, Result};

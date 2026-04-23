//! Async inference abstractions and backends for Elastane.
//!
//! This provides batch embedding support plus extraction support with
//! provider-backed implementations.

pub mod bedrock;
mod embedding;
mod error;
mod extraction;
pub mod mistral;
pub mod openai;
mod rate_limit;
pub mod voyage;

pub use embedding::{
    BatchedEmbeddingProvider, EmbedProgress, EmbedStream, EmbedStreamEvent, EmbeddingProvider,
    EmbeddingProviderStreamExt, ProgressCallback, embed_as_stream,
};
pub use error::{Error, Result};
pub use extraction::{
    Entity, ExtractionContext, ExtractionProvider, ExtractionResult, Fact, MemoryType, Relation, default_prompt_for,
};
pub use rate_limit::{RateLimitConfig, RateLimited};

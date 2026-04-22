//! Async inference abstractions and backends for Elastane.
//!
//! This provides batch embedding support plus extraction support with
//! provider-backed implementations.

mod embedding;
mod error;
mod extraction;
pub mod openai;

pub use embedding::{EmbedProgress, EmbeddingProvider, ProgressCallback};
pub use error::{Error, Result};
pub use extraction::{
    Entity, ExtractionContext, ExtractionProvider, ExtractionResult, Fact, MemoryType, Relation, default_prompt_for,
};

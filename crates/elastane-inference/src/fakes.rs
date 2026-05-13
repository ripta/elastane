//! Deterministic, hermetic test doubles for embedding and extraction providers.
//!
//! Gated behind the `test-fakes` cargo feature so they are compile-time
//! excluded from release binaries.

use std::ops::ControlFlow;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::embedding::{EmbedProgress, EmbeddingProvider, ProgressCallback};
use crate::extraction::{ExtractionContext, ExtractionProvider, ExtractionResult};
use crate::{Error, Result};

const FAKE_EMBEDDING_MODEL_ID: &str = "fake-embedding";

/// Deterministic embedding provider for tests.
///
/// Returns hash-derived vectors of the configured dimension. The same input
/// always produces the same vector, across runs and across processes; distinct
/// inputs produce distinct vectors with overwhelming probability.
#[derive(Clone, Debug)]
pub struct FakeEmbeddingProvider {
    model_id: String,
    dimensions: usize,
}

impl FakeEmbeddingProvider {
    /// Creates a fake embedding provider with the configured vector dimension.
    pub fn new(dimensions: usize) -> Self {
        Self {
            model_id: FAKE_EMBEDDING_MODEL_ID.to_owned(),
            dimensions,
        }
    }

    fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut hasher = Sha256::new();
        hasher.update(text.as_bytes());
        let digest = hasher.finalize();

        let mut vector = Vec::with_capacity(self.dimensions);
        for index in 0..self.dimensions {
            let byte = digest[index % digest.len()];
            vector.push((byte as f32 - 127.5) / 127.5);
        }
        vector
    }
}

#[async_trait]
impl EmbeddingProvider for FakeEmbeddingProvider {
    async fn embed(&self, texts: &[&str], progress: Option<&ProgressCallback>) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Err(Error::EmptyInput);
        }

        let vectors: Vec<Vec<f32>> = texts.iter().map(|text| self.embed_one(text)).collect();

        if let Some(callback) = progress {
            if let ControlFlow::Break(()) = callback(EmbedProgress {
                completed: texts.len(),
                total: texts.len(),
            }) {
                return Err(Error::Cancelled);
            }
        }

        Ok(vectors)
    }

    fn model_id(&self) -> &str {
        &self.model_id
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }
}

/// Extraction provider that returns an empty [`ExtractionResult`].
///
/// Sufficient for cross-crate wiring tests; subsystem content tests live
/// elsewhere per the e2e scope guard.
#[derive(Clone, Debug, Default)]
pub struct FakeExtractionProvider;

#[async_trait]
impl ExtractionProvider for FakeExtractionProvider {
    async fn extract(&self, _text: &str, _context: &ExtractionContext) -> Result<ExtractionResult> {
        Ok(ExtractionResult::default())
    }
}

#[cfg(test)]
mod tests {
    use super::{FakeEmbeddingProvider, FakeExtractionProvider};
    use crate::embedding::EmbeddingProvider;
    use crate::extraction::{ExtractionContext, ExtractionProvider, ExtractionResult, MemoryType};

    #[tokio::test]
    async fn embedding_is_deterministic_across_calls() {
        let provider = FakeEmbeddingProvider::new(16);
        let first = provider.embed(&["hello world"], None).await.unwrap();
        let second = provider.embed(&["hello world"], None).await.unwrap();
        assert_eq!(first, second);
    }

    #[tokio::test]
    async fn embedding_returns_configured_dimension() {
        let provider = FakeEmbeddingProvider::new(48);
        let vectors = provider.embed(&["alpha", "beta"], None).await.unwrap();
        assert_eq!(vectors.len(), 2);
        assert_eq!(vectors[0].len(), 48);
        assert_eq!(vectors[1].len(), 48);
    }

    #[tokio::test]
    async fn distinct_inputs_produce_distinct_vectors() {
        let provider = FakeEmbeddingProvider::new(16);
        let vectors = provider.embed(&["alpha", "beta"], None).await.unwrap();
        assert_ne!(vectors[0], vectors[1]);
    }

    #[tokio::test]
    async fn embedding_rejects_empty_input() {
        let provider = FakeEmbeddingProvider::new(16);
        let result = provider.embed(&[], None).await;
        assert!(matches!(result, Err(crate::Error::EmptyInput)));
    }

    #[tokio::test]
    async fn extraction_returns_empty_result() {
        let provider = FakeExtractionProvider;
        let context = ExtractionContext::new(MemoryType::Semantic);
        let result = provider.extract("anything", &context).await.unwrap();
        assert_eq!(result, ExtractionResult::default());
    }
}

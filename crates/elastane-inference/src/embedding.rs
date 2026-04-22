use std::ops::ControlFlow;

use async_trait::async_trait;

use crate::Result;

/// Progress update for batched embedding calls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EmbedProgress {
    /// Number of texts embedded so far.
    pub completed: usize,
    /// Total number of texts requested.
    pub total: usize,
}

/// Callback invoked after each internal provider chunk completes.
pub type ProgressCallback = dyn Fn(EmbedProgress) -> ControlFlow<()> + Send + Sync;

/// Async provider for generating text embeddings.
#[async_trait]
pub trait EmbeddingProvider: Send + Sync {
    /// Embed one or more texts, preserving input ordering in the returned vectors.
    async fn embed(&self, texts: &[&str], progress: Option<&ProgressCallback>) -> Result<Vec<Vec<f32>>>;

    /// Returns the configured model identifier for embedding-model lock enforcement.
    fn model_id(&self) -> &str;

    /// Returns the configured embedding vector dimensions.
    fn dimensions(&self) -> usize;
}

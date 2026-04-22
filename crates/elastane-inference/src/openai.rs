use std::ops::ControlFlow;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};

use crate::embedding::{EmbedProgress, EmbeddingProvider, ProgressCallback};
use crate::{Error, Result};

const DEFAULT_EMBEDDING_BATCH_SIZE: usize = 2048;
const DEFAULT_TIMEOUT_SECS: u64 = 30;

/// OpenAI embedding provider with provider-aware internal chunking.
#[derive(Clone, Debug)]
pub struct OpenAiEmbeddingProvider {
    client: Client,
    endpoint: Url,
    api_key: String,
    model: String,
    dimensions: usize,
    batch_size: usize,
}

impl OpenAiEmbeddingProvider {
    /// Creates a provider using the default OpenAI API base URL.
    pub fn new(api_key: impl Into<String>, model: impl Into<String>, dimensions: usize) -> Result<Self> {
        Self::builder(api_key, model, dimensions).build()
    }

    /// Creates a configurable builder for the provider.
    pub fn builder(
        api_key: impl Into<String>,
        model: impl Into<String>,
        dimensions: usize,
    ) -> OpenAiEmbeddingProviderBuilder {
        OpenAiEmbeddingProviderBuilder {
            api_key: api_key.into(),
            model: model.into(),
            dimensions,
            base_url: "https://api.openai.com".to_owned(),
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            batch_size: DEFAULT_EMBEDDING_BATCH_SIZE,
        }
    }

    async fn embed_chunk(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let response = self
            .client
            .post(self.endpoint.clone())
            .bearer_auth(&self.api_key)
            .json(&EmbeddingRequest {
                model: &self.model,
                input: texts,
                dimensions: Some(self.dimensions),
            })
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let message = response
                .json::<OpenAiErrorEnvelope>()
                .await
                .map(|payload| payload.error.message)
                .unwrap_or_else(|_| status.canonical_reason().unwrap_or("unknown API error").to_owned());
            return Err(Error::OpenAiApi {
                status: status.as_u16(),
                message,
            });
        }

        let payload: EmbeddingResponse = response.json().await?;
        if payload.data.len() != texts.len() {
            return Err(Error::OpenAiResponse {
                reason: format!(
                    "response contained {} embeddings for {} inputs",
                    payload.data.len(),
                    texts.len()
                ),
            });
        }

        let mut embeddings = vec![Vec::new(); texts.len()];
        for item in payload.data {
            if item.index >= texts.len() {
                return Err(Error::OpenAiResponse {
                    reason: format!("response index {} out of bounds for {} inputs", item.index, texts.len()),
                });
            }
            if item.embedding.len() != self.dimensions {
                return Err(Error::OpenAiResponse {
                    reason: format!(
                        "response dimensions {} did not match configured dimensions {}",
                        item.embedding.len(),
                        self.dimensions
                    ),
                });
            }
            embeddings[item.index] = item.embedding;
        }

        if embeddings.iter().any(Vec::is_empty) {
            return Err(Error::OpenAiResponse {
                reason: "response omitted one or more embeddings".to_owned(),
            });
        }

        Ok(embeddings)
    }
}

#[async_trait]
impl EmbeddingProvider for OpenAiEmbeddingProvider {
    async fn embed(&self, texts: &[&str], progress: Option<&ProgressCallback>) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Err(Error::EmptyInput);
        }

        let total = texts.len();
        let mut completed = 0usize;
        let mut all_embeddings = Vec::with_capacity(total);

        for chunk in texts.chunks(self.batch_size) {
            let embeddings = self.embed_chunk(chunk).await?;
            completed += chunk.len();
            all_embeddings.extend(embeddings);

            if let Some(callback) = progress {
                if let ControlFlow::Break(()) = callback(EmbedProgress { completed, total }) {
                    return Err(Error::Cancelled);
                }
            }
        }

        Ok(all_embeddings)
    }

    fn model_id(&self) -> &str {
        &self.model
    }

    fn dimensions(&self) -> usize {
        self.dimensions
    }
}

/// Builder for [`OpenAiEmbeddingProvider`].
#[derive(Clone, Debug)]
pub struct OpenAiEmbeddingProviderBuilder {
    api_key: String,
    model: String,
    dimensions: usize,
    base_url: String,
    timeout: Duration,
    batch_size: usize,
}

impl OpenAiEmbeddingProviderBuilder {
    /// Overrides the API base URL. Useful for testing or OpenAI-compatible endpoints.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Overrides the HTTP timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Overrides the internal request chunk size.
    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size;
        self
    }

    /// Builds the provider.
    pub fn build(self) -> Result<OpenAiEmbeddingProvider> {
        if self.api_key.trim().is_empty() {
            return Err(Error::InvalidOpenAiConfig {
                reason: "api key must not be empty".to_owned(),
            });
        }
        if self.model.trim().is_empty() {
            return Err(Error::InvalidOpenAiConfig {
                reason: "model must not be empty".to_owned(),
            });
        }
        if self.dimensions == 0 {
            return Err(Error::InvalidOpenAiConfig {
                reason: "dimensions must be greater than zero".to_owned(),
            });
        }
        if self.batch_size == 0 {
            return Err(Error::InvalidOpenAiConfig {
                reason: "batch size must be greater than zero".to_owned(),
            });
        }

        let mut endpoint = Url::parse(&self.base_url).map_err(|err| Error::InvalidOpenAiConfig {
            reason: format!("invalid base URL: {err}"),
        })?;
        endpoint = endpoint
            .join("v1/embeddings")
            .map_err(|err| Error::InvalidOpenAiConfig {
                reason: format!("failed to derive embeddings endpoint: {err}"),
            })?;

        let client = Client::builder().timeout(self.timeout).build()?;

        Ok(OpenAiEmbeddingProvider {
            client,
            endpoint,
            api_key: self.api_key,
            model: self.model,
            dimensions: self.dimensions,
            batch_size: self.batch_size,
        })
    }
}

#[derive(Debug, Serialize)]
struct EmbeddingRequest<'a> {
    model: &'a str,
    input: &'a [&'a str],
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingResponse {
    data: Vec<EmbeddingItem>,
}

#[derive(Debug, Deserialize)]
struct EmbeddingItem {
    embedding: Vec<f32>,
    index: usize,
}

#[derive(Debug, Deserialize)]
struct OpenAiErrorEnvelope {
    error: OpenAiErrorPayload,
}

#[derive(Debug, Deserialize)]
struct OpenAiErrorPayload {
    message: String,
}

#[cfg(test)]
mod tests {
    use std::ops::ControlFlow;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use wiremock::matchers::{body_json_string, header, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    use super::OpenAiEmbeddingProvider;
    use crate::Error;
    use crate::embedding::{EmbedProgress, EmbeddingProvider};

    #[tokio::test]
    async fn embeds_single_batch() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/embeddings"))
            .and(header("authorization", "Bearer test-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "index": 0, "embedding": [0.1, 0.2, 0.3] },
                    { "index": 1, "embedding": [0.4, 0.5, 0.6] }
                ]
            })))
            .mount(&server)
            .await;

        let provider = OpenAiEmbeddingProvider::builder("test-key", "text-embedding-3-small", 3)
            .with_base_url(server.uri())
            .build()
            .unwrap();

        let embeddings = provider.embed(&["alpha", "beta"], None).await.unwrap();

        assert_eq!(embeddings, vec![vec![0.1, 0.2, 0.3], vec![0.4, 0.5, 0.6]]);
        assert_eq!(provider.model_id(), "text-embedding-3-small");
        assert_eq!(provider.dimensions(), 3);
    }

    #[tokio::test]
    async fn auto_chunks_and_preserves_order() {
        let server = MockServer::start().await;
        let request_bodies = Arc::new(Mutex::new(Vec::new()));
        let recorded_bodies = request_bodies.clone();

        Mock::given(method("POST"))
            .and(path("/v1/embeddings"))
            .respond_with(move |request: &Request| {
                recorded_bodies
                    .lock()
                    .unwrap()
                    .push(String::from_utf8(request.body.clone()).unwrap());

                let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
                let inputs = body["input"].as_array().unwrap();
                let mut data = Vec::new();
                for (idx, input) in inputs.iter().enumerate() {
                    let text = input.as_str().unwrap();
                    let scalar = text.trim_start_matches("text-").parse::<f32>().unwrap();
                    data.push(serde_json::json!({
                        "index": idx,
                        "embedding": [scalar, scalar + 0.5]
                    }));
                }

                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": data }))
            })
            .expect(2)
            .mount(&server)
            .await;

        let provider = OpenAiEmbeddingProvider::builder("test-key", "text-embedding-3-small", 2)
            .with_base_url(server.uri())
            .with_batch_size(2)
            .build()
            .unwrap();

        let progress = Arc::new(Mutex::new(Vec::new()));
        let callback_progress = progress.clone();
        let callback = move |update: EmbedProgress| {
            callback_progress.lock().unwrap().push(update);
            ControlFlow::Continue(())
        };

        let embeddings = provider
            .embed(&["text-1", "text-2", "text-3"], Some(&callback))
            .await
            .unwrap();

        assert_eq!(embeddings, vec![vec![1.0, 1.5], vec![2.0, 2.5], vec![3.0, 3.5]]);
        assert_eq!(
            *progress.lock().unwrap(),
            vec![
                EmbedProgress { completed: 2, total: 3 },
                EmbedProgress { completed: 3, total: 3 }
            ]
        );
        assert_eq!(request_bodies.lock().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn cancellation_stops_after_completed_chunk() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/embeddings"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "index": 0, "embedding": [0.1, 0.2] },
                    { "index": 1, "embedding": [0.3, 0.4] }
                ]
            })))
            .expect(1)
            .mount(&server)
            .await;

        let provider = OpenAiEmbeddingProvider::builder("test-key", "text-embedding-3-small", 2)
            .with_base_url(server.uri())
            .with_batch_size(2)
            .build()
            .unwrap();

        let callback = |_update: EmbedProgress| ControlFlow::Break(());
        let error = provider
            .embed(&["text-1", "text-2", "text-3"], Some(&callback))
            .await
            .unwrap_err();

        assert!(matches!(error, Error::Cancelled));
    }

    #[tokio::test]
    async fn reports_api_errors() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/embeddings"))
            .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
                "error": { "message": "invalid API key" }
            })))
            .mount(&server)
            .await;

        let provider = OpenAiEmbeddingProvider::builder("bad-key", "text-embedding-3-small", 3)
            .with_base_url(server.uri())
            .build()
            .unwrap();

        let error = provider.embed(&["alpha"], None).await.unwrap_err();
        assert!(matches!(
            error,
            Error::OpenAiApi {
                status: 401,
                message
            } if message == "invalid API key"
        ));
    }

    #[tokio::test]
    async fn rejects_malformed_payloads() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/embeddings"))
            .and(body_json_string(
                serde_json::json!({
                    "model": "text-embedding-3-small",
                    "input": ["alpha"],
                    "dimensions": 3
                })
                .to_string(),
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [
                    { "index": 0, "embedding": [0.1, 0.2] }
                ]
            })))
            .mount(&server)
            .await;

        let provider = OpenAiEmbeddingProvider::builder("test-key", "text-embedding-3-small", 3)
            .with_base_url(server.uri())
            .with_timeout(Duration::from_secs(5))
            .build()
            .unwrap();

        let error = provider.embed(&["alpha"], None).await.unwrap_err();
        assert!(matches!(error, Error::OpenAiResponse { .. }));
    }
}

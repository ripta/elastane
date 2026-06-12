//! `tracing`→`metrics` bridge for the LLM call/token/duration counters.
//!
//! Per-call token usage is recorded as a `tracing::debug!` event at every
//! provider parse site (target `elastane::llm::usage`), and every LLM call
//! is wrapped in an `#[instrument]` span carrying `provider` and `model`.
//! The dimension this Layer exists to add is `feature`: the calling handler
//! (search, ingestion, fact-resolution-judge, …) sets `feature` on an
//! ancestor span, and only by walking the active scope at event/close time
//! can the token counts and the call duration be joined to it. Direct
//! `metrics::counter!` calls at the provider sites can not see ancestor span
//! fields, which is why the LLM metrics live in a Layer rather than at the
//! emit sites.
//!
//! What it emits:
//!
//! - `elastane_llm_calls_total` — counter, incremented once per closed LLM
//!   call span.
//! - `elastane_llm_call_duration_seconds` — histogram, observed on span close
//!   with buckets configured in `serve::install_metrics_listener` from
//!   [`LLM_CALL_DURATION_BUCKETS`].
//! - `elastane_llm_tokens_total` — counter per reported token kind, driven by
//!   the `elastane::llm::usage` event.
//!
//! What it does not emit:
//!
//! - The retry counter (`elastane_llm_retries_total`) — every label is local
//!   at the retry-decision site, so it is emitted directly there.
//!
//! All label values are bounded enums per the no-content-label rule:
//! `provider`, `model`, and `operation` are derived from event/span fields
//! recorded with literal or fixed-startup values; `feature` falls back to the
//! literal [`FEATURE_UNKNOWN`] when no `feature` ancestor span is active
//! (never guessed); `kind` is one of the five `TOKEN_KIND_*` constants.
//!
//! The Layer is always installed in the global subscriber chain. When no
//! Prometheus recorder is registered (the `--metrics-bind`-absent path), the
//! `metrics::*` macros resolve to the no-op recorder, so the Layer's only
//! runtime cost is the visitor walk on `elastane::llm::usage` events and on
//! `embed`/`extract` span open/close.

use std::collections::HashMap;
use std::time::Instant;

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, Layer};
use tracing_subscriber::registry::{LookupSpan, Scope};

/// Event target the Layer matches against to recognize an LLM token-usage
/// event. Must equal the target literal in
/// `elastane_inference::usage::emit_usage`; the guard test pins this.
pub const LLM_USAGE_EVENT_TARGET: &str = "elastane::llm::usage";

/// Span names recognized as LLM call spans. Matched on
/// `span.metadata().name()` so the operation label is the span name itself.
pub const SPAN_NAME_EMBED: &str = "embed";
pub const SPAN_NAME_EXTRACT: &str = "extract";

/// Span field names. `feature` is read from ancestor scope; `provider` and
/// `model` are read from the LLM call span's own attributes.
pub const SPAN_FIELD_FEATURE: &str = "feature";
pub const SPAN_FIELD_PROVIDER: &str = "provider";
pub const SPAN_FIELD_MODEL: &str = "model";

/// LLM token-usage event field names. Must match
/// `elastane_inference::usage::emit_usage`'s key=value list verbatim; the
/// guard test pins these.
pub const EVENT_FIELD_PROVIDER: &str = "provider";
pub const EVENT_FIELD_MODEL: &str = "model";
pub const EVENT_FIELD_OPERATION: &str = "operation";
pub const EVENT_FIELD_PROMPT_TOKENS: &str = "prompt_tokens";
pub const EVENT_FIELD_COMPLETION_TOKENS: &str = "completion_tokens";
pub const EVENT_FIELD_TOTAL_TOKENS: &str = "total_tokens";
pub const EVENT_FIELD_CACHED_PROMPT_TOKENS: &str = "cached_prompt_tokens";
pub const EVENT_FIELD_REASONING_TOKENS: &str = "reasoning_tokens";

/// Prometheus metric names. Pinned here so the bucket configuration in
/// `serve.rs` and the recording sites use the same literal. The retry metric
/// is emitted directly from the rate-limited embedding wrapper and lives at
/// its emit site, not here.
pub const LLM_CALLS_TOTAL: &str = "elastane_llm_calls_total";
pub const LLM_TOKENS_TOTAL: &str = "elastane_llm_tokens_total";
pub const LLM_CALL_DURATION_SECONDS: &str = "elastane_llm_call_duration_seconds";

/// Bucket boundaries for [`LLM_CALL_DURATION_SECONDS`]. Sized for the embed
/// (~50ms–2s) and extraction/judge (1s–60s+) ranges, with a 120s top.
pub const LLM_CALL_DURATION_BUCKETS: &[f64] = &[0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0, 120.0];

/// Label value used when no `feature` ancestor span is active. Always a
/// fixed string per the no-content-label rule.
pub const FEATURE_UNKNOWN: &str = "unknown";

/// Bounded values for the `kind` label on [`LLM_TOKENS_TOTAL`].
const TOKEN_KIND_PROMPT: &str = "prompt";
const TOKEN_KIND_COMPLETION: &str = "completion";
const TOKEN_KIND_TOTAL: &str = "total";
const TOKEN_KIND_CACHED_PROMPT: &str = "cached_prompt";
const TOKEN_KIND_REASONING: &str = "reasoning";

#[derive(Clone, Debug)]
enum FieldValue {
    Str(String),
    U64(u64),
}

#[derive(Default)]
struct FieldVisitor {
    fields: HashMap<&'static str, FieldValue>,
}

impl FieldVisitor {
    fn take_str(&mut self, key: &'static str) -> Option<String> {
        match self.fields.remove(key)? {
            FieldValue::Str(s) => Some(s),
            FieldValue::U64(_) => None,
        }
    }

    fn take_u64(&mut self, key: &'static str) -> Option<u64> {
        match self.fields.remove(key)? {
            FieldValue::U64(n) => Some(n),
            FieldValue::Str(_) => None,
        }
    }
}

fn match_known_key(name: &str) -> Option<&'static str> {
    match name {
        SPAN_FIELD_FEATURE => Some(SPAN_FIELD_FEATURE),
        SPAN_FIELD_PROVIDER => Some(SPAN_FIELD_PROVIDER),
        SPAN_FIELD_MODEL => Some(SPAN_FIELD_MODEL),
        EVENT_FIELD_OPERATION => Some(EVENT_FIELD_OPERATION),
        EVENT_FIELD_PROMPT_TOKENS => Some(EVENT_FIELD_PROMPT_TOKENS),
        EVENT_FIELD_COMPLETION_TOKENS => Some(EVENT_FIELD_COMPLETION_TOKENS),
        EVENT_FIELD_TOTAL_TOKENS => Some(EVENT_FIELD_TOTAL_TOKENS),
        EVENT_FIELD_CACHED_PROMPT_TOKENS => Some(EVENT_FIELD_CACHED_PROMPT_TOKENS),
        EVENT_FIELD_REASONING_TOKENS => Some(EVENT_FIELD_REASONING_TOKENS),
        _ => None,
    }
}

impl Visit for FieldVisitor {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if let Some(name) = match_known_key(field.name()) {
            self.fields.insert(name, FieldValue::U64(value));
        }
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        if let Some(name) = match_known_key(field.name()) {
            let clamped = if value < 0 { 0 } else { value as u64 };
            self.fields.insert(name, FieldValue::U64(clamped));
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if let Some(name) = match_known_key(field.name()) {
            self.fields.insert(name, FieldValue::Str(value.to_owned()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let Some(name) = match_known_key(field.name()) else {
            return;
        };
        // `tracing` debug-formats a literal `provider = "openai"` field with
        // surrounding quotes (`"openai"`). Strip them so the captured value
        // matches what `record_str` would have produced for a plain &str.
        let raw = format!("{value:?}");
        let trimmed = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&raw);
        self.fields.insert(name, FieldValue::Str(trimmed.to_owned()));
    }
}

/// `feature` snapshot stashed in a span's extensions at creation so a later
/// scope walk can resolve the label without re-visiting span attributes.
struct FeatureField(String);

/// Per-LLM-call-span timing state.
struct LlmCallStart {
    at: Instant,
    provider: String,
    model: String,
    operation: &'static str,
}

/// `tracing_subscriber::Layer` that aggregates the LLM call lifecycle and
/// token-usage event into Prometheus metrics. See the module docs.
#[derive(Debug, Default, Clone)]
pub struct LlmMetricsLayer;

impl LlmMetricsLayer {
    pub fn new() -> Self {
        Self
    }
}

fn resolve_feature_from_scope<S>(scope: Scope<'_, S>) -> String
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    for span in scope {
        if let Some(feature) = span.extensions().get::<FeatureField>() {
            return feature.0.clone();
        }
    }
    FEATURE_UNKNOWN.to_owned()
}

impl<S> Layer<S> for LlmMetricsLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, id: &tracing::span::Id, ctx: Context<'_, S>) {
        let mut visitor = FieldVisitor::default();
        attrs.record(&mut visitor);

        let Some(span) = ctx.span(id) else { return };

        if let Some(feature) = visitor.take_str(SPAN_FIELD_FEATURE) {
            span.extensions_mut().insert(FeatureField(feature));
        }

        let operation = match span.metadata().name() {
            SPAN_NAME_EMBED => SPAN_NAME_EMBED,
            SPAN_NAME_EXTRACT => SPAN_NAME_EXTRACT,
            _ => return,
        };

        let provider = visitor.take_str(SPAN_FIELD_PROVIDER);
        let model = visitor.take_str(SPAN_FIELD_MODEL);
        // Both labels are required to mint a metric series. The rate-limited
        // embedding wrapper's span is also named `embed` but does not carry
        // `provider`, so skipping here keeps it out of the LLM call/duration
        // metrics.
        if let (Some(provider), Some(model)) = (provider, model) {
            span.extensions_mut().insert(LlmCallStart {
                at: Instant::now(),
                provider,
                model,
                operation,
            });
        }
    }

    fn on_close(&self, id: tracing::span::Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else { return };
        let start = span.extensions_mut().remove::<LlmCallStart>();
        let Some(start) = start else { return };

        let duration = start.at.elapsed().as_secs_f64();
        let feature = resolve_feature_from_scope(span.scope());

        metrics::histogram!(
            LLM_CALL_DURATION_SECONDS,
            "provider" => start.provider.clone(),
            "model" => start.model.clone(),
            "operation" => start.operation,
            "feature" => feature.clone(),
        )
        .record(duration);

        metrics::counter!(
            LLM_CALLS_TOTAL,
            "provider" => start.provider,
            "model" => start.model,
            "operation" => start.operation,
            "feature" => feature,
        )
        .increment(1);
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        if event.metadata().target() != LLM_USAGE_EVENT_TARGET {
            return;
        }

        let mut visitor = FieldVisitor::default();
        event.record(&mut visitor);

        let provider = visitor.take_str(EVENT_FIELD_PROVIDER);
        let model = visitor.take_str(EVENT_FIELD_MODEL);
        let operation = visitor.take_str(EVENT_FIELD_OPERATION);
        let (Some(provider), Some(model), Some(operation)) = (provider, model, operation) else {
            return;
        };

        let feature = match ctx.event_scope(event) {
            Some(scope) => resolve_feature_from_scope(scope),
            None => FEATURE_UNKNOWN.to_owned(),
        };

        let token_kinds = [
            (EVENT_FIELD_PROMPT_TOKENS, TOKEN_KIND_PROMPT),
            (EVENT_FIELD_COMPLETION_TOKENS, TOKEN_KIND_COMPLETION),
            (EVENT_FIELD_TOTAL_TOKENS, TOKEN_KIND_TOTAL),
            (EVENT_FIELD_CACHED_PROMPT_TOKENS, TOKEN_KIND_CACHED_PROMPT),
            (EVENT_FIELD_REASONING_TOKENS, TOKEN_KIND_REASONING),
        ];
        for (key, kind) in token_kinds {
            let Some(count) = visitor.take_u64(key) else { continue };
            metrics::counter!(
                LLM_TOKENS_TOTAL,
                "provider" => provider.clone(),
                "model" => model.clone(),
                "operation" => operation.clone(),
                "feature" => feature.clone(),
                "kind" => kind,
            )
            .increment(count);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use elastane_inference::Usage;
    use elastane_inference::usage::{PROVIDER_OPENAI, USAGE_EVENT_TARGET, emit_usage};
    use metrics::Label;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use metrics_util::{CompositeKey, MetricKind};
    use tracing_subscriber::Layer;
    use tracing_subscriber::layer::SubscriberExt;

    use super::*;

    type SnapshotEntry = (
        CompositeKey,
        Option<metrics::Unit>,
        Option<metrics::SharedString>,
        DebugValue,
    );

    /// Compares the Layer's expected target literal against the upstream
    /// `emit_usage` target constant. A drift on either side breaks the
    /// downstream metric series, so this assertion fails the build before
    /// the metrics silently disappear.
    #[test]
    fn target_constant_matches_upstream_emit_site() {
        assert_eq!(LLM_USAGE_EVENT_TARGET, USAGE_EVENT_TARGET);
    }

    fn run_with_recorder<F: FnOnce()>(body: F) -> Vec<SnapshotEntry> {
        // Mirrors the production logging.rs composition: the EnvFilter is a
        // per-layer filter on the fmt sink only, so debug-level usage events
        // still reach the metrics Layer at default verbosity. If a future
        // change moves the filter to a position that swallows debug-level
        // usage events before the Layer sees them, the tests below fail.
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let env_filter = tracing_subscriber::EnvFilter::new("info");
        let fmt_layer = tracing_subscriber::fmt::layer()
            .with_writer(std::io::sink)
            .with_filter(env_filter);
        let subscriber = tracing_subscriber::registry()
            .with(LlmMetricsLayer::new())
            .with(fmt_layer);
        let dispatch = tracing::Dispatch::new(subscriber);
        tracing::dispatcher::with_default(&dispatch, || {
            metrics::with_local_recorder(&recorder, body);
        });
        snapshotter.snapshot().into_vec()
    }

    fn labels_to_map(labels: &[Label]) -> HashMap<String, String> {
        labels
            .iter()
            .map(|l| (l.key().to_string(), l.value().to_string()))
            .collect()
    }

    fn find_counter(snapshot: &[SnapshotEntry], name: &str) -> Vec<(HashMap<String, String>, u64)> {
        snapshot
            .iter()
            .filter_map(|(ck, _, _, value)| {
                if ck.kind() != MetricKind::Counter || ck.key().name() != name {
                    return None;
                }
                let labels = labels_to_map(&ck.key().labels().cloned().collect::<Vec<_>>());
                match value {
                    DebugValue::Counter(n) => Some((labels, *n)),
                    _ => None,
                }
            })
            .collect()
    }

    fn find_histogram(snapshot: &[SnapshotEntry], name: &str) -> Vec<(HashMap<String, String>, Vec<f64>)> {
        snapshot
            .iter()
            .filter_map(|(ck, _, _, value)| {
                if ck.kind() != MetricKind::Histogram || ck.key().name() != name {
                    return None;
                }
                let labels = labels_to_map(&ck.key().labels().cloned().collect::<Vec<_>>());
                match value {
                    DebugValue::Histogram(samples) => Some((labels, samples.iter().map(|f| f.into_inner()).collect())),
                    _ => None,
                }
            })
            .collect()
    }

    /// Exercises the real `emit_usage` from `elastane-inference` inside an
    /// `embed`-named span and a `feature` ancestor, then asserts the Layer
    /// minted token counters, the calls counter, and the duration histogram
    /// with the expected bounded labels. If `emit_usage` renames a field or
    /// the Layer's matcher drifts, this test fails.
    #[test]
    fn layer_aggregates_real_emit_usage_into_metrics() {
        let snapshot = run_with_recorder(|| {
            let feature_span = tracing::info_span!("test_handler", feature = "search");
            let _feature_guard = feature_span.enter();
            let embed_span = tracing::info_span!("embed", provider = PROVIDER_OPENAI, model = "text-embedding-3-small");
            let _embed_guard = embed_span.enter();

            emit_usage(
                PROVIDER_OPENAI,
                "text-embedding-3-small",
                "embed",
                Usage {
                    prompt_tokens: Some(7),
                    completion_tokens: Some(3),
                    total_tokens: Some(10),
                    cached_prompt_tokens: Some(2),
                    reasoning_tokens: Some(1),
                },
            );
        });

        let calls = find_counter(&snapshot, LLM_CALLS_TOTAL);
        assert_eq!(calls.len(), 1, "expected one calls-counter series");
        let (labels, count) = &calls[0];
        assert_eq!(count, &1);
        assert_eq!(labels.get("provider").map(String::as_str), Some(PROVIDER_OPENAI));
        assert_eq!(labels.get("model").map(String::as_str), Some("text-embedding-3-small"));
        assert_eq!(labels.get("operation").map(String::as_str), Some(SPAN_NAME_EMBED));
        assert_eq!(labels.get("feature").map(String::as_str), Some("search"));

        let tokens = find_counter(&snapshot, LLM_TOKENS_TOTAL);
        let by_kind: HashMap<String, u64> = tokens
            .into_iter()
            .map(|(labels, count)| (labels.get("kind").cloned().unwrap_or_default(), count))
            .collect();
        assert_eq!(by_kind.get("prompt"), Some(&7));
        assert_eq!(by_kind.get("completion"), Some(&3));
        assert_eq!(by_kind.get("total"), Some(&10));
        assert_eq!(by_kind.get("cached_prompt"), Some(&2));
        assert_eq!(by_kind.get("reasoning"), Some(&1));

        let durations = find_histogram(&snapshot, LLM_CALL_DURATION_SECONDS);
        assert_eq!(durations.len(), 1, "expected one duration series");
        let (labels, samples) = &durations[0];
        assert_eq!(samples.len(), 1);
        assert_eq!(labels.get("feature").map(String::as_str), Some("search"));
        assert_eq!(labels.get("operation").map(String::as_str), Some(SPAN_NAME_EMBED));
    }

    /// With no `feature` ancestor span in scope, the Layer must label the
    /// metrics with the literal `"unknown"` — never the empty string and
    /// never absent — so dashboards see a fixed bucket for un-attributed
    /// calls.
    #[test]
    fn feature_falls_back_to_unknown_outside_feature_span() {
        let snapshot = run_with_recorder(|| {
            let embed_span = tracing::info_span!("embed", provider = PROVIDER_OPENAI, model = "text-embedding-3-small");
            let _embed_guard = embed_span.enter();
            emit_usage(
                PROVIDER_OPENAI,
                "text-embedding-3-small",
                "embed",
                Usage {
                    prompt_tokens: Some(1),
                    ..Usage::EMPTY
                },
            );
        });

        let calls = find_counter(&snapshot, LLM_CALLS_TOTAL);
        assert_eq!(calls.len(), 1);
        let (labels, _) = &calls[0];
        assert_eq!(labels.get("feature").map(String::as_str), Some(FEATURE_UNKNOWN));

        let tokens = find_counter(&snapshot, LLM_TOKENS_TOTAL);
        assert_eq!(tokens.len(), 1);
        let (labels, _) = &tokens[0];
        assert_eq!(labels.get("feature").map(String::as_str), Some(FEATURE_UNKNOWN));
    }

    /// The rate-limited embedding wrapper's span is also named `embed` but
    /// does not carry `provider`; the Layer must skip those spans so the
    /// LLM call/duration metrics are not labeled with the wrong provider.
    #[test]
    fn embed_span_without_provider_field_is_not_recorded() {
        let snapshot = run_with_recorder(|| {
            // Same name as the production LLM call span, but no `provider`
            // field — analogous to the rate-limited wrapper's span shape.
            let outer = tracing::info_span!("embed", model = "text-embedding-3-small", rate_limited = true);
            let _outer_guard = outer.enter();
            // No event, no inner LLM call span; just close the outer span
            // and check no metric series were minted.
        });
        let calls = find_counter(&snapshot, LLM_CALLS_TOTAL);
        let durations = find_histogram(&snapshot, LLM_CALL_DURATION_SECONDS);
        assert!(
            calls.is_empty(),
            "rate-limited wrapper span without `provider` must not mint a calls series",
        );
        assert!(
            durations.is_empty(),
            "rate-limited wrapper span without `provider` must not mint a duration series",
        );
    }
}

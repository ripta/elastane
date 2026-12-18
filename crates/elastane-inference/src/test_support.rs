//! Shared test scaffolding for asserting the usage `tracing` event fires with
//! the right fields. Captures every event whose target is
//! `elastane::llm::usage` into a `Mutex<Vec<CapturedEvent>>`, with each field
//! recorded into a typed enum so tests can distinguish an absent field
//! (omitted because the source `Option<u32>` was `None`) from a present one.
//!
//! Also walks the active span scope at event time and records the resolved
//! `feature` and `region` fields from any ancestor span, since `tracing`
//! does not copy ancestor span fields onto the event's own key-values.
//! This mirrors the seam the downstream metrics layer uses to aggregate by
//! feature/region without requiring providers to take a feature parameter.
//!
//! Wrap one provider call in [`with_capture`] to collect its events.

use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, Once};
use std::task::{Context as TaskContext, Poll};

use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};

/// One field value captured from a usage event.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum FieldValue {
    Str(String),
    U64(u64),
}

/// One captured usage event, keyed by field name. `span_fields` holds the
/// values resolved from the active span scope at event time (`feature`,
/// `region`), keyed by the innermost ancestor that carried each field.
#[derive(Clone, Debug, Default)]
pub(crate) struct CapturedEvent {
    pub fields: HashMap<String, FieldValue>,
    pub span_fields: HashMap<String, FieldValue>,
}

impl CapturedEvent {
    pub fn str(&self, key: &str) -> Option<&str> {
        match self.fields.get(key)? {
            FieldValue::Str(s) => Some(s.as_str()),
            FieldValue::U64(_) => None,
        }
    }

    pub fn u64(&self, key: &str) -> Option<u64> {
        match self.fields.get(key)? {
            FieldValue::U64(n) => Some(*n),
            FieldValue::Str(_) => None,
        }
    }

    pub fn has(&self, key: &str) -> bool {
        self.fields.contains_key(key)
    }

    /// Resolved value of a bounded span field (`feature`, `region`) read from
    /// the innermost ancestor span that recorded it. The caller's
    /// `#[tracing::instrument]` decorator must have used a literal string for
    /// the field value (no `%`/`?` formatting), so that the field's debug
    /// representation captured here is `"value"` rather than the bare token.
    pub fn span_str(&self, key: &str) -> Option<&str> {
        match self.span_fields.get(key)? {
            FieldValue::Str(s) => Some(s.as_str()),
            FieldValue::U64(_) => None,
        }
    }
}

#[derive(Default)]
struct CapturingVisitor {
    fields: HashMap<String, FieldValue>,
}

impl Visit for CapturingVisitor {
    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields.insert(field.name().to_owned(), FieldValue::U64(value));
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields
            .insert(field.name().to_owned(), FieldValue::U64(value as u64));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields
            .insert(field.name().to_owned(), FieldValue::Str(value.to_owned()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        // `tracing` debug-formats literal-string field values such that the
        // captured representation includes the surrounding quotes. Strip them
        // here so a span field declared as `feature = "search"` is captured as
        // `search`, matching the value `span_str(...)` callers expect.
        let raw = format!("{value:?}");
        let trimmed = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(&raw);
        self.fields
            .insert(field.name().to_owned(), FieldValue::Str(trimmed.to_owned()));
    }
}

/// Per-span snapshot of the bounded fields the metrics layer reads from the
/// active span scope: `feature` and `region`. Recorded at span creation by a
/// fresh [`CapturingVisitor`] and stashed in the span's extensions so
/// [`on_event`] can walk the scope and resolve them without re-parsing the
/// span attributes.
#[derive(Clone, Debug, Default)]
struct SpanFieldSnapshot {
    fields: HashMap<String, FieldValue>,
}

/// Handle returned by [`with_capture`]. Holds the captured events; read them
/// after the captured future resolves.
#[derive(Clone, Default)]
pub(crate) struct CaptureHandle {
    events: Arc<Mutex<Vec<CapturedEvent>>>,
}

impl CaptureHandle {
    pub fn events(&self) -> Vec<CapturedEvent> {
        self.events.lock().unwrap().clone()
    }
}

type Sink = Arc<Mutex<Vec<CapturedEvent>>>;

thread_local! {
    /// The sink of the capture whose future this thread is polling right now.
    /// Usage events emitted while it is unset belong to no capture and are dropped.
    static CURRENT_SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

/// Captures for every test, installed once as the process-wide default and routing each event
/// to [`CURRENT_SINK`].
///
/// A per-test scoped dispatcher raced: `tracing` caches each callsite's interest globally, so a
/// callsite first hit by a parallel test with no dispatcher could be cached as "never" and skip
/// a later capture's event. A global subscriber that is interested in every callsite leaves
/// nothing to cache as "never" once it is installed.
struct CapturingLayer;

/// Bounded fields the metrics layer (and these tests) read from the active
/// span scope at event time. Kept small and explicit so the snapshot stays in
/// a tiny `HashMap` and the label cardinality remains bounded.
const SPAN_FIELDS_OF_INTEREST: &[&str] = &["feature", "region"];

impl<S> Layer<S> for CapturingLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &tracing::span::Attributes<'_>, id: &tracing::span::Id, ctx: Context<'_, S>) {
        let mut visitor = CapturingVisitor::default();
        attrs.record(&mut visitor);
        let snapshot = SpanFieldSnapshot {
            fields: visitor
                .fields
                .into_iter()
                .filter(|(k, _)| SPAN_FIELDS_OF_INTEREST.contains(&k.as_str()))
                .collect(),
        };
        if let Some(span) = ctx.span(id) {
            span.extensions_mut().insert(snapshot);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        if event.metadata().target() != "elastane::llm::usage" {
            return;
        }
        let Some(sink) = CURRENT_SINK.with(|current| current.borrow().clone()) else {
            return;
        };

        let mut visitor = CapturingVisitor::default();
        event.record(&mut visitor);

        // Walk innermost-out so the nearest ancestor wins when more than one
        // span in the scope happens to set the same bounded field.
        let mut span_fields: HashMap<String, FieldValue> = HashMap::new();
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope {
                let extensions = span.extensions();
                if let Some(snapshot) = extensions.get::<SpanFieldSnapshot>() {
                    for (key, value) in &snapshot.fields {
                        span_fields.entry(key.clone()).or_insert_with(|| value.clone());
                    }
                }
            }
        }

        sink.lock().unwrap().push(CapturedEvent {
            fields: visitor.fields,
            span_fields,
        });
    }
}

fn install_capturing_subscriber() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(Registry::default().with(CapturingLayer))
            .expect("no other global tracing subscriber is set in elastane-inference tests");
    });

    // Installing the global default rebuilds the interest cache once. A callsite whose first hit
    // straddled that rebuild can still hold the "never" it computed beforehand. Rebuilding here
    // heals such a callsite before this capture's body runs.
    tracing::callsite::rebuild_interest_cache();
}

/// Sets [`CURRENT_SINK`] for each poll of the wrapped future, and restores the previous value
/// afterwards, so the capture follows the future across `.await` points on this thread.
struct WithSink<Fut> {
    inner: Pin<Box<Fut>>,
    sink: Sink,
}

impl<Fut: Future> Future for WithSink<Fut> {
    type Output = Fut::Output;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        struct Restore(Option<Sink>);

        impl Drop for Restore {
            fn drop(&mut self) {
                let previous = self.0.take();
                CURRENT_SINK.with(|current| *current.borrow_mut() = previous);
            }
        }

        let previous = CURRENT_SINK.with(|current| current.replace(Some(self.sink.clone())));
        let _restore = Restore(previous);

        self.inner.as_mut().poll(cx)
    }
}

/// Run `body` and capture every `elastane::llm::usage` event it emits while it is being polled.
/// The returned [`CaptureHandle`] holds the captured events; inspect after the future resolves.
///
/// Events from tasks the body spawns onto other threads are not captured.
pub(crate) async fn with_capture<F, Fut, R>(body: F) -> (R, CaptureHandle)
where
    F: FnOnce(CaptureHandle) -> Fut,
    Fut: Future<Output = R>,
{
    install_capturing_subscriber();

    let handle = CaptureHandle::default();
    let result = WithSink {
        inner: Box::pin(body(handle.clone())),
        sink: handle.events.clone(),
    }
    .await;

    (result, handle)
}

#[cfg(test)]
mod tests {
    use tracing::Instrument;

    use super::with_capture;
    use crate::usage::{Usage, emit_usage};

    fn emit_one() {
        emit_usage(
            "openai",
            "test-model",
            "embed",
            Usage {
                prompt_tokens: Some(1),
                ..Usage::EMPTY
            },
        );
    }

    #[tokio::test]
    async fn event_inherits_feature_from_active_span() {
        let (_result, capture) = with_capture(|_| async {
            async {
                emit_one();
            }
            .instrument(tracing::info_span!("caller", feature = "search"))
            .await;
        })
        .await;

        let events = capture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].span_str("feature"), Some("search"));
    }

    #[tokio::test]
    async fn event_feature_is_absent_without_span() {
        let (_result, capture) = with_capture(|_| async {
            emit_one();
        })
        .await;

        let events = capture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].span_str("feature"), None);
    }

    #[tokio::test]
    async fn innermost_span_wins_when_feature_set_at_multiple_levels() {
        let (_result, capture) = with_capture(|_| async {
            async {
                async {
                    emit_one();
                }
                .instrument(tracing::info_span!("inner", feature = "fact-resolution-judge"))
                .await;
            }
            .instrument(tracing::info_span!("outer", feature = "ingestion"))
            .await;
        })
        .await;

        let events = capture.events();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].span_str("feature"), Some("fact-resolution-judge"));
    }
}

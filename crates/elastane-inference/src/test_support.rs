//! Shared test scaffolding for asserting the usage `tracing` event fires with
//! the right fields. Captures every event whose target is
//! `elastane::llm::usage` into a `Mutex<Vec<CapturedEvent>>`, with each field
//! recorded into a typed enum so tests can distinguish an absent field
//! (omitted because the source `Option<u32>` was `None`) from a present one.
//!
//! Install with [`tracing::subscriber::with_default`] for the duration of one
//! provider call.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::instrument::WithSubscriber;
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

/// One captured usage event, keyed by field name.
#[derive(Clone, Debug, Default)]
pub(crate) struct CapturedEvent {
    pub fields: HashMap<String, FieldValue>,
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
        self.fields
            .insert(field.name().to_owned(), FieldValue::Str(format!("{value:?}")));
    }
}

/// Handle returned by [`install_capture`]. Holds the captured events; drop the
/// dispatcher guard before reading.
#[derive(Clone, Default)]
pub(crate) struct CaptureHandle {
    events: Arc<Mutex<Vec<CapturedEvent>>>,
}

impl CaptureHandle {
    pub fn events(&self) -> Vec<CapturedEvent> {
        self.events.lock().unwrap().clone()
    }
}

struct CapturingLayer {
    events: Arc<Mutex<Vec<CapturedEvent>>>,
}

impl<S> Layer<S> for CapturingLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        if event.metadata().target() != "elastane::llm::usage" {
            return;
        }
        let mut visitor = CapturingVisitor::default();
        event.record(&mut visitor);
        self.events
            .lock()
            .unwrap()
            .push(CapturedEvent { fields: visitor.fields });
    }
}

/// Run `body` with a subscriber installed that captures every
/// `elastane::llm::usage` event. The returned [`CaptureHandle`] holds the
/// captured events; inspect after the future resolves. The subscriber is
/// attached to the future via [`WithSubscriber::with_subscriber`] so it stays
/// in effect across `.await` points, unlike a synchronous
/// `with_default` guard.
pub(crate) async fn with_capture<F, Fut, R>(body: F) -> (R, CaptureHandle)
where
    F: FnOnce(CaptureHandle) -> Fut,
    Fut: std::future::Future<Output = R>,
{
    let handle = CaptureHandle::default();
    let layer = CapturingLayer {
        events: handle.events.clone(),
    };
    let subscriber = Registry::default().with(layer);
    let result = body(handle.clone()).with_subscriber(subscriber).await;
    (result, handle)
}

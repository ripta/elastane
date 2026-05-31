//! OTLP traces export wiring.
//!
//! `serve` calls [`install`] after parsing `--otlp-endpoint` to build the
//! HTTP/protobuf OTLP exporter, attach a `tracing-opentelemetry` layer to the
//! process-global subscriber via the `reload::Layer` slot in `logging.rs`,
//! and return a drain guard that flushes and shuts down the tracer provider
//! when dropped.
//!
//! Env precedence:
//! `ELASTANE_OTLP_HEADERS` > `OTEL_EXPORTER_OTLP_HEADERS` > none, and
//! `ELASTANE_OTLP_PROTOCOL` > `OTEL_EXPORTER_OTLP_PROTOCOL` > none. The
//! protocol value is read and recorded for forward-compatibility but ignored
//! in v1 (the transport is fixed at HTTP/protobuf). Header material travels
//! only via env so bearer tokens never land plaintext on disk.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;

use opentelemetry::KeyValue;
use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::{SpanExporter, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::error::OTelSdkResult;
use opentelemetry_sdk::resource::EnvResourceDetector;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider, SpanData, SpanExporter as SpanExporterTrait};
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::logging;

const ELASTANE_HEADERS_ENV: &str = "ELASTANE_OTLP_HEADERS";
const OTEL_HEADERS_ENV: &str = "OTEL_EXPORTER_OTLP_HEADERS";
const ELASTANE_PROTOCOL_ENV: &str = "ELASTANE_OTLP_PROTOCOL";
const OTEL_PROTOCOL_ENV: &str = "OTEL_EXPORTER_OTLP_PROTOCOL";
const ELASTANE_SAMPLE_RATE_ENV: &str = "ELASTANE_OTLP_SAMPLE_RATE";
const OTEL_SAMPLER_ARG_ENV: &str = "OTEL_TRACES_SAMPLER_ARG";

/// Tracer name passed to `SdkTracerProvider::tracer`. Identifies this
/// instrumentation library scope in the exported `InstrumentationScope`
/// field.
const TRACER_NAME: &str = "elastane";

/// `service.name` hardcoded on every exported span. Operators who need a
/// different value override it via `OTEL_RESOURCE_ATTRIBUTES=service.name=...`.
const SERVICE_NAME: &str = "elastane";

/// Translates elastane-native tracing field names to OTel semantic-convention
/// attribute names at the OTLP export boundary. The rename happens in
/// [`SemconvExporter::export`] so the underlying `tracing` span fields,
/// stderr/JSON log output, and the metrics layer (which reads the
/// elastane-native names) are unaffected.
///
/// Attribute keys not in this table pass through to OTLP unchanged. The
/// table is pinned to a single OTel semconv revision; revisit on major
/// semconv version bumps (the GenAI semconv is still stabilizing).
const SEMCONV_MAPPING: &[(&str, &str)] = &[
    ("provider", "gen_ai.system"),
    ("model", "gen_ai.request.model"),
    ("operation", "gen_ai.operation.name"),
    ("method", "http.request.method"),
    ("route", "http.route"),
    ("status", "http.response.status_code"),
];

/// Returns the OTel semconv attribute name for an elastane-native field
/// name, or `None` if the caller should pass the key through verbatim.
///
/// Linear scan over six entries beats a `HashMap` lookup at this size and
/// avoids the static-init machinery. If the table grows past ~20 entries,
/// swap for `phf` or `OnceLock<HashMap>`.
fn map_attribute_key(name: &str) -> Option<&'static str> {
    SEMCONV_MAPPING
        .iter()
        .find_map(|&(elastane, otel)| (elastane == name).then_some(otel))
}

/// `SpanExporter` decorator that rewrites elastane-native attribute keys to
/// OTel semantic-convention names before forwarding the batch to the inner
/// OTLP exporter. See [`SEMCONV_MAPPING`].
///
/// Lifecycle methods (`shutdown`, `shutdown_with_timeout`, `force_flush`,
/// `set_resource`) MUST delegate explicitly — the trait provides no-op
/// defaults, and a wrapper that relied on them would silently break
/// `Resource` propagation and the drain guard's flush-on-drop.
pub(crate) struct SemconvExporter<E: SpanExporterTrait> {
    inner: E,
}

impl<E: SpanExporterTrait> SemconvExporter<E> {
    pub(crate) fn new(inner: E) -> Self {
        Self { inner }
    }
}

impl<E: SpanExporterTrait> fmt::Debug for SemconvExporter<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SemconvExporter").finish_non_exhaustive()
    }
}

impl<E: SpanExporterTrait> SpanExporterTrait for SemconvExporter<E> {
    fn export(&self, mut batch: Vec<SpanData>) -> impl std::future::Future<Output = OTelSdkResult> + Send {
        for span in &mut batch {
            for kv in &mut span.attributes {
                if let Some(otel_name) = map_attribute_key(kv.key.as_str()) {
                    kv.key = otel_name.into();
                }
            }
        }
        self.inner.export(batch)
    }

    fn shutdown(&self) -> OTelSdkResult {
        self.inner.shutdown()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }
}

/// RAII handle to the active OTLP pipeline. On drop, flushes any buffered
/// spans and shuts the tracer provider down. Must be scoped inside
/// `run_server`'s async fn so `Drop` runs before the tokio runtime is torn
/// down.
pub struct OtlpDrainGuard {
    provider: SdkTracerProvider,
}

impl Drop for OtlpDrainGuard {
    fn drop(&mut self) {
        if let Err(err) = self.provider.force_flush() {
            warn!(error = ?err, "OTLP force_flush failed during shutdown");
        }
        if let Err(err) = self.provider.shutdown() {
            warn!(error = ?err, "OTLP tracer provider shutdown failed");
        }
    }
}

/// Build the OTLP exporter, attach the OTel layer to the process-global
/// subscriber via the reload slot, and return a drain guard. Returns `Err`
/// when the reload handle was never populated (i.e. `logging::init` was not
/// called first) or when the exporter could not be constructed.
pub fn install(endpoint: &str, sample_rate: Option<f64>) -> Result<OtlpDrainGuard, String> {
    let handle = logging::otel_reload_handle()
        .ok_or_else(|| "OTel reload handle missing; logging::init must run before otlp::install".to_string())?;

    let headers = headers_from_env();
    let protocol = protocol_from_env();
    if let Some(p) = protocol.as_deref() {
        debug!(
            protocol = p,
            "OTLP protocol env recorded (v1 transport pinned to http/protobuf)"
        );
    }

    let mut builder = SpanExporter::builder().with_http().with_endpoint(endpoint);
    if let Some(map) = headers {
        builder = builder.with_headers(map);
    }
    let exporter = builder
        .build()
        .map_err(|e| format!("failed to build OTLP span exporter: {e}"))?;
    // Annotated binding so a future refactor that accidentally unwraps
    // the semconv decorator fails at compile time instead of silently
    // shipping elastane-native attribute keys to the OTel backend.
    let exporter: SemconvExporter<_> = SemconvExporter::new(exporter);

    let resource = build_resource();
    let rate = resolve_sample_rate(sample_rate);
    let sampler = Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(rate)));

    let provider = SdkTracerProvider::builder()
        .with_batch_exporter(exporter)
        .with_resource(resource)
        .with_sampler(sampler)
        .build();
    let tracer = provider.tracer(TRACER_NAME);
    let layer = tracing_opentelemetry::layer().with_tracer(tracer);

    handle
        .reload(Some(layer))
        .map_err(|e| format!("failed to attach OTel layer to subscriber: {e}"))?;

    info!(endpoint = %endpoint, sample_rate = rate, "OTLP exporter enabled");
    Ok(OtlpDrainGuard { provider })
}

/// Build the per-process `Resource` for exported spans.
///
/// Hardcoded defaults — `service.name`, `service.version`, and a fresh UUID v4
/// `service.instance.id` — are placed first; `EnvResourceDetector` then merges
/// `OTEL_RESOURCE_ATTRIBUTES` on top so operators can override any of the
/// three (or add `deployment.environment`, `service.namespace`, etc.) via the
/// standard env. `OTEL_SERVICE_NAME` is deliberately not honored: only
/// `OTEL_RESOURCE_ATTRIBUTES` is recognized.
fn build_resource() -> Resource {
    let instance_id = Uuid::new_v4().to_string();
    Resource::builder_empty()
        .with_attributes([
            KeyValue::new("service.name", SERVICE_NAME),
            KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
            KeyValue::new("service.instance.id", instance_id),
        ])
        .with_detector(Box::new(EnvResourceDetector::new()))
        .build()
}

/// Resolve the head-based sample rate.
///
/// Precedence: `--otlp-sample-rate` flag > `ELASTANE_OTLP_SAMPLE_RATE` >
/// `OTEL_TRACES_SAMPLER_ARG` > 1.0. Unparseable env values log a warning and
/// fall through to the next source. The final value is clamped to `[0.0,
/// 1.0]`; NaN falls back to 1.0.
fn resolve_sample_rate(flag: Option<f64>) -> f64 {
    if let Some(v) = flag {
        return clamp_rate(v);
    }
    let env_sources = [
        (ELASTANE_SAMPLE_RATE_ENV, std::env::var(ELASTANE_SAMPLE_RATE_ENV).ok()),
        (OTEL_SAMPLER_ARG_ENV, std::env::var(OTEL_SAMPLER_ARG_ENV).ok()),
    ];
    for (name, raw) in env_sources {
        let Some(raw) = raw else { continue };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        match trimmed.parse::<f64>() {
            Ok(v) => return clamp_rate(v),
            Err(e) => {
                warn!(env = name, value = trimmed, error = %e, "OTLP sample-rate env unparseable; falling through")
            }
        }
    }
    1.0
}

fn clamp_rate(v: f64) -> f64 {
    if v.is_nan() {
        return 1.0;
    }
    v.clamp(0.0, 1.0)
}

/// Resolve the OTLP headers map from env, applying the documented precedence.
/// Returns `None` when both envs are unset or empty.
fn headers_from_env() -> Option<HashMap<String, String>> {
    let raw = read_env_first(ELASTANE_HEADERS_ENV, OTEL_HEADERS_ENV)?;
    Some(parse_headers(&raw))
}

/// Resolve the OTLP protocol value from env, applying the documented
/// precedence. Returned but not consumed in v1; the surface exists so a
/// future change can wire a real protocol selector without re-deriving the
/// precedence rules.
fn protocol_from_env() -> Option<String> {
    read_env_first(ELASTANE_PROTOCOL_ENV, OTEL_PROTOCOL_ENV)
}

fn read_env_first(primary: &str, fallback: &str) -> Option<String> {
    if let Ok(v) = std::env::var(primary)
        && !v.trim().is_empty()
    {
        return Some(v);
    }
    if let Ok(v) = std::env::var(fallback)
        && !v.trim().is_empty()
    {
        return Some(v);
    }
    None
}

/// Parse a comma-separated `key=value` header list as defined by
/// `OTEL_EXPORTER_OTLP_HEADERS`. Malformed entries (no `=`, empty key) are
/// skipped with a single `warn!` line; the rest pass through. Returning an
/// empty map is fine: the exporter just sends no extra headers.
fn parse_headers(raw: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        match entry.split_once('=') {
            Some((k, v)) => {
                let key = k.trim();
                if key.is_empty() {
                    warn!(entry = entry, "OTLP header entry has empty key; skipping");
                    continue;
                }
                map.insert(key.to_string(), v.trim().to_string());
            }
            None => warn!(entry = entry, "OTLP header entry missing `=`; skipping"),
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that mutate `ELASTANE_OTLP_SAMPLE_RATE` /
    /// `OTEL_TRACES_SAMPLER_ARG`. `cargo test` runs tests in parallel, and
    /// these env vars are process-global; without serialization a concurrent
    /// test could read the wrong value.
    static SAMPLE_RATE_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// RAII helper that captures and restores both sample-rate env vars
    /// around a test body. Holds the serialization lock for its lifetime.
    struct SampleRateEnv {
        _lock: std::sync::MutexGuard<'static, ()>,
        prior: Vec<(&'static str, Option<String>)>,
    }

    impl SampleRateEnv {
        fn new() -> Self {
            let lock = SAMPLE_RATE_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let keys = [ELASTANE_SAMPLE_RATE_ENV, OTEL_SAMPLER_ARG_ENV];
            let prior = keys
                .into_iter()
                .map(|k| {
                    let v = std::env::var(k).ok();
                    unsafe { std::env::remove_var(k) };
                    (k, v)
                })
                .collect();
            Self { _lock: lock, prior }
        }

        fn set(self, key: &'static str, value: &str) -> Self {
            unsafe { std::env::set_var(key, value) };
            self
        }
    }

    impl Drop for SampleRateEnv {
        fn drop(&mut self) {
            for (k, v) in self.prior.drain(..) {
                match v {
                    Some(val) => unsafe { std::env::set_var(k, val) },
                    None => unsafe { std::env::remove_var(k) },
                }
            }
        }
    }

    #[test]
    fn clamp_rate_passes_through_in_range() {
        assert_eq!(clamp_rate(0.0), 0.0);
        assert_eq!(clamp_rate(0.5), 0.5);
        assert_eq!(clamp_rate(1.0), 1.0);
    }

    #[test]
    fn clamp_rate_clamps_out_of_range() {
        assert_eq!(clamp_rate(-0.5), 0.0);
        assert_eq!(clamp_rate(2.0), 1.0);
    }

    #[test]
    fn clamp_rate_treats_nan_as_one() {
        assert_eq!(clamp_rate(f64::NAN), 1.0);
    }

    #[test]
    fn resolve_sample_rate_defaults_to_one() {
        let _env = SampleRateEnv::new();
        assert_eq!(resolve_sample_rate(None), 1.0);
    }

    #[test]
    fn resolve_sample_rate_flag_wins_over_envs() {
        let _env = SampleRateEnv::new()
            .set(ELASTANE_SAMPLE_RATE_ENV, "0.1")
            .set(OTEL_SAMPLER_ARG_ENV, "0.2");
        assert_eq!(resolve_sample_rate(Some(0.5)), 0.5);
    }

    #[test]
    fn resolve_sample_rate_flag_is_clamped() {
        let _env = SampleRateEnv::new();
        assert_eq!(resolve_sample_rate(Some(-1.0)), 0.0);
        assert_eq!(resolve_sample_rate(Some(2.0)), 1.0);
    }

    #[test]
    fn resolve_sample_rate_elastane_env_wins_over_otel() {
        let _env = SampleRateEnv::new()
            .set(ELASTANE_SAMPLE_RATE_ENV, "0.3")
            .set(OTEL_SAMPLER_ARG_ENV, "0.7");
        assert_eq!(resolve_sample_rate(None), 0.3);
    }

    #[test]
    fn resolve_sample_rate_otel_env_used_when_only_one_set() {
        let _env = SampleRateEnv::new().set(OTEL_SAMPLER_ARG_ENV, "0.25");
        assert_eq!(resolve_sample_rate(None), 0.25);
    }

    #[test]
    fn resolve_sample_rate_skips_blank_envs() {
        let _env = SampleRateEnv::new()
            .set(ELASTANE_SAMPLE_RATE_ENV, "   ")
            .set(OTEL_SAMPLER_ARG_ENV, "0.4");
        assert_eq!(resolve_sample_rate(None), 0.4);
    }

    #[test]
    fn resolve_sample_rate_unparseable_falls_through() {
        // ELASTANE env is garbage; OTEL env has a usable value — the fallthrough
        // must reach OTEL rather than stopping at the bad primary.
        let _env = SampleRateEnv::new()
            .set(ELASTANE_SAMPLE_RATE_ENV, "not-a-number")
            .set(OTEL_SAMPLER_ARG_ENV, "0.6");
        assert_eq!(resolve_sample_rate(None), 0.6);
    }

    #[test]
    fn resolve_sample_rate_unparseable_in_all_envs_returns_default() {
        let _env = SampleRateEnv::new()
            .set(ELASTANE_SAMPLE_RATE_ENV, "garbage1")
            .set(OTEL_SAMPLER_ARG_ENV, "garbage2");
        assert_eq!(resolve_sample_rate(None), 1.0);
    }

    #[test]
    fn resolve_sample_rate_env_value_is_clamped() {
        let _env = SampleRateEnv::new().set(ELASTANE_SAMPLE_RATE_ENV, "2.5");
        assert_eq!(resolve_sample_rate(None), 1.0);
    }

    #[test]
    fn parse_headers_handles_simple_pairs() {
        let h = parse_headers("k1=v1,k2=v2");
        assert_eq!(h.get("k1").map(String::as_str), Some("v1"));
        assert_eq!(h.get("k2").map(String::as_str), Some("v2"));
    }

    #[test]
    fn parse_headers_trims_whitespace() {
        let h = parse_headers(" k1 = v1 , k2=v2 ");
        assert_eq!(h.get("k1").map(String::as_str), Some("v1"));
        assert_eq!(h.get("k2").map(String::as_str), Some("v2"));
    }

    #[test]
    fn parse_headers_skips_malformed_entries() {
        let h = parse_headers("good=ok,bad,=empty,=,also_ok=2");
        assert_eq!(h.len(), 2);
        assert_eq!(h.get("good").map(String::as_str), Some("ok"));
        assert_eq!(h.get("also_ok").map(String::as_str), Some("2"));
    }

    #[test]
    fn parse_headers_allows_value_with_equals() {
        // Bearer tokens often contain `=` (base64 padding). `split_once`
        // splits at the first `=` only, so values with `=` survive.
        let h = parse_headers("authorization=Bearer abc==");
        assert_eq!(h.get("authorization").map(String::as_str), Some("Bearer abc=="));
    }

    #[test]
    fn parse_headers_empty_input_returns_empty_map() {
        assert!(parse_headers("").is_empty());
        assert!(parse_headers(",,, ").is_empty());
    }

    // ---- semconv mapping tests ----

    #[test]
    fn semconv_mapping_table_matches_documented_pairs() {
        // Verbatim duplicate of the const table so any add/remove/rename
        // must touch this test, catching silent drift between the
        // operator-facing mapping and the implementation.
        let expected: &[(&str, &str)] = &[
            ("provider", "gen_ai.system"),
            ("model", "gen_ai.request.model"),
            ("operation", "gen_ai.operation.name"),
            ("method", "http.request.method"),
            ("route", "http.route"),
            ("status", "http.response.status_code"),
        ];
        assert_eq!(SEMCONV_MAPPING, expected);
    }

    #[test]
    fn map_attribute_key_translates_each_table_entry() {
        for &(elastane, otel) in SEMCONV_MAPPING {
            assert_eq!(
                map_attribute_key(elastane),
                Some(otel),
                "elastane field `{elastane}` did not map to `{otel}`"
            );
        }
    }

    #[test]
    fn map_attribute_key_returns_none_for_unknown_names() {
        // `feature` is deliberately not mapped — the metrics layer pins it
        // and there is no agreed OTel semconv name for the elastane
        // feature-scope concept.
        assert_eq!(map_attribute_key("feature"), None);
        assert_eq!(map_attribute_key("user.id"), None);
        assert_eq!(map_attribute_key(""), None);
    }

    #[test]
    fn map_attribute_key_is_case_sensitive() {
        // Tracing field names are case-sensitive lowercase by convention; a
        // mixed-case variant is a different field and must NOT be rewritten.
        assert_eq!(map_attribute_key("Provider"), None);
        assert_eq!(map_attribute_key("PROVIDER"), None);
        assert_eq!(map_attribute_key("Route"), None);
    }

    // ---- SemconvExporter wrapping tests ----
    //
    // Hand-rolled stub instead of `mockall`: the trait surface is small and
    // the captured-batch shape is easier to read than mock expectations.

    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default, Debug)]
    struct StubExporter {
        batches: Arc<Mutex<Vec<Vec<SpanData>>>>,
        shutdown_calls: Arc<AtomicUsize>,
        shutdown_timeout_calls: Arc<AtomicUsize>,
        flush_calls: Arc<AtomicUsize>,
        set_resource_calls: Arc<AtomicUsize>,
    }

    impl StubExporter {
        fn handles(&self) -> StubHandles {
            StubHandles {
                batches: Arc::clone(&self.batches),
                shutdown_calls: Arc::clone(&self.shutdown_calls),
                shutdown_timeout_calls: Arc::clone(&self.shutdown_timeout_calls),
                flush_calls: Arc::clone(&self.flush_calls),
                set_resource_calls: Arc::clone(&self.set_resource_calls),
            }
        }
    }

    struct StubHandles {
        batches: Arc<Mutex<Vec<Vec<SpanData>>>>,
        shutdown_calls: Arc<AtomicUsize>,
        shutdown_timeout_calls: Arc<AtomicUsize>,
        flush_calls: Arc<AtomicUsize>,
        set_resource_calls: Arc<AtomicUsize>,
    }

    impl SpanExporterTrait for StubExporter {
        fn export(&self, batch: Vec<SpanData>) -> impl std::future::Future<Output = OTelSdkResult> + Send {
            let batches = Arc::clone(&self.batches);
            async move {
                batches.lock().unwrap().push(batch);
                Ok(())
            }
        }

        fn shutdown(&self) -> OTelSdkResult {
            self.shutdown_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn shutdown_with_timeout(&self, _timeout: Duration) -> OTelSdkResult {
            self.shutdown_timeout_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn force_flush(&self) -> OTelSdkResult {
            self.flush_calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        fn set_resource(&mut self, _resource: &Resource) {
            self.set_resource_calls.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// Build a minimal `SpanData` carrying just the attributes under test.
    /// All other fields use type defaults / zero placeholders — they pass
    /// through the wrapper untouched and exist only to satisfy `SpanData`'s
    /// required field list.
    fn span_with_attrs(attrs: Vec<KeyValue>) -> SpanData {
        use std::borrow::Cow;
        use std::time::SystemTime;

        use opentelemetry::InstrumentationScope;
        use opentelemetry::trace::{SpanContext, SpanId, SpanKind, Status, TraceFlags, TraceId, TraceState};
        use opentelemetry_sdk::trace::{SpanEvents, SpanLinks};

        SpanData {
            span_context: SpanContext::new(
                TraceId::INVALID,
                SpanId::INVALID,
                TraceFlags::default(),
                false,
                TraceState::default(),
            ),
            parent_span_id: SpanId::INVALID,
            parent_span_is_remote: false,
            span_kind: SpanKind::Internal,
            name: Cow::Borrowed("test_span"),
            start_time: SystemTime::UNIX_EPOCH,
            end_time: SystemTime::UNIX_EPOCH,
            attributes: attrs,
            dropped_attributes_count: 0,
            events: SpanEvents::default(),
            links: SpanLinks::default(),
            status: Status::Unset,
            instrumentation_scope: InstrumentationScope::builder("test").build(),
        }
    }

    fn attr_keys(span: &SpanData) -> Vec<&str> {
        span.attributes.iter().map(|kv| kv.key.as_str()).collect()
    }

    #[tokio::test]
    async fn export_rewrites_known_keys_in_place() {
        let stub = StubExporter::default();
        let handles = stub.handles();
        let wrapper = SemconvExporter::new(stub);

        let span = span_with_attrs(vec![
            KeyValue::new("provider", "openai"),
            KeyValue::new("model", "gpt-4"),
            KeyValue::new("route", "/memory/list"),
        ]);
        wrapper.export(vec![span]).await.expect("export ok");

        let batches = handles.batches.lock().unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(
            attr_keys(&batches[0][0]),
            vec!["gen_ai.system", "gen_ai.request.model", "http.route"],
        );
    }

    #[tokio::test]
    async fn export_preserves_unknown_keys_verbatim() {
        let stub = StubExporter::default();
        let handles = stub.handles();
        let wrapper = SemconvExporter::new(stub);

        let span = span_with_attrs(vec![
            KeyValue::new("feature", "search"),
            KeyValue::new("custom.key", "value"),
        ]);
        wrapper.export(vec![span]).await.expect("export ok");

        let batches = handles.batches.lock().unwrap();
        assert_eq!(attr_keys(&batches[0][0]), vec!["feature", "custom.key"]);
    }

    #[tokio::test]
    async fn export_handles_mixed_known_and_unknown_keys_on_one_span() {
        let stub = StubExporter::default();
        let handles = stub.handles();
        let wrapper = SemconvExporter::new(stub);

        let span = span_with_attrs(vec![
            KeyValue::new("method", "POST"),
            KeyValue::new("feature", "ingestion"),
            KeyValue::new("operation", "embed"),
            KeyValue::new("status", 200_i64),
            KeyValue::new("retries", 0_i64),
        ]);
        wrapper.export(vec![span]).await.expect("export ok");

        let batches = handles.batches.lock().unwrap();
        assert_eq!(
            attr_keys(&batches[0][0]),
            vec![
                "http.request.method",
                "feature",
                "gen_ai.operation.name",
                "http.response.status_code",
                "retries",
            ],
        );
    }

    #[tokio::test]
    async fn export_rewrites_attributes_on_every_span_in_batch() {
        let stub = StubExporter::default();
        let handles = stub.handles();
        let wrapper = SemconvExporter::new(stub);

        let batch = vec![
            span_with_attrs(vec![KeyValue::new("provider", "openai")]),
            span_with_attrs(vec![KeyValue::new("route", "/search")]),
            span_with_attrs(vec![KeyValue::new("feature", "extract")]),
        ];
        wrapper.export(batch).await.expect("export ok");

        let batches = handles.batches.lock().unwrap();
        let received = &batches[0];
        assert_eq!(attr_keys(&received[0]), vec!["gen_ai.system"]);
        assert_eq!(attr_keys(&received[1]), vec!["http.route"]);
        assert_eq!(attr_keys(&received[2]), vec!["feature"]);
    }

    #[tokio::test]
    async fn export_handles_empty_attributes_without_panic() {
        let stub = StubExporter::default();
        let wrapper = SemconvExporter::new(stub);
        let span = span_with_attrs(Vec::new());
        wrapper.export(vec![span]).await.expect("export ok");
    }

    #[tokio::test]
    async fn export_handles_empty_batch_without_panic() {
        let stub = StubExporter::default();
        let wrapper = SemconvExporter::new(stub);
        wrapper.export(Vec::new()).await.expect("export ok");
    }

    #[test]
    fn lifecycle_methods_delegate_to_inner_exporter() {
        // Regression guard for the trait-default-vs-explicit-delegate
        // footgun. If any of these defaults to a no-op on the wrapper, the
        // drain guard's flush+shutdown and `Resource` propagation silently
        // stop working at runtime.
        let stub = StubExporter::default();
        let handles = stub.handles();
        let mut wrapper = SemconvExporter::new(stub);

        wrapper.shutdown().expect("shutdown ok");
        wrapper
            .shutdown_with_timeout(Duration::from_secs(1))
            .expect("shutdown_with_timeout ok");
        wrapper.force_flush().expect("force_flush ok");
        wrapper.set_resource(&Resource::builder_empty().build());

        assert_eq!(handles.shutdown_calls.load(Ordering::SeqCst), 1);
        assert_eq!(handles.shutdown_timeout_calls.load(Ordering::SeqCst), 1);
        assert_eq!(handles.flush_calls.load(Ordering::SeqCst), 1);
        assert_eq!(handles.set_resource_calls.load(Ordering::SeqCst), 1);
    }
}

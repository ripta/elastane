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

use opentelemetry::KeyValue;
use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::{SpanExporter, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::Resource;
use opentelemetry_sdk::resource::EnvResourceDetector;
use opentelemetry_sdk::trace::{Sampler, SdkTracerProvider};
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
            Err(e) => warn!(env = name, value = trimmed, error = %e, "OTLP sample-rate env unparseable; falling through"),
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
}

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

use opentelemetry::trace::TracerProvider;
use opentelemetry_otlp::{SpanExporter, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::trace::SdkTracerProvider;
use tracing::{debug, info, warn};

use crate::logging;

const ELASTANE_HEADERS_ENV: &str = "ELASTANE_OTLP_HEADERS";
const OTEL_HEADERS_ENV: &str = "OTEL_EXPORTER_OTLP_HEADERS";
const ELASTANE_PROTOCOL_ENV: &str = "ELASTANE_OTLP_PROTOCOL";
const OTEL_PROTOCOL_ENV: &str = "OTEL_EXPORTER_OTLP_PROTOCOL";

/// Tracer name passed to `SdkTracerProvider::tracer`. Identifies this
/// instrumentation library scope in the exported `InstrumentationScope`
/// field.
const TRACER_NAME: &str = "elastane";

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
pub fn install(endpoint: &str) -> Result<OtlpDrainGuard, String> {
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

    let provider = SdkTracerProvider::builder().with_batch_exporter(exporter).build();
    let tracer = provider.tracer(TRACER_NAME);
    let layer = tracing_opentelemetry::layer().with_tracer(tracer);

    handle
        .reload(Some(layer))
        .map_err(|e| format!("failed to attach OTel layer to subscriber: {e}"))?;

    info!(endpoint = %endpoint, "OTLP exporter enabled");
    Ok(OtlpDrainGuard { provider })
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

use std::sync::OnceLock;

use opentelemetry_sdk::trace::SdkTracer;
use tracing_opentelemetry::OpenTelemetryLayer;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::Registry;
use tracing_subscriber::layer::{Layer, Layered, SubscriberExt};
use tracing_subscriber::reload;
use tracing_subscriber::util::SubscriberInitExt;

use crate::llm_metrics::LlmMetricsLayer;

/// The subscriber type sitting underneath the OTel reload slot. The reload
/// `Handle` is parameterized over this exact subscriber, so naming it once
/// keeps the handle type spelled the same everywhere.
type BaseSubscriber = Layered<LlmMetricsLayer, Registry>;

/// Concrete OTel layer that the reload slot may hold. `Option<L>` itself
/// implements `Layer<S>` when `L: Layer<S>`, so the slot can start as `None`
/// (zero overhead, no OTel SDK init) and be reloaded to `Some(...)` by
/// `crate::otlp::install` once an OTLP endpoint is known.
type OtelTraceLayer = OpenTelemetryLayer<BaseSubscriber, SdkTracer>;

/// Handle type for swapping the OTel layer in/out at runtime.
pub type OtelReloadHandle = reload::Handle<Option<OtelTraceLayer>, BaseSubscriber>;

/// Process-global slot for the reload handle. Populated by `init`; read by
/// `crate::otlp::install` when `--otlp-endpoint` is supplied to `serve`.
/// CLI subcommands populate it too but leave the slot at `None`, so the
/// handle is always present once `init` has run.
static OTEL_RELOAD_HANDLE: OnceLock<OtelReloadHandle> = OnceLock::new();

/// Returns the OTel reload handle, if `init` has been called.
pub fn otel_reload_handle() -> Option<&'static OtelReloadHandle> {
    OTEL_RELOAD_HANDLE.get()
}

/// Output format for diagnostic logging. Distinct from a subcommand's `--json`
/// result flag, which formats command output on stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum LogFormat {
    Human,
    Json,
}

/// First-party crate targets bumped by `-v`/`-vv`. EnvFilter has no glob, so the
/// elastane crates are enumerated here; third-party noise (tokio, hyper, ...)
/// stays at the `info` baseline.
const ELASTANE_CRATES: &[&str] = &[
    "elastane_cli",
    "elastane_core",
    "elastane_engine",
    "elastane_inference",
    "elastane_layer",
    "elastane_protocol",
    "elastane_query",
    "elastane_secret_scanner",
    "elastane_timeline",
];

/// Custom event targets (not crate names) that should be bumped alongside the
/// first-party crates so `-v`/`-vv` actually surfaces them. EnvFilter matches
/// targets as module paths, so a custom target like `elastane::llm::usage`
/// would never be picked up by any `elastane_*` directive — it needs its own
/// entry. Operators surface the LLM token-usage event by raising verbosity;
/// without this list the event stays elided even at `-vv`.
const ELASTANE_EVENT_TARGETS: &[&str] = &["elastane::llm::usage"];

/// Resolve EnvFilter directives. Precedence: `ELASTANE_LOG` (verbatim directives)
/// > `-v`/`-vv` (elastane crates at debug/trace) > default `info`.
fn resolve_filter_directives(env_log: Option<&str>, verbose: u8) -> String {
    if let Some(directives) = env_log.map(str::trim).filter(|s| !s.is_empty()) {
        return directives.to_string();
    }
    let level = match verbose {
        0 => return "info".to_string(),
        1 => "debug",
        _ => "trace",
    };
    let mut directives = String::from("info");
    for target in ELASTANE_CRATES {
        directives.push_str(&format!(",{target}={level}"));
    }
    for target in ELASTANE_EVENT_TARGETS {
        directives.push_str(&format!(",{target}={level}"));
    }
    directives
}

/// Resolve the log format. Precedence mirrors verbosity: `ELASTANE_LOG_FORMAT`
/// env var > `--log-format` flag > default `Human`. Unrecognized env values fall
/// through to the flag/default.
fn resolve_format(env_format: Option<&str>, flag: Option<LogFormat>) -> LogFormat {
    match env_format.map(str::trim) {
        Some("json") => return LogFormat::Json,
        Some("human") => return LogFormat::Human,
        _ => {}
    }
    flag.unwrap_or(LogFormat::Human)
}

/// Install the process-global tracing subscriber. Called once in `main()` before
/// dispatch, covering `serve` and every subcommand. Human-readable stderr at
/// `info` by default (behavior-neutral); JSON is an opt-in.
pub fn init(verbose: u8, log_format: Option<LogFormat>) {
    let filter = EnvFilter::new(resolve_filter_directives(
        std::env::var("ELASTANE_LOG").ok().as_deref(),
        verbose,
    ));
    let format = resolve_format(std::env::var("ELASTANE_LOG_FORMAT").ok().as_deref(), log_format);

    // Registry composition (rather than `fmt().try_init()`) is required so
    // the LLM `tracing`→`metrics` Layer can sit in the subscriber chain
    // alongside the fmt layer. The metrics Layer is installed unconditionally:
    // with no Prometheus recorder registered, its `metrics::*` macro
    // expansions resolve to the no-op recorder and the only runtime cost is
    // the visitor walk on `elastane::llm::usage` events and `embed`/`extract`
    // span open/close.
    //
    // The EnvFilter is attached as a per-layer filter on the fmt layer rather
    // than as a global Registry-level layer so debug-level `elastane::llm::usage`
    // events still reach the metrics Layer at default verbosity (operators
    // get the token counters without needing `-v`). The fmt sink remains
    // under the user-facing filter.
    //
    // The OTel reload slot sits between the metrics layer and the fmt layer
    // so `serve` can populate it after parsing `--otlp-endpoint` without
    // re-architecting the process-global subscriber. The slot starts as
    // `None`, which `Option<L>`'s `Layer` impl turns into a no-op; CLI
    // subcommands leave it at `None` (zero OTel SDK init).
    let metrics_layer = LlmMetricsLayer::new();
    let (otel_layer, otel_handle) = reload::Layer::new(None::<OtelTraceLayer>);
    let _ = OTEL_RELOAD_HANDLE.set(otel_handle);
    let _ = match format {
        LogFormat::Json => {
            let fmt_layer = tracing_subscriber::fmt::layer()
                .json()
                .with_writer(std::io::stderr)
                .with_filter(filter);
            tracing_subscriber::registry()
                .with(metrics_layer)
                .with(otel_layer)
                .with(fmt_layer)
                .try_init()
        }
        LogFormat::Human => {
            let fmt_layer = tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(filter);
            tracing_subscriber::registry()
                .with(metrics_layer)
                .with(otel_layer)
                .with(fmt_layer)
                .try_init()
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_directives_are_info() {
        assert_eq!(resolve_filter_directives(None, 0), "info");
    }

    #[test]
    fn single_verbose_bumps_elastane_crates_to_debug() {
        let directives = resolve_filter_directives(None, 1);
        assert!(directives.starts_with("info"));
        assert!(directives.contains("elastane_core=debug"));
        assert!(directives.contains("elastane_cli=debug"));
    }

    #[test]
    fn double_verbose_uses_trace() {
        let directives = resolve_filter_directives(None, 2);
        assert!(directives.contains("elastane_engine=trace"));
        assert!(!directives.contains("debug"));
    }

    #[test]
    fn single_verbose_bumps_llm_usage_event_target() {
        // The LLM token-usage event uses a custom target with double-colon
        // segments; without an explicit directive it would not match any
        // `elastane_*` crate directive and would stay elided at every level.
        let directives = resolve_filter_directives(None, 1);
        assert!(directives.contains("elastane::llm::usage=debug"));
    }

    #[test]
    fn double_verbose_bumps_llm_usage_event_target_to_trace() {
        let directives = resolve_filter_directives(None, 2);
        assert!(directives.contains("elastane::llm::usage=trace"));
    }

    #[test]
    fn default_does_not_bump_llm_usage_event_target() {
        let directives = resolve_filter_directives(None, 0);
        assert!(!directives.contains("elastane::llm::usage"));
    }

    #[test]
    fn env_log_wins_over_verbose() {
        let directives = resolve_filter_directives(Some("warn,elastane_engine=trace"), 2);
        assert_eq!(directives, "warn,elastane_engine=trace");
    }

    #[test]
    fn blank_env_log_falls_through_to_verbose() {
        assert_eq!(resolve_filter_directives(Some("   "), 0), "info");
        assert!(resolve_filter_directives(Some(""), 1).contains("elastane_core=debug"));
    }

    #[test]
    fn env_format_wins_over_flag() {
        assert_eq!(resolve_format(Some("json"), Some(LogFormat::Human)), LogFormat::Json);
        assert_eq!(resolve_format(Some("human"), Some(LogFormat::Json)), LogFormat::Human);
    }

    #[test]
    fn flag_used_when_env_absent() {
        assert_eq!(resolve_format(None, Some(LogFormat::Json)), LogFormat::Json);
    }

    #[test]
    fn default_format_is_human() {
        assert_eq!(resolve_format(None, None), LogFormat::Human);
        assert_eq!(resolve_format(Some("garbage"), None), LogFormat::Human);
    }
}

# OTLP traces quickstart

This runbook is for operators who want to see elastane traces in a UI
without first standing up production telemetry infrastructure. It walks
through running Jaeger locally in Docker, pointing `elastane serve` at it
with `--otlp-endpoint`, and opening a trace.

If you already have an OpenTelemetry collector or a vendor endpoint
(Honeycomb, Grafana Cloud, Datadog, …), skip to
[Pointing at a different backend](#pointing-at-a-different-backend) — the
flag and env-var surface is the same.

## What you get

A local Jaeger UI showing distributed traces from elastane: each HTTP
request to the server is a span tree with the LLM and embedding calls
nested underneath. Spans use OpenTelemetry semantic-convention attribute
names (`http.route`, `http.request.method`, `gen_ai.system`,
`gen_ai.request.model`, …), so what you see here is exactly what a
production OTel backend would see.

## Prerequisites

- Docker and Docker Compose v2 (`docker compose ...`).
- The `elastane` binary installed locally (see
  [getting-started.md](../getting-started.md)).
- A scratch directory for the database — e.g. `mkdir -p /tmp/elastane-db`.

## Step 1 — Start a local trace backend

Save the following as `docker-compose.yml` in any directory:

```yaml
services:
  jaeger:
    image: jaegertracing/all-in-one:1.62
    environment:
      - COLLECTOR_OTLP_ENABLED=true
    ports:
      - "16686:16686"  # Jaeger UI
      - "4318:4318"    # OTLP HTTP receiver
```

Bring it up:

```sh
docker compose up -d
```

Jaeger all-in-one bundles the receiver, storage (in-memory by default),
and UI in a single container — fine for a local quickstart, not for
production. The OTLP HTTP receiver listens on `:4318`; the UI lives at
`http://localhost:16686`.

Operators who prefer Grafana can swap Jaeger for `grafana/tempo` +
`grafana/grafana` with the same `:4318` endpoint; the rest of this
runbook is unchanged.

## Step 2 — Run elastane with OTLP export enabled

In another shell, start `elastane serve` with `--otlp-endpoint` pointing
at the local Jaeger:

```sh
elastane serve \
    --db-dir /tmp/elastane-db \
    --bind 127.0.0.1:9090 \
    --otlp-endpoint http://localhost:4318
```

Notes on the flag surface:

- `--otlp-endpoint` is presence-as-on-switch. Without it, the
  OpenTelemetry SDK is not initialized at all (no overhead, no network
  egress). With it, the server exports every span over HTTP/protobuf
  (gRPC is not supported in v1).
- `--otlp-sample-rate <0.0..1.0>` throttles export by trace ID; the
  default is `1.0` (every trace). Useful in high-volume deployments;
  leave it alone for local exploration.
- Auth headers for vendor collectors travel via environment, never via
  flag or config file. `ELASTANE_OTLP_HEADERS` is checked first, then
  `OTEL_EXPORTER_OTLP_HEADERS`. Format: `key1=val1,key2=val2`.
- The Prometheus `/metrics` scrape (via `--metrics-bind`) is independent
  and remains the metrics surface. OTLP carries traces only in v1.

## Step 3 — Drive some traffic and open Jaeger

From a third shell, hit the running server. Any command that round-trips
through it will work — for example:

```sh
elastane status --instance http://127.0.0.1:9090
```

Then open <http://localhost:16686>, pick `elastane` from the *Service*
dropdown, and click *Find Traces*. You should see one trace per HTTP
request, with an `http_request` root span carrying `http.route`,
`http.request.method`, and `http.response.status_code`. Requests that
trigger LLM or embedding calls have nested spans with `gen_ai.system`
and `gen_ai.request.model`.

If nothing appears, check that the server logs show no OTLP export
errors and that `docker compose ps` reports Jaeger healthy.

## Cleanup

```sh
docker compose down
```

Jaeger all-in-one stores spans in memory, so a `down` discards every
trace seen so far.

## Pointing at a different backend

Vendor collectors and self-hosted OTel Collectors accept the same OTLP
HTTP endpoint. Swap the local URL for the vendor's:

```sh
ELASTANE_OTLP_HEADERS="x-honeycomb-team=$HONEYCOMB_API_KEY" \
elastane serve \
    --db-dir /var/lib/elastane/db \
    --bind 127.0.0.1:9090 \
    --otlp-endpoint https://api.honeycomb.io
```

Standard OpenTelemetry environment variables are honored as fallbacks:

| Setting | Elastane override | OTel standard fallback |
|---|---|---|
| Headers | `ELASTANE_OTLP_HEADERS` | `OTEL_EXPORTER_OTLP_HEADERS` |
| Sample rate | `ELASTANE_OTLP_SAMPLE_RATE` | `OTEL_TRACES_SAMPLER_ARG` |
| Resource attributes | — | `OTEL_RESOURCE_ATTRIBUTES` |

`OTEL_RESOURCE_ATTRIBUTES` is read verbatim and overrides the built-in
defaults (`service.name=elastane`, `service.version=<crate version>`,
`service.instance.id=<UUID per process>`). On Kubernetes, the typical
pattern is to set `OTEL_RESOURCE_ATTRIBUTES=service.instance.id=$HOSTNAME`
in the pod spec so traces are attributed to specific pods.

The endpoint URL itself is *not* env-var-controllable — `--otlp-endpoint`
is the only way to enable export, by design (an auditor reading `ps` or
`kubectl describe` can see that this server exports OTLP without
inspecting the environment).

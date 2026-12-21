# Secret Scanning at Ingestion

Elastane scans incoming content for credential material on the way into the
database. Source code, log files, chat transcripts, and operator notes
routinely carry API keys, bearer tokens, and private keys; once a secret is
ingested it lives in the layer database, flows into the embedding provider,
flows into the extraction LLM, and surfaces in search results. The scanner's
job is to keep that material out of those downstream surfaces.

The operator runbook —
[operations/secret-scanning.md](../operations/secret-scanning.md) — walks
through triaging a hit and managing the per-instance allowlist. This document
describes how the pieces fit together.

## Where the scan runs

Both ingest paths (`memory/add` and `memory/add-batch`) feed two scan passes
that share a ruleset, a policy, and an on-hit contract:

| Pass | Input | When |
|------|-------|------|
| **Document-level** | Raw text from the request body | Before the pre-embed batch call. Anything later than this point has already crossed the embedding-provider trust boundary. |
| **Memory-level** | Structured fields from the extracted memory | After extraction, before persisting. Catches the (rare) case where the LLM faithfully reproduces a key while paraphrasing. |

The document-level pass uses a hybrid threading policy: inputs at or below
256 KiB scan synchronously on the request thread; larger inputs run on
`tokio::task::spawn_blocking` so a multi-megabyte log file can't stall the
runtime. There is no auto-bypass on size — large logs are exactly the shape
of input most likely to contain a credential.

## Policy modes

The per-instance action policy lives in `_registry.db` and applies uniformly
across rules. The default is `reject`: safe-by-default for a security
control, and loud failure beats silent corruption when a credential is at
stake.

| Policy | Behavior on hit | What is stored |
|--------|-----------------|----------------|
| `reject` (default) | Single-document ingest fails with `secret detected: …`. In a batch, only the offending item fails; the rest proceed. | Nothing (the offending content is rejected). |
| `redact` | The matched span is replaced with a marker; the redacted text is stored. | Stored content + `secret_scan_action="redacted"` + `secret_scan_hits_json` carrying `{rule_id, offset, redacted_offset}` per hit. The matched bytes are never persisted. |
| `flag` | The original text is stored unchanged with a marker that downstream queries can filter on. | Original content + `secret_scan_action="flagged"` + `secret_scan_hits_json` carrying `{rule_id, offset}` per hit. |

Inspect or change the policy with `elastane secret-policy {get, set}`.
A `set` against a remote instance applies to the running server at once, with
no restart. A local `set` through `--db-dir` or a `local://` instance writes
the registry directly, and the next `elastane serve` start applies it. A
server that predates live reload reads the policy only at startup and needs a
restart, and the CLI prints a note saying so.

Each scanning request reads one copy of the policy, `scan_on_sync`, and the
context window size. A change therefore never splits one ingest between two
policies. Nodes that are already stored are not rescanned.

## On-hit contract

Whatever the policy, the matched bytes never appear in any diagnostic
surface — error responses, server logs, CLI output. The scanner exists to
keep the matched material out of storage and out of side channels;
including the bytes in an error message would re-create the leak.

A rejection error has the form:

```
secret detected: rule_id=aws-access-token doc=src/test_fixtures.py offset=1247 context="AWS_KEY = '[...]' # for tests" remediation=verify the source: rotate the credential if it is real, or allowlist this rule if a false positive
```

Each field is `key=value` for log-grep ergonomics. The `context` field
carries a small window around the matched offset with the matched span
replaced by `[...]`; default window is 20 characters on each side.

For `redact` and `flag`, the on-node metadata is the persisted analogue of
the same rule:

| Property | Value |
|----------|-------|
| `secret_scan_action` | `"redacted"` or `"flagged"`. Absent when no hits. |
| `secret_scan_hits_json` | JSON array of `{source, field?, rule_id, offset, redacted_offset?}`. `source` is `"document"`, `"memory"`, or `"subgraph"`; `field` is set for memory-level hits; `redacted_offset` is set under `redact` only. |

Audit queries can locate redacted or flagged content via
`secret_scan_action` without re-introducing the matched bytes.

## Allowlist scoping

False positives are inevitable: documented gitleaks fixtures, public keys,
test material. The allowlist suppresses a known false-positive hit without
disabling the rule globally.

Each entry has the shape:

```rust
{
    entry_id:      String,                  // UUID minted by `add`
    rule_id:       String,                  // e.g. "aws-access-token"
    pattern:       String,                  // literal or regex
    pattern_kind:  Literal | Regex,
    scope:         Instance | Layer(id) | CanonicalId(id),
    reason:        String,                  // required, non-empty
    created_at_ms: i64,
    expires_at_ms: Option<i64>,             // None = permanent
}
```

The three scope variants narrow how broadly an entry suppresses hits:

| Scope | Wire form | Use when |
|-------|-----------|----------|
| `Instance` | `instance` | The pattern is a global false positive (e.g., a documented gitleaks example string that appears in many sources). |
| `Layer(id)` | `layer:<layer-id>` | The pattern is a false positive only inside one layer's content (e.g., a layer dedicated to test fixtures). |
| `CanonicalId(id)` | `canonical_id:<canonical-id>` | The pattern is a false positive in exactly one node (the narrowest scope; useful when the same pattern would be a true positive elsewhere). |

The scanner consults the allowlist after producing a candidate hit; an entry
matches when the rule_id and the matched text both line up under the
configured scope. The `reason` field is required so a future reviewer can
evaluate whether the entry is still needed.

## Sync-import opt-in

`/sync/import-subgraph` receives content from another Elastane instance.
The default behavior is **skip**: trust that the source instance scanned at
its own ingest time per its own policy. Sync is fundamentally a
trust-the-peer mechanism — if you don't trust a peer's scanner, you
generally shouldn't be syncing from them.

Operators with high trust asymmetry (a central instance receiving sync from
many less-trusted edges) can enable `scan_on_sync` per-instance in
`_registry.db`. When enabled:

- Under `reject`, a hit fails the **entire subgraph** (HTTP 400 with the
  rejection message). No node is persisted, no edges are created. Partial-
  graph import (drop offending nodes, repair dangling edges) is not
  implemented; the operator must remediate at the source or allowlist on the
  target before retry.
- Under `redact` or `flag`, the per-node behavior matches the ingest
  pipeline. The audit JSON rides along on the imported subgraph so
  downstream queries see the marker.

`scan_on_sync` is structurally lossy: allowlists are per-instance, so a hit
that the source instance allowlists may still fire on the target. Enabling
it accepts that lossiness in exchange for defense-in-depth.

Toggle `scan_on_sync` with `elastane secret-policy set --scan-on-sync true`
(or `false`). Like the policy, a remote `set` applies to the next sync import
with no restart. A local `set` applies at the next `elastane serve` start. A
server that predates live reload needs a restart.

## Ruleset provenance

The ruleset is a vendored, gitleaks-style TOML file embedded in the binary
at build time. The `elastane-secret-scanner` crate's build script:

- Validates the SHA-256 of `vendor/gitleaks.toml` against the digest in
  `vendor/metadata.toml`. A mismatch fails the build.
- Compiles every rule's regex through the Rust `regex` crate (RE2-style,
  guaranteed linear time). A rule that fails to compile fails the build.
- Embeds the upstream gitleaks tag, commit SHA, vendor date, and source
  URL as compile-time `env!` constants.

`elastane secret-rules info` surfaces those constants and the rule count;
`elastane secret-rules list` enumerates every `rule_id` and description.
Operators can detect "binary running with a stale ruleset" without reading
source, and release notes can cite ruleset bumps. Custom or extended
rulesets are not currently supported; allowlisting is the mechanism for
suppressing noisy rules.

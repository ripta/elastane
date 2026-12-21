# Triaging a secret-scan hit

This runbook is for an operator who:

- received a `secret detected: …` error from an ingest command (or as a
  per-item failure inside a batch),
- needs to inspect what the embedded scanner is configured to detect, or
- is deciding whether to enable scanning on `/sync/import-subgraph`.

The architectural background — pipeline placement, policy modes, the on-hit
contract, allowlist scoping — lives in
[architecture/secret-scanning.md](../architecture/secret-scanning.md).

## When this runbook applies

Use it when an ingest run reports something like:

```
secret detected: rule_id=aws-access-token doc=src/test_fixtures.py offset=1247 context="AWS_KEY = '[...]' # for tests" remediation=verify the source: rotate the credential if it is real, or allowlist this rule if a false positive
```

Each field is grep-friendly:

| Field | Meaning |
|-------|---------|
| `rule_id` | The scanner rule that fired (see `elastane secret-rules list`). |
| `doc` | Caller-supplied locator: a file path for `ingest-docs`, `item[N]` inside a batch, an extracted-memory field path, or `<canonical_id>.<property>` for sync imports. |
| `offset` | Byte offset into the source text where the matched span begins. |
| `context` | A small window around the offset with the matched span replaced by `[...]`. The matched bytes are intentionally not in the error. |
| `remediation` | Static one-line hint. |

## Step 1 — Triage: true positive or false positive?

Open the source file at the offset. The matched bytes are not in the error
message; you have to look at the source to see what fired.

### True positive (a real secret)

A real credential leaked into source. Do **not** allowlist it.

1. **Rotate the credential** at its provider (AWS, GitHub, Stripe, etc.). A
   leak that has touched git history is a leak even if you remove it from
   the working copy; rotation is the only fix.
2. Remove or replace the value in the source file. For commit history, this
   is a separate problem (git rewrites have their own blast radius); for
   docs and notes, an in-place edit is enough.
3. Re-run the failing ingest. The scanner should pass on the cleaned
   content.

### False positive (test fixture, public key, documented example)

The match is a known-safe string. Add an allowlist entry with a clear
`--reason` so a future reviewer can evaluate whether the entry is still
needed.

```sh
elastane secret-allowlist add aws-access-token "AKIAIOSFODNN7EXAMPLE" \
    --reason "documented gitleaks fixture in test_fixtures.py" \
    --instance local://my-project
```

Then re-run the failing ingest.

Choose the narrowest scope that suppresses the false positive:

- `--scope canonical_id:<id>` — the pattern is safe in exactly one node.
- `--scope layer:<layer-id>` — the pattern is safe across one layer (e.g.,
  a layer dedicated to test fixtures).
- `--scope instance` (default) — the pattern is a global false positive
  (e.g., a documented example that appears in many places).

## Step 2 — Manage the allowlist

`elastane secret-allowlist` is the management surface for the per-instance
allowlist table in `_registry.db`. Every subcommand accepts `--instance`
(or `--db-dir` as a local escape hatch) to pick the instance to operate on.

### Add an entry

```sh
elastane secret-allowlist add <rule_id> <pattern> \
    --reason "<why this is safe>" \
    [--kind literal|regex] \
    [--scope instance|layer:<id>|canonical_id:<id>] \
    [--expires-at-ms <epoch-ms>] \
    [--instance <uri> | --db-dir <path>]
```

| Flag | Description |
|------|-------------|
| `<rule_id>` | The scanner rule to suppress (positional). |
| `<pattern>` | The literal string or regex (positional). |
| `--reason` | Required, non-empty rationale recorded with the entry. |
| `--kind` | `literal` (default) or `regex`. Regex patterns are compiled at add time so a malformed pattern fails the command rather than the next ingest. |
| `--scope` | `instance` (default), `layer:<id>`, or `canonical_id:<id>`. |
| `--expires-at-ms` | Optional epoch-millisecond expiry. Omit for permanent. |

The command prints the minted `entry_id`, which is the handle used for
`remove`.

### List entries

```sh
elastane secret-allowlist list [--format table|json|toml] [--instance <uri>]
```

`table` (default) is for terminal inspection; `json` and `toml` are for
programmatic use and for diff-able review. The `toml` output shape matches
what `import` accepts.

### Remove an entry

```sh
elastane secret-allowlist remove <entry_id> [--instance <uri>]
```

Identifies the row by the UUID minted at `add` time. The command exits
non-zero if no entry matches.

### Export and import

`export` dumps every entry to TOML for sharing or backup; `import` ingests
that TOML back into the same or a different instance. The two are designed
to round-trip via either a file or a pipe.

```sh
# Save the current instance's allowlist to a file.
elastane secret-allowlist export --file allowlist.toml --instance local://primary

# Apply that file to a second instance, appending to whatever is already there.
elastane secret-allowlist import --file allowlist.toml --instance local://laptop

# Or replace the second instance's allowlist wholesale.
elastane secret-allowlist import --file allowlist.toml --replace --instance local://laptop
```

The export's first line is a TOML header comment that explicitly marks the
file as informational, not authoritative — `import` mints fresh `entry_id`
values per row, so a hand-edited copy is not load-bearing against the
source instance. Use `--replace` only when you intend to wipe the target's
existing entries before insert; the default is append.

## Step 3 — Inspect or change the policy

`elastane secret-policy {get, set}` reads and writes the per-instance
secret-scan configuration: the action policy on a hit (`reject` | `redact`
| `flag`), the `scan_on_sync` opt-in, and the elision context window size.

```sh
elastane secret-policy get --instance https://elastane.corp.example.com
```

Prints something like:

```
Policy:        reject
Scan on sync:  false
Context chars: 20 (default)
```

`set` updates one or more fields in a single call; unset flags are
preserved. At least one of `--policy`, `--scan-on-sync`, `--context-chars`
must be supplied.

```sh
elastane secret-policy set \
    --policy redact \
    --scan-on-sync true \
    --instance https://elastane.corp.example.com
```

A `set` against a remote instance applies immediately to the running server.
No restart is needed. The server writes the registry and the live values in
the same request, and the CLI prints:

```
Note: the running `elastane serve` applied this change immediately; no restart needed.
```

With `--db-dir` or a `local://` instance, the CLI writes the registry
directly. It does so only when no server holds the directory. The next
`elastane serve` start on that directory applies the change, and the CLI
prints the directory it wrote to:

```
Note: `elastane serve` reads these values at startup; the next server start on `<dir>` applies them.
```

A server that predates live reload reads all three values only at startup.
Against such a server the registry is updated, but the running server keeps
enforcing the old values until it restarts. The CLI says so:

```
Note: a running `elastane serve` caches these values at startup. Restart the server for the change to take effect.
```

All three values are written in one registry transaction. A failed `set`
stores none of them, so the running server keeps enforcing what `get` reports.

`reject` is the safe default: loud failure beats silent corruption when a
credential is at stake. `redact` accepts ingest from sources known to
occasionally include keys (e.g., log streams where dropping the matched
bytes is acceptable). `flag` preserves the original text and writes a
marker that downstream queries can filter on — useful for security teams
instrumenting visibility before changing behavior.

## Step 4 — Inspect the embedded ruleset

`elastane secret-rules` surfaces the vendored gitleaks ruleset bundled with
the binary. There is no per-instance configuration — every binary carries
the ruleset baked at build time.

```sh
elastane secret-rules info
```

Prints something like:

```
Ruleset: gitleaks v8.18.2 (vendored 2026-04-30)
Commit:  abc123…
Source:  https://github.com/gitleaks/gitleaks/blob/v8.18.2/config/gitleaks.toml
Rules:   142
```

Pass `--format json` for a machine-parsable form.

```sh
elastane secret-rules list
```

Enumerates every `rule_id` and description, sorted alphabetically. Useful
when:

- An unfamiliar `rule_id` shows up in a hit and you want context.
- A binary upgrade ships, and you want to know which rules changed (diff
  the `info` output's commit SHA, then diff `list`).
- Release notes mention a ruleset bump and you want to confirm it landed.

## Step 5 — Decide whether to enable `scan_on_sync`

Sync-import scanning is per-instance opt-in and defaults to disabled. The
default reflects the sync model: you trust the peer's scan at its own
ingest time.

Enable it when:

- The receiving instance has substantially higher trust requirements than
  the senders (a central, regulated instance receiving sync from
  developer-laptop instances).
- You don't trust that all senders are running with the policy you
  expect — defense-in-depth against a misconfigured peer.

Leave it disabled when:

- All instances in the sync graph share trust posture.
- You accept the source instance's scan as authoritative.

When `scan_on_sync` is enabled and the policy is `reject`, **the entire
subgraph fails the import** — there is no partial-graph repair. The
operator must either remediate at the source or allowlist on the target
before retry. Under `redact` or `flag`, the per-node behavior matches the
ingest pipeline.

Toggle the opt-in via `elastane secret-policy`:

```sh
elastane secret-policy set --scan-on-sync true --instance https://elastane.corp.example.com
```

A `set` against a remote instance applies to the next sync import with no
restart. A local `set` takes effect at the next `elastane serve` start. A
server that predates live reload still needs a restart. See Step 3 above
for the notes the CLI prints in each case.

## Sharing an allowlist across personal instances

Personal instances (e.g., a desktop and a laptop, or one per machine in a
fleet of dev environments) often want to share the same set of allowlist
entries — the same documented fixtures and public test keys are false
positives everywhere.

The `export | import` flow supports that case directly:

```sh
# On the source machine:
elastane secret-allowlist export --instance local://my-project > /tmp/allowlist.toml
scp /tmp/allowlist.toml laptop:~/

# On the target machine:
elastane secret-allowlist import --file ~/allowlist.toml --instance local://my-project
```

`import` mints fresh `entry_id` values for each row, so re-importing the
same export is safe (it appends as a fresh batch). Use `--replace` if you
want the target to mirror the source exactly; otherwise the import appends.

The export file is informational — you can read it, you can diff two
exports, you can keep one in version control as a reference — but the
authoritative copy is the registry table on each instance. A file you
edit by hand is not load-bearing against the live policy until you
`import` it.

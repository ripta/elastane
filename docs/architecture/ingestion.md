# Ingestion

Ingestion is the path that turns external source material — markdown
documents and git history — into Memory nodes in a layer. Two CLI commands
drive it: `elastane ingest-docs` for markdown and `elastane ingest-commits`
for git. They share the same underlying machinery: deterministic canonical
IDs, upsert semantics, per-instance catch-up state, and (in remote mode)
invocation provenance via `IngestionRun` nodes.

The operations runbooks
[remote-ingestion-setup.md](../operations/remote-ingestion-setup.md) and
[migrate-to-deterministic-ids.md](../operations/migrate-to-deterministic-ids.md)
cover the operator-facing how-tos. This document is the explanation of how
the pieces fit together.

Secret scanning runs as part of both ingest paths before the pre-embed
batch call. See [secret-scanning.md](secret-scanning.md) for placement,
policy modes, and the on-hit contract;
[operations/secret-scanning.md](../operations/secret-scanning.md) for
triage and allowlist management.

## Local mode vs remote mode

Both commands resolve an instance URI before doing anything else. The two
modes differ in where ingestion happens and whether vectors are produced.

| Mode | When | Behavior |
|------|------|----------|
| **Local** | Resolved instance is `local://...` | Opens the database directory directly; writes nodes; **does not** generate embeddings. Fast, but the resulting memories aren't searchable by vector similarity until something else (e.g. a remote run, or `db reembed`) populates them. |
| **Remote** | Resolved instance is `http(s)://...` | POSTs items to the server's `memory/add-batch` endpoint. The server runs the embedding pipeline as part of the upsert, so ingested memories are immediately searchable. Authentication uses the resolved credential (env var or keychain). |

The mode is determined per-invocation, not per-database. The same database
can be ingested into directly (local mode) and through a server fronting it
(remote mode); the deterministic IDs ensure the two paths converge on the
same canonical entity.

## Deterministic canonical IDs

Every ingested Memory node carries a deterministic `canonical_id` derived
from its source location, not a UUID. This is what makes ingestion
idempotent: a second run against unchanged source produces the same IDs and
upserts onto the existing nodes.

### Documents

```
ingest:doc:{source_dir}:{relative_path}:{section_anchor}
```

- `source_dir` — basename of the directory passed to `--directory`.
- `relative_path` — path of the markdown file, relative to `source_dir`.
- `section_anchor` — GitHub-style slug of the heading hierarchy that
  contains the chunk, or `_root` for content above the first heading. Each
  heading produces one chunk.

Example: `ingest:doc:docs:guide.md:setup/configure-db`.

### Commits

```
ingest:commit:{repo_identity}:{commit_sha}
```

- `repo_identity` — derived from the repo's `origin` remote URL (`host/path`
  with the protocol stripped), or the value of `--repo-name` when an
  override is supplied. Capped at 256 bytes.
- `commit_sha` — the commit's full SHA.

Example: `ingest:commit:github.com/foo/bar:abc123…`.

### Why determinism matters

Two consequences fall out of using deterministic IDs:

1. **Re-ingestion is a no-op.** Running `--bulk` twice doesn't duplicate
   content. The upsert path's read-compare step short-circuits when content
   hasn't changed (a single timeline entry records the no-op for audit) and
   updates only the changed fields when it has.
2. **Cross-machine convergence.** A CI runner that ingests a repo and a
   developer who ingests the same repo from their machine produce the same
   canonical IDs, so the second run dedupes against the first instead of
   double-counting.

The catch is that any input that contributes to an ID must be stable across
runs. The basename of `--directory` and the repo's `origin` remote (or
`--repo-name`) are the load-bearing inputs; if either drifts, dedup breaks
silently.

## Upsert semantics

Both ingestion paths use upsert rather than insert. The server's
`memory/add-batch` endpoint reads each item's existing node (by canonical
ID), compares against the incoming content, and:

- Skips the write entirely when content is byte-identical (recorded as a
  no-op timeline entry, embedding is not regenerated).
- Updates content + metadata + embedding in a single atomic step when
  content has changed.
- Creates a new node when no existing node matches the canonical ID.

A `dry_run` flag on the batch request runs the read-compare step and
returns the predicted outcome (`Created`, `Updated`, `NoOp`) without
writing.

## Invocation provenance: `IngestionRun`

Remote-mode ingestion attaches an `IngestionRun` node to each batch that
captures the invocation. Every Memory node ingested by that run gets a
`PRODUCED_BY` edge to the run node.

The run metadata that travels on the batch request:

- `run_uuid` — UUID minted once by the CLI per invocation.
- `source_repo_revision` — for `ingest-commits`, the source repo's HEAD SHA
  resolved via `git rev-parse HEAD` before the run starts. (`ingest-commits`
  aborts if HEAD doesn't resolve; `ingest-docs` treats the field as
  best-effort.)
- `argv` — whitelisted flags from the invocation (`--directory`,
  `--catch-up`, `--since`, `--instance`). Other flags are excluded by design
  so credentials and ad-hoc paths don't leak into provenance.

Operator identity is not in this struct: the server reads it from
`AuthenticatedUser` (remote mode) or from the local OS user/hostname (local
mode), so the client cannot misattribute a run.

The point of the provenance link is operational: when something goes wrong
(a bad ingestion run pollutes the layer), the run node names every Memory
that the run touched, so the standard memory tooling can locate and revert
just those nodes.

## Catch-up state

`--catch-up` mode uses a state file to remember where the previous run
stopped. The file lives at:

```
$XDG_CACHE_HOME/elastane/state/{instance-key}/...
```

`{instance-key}` is a stable hash of the canonical instance URL, so two
instances (e.g. a local-only `local://my-project` and a remote
`https://elastane.example.com`) keep separate catch-up cursors. This is
load-bearing for users who alternate between modes: a remote-mode catch-up
run does not advance the local-mode cursor and vice versa.

The state files themselves carry per-source cursors:

- `ingest-docs` records modification timestamps and content hashes per file
  so the next catch-up walk can skip unchanged files.
- `ingest-commits` records the last SHA that was ingested per branch.

Local mode populates and reads its state directly. Remote-mode catch-up
relies on the server's deterministic-ID upsert dedup as the primary
correctness guarantee — the local catch-up file is an optimization that
avoids re-sending unchanged items on every run.

## Hooks and cron

`elastane install-hook` writes a post-commit git hook into the target
repo's `.git/hooks/post-commit` that invokes
`elastane ingest-commits --catch-up`. `elastane install-cron` schedules a
periodic catch-up run via the user's crontab.

Both wrappers respect the same instance resolution rules as a manual run,
so a project's `.elastane.toml` `[defaults] instance` is honored
automatically. For server deployments, set `ELASTANE_API_KEY` (or use
`elastane credential store`) before installing the hook so the unattended
run can authenticate.

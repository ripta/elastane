# Migrating to a new embedding model

This runbook walks an operator through switching the embedding model on a
database that already holds vectors. Switching models without re-embedding
silently corrupts similarity search — vectors from different models live in
different spaces and don't compare meaningfully — so the database enforces an
embedding-model lock that this runbook walks past intentionally.

The supported sequence is:

1. `db embedding --force` — replace the configuration entry under the lock.
2. `db migrate-metadata` — backfill `embedding_config_id` on any pre-lock
   nodes so the reembed pipeline can tell which ones still need work.
3. `db reembed` — rewrite stored vectors under the new model.

`db reembed` is resumable: each node update is atomic, and re-running the
command picks up only the nodes that haven't been migrated yet.

## When to use this runbook

Use it when **all** of the following apply:

- The database has at least one Memory node.
- You want to change the embedding `provider`, `model`, or `dimensions` (any
  of the three triggers the lock).
- You want to keep existing memories — re-ingesting from source is also a
  valid path and may be simpler when the source material is still cheap to
  walk.

## Prerequisites

- A recent backup of the database directory
  (`~/.local/share/elastane/dbs/<slug>/`). The migration is in-place; the
  backup is your only rollback.
- The new build of the `elastane` binary on the same machine that holds the
  database. The `db embedding`, `db migrate-metadata`, and `db reembed`
  commands are all local-only — see [the CLI reference](../reference.md) for
  the full access-pattern table.
- Provider credentials for the new model exported in the environment under
  the variable name you'll pass as `--api-key-env`. Without working
  credentials, `db reembed` will fail mid-run.

## Step 1 — Capture the baseline

Before changing anything, record the current configuration and per-layer
counts so the verification step has something to compare against.

```sh
elastane memory config --output json > /tmp/elastane-config-before.json
elastane memory stats  --output json > /tmp/elastane-stats-before.json
```

The fields that matter are the embedding `provider` / `model` / `dimensions`
on the config side, and the `per_layer[].count` totals on the stats side.

## Step 2 — Replace the embedding configuration

`db embedding` rejects a provider, model, or dimensions change once the
database holds vectors. Pass `--force` to override the lock; the binary
records the new configuration but does **not** rewrite any existing vectors.

```sh
elastane db embedding <slug> \
    --provider <new-provider> \
    --model <new-model> \
    --dimensions <new-dimensions> \
    --api-key-env <ENV_VAR_NAME> \
    --force
```

After this command, the database is in a transient inconsistent state:
existing nodes still hold vectors from the old model, but new writes will
embed under the new one. Continue immediately to step 3.

## Step 3 — Backfill `embedding_config_id`

`db migrate-metadata` walks every Memory node and stamps a stable
`embedding_config_id` that identifies which configuration produced the
stored vector. Nodes ingested before the per-node provenance feature
won't carry one; the reembed pipeline needs it to identify which nodes
still need work.

Dry-run first:

```sh
elastane db migrate-metadata <slug> --dry-run
```

Then apply:

```sh
elastane db migrate-metadata <slug>
```

Re-running this step is safe — it only writes to nodes that are missing the
property, and it is a no-op once every node carries one.

## Step 4 — Reembed

Reembed every layer in sequence:

```sh
elastane db reembed <slug> --all-layers
```

Or one layer at a time (useful when layers are large or when you want to
verify between batches):

```sh
elastane db reembed <slug> --layer <layer-id>
```

Useful flags:

- `--dry-run` reports `nodes_pending` and `nodes_skipped` per layer without
  writing.
- `--rebuild-index` drops and rebuilds the HNSW index after the migration.
  This happens automatically when the new dimensions differ from the old;
  pass it explicitly when dimensions are the same but you want a clean
  index after a bulk update.
- `--force` overrides sync-source ordering warnings on layers populated by
  the sync pipeline.

If the run fails partway through (e.g. provider rate limit, network blip),
re-run the same command. Atomic per-node updates mean already-migrated nodes
are skipped on the second pass.

## Step 5 — Verify

Capture a fresh configuration and counts:

```sh
elastane memory config --output json > /tmp/elastane-config-after.json
elastane memory stats  --output json > /tmp/elastane-stats-after.json
```

Expected:

- The config reports the new provider/model/dimensions.
- Per-layer counts match the baseline. Reembedding doesn't add or remove
  Memory nodes — only their vectors and `embedding_config_id` change.
- A targeted search returns results. The cheapest end-to-end check is to
  search for content you know exists:

  ```sh
  elastane memory search "<a phrase from a known memory>" --k 5
  ```

  If the search returns zero results or wildly off-topic ones, the new
  vectors don't match the configured model. Re-run step 4 with
  `--rebuild-index` to rule out a stale HNSW.

## Recovery

- **Interrupted step 3 or step 4.** Re-run the same command. Both are
  resumable by design.
- **`db embedding --force` applied but reembed not yet run.** Newly
  ingested memories are embedded under the new model; old memories are
  not. Searches that hit a layer holding both will return inconsistent
  scores. Run step 4 to recover.
- **Total rollback.** Restore the database directory from the backup taken
  in the prerequisites. There is no in-place rollback for a partially-
  reembedded database.

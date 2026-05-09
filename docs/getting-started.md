# Getting Started

This guide walks you through setting up Elastane for a project from scratch.

## Prerequisites

- **Rust 1.85+** (for building from source) or a prebuilt `elastane` binary
- **An OpenAI API key** (default embedding provider) — see
  [docs/llm-providers.md](llm-providers.md) for alternatives
- **A coding agent** that supports MCP: Claude Code or Cursor

## Step 1: Install

Build and install from source:

```sh
cargo install --path crates/elastane-cli
```

Verify the installation:

```sh
elastane --help
```

## Step 2: Configure your API key

Elastane uses environment variables for provider credentials. For the default
OpenAI provider:

```sh
export OPENAI_API_KEY="sk-..."
```

Add this to your shell profile (`~/.zshrc`, `~/.bashrc`, etc.) so it persists
across sessions. The server process inherits the environment of the `elastane
connect` command, so the key must be available when your agent starts.

## Step 3: Initialize in your project

From your project root:

```sh
elastane init
```

The wizard prompts for:

1. **Project slug** — defaults to the current directory name. Used as the
   database identifier.
2. **Instance** — defaults to `local://<slug>`. Use this default for
   single-machine setups. For shared team servers, provide an
   `https://host:port` URL instead.

After prompts, the wizard:

1. Writes `.elastane.toml` in the project directory (safe to commit — contains
   no secrets)
2. Prints an MCP JSON fragment to stdout

### Agent auto-detection

The wizard detects your coding agent automatically:

- **Claude Code**: looks for `~/.claude.json` or `~/.claude/mcp.json`
- **Cursor**: looks for `.cursor/mcp.json` in the project directory

If neither is found, it defaults to Claude Code. Override with `--agent cursor`
or `--agent claude-code`.

## Step 4: Add MCP config to your agent

Copy the JSON fragment printed by `elastane init` into your agent's MCP
configuration file.

**Claude Code** (`~/.claude/mcp.json` or project-level `.mcp.json`):

```json
{
  "mcpServers": {
    "elastane": {
      "command": "elastane",
      "args": ["connect", "--project", "/path/to/your-project/.elastane.toml"]
    }
  }
}
```

**Cursor** (`.cursor/mcp.json` in the project directory):

```json
{
  "mcpServers": {
    "elastane": {
      "command": "elastane",
      "args": ["connect", "--project", "/path/to/your-project/.elastane.toml"]
    }
  }
}
```

## Step 5: Verify

Once configured, start your coding agent. The first time `elastane connect`
runs for a project:

1. It creates the database directory at `~/.local/share/elastane/dbs/<slug>/`
2. It initializes the tier hierarchy using the "personal" template
   (`shared > language > project > user`)
3. It launches a background server process (Unix socket)
4. It bridges MCP stdio to the server

You should see `elastane: created database at ...` and
`elastane: launched server for ...` in the agent's stderr output on the first
connection.

Your agent now has the following MCP tools available:

- `memory_search` — federated search across active layers
- `memory_add` — store a new memory in the writable layer
- `memory_add_batch` — bulk add multiple memories in one call
- `memory_extract` — retrieve a single memory by ID
- `memory_update` — update content and metadata of an existing memory
- `memory_delete` — delete a single memory by ID
- `memory_delete_all` — delete all memories in scope (requires explicit confirm)
- `memory_list` — paginated list of memories
- `memory_history` — timeline entries for a memory
- `memory_stats` — per-layer counts
- `memory_summarize` — LLM-driven memory compaction
- `elastane_internalize` — copy a memory across layers
- `elastane_list_tiers` — show the database's tier hierarchy
- `elastane_list_layers` — list registered layers

You can also confirm the database from the shell directly. `elastane` ships a
`memory` CLI that talks to the local DB without going through an agent —
useful for verification, scripting, and one-off queries:

```sh
elastane memory stats
```

On a fresh DB this prints zero counts per layer. Once you ingest content in
Step 6 the counts will grow.

## Step 6: Ingest existing knowledge

Optionally, seed the knowledge base with your project's existing documentation
and history.

### Ingest markdown documents

```sh
elastane ingest-docs --bulk --directory .
```

This recursively finds markdown files, chunks them by heading boundaries, and
stores each chunk as a memory entry.

### Ingest git history

```sh
elastane ingest-commits --bulk --repo .
```

This walks the full commit history, filters trivial commits (merge commits,
version bumps), and stores each meaningful commit as a memory entry.

Ingestion follows the **currently-checked-out HEAD** in reverse chronological
order. To import only `main`'s history, run `git checkout main` before
invoking — there's no `--branch` flag, so branch selection happens via your
working tree's checkout.

### Catch-up mode

After the initial bulk ingestion, use `--catch-up` for incremental updates:

```sh
elastane ingest-docs --catch-up --directory .
elastane ingest-commits --catch-up --repo .
```

### Verify ingestion

Confirm content landed:

```sh
elastane memory stats
elastane memory list --limit 5
```

`stats` shows per-layer counts — the writable layer's count should have
grown. `list` prints the most recent entries, handy to spot-check that
commit messages or document chunks look right. Both commands accept
`-o json` for machine-readable output.

### Remote ingestion

For projects that target a shared server, pass `--instance https://...` (or
set `ELASTANE_INSTANCE`) to route ingestion through the server's embedding
pipeline so ingested content is fully searchable. See
[operations/remote-ingestion-setup.md](operations/remote-ingestion-setup.md)
for credential setup, the service-token requirement, and CI integration.

## Step 7: Query your knowledge

Now that the DB has content, you can query it two ways.

### Via your coding agent

Open a chat with your agent and ask something like:

> Search my elastane memories for notes about how we handle database
> migrations. Return the top 5 results.

The agent will call the `memory_search` MCP tool, which accepts a `query`
string, an optional `k` (default 10), and optional `tier_names` to scope the
search to specific layers (`["user", "project"]`, etc.). The agent decides
when and how to invoke this tool based on your prompts; you don't need to
call it explicitly.

### Directly via the CLI

The same federated search is available from the shell:

```sh
elastane memory search "database migrations" --k 5
```

Useful flags:

- `--k N` — number of results (default 10)
- `--tier user,project` — restrict to specific tiers
- `--min-score 0.3` — drop low-relevance hits
- `-o json` — JSON output for piping into `jq`

Querying directly is a fast way to sanity-check what your agent will see,
debug retrieval quality, or wire elastane into shell pipelines.

## Step 8: Automate ongoing ingestion

### Git hook

Install a post-commit hook that automatically ingests new commits:

```sh
elastane install-hook --repo .
```

Remove it later with:

```sh
elastane uninstall-hook --repo .
```

### Cron job

Schedule periodic catch-up ingestion (default: every 15 minutes):

```sh
elastane install-cron --repo .
```

Customize the interval:

```sh
elastane install-cron --repo . --interval 30
```

Remove it with:

```sh
elastane uninstall-cron --repo .
```

## Potential footguns

### Embedding model lock

Once a database contains vectors produced by a specific embedding model, the
model is locked: changing it without re-embedding stored vectors silently
corrupts similarity search (vectors from different models are incompatible).
The supported migration path is `db embedding --force` to update the
configuration, then `db migrate-metadata` followed by `db reembed` to rewrite
existing vectors. As a last resort, deleting the database directory and
re-ingesting also works:

```sh
rm -rf ~/.local/share/elastane/dbs/<slug>
```

The next `elastane connect` will auto-create a fresh database.

### Instance URI is baked into .elastane.toml

If you typo the instance URI during init, you'll need to manually edit
`.elastane.toml` to fix it. There's currently no `elastane config` command to
update individual settings after initialization.

### Server process lifetime

The background server launched by `elastane connect` lives as long as there's
a client using the socket. If the server dies unexpectedly, the next
`elastane connect` will relaunch it automatically. Stale socket files are
cleaned up on startup.

### Local-only by default

The default `local://` instance stores everything on your machine. This means:
- Knowledge doesn't sync across machines automatically
- The database lives at `~/.local/share/elastane/dbs/<slug>/`
- Back up this directory if the data matters to you

Cross-machine sync is available via `elastane sync` and remote instances, but
requires additional configuration (see [reference.md](reference.md)).

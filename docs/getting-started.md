# Elastane Runbook

Elastane configures [grafeo-memory](https://grafeo.dev) as an MCP server for
your coding agent. Running `elastane init` generates project config, user
defaults, and the MCP JSON fragment you paste into your agent's settings.

## Directory layout

| Path | Purpose | Commit? |
|------|---------|---------|
| `.elastane.toml` | Project config: slug, LLM model, embedding settings | Yes |
| `~/.config/elastane/config.toml` | User defaults shared across projects | No (user-specific) |
| `~/.local/share/elastane/dbs/{slug}.db` | Per-project SQLite database | No (local data) |

`.elastane.toml` contains no secrets (API keys come from environment
variables), so it is safe to commit.

User config and database files live under `~/.config` and `~/.local/share`,
outside the repository — no `.gitignore` entry needed.

## Commands

### `elastane init`

Interactive setup wizard. Prompts for:

- **Project slug** — defaults to the current directory name
- **LLM model** — `provider:model` format (default: `openai:gpt-4o-mini`)
- **Embedding provider** — default: `openai`
- **Embedding model** — default: `text-embedding-3-small`
- **Database directory** — default: `~/.local/share/elastane/dbs`
- **User ID** — default: `default`

Press Enter at any prompt to accept the default.

### Flags

| Flag | Description |
|------|-------------|
| `--agent claude-code\|cursor` | Skip agent auto-detection and use the specified agent |
| `--non-interactive` | Fail instead of prompting (for CI; requires all values via flags, not yet supported) |

### Output

After prompts, the wizard:

1. Writes `.elastane.toml` in the project directory
2. Writes `~/.config/elastane/config.toml` if it does not already exist
3. Prints the MCP JSON fragment to stdout for you to paste into your agent config

## Troubleshooting

### Missing API key warning

```
Warning: OPENAI_API_KEY is not set — grafeo-memory will need it at runtime.
```

The wizard checks that required environment variables are set for your chosen
providers. Export the variable before running `elastane init`, or set it in
your shell profile so grafeo-memory can use it at runtime.

Supported providers and their environment variables:

| Provider | Variable |
|----------|----------|
| openai | `OPENAI_API_KEY` |
| anthropic | `ANTHROPIC_API_KEY` |
| mistral | `MISTRAL_API_KEY` |
| cohere | `CO_API_KEY` |
| google | `GOOGLE_API_KEY` |
| voyageai | `VOYAGE_API_KEY` |

### Embedding model locked

```
Warning: Database uses embedding model "text-embedding-ada-002" but config
specifies "text-embedding-3-small".
```

Once a database contains vectors, the embedding model is locked. Changing the
model would silently corrupt similarity search. To resolve:

- **Revert** the embedding model in your config to match the database, or
- **Delete** the database file (`~/.local/share/elastane/dbs/{slug}.db`) to start
  fresh with the new model.

### Agent not detected

```
Warning: No coding agent detected. Defaulting to claude-code.
```

Auto-detection looks for:

- **Claude Code**: `~/.claude.json` or `~/.claude/mcp.json`
- **Cursor**: `.cursor/mcp.json` in the project directory

If neither is found, use `--agent claude-code` or `--agent cursor` to specify
explicitly.

### Config already exists

If `.elastane.toml` already exists, the wizard asks whether to overwrite. In
`--non-interactive` mode, this is treated as an error.

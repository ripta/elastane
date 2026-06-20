# LLM and Embedding Providers

Elastane uses external APIs for two purposes:

1. **Embedding** — convert text to vectors for similarity search
2. **Extraction** — use an LLM to extract structured facts, entities, and
   relationships from text

Both operations require provider credentials passed via environment variables.

## OpenAI (default)

The default and recommended provider for both embedding and extraction.

| Setting | Value |
|---------|-------|
| Environment variable | `OPENAI_API_KEY` |
| Default embedding model | `text-embedding-3-small` |
| Embedding dimensions | 1536 |
| Extraction model | `gpt-4o-mini` (chat completions) |
| Batch size | 2048 texts per request |
| Timeout | 30 seconds |

### Setup

```sh
export OPENAI_API_KEY="sk-..."
```

API keys are issued at
[platform.openai.com/api/keys](https://platform.openai.com/api/keys). API
billing is **separate** from a ChatGPT Plus subscription — Plus does not
grant API access, and API access does not require Plus. You'll need a paid
API account with billing configured before any embedding or extraction call
will succeed.

### Available embedding models

| Model | Dimensions | Notes |
|-------|-----------|-------|
| `text-embedding-3-small` | 1536 | Recommended. Good balance of quality and cost |
| `text-embedding-3-large` | 3072 | Higher quality, higher cost and storage |
| `text-embedding-ada-002` | 1536 | Legacy. Use `text-embedding-3-small` for new projects |

## Voyage AI

Anthropic's recommended embedding path. Good alternative if you're already in
the Anthropic ecosystem.

| Setting | Value |
|---------|-------|
| Environment variable | `VOYAGE_API_KEY` |
| Default batch size | 128 texts per request |
| Timeout | 30 seconds |

### Setup

```sh
export VOYAGE_API_KEY="pa-..."
```

### Available embedding models

| Model | Dimensions | Notes |
|-------|-----------|-------|
| `voyage-3` | 1024 | General-purpose |
| `voyage-3-lite` | 512 | Smaller, faster |
| `voyage-code-3` | 1024 | Optimized for code |

## Mistral

| Setting | Value |
|---------|-------|
| Environment variable | `MISTRAL_API_KEY` |
| Default batch size | 512 texts per request |
| Timeout | 30 seconds |

### Setup

```sh
export MISTRAL_API_KEY="..."
```

### Available embedding models

| Model | Dimensions | Notes |
|-------|-----------|-------|
| `mistral-embed` | 1024 | General-purpose |

## AWS Bedrock

Uses AWS credentials (not an API key) to access Titan embedding models.

| Setting | Value |
|---------|-------|
| Authentication | AWS credential chain (env vars, config files, IAM roles) |
| Region | Configured via `AWS_REGION` or AWS config |
| Default batch size | 25 texts per request |
| Timeout | 30 seconds |

### Setup

Configure AWS credentials using any standard method:

```sh
export AWS_ACCESS_KEY_ID="..."
export AWS_SECRET_ACCESS_KEY="..."
export AWS_REGION="us-east-1"
```

Or use `~/.aws/credentials` and `~/.aws/config` as usual.

### Available embedding models

| Model | Dimensions | Notes |
|-------|-----------|-------|
| `amazon.titan-embed-text-v2:0` | 1024 | Recommended |
| `amazon.titan-embed-text-v1` | 1536 | Legacy |

## OpenRouter

OpenRouter fronts dozens of embedding models — OpenAI, Google/Gemini, Qwen, and
open-source families — behind a single API key and an OpenAI-compatible
endpoint. Use it to reach Gemini or Qwen embedding models without a dedicated
backend for each.

| Setting | Value |
|---------|-------|
| Environment variable | `OPENROUTER_API_KEY` (pass explicitly via `--api-key-env`) |
| Endpoint | `https://openrouter.ai/api/v1` (OpenAI-compatible) |
| Default batch size | 2048 texts per request |
| Timeout | 30 seconds |

`openrouter` is its own provider, distinct from `openai`. The embedding model
lock keys on the provider name, not the endpoint, so `openai/text-embedding-3-small`
through OpenRouter is a different locked vector space than native OpenAI's
`text-embedding-3-small`. Pick one and stay on it for a given database.

### Setup

```sh
export OPENROUTER_API_KEY="sk-or-..."
```

Keys are issued at [openrouter.ai/keys](https://openrouter.ai/keys). Unlike the
other providers, no key env var is assumed by default — pass
`--api-key-env OPENROUTER_API_KEY` when configuring the database.

### Available embedding models

Model slugs use OpenRouter's `provider/model` format. Confirm the exact
dimensions a model supports on its OpenRouter page before configuring.

| Model | Dimensions | Notes |
|-------|-----------|-------|
| `openai/text-embedding-3-small` | 1536 | Distinct lock tuple from native OpenAI |
| `google/gemini-embedding-001` | variable | Matryoshka; dimension fixed at config time |
| `qwen/qwen3-embedding-8b` | variable | Matryoshka; dimension fixed at config time |

The configured `--dimensions` must match a width the chosen model actually
supports. Variable-dimension ("Matryoshka") models accept a range, but the value
you set is fixed at configuration time and locked thereafter — every stored
vector must share it. A mismatch between the configured dimensions and what the
model returns is rejected loudly rather than silently corrupting the vector
space.

## Choosing a provider

For most users, **OpenAI** is the simplest choice: one API key gives you both
embedding and extraction. If you're already using Anthropic's Claude and want
to minimize vendor dependencies for embeddings, **Voyage AI** is a good
alternative. To reach Gemini or Qwen embedding models without a dedicated
backend for each, use **OpenRouter**.

Key considerations:

- **Dimension size** affects storage and search speed. Smaller dimensions
  (512–1024) are faster; larger dimensions (1536–3072) may improve recall for
  nuanced queries.
- **The embedding model is locked** for a database once it holds vectors:
  changing model/dimensions silently corrupts similarity search until stored
  vectors are rewritten. The supported migration is `db embedding --force` →
  `db migrate-metadata` → `db reembed`. See the CLI reference for these
  commands. Deleting the database and re-ingesting also works as a last
  resort.
- **Extraction always uses OpenAI** (chat completions for structured JSON
  output). This is independent of your embedding provider choice.

## Multiple providers

You can use one provider for embedding and another for extraction. The
embedding provider is configured per-database (determined at creation time),
while extraction uses `OPENAI_API_KEY` regardless of the embedding provider.

This means if you use Voyage AI for embedding, you still need `OPENAI_API_KEY`
set for extraction to work.

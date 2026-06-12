# MCP Tools

When a coding agent connects through `elastane connect`, the bridge exposes a
fixed set of MCP tools. The list is bound at compile time — it doesn't depend
on database contents or session state — but tool *behavior* depends on the
session: writes target the writable layer resolved during session creation,
and reads filter against the active layer set.

This catalog covers what each tool does, its parameters, and where it sits in
the access-control model. The exhaustive request/response schemas live in the
binary's `tools/list` response; this document is a higher-level reference.

## Access-control categories

The fifteen tools fall into four categories that map onto the operation
classes in [access-control.md](access-control.md):

| Category | Behavior | Tools |
|----------|----------|-------|
| **Read** | Returns memories or metadata. Filtered by `read_scope`; no write check. | `memory_search`, `memory_related`, `memory_extract`, `memory_list`, `memory_history`, `memory_stats`, `elastane_list_tiers`, `elastane_list_layers` |
| **Write to own layer** | Writes to the session's writable layer. Subject to `check_write_authorization` and the tier's `write_scope`. | `memory_add`, `memory_add_batch`, `memory_update`, `memory_delete`, `memory_delete_all`, `memory_summarize` |
| **Cross-layer copy** | Reads from one layer, writes a derived copy to the writable layer. The write half goes through the same authorization as a `memory_add`. | `elastane_internalize` |
| **Engine-driven cascade** | Issued by the user as a write, but may trigger system-autonomous follow-on writes (consensus materialization). The user-visible write is checked normally; the engine-actor follow-ons are exempt. | `memory_add`, `memory_update`, `memory_delete` (when consensus crosses a threshold) |

## Tool reference

### Read tools

#### `memory_search`

Federated text + vector search across the active layer set. Returns ranked
results with provenance.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `query` | yes | Search query text |
| `k` | no | Maximum number of results (default 10) |
| `tier_names` | no | Restrict to specific tier names. Discover via `elastane_list_tiers`. |
| `diversity` | no | MMR options: `{ "lambda": 0.5, "fetch_k": 20 }`. Requires hybrid search (an embedding provider must be configured). |
| `per_layer_fusion` | no | Stage-1 fusion override: `{ "type": "Rrf", "k": 60 }` or `{ "type": "Weighted", "text_weight": 0.5, "vector_weight": 0.5 }` |
| `min_score` | no | Drop results below this score |
| `expansion` | no | Per-request override of the instance graph-expansion gate: `{ "enabled": true }` (optionally with `decay` / `max_per_anchor`) or `{ "enabled": false }` |

The federated search algorithm is described in [search.md](search.md).
Search-time **graph expansion** runs server-side as part of this tool: after
fusion, connected facts reached one hop across the resolved entity graph are
blended into the result at a discounted score. It is on by default and tuned
by an operator-controlled per-instance policy; the `expansion` parameter
overrides that policy for a single request. See
[graph expansion](search.md#graph-expansion).

#### `memory_related`

Pivot from an anchor across the resolved entity graph and return facts
connected to that anchor's entities — the explicit counterpart to the
automatic expansion folded into `memory_search`. One hop; output is the same
ranked-hit shape as `memory_search`, so each result carries its own
`canonical_id` and pivots can be chained.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `anchor` | yes | The pivot: a fact's `canonical_id` (the value on a returned hit) or an entity name, per `anchor_kind` |
| `anchor_kind` | no | How to interpret `anchor`: `canonical_id` (default) or `entity_name` |
| `entity_type` | no | Disambiguates an `entity_name` anchor and narrows the bridge entities walked through |
| `relation_type` | no | Filters the one relation hop to edges of this relation type |
| `k` | no | Maximum number of results (default 10) |

An `entity_name` anchor resolves through the exact-match tier only; a name
that matches nothing, or matches more than one entity, returns a loud error
listing the candidates rather than silently guessing or unioning their
neighborhoods.

#### `memory_extract`

Retrieve a single memory by canonical ID. Returns full content and metadata.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `memory_id` | yes | Canonical ID |

#### `memory_list`

List memories across the active layer set.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `layer` | no | Restrict to a single layer ID |

#### `memory_history`

Timeline entries (creates, updates, deletes) for a single memory.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `memory_id` | yes | Canonical ID |

#### `memory_stats`

Total count plus per-layer breakdown.

No parameters.

#### `elastane_list_tiers`

The database's tier hierarchy ordered by authority (highest first), with
layer counts and consensus thresholds per tier.

No parameters.

#### `elastane_list_layers`

Active layers for the current session, with tier, priority, and read/write
status.

No parameters.

### Write-to-own-layer tools

#### `memory_add`

Store a new memory in the writable layer.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `content` | yes | Text content |
| `memory_type` | no | `semantic`, `procedural`, or `episodic` |
| `infer` | no | When `true`, runs LLM extraction on `content` and stores each derived fact as a separate memory |

#### `memory_add_batch`

Store multiple memories in one call. Each item lands in the writable layer.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `items` | yes | Array of `{ content, memory_type? }` objects |

#### `memory_update`

Replace an existing memory's content. The memory is replaced in the layer
that owns it; if that layer isn't the session's writable layer, the write is
rejected.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `memory_id` | yes | Canonical ID |
| `content` | yes | New text content |
| `memory_type` | no | `semantic`, `procedural`, or `episodic` |

#### `memory_delete`

Delete a single memory. Same write-authorization rules as `memory_update`.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `memory_id` | yes | Canonical ID |

#### `memory_delete_all`

Delete every memory in scope. Defaults to the user's writable layer; an
explicit `layer` override is checked the same way as a single delete.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `layer` | no | Override the target layer |

#### `memory_summarize`

LLM-driven compaction of a single layer. Reads every memory in the target
layer, extracts key facts, and replaces the originals with summarized
versions.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `layer_id` | no | Target layer (defaults to writable layer) |

### Cross-layer copy

#### `elastane_internalize`

Create a personal derived copy of a shared memory in the writable layer. The
source memory is unchanged; the copy carries provenance linking it back. Use
this when an agent wants to override a shared fact in its personal scope
without breaking the shared version.

| Parameter | Required | Description |
|-----------|----------|-------------|
| `memory_id` | yes | Canonical ID of the source memory |
| `source_layer_id` | yes | Layer ID owning the source |
| `text_override` | no | Replacement text for the copy |

## Why this set

The split between `memory_*` (data-plane operations on memories) and
`elastane_*` (system operations specific to elastane's layered model) is
deliberate. Tools prefixed `memory_` operate on individual memories and are
the kind a generic memory-aware agent would expect; tools prefixed
`elastane_` expose the tier/layer hierarchy that other memory systems don't
have, so they're separated to make their elastane-specific semantics
obvious.

The catalog deliberately omits tools for operations that should not be
agent-driven: token management, identity mapping, and policy editing live
behind the [admin API](admin-api.md) for human operators only.

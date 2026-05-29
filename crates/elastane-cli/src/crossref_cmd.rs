//! `elastane db crossref` — deterministic cross-reference seeding pass.
//!
//! Local-only direct-DB maintenance: a bulk sweep over ingested doc `Memory`
//! nodes that recognizes the structural *shape* of a stable reference token
//! (`\b[A-Z][A-Z0-9]*-\d+\b` — JIRA `FOO-123`, `RFC-2119`, …) and emits a
//! content → referent edge `(doc Memory) -[:REFERENCES]-> (:Reference)`. No
//! reference vocabulary is hardcoded; the captured key (`FOO`, `RFC`) is data.
//!
//! The referent is a placeholder `Reference` node, not an `Entity`: it carries
//! a distinct label so it stays invisible to the entity-resolution ladder
//! (which scopes to `MATCH (n:Entity …)` and would otherwise fuse
//! near-identical tokens like `FOO-1`/`FOO-2`), the same label-scoping
//! inertness the graph already relies on. Identity is global-by-default
//! (per-token, per-layer); two docs citing the same token join through one
//! shared placeholder. Mirrors `gc_cmd.rs` for per-layer iteration and the
//! local DB open.

use std::collections::{HashMap, HashSet};

use elastane_core::Layer;
use grafeo::Value;
use regex::Regex;
use tracing::warn;

use crate::{CliError, CliResult, instance, transport};

const REFERENCE_LABEL: &str = "Reference";
const REFERENCES_EDGE_TYPE: &str = "REFERENCES";
const CROSSREF_ACTOR: &str = "crossref-seed";
const DOC_NODE_PREFIX: &str = "ingest:doc:";

/// A stable-reference token recognized in a document body. `token` is the full
/// match (`FOO-123`); `key` is the leading key segment (`FOO`), kept as a node
/// property for filtering — never as a resolvable `entity_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Reference {
    token: String,
    key: String,
}

/// Recognizes stable-reference tokens by shape: an uppercase key, a hyphen, and
/// a number (`\b[A-Z][A-Z0-9]*-\d+\b`). Returns each distinct token once, in
/// first-seen order. Uppercase-only by design — stable IDs are uppercase by
/// convention, and this keeps incidental lowercase `word-12` text out.
fn extract_references(body: &str) -> Vec<Reference> {
    // Compiled once per call; an occasional maintenance pass, so the cost is
    // negligible next to the per-layer query.
    let shape = Regex::new(r"\b([A-Z][A-Z0-9]*)-\d+\b").expect("static stable-reference shape");

    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<Reference> = Vec::new();
    for caps in shape.captures_iter(body) {
        let token = caps[0].to_owned();
        if !seen.insert(token.clone()) {
            continue;
        }
        let key = caps[1].to_owned();
        out.push(Reference { token, key });
    }
    out
}

/// The deterministic, per-token, per-layer placeholder identity. Global by
/// default: one node per token string in a layer, so every doc in that layer
/// citing the token joins through it.
fn reference_canonical_id(token: &str, layer_id: &str) -> String {
    format!("ref:{}:{}", crate::slug::slug_heading(token), layer_id)
}

/// Per-layer outcome of the seeding pass.
#[derive(Debug, Default, Clone, Copy)]
struct LayerCounts {
    docs_scanned: u64,
    references_found: u64,
    edges_created: u64,
    edges_already_linked: u64,
    referents_minted: u64,
}

pub(crate) fn cmd_db_crossref(
    name: &str,
    layer_filter: Option<&str>,
    all_layers: bool,
    dry_run: bool,
) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    let manager = transport::open_existing(&db_dir)?;
    let stack = manager.build_layer_stack()?;

    let targets: Vec<String> = if let Some(id) = layer_filter {
        if !manager.layer_ids().contains(&id) {
            return Err(CliError::Validation {
                reason: format!("layer `{id}` not found in database `{name}`"),
            });
        }
        vec![id.to_string()]
    } else {
        debug_assert!(all_layers, "clap should require one of --layer or --all-layers");
        manager.layer_ids().iter().map(|s| (*s).to_string()).collect()
    };

    let mut total = LayerCounts::default();
    let mut layers_processed: u64 = 0;

    for layer_id in &targets {
        let counts = seed_layer(&stack, layer_id, dry_run)?;
        layers_processed += 1;
        total.docs_scanned += counts.docs_scanned;
        total.references_found += counts.references_found;
        total.edges_created += counts.edges_created;
        total.edges_already_linked += counts.edges_already_linked;
        total.referents_minted += counts.referents_minted;

        let verb = if dry_run { "would create" } else { "created" };
        println!(
            "Layer {layer_id}: {} reference(s) over {} doc(s): {verb} {} edge(s), {} already linked, {} referent(s) minted",
            counts.references_found,
            counts.docs_scanned,
            counts.edges_created,
            counts.edges_already_linked,
            counts.referents_minted,
        );
    }

    if dry_run {
        println!(
            "\nDry run complete across {layers_processed} layer(s). No nodes or edges were modified ({} edge(s), {} referent(s) would be created).",
            total.edges_created, total.referents_minted,
        );
    } else {
        println!(
            "\nCross-reference seeding complete across {layers_processed} layer(s): created {} edge(s), {} already linked, minted {} referent(s).",
            total.edges_created, total.edges_already_linked, total.referents_minted,
        );
    }
    Ok(())
}

/// Scans one layer's live doc `Memory` nodes and emits `REFERENCES` edges to
/// placeholder `Reference` nodes. Idempotent: a placeholder is minted only when
/// absent, and an edge inserted only when no matching `REFERENCES` edge already
/// exists (`insert_edge` is a bare INSERT with no dedup). When `dry_run` is set,
/// nothing is written; an in-memory set tracks would-be mints so the reported
/// counts stay accurate.
fn seed_layer(stack: &elastane_engine::LayerStack, layer_id: &str, dry_run: bool) -> CliResult<LayerCounts> {
    let mut counts = LayerCounts::default();
    // Placeholder cids known to exist (already present, just minted, or — in
    // dry-run — already counted as would-mint), so the same token is not
    // re-checked or double-counted across docs.
    let mut known_refs: HashSet<String> = HashSet::new();

    let docs = {
        let Some(layer) = stack.get_layer(layer_id) else {
            warn!(layer_id = %layer_id, "skipped: layer not accessible");
            return Ok(counts);
        };
        let result =
            layer.execute_query("MATCH (n:Memory) WHERE n.retired_at IS NULL RETURN n.canonical_id, n.body")?;
        let mut docs: Vec<(String, String)> = Vec::new();
        for row in result.rows() {
            let cid = match row.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => continue,
            };
            if !cid.starts_with(DOC_NODE_PREFIX) {
                continue;
            }
            let body = match row.get(1) {
                Some(Value::String(s)) => s.to_string(),
                _ => String::new(),
            };
            docs.push((cid, body));
        }
        docs
    };

    for (doc_cid, body) in &docs {
        for reference in extract_references(body) {
            counts.references_found += 1;
            let ref_cid = reference_canonical_id(&reference.token, layer_id);

            // Mint the placeholder if it is not already known to exist.
            if !known_refs.contains(&ref_cid) {
                let exists = {
                    let layer = stack.get_layer(layer_id).expect("layer present");
                    layer.node_by_canonical_id(&ref_cid)?.is_some()
                };
                if !exists {
                    counts.referents_minted += 1;
                    if !dry_run {
                        let mut props: HashMap<String, Value> = HashMap::new();
                        props.insert("canonical_id".to_owned(), Value::String(ref_cid.clone().into()));
                        props.insert("name".to_owned(), Value::String(reference.token.clone().into()));
                        props.insert("key".to_owned(), Value::String(reference.key.clone().into()));
                        stack.insert_node(layer_id, REFERENCE_LABEL, props, CROSSREF_ACTOR)?;
                    }
                }
                known_refs.insert(ref_cid.clone());
            }

            // Emit the content → referent edge if it does not already exist.
            let layer = stack.get_layer(layer_id).expect("layer present");
            if reference_edge_exists(layer, doc_cid, &ref_cid)? {
                counts.edges_already_linked += 1;
                continue;
            }
            counts.edges_created += 1;
            if !dry_run {
                layer.insert_edge(doc_cid, &ref_cid, REFERENCES_EDGE_TYPE, HashMap::new())?;
            }
        }
        counts.docs_scanned += 1;
    }

    Ok(counts)
}

/// Probes for an existing `REFERENCES` edge from `doc_cid` to `ref_cid`.
fn reference_edge_exists(layer: &dyn Layer, doc_cid: &str, ref_cid: &str) -> CliResult<bool> {
    let mut params = HashMap::new();
    params.insert("d".to_owned(), Value::String(doc_cid.into()));
    params.insert("e".to_owned(), Value::String(ref_cid.into()));
    let result = layer.execute_query_with_params(
        &format!("MATCH (a {{canonical_id: $d}})-[r:{REFERENCES_EDGE_TYPE}]->(b {{canonical_id: $e}}) RETURN type(r)"),
        params,
    )?;
    Ok(!result.rows().is_empty())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use elastane_core::{LayerId, TierHierarchy, TierName};
    use elastane_engine::DatabaseManager;

    use super::*;

    // -------------------------------------------------------------------
    // extract_references
    // -------------------------------------------------------------------

    #[test]
    fn extracts_tokens_with_their_keys() {
        let refs = extract_references("Depends on FOO-123 and RFC-2119 here.");
        assert_eq!(
            refs,
            vec![
                Reference {
                    token: "FOO-123".to_owned(),
                    key: "FOO".to_owned()
                },
                Reference {
                    token: "RFC-2119".to_owned(),
                    key: "RFC".to_owned()
                },
            ]
        );
    }

    #[test]
    fn dedups_repeated_tokens() {
        let refs = extract_references("FOO-7, again FOO-7, and FOO-7.");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].token, "FOO-7");
    }

    #[test]
    fn ignores_lowercase_and_keyless_and_numberless() {
        // lowercase key, bare digits, key with no number, hyphen with no digits.
        let refs = extract_references("widget-12 bare 051 PROJ- ALLCAPS justtext");
        assert!(refs.is_empty(), "nothing matches the uppercase shape: {refs:?}");
    }

    #[test]
    fn matches_token_inside_filename() {
        let refs = extract_references("see PROJ-42-design-notes.md");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].token, "PROJ-42");
        assert_eq!(refs[0].key, "PROJ");
    }

    #[test]
    fn key_may_contain_digits_after_first_letter() {
        let refs = extract_references("ship UTF-8 support");
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].token, "UTF-8");
        assert_eq!(refs[0].key, "UTF");
    }

    // -------------------------------------------------------------------
    // seed_layer (temp-DB)
    // -------------------------------------------------------------------

    fn hierarchy() -> TierHierarchy {
        TierHierarchy::new(
            ["shared", "user"]
                .into_iter()
                .map(|name| TierName::new(name).unwrap())
                .collect(),
        )
        .unwrap()
    }

    fn init_db(dir: &Path, layer_id: &str) {
        let mut manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
        let id = LayerId::new(layer_id).unwrap();
        manager
            .create_layer(&id, layer_id, &TierName::new("user").unwrap(), None, &BTreeMap::new())
            .unwrap();
    }

    fn insert_doc_node(layer: &dyn Layer, canonical_id: &str, body: &str) {
        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
        props.insert("body".to_owned(), Value::String(body.into()));
        layer.insert_node("Memory", props).unwrap();
    }

    fn count_reference_edges(layer: &dyn Layer, from_cid: &str) -> usize {
        let mut params = HashMap::new();
        params.insert("c".to_owned(), Value::String(from_cid.into()));
        let result = layer
            .execute_query_with_params(
                &format!("MATCH (a {{canonical_id: $c}})-[r:{REFERENCES_EDGE_TYPE}]->(b) RETURN b.canonical_id"),
                params,
            )
            .unwrap();
        result.rows().len()
    }

    fn reference_node_exists(layer: &dyn Layer, ref_cid: &str) -> bool {
        let mut params = HashMap::new();
        params.insert("c".to_owned(), Value::String(ref_cid.into()));
        let result = layer
            .execute_query_with_params(
                &format!("MATCH (n:{REFERENCE_LABEL} {{canonical_id: $c}}) RETURN n.canonical_id"),
                params,
            )
            .unwrap();
        !result.rows().is_empty()
    }

    fn entity_node_exists(layer: &dyn Layer, ref_cid: &str) -> bool {
        let mut params = HashMap::new();
        params.insert("c".to_owned(), Value::String(ref_cid.into()));
        let result = layer
            .execute_query_with_params("MATCH (n:Entity {canonical_id: $c}) RETURN n.canonical_id", params)
            .unwrap();
        !result.rows().is_empty()
    }

    #[test]
    fn seeds_reference_nodes_and_edges() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let doc = "ingest:doc:specs:guide.md:context";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, doc, "Implements FOO-6 and RFC-2119.");
        }

        let manager = transport::open_existing(dir.path()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let counts = seed_layer(&stack, "alice", false).unwrap();
        assert_eq!(counts.docs_scanned, 1);
        assert_eq!(counts.references_found, 2);
        assert_eq!(counts.edges_created, 2);
        assert_eq!(counts.referents_minted, 2);

        let l = stack.get_layer("alice").unwrap();
        let foo = reference_canonical_id("FOO-6", "alice");
        assert!(
            reference_node_exists(l, &foo),
            "placeholder minted under Reference label"
        );
        assert!(
            !entity_node_exists(l, &foo),
            "placeholder must NOT be an Entity (stays out of the resolution ladder)"
        );
        assert!(reference_node_exists(l, &reference_canonical_id("RFC-2119", "alice")));
        assert_eq!(count_reference_edges(l, doc), 2);
    }

    #[test]
    fn two_docs_join_through_one_placeholder() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let doc_a = "ingest:doc:specs:a.md:x";
        let doc_b = "ingest:doc:specs:b.md:y";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, doc_a, "cites BAR-9");
            insert_doc_node(l, doc_b, "also cites BAR-9");
        }

        let manager = transport::open_existing(dir.path()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let counts = seed_layer(&stack, "alice", false).unwrap();
        assert_eq!(counts.referents_minted, 1, "one shared placeholder for BAR-9");
        assert_eq!(counts.edges_created, 2, "each doc links to it");

        let l = stack.get_layer("alice").unwrap();
        // The single placeholder has both docs pointing in.
        let bar = reference_canonical_id("BAR-9", "alice");
        let mut params = HashMap::new();
        params.insert("c".to_owned(), Value::String(bar.into()));
        let incoming = l
            .execute_query_with_params(
                &format!("MATCH (a)-[r:{REFERENCES_EDGE_TYPE}]->(b {{canonical_id: $c}}) RETURN a.canonical_id"),
                params,
            )
            .unwrap();
        assert_eq!(incoming.rows().len(), 2);
    }

    #[test]
    fn re_run_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let doc = "ingest:doc:specs:guide.md:intro";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, doc, "Builds on FOO-51.");
        }

        {
            let manager = transport::open_existing(dir.path()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            seed_layer(&stack, "alice", false).unwrap();
        }
        let second = {
            let manager = transport::open_existing(dir.path()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            seed_layer(&stack, "alice", false).unwrap()
        };
        assert_eq!(second.edges_created, 0);
        assert_eq!(second.edges_already_linked, 1);
        assert_eq!(second.referents_minted, 0);

        let manager = transport::open_existing(dir.path()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert_eq!(count_reference_edges(l, doc), 1, "no duplicate edge on re-run");
    }

    #[test]
    fn dry_run_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let doc = "ingest:doc:specs:guide.md:intro";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, doc, "Builds on FOO-51 and BAR-2.");
        }

        let counts = {
            let manager = transport::open_existing(dir.path()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            seed_layer(&stack, "alice", true).unwrap()
        };
        assert_eq!(counts.edges_created, 2, "dry-run reports would-be edges");
        assert_eq!(counts.referents_minted, 2, "dry-run reports would-be mints");

        let manager = transport::open_existing(dir.path()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert_eq!(count_reference_edges(l, doc), 0, "dry-run inserted no edges");
        assert!(
            !reference_node_exists(l, &reference_canonical_id("FOO-51", "alice")),
            "dry-run minted no placeholder"
        );
    }

    #[test]
    fn skips_non_doc_memory_nodes() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            // A non-doc Memory node (e.g. a fact) must not be scanned.
            insert_doc_node(l, "fact:abc123", "Mentions FOO-6 but is not a doc.");
        }

        let manager = transport::open_existing(dir.path()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let counts = seed_layer(&stack, "alice", false).unwrap();
        assert_eq!(counts.docs_scanned, 0);
        assert_eq!(counts.edges_created, 0);
    }
}

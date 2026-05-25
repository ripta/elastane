//! One-hop graph traversal over the resolved entity graph.
//!
//! The shared primitive both agent-facing graph consumers ride: the
//! `memory_related` pivot tool and search-time expansion. From an anchor it
//! walks `fact -[MENTIONS]-> Entity -[MENTIONS]-> fact'`, plus one
//! `RELATES_TO` relation hop (`fact -> Entity -> Entity' <- fact'`), and
//! returns the connected facts.
//!
//! The walk is **within-layer**: Grafeo edges cannot span database files, so a
//! one-hop edge walk is layer-local by construction. Cross-layer breadth comes
//! from fanning the walk across all active layers ([`LayerStack::related_one_hop`])
//! and collapsing shared `canonical_id`s, not from following an edge across a
//! layer boundary.
//!
//! Every hop keeps the `retired_at IS NULL` filter **on**, including the entity
//! hop. This is the deliberate opposite of a lineage walker: a stale or
//! not-yet-re-anchored `MENTIONS` edge must not be able to walk into a
//! retired/merged-loser entity, and traversal must never surface a node a
//! direct read of the same layers would not.

use std::collections::HashMap;

use grafeo::{NodeId, Value};

use elastane_core::{Layer, SearchHit};

use crate::Result;

const MENTIONS_EDGE_TYPE: &str = "MENTIONS";
const RELATES_TO_EDGE_TYPE: &str = "RELATES_TO";

/// A resolved fact node: `(canonical_id, label, properties)`.
type FactRow = (String, String, HashMap<String, Value>);

/// Where a one-hop walk starts. Both variants are already-resolved
/// `canonical_id`s; entity-name resolution (slug + exact-tier lookup +
/// ambiguity error) belongs to the `memory_related` tool, not the primitive.
#[derive(Debug, Clone)]
pub enum TraversalAnchor {
    /// A `Memory` fact's `canonical_id` — the value an agent already holds on a
    /// returned hit.
    Fact(String),
    /// An `Entity`'s `canonical_id`.
    Entity(String),
}

/// Parameters for a one-hop related-facts traversal.
#[derive(Debug, Clone)]
pub struct RelatedQuery {
    /// The node the walk pivots on.
    pub anchor: TraversalAnchor,
    /// Constrains the bridge entities walked through to this `entity_type`.
    pub entity_type: Option<String>,
    /// Constrains the `RELATES_TO` hop to edges with this `relation_type`.
    pub relation_type: Option<String>,
    /// Maximum number of neighbor facts to return.
    pub k: usize,
}

/// Walks one layer and returns the facts connected to the anchor, scored by the
/// number of distinct bridge entities that link each neighbor to the anchor.
///
/// The anchor fact itself is never returned. Every query carries the
/// `retired_at IS NULL` filter on every node variable, so neither a retired
/// bridge entity nor a retired neighbor fact can be surfaced.
pub(crate) fn neighbor_hits(
    layer: &dyn Layer,
    anchor: &TraversalAnchor,
    entity_type: Option<&str>,
    relation_type: Option<&str>,
) -> Result<Vec<SearchHit>> {
    // Resolve the anchor to its set of live bridge entities, and remember the
    // anchor fact's canonical_id so we can exclude it from its own results.
    let (mut bridges, anchor_fact) = match anchor {
        TraversalAnchor::Fact(cid) => (entities_of_fact(layer, cid, entity_type)?, Some(cid.as_str())),
        TraversalAnchor::Entity(cid) => {
            // The retired filter on `node_by_canonical_id` keeps a retired
            // anchor from seeding the walk.
            let live = layer.node_by_canonical_id(cid)?.is_some();
            let seed = if live && entity_matches_type(layer, cid, entity_type)? {
                vec![cid.clone()]
            } else {
                Vec::new()
            };
            (seed, None)
        }
    };

    // One relation hop: every entity related to a direct bridge entity is also
    // a bridge, so the facts mentioning it become neighbors too.
    let mut related = Vec::new();
    for entity in &bridges {
        related.extend(related_entities(layer, entity, relation_type)?);
    }
    bridges.extend(related);
    bridges.sort();
    bridges.dedup();

    // For each bridge entity, collect the facts mentioning it. A neighbor fact
    // reachable through several bridges scores higher.
    let mut counts: HashMap<String, u64> = HashMap::new();
    let mut resolved: HashMap<String, (String, HashMap<String, Value>)> = HashMap::new();
    for entity in &bridges {
        for (fact_cid, label, props) in facts_mentioning(layer, entity)? {
            if Some(fact_cid.as_str()) == anchor_fact {
                continue;
            }
            *counts.entry(fact_cid.clone()).or_insert(0) += 1;
            resolved.entry(fact_cid).or_insert((label, props));
        }
    }

    let mut hits: Vec<SearchHit> = resolved
        .into_iter()
        .enumerate()
        .map(|(i, (cid, (label, properties)))| {
            let score = *counts.get(&cid).unwrap_or(&0) as f64;
            SearchHit {
                canonical_id: Some(cid),
                node_id: NodeId::new(i as u64 + 1),
                score,
                label,
                properties,
            }
        })
        .collect();

    // Deterministic order (and deterministic RRF ranks downstream): more shared
    // connections first, canonical_id as the tiebreak.
    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.canonical_id.cmp(&b.canonical_id))
    });
    Ok(hits)
}

/// Live entities the anchor fact mentions, optionally narrowed by `entity_type`.
fn entities_of_fact(layer: &dyn Layer, fact_cid: &str, entity_type: Option<&str>) -> Result<Vec<String>> {
    let mut params = HashMap::new();
    params.insert("a".to_owned(), Value::String(fact_cid.into()));
    let mut filter = String::from("m.retired_at IS NULL AND e.retired_at IS NULL");
    if let Some(et) = entity_type {
        filter.push_str(" AND e.entity_type = $et");
        params.insert("et".to_owned(), Value::String(et.into()));
    }
    let gql = format!(
        "MATCH (m:Memory {{canonical_id: $a}})-[:{MENTIONS_EDGE_TYPE}]->(e:Entity) \
         WHERE {filter} RETURN e.canonical_id"
    );
    Ok(collect_first_string_column(
        &layer.execute_query_with_params(&gql, params)?,
    ))
}

/// `true` if the live entity matches `entity_type` (or no type was requested).
fn entity_matches_type(layer: &dyn Layer, entity_cid: &str, entity_type: Option<&str>) -> Result<bool> {
    let Some(et) = entity_type else {
        return Ok(true);
    };
    let mut params = HashMap::new();
    params.insert("e".to_owned(), Value::String(entity_cid.into()));
    params.insert("et".to_owned(), Value::String(et.into()));
    let result = layer.execute_query_with_params(
        "MATCH (e:Entity {canonical_id: $e}) \
         WHERE e.retired_at IS NULL AND e.entity_type = $et RETURN e.canonical_id",
        params,
    )?;
    Ok(!result.is_empty())
}

/// Live entities one `RELATES_TO` hop from `entity_cid` (either direction),
/// optionally narrowed by `relation_type`.
fn related_entities(layer: &dyn Layer, entity_cid: &str, relation_type: Option<&str>) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for outbound in [true, false] {
        let mut params = HashMap::new();
        params.insert("e".to_owned(), Value::String(entity_cid.into()));
        let mut filter = String::from("e.retired_at IS NULL AND e2.retired_at IS NULL");
        if let Some(rt) = relation_type {
            filter.push_str(" AND r.relation_type = $rt");
            params.insert("rt".to_owned(), Value::String(rt.into()));
        }
        let pattern = if outbound {
            format!("(e:Entity {{canonical_id: $e}})-[r:{RELATES_TO_EDGE_TYPE}]->(e2:Entity)")
        } else {
            format!("(e2:Entity)-[r:{RELATES_TO_EDGE_TYPE}]->(e:Entity {{canonical_id: $e}})")
        };
        let gql = format!("MATCH {pattern} WHERE {filter} RETURN e2.canonical_id");
        out.extend(collect_first_string_column(
            &layer.execute_query_with_params(&gql, params)?,
        ));
    }
    Ok(out)
}

/// Live facts mentioning `entity_cid`, as `(fact_canonical_id, label, properties)`.
fn facts_mentioning(layer: &dyn Layer, entity_cid: &str) -> Result<Vec<FactRow>> {
    let mut params = HashMap::new();
    params.insert("e".to_owned(), Value::String(entity_cid.into()));
    let gql = format!(
        "MATCH (f:Memory)-[:{MENTIONS_EDGE_TYPE}]->(e:Entity {{canonical_id: $e}}) \
         WHERE f.retired_at IS NULL AND e.retired_at IS NULL \
         RETURN f.canonical_id, labels(f), properties(f)"
    );
    let result = layer.execute_query_with_params(&gql, params)?;
    let mut out = Vec::new();
    for row in result.rows() {
        let cid = match row.first() {
            Some(Value::String(s)) => s.to_string(),
            _ => continue,
        };
        let label = match row.get(1) {
            Some(Value::List(labels)) => match labels.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        };
        let mut properties = HashMap::new();
        if let Some(Value::Map(map)) = row.get(2) {
            for (key, value) in map.as_ref() {
                properties.insert(key.to_string(), value.clone());
            }
        }
        out.push((cid, label, properties));
    }
    Ok(out)
}

fn collect_first_string_column(result: &grafeo::QueryResult) -> Vec<String> {
    result
        .rows()
        .iter()
        .filter_map(|row| match row.first() {
            Some(Value::String(s)) => Some(s.to_string()),
            _ => None,
        })
        .collect()
}

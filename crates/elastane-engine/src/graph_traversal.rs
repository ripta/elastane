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

use std::collections::{HashMap, HashSet, VecDeque};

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

// ===========================================================================
// Node-centric structural traversal (human/CI `graph neighbors` / `graph path`)
// ===========================================================================
//
// Unlike the fact→fact pivot above, this walk is type-agnostic: it follows
// every edge out of a node (`MENTIONS` in either direction, `RELATES_TO` in
// either direction) and surfaces the reached nodes themselves — entities *and*
// facts — leaving the code/non-code boundary to operator `entity_type` /
// `relation_type` filters rather than encoding a type policy in the engine.
// Every query keeps the `retired_at IS NULL` filter on both endpoints, so a
// stale edge can never walk into a retired node.

/// A node surfaced by a structural query: its `canonical_id`, primary label
/// (`Entity` / `Memory`), and resolved property set.
#[derive(Debug, Clone)]
pub struct GraphNode {
    pub canonical_id: String,
    pub label: String,
    pub properties: HashMap<String, Value>,
}

/// One edge in a path: the grafeo edge type and, for `RELATES_TO`, the
/// `relation_type` property carried on the edge.
#[derive(Debug, Clone)]
pub struct PathEdge {
    pub edge_type: String,
    pub relation_type: Option<String>,
}

/// A node reached during a `neighbors` walk, tagged with the BFS depth it was
/// first discovered at, the node it was discovered from (`parent`), and a
/// display label for the edge it was reached through (`via`).
#[derive(Debug, Clone)]
pub struct NeighborNode {
    pub node: GraphNode,
    pub depth: usize,
    pub parent: Option<String>,
    pub via: PathEdge,
}

/// A connecting path: `nodes[0]` is the source and `nodes[len-1]` the target;
/// `edges[i]` connects `nodes[i]` to `nodes[i+1]`.
#[derive(Debug, Clone)]
pub struct GraphPath {
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<PathEdge>,
}

/// Which edge direction(s) count toward a node's aggregate. For asymmetric
/// edges `In` and `Out` answer different questions (how many cite this node vs.
/// how many it cites); `Both` sums the two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateDirection {
    In,
    Out,
    Both,
}

/// One ranked row of a `graph aggregate` result: a node and the number of
/// matching edges counted toward it.
#[derive(Debug, Clone)]
pub struct AggregateEntry {
    pub node: GraphNode,
    pub count: u64,
}

/// One step out of a node: the reached node plus the edge that reached it.
struct Adjacent {
    node: GraphNode,
    edge: PathEdge,
}

/// Materializes a single live node as a [`GraphNode`], or `None` when it is
/// absent or retired. The retired filter keeps a merged-loser anchor from
/// seeding a walk or terminating a path.
fn fetch_node(layer: &dyn Layer, canonical_id: &str) -> Result<Option<GraphNode>> {
    let mut params = HashMap::new();
    params.insert("c".to_owned(), Value::String(canonical_id.into()));
    let result = layer.execute_query_with_params(
        "MATCH (n {canonical_id: $c}) WHERE n.retired_at IS NULL RETURN labels(n), properties(n)",
        params,
    )?;
    let Some(row) = result.rows().first() else {
        return Ok(None);
    };
    let label = first_label(row.first());
    let properties = property_map(row.get(1));
    Ok(Some(GraphNode {
        canonical_id: canonical_id.to_owned(),
        label,
        properties,
    }))
}

/// All live nodes adjacent to `canonical_id` (both edge directions), after
/// applying the operator filters. `entity_type` drops `Entity` neighbors of a
/// different type (facts pass through, since the type does not apply to them);
/// `relation_type` drops `RELATES_TO` edges of a different type (`MENTIONS`
/// edges pass through, since they carry no relation type).
fn adjacency(
    layer: &dyn Layer,
    canonical_id: &str,
    entity_type: Option<&str>,
    relation_type: Option<&str>,
) -> Result<Vec<Adjacent>> {
    let mut out = Vec::new();
    // Forward-arrow patterns only (the reverse arrow `<-` is not exercised
    // elsewhere in the codebase); the incoming pattern swaps the endpoints.
    for outgoing in [true, false] {
        let mut params = HashMap::new();
        params.insert("c".to_owned(), Value::String(canonical_id.into()));
        let pattern = if outgoing {
            "(n {canonical_id: $c})-[r]->(t)"
        } else {
            "(t)-[r]->(n {canonical_id: $c})"
        };
        let gql = format!(
            "MATCH {pattern} WHERE n.retired_at IS NULL AND t.retired_at IS NULL \
             RETURN t.canonical_id, labels(t), type(r), r.relation_type, properties(t)"
        );
        let result = layer.execute_query_with_params(&gql, params)?;
        for row in result.rows() {
            let cid = match row.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => continue,
            };
            let label = first_label(row.get(1));
            let edge_type = match row.get(2) {
                Some(Value::String(s)) => s.to_string(),
                _ => continue,
            };
            let edge_relation = match row.get(3) {
                Some(Value::String(s)) => Some(s.to_string()),
                _ => None,
            };
            let properties = property_map(row.get(4));

            if let Some(rt) = relation_type {
                // A relation-type filter constrains the RELATES_TO hop; MENTIONS
                // edges carry no relation type and pass through unaffected.
                if edge_type == RELATES_TO_EDGE_TYPE && edge_relation.as_deref() != Some(rt) {
                    continue;
                }
            }
            if let Some(et) = entity_type {
                // An entity-type filter prunes the entity sub-graph; non-entity
                // (fact) neighbors are not constrained by it.
                if label == "Entity" && property_str(&properties, "entity_type").as_deref() != Some(et) {
                    continue;
                }
            }

            out.push(Adjacent {
                node: GraphNode {
                    canonical_id: cid,
                    label,
                    properties,
                },
                edge: PathEdge {
                    edge_type,
                    relation_type: edge_relation,
                },
            });
        }
    }
    Ok(out)
}

/// Breadth-first walk from `anchor` out to `depth` hops, returning each reached
/// node tagged with its discovery depth, parent, and edge. The anchor itself is
/// never returned; results are capped at `limit` in BFS (parent-before-child)
/// order so an indented tree renders consistently. The caller is responsible
/// for verifying the anchor exists and is live (a missing anchor is a loud
/// error, not an empty walk).
pub fn graph_neighbors(
    layer: &dyn Layer,
    anchor: &str,
    depth: usize,
    entity_type: Option<&str>,
    relation_type: Option<&str>,
    limit: usize,
) -> Result<Vec<NeighborNode>> {
    let mut out = Vec::new();
    if depth == 0 || limit == 0 {
        return Ok(out);
    }
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(anchor.to_owned());
    let mut frontier: VecDeque<(String, usize)> = VecDeque::new();
    frontier.push_back((anchor.to_owned(), 0));

    while let Some((cid, d)) = frontier.pop_front() {
        if d >= depth {
            continue;
        }
        for adj in adjacency(layer, &cid, entity_type, relation_type)? {
            if !visited.insert(adj.node.canonical_id.clone()) {
                continue;
            }
            let next_cid = adj.node.canonical_id.clone();
            out.push(NeighborNode {
                node: adj.node,
                depth: d + 1,
                parent: Some(cid.clone()),
                via: adj.edge,
            });
            if out.len() >= limit {
                return Ok(out);
            }
            frontier.push_back((next_cid, d + 1));
        }
    }
    Ok(out)
}

/// Breadth-first shortest path from `source` to `target`, bounded by
/// `max_depth` hops. Returns `None` when the two live nodes are not connected
/// within the bound (a legitimate answer, not an error). The caller verifies
/// both endpoints exist and are live.
pub fn shortest_path(layer: &dyn Layer, source: &str, target: &str, max_depth: usize) -> Result<Option<GraphPath>> {
    let Some(source_node) = fetch_node(layer, source)? else {
        return Ok(None);
    };
    if source == target {
        return Ok(Some(GraphPath {
            nodes: vec![source_node],
            edges: Vec::new(),
        }));
    }

    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(source.to_owned());
    let mut pred: HashMap<String, (String, GraphNode, PathEdge)> = HashMap::new();
    let mut frontier: VecDeque<(String, usize)> = VecDeque::new();
    frontier.push_back((source.to_owned(), 0));

    while let Some((cid, d)) = frontier.pop_front() {
        if d >= max_depth {
            continue;
        }
        for adj in adjacency(layer, &cid, None, None)? {
            let next = adj.node.canonical_id.clone();
            if !visited.insert(next.clone()) {
                continue;
            }
            pred.insert(next.clone(), (cid.clone(), adj.node, adj.edge));
            if next == target {
                return Ok(Some(reconstruct_path(source, source_node, target, &pred)));
            }
            frontier.push_back((next, d + 1));
        }
    }
    Ok(None)
}

/// Walks the predecessor map from `target` back to `source` and reverses it
/// into a forward `GraphPath`. `source_node` is the already-materialized origin.
fn reconstruct_path(
    source: &str,
    source_node: GraphNode,
    target: &str,
    pred: &HashMap<String, (String, GraphNode, PathEdge)>,
) -> GraphPath {
    let mut rev_nodes: Vec<GraphNode> = Vec::new();
    let mut rev_edges: Vec<PathEdge> = Vec::new();
    let mut cur = target.to_owned();
    while cur != source {
        let (from, node, edge) = pred
            .get(&cur)
            .expect("predecessor recorded for every reached node")
            .clone();
        rev_nodes.push(node);
        rev_edges.push(edge);
        cur = from;
    }

    rev_nodes.push(source_node);
    rev_nodes.reverse();
    rev_edges.reverse();
    GraphPath {
        nodes: rev_nodes,
        edges: rev_edges,
    }
}

/// Scans one layer for the `graph orphans` absence query: returns every live
/// `Entity` node (optionally narrowed to `entity_type`) as a candidate, plus the
/// set of candidate `canonical_id`s that participate — in either edge direction
/// — in an edge matching `missing`. An edge matches when its `relation_type`
/// property equals `missing` (a `RELATES_TO` relation such as `owns`) or its
/// grafeo type equals `missing` (a raw edge type such as `MENTIONS`); the engine
/// stays type-agnostic and encodes no relation policy. The caller subtracts the
/// has-edge set from the candidates to get the orphans, merging across layers
/// first so a node with the edge in any layer is not reported. The
/// `retired_at IS NULL` filter is on for both endpoints at every query, so an
/// edge into a retired node does not count as having the relation.
pub fn orphan_scan(
    layer: &dyn Layer,
    entity_type: Option<&str>,
    missing: &str,
) -> Result<(Vec<GraphNode>, HashSet<String>)> {
    let mut candidates = Vec::new();
    let mut params = HashMap::new();
    let gql = if let Some(et) = entity_type {
        params.insert("et".to_owned(), Value::String(et.into()));
        "MATCH (n:Entity) WHERE n.retired_at IS NULL AND n.entity_type = $et \
         RETURN n.canonical_id, labels(n), properties(n)"
    } else {
        "MATCH (n:Entity) WHERE n.retired_at IS NULL RETURN n.canonical_id, labels(n), properties(n)"
    };
    let result = layer.execute_query_with_params(gql, params)?;
    for row in result.rows() {
        let cid = match row.first() {
            Some(Value::String(s)) => s.to_string(),
            _ => continue,
        };
        candidates.push(GraphNode {
            canonical_id: cid,
            label: first_label(row.get(1)),
            properties: property_map(row.get(2)),
        });
    }

    let mut has_edge: HashSet<String> = HashSet::new();
    for outgoing in [true, false] {
        let pattern = if outgoing {
            "(n:Entity)-[r]->(t)"
        } else {
            "(t)-[r]->(n:Entity)"
        };
        let gql = format!(
            "MATCH {pattern} WHERE n.retired_at IS NULL AND t.retired_at IS NULL \
             RETURN n.canonical_id, type(r), r.relation_type"
        );
        let result = layer.execute_query_with_params(&gql, HashMap::new())?;
        for row in result.rows() {
            let cid = match row.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => continue,
            };
            let edge_type = match row.get(1) {
                Some(Value::String(s)) => s.as_str(),
                _ => continue,
            };
            let edge_relation = match row.get(2) {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            };
            if edge_type == missing || edge_relation == Some(missing) {
                has_edge.insert(cid);
            }
        }
    }

    Ok((candidates, has_edge))
}

/// Scans one layer for the `graph aggregate` counting/ranking query: counts, per
/// subject node, the edges matching `relation` in the requested direction(s),
/// returning each subject's materialized node and its per-layer count keyed by
/// `canonical_id`. The subject node `n` is the one being ranked: `In` counts
/// edges pointing **at** `n` (`(other)-[r]->(n)`, "most depended-upon"), `Out`
/// counts edges leaving `n`, and `Both` runs both orientations into the same
/// accumulator. An edge matches when its `relation_type` property equals
/// `relation` (a `RELATES_TO` relation such as `owns`) or its grafeo type equals
/// `relation` (a raw edge type such as `MENTIONS`); `relation = None` counts
/// every edge. The engine stays type-agnostic — any node label is rankable — and
/// the `entity_type` filter constrains only `Entity`-labeled subjects, leaving
/// non-entity subjects unconstrained. The `retired_at IS NULL` filter is on for
/// both endpoints, so an edge touching a retired node does not count.
pub fn aggregate_scan(
    layer: &dyn Layer,
    relation: Option<&str>,
    direction: AggregateDirection,
    entity_type: Option<&str>,
) -> Result<HashMap<String, (GraphNode, u64)>> {
    let mut counts: HashMap<String, (GraphNode, u64)> = HashMap::new();

    let count_outgoing = matches!(direction, AggregateDirection::Out | AggregateDirection::Both);
    let count_incoming = matches!(direction, AggregateDirection::In | AggregateDirection::Both);
    let orientations = [(true, count_outgoing), (false, count_incoming)];

    for (subject_is_source, enabled) in orientations {
        if !enabled {
            continue;
        }
        // `n` is the subject being ranked; `o` is the other endpoint.
        let pattern = if subject_is_source {
            "(n)-[r]->(o)"
        } else {
            "(o)-[r]->(n)"
        };
        let gql = format!(
            "MATCH {pattern} WHERE n.retired_at IS NULL AND o.retired_at IS NULL \
             RETURN n.canonical_id, labels(n), properties(n), type(r), r.relation_type"
        );
        let result = layer.execute_query_with_params(&gql, HashMap::new())?;
        for row in result.rows() {
            let cid = match row.first() {
                Some(Value::String(s)) => s.to_string(),
                _ => continue,
            };
            let label = first_label(row.get(1));
            let properties = property_map(row.get(2));
            let edge_type = match row.get(3) {
                Some(Value::String(s)) => s.as_str(),
                _ => continue,
            };
            let edge_relation = match row.get(4) {
                Some(Value::String(s)) => Some(s.as_str()),
                _ => None,
            };

            if let Some(rel) = relation
                && edge_type != rel
                && edge_relation != Some(rel)
            {
                continue;
            }
            if let Some(et) = entity_type
                && label == "Entity"
                && property_str(&properties, "entity_type").as_deref() != Some(et)
            {
                continue;
            }

            counts.entry(cid.clone()).and_modify(|(_, c)| *c += 1).or_insert((
                GraphNode {
                    canonical_id: cid,
                    label,
                    properties,
                },
                1,
            ));
        }
    }

    Ok(counts)
}

/// First label from a `labels(n)` result column.
fn first_label(value: Option<&Value>) -> String {
    match value {
        Some(Value::List(labels)) => match labels.first() {
            Some(Value::String(s)) => s.to_string(),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

/// Property map from a `properties(n)` result column.
fn property_map(value: Option<&Value>) -> HashMap<String, Value> {
    let mut props = HashMap::new();
    if let Some(Value::Map(map)) = value {
        for (key, value) in map.as_ref() {
            props.insert(key.to_string(), value.clone());
        }
    }
    props
}

/// Reads a string-valued property out of a materialized property map.
fn property_str(props: &HashMap<String, Value>, key: &str) -> Option<String> {
    match props.get(key) {
        Some(Value::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

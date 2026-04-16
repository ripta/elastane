use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use grafeo::{QueryResult, Value};
use rayon::prelude::*;

use elastane_core::{
    ConflictPolicy, ConflictResolver, ConsensusCandidate, ImportResult, Layer, LayeredEntity,
    LayeredQueryResult, Provenance,
};
use elastane_timeline::{ChangeAction, EntityKind, Timeline};

use crate::error::{Error, Result};

/// Orchestrates cross-layer operations over a set of [`Layer`] instances.
///
/// Layers are stored by their [`LayerId`](elastane_core::LayerId) for O(1)
/// lookup. Priority ordering is not maintained here; it is only checked when
/// validating the direction of a transfer.
pub struct LayerStack {
    layers: HashMap<String, Box<dyn Layer>>,
    conflict_policy: ConflictPolicy,
    timeline: Option<Arc<Timeline>>,
}

/// Direction of a cross-layer transfer.
#[derive(Clone, Copy)]
enum TransferDirection {
    Promote,
    Demote,
}

impl Default for LayerStack {
    fn default() -> Self {
        Self::new()
    }
}

impl LayerStack {
    /// Creates an empty `LayerStack`.
    pub fn new() -> Self {
        Self {
            layers: HashMap::new(),
            conflict_policy: ConflictPolicy::default(),
            timeline: None,
        }
    }

    /// Sets the conflict resolution policy for federated queries.
    pub fn set_conflict_policy(&mut self, policy: ConflictPolicy) {
        self.conflict_policy = policy;
    }

    /// Sets the timeline for recording changelog entries during transfers.
    pub fn set_timeline(&mut self, timeline: Arc<Timeline>) {
        self.timeline = Some(timeline);
    }

    /// Adds a layer to the stack, keyed by its layer ID.
    ///
    /// If a layer with the same ID already exists, it is replaced.
    pub fn add_layer(&mut self, layer: Box<dyn Layer>) {
        let key = layer.id().as_str().to_owned();
        self.layers.insert(key, layer);
    }

    /// Returns a reference to the layer with the given ID, if present.
    pub fn get_layer(&self, id: &str) -> Option<&dyn Layer> {
        self.layers.get(id).map(|b| b.as_ref())
    }

    /// Scans all non-shared layers for a single `canonical_id`.
    ///
    /// The layer identified by `shared_layer_id` is excluded even if it
    /// contains the same node. Returned candidates are ordered by layer
    /// priority (lower value first). Retired and missing nodes are skipped.
    pub fn scan_consensus_candidates(
        &self,
        canonical_id: &str,
        shared_layer_id: &str,
    ) -> Result<Vec<ConsensusCandidate>> {
        if !self.layers.contains_key(shared_layer_id) {
            return Err(Error::LayerNotFound {
                id: shared_layer_id.to_owned(),
            });
        }

        let mut candidates = Vec::new();

        for layer in self.layers_by_priority() {
            if layer.id().as_str() == shared_layer_id {
                continue;
            }

            let Some(_) = layer.node_by_canonical_id(canonical_id)? else {
                continue;
            };
            let subgraph = layer.export_subgraph(canonical_id)?;

            candidates.push(ConsensusCandidate {
                layer: layer.id().clone(),
                priority: layer.priority(),
                canonical_id: subgraph.canonical_id,
                label: subgraph.label,
                properties: subgraph.properties,
            });
        }

        Ok(candidates)
    }

    /// Promotes a node from a higher-priority-number (lower-priority) layer to
    /// a lower-priority-number (higher-priority) layer.
    ///
    /// Uses copy semantics: the source node is not deleted. Returns an
    /// [`ImportResult`] that includes any edges dropped because their targets
    /// did not exist in the destination layer.
    pub fn promote(
        &self,
        canonical_id: &str,
        source_layer_id: &str,
        target_layer_id: &str,
        actor: &str,
    ) -> Result<ImportResult> {
        self.transfer(
            canonical_id,
            source_layer_id,
            target_layer_id,
            actor,
            TransferDirection::Promote,
        )
    }

    /// Demotes a node from a lower-priority-number (higher-priority) layer to
    /// a higher-priority-number (lower-priority) layer.
    ///
    /// Uses copy semantics: the source node is not deleted. Returns an
    /// [`ImportResult`] that includes any edges dropped because their targets
    /// did not exist in the destination layer.
    pub fn demote(
        &self,
        canonical_id: &str,
        source_layer_id: &str,
        target_layer_id: &str,
        actor: &str,
    ) -> Result<ImportResult> {
        self.transfer(
            canonical_id,
            source_layer_id,
            target_layer_id,
            actor,
            TransferDirection::Demote,
        )
    }

    /// Fans out a GQL query to all layers and returns results merged according
    /// to the configured [`ConflictPolicy`].
    ///
    /// Layers are queried sequentially in priority order (highest priority
    /// first). Results are deduplicated by `canonical_id`; the conflict policy
    /// determines which version is kept when the same `canonical_id` appears
    /// in multiple layers. Rows without a `canonical_id` are always included
    /// regardless of policy.
    pub fn query(&self, gql: &str) -> Result<LayeredQueryResult> {
        match &self.conflict_policy {
            ConflictPolicy::HigherPriorityWins => self.query_higher_priority_wins(gql),
            ConflictPolicy::ReturnAll => self.query_return_all(gql),
            ConflictPolicy::MostRecentWins => self.query_most_recent_wins(gql),
            ConflictPolicy::Custom(resolver) => self.query_custom(gql, resolver.clone()),
        }
    }

    /// Fans out a query to all layers in parallel via rayon and returns
    /// per-layer results in priority order (highest priority first).
    fn fan_out(&self, gql: &str) -> Result<Vec<(&dyn Layer, QueryResult)>> {
        let layers = self.layers_by_priority();

        let results: Vec<Result<_>> = layers
            .par_iter()
            .map(|layer| {
                let result = layer.execute_query(gql)?;
                Ok((*layer, result))
            })
            .collect();

        let mut collected = Vec::with_capacity(results.len());
        for r in results {
            collected.push(r?);
        }
        // Restore deterministic priority order after parallel execution.
        collected.sort_by_key(|(layer, _)| layer.priority());
        Ok(collected)
    }

    /// `HigherPriorityWins`: first-seen canonical_id wins (layers are in
    /// priority order).
    fn query_higher_priority_wins(&self, gql: &str) -> Result<LayeredQueryResult> {
        let fan_out = self.fan_out(gql)?;
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut columns: Option<Vec<String>> = None;
        let mut entities: Vec<LayeredEntity> = Vec::new();

        for (layer, result) in fan_out {
            if columns.is_none() && !result.columns.is_empty() {
                columns = Some(result.columns.clone());
            }

            let cols_ref = columns.as_deref().unwrap_or(&[]);

            for row in result.into_rows() {
                match extract_canonical_id(&row, cols_ref) {
                    Some(cid) => {
                        if let std::collections::hash_map::Entry::Vacant(e) = seen.entry(cid) {
                            e.insert(entities.len());
                            entities.push(LayeredEntity {
                                layer: layer.id().clone(),
                                priority: layer.priority(),
                                row,
                            });
                        }
                    }
                    None => {
                        entities.push(LayeredEntity {
                            layer: layer.id().clone(),
                            priority: layer.priority(),
                            row,
                        });
                    }
                }
            }
        }

        Ok(LayeredQueryResult {
            columns: columns.unwrap_or_default(),
            entities,
        })
    }

    /// `ReturnAll`: no deduplication — every entity from every layer is
    /// included.
    fn query_return_all(&self, gql: &str) -> Result<LayeredQueryResult> {
        let fan_out = self.fan_out(gql)?;
        let mut columns: Option<Vec<String>> = None;
        let mut entities: Vec<LayeredEntity> = Vec::new();

        for (layer, result) in fan_out {
            if columns.is_none() && !result.columns.is_empty() {
                columns = Some(result.columns.clone());
            }

            for row in result.into_rows() {
                entities.push(LayeredEntity {
                    layer: layer.id().clone(),
                    priority: layer.priority(),
                    row,
                });
            }
        }

        Ok(LayeredQueryResult {
            columns: columns.unwrap_or_default(),
            entities,
        })
    }

    /// `MostRecentWins`: for each canonical_id, keep the entity with the
    /// largest `updated_at` value. Entities without `updated_at` use
    /// `i64::MIN` as a tiebreaker, so any entity with a timestamp wins.
    /// When timestamps tie, the higher-priority layer wins.
    fn query_most_recent_wins(&self, gql: &str) -> Result<LayeredQueryResult> {
        let (columns, groups, no_cid) = self.collect_grouped(gql)?;

        let mut entities: Vec<LayeredEntity> = Vec::new();
        let cols_ref = columns.as_deref().unwrap_or(&[]);

        for (_cid, candidates) in groups {
            let best = candidates
                .into_iter()
                .max_by(|a, b| {
                    let ts_a = extract_updated_at(&a.row, cols_ref).unwrap_or(i64::MIN);
                    let ts_b = extract_updated_at(&b.row, cols_ref).unwrap_or(i64::MIN);
                    ts_a.cmp(&ts_b).then_with(|| b.priority.cmp(&a.priority))
                })
                .expect("group is non-empty");
            entities.push(best);
        }

        entities.extend(no_cid);

        Ok(LayeredQueryResult {
            columns: columns.unwrap_or_default(),
            entities,
        })
    }

    /// `Custom`: for each canonical_id group, call the user resolver to pick
    /// the winner. Single-entity groups are passed through without calling
    /// the resolver.
    fn query_custom(&self, gql: &str, resolver: ConflictResolver) -> Result<LayeredQueryResult> {
        let (columns, groups, no_cid) = self.collect_grouped(gql)?;

        let mut entities: Vec<LayeredEntity> = Vec::new();

        for (_cid, candidates) in groups {
            if candidates.len() == 1 {
                entities.extend(candidates);
            } else {
                entities.push(resolver(&candidates));
            }
        }

        entities.extend(no_cid);

        Ok(LayeredQueryResult {
            columns: columns.unwrap_or_default(),
            entities,
        })
    }

    /// Fans out a query and groups results by canonical_id. Returns:
    /// - column names
    /// - ordered map of canonical_id -> Vec<LayeredEntity>
    /// - entities without a canonical_id (always included)
    ///
    /// Insertion order is preserved via `IndexMap`-style Vec of keys.
    #[allow(clippy::type_complexity)]
    fn collect_grouped(
        &self,
        gql: &str,
    ) -> Result<(
        Option<Vec<String>>,
        Vec<(String, Vec<LayeredEntity>)>,
        Vec<LayeredEntity>,
    )> {
        let fan_out = self.fan_out(gql)?;
        let mut columns: Option<Vec<String>> = None;
        let mut group_order: Vec<String> = Vec::new();
        let mut groups: HashMap<String, Vec<LayeredEntity>> = HashMap::new();
        let mut no_cid: Vec<LayeredEntity> = Vec::new();

        for (layer, result) in fan_out {
            if columns.is_none() && !result.columns.is_empty() {
                columns = Some(result.columns.clone());
            }

            let cols_ref = columns.as_deref().unwrap_or(&[]);

            for row in result.into_rows() {
                let entity = LayeredEntity {
                    layer: layer.id().clone(),
                    priority: layer.priority(),
                    row,
                };

                match extract_canonical_id(&entity.row, cols_ref) {
                    Some(cid) => {
                        if !groups.contains_key(&cid) {
                            group_order.push(cid.clone());
                        }
                        groups.entry(cid).or_default().push(entity);
                    }
                    None => {
                        no_cid.push(entity);
                    }
                }
            }
        }

        let ordered: Vec<(String, Vec<LayeredEntity>)> = group_order
            .into_iter()
            .map(|cid| {
                let entities = groups.remove(&cid).unwrap();
                (cid, entities)
            })
            .collect();

        Ok((columns, ordered, no_cid))
    }

    /// Returns references to all layers sorted by priority (ascending value =
    /// highest priority first).
    fn layers_by_priority(&self) -> Vec<&dyn Layer> {
        let mut layers: Vec<&dyn Layer> = self.layers.values().map(|b| b.as_ref()).collect();
        layers.sort_by_key(|l| l.priority());
        layers
    }

    fn transfer(
        &self,
        canonical_id: &str,
        source_layer_id: &str,
        target_layer_id: &str,
        actor: &str,
        direction: TransferDirection,
    ) -> Result<ImportResult> {
        let source = self
            .layers
            .get(source_layer_id)
            .ok_or_else(|| Error::LayerNotFound {
                id: source_layer_id.to_owned(),
            })?;
        let target = self
            .layers
            .get(target_layer_id)
            .ok_or_else(|| Error::LayerNotFound {
                id: target_layer_id.to_owned(),
            })?;

        let src_pri = source.priority().value();
        let tgt_pri = target.priority().value();

        match direction {
            TransferDirection::Promote => {
                if src_pri <= tgt_pri {
                    return Err(Error::InvalidTransferDirection {
                        reason: format!(
                            "promote requires source priority ({src_pri}) > target priority ({tgt_pri})"
                        ),
                    });
                }
            }
            TransferDirection::Demote => {
                if src_pri >= tgt_pri {
                    return Err(Error::InvalidTransferDirection {
                        reason: format!(
                            "demote requires source priority ({src_pri}) < target priority ({tgt_pri})"
                        ),
                    });
                }
            }
        }

        let subgraph = source.export_subgraph(canonical_id).map_err(|e| match e {
            elastane_core::Error::InvalidCanonicalId(_) => Error::NodeNotFound {
                canonical_id: canonical_id.to_owned(),
                layer_id: source_layer_id.to_owned(),
            },
            other => Error::Core(other),
        })?;

        let now_millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX epoch")
            .as_millis() as i64;

        let mut provenance = Provenance::new(source.id().clone(), actor, now_millis);
        provenance.transferred_at = Some(now_millis);

        match direction {
            TransferDirection::Promote => {
                provenance.promoted_from = Some(source.id().clone());
                provenance.promoted_by = Some(actor.to_owned());
            }
            TransferDirection::Demote => {
                provenance.demoted_from = Some(source.id().clone());
                provenance.demoted_by = Some(actor.to_owned());
            }
        }

        let result = target.import_subgraph(&subgraph, &provenance)?;

        if let Some(ref timeline) = self.timeline {
            let before = serde_json::to_value(&subgraph.properties).ok();
            let after = target
                .export_subgraph(canonical_id)
                .ok()
                .and_then(|sg| serde_json::to_value(&sg.properties).ok());

            let action = match direction {
                TransferDirection::Promote => ChangeAction::Promote {
                    from: source.id().clone(),
                    to: target.id().clone(),
                },
                TransferDirection::Demote => ChangeAction::Demote {
                    from: source.id().clone(),
                    to: target.id().clone(),
                },
            };

            if let Err(e) = timeline.record(
                actor,
                target.id(),
                action,
                EntityKind::Node,
                canonical_id,
                before,
                after,
            ) {
                eprintln!("warning: failed to record changelog entry: {e}");
            }
        }

        Ok(result)
    }
}

/// Attempts to extract an `updated_at` timestamp from a query result row.
///
/// Uses the same two-strategy lookup as [`extract_canonical_id`]: first by
/// column name, then by probing `Value::Map` entries. Returns the value as
/// `i64` (milliseconds since epoch).
fn extract_updated_at(row: &[Value], columns: &[String]) -> Option<i64> {
    // Strategy 1: column name match.
    for (i, col) in columns.iter().enumerate() {
        if col == "updated_at" || col.ends_with(".updated_at") {
            if let Some(Value::Int64(ts)) = row.get(i) {
                return Some(*ts);
            }
        }
    }

    // Strategy 2: look inside Value::Map entries.
    for val in row {
        if let Some(map) = val.as_map() {
            for (key, value) in map {
                if key.to_string() == "updated_at" {
                    if let Value::Int64(ts) = value {
                        return Some(*ts);
                    }
                }
            }
        }
    }

    None
}

/// Attempts to extract a `canonical_id` from a query result row.
///
/// Tries two strategies:
/// 1. Looks for a column named `"canonical_id"` or ending in `".canonical_id"`
///    and reads the string value at that column index.
/// 2. Looks for a [`Value::Map`] in the row that contains a `"canonical_id"` key.
///
/// Returns `None` if no canonical_id is found (the row will not be deduplicated).
fn extract_canonical_id(row: &[Value], columns: &[String]) -> Option<String> {
    // Strategy 1: column name match.
    for (i, col) in columns.iter().enumerate() {
        if col == "canonical_id" || col.ends_with(".canonical_id") {
            if let Some(Value::String(s)) = row.get(i) {
                return Some(s.to_string());
            }
        }
    }

    // Strategy 2: look inside Value::Map entries.
    for val in row {
        if let Some(map) = val.as_map() {
            for (key, value) in map {
                if key.to_string() == "canonical_id" {
                    if let Value::String(s) = value {
                        return Some(s.to_string());
                    }
                }
            }
        }
    }

    None
}

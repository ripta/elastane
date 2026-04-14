use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use grafeo::Value;

use elastane_core::{
    ConflictPolicy, ImportResult, Layer, LayeredEntity, LayeredQueryResult, Provenance,
};

use crate::error::{Error, Result};

/// Orchestrates cross-layer operations over a set of [`Layer`] instances.
///
/// Layers are stored by their [`LayerId`](elastane_core::LayerId) for O(1)
/// lookup. Priority ordering is not maintained here; it is only checked when
/// validating the direction of a transfer.
pub struct LayerStack {
    layers: HashMap<String, Box<dyn Layer>>,
    conflict_policy: ConflictPolicy,
}

/// Direction of a cross-layer transfer.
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
        }
    }

    /// Sets the conflict resolution policy for federated queries.
    pub fn set_conflict_policy(&mut self, policy: ConflictPolicy) {
        self.conflict_policy = policy;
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

    /// Fans out a GQL query to all layers and returns deduplicated results.
    ///
    /// Layers are queried sequentially in priority order (highest priority
    /// first). Results are deduplicated by `canonical_id` using the
    /// `HigherPriorityWins` policy: when the same `canonical_id` appears in
    /// multiple layers, only the version from the highest-priority layer is
    /// returned. Rows without a `canonical_id` are always included.
    pub fn query(&self, gql: &str) -> Result<LayeredQueryResult> {
        let layers = self.layers_by_priority();
        let mut seen: HashMap<String, usize> = HashMap::new();
        let mut columns: Option<Vec<String>> = None;
        let mut entities: Vec<LayeredEntity> = Vec::new();

        for layer in layers {
            let result = layer.execute_query(gql)?;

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
        let source = self.layers.get(source_layer_id).ok_or_else(|| {
            Error::LayerNotFound {
                id: source_layer_id.to_owned(),
            }
        })?;
        let target = self.layers.get(target_layer_id).ok_or_else(|| {
            Error::LayerNotFound {
                id: target_layer_id.to_owned(),
            }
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

        let subgraph = source.export_subgraph(canonical_id).map_err(|e| {
            match e {
                elastane_core::Error::InvalidCanonicalId(_) => Error::NodeNotFound {
                    canonical_id: canonical_id.to_owned(),
                    layer_id: source_layer_id.to_owned(),
                },
                other => Error::Core(other),
            }
        })?;

        let now_millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX epoch")
            .as_millis() as i64;

        let mut provenance = Provenance::new(
            source.id().clone(),
            actor,
            now_millis,
        );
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
        Ok(result)
    }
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

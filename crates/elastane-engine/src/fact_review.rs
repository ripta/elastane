//! Operator-facing report over the `POSSIBLE_DUPLICATE` review-band edges the fact
//! verification tier persists for ambiguous candidate pairs.
//!
//! Facts carry a `body`, not the `name` the entity duplicate listing renders, so
//! this is the fact-flavored read of the same `POSSIBLE_DUPLICATE` edges. It is
//! read-only: it surfaces the pairs a human should look at, oriented in the
//! canonical high->low `canonical_id` direction the writer uses.

use std::collections::HashMap;

use grafeo::Value;
use serde::Serialize;

use crate::entity_fuzzy::{EDGE_PROP_DETECTED_AT, EDGE_PROP_DETECTION_METHOD, EDGE_PROP_SCORE};
use crate::{Error, LayerStack, Result};

/// One `POSSIBLE_DUPLICATE` fact pair awaiting review, oriented high->low.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FactDuplicatePair {
    pub high_canonical_id: String,
    pub low_canonical_id: String,
    pub high_body: String,
    pub low_body: String,
    pub score: f64,
    pub method: String,
    pub detected_at: i64,
}

/// Returns the open `POSSIBLE_DUPLICATE` fact pairs in `layer_id`, sorted by
/// `(high, low)` for reproducible output.
///
/// A direct-DB read, so it applies the `retired_at` filter to both endpoints
/// itself: a pair with a merged/retired endpoint is no longer reviewable and is
/// omitted.
pub fn list_fact_duplicates(stack: &LayerStack, layer_id: &str) -> Result<Vec<FactDuplicatePair>> {
    let layer = stack.get_layer(layer_id).ok_or_else(|| Error::LayerNotFound {
        id: layer_id.to_owned(),
    })?;

    let result = layer.execute_query_with_params(
        "MATCH (h:Memory)-[r:POSSIBLE_DUPLICATE]->(l:Memory) \
         WHERE h.retired_at IS NULL AND l.retired_at IS NULL \
         RETURN h.canonical_id, l.canonical_id, h.body, l.body, properties(r)",
        HashMap::new(),
    )?;

    let mut pairs: Vec<FactDuplicatePair> = result
        .rows()
        .iter()
        .filter_map(|row| {
            let high = string_at(row, 0)?;
            let low = string_at(row, 1)?;
            let high_body = string_at(row, 2).unwrap_or_default();
            let low_body = string_at(row, 3).unwrap_or_default();
            let (score, method, detected_at) = edge_props(row.get(4));
            Some(FactDuplicatePair {
                high_canonical_id: high,
                low_canonical_id: low,
                high_body,
                low_body,
                score,
                method,
                detected_at,
            })
        })
        .collect();
    pairs.sort_by(|a, b| {
        a.high_canonical_id
            .cmp(&b.high_canonical_id)
            .then_with(|| a.low_canonical_id.cmp(&b.low_canonical_id))
    });
    Ok(pairs)
}

fn string_at(row: &[Value], idx: usize) -> Option<String> {
    match row.get(idx) {
        Some(Value::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

/// Reads `(score, method, detected_at)` from a `properties(r)` map, defaulting each
/// field if absent so a malformed edge still lists.
fn edge_props(value: Option<&Value>) -> (f64, String, i64) {
    let Some(Value::Map(map)) = value else {
        return (0.0, String::new(), 0);
    };
    let mut score = 0.0;
    let mut method = String::new();
    let mut detected_at = 0;
    for (k, v) in map.as_ref().iter() {
        match (k.to_string().as_str(), v) {
            (EDGE_PROP_SCORE, Value::Float64(f)) => score = *f,
            (EDGE_PROP_DETECTION_METHOD, Value::String(s)) => method = s.to_string(),
            (EDGE_PROP_DETECTED_AT, Value::Int64(n)) => detected_at = *n,
            _ => {}
        }
    }
    (score, method, detected_at)
}

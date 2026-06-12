//! Derived reinforcement count and provenance for a resolved fact.
//!
//! When the semantic dedup sweep merges co-referent facts, the survivor points at
//! each merged-in loser through `(survivor)-[:MERGED_FROM]->(loser)`. That chain
//! is the record of "this claim, asserted N times across these sources" — the
//! reinforcement signal random-v4 duplication threw away.
//!
//! The count and per-member provenance are **purely derived on demand** by walking
//! the chain: nothing is stored on the survivor, so there are zero update sites and
//! no snapshot to go stale across promotion. The chain is walked bypassing the
//! `retired_at` filter (the losers are soft-marked retired), and each member's own
//! stored metadata — including the `PRODUCED_BY` run M4 deliberately leaves on the
//! retired node — is read back to reconstruct where each independent assertion came
//! from.

use std::collections::HashMap;

use grafeo::Value;
use serde::Serialize;

use elastane_core::Layer;

use crate::fact_merge::merged_from_chain;
use crate::{Error, LayerStack, Result};

/// One member of a fact's `MERGED_FROM` chain: an independent assertion of the
/// same claim, with the provenance recorded when it was first written.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FactProvenanceMember {
    pub canonical_id: String,
    pub body: String,
    pub created_at: Option<i64>,
    pub extraction_group: Option<String>,
    pub source: Option<String>,
    pub produced_by_run: Option<String>,
}

/// The reinforcement signal derived from a fact's `MERGED_FROM` chain: how many
/// times the claim was independently asserted, plus each assertion's provenance.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FactReinforcement {
    pub canonical_id: String,
    pub count: u64,
    pub members: Vec<FactProvenanceMember>,
}

/// Derives the reinforcement count and provenance for the live fact `canonical_id`
/// in `layer_id` by walking its `MERGED_FROM` chain.
///
/// `count` is the chain size including the queried node, so a never-merged fact
/// has count 1 (asserted once). `members` carries each chain member's stored
/// metadata, sorted by `(created_at, canonical_id)` for reproducible output.
///
/// Returns a loud error when the layer is unknown or the node is missing or
/// retired, rather than reporting an empty count for an unresolvable id.
pub fn fact_reinforcement(stack: &LayerStack, layer_id: &str, canonical_id: &str) -> Result<FactReinforcement> {
    let layer = stack.get_layer(layer_id).ok_or_else(|| Error::LayerNotFound {
        id: layer_id.to_owned(),
    })?;

    // `node_by_canonical_id` excludes retired nodes, so a merged-loser id surfaces
    // as "not found" — reinforcement is read off the live survivor, not a loser.
    if layer.node_by_canonical_id(canonical_id)?.is_none() {
        return Err(Error::NodeNotFound {
            canonical_id: canonical_id.to_owned(),
            layer_id: layer_id.to_owned(),
        });
    }

    let chain = merged_from_chain(layer, canonical_id)?;
    let count = chain.len() as u64;

    let mut members: Vec<FactProvenanceMember> = chain
        .iter()
        .map(|cid| read_member(layer, cid))
        .collect::<Result<Vec<_>>>()?;
    members.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.canonical_id.cmp(&b.canonical_id))
    });

    Ok(FactReinforcement {
        canonical_id: canonical_id.to_owned(),
        count,
        members,
    })
}

/// Reads one chain member's stored provenance, bypassing the retired filter so a
/// merged-loser's metadata is still readable.
fn read_member(layer: &dyn Layer, cid: &str) -> Result<FactProvenanceMember> {
    let result = layer.execute_query_with_params(
        "MATCH (n {canonical_id: $cid}) RETURN n.body, n.created_at, n.extraction_group, n.source",
        cid_params(cid),
    )?;
    let row = result.rows().first();
    let body = row.and_then(|r| string_at(r, 0)).unwrap_or_default();
    let created_at = row.and_then(|r| int_at(r, 1));
    let extraction_group = row.and_then(|r| string_at(r, 2));
    let source = row.and_then(|r| string_at(r, 3));

    Ok(FactProvenanceMember {
        canonical_id: cid.to_owned(),
        body,
        created_at,
        extraction_group,
        source,
        produced_by_run: produced_by_run(layer, cid)?,
    })
}

/// Reads the `PRODUCED_BY`-linked run id, if any. Extraction-path facts carry no
/// such edge, so absence is normal and yields `None`.
fn produced_by_run(layer: &dyn Layer, cid: &str) -> Result<Option<String>> {
    let result = layer.execute_query_with_params(
        "MATCH (n {canonical_id: $cid})-[:PRODUCED_BY]->(r) RETURN r.canonical_id",
        cid_params(cid),
    )?;
    Ok(result.rows().first().and_then(|r| string_at(r, 0)))
}

fn cid_params(cid: &str) -> HashMap<String, Value> {
    let mut params = HashMap::with_capacity(1);
    params.insert("cid".to_owned(), Value::String(cid.into()));
    params
}

fn string_at(row: &[Value], idx: usize) -> Option<String> {
    match row.get(idx) {
        Some(Value::String(s)) => Some(s.to_string()),
        _ => None,
    }
}

fn int_at(row: &[Value], idx: usize) -> Option<i64> {
    match row.get(idx) {
        Some(Value::Int64(n)) => Some(*n),
        _ => None,
    }
}

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use grafeo::Value;

use elastane_core::{LayerId, LayerRegistry, Provenance, Subgraph};

use crate::{DatabaseManager, Error, Result};

/// Conflict strategy for one-way layer sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncConflictStrategy {
    /// Source replaces any active target version.
    SourceWins,
    /// Existing target versions are preserved.
    TargetWins,
    /// Version with the newest timestamp wins; ties keep the target.
    NewestWins,
}

/// Options for a full one-shot local layer sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOptions {
    pub source_db_dir: PathBuf,
    pub source_layer: LayerId,
    pub target_db_dir: PathBuf,
    pub target_layer: LayerId,
    pub conflict: SyncConflictStrategy,
}

/// Summary of a completed sync operation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncReport {
    pub scanned: usize,
    pub imported: usize,
    pub skipped: usize,
    pub overwritten: usize,
    pub edges_imported: usize,
    pub dropped_edges: Vec<(String, String)>,
}

struct SyncCandidate {
    subgraph: Subgraph,
    overwrite_target: bool,
}

/// Performs a full one-shot sync from one local database layer to another.
pub fn sync_local_layers(options: &SyncOptions) -> Result<SyncReport> {
    validate_distinct_databases(&options.source_db_dir, &options.target_db_dir)?;

    let source_hierarchy = load_locked_hierarchy(&options.source_db_dir)?;
    let target_hierarchy = load_locked_hierarchy(&options.target_db_dir)?;

    let source_manager = DatabaseManager::open_with_registry(&options.source_db_dir, source_hierarchy)?;
    let target_manager = DatabaseManager::open_with_registry(&options.target_db_dir, target_hierarchy)?;

    let source_stack = source_manager.build_layer_stack()?;
    let target_stack = target_manager.build_layer_stack()?;

    let source = source_stack
        .get_layer(options.source_layer.as_str())
        .ok_or_else(|| Error::LayerNotFound {
            id: options.source_layer.as_str().to_owned(),
        })?;
    let target = target_stack
        .get_layer(options.target_layer.as_str())
        .ok_or_else(|| Error::LayerNotFound {
            id: options.target_layer.as_str().to_owned(),
        })?;

    let mut report = SyncReport::default();
    let mut candidates = Vec::new();

    for canonical_id in source.list_canonical_ids()? {
        report.scanned += 1;
        let source_subgraph = source.export_subgraph(&canonical_id)?;
        let target_subgraph = match target.node_by_canonical_id(&canonical_id)? {
            Some(_) => Some(target.export_subgraph(&canonical_id)?),
            None => None,
        };

        match sync_decision(&source_subgraph, target_subgraph.as_ref(), options.conflict) {
            SyncDecision::Import { overwrite_target } => {
                candidates.push(SyncCandidate {
                    subgraph: source_subgraph,
                    overwrite_target,
                });
            }
            SyncDecision::Skip => {
                report.skipped += 1;
            }
        }
    }

    let now_millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX epoch")
        .as_millis() as i64;

    let mut provenance = Provenance::new(source.id().clone(), "elastane-sync", now_millis);
    provenance.transferred_at = Some(now_millis);

    // First pass imports nodes only, so edges can resolve even when they point
    // to nodes that appear later in the source layer scan.
    for candidate in &candidates {
        if candidate.overwrite_target {
            target.remove_node(&candidate.subgraph.canonical_id)?;
            report.overwritten += 1;
        }

        let mut node_only = candidate.subgraph.clone();
        node_only.edges.clear();
        target.import_subgraph(&node_only, &provenance)?;
        report.imported += 1;
    }

    // Second pass imports edges after all selected target nodes exist.
    for candidate in &candidates {
        for edge in &candidate.subgraph.edges {
            if target.node_by_canonical_id(&edge.target_canonical_id)?.is_some() {
                target.insert_edge(
                    &candidate.subgraph.canonical_id,
                    &edge.target_canonical_id,
                    &edge.edge_type,
                    edge.properties.clone(),
                )?;
                report.edges_imported += 1;
            } else {
                report
                    .dropped_edges
                    .push((edge.target_canonical_id.clone(), edge.edge_type.clone()));
            }
        }
    }

    Ok(report)
}

enum SyncDecision {
    Import { overwrite_target: bool },
    Skip,
}

fn sync_decision(
    source: &Subgraph,
    target: Option<&Subgraph>,
    conflict: SyncConflictStrategy,
) -> SyncDecision {
    let Some(target) = target else {
        return SyncDecision::Import {
            overwrite_target: false,
        };
    };

    match conflict {
        SyncConflictStrategy::SourceWins => SyncDecision::Import {
            overwrite_target: true,
        },
        SyncConflictStrategy::TargetWins => SyncDecision::Skip,
        SyncConflictStrategy::NewestWins => match compare_timestamps(source, target) {
            Ordering::Greater => SyncDecision::Import {
                overwrite_target: true,
            },
            Ordering::Less | Ordering::Equal => SyncDecision::Skip,
        },
    }
}

fn compare_timestamps(source: &Subgraph, target: &Subgraph) -> Ordering {
    extract_sync_timestamp(source).cmp(&extract_sync_timestamp(target))
}

fn extract_sync_timestamp(subgraph: &Subgraph) -> i64 {
    for key in ["updated_at", "created_at", "_provenance_created_at"] {
        if let Some(ts) = value_as_i64(subgraph.properties.get(key)) {
            return ts;
        }
    }
    i64::MIN
}

fn value_as_i64(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Int64(n)) => Some(*n),
        _ => None,
    }
}

fn load_locked_hierarchy(db_dir: &Path) -> Result<elastane_core::TierHierarchy> {
    let registry = LayerRegistry::open(&db_dir.join("_registry.db"))?;
    let (hierarchy, _) = registry
        .load_hierarchy()?
        .ok_or_else(|| Error::UninitializedDatabase {
            path: db_dir.display().to_string(),
        })?;
    Ok(hierarchy)
}

fn validate_distinct_databases(source_db_dir: &Path, target_db_dir: &Path) -> Result<()> {
    let source = source_db_dir.canonicalize().map_err(|e| Error::DirectoryCreationFailed {
        path: source_db_dir.display().to_string(),
        reason: e.to_string(),
    })?;
    let target = target_db_dir.canonicalize().map_err(|e| Error::DirectoryCreationFailed {
        path: target_db_dir.display().to_string(),
        reason: e.to_string(),
    })?;

    if source == target {
        return Err(Error::InvalidSyncEndpoints {
            reason: "source and target database directories must be different".to_string(),
        });
    }

    Ok(())
}

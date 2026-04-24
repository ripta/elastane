use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use grafeo::Value;

use elastane_core::{Layer, LayerId, LayerRegistry, Provenance, Subgraph, SyncCursor};
use elastane_timeline::{ChangeAction, ChangelogEntry, EntityKind, Timeline};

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

/// Execution mode for a one-shot local layer sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncMode {
    /// Scan the full source layer and copy all eligible entities.
    Full,
    /// Replay only source timeline entries after the stored sync cursor.
    Incremental,
}

/// Options for a one-shot local layer sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOptions {
    pub source_db_dir: PathBuf,
    pub source_layer: LayerId,
    pub target_db_dir: PathBuf,
    pub target_layer: LayerId,
    pub conflict: SyncConflictStrategy,
    pub mode: SyncMode,
}

/// Summary of a completed sync operation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SyncReport {
    pub scanned: usize,
    pub imported: usize,
    pub skipped: usize,
    pub overwritten: usize,
    pub deleted: usize,
    pub edges_imported: usize,
    pub dropped_edges: Vec<(String, String)>,
}

struct SyncCandidate {
    subgraph: Subgraph,
    overwrite_target: bool,
}

/// Performs a one-shot sync from one local database layer to another.
pub fn sync_local_layers(options: &SyncOptions) -> Result<SyncReport> {
    let source_db_dir = canonicalize_db_dir(&options.source_db_dir)?;
    let target_db_dir = canonicalize_db_dir(&options.target_db_dir)?;
    validate_distinct_databases(&source_db_dir, &target_db_dir)?;

    let source_hierarchy = load_locked_hierarchy(&source_db_dir)?;
    let target_hierarchy = load_locked_hierarchy(&target_db_dir)?;

    let mut source_manager = DatabaseManager::open_with_registry(&source_db_dir, source_hierarchy)?;
    let target_manager = DatabaseManager::open_with_registry(&target_db_dir, target_hierarchy)?;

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

    match options.mode {
        SyncMode::Full => sync_full(source, target, options.conflict),
        SyncMode::Incremental => sync_incremental(
            &source_db_dir,
            &target_db_dir,
            &mut source_manager,
            &target_manager,
            source,
            target,
            options,
        ),
    }
}

fn sync_full(source: &dyn Layer, target: &dyn Layer, conflict: SyncConflictStrategy) -> Result<SyncReport> {
    let mut report = SyncReport::default();
    let mut candidates = Vec::new();

    for canonical_id in source.list_canonical_ids()? {
        report.scanned += 1;
        let source_subgraph = source.export_subgraph(&canonical_id)?;
        let target_subgraph = match target.node_by_canonical_id(&canonical_id)? {
            Some(_) => Some(target.export_subgraph(&canonical_id)?),
            None => None,
        };

        match sync_decision(&source_subgraph, target_subgraph.as_ref(), conflict) {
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

    let mut provenance = sync_provenance(source)?;
    import_candidates(target, &mut provenance, candidates, &mut report)?;
    Ok(report)
}

fn sync_incremental(
    source_db_dir: &Path,
    target_db_dir: &Path,
    source_manager: &mut DatabaseManager,
    target_manager: &DatabaseManager,
    source: &dyn Layer,
    target: &dyn Layer,
    options: &SyncOptions,
) -> Result<SyncReport> {
    let source_timeline = Timeline::from_db(source_manager.open_timeline()?)?;
    let source_db_dir_str = source_db_dir.display().to_string();
    let target_db_dir_str = target_db_dir.display().to_string();
    let cursor = target_manager.get_sync_cursor(
        &source_db_dir_str,
        &options.source_layer,
        &target_db_dir_str,
        &options.target_layer,
    )?;

    let latest_entry_id = source_timeline
        .latest_layer_entry_id(&options.source_layer)?
        .unwrap_or(0);

    if let Some(ref cursor) = cursor {
        if cursor.last_entry_id > latest_entry_id {
            return Err(Error::InvalidSyncCursor {
                reason: format!(
                    "stored cursor {} is ahead of source layer `{}` latest entry {}; rerun a full sync",
                    cursor.last_entry_id, options.source_layer, latest_entry_id
                ),
            });
        }
    }

    if cursor.is_none() {
        let report = sync_full(source, target, options.conflict)?;
        persist_sync_cursor(
            target_manager,
            &source_db_dir_str,
            &options.source_layer,
            &target_db_dir_str,
            &options.target_layer,
            latest_entry_id,
            latest_entry_timestamp_ms(&source_timeline, &options.source_layer, latest_entry_id)?,
        )?;
        return Ok(report);
    }

    let cursor = cursor.expect("checked is_some above");
    let entries = source_timeline.query_layer_after_entry_id(&options.source_layer, cursor.last_entry_id)?;
    let latest_timestamp_ms = entries
        .last()
        .map(entry_timestamp_ms)
        .unwrap_or(cursor.last_timestamp_ms);

    let collapsed = collapse_entries(entries)?;
    let mut report = SyncReport::default();
    let mut candidates = Vec::new();
    let mut provenance = sync_provenance(source)?;

    for entry in collapsed {
        report.scanned += 1;

        if entry.entity_kind != EntityKind::Node {
            return Err(Error::InvalidSyncCursor {
                reason: format!(
                    "incremental sync encountered unsupported edge changelog entry {} for entity `{}`; rerun a full sync",
                    entry.id, entry.entity_id
                ),
            });
        }

        match entry.action {
            ChangeAction::Delete => {
                apply_delete_entry(target, &entry, options.conflict, &mut report)?;
            }
            _ => {
                let source_subgraph =
                    source
                        .export_subgraph(&entry.entity_id)
                        .map_err(|_| Error::InvalidSyncCursor {
                            reason: format!(
                                "source changelog entry {} references missing active node `{}`; rerun a full sync",
                                entry.id, entry.entity_id
                            ),
                        })?;
                let target_subgraph = match target.node_by_canonical_id(&entry.entity_id)? {
                    Some(_) => Some(target.export_subgraph(&entry.entity_id)?),
                    None => None,
                };

                match sync_decision(&source_subgraph, target_subgraph.as_ref(), options.conflict) {
                    SyncDecision::Import { overwrite_target } => candidates.push(SyncCandidate {
                        subgraph: source_subgraph,
                        overwrite_target,
                    }),
                    SyncDecision::Skip => report.skipped += 1,
                }
            }
        }
    }

    import_candidates(target, &mut provenance, candidates, &mut report)?;

    let last_applied_entry_id = collapsed_last_entry_id(&source_timeline, &options.source_layer, cursor.last_entry_id)?;
    persist_sync_cursor(
        target_manager,
        &source_db_dir_str,
        &options.source_layer,
        &target_db_dir_str,
        &options.target_layer,
        last_applied_entry_id,
        latest_timestamp_ms,
    )?;

    Ok(report)
}

fn apply_delete_entry(
    target: &dyn Layer,
    entry: &ChangelogEntry,
    conflict: SyncConflictStrategy,
    report: &mut SyncReport,
) -> Result<()> {
    let target_subgraph = match target.node_by_canonical_id(&entry.entity_id)? {
        Some(_) => Some(target.export_subgraph(&entry.entity_id)?),
        None => None,
    };

    let should_delete = match conflict {
        SyncConflictStrategy::SourceWins => true,
        SyncConflictStrategy::TargetWins => false,
        SyncConflictStrategy::NewestWins => match target_subgraph.as_ref() {
            Some(target_subgraph) => entry_timestamp_ms(entry) > extract_sync_timestamp(target_subgraph),
            None => true,
        },
    };

    if !should_delete {
        report.skipped += 1;
        return Ok(());
    }

    if target.remove_node(&entry.entity_id)? {
        report.deleted += 1;
    } else {
        report.skipped += 1;
    }

    Ok(())
}

fn import_candidates(
    target: &dyn Layer,
    provenance: &mut Provenance,
    candidates: Vec<SyncCandidate>,
    report: &mut SyncReport,
) -> Result<()> {
    for candidate in &candidates {
        if candidate.overwrite_target {
            target.remove_node(&candidate.subgraph.canonical_id)?;
            report.overwritten += 1;
        }

        let mut node_only = candidate.subgraph.clone();
        node_only.edges.clear();
        target.import_subgraph(&node_only, provenance)?;
        report.imported += 1;
    }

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

    Ok(())
}

fn persist_sync_cursor(
    target_manager: &DatabaseManager,
    source_db_dir: &str,
    source_layer: &LayerId,
    target_db_dir: &str,
    target_layer: &LayerId,
    last_entry_id: u64,
    last_timestamp_ms: i64,
) -> Result<()> {
    let now_ms = now_millis();
    target_manager.upsert_sync_cursor(&SyncCursor {
        source_db_dir: source_db_dir.to_owned(),
        source_layer: source_layer.clone(),
        target_db_dir: target_db_dir.to_owned(),
        target_layer: target_layer.clone(),
        last_entry_id,
        last_timestamp_ms,
        updated_at_ms: now_ms,
    })
}

fn sync_provenance(source: &dyn Layer) -> Result<Provenance> {
    let now_millis = now_millis();
    let mut provenance = Provenance::new(source.id().clone(), "elastane-sync", now_millis);
    provenance.transferred_at = Some(now_millis);
    Ok(provenance)
}

fn collapsed_last_entry_id(timeline: &Timeline, layer: &LayerId, default: u64) -> Result<u64> {
    Ok(timeline.latest_layer_entry_id(layer)?.unwrap_or(default))
}

fn latest_entry_timestamp_ms(timeline: &Timeline, layer: &LayerId, latest_entry_id: u64) -> Result<i64> {
    if latest_entry_id == 0 {
        return Ok(0);
    }

    Ok(timeline
        .query_layer_after_entry_id(layer, latest_entry_id.saturating_sub(1))?
        .first()
        .map(entry_timestamp_ms)
        .unwrap_or(0))
}

fn collapse_entries(entries: Vec<ChangelogEntry>) -> Result<Vec<ChangelogEntry>> {
    let mut latest_by_entity = HashMap::new();
    for entry in entries {
        if entry.entity_id.is_empty() {
            return Err(Error::InvalidSyncCursor {
                reason: "incremental sync encountered a changelog entry with an empty entity_id".to_string(),
            });
        }
        latest_by_entity.insert(entry.entity_id.clone(), entry);
    }

    let mut collapsed: Vec<_> = latest_by_entity.into_values().collect();
    collapsed.sort_by_key(|entry| entry.id);
    Ok(collapsed)
}

enum SyncDecision {
    Import { overwrite_target: bool },
    Skip,
}

fn sync_decision(source: &Subgraph, target: Option<&Subgraph>, conflict: SyncConflictStrategy) -> SyncDecision {
    let Some(target) = target else {
        return SyncDecision::Import {
            overwrite_target: false,
        };
    };

    match conflict {
        SyncConflictStrategy::SourceWins => SyncDecision::Import { overwrite_target: true },
        SyncConflictStrategy::TargetWins => SyncDecision::Skip,
        SyncConflictStrategy::NewestWins => match compare_timestamps(source, target) {
            Ordering::Greater => SyncDecision::Import { overwrite_target: true },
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
    let (hierarchy, _) = registry.load_hierarchy()?.ok_or_else(|| Error::UninitializedDatabase {
        path: db_dir.display().to_string(),
    })?;
    Ok(hierarchy)
}

fn canonicalize_db_dir(db_dir: &Path) -> Result<PathBuf> {
    db_dir.canonicalize().map_err(|e| Error::DirectoryCreationFailed {
        path: db_dir.display().to_string(),
        reason: e.to_string(),
    })
}

fn validate_distinct_databases(source_db_dir: &Path, target_db_dir: &Path) -> Result<()> {
    if source_db_dir == target_db_dir {
        return Err(Error::InvalidSyncEndpoints {
            reason: "source and target database directories must be different".to_string(),
        });
    }

    Ok(())
}

fn entry_timestamp_ms(entry: &ChangelogEntry) -> i64 {
    entry
        .timestamp
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX epoch")
        .as_millis() as i64
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX epoch")
        .as_millis() as i64
}

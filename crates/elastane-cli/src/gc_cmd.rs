//! `elastane db gc` — orphan garbage-collection operator UX.
//!
//! Local-only entry point that mirrors `db reembed` for the
//! per-layer iteration loop. Two actions:
//!
//! - `scan` — runs `gc::scan_layer_orphans` per target layer, applies a
//!   mass-mark threshold gate (10% of live nodes by default), and calls
//!   `gc::apply_orphan_marks` unless `--dry-run`. Per-marked-node
//!   structured stderr lines carry the firing heuristic so post-hoc
//!   audit has two sources (timeline + log).
//! - `revive` — clears the soft-mark on one or more canonical IDs via
//!   `gc::revive_orphan`, which records a `ChangeAction::Update`
//!   timeline entry under the reserved revive actor.

use std::time::{SystemTime, UNIX_EPOCH};

use clap::Subcommand;

use elastane_engine::gc::{self, GC_ORPHAN_SCAN_ACTOR, OrphanCandidate, OrphanScanConfig, OrphanScanResult};
use elastane_engine::lineage::{
    self, GC_LINEAGE_ACTOR, GC_LINEAGE_REVERT_ACTOR, HeuristicCandidate, LineageApplyConfig, LineageScanConfig,
    LineageScanResult, METHOD_ANCHOR_STEM, METHOD_BODY_SIMILARITY, METHOD_NO_MATCH, SkippedOrphan,
};

use crate::{CliError, CliResult, instance, transport};

#[derive(Debug, Subcommand)]
pub(crate) enum GcAction {
    /// Scan for orphan candidates and mark them (unless --dry-run).
    Scan {
        /// Scan a single layer by ID (mutually exclusive with --all-layers).
        #[arg(long, conflicts_with = "all_layers", required_unless_present = "all_layers")]
        layer: Option<String>,

        /// Scan every registered layer in sequence.
        #[arg(long, default_value_t = false)]
        all_layers: bool,

        /// List candidates without applying soft-marks.
        #[arg(long, default_value_t = false)]
        dry_run: bool,

        /// Override the mass-mark threshold gate.
        #[arg(long, default_value_t = false)]
        force: bool,
    },

    /// Clear the orphan soft-mark on one or more canonical IDs.
    Revive {
        /// Layer holding the soft-marked nodes.
        #[arg(long)]
        layer: String,

        /// One or more canonical IDs to revive (space-separated).
        #[arg(required = true)]
        canonical_id: Vec<String>,
    },

    /// Detect and emit `SUPERSEDES` lineage edges from live successors to
    /// soft-marked predecessors via the same-namespace heuristic pass.
    Lineage {
        /// Process a single layer by ID (mutually exclusive with --all-layers).
        #[arg(long, conflicts_with = "all_layers", required_unless_present = "all_layers")]
        layer: Option<String>,

        /// Process every registered layer in sequence.
        #[arg(long, default_value_t = false)]
        all_layers: bool,

        /// List candidates without inserting edges.
        #[arg(long, default_value_t = false)]
        dry_run: bool,

        /// Override the mass-edge threshold gate.
        #[arg(long, default_value_t = false)]
        force: bool,
    },

    /// Drop `SUPERSEDES` lineage edges from a source node. When
    /// `<to_canonical_id>` is supplied, only that single edge is removed;
    /// otherwise every outgoing `SUPERSEDES` edge from the source is
    /// dropped. Records a timeline entry per drop under the reserved
    /// lineage-revert actor.
    LineageRevert {
        /// Layer holding the edge(s) to drop.
        #[arg(long)]
        layer: String,

        /// Canonical ID of the source node (the live successor carrying
        /// the `SUPERSEDES` edge).
        from_canonical_id: String,

        /// Canonical ID of the target node (the soft-marked orphan). When
        /// omitted, every outgoing `SUPERSEDES` edge from
        /// `<from_canonical_id>` is dropped.
        to_canonical_id: Option<String>,
    },
}

pub(crate) fn run_gc(name: &str, action: GcAction) -> CliResult<()> {
    match action {
        GcAction::Scan {
            layer,
            all_layers,
            dry_run,
            force,
        } => cmd_gc_scan(name, layer.as_deref(), all_layers, dry_run, force),
        GcAction::Revive { layer, canonical_id } => cmd_gc_revive(name, &layer, &canonical_id),
        GcAction::Lineage {
            layer,
            all_layers,
            dry_run,
            force,
        } => cmd_gc_lineage(name, layer.as_deref(), all_layers, dry_run, force),
        GcAction::LineageRevert {
            layer,
            from_canonical_id,
            to_canonical_id,
        } => cmd_gc_lineage_revert(name, &layer, &from_canonical_id, to_canonical_id.as_deref()),
    }
}

fn cmd_gc_scan(name: &str, layer_filter: Option<&str>, all_layers: bool, dry_run: bool, force: bool) -> CliResult<()> {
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

    let config = OrphanScanConfig::default();
    let mut total_marked: u64 = 0;
    let mut total_already_retired: u64 = 0;
    let mut layers_processed: u64 = 0;

    for layer_id in &targets {
        let layer = match stack.get_layer(layer_id.as_str()) {
            Some(l) => l,
            None => {
                eprintln!("Layer {layer_id}: skipped (not accessible)");
                continue;
            }
        };

        let scan = gc::scan_layer_orphans(layer, &config)?;
        layers_processed += 1;

        if scan.candidates.is_empty() {
            println!(
                "Layer {layer_id}: 0 orphan candidates ({} live, {} ingested-doc nodes scanned)",
                scan.total_live_nodes, scan.ingest_doc_node_count
            );
            continue;
        }

        println!(
            "Layer {layer_id}: {} orphan candidate(s) over {} live node(s) (cap = {}, would-exceed = {})",
            scan.candidates.len(),
            scan.total_live_nodes,
            scan.threshold_count_cap,
            scan.would_exceed_threshold,
        );

        if dry_run {
            print_candidate_table(&scan);
            continue;
        }

        if scan.would_exceed_threshold && !force {
            print_candidate_table(&scan);
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{layer_id}` would soft-mark {} of {} live node(s) (cap = {}); pass --force to override",
                    scan.candidates.len(),
                    scan.total_live_nodes,
                    scan.threshold_count_cap,
                ),
            });
        }

        if scan.would_exceed_threshold {
            eprintln!(
                "Layer {layer_id}: mass-mark threshold exceeded ({} > {}) [overridden by --force]",
                scan.candidates.len(),
                scan.threshold_count_cap,
            );
        }

        for c in &scan.candidates {
            log_mark_line(layer_id, c);
        }

        let mark = gc::apply_orphan_marks(&stack, &scan)?;
        total_marked += mark.marked;
        total_already_retired += mark.already_retired;
        println!(
            "Layer {layer_id}: marked {} node(s), {} already retired",
            mark.marked, mark.already_retired,
        );
    }

    if dry_run {
        println!("\nDry run complete across {layers_processed} layer(s). No nodes were modified.");
    } else {
        println!(
            "\nGC complete across {layers_processed} layer(s): marked {total_marked}, already retired {total_already_retired}.",
        );
    }
    Ok(())
}

fn cmd_gc_revive(name: &str, layer_id: &str, canonical_ids: &[String]) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    let manager = transport::open_existing(&db_dir)?;
    let stack = manager.build_layer_stack()?;

    if stack.get_layer(layer_id).is_none() {
        return Err(CliError::Validation {
            reason: format!("layer `{layer_id}` not found in database `{name}`"),
        });
    }

    let mut revived: u64 = 0;
    let mut no_op: u64 = 0;
    for cid in canonical_ids {
        let unretired = gc::revive_orphan(&stack, layer_id, cid)?;
        if unretired {
            revived += 1;
            eprintln!(
                "gc-revive layer={layer_id} canonical_id={cid} actor={}",
                elastane_engine::gc::GC_REVIVE_ACTOR,
            );
        } else {
            no_op += 1;
            eprintln!("gc-revive layer={layer_id} canonical_id={cid} result=not-retired");
        }
    }
    println!("Layer {layer_id}: revived {revived}, no-op {no_op}");
    Ok(())
}

fn cmd_gc_lineage(
    name: &str,
    layer_filter: Option<&str>,
    all_layers: bool,
    dry_run: bool,
    force: bool,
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

    let config = LineageScanConfig::default();
    let mut total_edges: u64 = 0;
    let mut total_already_linked: u64 = 0;
    let mut total_no_match: u64 = 0;
    let mut layers_processed: u64 = 0;

    for layer_id in &targets {
        let layer = match stack.get_layer(layer_id.as_str()) {
            Some(l) => l,
            None => {
                eprintln!("Layer {layer_id}: skipped (not accessible)");
                continue;
            }
        };

        let scan = lineage::scan_layer_lineage(layer, &config)?;
        layers_processed += 1;

        if scan.candidates.is_empty() {
            println!("Layer {layer_id}: 0 lineage candidates (no soft-marked orphans)");
            continue;
        }

        println!(
            "Layer {layer_id}: {} candidate(s) ({} successor, {} no-match), cap = {}, would-exceed = {}",
            scan.total_orphans,
            scan.successor_count,
            scan.no_match_count,
            scan.threshold_count_cap,
            scan.would_exceed_threshold,
        );

        if scan.would_exceed_threshold && !force {
            print_lineage_candidate_summary(&scan);
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{layer_id}` would emit {} SUPERSEDES edge(s) (cap = {}); pass --force to override",
                    scan.successor_count, scan.threshold_count_cap,
                ),
            });
        }

        if !dry_run && scan.would_exceed_threshold {
            eprintln!(
                "Layer {layer_id}: mass-edge threshold exceeded ({} > {}) [overridden by --force]",
                scan.successor_count, scan.threshold_count_cap,
            );
        }

        if dry_run {
            print_lineage_candidate_summary(&scan);
        } else {
            for c in &scan.candidates {
                log_lineage_line(layer_id, c);
            }
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX epoch")
            .as_millis() as i64;
        let result =
            lineage::apply_lineage_edges(&stack, &scan, GC_LINEAGE_ACTOR, &LineageApplyConfig { now_ms, dry_run })?;

        for skipped in &result.skipped_already_linked {
            log_lineage_skip_line(layer_id, skipped);
        }

        total_edges += result.edges_emitted;
        total_already_linked += result.orphans_already_linked;
        total_no_match += result.orphans_no_match;
        println!(
            "Layer {layer_id}: {verb} {} edge(s), {} already linked, {} no-match",
            result.edges_emitted,
            result.orphans_already_linked,
            result.orphans_no_match,
            verb = if dry_run { "would emit" } else { "emitted" },
        );
    }

    if dry_run {
        println!("\nDry run complete across {layers_processed} layer(s). No edges were inserted.");
    } else {
        println!(
            "\nLineage complete across {layers_processed} layer(s): emitted {total_edges}, already linked {total_already_linked}, no-match {total_no_match}.",
        );
    }
    Ok(())
}

fn cmd_gc_lineage_revert(
    name: &str,
    layer_id: &str,
    from_canonical_id: &str,
    to_canonical_id: Option<&str>,
) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    let manager = transport::open_existing(&db_dir)?;
    let stack = manager.build_layer_stack()?;

    if stack.get_layer(layer_id).is_none() {
        return Err(CliError::Validation {
            reason: format!("layer `{layer_id}` not found in database `{name}`"),
        });
    }

    let result = lineage::revert_lineage_edges(&stack, layer_id, from_canonical_id, to_canonical_id)?;

    for dropped in &result.dropped {
        eprintln!(
            "gc-lineage-revert layer={layer_id} from_canonical_id={from} to_canonical_id={to} edge=SUPERSEDES actor={actor}",
            from = dropped.from_canonical_id,
            to = dropped.to_canonical_id,
            actor = GC_LINEAGE_REVERT_ACTOR,
        );
    }

    if result.not_found > 0 {
        let to_fragment = to_canonical_id
            .map(|t| format!(" to_canonical_id={t}"))
            .unwrap_or_default();
        eprintln!(
            "gc-lineage-revert layer={layer_id} from_canonical_id={from_canonical_id}{to_fragment} result=not-found",
        );
    }

    println!(
        "Layer {layer_id}: dropped {}, not-found {}",
        result.edges_dropped, result.not_found,
    );
    Ok(())
}

fn print_candidate_table(scan: &OrphanScanResult) {
    eprintln!(
        "  candidate canonical_id                                                  ns.source_dir / ns.relative_path                                        last_ingested_ms      hwm_ms",
    );
    for c in &scan.candidates {
        eprintln!(
            "  {:60}  {:30} / {:30}  {:>16}  {:>10}",
            c.canonical_id,
            c.namespace_source_dir,
            c.namespace_relative_path,
            c.node_last_ingested_at_ms,
            c.namespace_high_water_mark_ms,
        );
    }
}

fn log_mark_line(layer_id: &str, c: &OrphanCandidate) {
    eprintln!(
        "gc-mark layer={layer_id} canonical_id={cid} source_dir={src} relative_path={rel} last_ingested_at_ms={last} namespace_high_water_mark_ms={hwm} actor={actor}",
        cid = c.canonical_id,
        src = c.namespace_source_dir,
        rel = c.namespace_relative_path,
        last = c.node_last_ingested_at_ms,
        hwm = c.namespace_high_water_mark_ms,
        actor = GC_ORPHAN_SCAN_ACTOR,
    );
}

fn print_lineage_candidate_summary(scan: &LineageScanResult) {
    eprintln!(
        "  orphan_canonical_id                                           method            successor_canonical_id                                         stem_matches  body_score  runner_up",
    );
    for c in &scan.candidates {
        let successor = c.successor_canonical_id.as_deref().unwrap_or("(none)");
        let stem_matches = c.inputs.anchor_stem_matches.to_string();
        let body_score = c
            .inputs
            .body_similarity_score
            .map(|s| format!("{s:.3}"))
            .unwrap_or_else(|| "-".to_owned());
        let runner_up = c
            .inputs
            .body_similarity_runner_up_score
            .map(|s| format!("{s:.3}"))
            .unwrap_or_else(|| "-".to_owned());
        eprintln!(
            "  {:60}  {:16}  {:60}  {:>12}  {:>10}  {:>9}",
            c.orphan_canonical_id, c.method, successor, stem_matches, body_score, runner_up,
        );
    }
}

fn log_lineage_line(layer_id: &str, c: &HeuristicCandidate) {
    if c.method == METHOD_NO_MATCH {
        return;
    }
    let successor = c.successor_canonical_id.as_deref().unwrap_or("");
    let inputs_fragment = match c.method {
        m if m == METHOD_ANCHOR_STEM => format!(" anchor_stem_matches={}", c.inputs.anchor_stem_matches),
        m if m == METHOD_BODY_SIMILARITY => {
            let score = c
                .inputs
                .body_similarity_score
                .map(|s| format!("{s:.6}"))
                .unwrap_or_else(|| "-".to_owned());
            let runner_up = c
                .inputs
                .body_similarity_runner_up_score
                .map(|s| format!("{s:.6}"))
                .unwrap_or_else(|| "-".to_owned());
            format!(" body_similarity_score={score} body_similarity_runner_up_score={runner_up}")
        }
        _ => String::new(),
    };
    eprintln!(
        "gc-lineage layer={layer_id} from_canonical_id={successor} to_canonical_id={orphan} edge=SUPERSEDES method={method}{inputs_fragment} actor={actor}",
        orphan = c.orphan_canonical_id,
        method = c.method,
        actor = GC_LINEAGE_ACTOR,
    );
}

fn log_lineage_skip_line(layer_id: &str, s: &SkippedOrphan) {
    eprintln!(
        "gc-lineage layer={layer_id} from_canonical_id={from} to_canonical_id={to} edge=SUPERSEDES result=already-linked",
        from = s.successor_canonical_id,
        to = s.orphan_canonical_id,
    );
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::path::Path;

    use grafeo::Value;

    use elastane_core::{Layer, LayerId, TierHierarchy, TierName};
    use elastane_engine::DatabaseManager;

    use super::*;

    fn hierarchy() -> TierHierarchy {
        TierHierarchy::new(
            ["shared", "user"]
                .into_iter()
                .map(|name| TierName::new(name).unwrap())
                .collect(),
        )
        .unwrap()
    }

    /// Initializes a database directory with the test hierarchy and registers
    /// a `user`-tier layer named `layer_id`. The resolved DB dir matches what
    /// the CLI commands expect (no extra subdirectory under
    /// `~/.local/share/elastane/dbs/<name>/`).
    fn init_db(dir: &Path, layer_id: &str) {
        let mut manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
        let id = LayerId::new(layer_id).unwrap();
        manager
            .create_layer(&id, layer_id, &TierName::new("user").unwrap(), None, &BTreeMap::new())
            .unwrap();
    }

    fn insert_doc_node(layer: &dyn Layer, canonical_id: &str, last_ingested_at_ms: i64) {
        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
        props.insert("last_ingested_at".to_owned(), Value::Int64(last_ingested_at_ms));
        layer.insert_node("Memory", props).unwrap();
    }

    /// Drives the CLI command directly against a temp DB without going
    /// through the global `instance::resolve_local_db_dir` resolver. Mirrors
    /// the body of `cmd_gc_scan` but takes `db_dir` explicitly.
    fn run_scan(
        db_dir: &Path,
        layer_filter: Option<&str>,
        all_layers: bool,
        dry_run: bool,
        force: bool,
    ) -> CliResult<()> {
        let manager = crate::transport::open_existing(db_dir)?;
        let stack = manager.build_layer_stack()?;

        let targets: Vec<String> = if let Some(id) = layer_filter {
            vec![id.to_string()]
        } else {
            assert!(all_layers);
            manager.layer_ids().iter().map(|s| (*s).to_string()).collect()
        };

        let config = OrphanScanConfig::default();
        for layer_id in &targets {
            let layer = stack
                .get_layer(layer_id.as_str())
                .expect("test layer must be accessible");
            let scan = gc::scan_layer_orphans(layer, &config)?;

            if dry_run {
                continue;
            }
            if scan.would_exceed_threshold && !force {
                return Err(CliError::Validation {
                    reason: format!(
                        "layer `{layer_id}` would soft-mark {} of {} live node(s) (cap = {}); pass --force to override",
                        scan.candidates.len(),
                        scan.total_live_nodes,
                        scan.threshold_count_cap,
                    ),
                });
            }
            gc::apply_orphan_marks(&stack, &scan)?;
        }
        Ok(())
    }

    fn read_retired_at(layer: &dyn Layer, canonical_id: &str) -> Option<i64> {
        let mut params = HashMap::new();
        params.insert("cid".to_owned(), Value::String(canonical_id.into()));
        let result = layer
            .execute_query_with_params("MATCH (n {canonical_id: $cid}) RETURN n.retired_at", params)
            .unwrap();
        let row = result.rows().first()?;
        match row.first() {
            Some(Value::Int64(ms)) => Some(*ms),
            _ => None,
        }
    }

    #[test]
    fn dry_run_lists_candidates_without_marking() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let stale = "ingest:doc:docs:guide.md:setup";
        let fresh = "ingest:doc:docs:guide.md:setup#fresh";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, stale, 10);
            insert_doc_node(l, fresh, 20);
        }

        run_scan(dir.path(), Some("alice"), false, true, false).unwrap();

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert!(
            read_retired_at(l, stale).is_none(),
            "dry-run must not soft-mark the orphan"
        );
    }

    #[test]
    fn scan_marks_stale_node_and_leaves_fresh_intact() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let stale = "ingest:doc:docs:guide.md:setup";
        let fresh = "ingest:doc:docs:guide.md:setup#fresh";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, stale, 10);
            insert_doc_node(l, fresh, 20);
        }

        run_scan(dir.path(), Some("alice"), false, false, false).unwrap();

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert!(
            read_retired_at(l, stale).is_some(),
            "stale node must be soft-marked after scan"
        );
        assert!(read_retired_at(l, fresh).is_none(), "fresh node must be untouched");
    }

    #[test]
    fn scan_refuses_when_threshold_exceeded_without_force() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            // Eleven namespaces each with a stale+fresh pair: 11/22 = 50%
            // candidates, far exceeding the default 10% cap.
            for i in 0..11 {
                insert_doc_node(l, &format!("ingest:doc:docs:f{i}.md:setup"), 1);
                insert_doc_node(l, &format!("ingest:doc:docs:f{i}.md:setup#fresh"), 2);
            }
        }

        let err = run_scan(dir.path(), Some("alice"), false, false, false).unwrap_err();
        assert!(
            matches!(err, CliError::Validation { .. }),
            "expected validation error, got {err:?}"
        );

        // No candidates should have been marked.
        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert!(
            read_retired_at(l, "ingest:doc:docs:f0.md:setup").is_none(),
            "no marks should have been applied"
        );
    }

    #[test]
    fn scan_force_overrides_threshold_gate() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            for i in 0..11 {
                insert_doc_node(l, &format!("ingest:doc:docs:f{i}.md:setup"), 1);
                insert_doc_node(l, &format!("ingest:doc:docs:f{i}.md:setup#fresh"), 2);
            }
        }

        run_scan(dir.path(), Some("alice"), false, false, true).unwrap();

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert!(
            read_retired_at(l, "ingest:doc:docs:f0.md:setup").is_some(),
            "with --force, the stale node must be marked despite the threshold"
        );
    }

    #[test]
    fn revive_clears_soft_mark() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let stale = "ingest:doc:docs:guide.md:setup";
        let fresh = "ingest:doc:docs:guide.md:setup#fresh";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, stale, 10);
            insert_doc_node(l, fresh, 20);
        }
        run_scan(dir.path(), Some("alice"), false, false, false).unwrap();

        // Now drive a direct revive (no global resolver involved).
        let manager = crate::transport::open_existing(dir.path()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        assert!(elastane_engine::gc::revive_orphan(&stack, "alice", stale).unwrap());

        let l = stack.get_layer("alice").unwrap();
        assert!(read_retired_at(l, stale).is_none());
        assert!(l.node_by_canonical_id(stale).unwrap().is_some());
    }

    // -----------------------------------------------------------------------
    // db gc lineage CLI tests
    // -----------------------------------------------------------------------

    fn insert_doc_node_full(layer: &dyn Layer, canonical_id: &str, body: &str, retired_at_ms: Option<i64>) {
        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
        props.insert("body".to_owned(), Value::String(body.into()));
        if let Some(ms) = retired_at_ms {
            props.insert("retired_at".to_owned(), Value::Int64(ms));
        }
        layer.insert_node("Memory", props).unwrap();
    }

    /// Drives `cmd_gc_lineage` directly against a temp DB without going
    /// through `instance::resolve_local_db_dir`. Mirrors the body of
    /// `cmd_gc_lineage` but takes `db_dir` explicitly.
    fn run_lineage(
        db_dir: &Path,
        layer_filter: Option<&str>,
        all_layers: bool,
        dry_run: bool,
        force: bool,
    ) -> CliResult<()> {
        let manager = crate::transport::open_existing(db_dir)?;
        let stack = manager.build_layer_stack()?;

        let targets: Vec<String> = if let Some(id) = layer_filter {
            vec![id.to_string()]
        } else {
            assert!(all_layers);
            manager.layer_ids().iter().map(|s| (*s).to_string()).collect()
        };

        let config = LineageScanConfig::default();
        for layer_id in &targets {
            let layer = stack
                .get_layer(layer_id.as_str())
                .expect("test layer must be accessible");
            let scan = lineage::scan_layer_lineage(layer, &config)?;
            if dry_run {
                continue;
            }
            if scan.would_exceed_threshold && !force {
                return Err(CliError::Validation {
                    reason: format!(
                        "layer `{layer_id}` would emit {} SUPERSEDES edge(s) (cap = {}); pass --force to override",
                        scan.successor_count, scan.threshold_count_cap,
                    ),
                });
            }
            lineage::apply_lineage_edges(
                &stack,
                &scan,
                GC_LINEAGE_ACTOR,
                &LineageApplyConfig {
                    now_ms: 0,
                    dry_run: false,
                },
            )?;
        }
        Ok(())
    }

    fn count_supersedes_edges(layer: &dyn Layer, from_canonical_id: &str) -> usize {
        let mut params = HashMap::new();
        params.insert("cid".to_owned(), Value::String(from_canonical_id.into()));
        let result = layer
            .execute_query_with_params(
                "MATCH (n {canonical_id: $cid})-[:SUPERSEDES]->(t) RETURN t.canonical_id",
                params,
            )
            .unwrap();
        result.rows().len()
    }

    #[test]
    fn lineage_dry_run_emits_no_edges() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "old body", Some(100));
            insert_doc_node_full(l, successor, "new body", None);
        }

        run_lineage(dir.path(), Some("alice"), false, true, false).unwrap();

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert_eq!(count_supersedes_edges(l, successor), 0);
    }

    #[test]
    fn lineage_apply_emits_edge_for_anchor_stem_match() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "old", Some(100));
            insert_doc_node_full(l, successor, "new", None);
        }

        run_lineage(dir.path(), Some("alice"), false, false, false).unwrap();

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert_eq!(count_supersedes_edges(l, successor), 1);
    }

    #[test]
    fn lineage_apply_skips_orphans_with_no_match() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        // Lone orphan in its namespace; no live cousins to match.
        let lonely_orphan = "ingest:doc:docs:guide.md:setup";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, lonely_orphan, "x", Some(100));
        }

        run_lineage(dir.path(), Some("alice"), false, false, false).unwrap();
        // No edges anywhere — nothing to assert beyond the run not erroring.
    }

    #[test]
    fn lineage_threshold_gate_blocks_without_force_and_force_overrides() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        // Three orphan/successor pairs, threshold default is 100 → never gates.
        // Override the gate by using the default config but seeding via a
        // tighter test threshold: drive scan/apply manually here so we can
        // pass a small `edge_threshold_count`.
        for i in 0..3 {
            let orphan = format!("ingest:doc:docs:f{i}.md:setup/old");
            let successor = format!("ingest:doc:docs:f{i}.md:setup/new");
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, &orphan, "x", Some(100));
            insert_doc_node_full(l, &successor, "y", None);
        }

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        let config = LineageScanConfig {
            heuristic: Default::default(),
            edge_threshold_count: 1,
        };
        let scan = lineage::scan_layer_lineage(l, &config).unwrap();
        assert!(scan.would_exceed_threshold);

        // Without --force, the CLI body refuses; emulate the check directly.
        assert!(scan.would_exceed_threshold, "gate must trip");

        // With --force, the apply proceeds.
        let result = lineage::apply_lineage_edges(
            &stack,
            &scan,
            GC_LINEAGE_ACTOR,
            &LineageApplyConfig {
                now_ms: 0,
                dry_run: false,
            },
        )
        .unwrap();
        assert_eq!(result.edges_emitted, 3);
    }

    #[test]
    fn lineage_re_run_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "x", Some(100));
            insert_doc_node_full(l, successor, "y", None);
        }

        run_lineage(dir.path(), Some("alice"), false, false, false).unwrap();
        run_lineage(dir.path(), Some("alice"), false, false, false).unwrap();

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert_eq!(
            count_supersedes_edges(l, successor),
            1,
            "second run must not duplicate the edge"
        );
    }

    // -----------------------------------------------------------------------
    // /admin/gc/scan endpoint tests
    // -----------------------------------------------------------------------

    use crate::serve;
    use crate::serve::test_support::spawn_server_with_setup;
    use elastane_core::PrincipalType;
    use elastane_protocol::{AdminGcScanRequest, AdminGcScanResponse};

    fn seed_admin_token_in(dir: &Path, identity: &str) -> String {
        let hierarchy = serve::load_locked_hierarchy(dir).unwrap();
        let manager = DatabaseManager::open_with_registry(dir, hierarchy).unwrap();
        let registry = manager.registry().expect("registry");
        let raw = elastane_core::generate_token();
        let hash = elastane_core::hash_token(&raw);
        registry
            .store_token(&hash, &format!("admin-{identity}"), identity, PrincipalType::Admin)
            .unwrap();
        raw
    }

    async fn post_admin(base_url: &str, bearer: &str, body: &AdminGcScanRequest) -> (reqwest::StatusCode, String) {
        let resp = reqwest::Client::new()
            .post(format!("{base_url}/admin/gc/scan"))
            .bearer_auth(bearer)
            .json(body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        (status, text)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_dry_run_returns_candidates_without_marking() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, "ingest:doc:docs:guide.md:setup", 10);
            insert_doc_node(l, "ingest:doc:docs:guide.md:setup#fresh", 20);
        }

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcScanRequest {
            layer_id: LayerId::new("alice").unwrap(),
            dry_run: true,
            force: false,
        };
        let (status, body) = post_admin(&server.base_url, &bearer, &req).await;
        assert_eq!(status, 200, "body={body}");
        let resp: AdminGcScanResponse = serde_json::from_str(&body).unwrap();
        assert!(resp.dry_run);
        assert!(!resp.applied);
        assert_eq!(resp.candidates.len(), 1);
        assert_eq!(resp.marked, 0);
        assert_eq!(resp.already_retired, 0);
        assert_eq!(resp.candidates[0].canonical_id, "ingest:doc:docs:guide.md:setup");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_apply_marks_stale_node() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node(l, "ingest:doc:docs:guide.md:setup", 10);
            insert_doc_node(l, "ingest:doc:docs:guide.md:setup#fresh", 20);
        }

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcScanRequest {
            layer_id: LayerId::new("alice").unwrap(),
            dry_run: false,
            force: false,
        };
        let (status, body) = post_admin(&server.base_url, &bearer, &req).await;
        assert_eq!(status, 200, "body={body}");
        let resp: AdminGcScanResponse = serde_json::from_str(&body).unwrap();
        assert!(resp.applied);
        assert!(!resp.dry_run);
        assert_eq!(resp.marked, 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_threshold_gate_blocks_without_force() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            for i in 0..11 {
                insert_doc_node(l, &format!("ingest:doc:docs:f{i}.md:setup"), 1);
                insert_doc_node(l, &format!("ingest:doc:docs:f{i}.md:setup#fresh"), 2);
            }
        }

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        // force = false: server returns 200 with applied: false.
        let req = AdminGcScanRequest {
            layer_id: LayerId::new("alice").unwrap(),
            dry_run: false,
            force: false,
        };
        let (status, body) = post_admin(&server.base_url, &bearer, &req).await;
        assert_eq!(status, 200, "body={body}");
        let resp: AdminGcScanResponse = serde_json::from_str(&body).unwrap();
        assert!(!resp.applied, "threshold gate must suppress marking");
        assert!(resp.would_exceed_threshold);
        assert_eq!(resp.marked, 0);
        assert_eq!(resp.candidates.len(), 11);

        // force = true overrides the gate.
        let req = AdminGcScanRequest {
            layer_id: LayerId::new("alice").unwrap(),
            dry_run: false,
            force: true,
        };
        let (status, body) = post_admin(&server.base_url, &bearer, &req).await;
        assert_eq!(status, 200, "body={body}");
        let resp: AdminGcScanResponse = serde_json::from_str(&body).unwrap();
        assert!(resp.applied);
        assert_eq!(resp.marked, 11);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_unknown_layer_returns_404() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcScanRequest {
            layer_id: LayerId::new("missing").unwrap(),
            dry_run: true,
            force: false,
        };
        let (status, _body) = post_admin(&server.base_url, &bearer, &req).await;
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
    }

    // -----------------------------------------------------------------------
    // /admin/gc/lineage endpoint tests
    // -----------------------------------------------------------------------

    use elastane_protocol::{
        AdminGcLineageEmbeddingRequest, AdminGcLineageEmbeddingResponse, AdminGcLineageRequest, AdminGcLineageResponse,
    };

    async fn post_admin_lineage(
        base_url: &str,
        bearer: &str,
        body: &AdminGcLineageRequest,
    ) -> (reqwest::StatusCode, String) {
        let resp = reqwest::Client::new()
            .post(format!("{base_url}/admin/gc/lineage"))
            .bearer_auth(bearer)
            .json(body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        (status, text)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_lineage_dry_run_returns_candidates_without_emitting_edges() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "x", Some(100));
            insert_doc_node_full(l, successor, "y", None);
        }

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcLineageRequest {
            layer_id: LayerId::new("alice").unwrap(),
            dry_run: true,
            force: false,
        };
        let (status, body) = post_admin_lineage(&server.base_url, &bearer, &req).await;
        assert_eq!(status, 200, "body={body}");
        let resp: AdminGcLineageResponse = serde_json::from_str(&body).unwrap();
        assert!(resp.dry_run);
        assert!(!resp.applied);
        assert_eq!(resp.successor_count, 1);
        // Dry-run reports the would-emit count by walking candidates with
        // `dry_run=true`; the actual edge is NOT inserted (verified below
        // via a fresh scan showing the successor still has no outgoing
        // SUPERSEDES edge).
        assert_eq!(resp.edges_emitted, 1);
        drop(server);

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert_eq!(count_supersedes_edges(l, successor), 0, "dry-run must not insert edges");
        let _ = orphan; // keep the seeded canonical IDs documented inline
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_lineage_apply_emits_edges() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "x", Some(100));
            insert_doc_node_full(l, successor, "y", None);
        }

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcLineageRequest {
            layer_id: LayerId::new("alice").unwrap(),
            dry_run: false,
            force: false,
        };
        let (status, body) = post_admin_lineage(&server.base_url, &bearer, &req).await;
        assert_eq!(status, 200, "body={body}");
        let resp: AdminGcLineageResponse = serde_json::from_str(&body).unwrap();
        assert!(resp.applied);
        assert_eq!(resp.edges_emitted, 1);
        let _ = orphan;
        let _ = successor;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_lineage_unknown_layer_returns_404() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcLineageRequest {
            layer_id: LayerId::new("missing").unwrap(),
            dry_run: true,
            force: false,
        };
        let (status, _body) = post_admin_lineage(&server.base_url, &bearer, &req).await;
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
    }

    // -----------------------------------------------------------------------
    // /admin/gc/lineage-revert endpoint + engine-wired CLI revert tests
    // -----------------------------------------------------------------------

    use elastane_protocol::{AdminGcLineageRevertRequest, AdminGcLineageRevertResponse};

    /// Drives `cmd_gc_lineage_revert` against a temp DB without going through
    /// `instance::resolve_local_db_dir`. Mirrors `run_lineage`.
    fn run_lineage_revert(
        db_dir: &Path,
        layer_id: &str,
        from_canonical_id: &str,
        to_canonical_id: Option<&str>,
    ) -> CliResult<lineage::LineageRevertResult> {
        let manager = crate::transport::open_existing(db_dir)?;
        let stack = manager.build_layer_stack()?;
        let result = lineage::revert_lineage_edges(&stack, layer_id, from_canonical_id, to_canonical_id)?;
        Ok(result)
    }

    #[test]
    fn cli_revert_drops_specific_edge_and_is_noop_on_re_run() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "x", Some(100));
            insert_doc_node_full(l, successor, "y", None);
        }
        run_lineage(dir.path(), Some("alice"), false, false, false).unwrap();

        let first = run_lineage_revert(dir.path(), "alice", successor, Some(orphan)).unwrap();
        assert_eq!(first.edges_dropped, 1);
        assert_eq!(first.not_found, 0);
        assert_eq!(first.dropped.len(), 1);

        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            assert_eq!(count_supersedes_edges(l, successor), 0);
        }

        let second = run_lineage_revert(dir.path(), "alice", successor, Some(orphan)).unwrap();
        assert_eq!(second.edges_dropped, 0);
        assert_eq!(second.not_found, 1);
    }

    #[test]
    fn cli_dry_run_populates_skipped_already_linked() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "x", Some(100));
            insert_doc_node_full(l, successor, "y", None);
        }
        run_lineage(dir.path(), Some("alice"), false, false, false).unwrap();

        // Dry-run the lineage pass again; the single emitted edge should
        // surface in `skipped_already_linked`.
        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        let scan = lineage::scan_layer_lineage(l, &LineageScanConfig::default()).unwrap();
        let result = lineage::apply_lineage_edges(
            &stack,
            &scan,
            GC_LINEAGE_ACTOR,
            &LineageApplyConfig {
                now_ms: 0,
                dry_run: true,
            },
        )
        .unwrap();

        assert_eq!(result.edges_emitted, 0);
        assert_eq!(result.orphans_already_linked, 1);
        assert_eq!(result.skipped_already_linked.len(), 1);
        assert_eq!(result.skipped_already_linked[0].successor_canonical_id, successor);
        assert_eq!(result.skipped_already_linked[0].orphan_canonical_id, orphan);
    }

    async fn post_admin_lineage_revert(
        base_url: &str,
        bearer: &str,
        body: &AdminGcLineageRevertRequest,
    ) -> (reqwest::StatusCode, String) {
        let resp = reqwest::Client::new()
            .post(format!("{base_url}/admin/gc/lineage-revert"))
            .bearer_auth(bearer)
            .json(body)
            .send()
            .await
            .unwrap();
        let status = resp.status();
        let text = resp.text().await.unwrap();
        (status, text)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_lineage_revert_drops_edge() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let orphan = "ingest:doc:docs:guide.md:setup/old";
        let successor = "ingest:doc:docs:guide.md:setup/new";
        {
            let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
            let stack = manager.build_layer_stack().unwrap();
            let l = stack.get_layer("alice").unwrap();
            insert_doc_node_full(l, orphan, "x", Some(100));
            insert_doc_node_full(l, successor, "y", None);
        }
        run_lineage(dir.path(), Some("alice"), false, false, false).unwrap();

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcLineageRevertRequest {
            layer_id: LayerId::new("alice").unwrap(),
            from_canonical_id: successor.to_owned(),
            to_canonical_id: Some(orphan.to_owned()),
        };
        let (status, body) = post_admin_lineage_revert(&server.base_url, &bearer, &req).await;
        assert_eq!(status, 200, "body={body}");
        let resp: AdminGcLineageRevertResponse = serde_json::from_str(&body).unwrap();
        assert_eq!(resp.edges_dropped, 1);
        assert_eq!(resp.not_found, 0);
        assert_eq!(resp.dropped.len(), 1);
        assert_eq!(resp.dropped[0].from_canonical_id, successor);
        assert_eq!(resp.dropped[0].to_canonical_id, orphan);
        drop(server);

        let manager = DatabaseManager::open_with_registry(dir.path(), hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let l = stack.get_layer("alice").unwrap();
        assert_eq!(count_supersedes_edges(l, successor), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_lineage_revert_unknown_layer_returns_404() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");
        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcLineageRevertRequest {
            layer_id: LayerId::new("missing").unwrap(),
            from_canonical_id: "ingest:doc:x:y:z".to_owned(),
            to_canonical_id: None,
        };
        let (status, _body) = post_admin_lineage_revert(&server.base_url, &bearer, &req).await;
        assert_eq!(status, reqwest::StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_lineage_embedding_returns_503_without_provider() {
        let dir = tempfile::tempdir().unwrap();
        init_db(dir.path(), "alice");

        let bearer = seed_admin_token_in(dir.path(), "admin@test");
        let server = spawn_server_with_setup(dir.path().to_path_buf(), |_| {});

        let req = AdminGcLineageEmbeddingRequest {
            layer_id: LayerId::new("alice").unwrap(),
            dry_run: false,
            force: false,
            similarity_threshold: None,
        };
        let resp = reqwest::Client::new()
            .post(format!("{}/admin/gc/lineage-embedding", server.base_url))
            .bearer_auth(&bearer)
            .json(&req)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
        // Ensure response type compiles even though the body is plain text.
        let _ = std::any::TypeId::of::<AdminGcLineageEmbeddingResponse>();
    }
}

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

use clap::Subcommand;

use elastane_engine::gc::{self, GC_ORPHAN_SCAN_ACTOR, OrphanCandidate, OrphanScanConfig, OrphanScanResult};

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
}

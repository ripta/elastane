use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use axum::{Json, Router};

use elastane_core::{LayerId, LayerRegistry, TierHierarchy};
use elastane_engine::DatabaseManager;
use elastane_protocol::{
    AckResponse, CanonicalIdsResponse, InsertEdgeRequest, InternalizeRequest, InternalizeResponse, LatestEntryResponse,
    LayerExistsResponse, LayerImportRequest, LayerNodeRequest, LayerRequest, LayerTimelineAfterRequest,
    OptionalSubgraphResponse, RemovedNodeResponse, SyncCursorLookupRequest, SyncCursorResponse, TimelineEntriesResponse,
};
use elastane_timeline::Timeline;

type ApiResult<T> = Result<Json<T>, (StatusCode, String)>;
type HandlerResult<T> = Result<T, (StatusCode, String)>;

#[derive(Clone)]
struct AppState {
    db_dir: Arc<PathBuf>,
}

pub(crate) async fn run_server(db_dir: PathBuf, bind: String) -> Result<(), String> {
    let listener = tokio::net::TcpListener::bind(&bind)
        .await
        .map_err(|e| format!("failed to bind `{bind}`: {e}"))?;
    axum::serve(listener, router(db_dir))
        .await
        .map_err(|e| format!("server error: {e}"))
}

pub(crate) fn router(db_dir: PathBuf) -> Router {
    let state = AppState {
        db_dir: Arc::new(db_dir),
    };

    Router::new()
        .route("/sync/layer-exists", post(layer_exists))
        .route("/sync/list-canonical-ids", post(list_canonical_ids))
        .route("/sync/export-subgraph", post(export_subgraph))
        .route("/sync/latest-entry-id", post(latest_entry_id))
        .route("/sync/timeline-after", post(timeline_after))
        .route("/sync/import-subgraph", post(import_subgraph))
        .route("/sync/insert-edge", post(insert_edge))
        .route("/sync/remove-node", post(remove_node))
        .route("/sync/get-cursor", post(get_cursor))
        .route("/sync/upsert-cursor", post(upsert_cursor))
        .route("/internalize", post(internalize))
        .with_state(state)
}

async fn layer_exists(
    State(state): State<AppState>,
    Json(request): Json<LayerRequest>,
) -> ApiResult<LayerExistsResponse> {
    let exists = with_stack(&state.db_dir, |stack| {
        Ok(stack.get_layer(request.layer_id.as_str()).is_some())
    })?;
    Ok(Json(LayerExistsResponse { exists }))
}

async fn list_canonical_ids(
    State(state): State<AppState>,
    Json(request): Json<LayerRequest>,
) -> ApiResult<CanonicalIdsResponse> {
    let canonical_ids = with_layer(
        &state.db_dir,
        &request.layer_id,
        |layer| Ok(layer.list_canonical_ids()?),
    )?;
    Ok(Json(CanonicalIdsResponse { canonical_ids }))
}

async fn export_subgraph(
    State(state): State<AppState>,
    Json(request): Json<LayerNodeRequest>,
) -> ApiResult<OptionalSubgraphResponse> {
    let subgraph = with_layer(&state.db_dir, &request.layer_id, |layer| {
        Ok(match layer.node_by_canonical_id(&request.canonical_id)? {
            Some(_) => Some(layer.export_subgraph(&request.canonical_id)?),
            None => None,
        })
    })?;
    Ok(Json(OptionalSubgraphResponse { subgraph }))
}

async fn latest_entry_id(
    State(state): State<AppState>,
    Json(request): Json<LayerRequest>,
) -> ApiResult<LatestEntryResponse> {
    let latest_entry_id = with_manager(&state.db_dir, |manager| {
        let timeline = Timeline::from_db(manager.open_timeline()?)?;
        Ok(timeline.latest_layer_entry_id(&request.layer_id)?)
    })?;
    Ok(Json(LatestEntryResponse { latest_entry_id }))
}

async fn timeline_after(
    State(state): State<AppState>,
    Json(request): Json<LayerTimelineAfterRequest>,
) -> ApiResult<TimelineEntriesResponse> {
    let entries = with_manager(&state.db_dir, |manager| {
        let timeline = Timeline::from_db(manager.open_timeline()?)?;
        Ok(timeline.query_layer_after_entry_id(&request.layer_id, request.after_entry_id)?)
    })?;
    Ok(Json(TimelineEntriesResponse { entries }))
}

async fn import_subgraph(
    State(state): State<AppState>,
    Json(request): Json<LayerImportRequest>,
) -> ApiResult<AckResponse> {
    with_layer(&state.db_dir, &request.layer_id, |layer| {
        layer.import_subgraph(&request.subgraph, &request.metadata)?;
        Ok(())
    })?;
    Ok(Json(AckResponse { ok: true }))
}

async fn insert_edge(State(state): State<AppState>, Json(request): Json<InsertEdgeRequest>) -> ApiResult<AckResponse> {
    with_layer(&state.db_dir, &request.layer_id, |layer| {
        layer.insert_edge(
            &request.canonical_id,
            &request.edge.target_canonical_id,
            &request.edge.edge_type,
            request.edge.properties.clone(),
        )?;
        Ok(())
    })?;
    Ok(Json(AckResponse { ok: true }))
}

async fn remove_node(
    State(state): State<AppState>,
    Json(request): Json<LayerNodeRequest>,
) -> ApiResult<RemovedNodeResponse> {
    let removed = with_layer(&state.db_dir, &request.layer_id, |layer| {
        Ok(layer.remove_node(&request.canonical_id)?)
    })?;
    Ok(Json(RemovedNodeResponse { removed }))
}

async fn get_cursor(
    State(state): State<AppState>,
    Json(request): Json<SyncCursorLookupRequest>,
) -> ApiResult<SyncCursorResponse> {
    let cursor = with_manager(&state.db_dir, |manager| {
        Ok(manager.get_sync_cursor(
            &request.source_instance,
            &request.source_layer,
            &request.target_instance,
            &request.target_layer,
        )?)
    })?;
    Ok(Json(SyncCursorResponse { cursor }))
}

async fn upsert_cursor(
    State(state): State<AppState>,
    Json(cursor): Json<elastane_core::SyncCursor>,
) -> ApiResult<AckResponse> {
    with_manager(&state.db_dir, |manager| {
        manager.upsert_sync_cursor(&cursor)?;
        Ok(())
    })?;
    Ok(Json(AckResponse { ok: true }))
}

async fn internalize(
    State(state): State<AppState>,
    Json(request): Json<InternalizeRequest>,
) -> ApiResult<InternalizeResponse> {
    let result = with_stack_timeline(&state.db_dir, |stack| {
        stack.internalize(
            &request.canonical_id,
            request.source_layer_id.as_str(),
            request.target_layer_id.as_str(),
            &request.actor,
            request.text_override.as_deref(),
        )
    })?;
    Ok(Json(InternalizeResponse {
        canonical_id: result.canonical_id,
        edges_imported: result.edges_imported,
        dropped_edges: result.dropped_edges,
    }))
}

fn with_manager<T, F>(db_dir: &Path, f: F) -> HandlerResult<T>
where
    F: FnOnce(&mut DatabaseManager) -> Result<T, elastane_engine::Error>,
{
    let hierarchy = load_locked_hierarchy(db_dir).map_err(map_error)?;
    let mut manager = DatabaseManager::open_with_registry(db_dir, hierarchy).map_err(map_error)?;
    f(&mut manager).map_err(map_error)
}

fn with_stack<T, F>(db_dir: &Path, f: F) -> HandlerResult<T>
where
    F: FnOnce(&elastane_engine::LayerStack) -> Result<T, elastane_engine::Error>,
{
    let hierarchy = load_locked_hierarchy(db_dir).map_err(map_error)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy).map_err(map_error)?;
    let stack = manager.build_layer_stack().map_err(map_error)?;
    f(&stack).map_err(map_error)
}

fn with_stack_timeline<T, F>(db_dir: &Path, f: F) -> HandlerResult<T>
where
    F: FnOnce(&elastane_engine::LayerStack) -> Result<T, elastane_engine::Error>,
{
    let hierarchy = load_locked_hierarchy(db_dir).map_err(map_error)?;
    let mut manager = DatabaseManager::open_with_registry(db_dir, hierarchy).map_err(map_error)?;
    let timeline_db = manager.open_timeline().map_err(map_error)?;
    let timeline =
        Timeline::from_db(timeline_db).map_err(|e| map_error(elastane_engine::Error::Timeline(e)))?;
    let mut stack = manager.build_layer_stack().map_err(map_error)?;
    stack.set_timeline(Arc::new(timeline));
    f(&stack).map_err(map_error)
}

fn with_layer<T, F>(db_dir: &Path, layer_id: &LayerId, f: F) -> HandlerResult<T>
where
    F: FnOnce(&dyn elastane_core::Layer) -> Result<T, elastane_engine::Error>,
{
    let hierarchy = load_locked_hierarchy(db_dir).map_err(map_error)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy).map_err(map_error)?;
    let stack = manager.build_layer_stack().map_err(map_error)?;
    let layer = stack.get_layer(layer_id.as_str()).ok_or_else(|| {
        (
            StatusCode::NOT_FOUND,
            format!("layer `{}` not found in stack", layer_id.as_str()),
        )
    })?;
    f(layer).map_err(map_error)
}

fn load_locked_hierarchy(db_dir: &Path) -> Result<TierHierarchy, elastane_engine::Error> {
    let registry = LayerRegistry::open(&db_dir.join("_registry.db"))?;
    let (hierarchy, _) = registry
        .load_hierarchy()?
        .ok_or_else(|| elastane_engine::Error::UninitializedDatabase {
            path: db_dir.display().to_string(),
        })?;
    Ok(hierarchy)
}

fn map_error(error: elastane_engine::Error) -> (StatusCode, String) {
    let status = match error {
        elastane_engine::Error::LayerNotFound { .. } | elastane_engine::Error::NodeNotFound { .. } => {
            StatusCode::NOT_FOUND
        }
        elastane_engine::Error::InvalidSyncCursor { .. } | elastane_engine::Error::InvalidSyncEndpoints { .. } => {
            StatusCode::CONFLICT
        }
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, error.to_string())
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};
    use std::thread;

    use grafeo::Value;
    use tokio::sync::oneshot;

    use elastane_core::{Layer, LayerId, TierHierarchy, TierName};
    use elastane_engine::{DatabaseManager, SyncConflictStrategy, SyncEndpoint, SyncMode, SyncRequest, sync_layers};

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

    fn init_db(dir: &Path, layer_id: &str) {
        let mut manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
        let id = LayerId::new(layer_id).unwrap();
        manager
            .create_layer(&id, layer_id, &TierName::new("user").unwrap(), None, &BTreeMap::new())
            .unwrap();
    }

    fn with_layer<F>(dir: &Path, layer_id: &str, f: F)
    where
        F: FnOnce(&dyn Layer),
    {
        let manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let layer = stack.get_layer(layer_id).unwrap();
        f(layer);
    }

    fn insert_node(layer: &dyn Layer, canonical_id: &str, name: &str, updated_at: Option<i64>) {
        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
        props.insert("name".to_owned(), Value::String(name.into()));
        if let Some(updated_at) = updated_at {
            props.insert("updated_at".to_owned(), Value::Int64(updated_at));
        }
        layer.insert_node("Concept", props).unwrap();
    }

    fn timeline_insert_node(dir: &Path, layer_id: &str, canonical_id: &str, name: &str, updated_at: Option<i64>) {
        let mut manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
        let timeline = std::sync::Arc::new(Timeline::from_db(manager.open_timeline().unwrap()).unwrap());
        let mut stack = manager.build_layer_stack().unwrap();
        stack.set_timeline(timeline);

        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), Value::String(canonical_id.into()));
        props.insert("name".to_owned(), Value::String(name.into()));
        if let Some(updated_at) = updated_at {
            props.insert("updated_at".to_owned(), Value::Int64(updated_at));
        }
        stack.insert_node(layer_id, "Concept", props, "alice").unwrap();
    }

    struct TestServer {
        base_url: String,
        shutdown: Option<oneshot::Sender<()>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            if let Some(shutdown) = self.shutdown.take() {
                let _ = shutdown.send(());
            }
            if let Some(handle) = self.handle.take() {
                handle.join().unwrap();
            }
        }
    }

    fn spawn_server(db_dir: PathBuf) -> TestServer {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let (shutdown_tx, shutdown_rx) = oneshot::channel();
        let handle = thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async move {
                let listener = tokio::net::TcpListener::from_std(listener).unwrap();
                axum::serve(listener, router(db_dir))
                    .with_graceful_shutdown(async move {
                        let _ = shutdown_rx.await;
                    })
                    .await
                    .unwrap();
            });
        });

        TestServer {
            base_url: format!("http://{}", addr),
            shutdown: Some(shutdown_tx),
            handle: Some(handle),
        }
    }

    #[test]
    fn remote_to_local_full_sync_imports_nodes() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        init_db(source.path(), "alice");
        init_db(target.path(), "shared");
        with_layer(source.path(), "alice", |layer| {
            insert_node(layer, "go-1", "golang", Some(100));
            insert_node(layer, "rs-1", "rust", Some(200));
        });

        let server = spawn_server(source.path().to_path_buf());
        let result = sync_layers(&SyncRequest {
            source: SyncEndpoint::Remote {
                base_url: server.base_url.clone(),
            },
            source_layer: LayerId::new("alice").unwrap(),
            target: SyncEndpoint::Local {
                db_dir: target.path().to_path_buf(),
            },
            target_layer: LayerId::new("shared").unwrap(),
            rule_id: None,
            conflict: SyncConflictStrategy::SourceWins,
            mode: SyncMode::Full,
        })
        .unwrap();

        assert_eq!(result.imported, 2);
        with_layer(target.path(), "shared", |layer| {
            assert!(layer.node_by_canonical_id("go-1").unwrap().is_some());
            assert!(layer.node_by_canonical_id("rs-1").unwrap().is_some());
        });
    }

    #[test]
    fn local_to_remote_incremental_sync_persists_remote_cursor() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        init_db(source.path(), "alice");
        init_db(target.path(), "shared");

        let server = spawn_server(target.path().to_path_buf());
        timeline_insert_node(source.path(), "alice", "go-1", "golang", Some(100));

        let request = SyncRequest {
            source: SyncEndpoint::Local {
                db_dir: source.path().to_path_buf(),
            },
            source_layer: LayerId::new("alice").unwrap(),
            target: SyncEndpoint::Remote {
                base_url: server.base_url.clone(),
            },
            target_layer: LayerId::new("shared").unwrap(),
            rule_id: None,
            conflict: SyncConflictStrategy::SourceWins,
            mode: SyncMode::Incremental,
        };
        let first = sync_layers(&request).unwrap();
        assert_eq!(first.imported, 1);

        timeline_insert_node(source.path(), "alice", "rs-1", "rust", Some(200));
        let second = sync_layers(&request).unwrap();
        assert_eq!(second.scanned, 1);
        assert_eq!(second.imported, 1);

        with_layer(target.path(), "shared", |layer| {
            assert!(layer.node_by_canonical_id("go-1").unwrap().is_some());
            assert!(layer.node_by_canonical_id("rs-1").unwrap().is_some());
        });

        let manager = DatabaseManager::open_with_registry(target.path(), hierarchy()).unwrap();
        let cursor = manager
            .get_sync_cursor(
                &source.path().canonicalize().unwrap().display().to_string(),
                &LayerId::new("alice").unwrap(),
                &server.base_url,
                &LayerId::new("shared").unwrap(),
            )
            .unwrap()
            .unwrap();
        assert_eq!(cursor.last_entry_id, 2);
    }

    fn init_two_layer_db(dir: &Path) {
        let mut manager = DatabaseManager::open_with_registry(dir, hierarchy()).unwrap();
        let shared_id = LayerId::new("shared").unwrap();
        manager
            .create_layer(&shared_id, "shared", &TierName::new("shared").unwrap(), None, &BTreeMap::new())
            .unwrap();
        let alice_id = LayerId::new("alice").unwrap();
        manager
            .create_layer(&alice_id, "alice", &TierName::new("user").unwrap(), None, &BTreeMap::new())
            .unwrap();
    }

    #[test]
    fn internalize_via_http_copies_node() {
        let dir = tempfile::tempdir().unwrap();
        init_two_layer_db(dir.path());
        with_layer(dir.path(), "shared", |layer| {
            insert_node(layer, "fact-1", "gRPC for service communication", None);
        });

        let server = spawn_server(dir.path().to_path_buf());
        let client = reqwest::blocking::Client::new();
        let resp = client
            .post(format!("{}/internalize", server.base_url))
            .json(&serde_json::json!({
                "canonical_id": "fact-1",
                "source_layer_id": "shared",
                "target_layer_id": "alice",
                "actor": "alice",
                "text_override": null
            }))
            .send()
            .unwrap();

        assert_eq!(resp.status(), 200);
        let body: serde_json::Value = resp.json().unwrap();
        assert_eq!(body["canonical_id"], "fact-1");

        // Verify node exists in target layer
        with_layer(dir.path(), "alice", |layer| {
            let node = layer.node_by_canonical_id("fact-1").unwrap();
            assert!(node.is_some());
        });

        // Verify source is untouched
        with_layer(dir.path(), "shared", |layer| {
            let node = layer.node_by_canonical_id("fact-1").unwrap();
            assert!(node.is_some());
        });
    }

    #[test]
    fn internalize_via_http_with_text_override() {
        let dir = tempfile::tempdir().unwrap();
        init_two_layer_db(dir.path());
        with_layer(dir.path(), "shared", |layer| {
            insert_node(layer, "fact-2", "use structured logging", None);
        });

        let server = spawn_server(dir.path().to_path_buf());
        let client = reqwest::blocking::Client::new();
        let resp = client
            .post(format!("{}/internalize", server.base_url))
            .json(&serde_json::json!({
                "canonical_id": "fact-2",
                "source_layer_id": "shared",
                "target_layer_id": "alice",
                "actor": "alice",
                "text_override": "use structured logging with tracing crate"
            }))
            .send()
            .unwrap();

        assert_eq!(resp.status(), 200);

        // Verify target has overridden text
        with_layer(dir.path(), "alice", |layer| {
            let sg = layer.export_subgraph("fact-2").unwrap();
            let name = sg.properties.get("name").unwrap();
            assert_eq!(name, &Value::String("use structured logging with tracing crate".into()));
        });

        // Verify source retains original text
        with_layer(dir.path(), "shared", |layer| {
            let sg = layer.export_subgraph("fact-2").unwrap();
            let name = sg.properties.get("name").unwrap();
            assert_eq!(name, &Value::String("use structured logging".into()));
        });
    }

    #[test]
    fn internalize_via_http_missing_source_layer() {
        let dir = tempfile::tempdir().unwrap();
        init_two_layer_db(dir.path());

        let server = spawn_server(dir.path().to_path_buf());
        let client = reqwest::blocking::Client::new();
        let resp = client
            .post(format!("{}/internalize", server.base_url))
            .json(&serde_json::json!({
                "canonical_id": "fact-1",
                "source_layer_id": "nonexistent",
                "target_layer_id": "alice",
                "actor": "alice",
                "text_override": null
            }))
            .send()
            .unwrap();

        assert_eq!(resp.status(), 404);
    }

    #[test]
    fn internalize_via_http_missing_entity() {
        let dir = tempfile::tempdir().unwrap();
        init_two_layer_db(dir.path());

        let server = spawn_server(dir.path().to_path_buf());
        let client = reqwest::blocking::Client::new();
        let resp = client
            .post(format!("{}/internalize", server.base_url))
            .json(&serde_json::json!({
                "canonical_id": "nonexistent",
                "source_layer_id": "shared",
                "target_layer_id": "alice",
                "actor": "alice",
                "text_override": null
            }))
            .send()
            .unwrap();

        assert_eq!(resp.status(), 404);
    }

    #[test]
    fn remote_to_remote_full_sync_works() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        init_db(source.path(), "alice");
        init_db(target.path(), "shared");
        with_layer(source.path(), "alice", |layer| {
            insert_node(layer, "zig-1", "zig", Some(300));
        });

        let source_server = spawn_server(source.path().to_path_buf());
        let target_server = spawn_server(target.path().to_path_buf());
        let report = sync_layers(&SyncRequest {
            source: SyncEndpoint::Remote {
                base_url: source_server.base_url.clone(),
            },
            source_layer: LayerId::new("alice").unwrap(),
            target: SyncEndpoint::Remote {
                base_url: target_server.base_url.clone(),
            },
            target_layer: LayerId::new("shared").unwrap(),
            rule_id: None,
            conflict: SyncConflictStrategy::SourceWins,
            mode: SyncMode::Full,
        })
        .unwrap();

        assert_eq!(report.imported, 1);
        with_layer(target.path(), "shared", |layer| {
            assert!(layer.node_by_canonical_id("zig-1").unwrap().is_some());
        });
    }
}

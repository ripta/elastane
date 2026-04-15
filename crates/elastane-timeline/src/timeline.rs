use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use grafeo::{GrafeoDB, Value};

use elastane_core::LayerId;

use crate::epoch_map::EpochTimestampMap;
use crate::types::{ChangeAction, ChangelogEntry, EntityKind};
use crate::{Error, Result};

/// The name of the dedicated named graph where changelog entries are stored.
const CHANGELOG_GRAPH: &str = "_changelog";

/// Manages the timeline of changelog entries.
///
/// Records application-level mutation events as nodes in a `_changelog` named
/// graph within the shared [`GrafeoDB`] instance. Each entry receives a
/// monotonically increasing ID and a wall-clock timestamp.
pub struct Timeline {
    db: Arc<GrafeoDB>,
    next_id: AtomicU64,
    epoch_map: Mutex<EpochTimestampMap>,
}

impl Timeline {
    /// Creates a new timeline, initializing the `_changelog` named graph.
    pub fn new(db: Arc<GrafeoDB>) -> Result<Self> {
        db.create_graph(CHANGELOG_GRAPH)
            .map_err(Error::Grafeo)?;
        Ok(Self {
            db,
            next_id: AtomicU64::new(1),
            epoch_map: Mutex::new(EpochTimestampMap::new()),
        })
    }

    /// Returns a reference to the epoch-to-timestamp map.
    pub fn epoch_map(&self) -> &Mutex<EpochTimestampMap> {
        &self.epoch_map
    }

    /// Records a changelog entry in the `_changelog` named graph.
    ///
    /// Assigns a monotonic ID and the current wall-clock timestamp, writes the
    /// entry as a node, and updates the epoch-to-timestamp map.
    #[allow(clippy::too_many_arguments)]
    pub fn record(
        &self,
        actor: &str,
        layer: &LayerId,
        action: ChangeAction,
        entity_kind: EntityKind,
        entity_id: &str,
        before: Option<serde_json::Value>,
        after: Option<serde_json::Value>,
    ) -> Result<ChangelogEntry> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let timestamp = SystemTime::now();
        let timestamp_ms = timestamp
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_millis() as i64;

        // Build properties for the changelog node.
        let mut params = HashMap::new();
        let mut param_idx = 0usize;

        let add_param = |props: &mut Vec<String>,
                             params: &mut HashMap<String, Value>,
                             idx: &mut usize,
                             key: &str,
                             value: Value| {
            let param_name = format!("p{idx}");
            props.push(format!("{key}: ${param_name}"));
            params.insert(param_name, value);
            *idx += 1;
        };

        let mut prop_parts = Vec::new();

        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "canonical_id",
            Value::String(format!("changelog-{id}").into()),
        );
        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "entry_id",
            Value::Int64(id as i64),
        );
        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "timestamp_ms",
            Value::Int64(timestamp_ms),
        );
        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "actor",
            Value::String(actor.into()),
        );
        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "layer",
            Value::String(layer.as_str().into()),
        );
        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "action",
            Value::String(action.to_string().into()),
        );

        // For Promote/Demote, store the source and target layer IDs.
        match &action {
            ChangeAction::Promote { from, to } | ChangeAction::Demote { from, to } => {
                add_param(
                    &mut prop_parts,
                    &mut params,
                    &mut param_idx,
                    "action_from_layer",
                    Value::String(from.as_str().into()),
                );
                add_param(
                    &mut prop_parts,
                    &mut params,
                    &mut param_idx,
                    "action_to_layer",
                    Value::String(to.as_str().into()),
                );
            }
            _ => {}
        }

        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "entity_kind",
            Value::String(entity_kind.to_string().into()),
        );
        add_param(
            &mut prop_parts,
            &mut params,
            &mut param_idx,
            "entity_id",
            Value::String(entity_id.into()),
        );

        if let Some(ref b) = before {
            let json_str = serde_json::to_string(b)?;
            add_param(
                &mut prop_parts,
                &mut params,
                &mut param_idx,
                "before_json",
                Value::String(json_str.into()),
            );
        }

        if let Some(ref a) = after {
            let json_str = serde_json::to_string(a)?;
            add_param(
                &mut prop_parts,
                &mut params,
                &mut param_idx,
                "after_json",
                Value::String(json_str.into()),
            );
        }

        let props_str = prop_parts.join(", ");
        let query = format!("INSERT (:ChangelogEntry {{{props_str}}})");

        let session = self.db.session();
        session.use_graph(CHANGELOG_GRAPH);
        session.execute_with_params(&query, params)?;

        // Update the epoch-to-timestamp map.
        let epoch = self.db.current_epoch().0;
        if let Ok(mut map) = self.epoch_map.lock() {
            map.record(epoch, timestamp);
        }

        Ok(ChangelogEntry {
            id,
            timestamp,
            actor: actor.to_string(),
            layer: layer.clone(),
            action,
            entity_kind,
            entity_id: entity_id.to_string(),
            before,
            after,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grafeo::Config;

    fn new_cdc_db() -> Arc<GrafeoDB> {
        Arc::new(GrafeoDB::with_config(Config::in_memory().with_cdc()).unwrap())
    }

    fn test_layer_id(name: &str) -> LayerId {
        LayerId::new(name).unwrap()
    }

    #[test]
    fn record_assigns_monotonic_ids() {
        let db = new_cdc_db();
        let tl = Timeline::new(db).unwrap();
        let layer = test_layer_id("scratch");

        let e1 = tl
            .record(
                "alice",
                &layer,
                ChangeAction::Create,
                EntityKind::Node,
                "node-1",
                None,
                None,
            )
            .unwrap();
        let e2 = tl
            .record(
                "alice",
                &layer,
                ChangeAction::Update,
                EntityKind::Node,
                "node-1",
                None,
                None,
            )
            .unwrap();

        assert_eq!(e1.id, 1);
        assert_eq!(e2.id, 2);
        assert!(e2.timestamp >= e1.timestamp);
    }

    #[test]
    fn record_stores_entry_in_changelog_graph() {
        let db = new_cdc_db();
        let tl = Timeline::new(Arc::clone(&db)).unwrap();
        let layer = test_layer_id("scratch");

        tl.record(
            "bob",
            &layer,
            ChangeAction::Create,
            EntityKind::Node,
            "node-x",
            None,
            Some(serde_json::json!({"name": "Bob"})),
        )
        .unwrap();

        // Query the _changelog graph directly.
        let session = db.session();
        session.use_graph(CHANGELOG_GRAPH);
        let result = session
            .execute("MATCH (n:ChangelogEntry) RETURN n.canonical_id")
            .unwrap();

        assert!(
            !result.is_empty(),
            "expected at least one ChangelogEntry node"
        );

        let ids: Vec<String> = result
            .rows()
            .iter()
            .filter_map(|row| match row.first() {
                Some(Value::String(s)) => Some(s.to_string()),
                _ => None,
            })
            .collect();
        assert!(ids.contains(&"changelog-1".to_string()));
    }

    #[test]
    fn record_preserves_all_fields() {
        let db = new_cdc_db();
        let tl = Timeline::new(Arc::clone(&db)).unwrap();
        let layer = test_layer_id("shared");

        let entry = tl
            .record(
                "carol",
                &layer,
                ChangeAction::Update,
                EntityKind::Edge,
                "edge-42",
                Some(serde_json::json!({"weight": 1})),
                Some(serde_json::json!({"weight": 2})),
            )
            .unwrap();

        // Verify the returned entry.
        assert_eq!(entry.actor, "carol");
        assert_eq!(entry.layer.as_str(), "shared");
        assert_eq!(entry.action, ChangeAction::Update);
        assert_eq!(entry.entity_kind, EntityKind::Edge);
        assert_eq!(entry.entity_id, "edge-42");
        assert_eq!(entry.before, Some(serde_json::json!({"weight": 1})));
        assert_eq!(entry.after, Some(serde_json::json!({"weight": 2})));

        // Verify persisted properties in the graph.
        let session = db.session();
        session.use_graph(CHANGELOG_GRAPH);
        let result = session
            .execute(
                "MATCH (n:ChangelogEntry {canonical_id: 'changelog-1'}) \
                 RETURN n.actor, n.layer, n.action, n.entity_kind, n.entity_id, \
                        n.before_json, n.after_json",
            )
            .unwrap();

        let row = result.rows().first().expect("should find the entry");
        assert_eq!(row[0], Value::String("carol".into()));
        assert_eq!(row[1], Value::String("shared".into()));
        assert_eq!(row[2], Value::String("Update".into()));
        assert_eq!(row[3], Value::String("Edge".into()));
        assert_eq!(row[4], Value::String("edge-42".into()));
        assert_eq!(row[5], Value::String("{\"weight\":1}".into()));
        assert_eq!(row[6], Value::String("{\"weight\":2}".into()));
    }

    #[test]
    fn record_promote_includes_layer_ids() {
        let db = new_cdc_db();
        let tl = Timeline::new(Arc::clone(&db)).unwrap();

        let entry = tl
            .record(
                "dave",
                &test_layer_id("shared"),
                ChangeAction::Promote {
                    from: test_layer_id("draft"),
                    to: test_layer_id("shared"),
                },
                EntityKind::Node,
                "node-p",
                None,
                None,
            )
            .unwrap();

        assert!(matches!(
            entry.action,
            ChangeAction::Promote { ref from, ref to }
            if from.as_str() == "draft" && to.as_str() == "shared"
        ));

        // Verify stored properties.
        let session = db.session();
        session.use_graph(CHANGELOG_GRAPH);
        let result = session
            .execute(
                "MATCH (n:ChangelogEntry {canonical_id: 'changelog-1'}) \
                 RETURN n.action, n.action_from_layer, n.action_to_layer",
            )
            .unwrap();

        let row = result.rows().first().expect("should find the entry");
        assert_eq!(row[0], Value::String("Promote".into()));
        assert_eq!(row[1], Value::String("draft".into()));
        assert_eq!(row[2], Value::String("shared".into()));
    }

    #[test]
    fn record_demote_includes_layer_ids() {
        let db = new_cdc_db();
        let tl = Timeline::new(Arc::clone(&db)).unwrap();

        let entry = tl
            .record(
                "eve",
                &test_layer_id("draft"),
                ChangeAction::Demote {
                    from: test_layer_id("shared"),
                    to: test_layer_id("draft"),
                },
                EntityKind::Node,
                "node-d",
                None,
                None,
            )
            .unwrap();

        assert!(matches!(
            entry.action,
            ChangeAction::Demote { ref from, ref to }
            if from.as_str() == "shared" && to.as_str() == "draft"
        ));

        let session = db.session();
        session.use_graph(CHANGELOG_GRAPH);
        let result = session
            .execute(
                "MATCH (n:ChangelogEntry {canonical_id: 'changelog-1'}) \
                 RETURN n.action, n.action_from_layer, n.action_to_layer",
            )
            .unwrap();

        let row = result.rows().first().expect("should find the entry");
        assert_eq!(row[0], Value::String("Demote".into()));
        assert_eq!(row[1], Value::String("shared".into()));
        assert_eq!(row[2], Value::String("draft".into()));
    }

    #[test]
    fn record_without_snapshots() {
        let db = new_cdc_db();
        let tl = Timeline::new(Arc::clone(&db)).unwrap();
        let layer = test_layer_id("scratch");

        let entry = tl
            .record(
                "frank",
                &layer,
                ChangeAction::Delete,
                EntityKind::Node,
                "node-del",
                None,
                None,
            )
            .unwrap();

        assert!(entry.before.is_none());
        assert!(entry.after.is_none());

        // Verify that before_json and after_json are not set in the graph.
        let session = db.session();
        session.use_graph(CHANGELOG_GRAPH);
        let result = session
            .execute(
                "MATCH (n:ChangelogEntry {canonical_id: 'changelog-1'}) \
                 RETURN n.before_json, n.after_json",
            )
            .unwrap();

        let row = result.rows().first().expect("should find the entry");
        // Properties not set should be null.
        assert!(
            matches!(row[0], Value::Null) || matches!(row[0], Value::String(ref s) if s.is_empty()),
            "before_json should be null or absent, got {:?}",
            row[0]
        );
    }

    #[test]
    fn record_updates_epoch_map() {
        let db = new_cdc_db();
        let tl = Timeline::new(Arc::clone(&db)).unwrap();
        let layer = test_layer_id("scratch");

        // Epoch map starts empty.
        assert!(tl.epoch_map().lock().unwrap().is_empty());

        tl.record(
            "grace",
            &layer,
            ChangeAction::Create,
            EntityKind::Node,
            "node-e",
            None,
            None,
        )
        .unwrap();

        // After recording, the epoch map should have at least one entry.
        assert!(!tl.epoch_map().lock().unwrap().is_empty());
    }
}

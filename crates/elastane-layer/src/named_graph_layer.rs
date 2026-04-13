use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use grafeo::{GrafeoDB, QueryResult, Value};

use elastane_core::{Layer, LayerId, Priority};

use crate::Error;

/// A [`Layer`] backed by a Grafeo named graph.
///
/// All layers share a single [`GrafeoDB`] instance. Each layer's data lives in
/// its own named graph, identified by [`LayerId::graph_name`]. Every method
/// creates a fresh session, scopes it to the named graph, and drops it on
/// return.
pub struct NamedGraphLayer {
    db: Arc<GrafeoDB>,
    id: LayerId,
    priority: Priority,
}

impl NamedGraphLayer {
    /// Creates a new layer backed by a named graph.
    ///
    /// The named graph is created if it does not already exist.
    pub fn new(db: Arc<GrafeoDB>, id: LayerId, priority: Priority) -> crate::Result<Self> {
        db.create_graph(id.graph_name())
            .map_err(|_| Error::GraphCreationFailed {
                name: id.graph_name().to_owned(),
            })?;
        Ok(Self { db, id, priority })
    }

    /// Returns a reference to the shared database.
    pub fn db(&self) -> &GrafeoDB {
        &self.db
    }

    /// Inserts data into this layer's graph by executing a GQL mutation.
    ///
    /// This is a convenience for seeding test data; it is intentionally
    /// not part of the read-only [`Layer`] trait.
    pub fn insert(&self, gql: &str) -> elastane_core::Result<QueryResult> {
        let session = self.db.session();
        session.use_graph(self.id.graph_name());
        Ok(session.execute(gql)?)
    }
}

impl Layer for NamedGraphLayer {
    fn id(&self) -> &LayerId {
        &self.id
    }

    fn priority(&self) -> Priority {
        self.priority
    }

    fn execute_query(&self, gql: &str) -> elastane_core::Result<QueryResult> {
        let session = self.db.session();
        session.use_graph(self.id.graph_name());
        Ok(session.execute(gql)?)
    }

    fn execute_query_with_params(
        &self,
        gql: &str,
        params: HashMap<String, Value>,
    ) -> elastane_core::Result<QueryResult> {
        let session = self.db.session();
        session.use_graph(self.id.graph_name());
        Ok(session.execute_with_params(gql, params)?)
    }

    fn nodes_by_label(&self, label: &str) -> elastane_core::Result<QueryResult> {
        let query = format!("MATCH (n:{label}) WHERE n.retired_at IS NULL RETURN n");
        self.execute_query(&query)
    }

    fn node_by_canonical_id(
        &self,
        canonical_id: &str,
    ) -> elastane_core::Result<Option<QueryResult>> {
        let mut params = HashMap::new();
        params.insert("cid".to_owned(), Value::String(canonical_id.into()));
        let result = self.execute_query_with_params(
            "MATCH (n {canonical_id: $cid}) WHERE n.retired_at IS NULL RETURN n",
            params,
        )?;
        if result.is_empty() {
            Ok(None)
        } else {
            Ok(Some(result))
        }
    }

    fn list_canonical_ids(&self) -> elastane_core::Result<Vec<String>> {
        let result = self.execute_query(
            "MATCH (n) WHERE n.canonical_id IS NOT NULL AND n.retired_at IS NULL RETURN n.canonical_id",
        )?;
        let ids = result
            .rows()
            .iter()
            .filter_map(|row| match row.first() {
                Some(Value::String(s)) => Some(s.to_string()),
                _ => None,
            })
            .collect();
        Ok(ids)
    }

    fn node_count(&self) -> elastane_core::Result<u64> {
        let result = self.execute_query("MATCH (n) WHERE n.retired_at IS NULL RETURN count(n)")?;
        match result.rows().first().and_then(|row| row.first()) {
            Some(Value::Int64(n)) => Ok(*n as u64),
            _ => Ok(0),
        }
    }

    fn insert_node(
        &self,
        label: &str,
        properties: HashMap<String, Value>,
    ) -> elastane_core::Result<String> {
        let canonical_id = match properties.get("canonical_id") {
            Some(Value::String(s)) => s.to_string(),
            _ => {
                return Err(elastane_core::Error::InvalidCanonicalId(
                    "missing canonical_id property".into(),
                ));
            }
        };

        let mut prop_parts = Vec::new();
        let mut params = HashMap::new();
        for (i, (key, value)) in properties.iter().enumerate() {
            let param_name = format!("p{i}");
            prop_parts.push(format!("{key}: ${param_name}"));
            params.insert(param_name, value.clone());
        }
        let props_str = prop_parts.join(", ");
        let query = format!("INSERT (:{label} {{{props_str}}})");

        let session = self.db.session();
        session.use_graph(self.id.graph_name());
        session.execute_with_params(&query, params)?;
        Ok(canonical_id)
    }

    fn insert_edge(
        &self,
        from_canonical_id: &str,
        to_canonical_id: &str,
        edge_type: &str,
        properties: HashMap<String, Value>,
    ) -> elastane_core::Result<()> {
        let mut params = HashMap::new();
        params.insert(
            "from_cid".to_owned(),
            Value::String(from_canonical_id.into()),
        );
        params.insert("to_cid".to_owned(), Value::String(to_canonical_id.into()));

        let query = if properties.is_empty() {
            format!(
                "MATCH (a {{canonical_id: $from_cid}}), (b {{canonical_id: $to_cid}}) \
                 INSERT (a)-[:{edge_type}]->(b)"
            )
        } else {
            let mut prop_parts = Vec::new();
            for (i, (key, value)) in properties.iter().enumerate() {
                let param_name = format!("ep{i}");
                prop_parts.push(format!("{key}: ${param_name}"));
                params.insert(param_name, value.clone());
            }
            let props_str = prop_parts.join(", ");
            format!(
                "MATCH (a {{canonical_id: $from_cid}}), (b {{canonical_id: $to_cid}}) \
                 INSERT (a)-[:{edge_type} {{{props_str}}}]->(b)"
            )
        };

        let session = self.db.session();
        session.use_graph(self.id.graph_name());
        session.execute_with_params(&query, params)?;
        Ok(())
    }

    fn remove_node(&self, canonical_id: &str) -> elastane_core::Result<bool> {
        // Check if the node exists and is not already retired.
        if self.node_by_canonical_id(canonical_id)?.is_none() {
            return Ok(false);
        }

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before Unix epoch")
            .as_millis() as i64;

        let mut params = HashMap::new();
        params.insert("cid".to_owned(), Value::String(canonical_id.into()));
        params.insert("retired".to_owned(), Value::Int64(now_ms));

        let session = self.db.session();
        session.use_graph(self.id.graph_name());
        session.execute_with_params(
            "MATCH (n {canonical_id: $cid}) SET n.retired_at = $retired",
            params,
        )?;
        Ok(true)
    }
}

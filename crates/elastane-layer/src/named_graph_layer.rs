use std::collections::HashMap;
use std::sync::Arc;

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
        let query = format!("MATCH (n:{label}) RETURN n");
        self.execute_query(&query)
    }

    fn node_by_canonical_id(
        &self,
        canonical_id: &str,
    ) -> elastane_core::Result<Option<QueryResult>> {
        let mut params = HashMap::new();
        params.insert("cid".to_owned(), Value::String(canonical_id.into()));
        let result =
            self.execute_query_with_params("MATCH (n {canonical_id: $cid}) RETURN n", params)?;
        if result.is_empty() {
            Ok(None)
        } else {
            Ok(Some(result))
        }
    }

    fn list_canonical_ids(&self) -> elastane_core::Result<Vec<String>> {
        let result =
            self.execute_query("MATCH (n) WHERE n.canonical_id IS NOT NULL RETURN n.canonical_id")?;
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
        let result = self.execute_query("MATCH (n) RETURN count(n)")?;
        match result.rows().first().and_then(|row| row.first()) {
            Some(Value::Int64(n)) => Ok(*n as u64),
            _ => Ok(0),
        }
    }
}

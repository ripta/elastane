use std::collections::HashMap;

use grafeo::{QueryResult, Value};

use crate::{LayerId, Priority, Result};

/// A read-only view into a single knowledge layer.
///
/// Each layer maps to a Grafeo named graph. Implementations create a fresh
/// session per method call, scope it to the layer's named graph via
/// `session.use_graph()`, and drop it on return.
pub trait Layer: Send + Sync {
    /// Returns the unique identifier for this layer.
    fn id(&self) -> &LayerId;

    /// Returns this layer's priority for conflict resolution.
    fn priority(&self) -> Priority;

    /// Executes a GQL query scoped to this layer's graph.
    fn execute_query(&self, gql: &str) -> Result<QueryResult>;

    /// Executes a parameterized GQL query scoped to this layer's graph.
    fn execute_query_with_params(
        &self,
        gql: &str,
        params: HashMap<String, Value>,
    ) -> Result<QueryResult>;

    /// Returns all nodes with the given label.
    fn nodes_by_label(&self, label: &str) -> Result<QueryResult>;

    /// Returns the node with the given `canonical_id`, or `None` if absent.
    fn node_by_canonical_id(&self, canonical_id: &str) -> Result<Option<QueryResult>>;

    /// Returns all `canonical_id` values present in this layer.
    fn list_canonical_ids(&self) -> Result<Vec<String>>;

    /// Returns the total number of nodes in this layer.
    fn node_count(&self) -> Result<u64>;
}

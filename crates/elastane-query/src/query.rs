use std::collections::HashMap;

use grafeo::Value;

use crate::error::Error;
use crate::expr::Expr;
use crate::pattern::{EdgePattern, NodePattern};

/// The output of building a query: a GQL string and its parameter map.
#[derive(Debug, Clone)]
pub struct BuiltQuery {
    /// The generated GQL string.
    pub gql: String,
    /// Parameters to pass alongside the GQL string.
    pub params: HashMap<String, Value>,
}

/// A typed query builder that generates GQL strings and parameter maps.
///
/// Use factory constructors to start building a query:
///
/// - [`Query::match_nodes`] — match nodes by label
/// - [`Query::match_by_canonical_id`] — match a node by canonical ID
/// - [`Query::match_path`] — match a multi-hop path pattern
/// - [`Query::insert_node`] — insert a node with properties
/// - [`Query::insert_edge`] — insert an edge between two nodes
/// - [`Query::match_set`] — match a node and set properties
/// - [`Query::raw`] — passthrough a raw GQL string
#[derive(Debug)]
pub struct Query {
    kind: QueryKind,
    params: HashMap<String, Value>,
    param_counter: usize,
}

#[derive(Debug)]
enum QueryKind {
    Match(MatchQuery),
    Insert(InsertQuery),
    MatchInsert(MatchInsertQuery),
    MatchSet(MatchSetQuery),
    Raw(String),
}

#[derive(Debug)]
struct MatchQuery {
    /// The initial node patterns in the MATCH clause.
    nodes: Vec<NodePattern>,
    /// Path segments: alternating (edge, node) pairs appended after the first node.
    path: Vec<(EdgePattern, NodePattern)>,
    /// Additional WHERE expressions.
    where_exprs: Vec<Expr>,
    /// RETURN clause expressions.
    returns: Vec<String>,
    /// Whether to automatically exclude retired nodes.
    exclude_retired: bool,
    /// All node variables in the pattern (for retired_at filter).
    all_vars: Vec<String>,
}

#[derive(Debug)]
struct InsertQuery {
    node: NodePattern,
}

#[derive(Debug)]
struct MatchInsertQuery {
    from_node: NodePattern,
    to_node: NodePattern,
    edge: EdgePattern,
}

#[derive(Debug)]
struct MatchSetQuery {
    node: NodePattern,
    assignments: Vec<(String, String)>, // (property_path, param_name)
    primary_var: String,
}

impl Query {
    fn next_param(&mut self, value: Value) -> String {
        let name = format!("p{}", self.param_counter);
        self.param_counter += 1;
        self.params.insert(name.clone(), value);
        name
    }

    /// Matches all nodes with the given label.
    ///
    /// Automatically excludes soft-deleted nodes. Use [`Query::include_retired`]
    /// to include them.
    ///
    /// # Examples
    ///
    /// ```
    /// use elastane_query::Query;
    ///
    /// let q = Query::match_nodes("Concept")
    ///     .returning(&["n.canonical_id", "n.name"])
    ///     .build()
    ///     .unwrap();
    /// assert_eq!(
    ///     q.gql,
    ///     "MATCH (n:Concept) WHERE n.retired_at IS NULL RETURN n.canonical_id, n.name"
    /// );
    /// ```
    pub fn match_nodes(label: &str) -> Self {
        Self {
            kind: QueryKind::Match(MatchQuery {
                nodes: vec![NodePattern {
                    var: "n".into(),
                    label: Some(label.into()),
                    props: vec![],
                }],
                path: vec![],
                where_exprs: vec![],
                returns: vec![],
                exclude_retired: true,
                all_vars: vec!["n".into()],
            }),
            params: HashMap::new(),
            param_counter: 0,
        }
    }

    /// Matches a node by its `canonical_id` property.
    ///
    /// Automatically excludes soft-deleted nodes.
    ///
    /// # Examples
    ///
    /// ```
    /// use elastane_query::Query;
    ///
    /// let q = Query::match_by_canonical_id("c-001")
    ///     .returning(&["n"])
    ///     .build()
    ///     .unwrap();
    /// assert_eq!(
    ///     q.gql,
    ///     "MATCH (n {canonical_id: $p0}) WHERE n.retired_at IS NULL RETURN n"
    /// );
    /// ```
    pub fn match_by_canonical_id(canonical_id: &str) -> Self {
        let mut q = Self {
            kind: QueryKind::Match(MatchQuery {
                nodes: vec![],
                path: vec![],
                where_exprs: vec![],
                returns: vec![],
                exclude_retired: true,
                all_vars: vec!["n".into()],
            }),
            params: HashMap::new(),
            param_counter: 0,
        };
        let param = q.next_param(Value::String(canonical_id.into()));
        if let QueryKind::Match(ref mut m) = q.kind {
            m.nodes.push(NodePattern {
                var: "n".into(),
                label: None,
                props: vec![("canonical_id".into(), param)],
            });
        }
        q
    }

    /// Starts a path pattern match with a named, optionally labeled node.
    ///
    /// Chain with [`Query::edge_to`] and [`Query::node`] to build multi-hop
    /// patterns.
    ///
    /// # Examples
    ///
    /// ```
    /// use elastane_query::Query;
    ///
    /// let q = Query::match_path("a", Some("Person"))
    ///     .edge_to(None, "KNOWS")
    ///     .node("b", None)
    ///     .returning(&["a.name", "b.name"])
    ///     .include_retired()
    ///     .build()
    ///     .unwrap();
    /// assert_eq!(
    ///     q.gql,
    ///     "MATCH (a:Person)-[:KNOWS]->(b) RETURN a.name, b.name"
    /// );
    /// ```
    pub fn match_path(var: &str, label: Option<&str>) -> Self {
        Self {
            kind: QueryKind::Match(MatchQuery {
                nodes: vec![NodePattern {
                    var: var.into(),
                    label: label.map(Into::into),
                    props: vec![],
                }],
                path: vec![],
                where_exprs: vec![],
                returns: vec![],
                exclude_retired: true,
                all_vars: vec![var.into()],
            }),
            params: HashMap::new(),
            param_counter: 0,
        }
    }

    /// Starts a path pattern match on a node identified by canonical ID.
    ///
    /// # Examples
    ///
    /// ```
    /// use elastane_query::Query;
    ///
    /// let q = Query::match_path_by_canonical_id("n", "c-1")
    ///     .edge_to(Some("r"), "RELATED_TO")
    ///     .node("t", None)
    ///     .returning(&["t.canonical_id", "type(r)", "properties(r)"])
    ///     .build()
    ///     .unwrap();
    /// assert!(q.gql.starts_with("MATCH (n {canonical_id: $p0})"));
    /// ```
    pub fn match_path_by_canonical_id(var: &str, canonical_id: &str) -> Self {
        let mut q = Self {
            kind: QueryKind::Match(MatchQuery {
                nodes: vec![],
                path: vec![],
                where_exprs: vec![],
                returns: vec![],
                exclude_retired: true,
                all_vars: vec![var.into()],
            }),
            params: HashMap::new(),
            param_counter: 0,
        };
        let param = q.next_param(Value::String(canonical_id.into()));
        if let QueryKind::Match(ref mut m) = q.kind {
            m.nodes.push(NodePattern {
                var: var.into(),
                label: None,
                props: vec![("canonical_id".into(), param)],
            });
        }
        q
    }

    /// Adds an outgoing edge to the path pattern.
    pub fn edge_to(mut self, var: Option<&str>, edge_type: &str) -> Self {
        if let QueryKind::Match(ref mut m) = self.kind {
            // Store a placeholder edge; the next `node()` call will pair it.
            m.path.push((
                EdgePattern {
                    var: var.map(Into::into),
                    edge_type: edge_type.into(),
                    props: vec![],
                },
                NodePattern {
                    var: String::new(),
                    label: None,
                    props: vec![],
                },
            ));
        }
        self
    }

    /// Adds a target node after an edge in the path pattern.
    pub fn node(mut self, var: &str, label: Option<&str>) -> Self {
        if let QueryKind::Match(ref mut m) = self.kind {
            if let Some(last) = m.path.last_mut() {
                last.1 = NodePattern {
                    var: var.into(),
                    label: label.map(Into::into),
                    props: vec![],
                };
            }
            m.all_vars.push(var.into());
        }
        self
    }

    /// Inserts a node with the given label and properties.
    ///
    /// All property values are parameterized.
    ///
    /// # Examples
    ///
    /// ```
    /// use std::collections::HashMap;
    /// use grafeo::Value;
    /// use elastane_query::Query;
    ///
    /// let props = vec![
    ///     ("canonical_id".to_owned(), Value::String("c-001".into())),
    ///     ("title".to_owned(), Value::String("Rust".into())),
    /// ];
    /// let q = Query::insert_node("Concept", props).build().unwrap();
    /// assert!(q.gql.starts_with("INSERT (:Concept {"));
    /// assert_eq!(q.params.len(), 2);
    /// ```
    pub fn insert_node(label: &str, properties: Vec<(String, Value)>) -> Self {
        let mut q = Self {
            kind: QueryKind::Insert(InsertQuery {
                node: NodePattern {
                    var: String::new(),
                    label: Some(label.into()),
                    props: vec![],
                },
            }),
            params: HashMap::new(),
            param_counter: 0,
        };
        let mut prop_pairs = Vec::new();
        for (key, value) in properties {
            let param = q.next_param(value);
            prop_pairs.push((key, param));
        }
        if let QueryKind::Insert(ref mut ins) = q.kind {
            ins.node.props = prop_pairs;
        }
        q
    }

    /// Inserts an edge between two nodes matched by canonical ID.
    ///
    /// # Examples
    ///
    /// ```
    /// use elastane_query::Query;
    ///
    /// let q = Query::insert_edge("src-id", "tgt-id", "REFERENCES")
    ///     .build()
    ///     .unwrap();
    /// assert_eq!(
    ///     q.gql,
    ///     "MATCH (a {canonical_id: $p0}), (b {canonical_id: $p1}) INSERT (a)-[:REFERENCES]->(b)"
    /// );
    /// ```
    pub fn insert_edge(from_canonical_id: &str, to_canonical_id: &str, edge_type: &str) -> Self {
        let mut q = Self {
            kind: QueryKind::MatchInsert(MatchInsertQuery {
                from_node: NodePattern {
                    var: "a".into(),
                    label: None,
                    props: vec![],
                },
                to_node: NodePattern {
                    var: "b".into(),
                    label: None,
                    props: vec![],
                },
                edge: EdgePattern {
                    var: None,
                    edge_type: edge_type.into(),
                    props: vec![],
                },
            }),
            params: HashMap::new(),
            param_counter: 0,
        };
        let from_param = q.next_param(Value::String(from_canonical_id.into()));
        let to_param = q.next_param(Value::String(to_canonical_id.into()));
        if let QueryKind::MatchInsert(ref mut mi) = q.kind {
            mi.from_node.props = vec![("canonical_id".into(), from_param)];
            mi.to_node.props = vec![("canonical_id".into(), to_param)];
        }
        q
    }

    /// Adds properties to the edge being inserted.
    pub fn with_edge_props(mut self, properties: Vec<(String, Value)>) -> Self {
        let mut prop_pairs = Vec::new();
        for (key, value) in properties {
            let param = self.next_param(value);
            prop_pairs.push((key, param));
        }
        if let QueryKind::MatchInsert(ref mut mi) = self.kind {
            mi.edge.props = prop_pairs;
        }
        self
    }

    /// Matches a node by canonical ID for property updates.
    ///
    /// Chain with [`Query::set`] to specify the properties to update.
    ///
    /// # Examples
    ///
    /// ```
    /// use grafeo::Value;
    /// use elastane_query::Query;
    ///
    /// let q = Query::match_set("c-001")
    ///     .set("retired_at", Value::Int64(1700000000000))
    ///     .build()
    ///     .unwrap();
    /// assert_eq!(
    ///     q.gql,
    ///     "MATCH (n {canonical_id: $p0}) SET n.retired_at = $p1"
    /// );
    /// ```
    pub fn match_set(canonical_id: &str) -> Self {
        let mut q = Self {
            kind: QueryKind::MatchSet(MatchSetQuery {
                node: NodePattern {
                    var: "n".into(),
                    label: None,
                    props: vec![],
                },
                assignments: vec![],
                primary_var: "n".into(),
            }),
            params: HashMap::new(),
            param_counter: 0,
        };
        let param = q.next_param(Value::String(canonical_id.into()));
        if let QueryKind::MatchSet(ref mut ms) = q.kind {
            ms.node.props = vec![("canonical_id".into(), param)];
        }
        q
    }

    /// Adds a SET assignment to a match-set query.
    pub fn set(mut self, property: &str, value: Value) -> Self {
        let param = self.next_param(value);
        if let QueryKind::MatchSet(ref mut ms) = self.kind {
            let prop_path = format!("{}.{property}", ms.primary_var);
            ms.assignments.push((prop_path, param));
        }
        self
    }

    /// Wraps a raw GQL string as a [`BuiltQuery`] with no parameters.
    pub fn raw(gql: &str) -> Self {
        Self {
            kind: QueryKind::Raw(gql.into()),
            params: HashMap::new(),
            param_counter: 0,
        }
    }

    /// Specifies the RETURN clause for a match query.
    pub fn returning(mut self, expressions: &[&str]) -> Self {
        if let QueryKind::Match(ref mut m) = self.kind {
            m.returns = expressions.iter().map(|s| (*s).to_owned()).collect();
        }
        self
    }

    /// Adds a WHERE expression to a match query.
    pub fn where_expr(mut self, expr: Expr) -> Self {
        if let QueryKind::Match(ref mut m) = self.kind {
            m.where_exprs.push(expr);
        }
        self
    }

    /// Disables the automatic `retired_at IS NULL` filter.
    pub fn include_retired(mut self) -> Self {
        if let QueryKind::Match(ref mut m) = self.kind {
            m.exclude_retired = false;
        }
        self
    }

    /// Builds the query, returning the GQL string and parameter map.
    pub fn build(self) -> crate::Result<BuiltQuery> {
        let gql = match &self.kind {
            QueryKind::Match(m) => self.build_match(m)?,
            QueryKind::Insert(ins) => self.build_insert(ins)?,
            QueryKind::MatchInsert(mi) => self.build_match_insert(mi)?,
            QueryKind::MatchSet(ms) => self.build_match_set(ms)?,
            QueryKind::Raw(s) => s.clone(),
        };
        Ok(BuiltQuery {
            gql,
            params: self.params,
        })
    }

    fn build_match(&self, m: &MatchQuery) -> crate::Result<String> {
        if m.returns.is_empty() {
            return Err(Error::MissingReturn);
        }

        let mut gql = String::from("MATCH ");

        // Render the first node.
        if let Some(first) = m.nodes.first() {
            gql.push_str(&first.to_gql());
        }

        // Render path segments.
        for (edge, node) in &m.path {
            gql.push_str(&edge.to_gql());
            gql.push_str(&node.to_gql());
        }

        // Build WHERE clause.
        let mut conditions = Vec::new();
        if m.exclude_retired {
            for var in &m.all_vars {
                conditions.push(format!("{var}.retired_at IS NULL"));
            }
        }
        for expr in &m.where_exprs {
            conditions.push(expr.to_gql());
        }
        if !conditions.is_empty() {
            gql.push_str(" WHERE ");
            gql.push_str(&conditions.join(" AND "));
        }

        // RETURN clause.
        gql.push_str(" RETURN ");
        gql.push_str(&m.returns.join(", "));

        Ok(gql)
    }

    fn build_insert(&self, ins: &InsertQuery) -> crate::Result<String> {
        if ins.node.label.is_none() {
            return Err(Error::EmptyLabel);
        }
        Ok(format!("INSERT {}", ins.node.to_gql()))
    }

    fn build_match_insert(&self, mi: &MatchInsertQuery) -> crate::Result<String> {
        if mi.edge.edge_type.is_empty() {
            return Err(Error::EmptyEdgeType);
        }
        Ok(format!(
            "MATCH {}, {} INSERT {}{}{}",
            mi.from_node.to_gql(),
            mi.to_node.to_gql(),
            "(a)",
            mi.edge.to_gql(),
            "(b)"
        ))
    }

    fn build_match_set(&self, ms: &MatchSetQuery) -> crate::Result<String> {
        if ms.assignments.is_empty() {
            return Err(Error::MissingSet);
        }
        let sets: Vec<String> = ms
            .assignments
            .iter()
            .map(|(prop, param)| format!("{prop} = ${param}"))
            .collect();
        Ok(format!(
            "MATCH {} SET {}",
            ms.node.to_gql(),
            sets.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Match queries ────────────────────────────────────────────

    #[test]
    fn match_nodes_by_label() {
        let q = Query::match_nodes("Concept")
            .returning(&["n"])
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (n:Concept) WHERE n.retired_at IS NULL RETURN n"
        );
        assert!(q.params.is_empty());
    }

    #[test]
    fn match_nodes_with_return_columns() {
        let q = Query::match_nodes("Concept")
            .returning(&["n.canonical_id", "n.name"])
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (n:Concept) WHERE n.retired_at IS NULL RETURN n.canonical_id, n.name"
        );
    }

    #[test]
    fn match_nodes_include_retired() {
        let q = Query::match_nodes("Item")
            .include_retired()
            .returning(&["n"])
            .build()
            .unwrap();
        assert_eq!(q.gql, "MATCH (n:Item) RETURN n");
    }

    #[test]
    fn match_nodes_with_where() {
        let q = Query::match_nodes("Item")
            .include_retired()
            .where_expr(Expr::Gt("n.idx".into(), "threshold".into()))
            .returning(&["n"])
            .build()
            .unwrap();
        assert_eq!(q.gql, "MATCH (n:Item) WHERE n.idx > $threshold RETURN n");
    }

    #[test]
    fn match_nodes_count() {
        let q = Query::match_nodes("Item")
            .returning(&["count(n)"])
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (n:Item) WHERE n.retired_at IS NULL RETURN count(n)"
        );
    }

    #[test]
    fn match_by_canonical_id_basic() {
        let q = Query::match_by_canonical_id("c-001")
            .returning(&["n"])
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (n {canonical_id: $p0}) WHERE n.retired_at IS NULL RETURN n"
        );
        assert_eq!(q.params.get("p0"), Some(&Value::String("c-001".into())));
    }

    #[test]
    fn match_missing_return_is_error() {
        let result = Query::match_nodes("Item").build();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("RETURN"));
    }

    // ── Path traversal ───────────────────────────────────────────

    #[test]
    fn match_path_edge_traversal() {
        let q = Query::match_path("a", Some("Person"))
            .edge_to(None, "KNOWS")
            .node("b", None)
            .include_retired()
            .returning(&["a.name", "b.name"])
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (a:Person)-[:KNOWS]->(b) RETURN a.name, b.name"
        );
    }

    #[test]
    fn match_path_with_canonical_id_and_edge() {
        let q = Query::match_path_by_canonical_id("n", "c-1")
            .edge_to(Some("r"), "RELATED_TO")
            .node("t", None)
            .returning(&["t.canonical_id", "type(r)", "properties(r)"])
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (n {canonical_id: $p0})-[r:RELATED_TO]->(t) \
             WHERE n.retired_at IS NULL AND t.retired_at IS NULL \
             RETURN t.canonical_id, type(r), properties(r)"
        );
    }

    // ── Insert node ──────────────────────────────────────────────

    #[test]
    fn insert_node_basic() {
        let props = vec![
            ("canonical_id".to_owned(), Value::String("c-001".into())),
            ("title".to_owned(), Value::String("Rust".into())),
        ];
        let q = Query::insert_node("Concept", props).build().unwrap();
        assert_eq!(q.gql, "INSERT (:Concept {canonical_id: $p0, title: $p1})");
        assert_eq!(q.params.len(), 2);
        assert_eq!(q.params.get("p0"), Some(&Value::String("c-001".into())));
        assert_eq!(q.params.get("p1"), Some(&Value::String("Rust".into())));
    }

    // ── Insert edge ──────────────────────────────────────────────

    #[test]
    fn insert_edge_basic() {
        let q = Query::insert_edge("src-id", "tgt-id", "REFERENCES")
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (a {canonical_id: $p0}), (b {canonical_id: $p1}) \
             INSERT (a)-[:REFERENCES]->(b)"
        );
    }

    #[test]
    fn insert_edge_with_props() {
        let q = Query::insert_edge("src-id", "tgt-id", "LINKS_TO")
            .with_edge_props(vec![("weight".to_owned(), Value::Int64(42))])
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (a {canonical_id: $p0}), (b {canonical_id: $p1}) \
             INSERT (a)-[:LINKS_TO {weight: $p2}]->(b)"
        );
        assert_eq!(q.params.get("p2"), Some(&Value::Int64(42)));
    }

    // ── Match-set ────────────────────────────────────────────────

    #[test]
    fn match_set_basic() {
        let q = Query::match_set("c-001")
            .set("retired_at", Value::Int64(1_700_000_000_000))
            .build()
            .unwrap();
        assert_eq!(
            q.gql,
            "MATCH (n {canonical_id: $p0}) SET n.retired_at = $p1"
        );
        assert_eq!(q.params.get("p0"), Some(&Value::String("c-001".into())));
        assert_eq!(q.params.get("p1"), Some(&Value::Int64(1_700_000_000_000)));
    }

    #[test]
    fn match_set_missing_set_is_error() {
        let result = Query::match_set("c-001").build();
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("SET"));
    }

    // ── Raw passthrough ──────────────────────────────────────────

    #[test]
    fn raw_passthrough() {
        let q = Query::raw("MATCH (n) RETURN n").build().unwrap();
        assert_eq!(q.gql, "MATCH (n) RETURN n");
        assert!(q.params.is_empty());
    }
}

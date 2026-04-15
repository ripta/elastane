/// A node pattern in a GQL MATCH or INSERT clause.
///
/// Renders as `(var)`, `(var:Label)`, `(var {prop: $param})`,
/// `(var:Label {prop: $param})`, or `(:Label {prop: $param})` (anonymous).
#[derive(Debug, Clone)]
pub(crate) struct NodePattern {
    /// Variable name (e.g., "n", "a"). Empty string for anonymous nodes.
    pub var: String,
    /// Optional node label.
    pub label: Option<String>,
    /// Property constraints, mapping property names to parameter names.
    pub props: Vec<(String, String)>,
}

impl NodePattern {
    pub fn to_gql(&self) -> String {
        let mut s = String::from("(");
        s.push_str(&self.var);
        if let Some(label) = &self.label {
            s.push(':');
            s.push_str(label);
        }
        if !self.props.is_empty() {
            s.push_str(" {");
            for (i, (key, param)) in self.props.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(key);
                s.push_str(": $");
                s.push_str(param);
            }
            s.push('}');
        }
        s.push(')');
        s
    }
}

/// An edge pattern in a GQL MATCH clause.
///
/// Renders as `-[:Type]->`, `-[var:Type]->`, or `-[var:Type {prop: $param}]->`.
#[derive(Debug, Clone)]
pub(crate) struct EdgePattern {
    /// Optional variable name for the edge.
    pub var: Option<String>,
    /// Edge type (relationship label).
    pub edge_type: String,
    /// Property constraints on the edge.
    pub props: Vec<(String, String)>,
}

impl EdgePattern {
    pub fn to_gql(&self) -> String {
        let mut s = String::from("-[");
        if let Some(var) = &self.var {
            s.push_str(var);
        }
        s.push(':');
        s.push_str(&self.edge_type);
        if !self.props.is_empty() {
            s.push_str(" {");
            for (i, (key, param)) in self.props.iter().enumerate() {
                if i > 0 {
                    s.push_str(", ");
                }
                s.push_str(key);
                s.push_str(": $");
                s.push_str(param);
            }
            s.push('}');
        }
        s.push_str("]->");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_var_only() {
        let p = NodePattern {
            var: "n".into(),
            label: None,
            props: vec![],
        };
        assert_eq!(p.to_gql(), "(n)");
    }

    #[test]
    fn node_with_label() {
        let p = NodePattern {
            var: "n".into(),
            label: Some("Concept".into()),
            props: vec![],
        };
        assert_eq!(p.to_gql(), "(n:Concept)");
    }

    #[test]
    fn node_with_props() {
        let p = NodePattern {
            var: "n".into(),
            label: None,
            props: vec![("canonical_id".into(), "p0".into())],
        };
        assert_eq!(p.to_gql(), "(n {canonical_id: $p0})");
    }

    #[test]
    fn node_with_label_and_props() {
        let p = NodePattern {
            var: "n".into(),
            label: Some("Item".into()),
            props: vec![("name".into(), "p0".into())],
        };
        assert_eq!(p.to_gql(), "(n:Item {name: $p0})");
    }

    #[test]
    fn node_anonymous_with_label() {
        let p = NodePattern {
            var: String::new(),
            label: Some("Concept".into()),
            props: vec![("canonical_id".into(), "p0".into()), ("title".into(), "p1".into())],
        };
        assert_eq!(p.to_gql(), "(:Concept {canonical_id: $p0, title: $p1})");
    }

    #[test]
    fn edge_type_only() {
        let e = EdgePattern {
            var: None,
            edge_type: "KNOWS".into(),
            props: vec![],
        };
        assert_eq!(e.to_gql(), "-[:KNOWS]->");
    }

    #[test]
    fn edge_with_var() {
        let e = EdgePattern {
            var: Some("r".into()),
            edge_type: "RELATED_TO".into(),
            props: vec![],
        };
        assert_eq!(e.to_gql(), "-[r:RELATED_TO]->");
    }

    #[test]
    fn edge_with_props() {
        let e = EdgePattern {
            var: None,
            edge_type: "LINKS_TO".into(),
            props: vec![("weight".into(), "ep0".into())],
        };
        assert_eq!(e.to_gql(), "-[:LINKS_TO {weight: $ep0}]->");
    }
}

use thiserror::Error;

/// Alias for `Result<T, elastane_query::Error>`.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors produced by `elastane-query`.
#[derive(Debug, Error)]
pub enum Error {
    /// A node or edge label is empty.
    #[error("label must not be empty")]
    EmptyLabel,

    /// An edge type is empty.
    #[error("edge type must not be empty")]
    EmptyEdgeType,

    /// A MATCH query was built without a RETURN clause.
    #[error("match query requires a RETURN clause")]
    MissingReturn,

    /// A MATCH-SET query was built without any SET assignments.
    #[error("match-set query requires at least one SET assignment")]
    MissingSet,

    /// Generic query construction error.
    #[error("invalid query: {0}")]
    InvalidQuery(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_label_display() {
        assert_eq!(Error::EmptyLabel.to_string(), "label must not be empty");
    }

    #[test]
    fn empty_edge_type_display() {
        assert_eq!(
            Error::EmptyEdgeType.to_string(),
            "edge type must not be empty"
        );
    }

    #[test]
    fn missing_return_display() {
        assert_eq!(
            Error::MissingReturn.to_string(),
            "match query requires a RETURN clause"
        );
    }

    #[test]
    fn missing_set_display() {
        assert_eq!(
            Error::MissingSet.to_string(),
            "match-set query requires at least one SET assignment"
        );
    }

    #[test]
    fn invalid_query_display() {
        let err = Error::InvalidQuery("bad syntax".to_string());
        assert_eq!(err.to_string(), "invalid query: bad syntax");
    }
}

/// A WHERE clause expression for filtering query results.
#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    /// `<prop> IS NULL`
    IsNull(String),
    /// `<prop> IS NOT NULL`
    IsNotNull(String),
    /// `<prop> = <param>` (param is a `$pN` reference)
    Eq(String, String),
    /// `<prop> > <param>`
    Gt(String, String),
    /// `<prop> < <param>`
    Lt(String, String),
    /// `<left> AND <right>`
    And(Box<Expr>, Box<Expr>),
    /// `<left> OR <right>`
    Or(Box<Expr>, Box<Expr>),
}

impl Expr {
    /// Renders this expression as a GQL fragment.
    pub fn to_gql(&self) -> String {
        match self {
            Expr::IsNull(prop) => format!("{prop} IS NULL"),
            Expr::IsNotNull(prop) => format!("{prop} IS NOT NULL"),
            Expr::Eq(prop, param) => format!("{prop} = ${param}"),
            Expr::Gt(prop, param) => format!("{prop} > ${param}"),
            Expr::Lt(prop, param) => format!("{prop} < ${param}"),
            Expr::And(left, right) => format!("{} AND {}", left.to_gql(), right.to_gql()),
            Expr::Or(left, right) => format!("({} OR {})", left.to_gql(), right.to_gql()),
        }
    }

    /// Combines this expression with another via AND.
    pub fn and(self, other: Expr) -> Expr {
        Expr::And(Box::new(self), Box::new(other))
    }

    /// Combines this expression with another via OR.
    pub fn or(self, other: Expr) -> Expr {
        Expr::Or(Box::new(self), Box::new(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_null() {
        let expr = Expr::IsNull("n.retired_at".into());
        assert_eq!(expr.to_gql(), "n.retired_at IS NULL");
    }

    #[test]
    fn is_not_null() {
        let expr = Expr::IsNotNull("n.canonical_id".into());
        assert_eq!(expr.to_gql(), "n.canonical_id IS NOT NULL");
    }

    #[test]
    fn eq() {
        let expr = Expr::Eq("n.name".into(), "p0".into());
        assert_eq!(expr.to_gql(), "n.name = $p0");
    }

    #[test]
    fn gt() {
        let expr = Expr::Gt("n.idx".into(), "p0".into());
        assert_eq!(expr.to_gql(), "n.idx > $p0");
    }

    #[test]
    fn lt() {
        let expr = Expr::Lt("n.idx".into(), "p0".into());
        assert_eq!(expr.to_gql(), "n.idx < $p0");
    }

    #[test]
    fn and_combination() {
        let expr = Expr::IsNotNull("n.canonical_id".into()).and(Expr::IsNull("n.retired_at".into()));
        assert_eq!(
            expr.to_gql(),
            "n.canonical_id IS NOT NULL AND n.retired_at IS NULL"
        );
    }

    #[test]
    fn or_combination() {
        let expr = Expr::Eq("n.name".into(), "p0".into()).or(Expr::Eq("n.title".into(), "p1".into()));
        assert_eq!(expr.to_gql(), "(n.name = $p0 OR n.title = $p1)");
    }

    #[test]
    fn nested_and_or() {
        let expr = Expr::IsNull("n.retired_at".into())
            .and(Expr::Eq("n.name".into(), "p0".into()).or(Expr::Eq("n.title".into(), "p1".into())));
        assert_eq!(
            expr.to_gql(),
            "n.retired_at IS NULL AND (n.name = $p0 OR n.title = $p1)"
        );
    }
}

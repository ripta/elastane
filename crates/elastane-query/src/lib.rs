//! Typed query builder for generating GQL (Grafeo Query Language) strings.
//!
//! This crate provides a builder API that generates GQL queries and parameter
//! maps, suitable for use with [`Layer::execute_query_with_params`] or
//! [`LayerStack::query`]. It covers common query patterns while raw GQL
//! passthrough remains available via [`Query::raw`].

mod error;
mod expr;
mod pattern;
mod query;

pub use error::{Error, Result};
pub use expr::Expr;
pub use query::{BuiltQuery, Query};

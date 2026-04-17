//! Layer implementations for the elastane layered knowledge system.
//!
//! This crate provides concrete [`Layer`](elastane_core::Layer) implementations
//! backed by [Grafeo](grafeo) databases.
//!
//! - [`SeparateDbLayer`] — the recommended implementation. Each layer owns a
//!   dedicated database, giving natural isolation for search and index APIs.
//! - [`NamedGraphLayer`] — **deprecated**. Shares a single database across
//!   layers via named graphs. Use [`SeparateDbLayer`] for new code.

mod error;
mod named_graph_layer;
mod separate_db_layer;

pub use error::{Error, Result};
#[allow(deprecated)]
pub use named_graph_layer::NamedGraphLayer;
pub use separate_db_layer::SeparateDbLayer;

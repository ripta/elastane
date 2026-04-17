//! Layer implementations for the elastane layered knowledge system.
//!
//! This crate provides concrete [`Layer`](elastane_core::Layer) implementations
//! backed by Grafeo named graphs.

mod error;
mod named_graph_layer;
mod separate_db_layer;

pub use error::{Error, Result};
pub use named_graph_layer::NamedGraphLayer;
pub use separate_db_layer::SeparateDbLayer;

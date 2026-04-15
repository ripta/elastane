//! Timeline and changelog infrastructure for the elastane layered knowledge system.
//!
//! This crate builds on Grafeo's CDC (Change Data Capture) to provide a
//! queryable audit trail of all mutations across layers.

mod epoch_map;
mod error;

pub use epoch_map::EpochTimestampMap;
pub use error::{Error, Result};

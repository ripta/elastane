mod database_manager;
mod error;
mod layer_stack;
pub mod reembed;
mod sync;

pub use database_manager::DatabaseManager;
pub use error::{Error, Result};
#[doc(hidden)]
pub use layer_stack::{LayerSearchResult, fuse_cross_layer};
pub use layer_stack::{LayerStack, UpsertOutcome};
pub use sync::{
    SyncConflictStrategy, SyncEndpoint, SyncMode, SyncOptions, SyncReport, SyncRequest, lookup_sync_cursor,
    sync_layers, sync_local_layers,
};

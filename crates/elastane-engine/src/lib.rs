mod database_manager;
mod error;
mod layer_stack;
pub mod re_embed;
mod sync;

pub use database_manager::DatabaseManager;
pub use error::{Error, Result};
pub use layer_stack::LayerStack;
#[doc(hidden)]
pub use layer_stack::{LayerSearchResult, fuse_cross_layer};
pub use sync::{
    SyncConflictStrategy, SyncEndpoint, SyncMode, SyncOptions, SyncReport, SyncRequest, lookup_sync_cursor,
    sync_layers, sync_local_layers,
};

//! External consumers must not be able to construct a `LayerRegistry`
//! from a filesystem path. Only `elastane_engine::DatabaseManager` may
//! do so, after acquiring the project advisory lock. This file is
//! expected to fail to compile; the failure reason is pinned in the
//! sibling `.stderr` file.

use std::path::Path;

use elastane_core::LayerRegistry;

fn main() {
    let _ = LayerRegistry::open(Path::new("/tmp/example"));
}

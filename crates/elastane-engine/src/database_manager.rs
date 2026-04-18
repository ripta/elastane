use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use fs2::FileExt;
use grafeo::GrafeoDB;

use elastane_core::LayerId;

use crate::error::{Error, Result};

/// The filename used for the advisory lock within the project database directory.
const LOCK_FILENAME: &str = ".lock";

/// The filename used for the timeline database.
const TIMELINE_FILENAME: &str = "_timeline.db";

/// Manages the lifecycle of per-layer and timeline [`GrafeoDB`] instances.
///
/// `DatabaseManager` creates the project database directory, opens per-layer
/// databases eagerly, and holds an advisory file lock to prevent multi-process
/// corruption.
///
/// Each layer's database is stored at `{base_dir}/{layer_id}.db`. The timeline
/// database is stored at `{base_dir}/_timeline.db`.
pub struct DatabaseManager {
    base_dir: PathBuf,
    _lock_file: File,
    databases: HashMap<String, Arc<GrafeoDB>>,
    timeline_db: Option<Arc<GrafeoDB>>,
}

impl DatabaseManager {
    /// Opens (or creates) the project database directory and acquires an
    /// advisory file lock.
    ///
    /// Returns an error if the directory cannot be created or the lock is
    /// already held by another process.
    pub fn open(base_dir: &Path) -> Result<Self> {
        fs::create_dir_all(base_dir).map_err(|e| Error::DirectoryCreationFailed {
            path: base_dir.display().to_string(),
            reason: e.to_string(),
        })?;

        let lock_path = base_dir.join(LOCK_FILENAME);
        let lock_file = File::create(&lock_path).map_err(|e| Error::LockAcquisitionFailed {
            path: lock_path.display().to_string(),
            reason: e.to_string(),
        })?;

        lock_file
            .try_lock_exclusive()
            .map_err(|e| Error::LockAcquisitionFailed {
                path: lock_path.display().to_string(),
                reason: e.to_string(),
            })?;

        Ok(Self {
            base_dir: base_dir.to_path_buf(),
            _lock_file: lock_file,
            databases: HashMap::new(),
            timeline_db: None,
        })
    }

    /// Opens a layer database at `{base_dir}/{id}.db` and registers it.
    ///
    /// Returns an error if the layer is already managed or the database cannot
    /// be opened.
    pub fn open_layer(&mut self, id: &LayerId) -> Result<Arc<GrafeoDB>> {
        let key = id.as_str().to_owned();
        if self.databases.contains_key(&key) {
            return Err(Error::LayerAlreadyExists { id: key });
        }

        let db = self.open_db(&format!("{}.db", id.as_str()))?;
        self.databases.insert(key, Arc::clone(&db));
        Ok(db)
    }

    /// Returns the database for a managed layer, or `None` if not yet opened.
    pub fn get_layer(&self, id: &LayerId) -> Option<Arc<GrafeoDB>> {
        self.databases.get(id.as_str()).cloned()
    }

    /// Returns the database for a managed layer, opening it if necessary.
    pub fn get_or_open_layer(&mut self, id: &LayerId) -> Result<Arc<GrafeoDB>> {
        if let Some(db) = self.databases.get(id.as_str()) {
            return Ok(Arc::clone(db));
        }
        self.open_layer(id)
    }

    /// Opens the timeline database at `{base_dir}/_timeline.db`.
    ///
    /// Returns an error if the database cannot be opened. If the timeline
    /// database is already open, returns the existing instance.
    pub fn open_timeline(&mut self) -> Result<Arc<GrafeoDB>> {
        if let Some(ref db) = self.timeline_db {
            return Ok(Arc::clone(db));
        }

        let db = self.open_db(TIMELINE_FILENAME)?;
        self.timeline_db = Some(Arc::clone(&db));
        Ok(db)
    }

    /// Returns the timeline database, or `None` if not yet opened.
    pub fn get_timeline(&self) -> Option<Arc<GrafeoDB>> {
        self.timeline_db.clone()
    }

    /// Returns the IDs of all managed layer databases.
    pub fn layer_ids(&self) -> Vec<&str> {
        let mut ids: Vec<&str> = self.databases.keys().map(|s| s.as_str()).collect();
        ids.sort();
        ids
    }

    /// Returns the base directory managed by this `DatabaseManager`.
    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    fn open_db(&self, filename: &str) -> Result<Arc<GrafeoDB>> {
        let db_path = self.base_dir.join(filename);
        let db = GrafeoDB::open(&db_path).map_err(|e| Error::DatabaseOpenFailed {
            path: db_path.display().to_string(),
            reason: e.to_string(),
        })?;
        Ok(Arc::new(db))
    }
}

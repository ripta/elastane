//! `elastane backup` — produce a verified `.tar.zst` snapshot of a slug
//! directory.
//!
//! This is a **cold** backup: the command acquires the project advisory lock
//! via [`DatabaseManager::open_locked`], which opens only the registry and
//! leaves every per-layer / timeline `.db` WAL-directory untouched on disk. A
//! copy taken while the lock is held recovers cleanly on restore because
//! Grafeo replays each database's WAL on `open()`. If a server holds the lock,
//! the open fails loudly with [`CliError::LocalDbLocked`].
//!
//! The archive carries a top-level `elastane-backup.toml` manifest (format
//! version, source slug, elastane version, timestamp, per-member SHA-256
//! checksums, and per-database rollup digests) plus an
//! `elastane-backup.toml.sha256` sidecar holding a plain checksum of the
//! manifest bytes. The sidecar detects accidental corruption of the manifest
//! itself; tamper-resistance and authenticity are deliberately left to an
//! external layer. The staged archive is re-read and every member checksum
//! re-verified before the partial file is renamed into place, so a
//! verification failure never leaves a usable partial archive behind.
//!
//! The manifest types and the read/verify helpers are `pub(crate)` so the
//! later `restore`, `backup inspect`, and `backup diff` commands can reuse
//! them.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Subcommand;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use elastane_engine::DatabaseManager;

use crate::{CliError, CliResult, instance, transport};

/// `elastane backup` subcommands.
#[derive(Debug, Subcommand)]
pub(crate) enum BackupAction {
    /// Produce a verified `.tar.zst` backup of a local database.
    Create {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        name: String,

        /// Output archive path (`.tar.zst`).
        output: PathBuf,

        /// Overwrite an existing output archive.
        #[arg(long)]
        force: bool,
    },

    /// Print an archive's manifest without extracting it.
    Inspect {
        /// Backup archive path (`.tar.zst`).
        archive: PathBuf,

        /// Recompute every member's SHA-256 against the manifest (no writes).
        #[arg(long)]
        verify: bool,
    },
}

/// Current backup envelope/manifest schema version. Bumped only on
/// incompatible changes; additive changes ride this version.
pub(crate) const BACKUP_FORMAT_VERSION: u32 = 1;

/// Top-level manifest member name inside the archive.
pub(crate) const MANIFEST_NAME: &str = "elastane-backup.toml";
/// Sidecar holding the plain SHA-256 of the manifest bytes.
pub(crate) const MANIFEST_SHA_NAME: &str = "elastane-backup.toml.sha256";
/// Archive prefix under which the slug directory contents are stored.
pub(crate) const DATA_PREFIX: &str = "data/";

/// Runtime advisory lock filename; excluded from the archive (process state,
/// meaningless to restore).
const LOCK_FILENAME: &str = ".lock";

/// The top-level backup manifest, serialized as `elastane-backup.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BackupManifest {
    /// Envelope schema version (see [`BACKUP_FORMAT_VERSION`]).
    pub(crate) format_version: u32,
    /// Slug the backup was taken from (the data-directory name).
    pub(crate) source_slug: String,
    /// Elastane version that produced the backup (informational).
    pub(crate) elastane_version: String,
    /// Backup creation time, seconds since the Unix epoch.
    pub(crate) created_at_unix: i64,
    /// Registered layers, for inspection and manifest-level diff.
    pub(crate) layers: Vec<ManifestLayer>,
    /// Every archived file with its SHA-256 and size.
    pub(crate) members: Vec<ManifestMember>,
    /// Per-database rollup digests, keyed by the top-level directory name
    /// (`_registry.db`, `_timeline.db`, `{md5}.db`).
    pub(crate) databases: BTreeMap<String, DatabaseRollup>,
}

/// Registry metadata for one layer, copied into the manifest.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ManifestLayer {
    pub(crate) layer_id: String,
    pub(crate) name: String,
    pub(crate) tier: String,
    pub(crate) created_at: i64,
    pub(crate) filename: String,
    #[serde(default)]
    pub(crate) selectors: BTreeMap<String, String>,
}

/// One archived file, recorded relative to the slug directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ManifestMember {
    /// Path relative to the slug directory (e.g. `_registry.db/data-0`).
    pub(crate) path: String,
    pub(crate) sha256: String,
    pub(crate) size: u64,
}

/// A per-database rollup digest, derived from that database's members.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DatabaseRollup {
    pub(crate) rollup_sha256: String,
    pub(crate) size: u64,
}

/// Create a `.tar.zst` backup of `slug` at `output`.
pub(crate) fn create_backup(slug: &str, output: &Path, force: bool) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(slug);

    // Acquire the advisory lock and read the registry. `open_locked` opens
    // only `_registry.db` (recovering it to a consistent state); it does not
    // touch the per-layer or timeline databases, so their on-disk bytes stay
    // exactly as they were when the lock was taken.
    let manager = DatabaseManager::open_locked(&db_dir).map_err(transport::map_local_open_error)?;
    let registry = manager.registry().ok_or_else(|| CliError::Backup {
        reason: format!("database `{}` has no registry to back up", db_dir.display()),
    })?;
    let layers: Vec<ManifestLayer> = registry
        .list_layers()?
        .into_iter()
        .map(|reg| ManifestLayer {
            layer_id: reg.layer_id.as_str().to_owned(),
            name: reg.name,
            tier: reg.tier.as_str().to_owned(),
            created_at: reg.created_at,
            filename: reg.filename,
            selectors: reg.selectors,
        })
        .collect();

    // Enumerate every file in the slug directory except the runtime lock.
    let mut relpaths = Vec::new();
    collect_files(&db_dir, &db_dir, &mut relpaths)?;
    relpaths.sort();

    let total_size: u64 = relpaths
        .iter()
        .map(|rel| file_len(&db_dir.join(rel)))
        .sum::<CliResult<u64>>()?;

    // Refuse to clobber an existing archive without --force.
    if output.exists() && !force {
        return Err(CliError::Backup {
            reason: format!(
                "output `{}` already exists; pass --force to overwrite",
                output.display()
            ),
        });
    }

    // Pre-flight free-space check: require ~2x the slug size on the target
    // filesystem (staging headroom), refusing loudly if it is short.
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let available = fs2::available_space(parent).map_err(|e| CliError::Backup {
        reason: format!("failed to check free space at `{}`: {e}", parent.display()),
    })?;
    let needed = total_size.saturating_mul(2);
    if available < needed {
        return Err(CliError::Backup {
            reason: format!(
                "insufficient free space at `{}`: need ~{needed} bytes (2x the {total_size}-byte slug), have {available}",
                parent.display()
            ),
        });
    }

    let created_at_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // Stage to a sibling `.partial`, write, verify, then rename into place.
    let staged = partial_path(output);
    let result = write_archive(
        &db_dir,
        &relpaths,
        &staged,
        BackupManifest {
            format_version: BACKUP_FORMAT_VERSION,
            source_slug: slug.to_owned(),
            elastane_version: env!("CARGO_PKG_VERSION").to_owned(),
            created_at_unix,
            layers,
            members: Vec::new(), // filled in by write_archive
            databases: BTreeMap::new(),
        },
    )
    .and_then(|_| verify_archive(&staged));

    match result {
        Ok(()) => {
            fs::rename(&staged, output).map_err(|e| CliError::Backup {
                reason: format!("failed to finalize archive `{}`: {e}", output.display()),
            })?;
            println!("backup written to {} ({} files)", output.display(), relpaths.len());
            Ok(())
        }
        Err(e) => {
            // Never leave a partial archive behind on failure.
            let _ = fs::remove_file(&staged);
            Err(e)
        }
    }
}

/// Recursively collect file paths under `root`, relative to `base`, skipping
/// the runtime `.lock` at the top level.
fn collect_files(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> CliResult<()> {
    let entries = fs::read_dir(dir).map_err(|e| CliError::Backup {
        reason: format!("failed to read `{}`: {e}", dir.display()),
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| CliError::Backup {
            reason: format!("failed to read entry under `{}`: {e}", dir.display()),
        })?;
        let path = entry.path();
        if dir == base && path.file_name().map(|n| n == LOCK_FILENAME).unwrap_or(false) {
            continue;
        }
        let file_type = entry.file_type().map_err(|e| CliError::Backup {
            reason: format!("failed to stat `{}`: {e}", path.display()),
        })?;
        if file_type.is_dir() {
            collect_files(base, &path, out)?;
        } else {
            let rel = path.strip_prefix(base).map_err(|_| CliError::Backup {
                reason: format!("path `{}` escaped slug directory `{}`", path.display(), base.display()),
            })?;
            out.push(rel.to_path_buf());
        }
    }
    Ok(())
}

fn file_len(path: &Path) -> CliResult<u64> {
    Ok(fs::metadata(path)
        .map_err(|e| CliError::Backup {
            reason: format!("failed to stat `{}`: {e}", path.display()),
        })?
        .len())
}

/// Write the staged `.tar.zst`, filling `manifest.members` and
/// `manifest.databases` from the files streamed in, then appending the
/// manifest and its checksum sidecar as top-level members.
fn write_archive(db_dir: &Path, relpaths: &[PathBuf], staged: &Path, mut manifest: BackupManifest) -> CliResult<()> {
    let file = File::create(staged).map_err(|e| CliError::Backup {
        reason: format!("failed to create `{}`: {e}", staged.display()),
    })?;
    let encoder = zstd::Encoder::new(file, 0).map_err(io_err("initialize zstd encoder"))?;
    let mut builder = tar::Builder::new(encoder);

    for rel in relpaths {
        let abs = db_dir.join(rel);
        let size = file_len(&abs)?;
        let rel_str = path_to_archive_str(rel);
        let archive_path = format!("{DATA_PREFIX}{rel_str}");

        let src = File::open(&abs).map_err(|e| CliError::Backup {
            reason: format!("failed to open `{}`: {e}", abs.display()),
        })?;
        let mut hasher = Sha256::new();
        let reader = HashingReader {
            inner: src,
            hasher: &mut hasher,
        };
        let mut header = tar::Header::new_gnu();
        header.set_size(size);
        header.set_mode(0o644);
        header.set_cksum();
        builder
            .append_data(&mut header, &archive_path, reader)
            .map_err(io_err("write archive member"))?;

        manifest.members.push(ManifestMember {
            path: rel_str,
            sha256: to_hex(&hasher.finalize()),
            size,
        });
    }

    manifest.databases = rollups(&manifest.members);

    let manifest_toml = toml::to_string_pretty(&manifest).map_err(|e| CliError::Backup {
        reason: format!("failed to serialize manifest: {e}"),
    })?;
    let manifest_bytes = manifest_toml.into_bytes();
    let manifest_sha = to_hex(&Sha256::digest(&manifest_bytes));

    append_bytes(&mut builder, MANIFEST_NAME, &manifest_bytes)?;
    append_bytes(&mut builder, MANIFEST_SHA_NAME, format!("{manifest_sha}\n").as_bytes())?;

    let encoder = builder.into_inner().map_err(io_err("finish tar"))?;
    let file = encoder.finish().map_err(io_err("finish zstd stream"))?;
    file.sync_all().map_err(io_err("sync archive"))?;
    Ok(())
}

/// Append in-memory `bytes` as a top-level archive member named `name`.
fn append_bytes<W: std::io::Write>(builder: &mut tar::Builder<W>, name: &str, bytes: &[u8]) -> CliResult<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(bytes.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder
        .append_data(&mut header, name, bytes)
        .map_err(io_err("write manifest member"))
}

/// Group members by their top-level directory and derive a rollup digest
/// (SHA-256 over the sorted `path:hash` lines) plus a total size for each.
fn rollups(members: &[ManifestMember]) -> BTreeMap<String, DatabaseRollup> {
    let mut grouped: BTreeMap<String, Vec<&ManifestMember>> = BTreeMap::new();
    for m in members {
        let key = m.path.split('/').next().unwrap_or(m.path.as_str()).to_owned();
        grouped.entry(key).or_default().push(m);
    }
    let mut out = BTreeMap::new();
    for (key, mut group) in grouped {
        group.sort_by(|a, b| a.path.cmp(&b.path));
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        for m in &group {
            hasher.update(m.path.as_bytes());
            hasher.update(b":");
            hasher.update(m.sha256.as_bytes());
            hasher.update(b"\n");
            size += m.size;
        }
        out.insert(
            key,
            DatabaseRollup {
                rollup_sha256: to_hex(&hasher.finalize()),
                size,
            },
        );
    }
    out
}

/// Re-read the staged archive and verify every member against the manifest it
/// carries, plus the manifest self-checksum sidecar. Returns an error (and
/// thus aborts finalization) on any mismatch or missing member.
pub(crate) fn verify_archive(archive: &Path) -> CliResult<()> {
    let file = File::open(archive).map_err(|e| CliError::Backup {
        reason: format!("failed to reopen staged archive `{}`: {e}", archive.display()),
    })?;
    let decoder = zstd::Decoder::new(file).map_err(io_err("initialize zstd decoder"))?;
    let mut tar = tar::Archive::new(decoder);

    let mut seen: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut sidecar_sha: Option<String> = None;

    let entries = tar.entries().map_err(io_err("read archive entries"))?;
    for entry in entries {
        let mut entry = entry.map_err(io_err("read archive entry"))?;
        let path = entry
            .path()
            .map_err(io_err("read entry path"))?
            .to_string_lossy()
            .into_owned();
        if path == MANIFEST_NAME {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(io_err("read manifest member"))?;
            manifest_bytes = Some(buf);
        } else if path == MANIFEST_SHA_NAME {
            let mut s = String::new();
            entry.read_to_string(&mut s).map_err(io_err("read manifest checksum"))?;
            sidecar_sha = Some(s.trim().to_owned());
        } else if let Some(rel) = path.strip_prefix(DATA_PREFIX) {
            let (sha, size) = hash_entry(&mut entry)?;
            seen.insert(rel.to_owned(), (sha, size));
        } else {
            return Err(CliError::Backup {
                reason: format!("unexpected archive member `{path}`"),
            });
        }
    }

    let manifest_bytes = manifest_bytes.ok_or_else(|| CliError::Backup {
        reason: format!("archive `{}` is missing its manifest", archive.display()),
    })?;
    let sidecar_sha = sidecar_sha.ok_or_else(|| CliError::Backup {
        reason: format!("archive `{}` is missing its manifest checksum", archive.display()),
    })?;
    let actual_manifest_sha = to_hex(&Sha256::digest(&manifest_bytes));
    if actual_manifest_sha != sidecar_sha {
        return Err(CliError::Backup {
            reason: "manifest checksum does not match the manifest contents".to_owned(),
        });
    }

    let manifest: BackupManifest =
        toml::from_str(&String::from_utf8_lossy(&manifest_bytes)).map_err(|e| CliError::Backup {
            reason: format!("failed to parse archive manifest: {e}"),
        })?;

    if manifest.members.len() != seen.len() {
        return Err(CliError::Backup {
            reason: format!(
                "archive member count mismatch: manifest lists {}, archive contains {}",
                manifest.members.len(),
                seen.len()
            ),
        });
    }
    for member in &manifest.members {
        match seen.get(&member.path) {
            None => {
                return Err(CliError::Backup {
                    reason: format!("manifest member `{}` is absent from the archive", member.path),
                });
            }
            Some((sha, size)) => {
                if sha != &member.sha256 || size != &member.size {
                    return Err(CliError::Backup {
                        reason: format!("checksum or size mismatch for `{}`", member.path),
                    });
                }
            }
        }
    }
    Ok(())
}

/// Read and parse the manifest carried by `archive`, validating its
/// self-checksum sidecar against the manifest bytes. Does not extract or verify
/// the data members — use [`verify_archive`] for that. Shared by `restore`,
/// `backup inspect`, and `backup diff`.
pub(crate) fn read_manifest(archive: &Path) -> CliResult<BackupManifest> {
    let file = File::open(archive).map_err(|e| CliError::Backup {
        reason: format!("failed to open archive `{}`: {e}", archive.display()),
    })?;
    let decoder = zstd::Decoder::new(file).map_err(io_err("initialize zstd decoder"))?;
    let mut tar = tar::Archive::new(decoder);

    let mut manifest_bytes: Option<Vec<u8>> = None;
    let mut sidecar_sha: Option<String> = None;

    let entries = tar.entries().map_err(io_err("read archive entries"))?;
    for entry in entries {
        let mut entry = entry.map_err(io_err("read archive entry"))?;
        let path = entry
            .path()
            .map_err(io_err("read entry path"))?
            .to_string_lossy()
            .into_owned();
        if path == MANIFEST_NAME {
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf).map_err(io_err("read manifest member"))?;
            manifest_bytes = Some(buf);
        } else if path == MANIFEST_SHA_NAME {
            let mut s = String::new();
            entry.read_to_string(&mut s).map_err(io_err("read manifest checksum"))?;
            sidecar_sha = Some(s.trim().to_owned());
        }
        // Data members are skipped without reading their bodies; stop as soon
        // as both manifest members are in hand.
        if manifest_bytes.is_some() && sidecar_sha.is_some() {
            break;
        }
    }

    let manifest_bytes = manifest_bytes.ok_or_else(|| CliError::Backup {
        reason: format!("archive `{}` is missing its manifest", archive.display()),
    })?;
    let sidecar_sha = sidecar_sha.ok_or_else(|| CliError::Backup {
        reason: format!("archive `{}` is missing its manifest checksum", archive.display()),
    })?;
    let actual_manifest_sha = to_hex(&Sha256::digest(&manifest_bytes));
    if actual_manifest_sha != sidecar_sha {
        return Err(CliError::Backup {
            reason: "manifest checksum does not match the manifest contents".to_owned(),
        });
    }

    toml::from_str(&String::from_utf8_lossy(&manifest_bytes)).map_err(|e| CliError::Backup {
        reason: format!("failed to parse archive manifest: {e}"),
    })
}

/// Enforce the envelope version policy: refuse a manifest newer than this
/// binary understands; warn (on stderr) on an older but still readable version.
/// `mk_err` wraps the refusal message so each caller keeps its own error variant
/// (`restore` and `inspect`/`diff` differ). Shared by `restore` and `inspect`.
pub(crate) fn check_format_version<F>(manifest: &BackupManifest, mk_err: F) -> CliResult<()>
where
    F: FnOnce(String) -> CliError,
{
    let supported = BACKUP_FORMAT_VERSION;
    if manifest.format_version > supported {
        return Err(mk_err(format!(
            "archive format version {} is newer than this binary supports ({supported}); upgrade elastane to read it",
            manifest.format_version
        )));
    }
    if manifest.format_version < supported {
        eprintln!(
            "warning: archive format version {} is older than the current version ({supported}); reading anyway",
            manifest.format_version
        );
    }
    Ok(())
}

/// Print the manifest carried by `archive` without extracting it. With `verify`,
/// recompute every member's SHA-256 against the manifest first (no writes); a
/// mismatch aborts loudly via [`verify_archive`].
pub(crate) fn inspect(archive: &Path, verify: bool) -> CliResult<()> {
    let manifest = read_manifest(archive)?;
    check_format_version(&manifest, |reason| CliError::Backup { reason })?;

    println!("archive:          {}", archive.display());
    println!("format version:   {}", manifest.format_version);
    println!("source slug:      {}", manifest.source_slug);
    println!("elastane version: {}", manifest.elastane_version);
    println!("created at (unix): {}", manifest.created_at_unix);
    println!("members:          {}", manifest.members.len());

    println!();
    if manifest.layers.is_empty() {
        println!("No layers registered.");
    } else {
        println!("{:<20} {:<16} {:<12}", "Layer ID", "Name", "Tier");
        for layer in &manifest.layers {
            println!("{:<20} {:<16} {:<12}", layer.layer_id, layer.name, layer.tier);
        }
    }

    println!();
    println!("{:<24} {:>14}", "Database", "Size (bytes)");
    for (name, rollup) in &manifest.databases {
        println!("{name:<24} {:>14}", rollup.size);
    }

    if verify {
        verify_archive(archive)?;
        println!();
        println!("verified: {} members intact", manifest.members.len());
    }

    Ok(())
}

/// Stream a tar entry through SHA-256, returning the hex digest and byte count.
fn hash_entry<R: Read>(entry: &mut R) -> CliResult<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = entry.read(&mut buf).map_err(io_err("read archive member"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    Ok((to_hex(&hasher.finalize()), size))
}

/// A `Read` adapter that feeds every byte read into a SHA-256 hasher.
struct HashingReader<'a, R> {
    inner: R,
    hasher: &'a mut Sha256,
}

impl<R: Read> Read for HashingReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}

/// `<output>` → `<output>.partial`.
pub(crate) fn partial_path(output: &Path) -> PathBuf {
    let mut s = output.as_os_str().to_owned();
    s.push(".partial");
    PathBuf::from(s)
}

/// Render a relative path as a forward-slash archive path.
fn path_to_archive_str(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Lowercase hex encoding of a byte slice.
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Build an `io::Error` → `CliError::Backup` mapper with a contextual label.
fn io_err(context: &'static str) -> impl Fn(std::io::Error) -> CliError {
    move |e| CliError::Backup {
        reason: format!("{context}: {e}"),
    }
}

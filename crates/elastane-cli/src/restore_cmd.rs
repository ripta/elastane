//! `elastane restore` — consume a verified `.tar.zst` backup produced by
//! `elastane backup`.
//!
//! Restore is the cold counterpart to backup. It verifies the whole archive —
//! the manifest self-checksum and every per-member SHA-256 — *before* writing
//! anything, so a corrupt archive never produces a partial restore. The target
//! advisory lock is acquired via [`DatabaseManager::open`] (which creates the
//! slug directory and `.lock` without requiring an initialized registry); if a
//! server holds the lock the open fails loudly with [`CliError::LocalDbLocked`].
//!
//! By default the backup is restored in place under its original slug. A
//! `--target-slug` restores under a different data-directory name; nothing
//! slug-specific is rewritten because the registry keys layers on
//! `md5(layer_id)`, not the slug, so `_registry.db` travels with the directory
//! unchanged. A non-empty target is refused unless `--force` is passed.
//!
//! Extraction stages into a sibling `<target>.partial` directory and only swaps
//! the verified contents into the target after the full archive has been
//! written and re-hashed, mirroring backup's stage-then-finalize discipline.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use sha2::{Digest, Sha256};

use elastane_engine::DatabaseManager;

use crate::backup_cmd::{self, BackupManifest, ManifestMember};
use crate::{CliError, CliResult, instance, transport};

/// Runtime advisory lock filename; created by [`DatabaseManager::open`] and
/// never overwritten by a restore.
const LOCK_FILENAME: &str = ".lock";

/// Restore a slug from a Grafeo backup chain to a consistent round.
///
/// The cold counterpart to `backup full` / `backup incremental`. Reads the
/// chain manifest at `backup_root`, restores each database to the per-database
/// epoch recorded for the chosen round (the latest round when `round` is
/// `None`), and swaps the reconstructed `.grafeo` files into the slug. The
/// target slug defaults to the chain's recorded source slug; `--target-slug`
/// restores under a different name. A non-empty target is refused without
/// `force`, and the engine acquires the target advisory lock (refusing loudly
/// if a server holds it).
pub(crate) fn restore_chain(
    backup_root: &Path,
    round: Option<u64>,
    target_slug: Option<String>,
    force: bool,
) -> CliResult<()> {
    let manifest = elastane_engine::read_chain_manifest(backup_root)
        .map_err(transport::map_local_open_error)?
        .ok_or_else(|| CliError::Restore {
            reason: format!("no backup chain found at `{}`", backup_root.display()),
        })?;
    let slug = target_slug.unwrap_or_else(|| manifest.source_slug.clone());
    let target_dir = instance::resolve_local_db_dir(&slug);

    let report = elastane_engine::restore_chain_to_round(backup_root, round, &target_dir, force)
        .map_err(transport::map_local_open_error)?;

    println!(
        "restored slug `{slug}` to round {} ({} database(s))",
        report.round, report.databases_restored
    );
    Ok(())
}

/// Restore the backup at `archive` into a local slug directory.
pub(crate) fn restore(archive: &Path, target_slug: Option<String>, force: bool) -> CliResult<()> {
    // Read the manifest first so we can enforce the version policy and resolve
    // the target before doing the heavier full verification.
    let manifest = backup_cmd::read_manifest(archive)?;
    backup_cmd::check_format_version(&manifest, |reason| CliError::Restore { reason })?;

    // Verify the entire archive — manifest self-checksum plus every per-member
    // SHA-256 — before a single byte is written to disk. A failure here aborts
    // with nothing written.
    backup_cmd::verify_archive(archive)?;

    let slug = target_slug.unwrap_or_else(|| manifest.source_slug.clone());
    let target_dir = instance::resolve_local_db_dir(&slug);

    // Acquire the target advisory lock. `open` creates the directory and the
    // `.lock` file and holds the lock for the lifetime of `manager`; it does
    // not require an initialized registry, so a fresh-restore target works.
    let manager = DatabaseManager::open(&target_dir).map_err(transport::map_local_open_error)?;

    // Refuse to clobber a non-empty target without --force. The `.lock` we just
    // created does not count as content.
    if !force && target_has_data(&target_dir)? {
        return Err(CliError::Restore {
            reason: format!(
                "target directory `{}` is not empty; pass --force to overwrite",
                target_dir.display()
            ),
        });
    }

    // Stage into a sibling `.partial` directory, re-hashing each member as it is
    // written. Nothing in the real target is touched until staging fully
    // succeeds, so a mid-extraction failure leaves the existing data intact.
    let staging = backup_cmd::partial_path(&target_dir);
    if staging.exists() {
        fs::remove_dir_all(&staging).map_err(restore_err(format!("clear stale staging `{}`", staging.display())))?;
    }

    let result = extract_to_staging(archive, &staging, &manifest).and_then(|count| {
        finalize_into_target(&target_dir, &staging)?;
        Ok(count)
    });

    match result {
        Ok(count) => {
            println!("restored `{slug}` to {} ({count} files)", target_dir.display());
            drop(manager);
            Ok(())
        }
        Err(e) => {
            let _ = fs::remove_dir_all(&staging);
            Err(e)
        }
    }
}

/// Whether `dir` holds any entry other than the runtime `.lock`.
fn target_has_data(dir: &Path) -> CliResult<bool> {
    let entries = fs::read_dir(dir).map_err(restore_err(format!("read target `{}`", dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(restore_err(format!("read entry under `{}`", dir.display())))?;
        if entry.file_name() != LOCK_FILENAME {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Extract every `data/` member of `archive` into `staging`, re-hashing each
/// against the manifest. Returns the number of members written. Any checksum or
/// size mismatch, or a missing/extra member, is an error (caller removes the
/// staging directory).
fn extract_to_staging(archive: &Path, staging: &Path, manifest: &BackupManifest) -> CliResult<usize> {
    let expected: HashMap<&str, &ManifestMember> = manifest.members.iter().map(|m| (m.path.as_str(), m)).collect();

    let file = File::open(archive).map_err(restore_err(format!("open archive `{}`", archive.display())))?;
    let decoder = zstd::Decoder::new(file).map_err(restore_err("initialize zstd decoder"))?;
    let mut tar = tar::Archive::new(decoder);

    fs::create_dir_all(staging).map_err(restore_err(format!("create staging `{}`", staging.display())))?;

    let mut written = 0usize;
    let entries = tar.entries().map_err(restore_err("read archive entries"))?;
    for entry in entries {
        let mut entry = entry.map_err(restore_err("read archive entry"))?;
        let path = entry
            .path()
            .map_err(restore_err("read entry path"))?
            .to_string_lossy()
            .into_owned();
        let Some(rel) = path.strip_prefix(backup_cmd::DATA_PREFIX) else {
            // Manifest and its sidecar; already validated by read/verify.
            continue;
        };

        let member = expected.get(rel).ok_or_else(|| CliError::Restore {
            reason: format!("archive member `{rel}` is not listed in the manifest"),
        })?;

        let dest = staging.join(rel);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(restore_err(format!("create `{}`", parent.display())))?;
        }
        let (sha, size) = write_hashing(&mut entry, &dest)?;
        if sha != member.sha256 || size != member.size {
            return Err(CliError::Restore {
                reason: format!("checksum or size mismatch while extracting `{rel}`"),
            });
        }
        written += 1;
    }

    if written != manifest.members.len() {
        return Err(CliError::Restore {
            reason: format!(
                "archive member count mismatch: manifest lists {}, archive contains {written}",
                manifest.members.len()
            ),
        });
    }
    Ok(written)
}

/// Copy `entry` into a new file at `dest`, streaming through SHA-256. Returns
/// the hex digest and byte count of what was written.
fn write_hashing<R: Read>(entry: &mut R, dest: &Path) -> CliResult<(String, u64)> {
    let mut out = File::create(dest).map_err(restore_err(format!("create `{}`", dest.display())))?;
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = entry.read(&mut buf).map_err(restore_err("read archive member"))?;
        if n == 0 {
            break;
        }
        std::io::Write::write_all(&mut out, &buf[..n]).map_err(restore_err(format!("write `{}`", dest.display())))?;
        hasher.update(&buf[..n]);
        size += n as u64;
    }
    out.sync_all()
        .map_err(restore_err(format!("sync `{}`", dest.display())))?;
    Ok((backup_cmd::to_hex(&hasher.finalize()), size))
}

/// Replace the contents of `target_dir` (except the held `.lock`) with the
/// staged contents, then remove the now-empty staging directory.
fn finalize_into_target(target_dir: &Path, staging: &Path) -> CliResult<()> {
    // Remove existing data entries; keep the advisory lock we hold.
    let entries = fs::read_dir(target_dir).map_err(restore_err(format!("read target `{}`", target_dir.display())))?;
    for entry in entries {
        let entry = entry.map_err(restore_err(format!("read entry under `{}`", target_dir.display())))?;
        if entry.file_name() == LOCK_FILENAME {
            continue;
        }
        let path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(restore_err(format!("stat `{}`", path.display())))?;
        if file_type.is_dir() {
            fs::remove_dir_all(&path).map_err(restore_err(format!("remove `{}`", path.display())))?;
        } else {
            fs::remove_file(&path).map_err(restore_err(format!("remove `{}`", path.display())))?;
        }
    }

    // Move each staged top-level entry into the target.
    let staged = fs::read_dir(staging).map_err(restore_err(format!("read staging `{}`", staging.display())))?;
    for entry in staged {
        let entry = entry.map_err(restore_err(format!("read entry under `{}`", staging.display())))?;
        let from = entry.path();
        let to = target_dir.join(entry.file_name());
        fs::rename(&from, &to).map_err(restore_err(format!("move `{}` into place", from.display())))?;
    }

    fs::remove_dir_all(staging).map_err(restore_err(format!("remove staging `{}`", staging.display())))?;
    Ok(())
}

/// Build an error mapper that wraps an I/O cause in [`CliError::Restore`] with a
/// contextual label.
fn restore_err(context: impl Into<String>) -> impl FnOnce(std::io::Error) -> CliError {
    let context = context.into();
    move |e| CliError::Restore {
        reason: format!("{context}: {e}"),
    }
}

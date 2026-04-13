"""Document ingestion pipeline for grafeo-memory."""

from __future__ import annotations

import hashlib
import json
import logging
import os
import time
from collections.abc import Callable
from pathlib import Path
from typing import Protocol

from pydantic import BaseModel

from elastane.config import ElastaneConfig
from elastane.markdown import parse_markdown
from elastane.metadata import enrich_chunks

logger = logging.getLogger(__name__)


class MemoryManagerProtocol(Protocol):
    """Minimal interface for the memory manager used by the ingestion pipeline."""

    def add(self, messages: str, user_id: str | None = None) -> object: ...


class IngestResult(BaseModel):
    """Summary of an ingestion run."""

    files_processed: int = 0
    chunks_ingested: int = 0
    files_skipped: int = 0
    errors: list[str] = []


ProgressCallback = Callable[[Path, int, int, int], None]


def _manifest_path(config: ElastaneConfig) -> Path:
    return config.database.base_dir / f"{config.project_slug}.ingest-manifest.json"


def load_manifest(path: Path) -> dict[str, str]:
    """Load the ingestion manifest from disk. Returns empty dict if missing."""
    if not path.exists():
        return {}
    try:
        return json.loads(path.read_text())
    except (json.JSONDecodeError, OSError) as e:
        logger.warning("Failed to read manifest %s: %s", path, e)
        return {}


def save_manifest(path: Path, manifest: dict[str, str]) -> None:
    """Atomically save the manifest to disk."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(manifest, indent=2, sort_keys=True))
    tmp.rename(path)


def hash_file(path: Path) -> str:
    """Return SHA-256 hex digest of a file's contents."""
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(8192), b""):
            h.update(chunk)
    return h.hexdigest()


def filter_changed(files: list[Path], manifest: dict[str, str]) -> list[Path]:
    """Return files whose content hash differs from the manifest."""
    changed = []
    for f in files:
        current_hash = hash_file(f)
        key = str(f)
        if manifest.get(key) != current_hash:
            changed.append(f)
    return changed


def discover_documents(directory: Path) -> list[Path]:
    """Recursively find all Markdown files in a directory."""
    return sorted(directory.rglob("*.md"))


def _parse_date(date_str: str) -> float:
    """Try to parse a date string to a timestamp for sorting."""
    import re
    from datetime import UTC, datetime

    # Try ISO-style dates: YYYY-MM-DD
    m = re.match(r"(\d{4}-\d{2}-\d{2})", date_str.strip())
    if m:
        try:
            dt = datetime.strptime(m.group(1), "%Y-%m-%d").replace(tzinfo=UTC)
            return dt.timestamp()
        except ValueError:
            pass
    return 0.0


def sort_by_date(files: list[Path]) -> list[Path]:
    """Sort files by frontmatter Created date, falling back to mtime."""

    def sort_key(path: Path) -> float:
        try:
            content = path.read_text()
        except OSError:
            return 0.0
        from elastane.markdown import extract_frontmatter

        fm, _ = extract_frontmatter(content)
        for key in ("Created", "created", "Date", "date"):
            if key in fm.raw:
                ts = _parse_date(fm.raw[key])
                if ts > 0:
                    return ts
        return os.path.getmtime(path)

    return sorted(files, key=sort_key)


def ingest_documents(
    directory: Path,
    config: ElastaneConfig,
    *,
    memory_manager: MemoryManagerProtocol,
    full: bool = False,
    dry_run: bool = False,
    rate_limit: float = 0.1,
    on_progress: ProgressCallback | None = None,
) -> IngestResult:
    """Run the ingestion pipeline.

    Discovers markdown files, parses and enriches them, then feeds chunks
    to the memory manager. Tracks file hashes to skip unchanged files on
    subsequent runs.

    Args:
        directory: Root directory to scan for .md files.
        config: Elastane configuration.
        memory_manager: Object with an ``add()`` method (MemoryManager or mock).
        full: If True, reprocess all files regardless of manifest.
        dry_run: If True, skip ``memory_manager.add()`` calls.
        rate_limit: Seconds to sleep between add() calls.
        on_progress: Optional callback invoked after each file.

    Returns:
        IngestResult summarizing the run.
    """
    result = IngestResult()
    manifest_file = _manifest_path(config)

    all_files = discover_documents(directory)
    sorted_files = sort_by_date(all_files)

    if full:
        manifest: dict[str, str] = {}
        to_process = sorted_files
    else:
        manifest = load_manifest(manifest_file)
        to_process = filter_changed(sorted_files, manifest)

    result.files_skipped = len(sorted_files) - len(to_process)
    total = len(to_process)

    for idx, file_path in enumerate(to_process):
        try:
            content = file_path.read_text()
            file_hash = hashlib.sha256(content.encode()).hexdigest()

            frontmatter, chunks = parse_markdown(content)
            relative_path = file_path.relative_to(directory)
            enriched = enrich_chunks(relative_path, frontmatter, chunks)

            chunk_count = 0
            for i, ec in enumerate(enriched):
                if not dry_run:
                    memory_manager.add(ec.enriched_content, user_id=config.user_id)
                    if rate_limit > 0 and i < len(enriched) - 1:
                        time.sleep(rate_limit)
                chunk_count += 1

            result.files_processed += 1
            result.chunks_ingested += chunk_count

            manifest[str(file_path)] = file_hash
            if not dry_run:
                save_manifest(manifest_file, manifest)

            if on_progress:
                on_progress(file_path, idx, total, chunk_count)

        except Exception as e:
            error_msg = f"{file_path}: {e}"
            logger.error("Ingestion error: %s", error_msg)
            result.errors.append(error_msg)
            continue

    if dry_run:
        pass  # Don't save manifest on dry run
    elif not to_process:
        pass  # Nothing to save
    else:
        save_manifest(manifest_file, manifest)

    return result

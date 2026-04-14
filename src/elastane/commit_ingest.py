"""Commit ingestion pipeline for grafeo-memory (bulk and catch-up modes)."""

from __future__ import annotations

import json
import logging
import time
from collections.abc import Callable
from pathlib import Path

from pydantic import BaseModel

from elastane.commits import (
    Commit,
    filter_commits,
    format_enriched_text,
    read_commits,
    sha_exists,
)
from elastane.config import ElastaneConfig
from elastane.ingest import MemoryManagerProtocol

logger = logging.getLogger(__name__)


class CommitIngestResult(BaseModel):
    """Summary of a commit ingestion run."""

    commits_processed: int = 0
    commits_skipped: int = 0
    errors: list[str] = []


ProgressCallback = Callable[[Commit, int, int], None]


def _commit_state_path(config: ElastaneConfig) -> Path:
    """Return the path to the commit state file for a project."""
    return config.database.base_dir / f"{config.project_slug}.commit-state.json"


def load_commit_state(path: Path) -> str | None:
    """Load the last ingested commit SHA from disk. Returns None if missing."""
    if not path.exists():
        return None
    try:
        data = json.loads(path.read_text())
        return data.get("last_commit_sha")
    except (json.JSONDecodeError, OSError) as e:
        logger.warning("Failed to read commit state %s: %s", path, e)
        return None


def save_commit_state(path: Path, sha: str) -> None:
    """Atomically save the last ingested commit SHA to disk."""
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps({"last_commit_sha": sha}))
    tmp.rename(path)


def _repo_name(repo_path: Path) -> str:
    """Derive a repository name from the repo path."""
    return repo_path.resolve().name


def _ingest_commit_list(
    all_commits: list[Commit],
    repo_path: Path,
    config: ElastaneConfig,
    *,
    memory_manager: MemoryManagerProtocol,
    no_filter: bool = False,
    dry_run: bool = False,
    rate_limit: float = 0.1,
    on_progress: ProgressCallback | None = None,
) -> CommitIngestResult:
    """Ingest a pre-read list of commits (shared by bulk and catch-up)."""
    result = CommitIngestResult()
    repo_name = _repo_name(repo_path)

    filtered = filter_commits(all_commits, no_filter=no_filter)
    result.commits_skipped = len(all_commits) - len(filtered)
    total = len(filtered)

    for idx, commit in enumerate(filtered):
        try:
            enriched_text = format_enriched_text(commit, repo_name)
            if not dry_run:
                memory_manager.add(enriched_text, user_id=config.user_id)
                if rate_limit > 0 and idx < total - 1:
                    time.sleep(rate_limit)
            result.commits_processed += 1
        except Exception as e:
            error_msg = f"{commit.sha[:7]}: {e}"
            logger.error("Ingestion error: %s", error_msg)
            result.errors.append(error_msg)

        if on_progress:
            on_progress(commit, idx, total)

    return result


def ingest_commits(
    repo_path: Path,
    config: ElastaneConfig,
    *,
    memory_manager: MemoryManagerProtocol,
    no_filter: bool = False,
    dry_run: bool = False,
    rate_limit: float = 0.1,
    on_progress: ProgressCallback | None = None,
    revision_range: str | None = None,
) -> CommitIngestResult:
    """Run the commit ingestion pipeline.

    Reads commits from the repository (all or a revision range), filters
    trivial ones, formats each as enriched text, and feeds them to the
    memory manager.

    Args:
        repo_path: Path to the git repository.
        config: Elastane configuration.
        memory_manager: Object with an ``add()`` method.
        no_filter: If True, skip trivial commit filtering.
        dry_run: If True, skip ``memory_manager.add()`` calls.
        rate_limit: Seconds to sleep between add() calls.
        on_progress: Optional callback invoked after each commit.
        revision_range: Optional git revision range (e.g. ``abc123..HEAD``).

    Returns:
        CommitIngestResult summarizing the run.
    """
    all_commits = read_commits(repo_path, revision_range=revision_range)
    return _ingest_commit_list(
        all_commits,
        repo_path,
        config,
        memory_manager=memory_manager,
        no_filter=no_filter,
        dry_run=dry_run,
        rate_limit=rate_limit,
        on_progress=on_progress,
    )


def ingest_commits_catchup(
    repo_path: Path,
    config: ElastaneConfig,
    *,
    memory_manager: MemoryManagerProtocol,
    no_filter: bool = False,
    dry_run: bool = False,
    rate_limit: float = 0.1,
    on_progress: ProgressCallback | None = None,
) -> CommitIngestResult:
    """Run catch-up commit ingestion using a stored high-water mark.

    Loads the last ingested commit SHA from state. If no state exists or the
    stored SHA is missing from history (rebase detected), falls back to bulk
    ingestion. Otherwise, ingests only commits after the stored SHA.

    The high-water mark is saved after successful ingestion (skipped on
    dry run).

    Args:
        repo_path: Path to the git repository.
        config: Elastane configuration.
        memory_manager: Object with an ``add()`` method.
        no_filter: If True, skip trivial commit filtering.
        dry_run: If True, skip ``memory_manager.add()`` calls and state save.
        rate_limit: Seconds to sleep between add() calls.
        on_progress: Optional callback invoked after each commit.

    Returns:
        CommitIngestResult summarizing the run.
    """
    state_path = _commit_state_path(config)
    stored_sha = load_commit_state(state_path)

    revision_range: str | None = None
    if stored_sha is not None:
        if sha_exists(repo_path, stored_sha):
            revision_range = f"{stored_sha}..HEAD"
        else:
            logger.warning(
                "Stored SHA %s not found in history (rebase?); falling back to bulk ingestion",
                stored_sha[:7],
            )

    # Read commits once to find the latest SHA for state storage.
    all_commits = read_commits(repo_path, revision_range=revision_range)
    latest_sha = all_commits[-1].sha if all_commits else None

    result = _ingest_commit_list(
        all_commits,
        repo_path,
        config,
        memory_manager=memory_manager,
        no_filter=no_filter,
        dry_run=dry_run,
        rate_limit=rate_limit,
        on_progress=on_progress,
    )

    if not dry_run and latest_sha is not None:
        save_commit_state(state_path, latest_sha)

    return result

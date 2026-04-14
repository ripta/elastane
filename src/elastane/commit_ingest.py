"""Bulk commit ingestion pipeline for grafeo-memory."""

from __future__ import annotations

import logging
import time
from collections.abc import Callable
from pathlib import Path

from pydantic import BaseModel

from elastane.commits import Commit, filter_commits, format_enriched_text, read_commits
from elastane.config import ElastaneConfig
from elastane.ingest import MemoryManagerProtocol

logger = logging.getLogger(__name__)


class CommitIngestResult(BaseModel):
    """Summary of a commit ingestion run."""

    commits_processed: int = 0
    commits_skipped: int = 0
    errors: list[str] = []


ProgressCallback = Callable[[Commit, int, int], None]


def _repo_name(repo_path: Path) -> str:
    """Derive a repository name from the repo path."""
    return repo_path.resolve().name


def ingest_commits(
    repo_path: Path,
    config: ElastaneConfig,
    *,
    memory_manager: MemoryManagerProtocol,
    no_filter: bool = False,
    dry_run: bool = False,
    rate_limit: float = 0.1,
    on_progress: ProgressCallback | None = None,
) -> CommitIngestResult:
    """Run the bulk commit ingestion pipeline.

    Reads all commits from the repository, filters trivial ones, formats
    each as enriched text, and feeds them to the memory manager.

    Args:
        repo_path: Path to the git repository.
        config: Elastane configuration.
        memory_manager: Object with an ``add()`` method.
        no_filter: If True, skip trivial commit filtering.
        dry_run: If True, skip ``memory_manager.add()`` calls.
        rate_limit: Seconds to sleep between add() calls.
        on_progress: Optional callback invoked after each commit.

    Returns:
        CommitIngestResult summarizing the run.
    """
    result = CommitIngestResult()
    repo_name = _repo_name(repo_path)

    all_commits = read_commits(repo_path)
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

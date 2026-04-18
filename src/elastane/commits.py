"""Git commit reader, enrichment, and trivial-commit filter."""

from __future__ import annotations

import fnmatch
import logging
import re
import subprocess
from pathlib import Path

from pydantic import BaseModel

from elastane.exceptions import CommitReaderError

logger = logging.getLogger(__name__)

# Delimiters for machine-parseable git log output.
_FIELD_SEP = "\x00"
_RECORD_SEP = "\x01"

_GIT_LOG_FORMAT = _FIELD_SEP.join(["%H", "%an", "%aI", "%P", "%s", "%b"]) + _RECORD_SEP

DEFAULT_SKIP_PATTERNS: list[str] = [
    r"^fix typo",
    r"^wip\b",
    r"^formatting\b",
    r"^lint\b",
]

DEFAULT_IGNORE_PATHS: list[str] = [
    "*.lock",
    ".gitignore",
]


class Commit(BaseModel):
    """Parsed git commit."""

    sha: str
    author: str
    date: str
    subject: str
    body: str
    parents: list[str]
    diffstat: str


def run_git(repo_path: Path, *args: str) -> str:
    """Run a git command and return stdout."""
    try:
        result = subprocess.run(
            ["git", *args],
            cwd=repo_path,
            capture_output=True,
            text=True,
            check=True,
        )
    except subprocess.CalledProcessError as e:
        raise CommitReaderError(
            f"git {' '.join(args)} failed (exit {e.returncode}): {e.stderr.strip()}"
        ) from e
    return result.stdout


def _parse_diffstat_files(diffstat: str) -> list[str]:
    """Extract file paths from git diff --stat output."""
    files = []
    for line in diffstat.strip().splitlines():
        # Lines look like: " src/foo.py | 42 +++" or " src/foo.py | Bin 0 -> 123 bytes"
        # The summary line looks like: " 2 files changed, 10 insertions(+)"
        if "|" not in line:
            continue
        path = line.split("|")[0].strip()
        if path:
            files.append(path)
    return files


def _get_diffstat(repo_path: Path, commit: Commit) -> str:
    """Fetch diffstat for a single commit."""
    if not commit.parents:
        # Root commit: diff against empty tree
        return run_git(
            repo_path, "diff", "--stat", "4b825dc642cb6eb9a060e54bf899d15f3f338fb9", commit.sha
        )
    return run_git(repo_path, "diff", "--stat", f"{commit.sha}^..{commit.sha}")


def sha_exists(repo_path: Path, sha: str) -> bool:
    """Check whether a SHA exists in the repository."""
    try:
        run_git(repo_path, "cat-file", "-t", sha)
        return True
    except CommitReaderError:
        return False


def read_commits(repo_path: Path, *, revision_range: str | None = None) -> list[Commit]:
    """Read commits from a git repository, oldest first.

    Args:
        repo_path: Path to the git repository.
        revision_range: Optional git revision range (e.g. ``abc123..HEAD``).
            If None, reads all commits.

    Returns:
        List of Commit objects in chronological order (oldest first).
    """
    log_args = ["log", "--reverse", f"--format={_GIT_LOG_FORMAT}"]
    if revision_range:
        log_args.append(revision_range)

    raw = run_git(repo_path, *log_args)
    if not raw.strip():
        return []

    commits = []
    for record in raw.split(_RECORD_SEP):
        record = record.strip()
        if not record:
            continue

        fields = record.split(_FIELD_SEP)
        if len(fields) < 6:
            logger.warning("Skipping malformed commit record: %r", record[:80])
            continue

        sha, author, date, parents_str, subject, body = (
            fields[0],
            fields[1],
            fields[2],
            fields[3],
            fields[4],
            fields[5],
        )
        parents = parents_str.split() if parents_str.strip() else []

        commit = Commit(
            sha=sha,
            author=author,
            date=date,
            subject=subject,
            body=body.strip(),
            parents=parents,
            diffstat="",
        )
        commit.diffstat = _get_diffstat(repo_path, commit)
        commits.append(commit)

    return commits


def format_enriched_text(commit: Commit, repo_name: str) -> str:
    """Format a commit as enriched text for memory ingestion."""
    lines = [
        f"[Commit: {commit.sha[:7]}]",
        f"[Author: {commit.author}]",
        f"[Date: {commit.date}]",
        f"[Repository: {repo_name}]",
        "",
        f"Subject: {commit.subject}",
    ]

    if commit.body:
        lines.append("")
        lines.append("Body:")
        lines.append(commit.body)

    if commit.diffstat.strip():
        lines.append("")
        lines.append("Files changed:")
        lines.append(commit.diffstat.strip())

    return "\n".join(lines) + "\n"


def is_trivial(
    commit: Commit,
    *,
    skip_patterns: list[str] | None = None,
    ignore_paths: list[str] | None = None,
) -> bool:
    """Check whether a commit is trivial and should be skipped.

    A commit is trivial if any of these hold:
    - It is a merge commit (two or more parents).
    - Its subject matches a skip pattern (case-insensitive regex).
    - All changed files match an ignore-path glob.
    """
    if len(commit.parents) > 1:
        return True

    patterns = skip_patterns if skip_patterns is not None else DEFAULT_SKIP_PATTERNS
    for pat in patterns:
        if re.search(pat, commit.subject, re.IGNORECASE):
            return True

    globs = ignore_paths if ignore_paths is not None else DEFAULT_IGNORE_PATHS
    changed_files = _parse_diffstat_files(commit.diffstat)
    return bool(
        changed_files
        and all(
            any(fnmatch.fnmatch(f, g) or fnmatch.fnmatch(Path(f).name, g) for g in globs)
            for f in changed_files
        )
    )


def filter_commits(
    commits: list[Commit],
    *,
    no_filter: bool = False,
    skip_patterns: list[str] | None = None,
    ignore_paths: list[str] | None = None,
) -> list[Commit]:
    """Filter out trivial commits unless no_filter is True."""
    if no_filter:
        return commits
    return [
        c
        for c in commits
        if not is_trivial(c, skip_patterns=skip_patterns, ignore_paths=ignore_paths)
    ]

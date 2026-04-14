"""Post-commit hook and cron job management for automatic commit ingestion."""

from __future__ import annotations

import logging
import shutil
import stat
import subprocess
import sys
from pathlib import Path

from elastane.exceptions import HookError

logger = logging.getLogger(__name__)

HOOK_START_MARKER = "# >>> elastane post-commit hook >>>"
HOOK_END_MARKER = "# <<< elastane post-commit hook <<<"
CRON_MARKER_PREFIX = "# elastane: catch-up"
DEFAULT_CRON_INTERVAL = 15
_SHEBANG = "#!/bin/sh\n"


# ---------------------------------------------------------------------------
# Hook helpers
# ---------------------------------------------------------------------------


def _resolve_git_dir(repo_path: Path) -> Path:
    """Return the actual .git directory, following worktree indirection."""
    dot_git = repo_path / ".git"
    if not dot_git.exists():
        raise HookError(f"Not a git repository (no .git): {repo_path}")
    if dot_git.is_file():
        # Worktree: .git is a file containing "gitdir: <path>"
        text = dot_git.read_text().strip()
        if not text.startswith("gitdir:"):
            raise HookError(f"Unexpected .git file content in {repo_path}")
        gitdir = text.split(":", 1)[1].strip()
        resolved = (repo_path / gitdir).resolve()
        if not resolved.is_dir():
            raise HookError(f"gitdir target does not exist: {resolved}")
        return resolved
    return dot_git


def _hook_path(repo_path: Path) -> Path:
    """Return the path to .git/hooks/post-commit for the given repo."""
    git_dir = _resolve_git_dir(repo_path)
    return git_dir / "hooks" / "post-commit"


def _elastane_binary() -> str:
    """Return a command string for invoking elastane."""
    path = shutil.which("elastane")
    if path is not None:
        return path
    return f"{sys.executable} -m elastane"


def generate_hook_block(repo_path: Path) -> str:
    """Generate the marked shell block for the post-commit hook."""
    binary = _elastane_binary()
    abs_repo = str(repo_path.resolve())
    return (
        f"{HOOK_START_MARKER}\n"
        f"# Installed by: elastane install-hook\n"
        f"# To remove: elastane uninstall-hook --repo {abs_repo}\n"
        f"nohup {binary} ingest-commits --catch-up --repo {abs_repo} >/dev/null 2>&1 &\n"
        f"{HOOK_END_MARKER}\n"
    )


def is_hook_installed(repo_path: Path) -> bool:
    """Check whether the elastane marker is present in the post-commit hook."""
    hook = _hook_path(repo_path)
    if not hook.exists():
        return False
    return HOOK_START_MARKER in hook.read_text()


def install_hook(repo_path: Path) -> Path:
    """Install the post-commit hook. Returns the path to the hook file.

    Idempotent: if the marker is already present, does nothing.
    """
    hook = _hook_path(repo_path)
    block = generate_hook_block(repo_path)

    if hook.exists():
        content = hook.read_text()
        if HOOK_START_MARKER in content:
            logger.info("Hook already installed in %s", hook)
            return hook
        # Append to existing hook
        if not content.endswith("\n"):
            content += "\n"
        content += "\n" + block
        hook.write_text(content)
    else:
        hook.parent.mkdir(parents=True, exist_ok=True)
        hook.write_text(_SHEBANG + "\n" + block)

    # Ensure executable
    hook.chmod(hook.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return hook


def uninstall_hook(repo_path: Path) -> bool:
    """Remove the elastane block from post-commit. Returns True if removed."""
    hook = _hook_path(repo_path)
    if not hook.exists():
        return False

    content = hook.read_text()
    if HOOK_START_MARKER not in content:
        return False

    lines = content.splitlines(keepends=True)
    new_lines: list[str] = []
    inside_block = False
    for line in lines:
        if line.rstrip("\n") == HOOK_START_MARKER:
            inside_block = True
            continue
        if line.rstrip("\n") == HOOK_END_MARKER:
            inside_block = False
            continue
        if not inside_block:
            new_lines.append(line)

    # Strip trailing blank lines
    while new_lines and new_lines[-1].strip() == "":
        new_lines.pop()

    remaining = "".join(new_lines).strip()
    if not remaining or remaining == _SHEBANG.strip():
        hook.unlink()
    else:
        hook.write_text("".join(new_lines))

    return True


# ---------------------------------------------------------------------------
# Cron helpers
# ---------------------------------------------------------------------------


def _cron_marker(repo_path: Path) -> str:
    """Return the trailing comment marker for a repo's cron entry."""
    return f"{CRON_MARKER_PREFIX} {repo_path.resolve()}"


def _read_crontab() -> str:
    """Read the current user crontab. Returns '' if none exists."""
    try:
        result = subprocess.run(
            ["crontab", "-l"],
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode != 0:
            # "no crontab for user" is a normal condition
            if "no crontab" in result.stderr.lower():
                return ""
            raise HookError(f"crontab -l failed: {result.stderr.strip()}")
        return result.stdout
    except FileNotFoundError:
        raise HookError("crontab command not found") from None


def _write_crontab(content: str) -> None:
    """Write content to the user's crontab."""
    try:
        result = subprocess.run(
            ["crontab", "-"],
            input=content,
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode != 0:
            raise HookError(f"crontab write failed: {result.stderr.strip()}")
    except FileNotFoundError:
        raise HookError("crontab command not found") from None


def generate_cron_line(repo_path: Path, interval_minutes: int = DEFAULT_CRON_INTERVAL) -> str:
    """Generate a crontab line for periodic catch-up ingestion."""
    if not 1 <= interval_minutes <= 1440:
        raise HookError(f"Interval must be between 1 and 1440 minutes, got {interval_minutes}")
    binary = _elastane_binary()
    abs_repo = str(repo_path.resolve())
    marker = _cron_marker(repo_path)
    return (
        f"*/{interval_minutes} * * * * "
        f"{binary} ingest-commits --catch-up --repo {abs_repo} {marker}"
    )


def is_cron_installed(repo_path: Path) -> bool:
    """Check if a cron entry for this repo exists."""
    marker = _cron_marker(repo_path)
    content = _read_crontab()
    return marker in content


def install_cron(repo_path: Path, interval_minutes: int = DEFAULT_CRON_INTERVAL) -> str:
    """Add a cron entry for periodic catch-up. Returns the cron line added.

    Idempotent: if the marker for this repo is already present, does nothing.
    """
    marker = _cron_marker(repo_path)
    content = _read_crontab()

    if marker in content:
        logger.info("Cron entry already installed for %s", repo_path)
        # Return the existing line
        for line in content.splitlines():
            if marker in line:
                return line
        return ""  # pragma: no cover

    cron_line = generate_cron_line(repo_path, interval_minutes)
    if content and not content.endswith("\n"):
        content += "\n"
    content += cron_line + "\n"
    _write_crontab(content)
    return cron_line


def uninstall_cron(repo_path: Path) -> bool:
    """Remove the cron entry for this repo. Returns True if an entry was removed."""
    marker = _cron_marker(repo_path)
    content = _read_crontab()

    if marker not in content:
        return False

    lines = content.splitlines(keepends=True)
    new_lines = [line for line in lines if marker not in line]
    _write_crontab("".join(new_lines))
    return True

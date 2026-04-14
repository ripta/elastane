"""Tests for hook and cron installation/uninstallation."""

from __future__ import annotations

import stat
from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest

from elastane.exceptions import HookError
from elastane.hooks import (
    HOOK_END_MARKER,
    HOOK_START_MARKER,
    _cron_marker,
    generate_cron_line,
    generate_hook_block,
    install_cron,
    install_hook,
    is_cron_installed,
    is_hook_installed,
    uninstall_cron,
    uninstall_hook,
)


def _make_git_repo(tmp_path: Path) -> Path:
    """Create a minimal .git directory structure."""
    git_dir = tmp_path / ".git"
    git_dir.mkdir()
    (git_dir / "hooks").mkdir()
    return tmp_path


# ---------------------------------------------------------------------------
# Hook block generation
# ---------------------------------------------------------------------------


class TestGenerateHookBlock:
    def test_contains_markers(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        block = generate_hook_block(repo)
        assert HOOK_START_MARKER in block
        assert HOOK_END_MARKER in block

    def test_contains_repo_path(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        block = generate_hook_block(repo)
        assert str(repo.resolve()) in block

    def test_runs_in_background(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        block = generate_hook_block(repo)
        assert "nohup" in block
        assert ">/dev/null 2>&1 &" in block

    def test_uses_catch_up_mode(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        block = generate_hook_block(repo)
        assert "--catch-up" in block


# ---------------------------------------------------------------------------
# Hook installation
# ---------------------------------------------------------------------------


class TestInstallHook:
    def test_creates_new_file(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        hook = repo / ".git" / "hooks" / "post-commit"
        assert not hook.exists()

        result = install_hook(repo)

        assert result == hook
        assert hook.exists()
        content = hook.read_text()
        assert content.startswith("#!/bin/sh\n")
        assert HOOK_START_MARKER in content
        assert HOOK_END_MARKER in content
        # Check executable bit
        assert hook.stat().st_mode & stat.S_IXUSR

    def test_appends_to_existing(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        hook = repo / ".git" / "hooks" / "post-commit"
        hook.write_text("#!/bin/sh\necho 'existing hook'\n")
        hook.chmod(hook.stat().st_mode | stat.S_IXUSR)

        install_hook(repo)

        content = hook.read_text()
        assert "echo 'existing hook'" in content
        assert HOOK_START_MARKER in content

    def test_idempotent(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        install_hook(repo)
        first_content = (repo / ".git" / "hooks" / "post-commit").read_text()

        install_hook(repo)
        second_content = (repo / ".git" / "hooks" / "post-commit").read_text()

        assert first_content == second_content

    def test_not_a_repo_raises(self, tmp_path: Path) -> None:
        with pytest.raises(HookError, match="Not a git repository"):
            install_hook(tmp_path)

    def test_creates_hooks_dir(self, tmp_path: Path) -> None:
        git_dir = tmp_path / ".git"
        git_dir.mkdir()
        # No hooks subdirectory

        hook = install_hook(tmp_path)
        assert hook.exists()

    def test_worktree_git_file(self, tmp_path: Path) -> None:
        """When .git is a file pointing to a gitdir, follow the pointer."""
        actual_git = tmp_path / "actual_git_dir"
        actual_git.mkdir()
        (actual_git / "hooks").mkdir()

        repo = tmp_path / "worktree"
        repo.mkdir()
        (repo / ".git").write_text(f"gitdir: {actual_git}\n")

        hook = install_hook(repo)
        assert hook == actual_git / "hooks" / "post-commit"
        assert hook.exists()


# ---------------------------------------------------------------------------
# Hook uninstallation
# ---------------------------------------------------------------------------


class TestUninstallHook:
    def test_removes_block(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        hook = repo / ".git" / "hooks" / "post-commit"

        # Install first, then add extra content before
        hook.write_text("#!/bin/sh\necho 'before'\n")
        install_hook(repo)
        assert HOOK_START_MARKER in hook.read_text()

        removed = uninstall_hook(repo)

        assert removed is True
        content = hook.read_text()
        assert HOOK_START_MARKER not in content
        assert "echo 'before'" in content

    def test_deletes_empty_file(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        install_hook(repo)
        hook = repo / ".git" / "hooks" / "post-commit"
        assert hook.exists()

        removed = uninstall_hook(repo)

        assert removed is True
        assert not hook.exists()

    def test_not_installed_noop(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        hook = repo / ".git" / "hooks" / "post-commit"
        hook.write_text("#!/bin/sh\necho 'other'\n")

        removed = uninstall_hook(repo)

        assert removed is False
        assert hook.exists()

    def test_no_hook_file_noop(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        removed = uninstall_hook(repo)
        assert removed is False


# ---------------------------------------------------------------------------
# is_hook_installed
# ---------------------------------------------------------------------------


class TestIsHookInstalled:
    def test_true_when_present(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        install_hook(repo)
        assert is_hook_installed(repo) is True

    def test_false_when_absent(self, tmp_path: Path) -> None:
        repo = _make_git_repo(tmp_path)
        assert is_hook_installed(repo) is False


# ---------------------------------------------------------------------------
# Cron line generation
# ---------------------------------------------------------------------------


class TestGenerateCronLine:
    def test_format(self, tmp_path: Path) -> None:
        line = generate_cron_line(tmp_path)
        assert line.startswith("*/15 * * * * ")
        assert "--catch-up" in line
        assert str(tmp_path.resolve()) in line
        assert _cron_marker(tmp_path) in line

    def test_custom_interval(self, tmp_path: Path) -> None:
        line = generate_cron_line(tmp_path, interval_minutes=5)
        assert line.startswith("*/5 * * * * ")

    def test_invalid_interval_raises(self, tmp_path: Path) -> None:
        with pytest.raises(HookError, match="Interval must be between"):
            generate_cron_line(tmp_path, interval_minutes=0)
        with pytest.raises(HookError, match="Interval must be between"):
            generate_cron_line(tmp_path, interval_minutes=1441)


# ---------------------------------------------------------------------------
# Cron installation
# ---------------------------------------------------------------------------


class TestInstallCron:
    @patch("elastane.hooks._write_crontab")
    @patch("elastane.hooks._read_crontab")
    def test_adds_entry(self, mock_read: MagicMock, mock_write: MagicMock, tmp_path: Path) -> None:
        mock_read.return_value = "# existing cron\n"
        line = install_cron(tmp_path)

        assert "--catch-up" in line
        mock_write.assert_called_once()
        written = mock_write.call_args[0][0]
        assert "# existing cron\n" in written
        assert line in written

    @patch("elastane.hooks._write_crontab")
    @patch("elastane.hooks._read_crontab")
    def test_idempotent(self, mock_read: MagicMock, mock_write: MagicMock, tmp_path: Path) -> None:
        marker = _cron_marker(tmp_path)
        existing_line = (
            f"*/15 * * * * elastane ingest-commits"
            f" --catch-up --repo {tmp_path.resolve()} {marker}\n"
        )
        mock_read.return_value = existing_line

        line = install_cron(tmp_path)

        mock_write.assert_not_called()
        assert marker in line

    @patch("elastane.hooks._write_crontab")
    @patch("elastane.hooks._read_crontab")
    def test_empty_crontab(
        self, mock_read: MagicMock, mock_write: MagicMock, tmp_path: Path
    ) -> None:
        mock_read.return_value = ""
        line = install_cron(tmp_path)

        mock_write.assert_called_once()
        written = mock_write.call_args[0][0]
        assert line in written


# ---------------------------------------------------------------------------
# Cron uninstallation
# ---------------------------------------------------------------------------


class TestUninstallCron:
    @patch("elastane.hooks._write_crontab")
    @patch("elastane.hooks._read_crontab")
    def test_removes_entry(
        self, mock_read: MagicMock, mock_write: MagicMock, tmp_path: Path
    ) -> None:
        marker = _cron_marker(tmp_path)
        mock_read.return_value = f"*/15 * * * * elastane --catch-up {marker}\n"

        removed = uninstall_cron(tmp_path)

        assert removed is True
        mock_write.assert_called_once()
        written = mock_write.call_args[0][0]
        assert marker not in written

    @patch("elastane.hooks._write_crontab")
    @patch("elastane.hooks._read_crontab")
    def test_preserves_others(
        self, mock_read: MagicMock, mock_write: MagicMock, tmp_path: Path
    ) -> None:
        marker = _cron_marker(tmp_path)
        mock_read.return_value = (
            "0 * * * * /usr/bin/backup\n"
            f"*/15 * * * * elastane --catch-up {marker}\n"
            "30 2 * * * /usr/bin/cleanup\n"
        )

        removed = uninstall_cron(tmp_path)

        assert removed is True
        written = mock_write.call_args[0][0]
        assert "/usr/bin/backup" in written
        assert "/usr/bin/cleanup" in written
        assert marker not in written

    @patch("elastane.hooks._write_crontab")
    @patch("elastane.hooks._read_crontab")
    def test_not_installed_noop(
        self, mock_read: MagicMock, mock_write: MagicMock, tmp_path: Path
    ) -> None:
        mock_read.return_value = "0 * * * * /usr/bin/backup\n"

        removed = uninstall_cron(tmp_path)

        assert removed is False
        mock_write.assert_not_called()


# ---------------------------------------------------------------------------
# is_cron_installed
# ---------------------------------------------------------------------------


class TestIsCronInstalled:
    @patch("elastane.hooks._read_crontab")
    def test_true_when_present(self, mock_read: MagicMock, tmp_path: Path) -> None:
        marker = _cron_marker(tmp_path)
        mock_read.return_value = f"*/15 * * * * elastane --catch-up {marker}\n"
        assert is_cron_installed(tmp_path) is True

    @patch("elastane.hooks._read_crontab")
    def test_false_when_absent(self, mock_read: MagicMock, tmp_path: Path) -> None:
        mock_read.return_value = ""
        assert is_cron_installed(tmp_path) is False

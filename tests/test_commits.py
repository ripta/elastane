"""Tests for the git commit reader, enrichment, and filter."""

from __future__ import annotations

import subprocess
from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest

from elastane.commits import (
    _FIELD_SEP,
    _RECORD_SEP,
    Commit,
    _parse_diffstat_files,
    filter_commits,
    format_enriched_text,
    is_trivial,
    read_commits,
    run_git,
)
from elastane.exceptions import CommitReaderError


def _make_commit(
    *,
    sha: str = "abc1234567890",
    author: str = "Jane Doe",
    date: str = "2026-03-15T14:30:00+00:00",
    subject: str = "Implement feature X",
    body: str = "",
    parents: list[str] | None = None,
    diffstat: str = " src/foo.py | 42 +++\n 1 file changed, 42 insertions(+)\n",
) -> Commit:
    return Commit(
        sha=sha,
        author=author,
        date=date,
        subject=subject,
        body=body,
        parents=parents or ["def456"],
        diffstat=diffstat,
    )


class TestRunGit:
    @patch("elastane.commits.subprocess.run")
    def test_returns_stdout(self, mock_run: MagicMock, tmp_path: Path) -> None:
        mock_run.return_value = MagicMock(stdout="hello\n")
        result = run_git(tmp_path, "status")
        assert result == "hello\n"
        mock_run.assert_called_once_with(
            ["git", "status"],
            cwd=tmp_path,
            capture_output=True,
            text=True,
            check=True,
        )

    @patch("elastane.commits.subprocess.run")
    def test_non_zero_exit_raises(self, mock_run: MagicMock, tmp_path: Path) -> None:
        mock_run.side_effect = subprocess.CalledProcessError(
            128, "git log", stderr="fatal: not a git repository"
        )
        with pytest.raises(CommitReaderError, match="git log failed"):
            run_git(tmp_path, "log")


class TestReadCommits:
    def _build_log_output(self, records: list[dict[str, str]]) -> str:
        parts = []
        for r in records:
            fields = _FIELD_SEP.join(
                [
                    r.get("sha", "aaa"),
                    r.get("author", "A"),
                    r.get("date", "2026-01-01T00:00:00+00:00"),
                    r.get("parents", ""),
                    r.get("subject", "msg"),
                    r.get("body", ""),
                ]
            )
            parts.append(fields)
        return _RECORD_SEP.join(parts) + _RECORD_SEP

    @patch("elastane.commits.run_git")
    def test_parses_commits(self, mock_git: MagicMock, tmp_path: Path) -> None:
        log_output = self._build_log_output(
            [
                {
                    "sha": "abc123",
                    "author": "Jane Doe",
                    "date": "2026-03-15T14:30:00+00:00",
                    "parents": "def456",
                    "subject": "Add feature",
                    "body": "Detailed description",
                },
            ]
        )
        mock_git.side_effect = [
            log_output,  # git log
            " src/foo.py | 5 +++\n",  # git diff --stat
        ]

        commits = read_commits(tmp_path)

        assert len(commits) == 1
        c = commits[0]
        assert c.sha == "abc123"
        assert c.author == "Jane Doe"
        assert c.date == "2026-03-15T14:30:00+00:00"
        assert c.subject == "Add feature"
        assert c.body == "Detailed description"
        assert c.parents == ["def456"]
        assert "src/foo.py" in c.diffstat

    @patch("elastane.commits.run_git")
    def test_empty_repo(self, mock_git: MagicMock, tmp_path: Path) -> None:
        mock_git.return_value = ""
        assert read_commits(tmp_path) == []

    @patch("elastane.commits.run_git")
    def test_revision_range_passed(self, mock_git: MagicMock, tmp_path: Path) -> None:
        mock_git.return_value = ""
        read_commits(tmp_path, revision_range="abc..HEAD")
        args = mock_git.call_args[0]
        assert "abc..HEAD" in args

    @patch("elastane.commits.run_git")
    def test_root_commit_uses_empty_tree(self, mock_git: MagicMock, tmp_path: Path) -> None:
        log_output = self._build_log_output(
            [
                {"sha": "root1", "parents": "", "subject": "Initial commit"},
            ]
        )
        mock_git.side_effect = [log_output, " README.md | 1 +\n"]

        commits = read_commits(tmp_path)

        assert len(commits) == 1
        # Second call should use empty tree SHA
        diff_call_args = mock_git.call_args_list[1][0]
        assert "4b825dc642cb6eb9a060e54bf899d15f3f338fb9" in diff_call_args

    @patch("elastane.commits.run_git")
    def test_multiple_commits(self, mock_git: MagicMock, tmp_path: Path) -> None:
        log_output = self._build_log_output(
            [
                {"sha": "aaa", "parents": "", "subject": "First"},
                {"sha": "bbb", "parents": "aaa", "subject": "Second"},
            ]
        )
        mock_git.side_effect = [
            log_output,
            " file1 | 1 +\n",
            " file2 | 2 ++\n",
        ]

        commits = read_commits(tmp_path)
        assert len(commits) == 2
        assert commits[0].sha == "aaa"
        assert commits[1].sha == "bbb"


class TestFormatEnrichedText:
    def test_basic_format(self) -> None:
        commit = _make_commit(
            sha="abc1234567890",
            author="Jane Doe",
            date="2026-03-15T14:30:00+00:00",
            subject="Implement heading-based chunking",
            body="Replace the token-count splitter.",
            diffstat=" src/chunker.py | 142 +++\n 2 files changed, 142 insertions(+)\n",
        )
        text = format_enriched_text(commit, "elastane")

        assert "[Commit: abc1234]" in text
        assert "[Author: Jane Doe]" in text
        assert "[Date: 2026-03-15T14:30:00+00:00]" in text
        assert "[Repository: elastane]" in text
        assert "Subject: Implement heading-based chunking" in text
        assert "Body:" in text
        assert "Replace the token-count splitter." in text
        assert "Files changed:" in text
        assert "src/chunker.py | 142 +++" in text

    def test_no_body(self) -> None:
        commit = _make_commit(subject="Quick fix", body="")
        text = format_enriched_text(commit, "myrepo")

        assert "Subject: Quick fix" in text
        assert "Body:" not in text

    def test_no_diffstat(self) -> None:
        commit = _make_commit(diffstat="")
        text = format_enriched_text(commit, "myrepo")

        assert "Files changed:" not in text

    def test_sha_truncated_to_7(self) -> None:
        commit = _make_commit(sha="abcdef1234567890abcdef")
        text = format_enriched_text(commit, "repo")
        assert "[Commit: abcdef1]" in text


class TestParseDiffstatFiles:
    def test_single_file(self) -> None:
        files = _parse_diffstat_files(" src/foo.py | 42 +++\n 1 file changed\n")
        assert files == ["src/foo.py"]

    def test_multiple_files(self) -> None:
        diffstat = (
            " src/foo.py | 10 +++\n"
            " src/bar.py | 5 ---\n"
            " 2 files changed, 10 insertions(+), 5 deletions(-)\n"
        )
        files = _parse_diffstat_files(diffstat)
        assert files == ["src/foo.py", "src/bar.py"]

    def test_empty_diffstat(self) -> None:
        assert _parse_diffstat_files("") == []


class TestIsTrivial:
    def test_merge_commit(self) -> None:
        commit = _make_commit(parents=["aaa", "bbb"])
        assert is_trivial(commit) is True

    def test_fix_typo(self) -> None:
        commit = _make_commit(subject="fix typo in readme")
        assert is_trivial(commit) is True

    def test_wip(self) -> None:
        commit = _make_commit(subject="wip")
        assert is_trivial(commit) is True

    def test_wip_with_description(self) -> None:
        commit = _make_commit(subject="wip: saving progress")
        assert is_trivial(commit) is True

    def test_formatting(self) -> None:
        commit = _make_commit(subject="formatting fixes")
        assert is_trivial(commit) is True

    def test_lint(self) -> None:
        commit = _make_commit(subject="lint cleanup")
        assert is_trivial(commit) is True

    def test_case_insensitive(self) -> None:
        commit = _make_commit(subject="Fix Typo in docs")
        assert is_trivial(commit) is True

    def test_normal_commit(self) -> None:
        commit = _make_commit(subject="Implement feature X")
        assert is_trivial(commit) is False

    def test_only_lock_files(self) -> None:
        commit = _make_commit(
            subject="Update dependencies",
            diffstat=" poetry.lock | 200 +++\n 1 file changed\n",
        )
        assert is_trivial(commit) is True

    def test_lock_plus_source(self) -> None:
        commit = _make_commit(
            subject="Update dependencies",
            diffstat=" src/main.py | 5 +++\n poetry.lock | 200 +++\n 2 files changed\n",
        )
        assert is_trivial(commit) is False

    def test_only_gitignore(self) -> None:
        commit = _make_commit(
            subject="Update ignores",
            diffstat=" .gitignore | 2 ++\n 1 file changed\n",
        )
        assert is_trivial(commit) is True

    def test_custom_skip_patterns(self) -> None:
        commit = _make_commit(subject="chore: bump version")
        assert is_trivial(commit) is False
        assert is_trivial(commit, skip_patterns=[r"^chore:"]) is True

    def test_custom_ignore_paths(self) -> None:
        commit = _make_commit(
            subject="Update changelog",
            diffstat=" CHANGELOG.md | 10 +++\n 1 file changed\n",
        )
        assert is_trivial(commit) is False
        assert is_trivial(commit, ignore_paths=["CHANGELOG.md"]) is True

    def test_empty_diffstat_not_trivial(self) -> None:
        commit = _make_commit(subject="Refactor module", diffstat="")
        assert is_trivial(commit) is False


class TestFilterCommits:
    def test_filters_trivial(self) -> None:
        normal = _make_commit(subject="Add feature")
        trivial = _make_commit(subject="fix typo")
        result = filter_commits([normal, trivial])
        assert result == [normal]

    def test_no_filter_keeps_all(self) -> None:
        normal = _make_commit(subject="Add feature")
        trivial = _make_commit(subject="fix typo")
        result = filter_commits([normal, trivial], no_filter=True)
        assert result == [normal, trivial]

    def test_empty_list(self) -> None:
        assert filter_commits([]) == []

    def test_passes_patterns_through(self) -> None:
        commit = _make_commit(subject="chore: bump")
        result = filter_commits([commit], skip_patterns=[r"^chore:"])
        assert result == []

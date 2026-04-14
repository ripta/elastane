"""Tests for bulk commit ingestion pipeline."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import MagicMock, call, patch

from elastane.commit_ingest import _repo_name, ingest_commits
from elastane.commits import Commit
from elastane.config import DatabaseConfig, ElastaneConfig, EmbeddingConfig, LlmConfig


def _make_config(tmp_path: Path) -> ElastaneConfig:
    return ElastaneConfig(
        project_slug="test-project",
        llm=LlmConfig(model="openai:gpt-4o-mini"),
        embedding=EmbeddingConfig(provider="openai", model="text-embedding-3-small"),
        database=DatabaseConfig(base_dir=tmp_path),
        user_id="test-user",
    )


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


class TestRepoName:
    def test_derives_from_path(self, tmp_path: Path) -> None:
        assert _repo_name(tmp_path) == tmp_path.name

    def test_resolves_relative(self) -> None:
        name = _repo_name(Path("."))
        assert name == Path(".").resolve().name


class TestIngestCommits:
    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_calls_add_for_each_commit(
        self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        c1 = _make_commit(sha="aaa1111111111", subject="First")
        c2 = _make_commit(sha="bbb2222222222", subject="Second")
        mock_read.return_value = [c1, c2]
        mock_filter.return_value = [c1, c2]

        config = _make_config(tmp_path)
        mm = MagicMock()

        result = ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        assert mm.add.call_count == 2
        assert result.commits_processed == 2
        assert result.commits_skipped == 0
        assert result.errors == []
        # Verify user_id is passed
        for c in mm.add.call_args_list:
            assert c[1]["user_id"] == "test-user"

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_dry_run_skips_add(
        self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        c1 = _make_commit(subject="Feature")
        mock_read.return_value = [c1]
        mock_filter.return_value = [c1]

        config = _make_config(tmp_path)
        mm = MagicMock()

        result = ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            dry_run=True,
        )

        mm.add.assert_not_called()
        assert result.commits_processed == 1

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_skipped_count_reflects_filtering(
        self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        c1 = _make_commit(subject="Feature")
        c2 = _make_commit(subject="fix typo")
        mock_read.return_value = [c1, c2]
        mock_filter.return_value = [c1]  # c2 filtered out

        config = _make_config(tmp_path)
        mm = MagicMock()

        result = ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        assert result.commits_processed == 1
        assert result.commits_skipped == 1

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_no_filter_passed_through(
        self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        mock_read.return_value = []
        mock_filter.return_value = []

        config = _make_config(tmp_path)
        mm = MagicMock()

        ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            no_filter=True,
        )

        mock_filter.assert_called_once()
        assert mock_filter.call_args[1]["no_filter"] is True

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_error_in_add_continues(
        self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        c1 = _make_commit(sha="aaa1111111111", subject="First")
        c2 = _make_commit(sha="bbb2222222222", subject="Second")
        mock_read.return_value = [c1, c2]
        mock_filter.return_value = [c1, c2]

        config = _make_config(tmp_path)
        mm = MagicMock()
        mm.add.side_effect = [RuntimeError("API down"), None]

        result = ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        assert result.commits_processed == 1
        assert len(result.errors) == 1
        assert "aaa1111" in result.errors[0]

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_progress_callback(
        self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        c1 = _make_commit(sha="aaa1111111111", subject="First")
        c2 = _make_commit(sha="bbb2222222222", subject="Second")
        mock_read.return_value = [c1, c2]
        mock_filter.return_value = [c1, c2]

        config = _make_config(tmp_path)
        mm = MagicMock()
        progress = MagicMock()

        ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
            on_progress=progress,
        )

        assert progress.call_count == 2
        assert progress.call_args_list == [
            call(c1, 0, 2),
            call(c2, 1, 2),
        ]

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_empty_repo(self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path) -> None:
        mock_read.return_value = []
        mock_filter.return_value = []

        config = _make_config(tmp_path)
        mm = MagicMock()

        result = ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
        )

        mm.add.assert_not_called()
        assert result.commits_processed == 0
        assert result.commits_skipped == 0

    @patch("elastane.commit_ingest.time.sleep")
    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_rate_limiting(
        self,
        mock_filter: MagicMock,
        mock_read: MagicMock,
        mock_sleep: MagicMock,
        tmp_path: Path,
    ) -> None:
        c1 = _make_commit(sha="aaa1111111111", subject="First")
        c2 = _make_commit(sha="bbb2222222222", subject="Second")
        c3 = _make_commit(sha="ccc3333333333", subject="Third")
        mock_read.return_value = [c1, c2, c3]
        mock_filter.return_value = [c1, c2, c3]

        config = _make_config(tmp_path)
        mm = MagicMock()

        ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0.5,
        )

        # Sleep between commits, but not after the last one
        assert mock_sleep.call_count == 2
        mock_sleep.assert_called_with(0.5)

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.filter_commits")
    def test_enriched_text_contains_repo_name(
        self, mock_filter: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        c1 = _make_commit(sha="aaa1111111111", subject="Feature")
        mock_read.return_value = [c1]
        mock_filter.return_value = [c1]

        config = _make_config(tmp_path)
        mm = MagicMock()

        ingest_commits(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        enriched_text = mm.add.call_args[0][0]
        assert f"[Repository: {tmp_path.name}]" in enriched_text

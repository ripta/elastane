"""Tests for commit ingestion pipeline (bulk and catch-up modes)."""

from __future__ import annotations

import json
from pathlib import Path
from unittest.mock import MagicMock, call, patch

from elastane.commit_ingest import (
    _repo_name,
    ingest_commits,
    ingest_commits_catchup,
    load_commit_state,
    save_commit_state,
)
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


class TestCommitState:
    def test_load_missing_file(self, tmp_path: Path) -> None:
        path = tmp_path / "nonexistent.json"
        assert load_commit_state(path) is None

    def test_save_and_load(self, tmp_path: Path) -> None:
        path = tmp_path / "state.json"
        save_commit_state(path, "abc123def456")
        assert load_commit_state(path) == "abc123def456"

    def test_save_creates_parent_dirs(self, tmp_path: Path) -> None:
        path = tmp_path / "sub" / "dir" / "state.json"
        save_commit_state(path, "abc123")
        assert path.exists()
        assert load_commit_state(path) == "abc123"

    def test_load_corrupt_json(self, tmp_path: Path) -> None:
        path = tmp_path / "state.json"
        path.write_text("not json")
        assert load_commit_state(path) is None

    def test_load_missing_key(self, tmp_path: Path) -> None:
        path = tmp_path / "state.json"
        path.write_text(json.dumps({"other_key": "value"}))
        assert load_commit_state(path) is None

    def test_save_overwrites(self, tmp_path: Path) -> None:
        path = tmp_path / "state.json"
        save_commit_state(path, "old_sha")
        save_commit_state(path, "new_sha")
        assert load_commit_state(path) == "new_sha"


class TestIngestCommitsCatchup:
    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.sha_exists")
    def test_no_previous_state_falls_back_to_bulk(
        self, mock_sha_exists: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        c1 = _make_commit(sha="aaa1111111111", subject="First")
        c2 = _make_commit(sha="bbb2222222222", subject="Second")
        mock_read.return_value = [c1, c2]

        config = _make_config(tmp_path)
        mm = MagicMock()

        result = ingest_commits_catchup(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        # No previous state, so sha_exists should not be called
        mock_sha_exists.assert_not_called()
        # read_commits called with no revision range (bulk)
        mock_read.assert_called_with(tmp_path, revision_range=None)
        assert result.commits_processed == 2
        # State should be saved with last commit SHA
        state = load_commit_state(tmp_path / f"{config.project_slug}.commit-state.json")
        assert state == "bbb2222222222"

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.sha_exists")
    def test_valid_sha_uses_revision_range(
        self, mock_sha_exists: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        config = _make_config(tmp_path)
        state_path = tmp_path / f"{config.project_slug}.commit-state.json"
        save_commit_state(state_path, "old_sha_123456")

        mock_sha_exists.return_value = True
        c3 = _make_commit(sha="ccc3333333333", subject="Third")
        mock_read.return_value = [c3]

        mm = MagicMock()

        result = ingest_commits_catchup(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        mock_sha_exists.assert_called_once_with(tmp_path, "old_sha_123456")
        mock_read.assert_called_with(tmp_path, revision_range="old_sha_123456..HEAD")
        assert result.commits_processed == 1
        assert load_commit_state(state_path) == "ccc3333333333"

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.sha_exists")
    def test_rebase_detected_falls_back_to_bulk(
        self, mock_sha_exists: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        config = _make_config(tmp_path)
        state_path = tmp_path / f"{config.project_slug}.commit-state.json"
        save_commit_state(state_path, "rebased_sha_000")

        mock_sha_exists.return_value = False
        c1 = _make_commit(sha="ddd4444444444", subject="After rebase")
        mock_read.return_value = [c1]

        mm = MagicMock()

        result = ingest_commits_catchup(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        mock_sha_exists.assert_called_once_with(tmp_path, "rebased_sha_000")
        # Falls back to bulk (no revision range)
        mock_read.assert_called_with(tmp_path, revision_range=None)
        assert result.commits_processed == 1
        assert load_commit_state(state_path) == "ddd4444444444"

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.sha_exists")
    def test_no_new_commits(
        self, mock_sha_exists: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        config = _make_config(tmp_path)
        state_path = tmp_path / f"{config.project_slug}.commit-state.json"
        save_commit_state(state_path, "current_head_sha")

        mock_sha_exists.return_value = True
        mock_read.return_value = []

        mm = MagicMock()

        result = ingest_commits_catchup(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        mm.add.assert_not_called()
        assert result.commits_processed == 0
        # State unchanged — still the old SHA
        assert load_commit_state(state_path) == "current_head_sha"

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.sha_exists")
    def test_dry_run_does_not_save_state(
        self, mock_sha_exists: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        config = _make_config(tmp_path)
        state_path = tmp_path / f"{config.project_slug}.commit-state.json"

        c1 = _make_commit(sha="eee5555555555", subject="Feature")
        mock_read.return_value = [c1]

        mm = MagicMock()

        result = ingest_commits_catchup(
            tmp_path,
            config,
            memory_manager=mm,
            dry_run=True,
            rate_limit=0,
        )

        mm.add.assert_not_called()
        assert result.commits_processed == 1
        # No state file should be created on dry run
        assert not state_path.exists()

    @patch("elastane.commit_ingest.read_commits")
    @patch("elastane.commit_ingest.sha_exists")
    def test_saves_last_unfiltered_commit_sha(
        self, mock_sha_exists: MagicMock, mock_read: MagicMock, tmp_path: Path
    ) -> None:
        """The saved SHA should be the last commit from read_commits (before
        filtering), not the last filtered commit."""
        config = _make_config(tmp_path)
        state_path = tmp_path / f"{config.project_slug}.commit-state.json"

        c1 = _make_commit(sha="fff6666666666", subject="Feature")
        c2 = _make_commit(
            sha="ggg7777777777",
            subject="fix typo",  # This will be filtered as trivial
            parents=["fff6666666666"],
            diffstat=" README.md | 1 +\n 1 file changed, 1 insertion(+)\n",
        )
        mock_read.return_value = [c1, c2]

        mm = MagicMock()

        result = ingest_commits_catchup(
            tmp_path,
            config,
            memory_manager=mm,
            rate_limit=0,
        )

        # Only c1 should be ingested (c2 is trivial)
        assert result.commits_processed == 1
        assert result.commits_skipped == 1
        # But the saved SHA should be c2 (the latest commit, even though filtered)
        assert load_commit_state(state_path) == "ggg7777777777"

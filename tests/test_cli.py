"""Tests for elastane.cli."""

from __future__ import annotations

from pathlib import Path
from unittest.mock import MagicMock, patch

import pytest

from elastane.cli import build_parser, main


class TestDeprecationWarnings:
    """Every Python CLI command must emit a legacy warning to stderr (ADR-0006)."""

    def test_init_emits_deprecation_warning(self, capsys: object) -> None:
        mock_result = MagicMock()
        mock_result.project_toml_path = "/tmp/test/.elastane.toml"
        mock_result.user_toml_path = None
        mock_result.agent.value = "claude-code"
        mock_result.mcp_json = "{}"
        mock_result.warnings = []

        with (
            patch("sys.argv", ["elastane", "init"]),
            patch("elastane.cli.run_init", return_value=mock_result),
            patch("elastane.cli.write_init_result"),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "legacy" in captured.err
        assert "elastane init" in captured.err

    def test_ingest_docs_emits_deprecation_warning(self, tmp_path: Path, capsys: object) -> None:
        from elastane.ingest import IngestResult

        docs = tmp_path / "docs"
        docs.mkdir()
        mock_result = IngestResult(files_processed=0, chunks_ingested=0, files_skipped=0)

        with (
            patch("sys.argv", ["elastane", "ingest-docs", str(docs)]),
            patch("elastane.config.load_config", return_value=MagicMock()),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.ingest.ingest_documents", return_value=mock_result),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "legacy" in captured.err
        assert "elastane ingest-docs" in captured.err

    def test_ingest_commits_emits_deprecation_warning(self, tmp_path: Path, capsys: object) -> None:
        from elastane.commit_ingest import CommitIngestResult

        mock_result = CommitIngestResult(commits_processed=0, commits_skipped=0)

        with (
            patch("sys.argv", ["elastane", "ingest-commits", "--bulk", "--repo", str(tmp_path)]),
            patch("elastane.config.load_config", return_value=MagicMock()),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.commit_ingest.ingest_commits", return_value=mock_result),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "legacy" in captured.err
        assert "elastane ingest-commits" in captured.err

    def test_install_hook_emits_deprecation_warning(self, tmp_path: Path, capsys: object) -> None:
        hook_path = tmp_path / ".git" / "hooks" / "post-commit"

        with (
            patch("sys.argv", ["elastane", "install-hook", "--repo", str(tmp_path)]),
            patch("elastane.hooks.install_hook", return_value=hook_path),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "legacy" in captured.err
        assert "elastane install-hook" in captured.err

    def test_uninstall_hook_emits_deprecation_warning(self, tmp_path: Path, capsys: object) -> None:
        with (
            patch("sys.argv", ["elastane", "uninstall-hook", "--repo", str(tmp_path)]),
            patch("elastane.hooks.uninstall_hook", return_value=True),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "legacy" in captured.err
        assert "elastane uninstall-hook" in captured.err

    def test_install_cron_emits_deprecation_warning(self, tmp_path: Path, capsys: object) -> None:
        with (
            patch("sys.argv", ["elastane", "install-cron", "--repo", str(tmp_path)]),
            patch("elastane.hooks.install_cron", return_value="*/15 * * * * ..."),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "legacy" in captured.err
        assert "elastane install-cron" in captured.err

    def test_uninstall_cron_emits_deprecation_warning(self, tmp_path: Path, capsys: object) -> None:
        with (
            patch("sys.argv", ["elastane", "uninstall-cron", "--repo", str(tmp_path)]),
            patch("elastane.hooks.uninstall_cron", return_value=True),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "legacy" in captured.err
        assert "elastane uninstall-cron" in captured.err


class TestBuildParser:
    def test_no_command_exits(self) -> None:
        parser = build_parser()
        args = parser.parse_args([])
        assert args.command is None

    def test_init_command(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["init"])
        assert args.command == "init"
        assert args.agent is None
        assert args.non_interactive is False

    def test_init_with_agent(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["init", "--agent", "claude-code"])
        assert args.agent == "claude-code"

    def test_init_with_non_interactive(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["init", "--non-interactive"])
        assert args.non_interactive is True


class TestIngestDocsParser:
    def test_ingest_docs_command(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-docs", "/some/dir"])
        assert args.command == "ingest-docs"
        assert args.directory == "/some/dir"
        assert args.full is False
        assert args.dry_run is False

    def test_ingest_docs_with_full(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-docs", "/some/dir", "--full"])
        assert args.full is True

    def test_ingest_docs_with_dry_run(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-docs", "/some/dir", "--dry-run"])
        assert args.dry_run is True

    def test_ingest_docs_with_all_flags(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-docs", "/some/dir", "--full", "--dry-run"])
        assert args.full is True
        assert args.dry_run is True


class TestMain:
    def test_no_command_prints_help_and_exits(self) -> None:
        with patch("sys.argv", ["elastane"]):
            with pytest.raises(SystemExit) as exc_info:
                main()
            assert exc_info.value.code == 1

    def test_init_dispatches_to_run_init(self) -> None:
        mock_result = MagicMock()
        mock_result.project_toml_path = "/tmp/test/.elastane.toml"
        mock_result.user_toml_path = None
        mock_result.agent.value = "claude-code"
        mock_result.mcp_json = "{}"
        mock_result.warnings = []

        with (
            patch("sys.argv", ["elastane", "init"]),
            patch("elastane.cli.run_init", return_value=mock_result) as mock_run,
            patch("elastane.cli.write_init_result") as mock_write,
        ):
            main()
            mock_run.assert_called_once()
            mock_write.assert_called_once_with(mock_result)

    def test_elastane_error_exits_1(self) -> None:
        from elastane.exceptions import InitError

        with (
            patch("sys.argv", ["elastane", "init"]),
            patch("elastane.cli.run_init", side_effect=InitError("test error")),
        ):
            with pytest.raises(SystemExit) as exc_info:
                main()
            assert exc_info.value.code == 1


class TestIngestCommitsParser:
    def test_ingest_commits_command(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-commits", "--bulk"])
        assert args.command == "ingest-commits"
        assert args.bulk is True
        assert args.repo == "."
        assert args.no_filter is False
        assert args.dry_run is False

    def test_ingest_commits_with_repo(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-commits", "--bulk", "--repo", "/some/repo"])
        assert args.repo == "/some/repo"

    def test_ingest_commits_with_no_filter(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-commits", "--bulk", "--no-filter"])
        assert args.no_filter is True

    def test_ingest_commits_with_dry_run(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["ingest-commits", "--bulk", "--dry-run"])
        assert args.dry_run is True

    def test_ingest_commits_all_flags(self) -> None:
        parser = build_parser()
        args = parser.parse_args(
            ["ingest-commits", "--bulk", "--repo", "/r", "--no-filter", "--dry-run"]
        )
        assert args.bulk is True
        assert args.repo == "/r"
        assert args.no_filter is True
        assert args.dry_run is True


class TestIngestCommitsCommand:
    def _mock_config(self, tmp_path: Path) -> MagicMock:
        from elastane.config import DatabaseConfig, EmbeddingConfig, LlmConfig

        config = MagicMock()
        config.project_slug = "test-project"
        config.llm = LlmConfig(model="openai:gpt-4o-mini")
        config.embedding = EmbeddingConfig(provider="openai", model="text-embedding-3-small")
        config.database = DatabaseConfig(base_dir=tmp_path)
        config.user_id = "test-user"
        config.db_path = tmp_path / "test-project"
        return config

    def test_ingest_commits_dispatches_correctly(self, tmp_path: Path) -> None:
        from elastane.commit_ingest import CommitIngestResult

        config = self._mock_config(tmp_path)
        mock_mm = MagicMock()
        mock_result = CommitIngestResult(commits_processed=3, commits_skipped=1)

        with (
            patch("sys.argv", ["elastane", "ingest-commits", "--bulk", "--repo", str(tmp_path)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=mock_mm),
            patch("elastane.commit_ingest.ingest_commits", return_value=mock_result) as mock_ingest,
        ):
            main()
            mock_ingest.assert_called_once()
            call_kwargs = mock_ingest.call_args
            assert call_kwargs[0][0] == tmp_path.resolve()
            assert call_kwargs[0][1] is config
            assert call_kwargs[1]["memory_manager"] is mock_mm
            assert call_kwargs[1]["no_filter"] is False
            assert call_kwargs[1]["dry_run"] is False

    def test_ingest_commits_no_mode_flag_errors(self, tmp_path: Path) -> None:
        config = self._mock_config(tmp_path)

        with (
            patch("sys.argv", ["elastane", "ingest-commits", "--repo", str(tmp_path)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
        ):
            with pytest.raises(SystemExit) as exc_info:
                main()
            # argparse exits with code 2 for missing required mutually exclusive args
            assert exc_info.value.code == 2

    def test_ingest_commits_prints_summary(self, tmp_path: Path, capsys: object) -> None:
        from elastane.commit_ingest import CommitIngestResult

        config = self._mock_config(tmp_path)
        mock_result = CommitIngestResult(commits_processed=5, commits_skipped=2)

        with (
            patch("sys.argv", ["elastane", "ingest-commits", "--bulk", "--repo", str(tmp_path)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.commit_ingest.ingest_commits", return_value=mock_result),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "5 commits ingested" in captured.out
        assert "2 skipped" in captured.out

    def test_ingest_commits_prints_errors(self, tmp_path: Path, capsys: object) -> None:
        from elastane.commit_ingest import CommitIngestResult

        config = self._mock_config(tmp_path)
        mock_result = CommitIngestResult(
            commits_processed=1, commits_skipped=0, errors=["abc1234: API error"]
        )

        with (
            patch("sys.argv", ["elastane", "ingest-commits", "--bulk", "--repo", str(tmp_path)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.commit_ingest.ingest_commits", return_value=mock_result),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "1 error(s)" in captured.err
        assert "abc1234: API error" in captured.err


class TestInstallHookParser:
    def test_default_repo(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["install-hook"])
        assert args.command == "install-hook"
        assert args.repo == "."

    def test_with_repo(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["install-hook", "--repo", "/some/repo"])
        assert args.repo == "/some/repo"


class TestUninstallHookParser:
    def test_default_repo(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["uninstall-hook"])
        assert args.command == "uninstall-hook"
        assert args.repo == "."

    def test_with_repo(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["uninstall-hook", "--repo", "/some/repo"])
        assert args.repo == "/some/repo"


class TestInstallCronParser:
    def test_defaults(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["install-cron"])
        assert args.command == "install-cron"
        assert args.repo == "."
        assert args.interval == 15

    def test_custom_interval(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["install-cron", "--interval", "5"])
        assert args.interval == 5

    def test_with_repo(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["install-cron", "--repo", "/r"])
        assert args.repo == "/r"


class TestUninstallCronParser:
    def test_default_repo(self) -> None:
        parser = build_parser()
        args = parser.parse_args(["uninstall-cron"])
        assert args.command == "uninstall-cron"
        assert args.repo == "."


class TestInstallHookCommand:
    def test_dispatches_to_install_hook(self, tmp_path: Path) -> None:
        hook_path = tmp_path / ".git" / "hooks" / "post-commit"

        with (
            patch("sys.argv", ["elastane", "install-hook", "--repo", str(tmp_path)]),
            patch("elastane.hooks.install_hook", return_value=hook_path) as mock_install,
        ):
            main()
            mock_install.assert_called_once_with(tmp_path.resolve())


class TestUninstallHookCommand:
    def test_dispatches_to_uninstall_hook(self, tmp_path: Path) -> None:
        with (
            patch("sys.argv", ["elastane", "uninstall-hook", "--repo", str(tmp_path)]),
            patch("elastane.hooks.uninstall_hook", return_value=True) as mock_uninstall,
        ):
            main()
            mock_uninstall.assert_called_once_with(tmp_path.resolve())


class TestInstallCronCommand:
    def test_dispatches_to_install_cron(self, tmp_path: Path) -> None:
        with (
            patch(
                "sys.argv",
                ["elastane", "install-cron", "--repo", str(tmp_path), "--interval", "10"],
            ),
            patch("elastane.hooks.install_cron", return_value="*/10 * * * * ...") as mock_install,
        ):
            main()
            mock_install.assert_called_once_with(tmp_path.resolve(), interval_minutes=10)


class TestUninstallCronCommand:
    def test_dispatches_to_uninstall_cron(self, tmp_path: Path) -> None:
        with (
            patch("sys.argv", ["elastane", "uninstall-cron", "--repo", str(tmp_path)]),
            patch("elastane.hooks.uninstall_cron", return_value=True) as mock_uninstall,
        ):
            main()
            mock_uninstall.assert_called_once_with(tmp_path.resolve())


class TestIngestDocsCommand:
    def _mock_config(self, tmp_path: Path) -> MagicMock:
        from elastane.config import DatabaseConfig, EmbeddingConfig, LlmConfig

        config = MagicMock()
        config.project_slug = "test-project"
        config.llm = LlmConfig(model="openai:gpt-4o-mini")
        config.embedding = EmbeddingConfig(provider="openai", model="text-embedding-3-small")
        config.database = DatabaseConfig(base_dir=tmp_path)
        config.user_id = "test-user"
        config.db_path = tmp_path / "test-project"
        return config

    def test_ingest_docs_dispatches_correctly(self, tmp_path: Path) -> None:
        from elastane.ingest import IngestResult

        docs = tmp_path / "docs"
        docs.mkdir()

        config = self._mock_config(tmp_path)
        mock_mm = MagicMock()
        mock_result = IngestResult(files_processed=1, chunks_ingested=3, files_skipped=0)

        with (
            patch("sys.argv", ["elastane", "ingest-docs", str(docs)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=mock_mm),
            patch("elastane.ingest.ingest_documents", return_value=mock_result) as mock_ingest,
        ):
            main()
            mock_ingest.assert_called_once()
            call_kwargs = mock_ingest.call_args
            assert call_kwargs[0][0] == docs  # directory
            assert call_kwargs[0][1] is config
            assert call_kwargs[1]["memory_manager"] is mock_mm
            assert call_kwargs[1]["full"] is False
            assert call_kwargs[1]["dry_run"] is False

    def test_ingest_docs_full_flag_passed(self, tmp_path: Path) -> None:
        from elastane.ingest import IngestResult

        docs = tmp_path / "docs"
        docs.mkdir()

        config = self._mock_config(tmp_path)
        mock_result = IngestResult(files_processed=0, chunks_ingested=0, files_skipped=0)

        with (
            patch("sys.argv", ["elastane", "ingest-docs", str(docs), "--full"]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.ingest.ingest_documents", return_value=mock_result) as mock_ingest,
        ):
            main()
            assert mock_ingest.call_args[1]["full"] is True

    def test_ingest_docs_dry_run_flag_passed(self, tmp_path: Path) -> None:
        from elastane.ingest import IngestResult

        docs = tmp_path / "docs"
        docs.mkdir()

        config = self._mock_config(tmp_path)
        mock_result = IngestResult(files_processed=0, chunks_ingested=0, files_skipped=0)

        with (
            patch("sys.argv", ["elastane", "ingest-docs", str(docs), "--dry-run"]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.ingest.ingest_documents", return_value=mock_result) as mock_ingest,
        ):
            main()
            assert mock_ingest.call_args[1]["dry_run"] is True

    def test_ingest_docs_prints_summary(self, tmp_path: Path, capsys: object) -> None:
        from elastane.ingest import IngestResult

        docs = tmp_path / "docs"
        docs.mkdir()

        config = self._mock_config(tmp_path)
        mock_result = IngestResult(files_processed=2, chunks_ingested=5, files_skipped=1)

        with (
            patch("sys.argv", ["elastane", "ingest-docs", str(docs)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.ingest.ingest_documents", return_value=mock_result),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "2 files" in captured.out
        assert "5 chunks" in captured.out
        assert "1 skipped" in captured.out

    def test_ingest_docs_prints_errors(self, tmp_path: Path, capsys: object) -> None:
        from elastane.ingest import IngestResult

        docs = tmp_path / "docs"
        docs.mkdir()

        config = self._mock_config(tmp_path)
        mock_result = IngestResult(
            files_processed=1,
            chunks_ingested=2,
            files_skipped=0,
            errors=["bad.md: LLM error"],
        )

        with (
            patch("sys.argv", ["elastane", "ingest-docs", str(docs)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
            patch("elastane.ingest.ingest_documents", return_value=mock_result),
        ):
            main()

        captured = capsys.readouterr()  # type: ignore[union-attr]
        assert "1 error(s)" in captured.err
        assert "bad.md: LLM error" in captured.err

    def test_ingest_docs_invalid_directory(self, tmp_path: Path) -> None:
        nonexistent = tmp_path / "nope"
        config = self._mock_config(tmp_path)

        with (
            patch("sys.argv", ["elastane", "ingest-docs", str(nonexistent)]),
            patch("elastane.config.load_config", return_value=config),
            patch("elastane.cli._build_memory_manager", return_value=MagicMock()),
        ):
            with pytest.raises(SystemExit) as exc_info:
                main()
            assert exc_info.value.code == 1

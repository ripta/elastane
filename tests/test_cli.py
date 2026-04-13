"""Tests for elastane.cli."""

from __future__ import annotations

from unittest.mock import MagicMock, patch

import pytest

from elastane.cli import build_parser, main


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

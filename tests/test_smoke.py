"""Smoke tests for the full elastane init flow.

These tests exercise the complete path from CLI entry point through file
creation, verifying that the init wizard produces valid config files and
MCP JSON output.
"""

from __future__ import annotations

import tomllib
from pathlib import Path
from unittest.mock import patch

import pytest

from elastane.cli import main
from elastane.init import run_init as _real_run_init


def _make_stdin(responses: list[str]):
    """Return a callable that yields *responses* in order, for use as input_fn."""
    it = iter(responses)

    def _input(prompt: str = "") -> str:
        return next(it)

    return _input


def _wrap_run_init(responses: list[str]):
    """Return a ``run_init`` wrapper that injects *responses* as input_fn."""
    input_fn = _make_stdin(responses)

    def _wrapped(**kwargs):
        kwargs.setdefault("input_fn", input_fn)
        return _real_run_init(**kwargs)

    return _wrapped


class TestInitSmoke:
    """End-to-end: CLI entry point -> file creation -> content verification."""

    def test_defaults(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
    ) -> None:
        """Run ``elastane init`` accepting all defaults and verify outputs."""
        project_dir = tmp_path / "my-project"
        project_dir.mkdir()

        user_config_path = tmp_path / "user_config" / "elastane" / "config.toml"

        monkeypatch.chdir(project_dir)
        monkeypatch.setenv("OPENAI_API_KEY", "sk-test")
        monkeypatch.setattr("elastane.init.DEFAULT_USER_CONFIG_PATH", user_config_path)

        # 6 prompts: slug, llm, embedding_provider, embedding_model, db_dir, user_id
        monkeypatch.setattr(
            "elastane.cli.run_init", _wrap_run_init(["", "", "", "", "", ""])
        )

        with patch("sys.argv", ["elastane", "init", "--agent", "claude-code"]):
            main()

        # Project TOML
        project_toml_path = project_dir / ".elastane.toml"
        assert project_toml_path.exists()

        with open(project_toml_path, "rb") as f:
            data = tomllib.load(f)

        assert data["project"]["slug"] == "my-project"
        assert data["llm"]["model"] == "openai:gpt-4o-mini"
        assert data["embedding"]["provider"] == "openai"
        assert data["embedding"]["model"] == "text-embedding-3-small"
        # database and user sections are omitted when they match defaults
        assert "database" not in data
        assert "user" not in data

        # User config created (did not previously exist)
        assert user_config_path.exists()

        # MCP JSON in stdout
        captured = capsys.readouterr()
        assert "grafeo-memory" in captured.out
        assert "mcpServers" in captured.out

    def test_custom_values(
        self, tmp_path: Path, monkeypatch: pytest.MonkeyPatch, capsys: pytest.CaptureFixture[str]
    ) -> None:
        """Run ``elastane init`` with custom inputs and verify they propagate."""
        project_dir = tmp_path / "custom-proj"
        project_dir.mkdir()

        user_config_path = tmp_path / "uc" / "config.toml"

        responses = [
            "my-slug",
            "anthropic:claude-haiku-4.5",
            "voyageai",
            "voyage-3",
            "~/.local/share/custom/dbs",
            "alice",
        ]

        monkeypatch.chdir(project_dir)
        monkeypatch.setenv("ANTHROPIC_API_KEY", "sk-ant")
        monkeypatch.setenv("VOYAGE_API_KEY", "pa-voy")
        monkeypatch.setattr("elastane.init.DEFAULT_USER_CONFIG_PATH", user_config_path)
        monkeypatch.setattr("elastane.cli.run_init", _wrap_run_init(responses))

        with patch("sys.argv", ["elastane", "init", "--agent", "claude-code"]):
            main()

        with open(project_dir / ".elastane.toml", "rb") as f:
            data = tomllib.load(f)

        assert data["project"]["slug"] == "my-slug"
        assert data["llm"]["model"] == "anthropic:claude-haiku-4.5"
        assert data["embedding"]["provider"] == "voyageai"
        assert data["embedding"]["model"] == "voyage-3"
        assert data["database"]["base_dir"] == "~/.local/share/custom/dbs"
        assert data["user"]["id"] == "alice"

        # MCP JSON references the custom model
        captured = capsys.readouterr()
        assert "anthropic:claude-haiku-4.5" in captured.out

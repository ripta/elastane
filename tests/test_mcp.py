"""Tests for elastane.mcp — MCP JSON fragment generation and agent detection."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from elastane.config import DatabaseConfig, ElastaneConfig, EmbeddingConfig, LlmConfig
from elastane.mcp import (
    Agent,
    build_mcp_fragment,
    build_mcp_server_entry,
    detect_agents,
    render_mcp_json,
)


def _make_config(
    *,
    slug: str = "myproject",
    llm_model: str = "openai:gpt-4o-mini",
    embedding_provider: str = "openai",
    embedding_model: str = "text-embedding-3-small",
    base_dir: Path = Path("/data/dbs"),
    user_id: str = "alice",
) -> ElastaneConfig:
    return ElastaneConfig(
        project_slug=slug,
        llm=LlmConfig(model=llm_model),
        embedding=EmbeddingConfig(provider=embedding_provider, model=embedding_model),
        database=DatabaseConfig(base_dir=base_dir),
        user_id=user_id,
    )


class TestBuildMcpServerEntry:
    def test_command_is_uvx(self) -> None:
        entry = build_mcp_server_entry(_make_config())
        assert entry.command == "uvx"

    @pytest.mark.parametrize(
        ("provider", "expected_from"),
        [
            ("openai", "grafeo-memory[openai,mcp]"),
            ("mistral", "grafeo-memory[mistral,mcp]"),
            ("cohere", "grafeo-memory[mcp]"),
            ("unknown", "grafeo-memory[mcp]"),
        ],
    )
    def test_provider_extras(self, provider: str, expected_from: str) -> None:
        config = _make_config(embedding_provider=provider)
        entry = build_mcp_server_entry(config)
        assert entry.args == ["--from", expected_from, "grafeo-memory-mcp"]

    def test_env_vars(self) -> None:
        config = _make_config(
            llm_model="openai:gpt-4o-mini",
            slug="proj",
            base_dir=Path("/data/dbs"),
            user_id="bob",
        )
        entry = build_mcp_server_entry(config)
        assert entry.env == {
            "GRAFEO_MEMORY_MODEL": "openai:gpt-4o-mini",
            "GRAFEO_MEMORY_DB": str(Path("/data/dbs/proj.db")),
            "GRAFEO_MEMORY_USER": "bob",
        }

    def test_db_path_uses_slug(self) -> None:
        config = _make_config(slug="my-app", base_dir=Path("/srv/elastane"))
        entry = build_mcp_server_entry(config)
        assert entry.env["GRAFEO_MEMORY_DB"] == str(Path("/srv/elastane/my-app.db"))


class TestBuildMcpFragment:
    def test_server_key(self) -> None:
        fragment = build_mcp_fragment(_make_config())
        assert "grafeo-memory" in fragment.mcpServers

    def test_single_entry(self) -> None:
        fragment = build_mcp_fragment(_make_config())
        assert len(fragment.mcpServers) == 1


class TestRenderMcpJson:
    def test_valid_json(self) -> None:
        output = render_mcp_json(_make_config())
        parsed = json.loads(output)
        assert "mcpServers" in parsed

    def test_round_trip(self) -> None:
        config = _make_config()
        output = render_mcp_json(config)
        parsed = json.loads(output)
        fragment = build_mcp_fragment(config)
        assert parsed == fragment.model_dump()

    def test_custom_indent(self) -> None:
        output = render_mcp_json(_make_config(), indent=4)
        assert "    " in output


class TestDetectAgents:
    def test_no_agents(self, tmp_path: Path) -> None:
        agents = detect_agents(home=tmp_path, project_dir=tmp_path)
        assert agents == []

    def test_claude_code_via_claude_json(self, tmp_path: Path) -> None:
        (tmp_path / ".claude.json").write_text("{}")
        agents = detect_agents(home=tmp_path, project_dir=tmp_path)
        assert agents == [Agent.CLAUDE_CODE]

    def test_claude_code_via_mcp_json(self, tmp_path: Path) -> None:
        (tmp_path / ".claude").mkdir()
        (tmp_path / ".claude" / "mcp.json").write_text("{}")
        agents = detect_agents(home=tmp_path, project_dir=tmp_path)
        assert agents == [Agent.CLAUDE_CODE]

    def test_claude_dedup_both_paths(self, tmp_path: Path) -> None:
        (tmp_path / ".claude.json").write_text("{}")
        (tmp_path / ".claude").mkdir()
        (tmp_path / ".claude" / "mcp.json").write_text("{}")
        agents = detect_agents(home=tmp_path, project_dir=tmp_path)
        assert agents == [Agent.CLAUDE_CODE]

    def test_cursor_detected(self, tmp_path: Path) -> None:
        (tmp_path / ".cursor").mkdir()
        (tmp_path / ".cursor" / "mcp.json").write_text("{}")
        agents = detect_agents(home=tmp_path, project_dir=tmp_path)
        assert agents == [Agent.CURSOR]

    def test_both_detected(self, tmp_path: Path) -> None:
        (tmp_path / ".claude.json").write_text("{}")
        (tmp_path / ".cursor").mkdir()
        (tmp_path / ".cursor" / "mcp.json").write_text("{}")
        agents = detect_agents(home=tmp_path, project_dir=tmp_path)
        assert agents == [Agent.CLAUDE_CODE, Agent.CURSOR]

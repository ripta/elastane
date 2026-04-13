"""MCP JSON fragment generator for coding agent integration."""

from __future__ import annotations

import enum
import json
from pathlib import Path

from pydantic import BaseModel

from elastane.config import ElastaneConfig

_PROVIDER_EXTRAS: dict[str, str] = {
    "openai": "openai",
    "mistral": "mistral",
}

_SERVER_NAME = "grafeo-memory"


class Agent(enum.Enum):
    """Supported coding agents."""

    CLAUDE_CODE = "claude-code"
    CURSOR = "cursor"


class McpServerEntry(BaseModel):
    """A single MCP server entry in the mcpServers block."""

    command: str
    args: list[str]
    env: dict[str, str]


class McpFragment(BaseModel):
    """Complete mcpServers JSON fragment."""

    mcpServers: dict[str, McpServerEntry]


def build_mcp_server_entry(config: ElastaneConfig) -> McpServerEntry:
    """Build a grafeo-memory MCP server entry from a resolved config."""
    extra = _PROVIDER_EXTRAS.get(config.embedding.provider)
    from_spec = f"grafeo-memory[{extra},mcp]" if extra else "grafeo-memory[mcp]"

    return McpServerEntry(
        command="uvx",
        args=["--from", from_spec, "grafeo-memory-mcp"],
        env={
            "GRAFEO_MEMORY_MODEL": config.llm.model,
            "GRAFEO_MEMORY_DB": str(config.db_path),
            "GRAFEO_MEMORY_USER": config.user_id,
        },
    )


def build_mcp_fragment(config: ElastaneConfig) -> McpFragment:
    """Build a complete mcpServers fragment wrapping the server entry."""
    entry = build_mcp_server_entry(config)
    return McpFragment(mcpServers={_SERVER_NAME: entry})


def render_mcp_json(config: ElastaneConfig, indent: int = 2) -> str:
    """Render the MCP fragment as a formatted JSON string."""
    fragment = build_mcp_fragment(config)
    return json.dumps(fragment.model_dump(), indent=indent)


def detect_agents(
    home: Path | None = None,
    project_dir: Path | None = None,
) -> list[Agent]:
    """Detect installed coding agents by scanning known config paths.

    Returns a list of detected agents (may be empty).
    """
    if home is None:
        home = Path.home()
    if project_dir is None:
        project_dir = Path.cwd()

    agents: list[Agent] = []

    claude_paths = [
        home / ".claude.json",
        home / ".claude" / "mcp.json",
    ]
    if any(p.exists() for p in claude_paths):
        agents.append(Agent.CLAUDE_CODE)

    cursor_path = project_dir / ".cursor" / "mcp.json"
    if cursor_path.exists():
        agents.append(Agent.CURSOR)

    return agents

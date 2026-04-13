"""Setup wizard for elastane init."""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path

from elastane.config import (
    DEFAULT_DB_BASE_DIR,
    DEFAULT_USER_CONFIG_PATH,
    DEFAULT_USER_ID,
    DatabaseConfig,
    ElastaneConfig,
    EmbeddingConfig,
    LlmConfig,
    check_embedding_model_lock,
)
from elastane.exceptions import EmbeddingModelLockedError, InitError
from elastane.mcp import Agent, detect_agents, render_mcp_json
from elastane.prompts import (
    prompt_choice,
    prompt_value,
    render_project_toml,
    render_user_toml,
    validate_llm_model,
)
from elastane.providers import check_provider_env, provider_from_model_string


@dataclass
class InitResult:
    """Result of the init wizard."""

    project_toml: str
    project_toml_path: Path
    user_toml: str | None
    user_toml_path: Path | None
    mcp_json: str
    agent: Agent
    warnings: list[str] = field(default_factory=list)


def run_init(
    *,
    project_dir: Path | None = None,
    agent_override: str | None = None,
    non_interactive: bool = False,
    environ: dict[str, str] | None = None,
    input_fn: Callable[[str], str] = input,
    print_fn: Callable[..., None] = print,
) -> InitResult:
    """Run the init wizard and return the result without writing files."""
    if project_dir is None:
        project_dir = Path.cwd()
    if environ is None:
        import os

        environ = dict(os.environ)

    project_toml_path = project_dir / ".elastane.toml"
    warnings: list[str] = []

    # Check for existing config
    if project_toml_path.exists():
        if non_interactive:
            raise InitError(
                f"{project_toml_path} already exists (use interactive mode to overwrite)"
            )
        answer = input_fn(f"{project_toml_path} already exists. Overwrite? [y/N]: ").strip().lower()
        if answer not in ("y", "yes"):
            raise InitError("Aborted by user")

    if non_interactive:
        raise InitError("Non-interactive mode requires all values via flags (not yet supported)")

    print_fn("\nInitializing elastane for this project.\n")

    # Collect configuration values
    default_slug = project_dir.name
    slug = prompt_value("Project slug", default=default_slug, input_fn=input_fn)

    llm_model = prompt_value(
        "LLM model (provider:model)",
        default="openai:gpt-4o-mini",
        validator=validate_llm_model,
        input_fn=input_fn,
    )

    embedding_provider = prompt_value(
        "Embedding provider",
        default="openai",
        input_fn=input_fn,
    )

    embedding_model = prompt_value(
        "Embedding model",
        default="text-embedding-3-small",
        input_fn=input_fn,
    )

    db_base_dir = prompt_value(
        "Database directory",
        default=str(DEFAULT_DB_BASE_DIR),
        input_fn=input_fn,
    )

    user_id = prompt_value(
        "User ID",
        default=DEFAULT_USER_ID,
        input_fn=input_fn,
    )

    # Validate provider env vars
    llm_provider = provider_from_model_string(llm_model)
    for provider in {llm_provider, embedding_provider}:
        missing = check_provider_env(provider, environ)
        for var in missing:
            warnings.append(f"{var} is not set — grafeo-memory will need it at runtime.")

    # Build config for embedding lock check and MCP generation
    config = ElastaneConfig(
        project_slug=slug,
        llm=LlmConfig(model=llm_model),
        embedding=EmbeddingConfig(provider=embedding_provider, model=embedding_model),
        database=DatabaseConfig(base_dir=Path(db_base_dir).expanduser()),
        user_id=user_id,
    )

    # Check embedding model lock
    try:
        check_embedding_model_lock(config)
    except EmbeddingModelLockedError as e:
        warnings.append(str(e))

    # Detect or select agent
    if agent_override:
        try:
            agent = Agent(agent_override)
        except ValueError:
            valid = ", ".join(a.value for a in Agent)
            raise InitError(f"Unknown agent {agent_override!r}. Valid: {valid}") from None
    else:
        detected = detect_agents(project_dir=project_dir)
        if not detected:
            warnings.append("No coding agent detected. Defaulting to claude-code.")
            agent = Agent.CLAUDE_CODE
        elif len(detected) == 1:
            agent = detected[0]
        else:
            agent_names = [a.value for a in detected]
            chosen = prompt_choice(
                "Multiple agents detected, pick one",
                agent_names,
                default=agent_names[0],
                input_fn=input_fn,
            )
            agent = Agent(chosen)

    # Render outputs
    project_toml = render_project_toml(
        slug=slug,
        llm_model=llm_model,
        embedding_provider=embedding_provider,
        embedding_model=embedding_model,
        db_base_dir=db_base_dir,
        user_id=user_id,
    )

    mcp_json = render_mcp_json(config)

    # User config: only generate if it doesn't exist
    user_config_path = DEFAULT_USER_CONFIG_PATH.expanduser()
    if user_config_path.exists():
        user_toml = None
        user_toml_path = None
    else:
        user_toml = render_user_toml(
            llm_model=llm_model,
            embedding_provider=embedding_provider,
            embedding_model=embedding_model,
            user_id=user_id if user_id != DEFAULT_USER_ID else None,
        )
        user_toml_path = user_config_path

    return InitResult(
        project_toml=project_toml,
        project_toml_path=project_toml_path,
        user_toml=user_toml,
        user_toml_path=user_toml_path,
        mcp_json=mcp_json,
        agent=agent,
        warnings=warnings,
    )


def write_init_result(result: InitResult) -> None:
    """Write the config files from an InitResult to disk."""
    result.project_toml_path.write_text(result.project_toml)

    if result.user_toml is not None and result.user_toml_path is not None:
        result.user_toml_path.parent.mkdir(parents=True, exist_ok=True)
        result.user_toml_path.write_text(result.user_toml)

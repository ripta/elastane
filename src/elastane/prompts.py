"""Interactive prompt helpers and TOML rendering for elastane."""

from __future__ import annotations

from collections.abc import Callable

from elastane.config import DEFAULT_DB_BASE_DIR, DEFAULT_USER_ID


def prompt_value(
    label: str,
    default: str | None = None,
    validator: Callable[[str], str] | None = None,
    *,
    input_fn: Callable[[str], str] = input,
) -> str:
    """Prompt the user for a value. Re-prompts on validation error."""
    suffix = f" [{default}]" if default else ""
    while True:
        raw = input_fn(f"{label}{suffix}: ").strip()
        if not raw and default is not None:
            raw = default
        if not raw:
            input_fn("  A value is required. ")
            continue
        if validator is not None:
            try:
                raw = validator(raw)
            except ValueError as e:
                input_fn(f"  {e} ")
                continue
        return raw


def prompt_choice(
    label: str,
    choices: list[str],
    default: str | None = None,
    *,
    input_fn: Callable[[str], str] = input,
) -> str:
    """Prompt the user to pick from a numbered list of choices."""
    for i, choice in enumerate(choices, 1):
        marker = " (default)" if choice == default else ""
        input_fn(f"  {i}. {choice}{marker}")
    suffix = f" [{default}]" if default else ""
    while True:
        raw = input_fn(f"{label}{suffix}: ").strip()
        if not raw and default is not None:
            return default
        try:
            idx = int(raw)
        except ValueError:
            if raw in choices:
                return raw
            input_fn(f"  Enter a number 1-{len(choices)} or a choice name. ")
            continue
        if 1 <= idx <= len(choices):
            return choices[idx - 1]
        input_fn(f"  Enter a number 1-{len(choices)}. ")


def validate_llm_model(value: str) -> str:
    """Validate 'provider:model' format. Raises ValueError on failure."""
    if ":" not in value:
        raise ValueError(
            f"LLM model must be provider:model format (e.g. openai:gpt-4o-mini), got {value!r}"
        )
    provider, model = value.split(":", 1)
    if not provider or not model:
        raise ValueError(
            f"LLM model must have non-empty provider and model name, got {value!r}"
        )
    return value


def _toml_quote(value: str) -> str:
    """Quote a string for TOML basic string."""
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def render_project_toml(
    slug: str,
    llm_model: str,
    embedding_provider: str,
    embedding_model: str,
    db_base_dir: str | None = None,
    user_id: str | None = None,
) -> str:
    """Render a .elastane.toml string. Omits sections where values match defaults."""
    sections: list[str] = []

    sections.append(f"[project]\nslug = {_toml_quote(slug)}")
    sections.append(f"[llm]\nmodel = {_toml_quote(llm_model)}")
    sections.append(
        f"[embedding]\nprovider = {_toml_quote(embedding_provider)}\n"
        f"model = {_toml_quote(embedding_model)}"
    )

    if db_base_dir and db_base_dir != str(DEFAULT_DB_BASE_DIR):
        sections.append(f"[database]\nbase_dir = {_toml_quote(db_base_dir)}")

    if user_id and user_id != DEFAULT_USER_ID:
        sections.append(f"[user]\nid = {_toml_quote(user_id)}")

    return "\n\n".join(sections) + "\n"


def render_user_toml(
    llm_model: str | None = None,
    embedding_provider: str | None = None,
    embedding_model: str | None = None,
    user_id: str | None = None,
) -> str:
    """Render a ~/.config/elastane/config.toml string."""
    sections: list[str] = []

    if llm_model:
        sections.append(f"[llm]\nmodel = {_toml_quote(llm_model)}")

    if embedding_provider or embedding_model:
        lines = ["[embedding]"]
        if embedding_provider:
            lines.append(f"provider = {_toml_quote(embedding_provider)}")
        if embedding_model:
            lines.append(f"model = {_toml_quote(embedding_model)}")
        sections.append("\n".join(lines))

    if user_id:
        sections.append(f"[user]\nid = {_toml_quote(user_id)}")

    if not sections:
        return "# elastane user configuration\n# See: https://github.com/ripta/elastane\n"

    return "\n\n".join(sections) + "\n"

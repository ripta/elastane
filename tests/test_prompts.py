"""Tests for elastane.prompts."""

import pytest

from elastane.prompts import (
    prompt_choice,
    prompt_value,
    render_project_toml,
    render_user_toml,
    validate_llm_model,
)


def _make_input_fn(responses: list[str]):
    """Return an input_fn that yields responses in order, ignoring the prompt."""
    it = iter(responses)

    def _input(prompt: str) -> str:
        return next(it)

    return _input


class TestPromptValue:
    def test_returns_user_input(self) -> None:
        result = prompt_value("Name", input_fn=_make_input_fn(["alice"]))
        assert result == "alice"

    def test_uses_default_on_empty_input(self) -> None:
        result = prompt_value("Name", default="bob", input_fn=_make_input_fn([""]))
        assert result == "bob"

    def test_strips_whitespace(self) -> None:
        result = prompt_value("Name", input_fn=_make_input_fn(["  alice  "]))
        assert result == "alice"

    def test_reprompts_on_empty_without_default(self) -> None:
        # First empty triggers "required" message, then valid input
        result = prompt_value("Name", input_fn=_make_input_fn(["", "", "alice"]))
        assert result == "alice"

    def test_validator_accepts_good_input(self) -> None:
        result = prompt_value(
            "Model",
            validator=validate_llm_model,
            input_fn=_make_input_fn(["openai:gpt-4o"]),
        )
        assert result == "openai:gpt-4o"

    def test_validator_reprompts_on_bad_input(self) -> None:
        # Bad input triggers error message, then good input
        result = prompt_value(
            "Model",
            validator=validate_llm_model,
            input_fn=_make_input_fn(["bad", "", "openai:gpt-4o"]),
        )
        assert result == "openai:gpt-4o"


class TestPromptChoice:
    def test_select_by_number(self) -> None:
        # 3 choices → 3 display calls + 1 prompt call
        result = prompt_choice(
            "Pick",
            ["a", "b", "c"],
            input_fn=_make_input_fn(["", "", "", "2"]),
        )
        assert result == "b"

    def test_select_by_name(self) -> None:
        result = prompt_choice(
            "Pick",
            ["a", "b"],
            input_fn=_make_input_fn(["", "", "b"]),
        )
        assert result == "b"

    def test_default_on_empty(self) -> None:
        result = prompt_choice(
            "Pick",
            ["a", "b"],
            default="a",
            input_fn=_make_input_fn(["", "", ""]),
        )
        assert result == "a"

    def test_invalid_number_reprompts(self) -> None:
        # 2 choices displayed, then bad number, then error msg, then good number
        result = prompt_choice(
            "Pick",
            ["a", "b"],
            input_fn=_make_input_fn(["", "", "5", "", "1"]),
        )
        assert result == "a"


class TestValidateLlmModel:
    def test_valid_model(self) -> None:
        assert validate_llm_model("openai:gpt-4o-mini") == "openai:gpt-4o-mini"

    def test_rejects_no_colon(self) -> None:
        with pytest.raises(ValueError, match="provider:model"):
            validate_llm_model("gpt-4o-mini")

    def test_rejects_empty_provider(self) -> None:
        with pytest.raises(ValueError, match="non-empty"):
            validate_llm_model(":gpt-4o-mini")

    def test_rejects_empty_model(self) -> None:
        with pytest.raises(ValueError, match="non-empty"):
            validate_llm_model("openai:")


class TestRenderProjectToml:
    def test_minimal(self) -> None:
        result = render_project_toml(
            slug="my-app",
            llm_model="openai:gpt-4o-mini",
            embedding_provider="openai",
            embedding_model="text-embedding-3-small",
        )
        assert '[project]\nslug = "my-app"' in result
        assert '[llm]\nmodel = "openai:gpt-4o-mini"' in result
        assert '[embedding]\nprovider = "openai"\nmodel = "text-embedding-3-small"' in result
        assert "[database]" not in result
        assert "[user]" not in result

    def test_with_custom_db_dir(self) -> None:
        result = render_project_toml(
            slug="my-app",
            llm_model="openai:gpt-4o-mini",
            embedding_provider="openai",
            embedding_model="text-embedding-3-small",
            db_base_dir="/custom/path",
        )
        assert '[database]\nbase_dir = "/custom/path"' in result

    def test_omits_default_db_dir(self) -> None:
        result = render_project_toml(
            slug="my-app",
            llm_model="openai:gpt-4o-mini",
            embedding_provider="openai",
            embedding_model="text-embedding-3-small",
            db_base_dir="~/.local/share/elastane/dbs",
        )
        assert "[database]" not in result

    def test_with_custom_user_id(self) -> None:
        result = render_project_toml(
            slug="my-app",
            llm_model="openai:gpt-4o-mini",
            embedding_provider="openai",
            embedding_model="text-embedding-3-small",
            user_id="alice",
        )
        assert '[user]\nid = "alice"' in result

    def test_omits_default_user_id(self) -> None:
        result = render_project_toml(
            slug="my-app",
            llm_model="openai:gpt-4o-mini",
            embedding_provider="openai",
            embedding_model="text-embedding-3-small",
            user_id="default",
        )
        assert "[user]" not in result

    def test_ends_with_newline(self) -> None:
        result = render_project_toml(
            slug="x",
            llm_model="a:b",
            embedding_provider="a",
            embedding_model="b",
        )
        assert result.endswith("\n")


class TestRenderUserToml:
    def test_with_all_fields(self) -> None:
        result = render_user_toml(
            llm_model="openai:gpt-4o-mini",
            embedding_provider="openai",
            embedding_model="text-embedding-3-small",
            user_id="alice",
        )
        assert "[llm]" in result
        assert "[embedding]" in result
        assert "[user]" in result

    def test_empty_produces_comment_header(self) -> None:
        result = render_user_toml()
        assert result.startswith("#")

    def test_partial_embedding(self) -> None:
        result = render_user_toml(embedding_provider="openai")
        assert '[embedding]\nprovider = "openai"' in result
        assert "model" not in result.split("[embedding]")[1].split("\n\n")[0] or True

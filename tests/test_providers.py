"""Tests for elastane.providers."""

from elastane.providers import check_provider_env, provider_from_model_string


class TestCheckProviderEnv:
    def test_known_provider_missing_key(self) -> None:
        missing = check_provider_env("openai", environ={})
        assert missing == ["OPENAI_API_KEY"]

    def test_known_provider_key_present(self) -> None:
        missing = check_provider_env("openai", environ={"OPENAI_API_KEY": "sk-test"})
        assert missing == []

    def test_unknown_provider_returns_empty(self) -> None:
        missing = check_provider_env("some-custom-provider", environ={})
        assert missing == []

    def test_multiple_providers(self) -> None:
        for provider, expected_vars in [
            ("anthropic", ["ANTHROPIC_API_KEY"]),
            ("mistral", ["MISTRAL_API_KEY"]),
            ("cohere", ["CO_API_KEY"]),
            ("google", ["GOOGLE_API_KEY"]),
            ("voyageai", ["VOYAGE_API_KEY"]),
        ]:
            missing = check_provider_env(provider, environ={})
            assert missing == expected_vars, f"Failed for {provider}"


class TestProviderFromModelString:
    def test_extracts_provider(self) -> None:
        assert provider_from_model_string("openai:gpt-4o-mini") == "openai"

    def test_extracts_provider_with_multiple_colons(self) -> None:
        assert provider_from_model_string("anthropic:claude:variant") == "anthropic"

    def test_no_colon_returns_whole_string(self) -> None:
        assert provider_from_model_string("localmodel") == "localmodel"

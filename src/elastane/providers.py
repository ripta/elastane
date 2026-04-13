"""Provider-to-environment-variable mapping for elastane."""

from __future__ import annotations

import os

PROVIDER_ENV_VARS: dict[str, list[str]] = {
    "openai": ["OPENAI_API_KEY"],
    "anthropic": ["ANTHROPIC_API_KEY"],
    "mistral": ["MISTRAL_API_KEY"],
    "cohere": ["CO_API_KEY"],
    "google": ["GOOGLE_API_KEY"],
    "voyageai": ["VOYAGE_API_KEY"],
}


def check_provider_env(
    provider: str,
    environ: dict[str, str] | None = None,
) -> list[str]:
    """Return list of missing env vars for the given provider.

    Returns empty list if provider is unknown or all required vars are set.
    """
    if environ is None:
        environ = os.environ  # type: ignore[assignment]
    required = PROVIDER_ENV_VARS.get(provider, [])
    return [var for var in required if var not in environ]


def provider_from_model_string(model_string: str) -> str:
    """Extract provider name from a pydantic-ai model string ('provider:model')."""
    return model_string.split(":", 1)[0]

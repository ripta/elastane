"""Shared test fixtures for elastane."""

from pathlib import Path

import pytest


@pytest.fixture
def write_toml(tmp_path: Path):
    """Write a TOML string to a temp file and return its path."""

    def _write(filename: str, content: str) -> Path:
        path = tmp_path / filename
        path.write_text(content)
        return path

    return _write

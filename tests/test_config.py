"""Tests for elastane configuration loading, merging, and validation."""

import sqlite3
from pathlib import Path

import pytest

from elastane.config import (
    ConfigPartial,
    ElastaneConfig,
    EmbeddingPartial,
    LlmPartial,
    ProjectPartial,
    check_embedding_model_lock,
    load_config,
    merge_partials,
    read_toml_file,
)
from elastane.exceptions import (
    ConfigError,
    ConfigFileNotFoundError,
    ConfigValidationError,
    EmbeddingModelLockedError,
)

# --- read_toml_file ---


class TestReadTomlFile:
    def test_valid_full_config(self, write_toml):
        path = write_toml(
            "full.toml",
            """\
[project]
slug = "myproject"

[llm]
model = "openai:gpt-4o-mini"

[embedding]
provider = "openai"
model = "text-embedding-3-small"

[database]
base_dir = "/tmp/dbs"

[user]
id = "alice"
""",
        )
        result = read_toml_file(path)
        assert result.project.slug == "myproject"
        assert result.llm.model == "openai:gpt-4o-mini"
        assert result.embedding.provider == "openai"
        assert result.embedding.model == "text-embedding-3-small"
        assert result.database.base_dir == "/tmp/dbs"
        assert result.user.id == "alice"

    def test_empty_file(self, write_toml):
        path = write_toml("empty.toml", "")
        result = read_toml_file(path)
        assert result.project.slug is None
        assert result.llm.model is None

    def test_partial_config(self, write_toml):
        path = write_toml("partial.toml", '[llm]\nmodel = "openai:gpt-4o"\n')
        result = read_toml_file(path)
        assert result.llm.model == "openai:gpt-4o"
        assert result.embedding.provider is None

    def test_invalid_toml(self, write_toml):
        path = write_toml("bad.toml", "[broken")
        with pytest.raises(ConfigError, match="invalid TOML"):
            read_toml_file(path)

    def test_unknown_sections_ignored(self, write_toml):
        path = write_toml("unknown.toml", "[unknown]\nfoo = 1\n")
        result = read_toml_file(path)
        assert result.project.slug is None


# --- merge_partials ---


_merge_cases = [
    pytest.param(
        LlmPartial(model="user-model"),
        LlmPartial(model="project-model"),
        "project-model",
        id="project-overrides-user",
    ),
    pytest.param(
        LlmPartial(model="user-model"),
        LlmPartial(),
        "user-model",
        id="user-fills-gap",
    ),
    pytest.param(
        LlmPartial(),
        LlmPartial(),
        None,
        id="both-empty",
    ),
]


class TestMergePartials:
    @pytest.mark.parametrize("user_llm,project_llm,expected_model", _merge_cases)
    def test_llm_merge(self, user_llm, project_llm, expected_model):
        user = ConfigPartial(llm=user_llm)
        project = ConfigPartial(llm=project_llm)
        merged = merge_partials(user, project)
        assert merged.llm.model == expected_model

    def test_project_slug_from_project(self):
        user = ConfigPartial()
        project = ConfigPartial(project=ProjectPartial(slug="foo"))
        merged = merge_partials(user, project)
        assert merged.project.slug == "foo"

    def test_per_field_merge_within_section(self):
        user = ConfigPartial(embedding=EmbeddingPartial(provider="openai"))
        project = ConfigPartial(embedding=EmbeddingPartial(model="custom-embed"))
        merged = merge_partials(user, project)
        assert merged.embedding.provider == "openai"
        assert merged.embedding.model == "custom-embed"


# --- load_config ---


class TestLoadConfig:
    def _write_project_toml(self, tmp_path: Path, content: str) -> Path:
        path = tmp_path / ".elastane.toml"
        path.write_text(content)
        return path

    def _write_user_toml(self, tmp_path: Path, content: str) -> Path:
        path = tmp_path / "user.toml"
        path.write_text(content)
        return path

    _MINIMAL_PROJECT = """\
[project]
slug = "test"

[llm]
model = "openai:gpt-4o-mini"

[embedding]
provider = "openai"
model = "text-embedding-3-small"
"""

    def test_happy_path(self, tmp_path):
        project = self._write_project_toml(tmp_path, self._MINIMAL_PROJECT)
        user = self._write_user_toml(tmp_path, "")
        config = load_config(project_config_path=project, user_config_path=user)
        assert config.project_slug == "test"
        assert config.llm.model == "openai:gpt-4o-mini"
        assert config.embedding.provider == "openai"
        assert config.user_id == "default"

    def test_no_user_config(self, tmp_path):
        project = self._write_project_toml(tmp_path, self._MINIMAL_PROJECT)
        missing_user = tmp_path / "nonexistent.toml"
        config = load_config(project_config_path=project, user_config_path=missing_user)
        assert config.project_slug == "test"

    def test_no_project_config(self, tmp_path):
        missing = tmp_path / "nonexistent.toml"
        with pytest.raises(ConfigFileNotFoundError, match="project config not found"):
            load_config(project_config_path=missing, user_config_path=tmp_path / "u.toml")

    def test_missing_project_slug(self, tmp_path):
        project = self._write_project_toml(
            tmp_path,
            """\
[llm]
model = "openai:gpt-4o"

[embedding]
provider = "openai"
model = "text-embedding-3-small"
""",
        )
        user = self._write_user_toml(tmp_path, "")
        with pytest.raises(ConfigValidationError, match=r"project\.slug is required"):
            load_config(project_config_path=project, user_config_path=user)

    def test_missing_embedding(self, tmp_path):
        project = self._write_project_toml(
            tmp_path,
            """\
[project]
slug = "test"

[llm]
model = "openai:gpt-4o"
""",
        )
        user = self._write_user_toml(tmp_path, "")
        with pytest.raises(ConfigValidationError, match="embedding"):
            load_config(project_config_path=project, user_config_path=user)

    def test_invalid_llm_model_string(self, tmp_path):
        project = self._write_project_toml(
            tmp_path,
            """\
[project]
slug = "test"

[llm]
model = "no-colon"

[embedding]
provider = "openai"
model = "text-embedding-3-small"
""",
        )
        user = self._write_user_toml(tmp_path, "")
        with pytest.raises(ConfigValidationError, match="provider:model"):
            load_config(project_config_path=project, user_config_path=user)

    def test_path_expansion(self, tmp_path):
        project = self._write_project_toml(
            tmp_path,
            """\
[project]
slug = "test"

[llm]
model = "openai:gpt-4o-mini"

[embedding]
provider = "openai"
model = "text-embedding-3-small"

[database]
base_dir = "~/custom/dbs"
""",
        )
        user = self._write_user_toml(tmp_path, "")
        config = load_config(project_config_path=project, user_config_path=user)
        assert not str(config.database.base_dir).startswith("~")
        assert str(config.database.base_dir).endswith("custom/dbs")

    def test_user_defaults_applied(self, tmp_path):
        project = self._write_project_toml(
            tmp_path,
            """\
[project]
slug = "test"

[embedding]
provider = "openai"
model = "text-embedding-3-small"
""",
        )
        user = self._write_user_toml(
            tmp_path,
            """\
[llm]
model = "anthropic:claude-haiku-4.5"

[user]
id = "alice"
""",
        )
        config = load_config(project_config_path=project, user_config_path=user)
        assert config.llm.model == "anthropic:claude-haiku-4.5"
        assert config.user_id == "alice"


# --- check_embedding_model_lock ---


def _create_meta_db(db_path: Path, embedding_model: str | None = None) -> None:
    conn = sqlite3.connect(str(db_path))
    conn.execute("CREATE TABLE elastane_meta (key TEXT PRIMARY KEY, value TEXT)")
    if embedding_model is not None:
        conn.execute(
            "INSERT INTO elastane_meta (key, value) VALUES (?, ?)",
            ("embedding_model", embedding_model),
        )
    conn.commit()
    conn.close()


def _make_config(tmp_path: Path, embedding_model: str = "text-embedding-3-small") -> ElastaneConfig:
    from elastane.config import DatabaseConfig, EmbeddingConfig, LlmConfig

    # base_dir is the parent; db_path = base_dir / slug = tmp_path / "test"
    return ElastaneConfig(
        project_slug="test",
        llm=LlmConfig(model="openai:gpt-4o-mini"),
        embedding=EmbeddingConfig(provider="openai", model=embedding_model),
        database=DatabaseConfig(base_dir=tmp_path),
        user_id="default",
    )


class TestCheckEmbeddingModelLock:
    def test_no_db_dir(self, tmp_path):
        config = _make_config(tmp_path)
        # db_path directory (tmp_path / "test") does not exist
        check_embedding_model_lock(config)

    def test_empty_db_dir(self, tmp_path):
        project_dir = tmp_path / "test"
        project_dir.mkdir()
        config = _make_config(tmp_path)
        check_embedding_model_lock(config)

    def test_db_no_meta_table(self, tmp_path):
        project_dir = tmp_path / "test"
        project_dir.mkdir()
        db_path = project_dir / "scratch.db"
        sqlite3.connect(str(db_path)).close()
        config = _make_config(tmp_path)
        check_embedding_model_lock(config)

    def test_db_meta_table_no_embedding_key(self, tmp_path):
        project_dir = tmp_path / "test"
        project_dir.mkdir()
        _create_meta_db(project_dir / "scratch.db")
        config = _make_config(tmp_path)
        check_embedding_model_lock(config)

    def test_matching_model(self, tmp_path):
        project_dir = tmp_path / "test"
        project_dir.mkdir()
        _create_meta_db(project_dir / "scratch.db", "text-embedding-3-small")
        config = _make_config(tmp_path)
        check_embedding_model_lock(config)

    def test_mismatched_model(self, tmp_path):
        project_dir = tmp_path / "test"
        project_dir.mkdir()
        _create_meta_db(project_dir / "scratch.db", "text-embedding-3-small")
        config = _make_config(tmp_path, embedding_model="nomic-embed-text")
        with pytest.raises(EmbeddingModelLockedError) as exc_info:
            check_embedding_model_lock(config)
        assert exc_info.value.locked_model == "text-embedding-3-small"
        assert exc_info.value.requested_model == "nomic-embed-text"

    def test_multiple_dbs_first_mismatch(self, tmp_path):
        project_dir = tmp_path / "test"
        project_dir.mkdir()
        _create_meta_db(project_dir / "alpha.db", "text-embedding-3-small")
        _create_meta_db(project_dir / "beta.db", "nomic-embed-text")
        config = _make_config(tmp_path)
        # alpha.db matches, but beta.db does not
        with pytest.raises(EmbeddingModelLockedError) as exc_info:
            check_embedding_model_lock(config)
        assert "beta.db" in exc_info.value.db_path


# --- ElastaneConfig.db_path / db_path_for ---


class TestDbPath:
    @pytest.mark.parametrize(
        "base_dir,slug,expected_suffix",
        [
            pytest.param("/data/dbs", "elastane", "/data/dbs/elastane", id="standard"),
            pytest.param("/tmp/dbs", "myproject", "/tmp/dbs/myproject", id="custom"),
        ],
    )
    def test_db_path(self, base_dir, slug, expected_suffix):
        from elastane.config import DatabaseConfig, EmbeddingConfig, LlmConfig

        config = ElastaneConfig(
            project_slug=slug,
            llm=LlmConfig(model="openai:gpt-4o-mini"),
            embedding=EmbeddingConfig(provider="openai", model="text-embedding-3-small"),
            database=DatabaseConfig(base_dir=Path(base_dir)),
            user_id="default",
        )
        assert str(config.db_path) == expected_suffix


class TestDbPathFor:
    @pytest.mark.parametrize(
        "base_dir,slug,layer,expected",
        [
            pytest.param("/data/dbs", "proj", "scratch", "/data/dbs/proj/scratch.db", id="scratch"),
            pytest.param(
                "/tmp/dbs", "proj", "verified", "/tmp/dbs/proj/verified.db", id="verified"
            ),
            pytest.param(
                "/data/dbs", "proj", "_timeline", "/data/dbs/proj/_timeline.db", id="timeline"
            ),
        ],
    )
    def test_db_path_for(self, base_dir, slug, layer, expected):
        from elastane.config import DatabaseConfig, EmbeddingConfig, LlmConfig

        config = ElastaneConfig(
            project_slug=slug,
            llm=LlmConfig(model="openai:gpt-4o-mini"),
            embedding=EmbeddingConfig(provider="openai", model="text-embedding-3-small"),
            database=DatabaseConfig(base_dir=Path(base_dir)),
            user_id="default",
        )
        assert str(config.db_path_for(layer)) == expected

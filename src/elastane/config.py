"""Configuration loading and validation for elastane."""

import sqlite3
import tomllib
from pathlib import Path

from pydantic import BaseModel, ConfigDict, field_validator

from elastane.exceptions import (
    ConfigError,
    ConfigFileNotFoundError,
    ConfigValidationError,
    EmbeddingModelLockedError,
)

DEFAULT_USER_CONFIG_PATH = Path("~/.config/elastane/config.toml")
DEFAULT_DB_BASE_DIR = Path("~/.local/share/elastane/dbs")
DEFAULT_USER_ID = "default"

EMBEDDING_META_TABLE = "elastane_meta"
EMBEDDING_MODEL_KEY = "embedding_model"


# --- Partial models (one TOML file, everything optional) ---


class LlmPartial(BaseModel):
    model_config = ConfigDict(extra="ignore")
    model: str | None = None


class EmbeddingPartial(BaseModel):
    model_config = ConfigDict(extra="ignore")
    provider: str | None = None
    model: str | None = None


class DatabasePartial(BaseModel):
    model_config = ConfigDict(extra="ignore")
    base_dir: str | None = None


class UserPartial(BaseModel):
    model_config = ConfigDict(extra="ignore")
    id: str | None = None


class ProjectPartial(BaseModel):
    model_config = ConfigDict(extra="ignore")
    slug: str | None = None


class ConfigPartial(BaseModel):
    """Represents one TOML config file. All fields optional."""

    model_config = ConfigDict(extra="ignore")
    project: ProjectPartial = ProjectPartial()
    llm: LlmPartial = LlmPartial()
    embedding: EmbeddingPartial = EmbeddingPartial()
    database: DatabasePartial = DatabasePartial()
    user: UserPartial = UserPartial()


# --- Resolved models (fully validated) ---


class LlmConfig(BaseModel):
    model: str

    @field_validator("model")
    @classmethod
    def validate_model_string(cls, v: str) -> str:
        if ":" not in v:
            raise ValueError(
                f"LLM model must be a pydantic-ai model string (provider:model), got {v!r}"
            )
        return v


class EmbeddingConfig(BaseModel):
    provider: str
    model: str


class DatabaseConfig(BaseModel):
    base_dir: Path


class ElastaneConfig(BaseModel):
    """Fully resolved and validated elastane configuration."""

    project_slug: str
    llm: LlmConfig
    embedding: EmbeddingConfig
    database: DatabaseConfig
    user_id: str

    @property
    def db_path(self) -> Path:
        """Return the project database directory (one DB per layer lives inside)."""
        return self.database.base_dir / self.project_slug

    def db_path_for(self, layer_name: str) -> Path:
        """Return the database file path for a specific layer."""
        return self.db_path / f"{layer_name}.db"


# --- Merge logic ---


def merge_partials(user: ConfigPartial, project: ConfigPartial) -> ConfigPartial:
    """Merge user-level and project-level config. Project fields override user fields."""
    return ConfigPartial(
        project=ProjectPartial(
            slug=project.project.slug or user.project.slug,
        ),
        llm=LlmPartial(
            model=project.llm.model or user.llm.model,
        ),
        embedding=EmbeddingPartial(
            provider=project.embedding.provider or user.embedding.provider,
            model=project.embedding.model or user.embedding.model,
        ),
        database=DatabasePartial(
            base_dir=project.database.base_dir or user.database.base_dir,
        ),
        user=UserPartial(
            id=project.user.id or user.user.id,
        ),
    )


# --- TOML reader ---


def read_toml_file(path: Path) -> ConfigPartial:
    """Read a single TOML file and return a ConfigPartial."""
    try:
        with open(path, "rb") as f:
            data = tomllib.load(f)
    except tomllib.TOMLDecodeError as e:
        raise ConfigError(f"invalid TOML in {path}: {e}") from e
    return ConfigPartial.model_validate(data)


# --- Config loader ---


def load_config(
    project_config_path: Path = Path(".elastane.toml"),
    user_config_path: Path | None = None,
) -> ElastaneConfig:
    """Load, merge, and validate configuration from user and project TOML files."""
    if user_config_path is None:
        user_config_path = DEFAULT_USER_CONFIG_PATH.expanduser()

    user_config_path = user_config_path.expanduser()
    project_config_path = project_config_path.expanduser()

    if user_config_path.exists():
        user_partial = read_toml_file(user_config_path)
    else:
        user_partial = ConfigPartial()

    if not project_config_path.exists():
        raise ConfigFileNotFoundError(f"project config not found: {project_config_path}")

    project_partial = read_toml_file(project_config_path)
    merged = merge_partials(user_partial, project_partial)

    slug = merged.project.slug
    if not slug:
        raise ConfigValidationError("project.slug is required in project config")

    embedding_provider = merged.embedding.provider
    embedding_model = merged.embedding.model
    if not embedding_provider or not embedding_model:
        raise ConfigValidationError("embedding.provider and embedding.model are required")

    llm_model = merged.llm.model
    if not llm_model:
        raise ConfigValidationError("llm.model is required")

    base_dir_str = merged.database.base_dir
    base_dir = Path(base_dir_str).expanduser() if base_dir_str else DEFAULT_DB_BASE_DIR.expanduser()

    user_id = merged.user.id or DEFAULT_USER_ID

    try:
        return ElastaneConfig(
            project_slug=slug,
            llm=LlmConfig(model=llm_model),
            embedding=EmbeddingConfig(provider=embedding_provider, model=embedding_model),
            database=DatabaseConfig(base_dir=base_dir),
            user_id=user_id,
        )
    except ValueError as e:
        raise ConfigValidationError(str(e)) from e


# --- Embedding model lock ---


def check_embedding_model_lock(config: ElastaneConfig) -> None:
    """Raise EmbeddingModelLockedError if any layer DB has vectors with a different embedding model.

    Scans all ``*.db`` files in the project database directory.
    Does nothing if the directory does not exist or contains no databases with a
    recorded embedding model.
    """
    db_dir = config.db_path
    if not db_dir.exists():
        return

    for db_file in sorted(db_dir.glob("*.db")):
        try:
            conn = sqlite3.connect(f"file:{db_file}?mode=ro", uri=True)
        except sqlite3.OperationalError:
            continue

        try:
            cursor = conn.execute(
                "SELECT name FROM sqlite_master WHERE type='table' AND name=?",
                (EMBEDDING_META_TABLE,),
            )
            if cursor.fetchone() is None:
                continue

            cursor = conn.execute(
                f"SELECT value FROM {EMBEDDING_META_TABLE} WHERE key=?",
                (EMBEDDING_MODEL_KEY,),
            )
            row = cursor.fetchone()
            if row is None:
                continue

            locked_model = row[0]
            if locked_model != config.embedding.model:
                raise EmbeddingModelLockedError(
                    db_path=str(db_file),
                    locked_model=locked_model,
                    requested_model=config.embedding.model,
                )
        finally:
            conn.close()

"""Exception hierarchy for elastane."""


class ElastaneError(Exception):
    """Base exception for all elastane errors."""


class ConfigError(ElastaneError):
    """Error in configuration loading or validation."""


class ConfigFileNotFoundError(ConfigError):
    """A required configuration file was not found."""


class ConfigValidationError(ConfigError):
    """Configuration values failed validation."""


class AgentNotDetectedError(ElastaneError):
    """No supported coding agent was detected."""


class InitError(ElastaneError):
    """Error during the init wizard."""


class IngestionError(ElastaneError):
    """Error during document ingestion."""


class CommitReaderError(ElastaneError):
    """Error reading git commit history."""


class HookError(ElastaneError):
    """Error during hook or cron installation/uninstallation."""


class EmbeddingModelLockedError(ConfigError):
    """Attempted to change embedding model on a database that already has vectors."""

    def __init__(self, db_path: str, locked_model: str, requested_model: str) -> None:
        self.db_path = db_path
        self.locked_model = locked_model
        self.requested_model = requested_model
        super().__init__(
            f"Embedding model is locked to {locked_model!r} for database {db_path!r}, "
            f"but config specifies {requested_model!r}. "
            f"Delete the database to use a different embedding model."
        )

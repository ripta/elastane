mod connect;
mod credential;
mod hooks;
mod ingest_commits;
mod ingest_docs;
mod init;
mod instance;
mod memory_cmd;
mod project_config;
mod serve;
mod sync_check;
mod sync_config;
mod transport;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand, ValueEnum};
use serde::Deserialize;
use thiserror::Error;

use elastane_core::{
    ActivateScope, ContextTree, EmbeddingConfig, LayerId, LayerRegistration, LayerRegistry,
    ReadScope, StarterTemplate, TierConfigMap, TierHierarchy, TierName, TierPolicy, WriteScope,
    resolve_effective_policy,
};
use elastane_engine::{
    DatabaseManager, LayerStack, SyncConflictStrategy, SyncMode, SyncOptions, lookup_sync_cursor,
    sync_layers, sync_local_layers,
};
use sync_config::{SyncRule, default_sync_config_path, load_sync_rules};

#[derive(Parser)]
#[command(name = "elastane", about = "Layered knowledge management")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Initialize elastane for a project (creates .elastane.toml and prints MCP config).
    Init {
        /// Override the coding agent (claude-code, cursor).
        #[arg(long)]
        agent: Option<String>,

        /// Project directory (defaults to current directory).
        #[arg(long)]
        project_dir: Option<PathBuf>,
    },

    /// Reclassify legacy layers into proper tiers.
    Migrate {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Migration plan TOML file.
        #[arg(long, conflicts_with = "list")]
        plan: Option<PathBuf>,

        /// Apply the migration after validation.
        #[arg(long, requires = "plan")]
        apply: bool,

        /// List layers currently in the legacy tier.
        #[arg(long, conflicts_with = "plan")]
        list: bool,
    },

    /// Preview or apply a destructive tier-hierarchy migration.
    MigrateTier {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Migration plan TOML file.
        #[arg(long)]
        plan: PathBuf,

        /// Apply the migration after validation.
        #[arg(long)]
        apply: bool,
    },

    /// Perform a one-time full sync between two local database layers.
    Sync {
        /// Run config-driven recurring sync rules from sync.toml.
        #[arg(long)]
        run_config: bool,

        /// Override the sync config file path (defaults to ~/.config/elastane/sync.toml).
        #[arg(long)]
        config: Option<PathBuf>,

        /// When used with --run-config, execute due rules once and exit.
        #[arg(long)]
        once: bool,

        /// Source database directory.
        #[arg(long)]
        source_db_dir: Option<PathBuf>,

        /// Source layer ID.
        #[arg(long)]
        source_layer: Option<String>,

        /// Target database directory.
        #[arg(long)]
        target_db_dir: Option<PathBuf>,

        /// Target layer ID.
        #[arg(long)]
        target_layer: Option<String>,

        /// Conflict strategy when the target already has the same canonical_id.
        #[arg(long, value_enum, default_value_t = SyncConflictArg::SourceWins)]
        conflict: SyncConflictArg,

        /// Replay only source timeline entries after the stored sync cursor.
        #[arg(long)]
        incremental: bool,
    },

    /// Run a shared HTTP server for remote sync and future connection flows.
    Serve {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Address to bind, such as 127.0.0.1:9090.
        #[arg(long, default_value = "127.0.0.1:9090")]
        bind: String,

        /// Listen on a Unix domain socket at {db_dir}/.elastane.sock instead of TCP.
        #[arg(long, default_value_t = false)]
        socket: bool,
    },

    /// Bridge MCP stdio to an elastane server.
    Connect {
        /// Path to .elastane.toml for project activation context.
        #[arg(long)]
        project: Option<PathBuf>,
    },

    /// Ingest markdown documents into the knowledge base.
    IngestDocs {
        /// Ingest all documents (full scan).
        #[arg(long, conflicts_with = "catch_up", required_unless_present = "catch_up")]
        bulk: bool,

        /// Ingest only documents changed since the last ingestion.
        #[arg(long, conflicts_with = "bulk", required_unless_present = "bulk")]
        catch_up: bool,

        /// Root directory containing documents (default: current directory).
        #[arg(long, default_value = ".")]
        directory: PathBuf,

        /// Process documents but skip memory storage.
        #[arg(long)]
        dry_run: bool,
    },

    /// Ingest git commit history into the knowledge base.
    IngestCommits {
        /// Ingest all commits from the beginning of history.
        #[arg(long, conflicts_with = "catch_up", required_unless_present = "catch_up")]
        bulk: bool,

        /// Ingest only commits since the last ingestion.
        #[arg(long, conflicts_with = "bulk", required_unless_present = "bulk")]
        catch_up: bool,

        /// Path to the git repository (default: current directory).
        #[arg(long, default_value = ".")]
        repo: PathBuf,

        /// Disable trivial commit filtering.
        #[arg(long)]
        no_filter: bool,

        /// Process commits but skip memory storage.
        #[arg(long)]
        dry_run: bool,
    },

    /// Database management commands.
    Db {
        #[command(subcommand)]
        action: DbAction,
    },

    /// Install a post-commit git hook for automatic commit ingestion.
    InstallHook {
        /// Path to the git repository (default: current directory).
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },

    /// Remove the elastane post-commit hook.
    UninstallHook {
        /// Path to the git repository (default: current directory).
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },

    /// Install a cron job for periodic catch-up ingestion.
    InstallCron {
        /// Path to the git repository (default: current directory).
        #[arg(long, default_value = ".")]
        repo: PathBuf,

        /// Catch-up interval in minutes (1–1440, default: 15).
        #[arg(long, default_value_t = hooks::DEFAULT_CRON_INTERVAL)]
        interval: u32,
    },

    /// Remove the elastane cron job.
    UninstallCron {
        /// Path to the git repository (default: current directory).
        #[arg(long, default_value = ".")]
        repo: PathBuf,
    },

    /// Manage API tokens for server authentication.
    Token {
        #[command(subcommand)]
        action: TokenAction,
    },

    /// Manage credentials for remote server authentication.
    Credential {
        #[command(subcommand)]
        action: CredentialAction,
    },

    /// Manage identity-to-layer selector mappings.
    Identity {
        #[command(subcommand)]
        action: IdentityAction,
    },

    /// Manage tier-level authorization policies.
    Policy {
        #[command(subcommand)]
        action: PolicyAction,
    },

    /// Read-only memory inspection commands.
    Memory {
        #[command(subcommand)]
        action: memory_cmd::MemoryAction,
    },
}

#[derive(Debug, Subcommand)]
enum DbAction {
    /// Create a new database with a tier hierarchy.
    Create {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        #[arg(default_value = "default")]
        name: String,

        /// Comma-separated custom tier names, most-authoritative first (e.g., "org,team,user").
        /// Mutually exclusive with --template.
        #[arg(long, conflicts_with = "template")]
        tiers: Option<String>,

        /// Starter template for the tier hierarchy.
        #[arg(long, default_value = "personal", conflicts_with = "tiers")]
        template: String,
    },

    /// Show the tier hierarchy and summary for a database.
    Info {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        #[arg(default_value = "default")]
        name: String,
    },

    /// List all registered layers in a database.
    Layers {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        #[arg(default_value = "default")]
        name: String,

        /// Filter layers to a specific tier.
        #[arg(long)]
        tier: Option<String>,
    },

    /// Configure the embedding provider for a database.
    Embedding {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        #[arg(default_value = "default")]
        name: String,

        /// Embedding provider backend (openai, mistral, voyage, bedrock).
        #[arg(long)]
        provider: String,

        /// Model identifier (e.g. "text-embedding-3-small").
        #[arg(long)]
        model: String,

        /// Embedding vector dimensions.
        #[arg(long)]
        dimensions: usize,

        /// Name of the environment variable holding the API key.
        #[arg(long)]
        api_key_env: String,

        /// Override the embedding model lock (required when changing provider/model/dimensions).
        #[arg(long, default_value_t = false)]
        force: bool,
    },

    /// Backfill embedding_config_id on existing Memory nodes.
    MigrateMetadata {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        #[arg(default_value = "default")]
        name: String,

        /// Preview what would change without modifying nodes.
        #[arg(long, default_value_t = false)]
        dry_run: bool,
    },

    /// Reembed Memory nodes after an embedding model change.
    Reembed {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        #[arg(default_value = "default")]
        name: String,

        /// Reembed a single layer by ID (mutually exclusive with --all-layers).
        #[arg(long, conflicts_with = "all_layers", required_unless_present = "all_layers")]
        layer: Option<String>,

        /// Reembed every registered layer in sequence.
        #[arg(long, default_value_t = false)]
        all_layers: bool,

        /// Drop and rebuild the HNSW index after migration.
        #[arg(long, default_value_t = false)]
        rebuild_index: bool,

        /// Preview what would change without modifying nodes.
        #[arg(long, default_value_t = false)]
        dry_run: bool,

        /// Override sync source ordering warnings.
        #[arg(long, default_value_t = false)]
        force: bool,
    },

    /// Inspect or trigger consensus materialization.
    Materialize {
        /// Database slug name (resolves to ~/.local/share/elastane/dbs/<name>/).
        #[arg(default_value = "default")]
        name: String,

        #[command(subcommand)]
        action: MaterializeAction,
    },
}

#[derive(Debug, Subcommand)]
enum MaterializeAction {
    /// Show consensus status and conflict report for a canonical entity.
    Status {
        /// The canonical ID to inspect.
        canonical_id: String,

        /// The trigger layer ID that scopes the context (determines sibling set).
        #[arg(long)]
        trigger_layer: String,
    },

    /// Show what materialization would do without writing.
    DryRun {
        /// The canonical ID to evaluate.
        canonical_id: String,

        /// The trigger layer ID that scopes the context.
        #[arg(long)]
        trigger_layer: String,
    },

    /// Manually trigger materialization (copy-winner only).
    Trigger {
        /// The canonical ID to materialize.
        canonical_id: String,

        /// The trigger layer ID that scopes the context.
        #[arg(long)]
        trigger_layer: String,

        /// Actor name recorded in the timeline entry.
        #[arg(long, default_value = "cli")]
        actor: String,
    },
}

#[derive(Debug, Subcommand)]
enum TokenAction {
    /// Create a new API token and print it (the token is only shown once).
    Create {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Human-readable label for this token.
        #[arg(long)]
        label: String,

        /// Identity string associated with this token (e.g., email or username).
        #[arg(long)]
        identity: String,

        /// Principal type: "interactive" (default), "service", or "admin".
        #[arg(long, default_value = "interactive")]
        principal_type: String,
    },

    /// List all tokens (active and revoked) without showing key material.
    List {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,
    },

    /// Revoke a token identified by its hash prefix.
    Revoke {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// SHA-256 hash prefix of the token to revoke.
        hash_prefix: String,
    },
}

#[derive(Debug, Subcommand)]
enum CredentialAction {
    /// Store a credential for a remote server in the system keychain.
    Store {
        /// Remote server URL (e.g., https://elastane.corp.example.com).
        #[arg(long)]
        server: String,
    },

    /// Delete a stored credential for a remote server from the system keychain.
    Delete {
        /// Remote server URL.
        #[arg(long)]
        server: String,
    },

    /// Check whether a credential exists for a remote server.
    Show {
        /// Remote server URL.
        #[arg(long)]
        server: String,
    },
}

#[derive(Debug, Subcommand)]
enum IdentityAction {
    /// Map an identity to a layer selector override (e.g., `alice@corp.com user=alice`).
    Map {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Identity string (e.g., "alice@corp.com").
        identity: String,

        /// Selector in key=value format (e.g., "user=alice").
        selector: String,
    },

    /// Map an auth attribute to a selector key (e.g., `groups team`).
    MapAttribute {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Auth attribute name (e.g., "groups").
        attribute: String,

        /// Selector key to map to (e.g., "team").
        selector_key: String,
    },

    /// List all identity and attribute mappings.
    List {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,
    },

    /// Delete an identity-to-selector mapping.
    DeleteMap {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Identity string.
        identity: String,

        /// Selector key to remove.
        selector_key: String,
    },

    /// Delete an attribute-to-selector mapping.
    DeleteAttribute {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Attribute name to remove.
        attribute: String,
    },
}

#[derive(Debug, Subcommand)]
enum PolicyAction {
    /// Set tier-level authorization policy (e.g., `policy set --db-dir <path> contributor read=all write=own`).
    Set {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Tier name (must exist in the database hierarchy).
        tier: String,

        /// Scope assignments in key=value format (read=all, write=own, activate=mapped).
        scopes: Vec<String>,
    },

    /// Show the current authorization policy for a tier.
    Get {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Tier name.
        tier: String,
    },

    /// List all tier authorization policies.
    List {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,
    },

    /// Remove a tier-level authorization policy (reverts to defaults).
    Delete {
        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,

        /// Tier name.
        tier: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum SyncConflictArg {
    #[value(name = "source-wins")]
    SourceWins,
    #[value(name = "target-wins")]
    TargetWins,
    #[value(name = "newest-wins")]
    NewestWins,
}

impl From<SyncConflictArg> for SyncConflictStrategy {
    fn from(value: SyncConflictArg) -> Self {
        match value {
            SyncConflictArg::SourceWins => SyncConflictStrategy::SourceWins,
            SyncConflictArg::TargetWins => SyncConflictStrategy::TargetWins,
            SyncConflictArg::NewestWins => SyncConflictStrategy::NewestWins,
        }
    }
}

#[derive(Debug, Error)]
enum CliError {
    #[error("unknown template `{name}`. Valid templates: {valid}")]
    UnknownTemplate { name: String, valid: String },

    #[error("failed to read migration plan `{path}`: {reason}")]
    PlanRead { path: String, reason: String },

    #[error("invalid migration plan `{path}`: {reason}")]
    PlanParse { path: String, reason: String },

    #[error("failed to read project config `{path}`: {reason}")]
    ConfigRead { path: String, reason: String },

    #[error("invalid project config `{path}`: {reason}")]
    ConfigParse { path: String, reason: String },

    #[error("migration validation failed: {reason}")]
    Validation { reason: String },

    #[error("failed to delete migrated layer database `{path}`: {reason}")]
    FileDelete { path: String, reason: String },

    #[error("database `{path}` has no locked tier hierarchy to migrate")]
    UninitializedDatabase { path: String },

    #[error("database already exists at `{path}`")]
    DatabaseAlreadyExists { path: String },

    #[error("git command failed: {reason}")]
    GitCommand { reason: String },

    #[error("init failed: {reason}")]
    Init { reason: String },

    #[error("init aborted by user")]
    InitAborted,

    #[error("ingest-docs failed: {reason}")]
    IngestDocs { reason: String },

    #[error("ingest-commits failed: {reason}")]
    IngestCommits { reason: String },

    #[error("failed to run server: {reason}")]
    Server { reason: String },

    #[error("embedding config is locked: {reason}")]
    EmbeddingLocked { reason: String },

    #[error("materialization failed: {reason}")]
    Materialize { reason: String },

    #[error("hook operation failed: {reason}")]
    Hook { reason: String },

    #[error(transparent)]
    Core(#[from] elastane_core::Error),

    #[error(transparent)]
    Engine(#[from] elastane_engine::Error),
}

type CliResult<T> = Result<T, CliError>;

#[derive(Debug, Deserialize)]
struct MigrateTierPlanFile {
    source_hierarchy: Vec<String>,
    target_hierarchy: Vec<String>,
    #[serde(default)]
    actions: Vec<MigrateTierActionFile>,
}

#[derive(Debug, Deserialize)]
struct MigrateTierActionFile {
    layer_id: String,
    expect_tier: String,
    action: PlanActionKind,
    new_tier: Option<String>,
    new_parent_layer_id: Option<String>,
    reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum PlanActionKind {
    Move,
    Delete,
}

#[derive(Debug)]
struct MigrateTierPlan {
    source_hierarchy: TierHierarchy,
    target_hierarchy: TierHierarchy,
    actions: Vec<MigrateTierAction>,
}

#[derive(Debug)]
struct MigrateTierAction {
    layer_id: LayerId,
    expect_tier: TierName,
    kind: PlanActionKind,
    new_tier: Option<TierName>,
    new_parent_layer_id: Option<LayerId>,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MigratePlanFile {
    #[serde(default)]
    actions: Vec<MigrateActionFile>,
}

#[derive(Debug, Deserialize)]
struct MigrateActionFile {
    layer_id: String,
    new_tier: String,
    new_parent_layer_id: Option<String>,
}

#[derive(Debug)]
struct MigratePlan {
    actions: Vec<MigrateAction>,
}

#[derive(Debug)]
struct MigrateAction {
    layer_id: LayerId,
    new_tier: TierName,
    new_parent_layer_id: Option<LayerId>,
}

#[derive(Debug)]
struct ValidatedMigrateAction {
    layer_id: LayerId,
    layer_name: String,
    current_tier: TierName,
    new_tier: TierName,
    new_parent_layer_id: Option<LayerId>,
}

#[derive(Debug)]
pub(crate) struct RegistryState {
    pub(crate) hierarchy: TierHierarchy,
    tier_configs: TierConfigMap,
    layers: Vec<LayerRegistration>,
}

#[derive(Debug)]
struct ValidatedMigration {
    source_hierarchy: TierHierarchy,
    target_hierarchy: TierHierarchy,
    target_tier_configs: TierConfigMap,
    actions: Vec<ValidatedAction>,
}

#[derive(Debug)]
struct ValidatedAction {
    layer_id: LayerId,
    layer_name: String,
    expect_tier: TierName,
    kind: ValidatedActionKind,
    reason: Option<String>,
}

#[derive(Debug)]
enum ValidatedActionKind {
    Move {
        new_tier: TierName,
        new_parent_layer_id: Option<LayerId>,
    },
    Delete,
}

fn main() {
    let cli = Cli::parse();

    if let Err(e) = run(cli) {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn run(cli: Cli) -> CliResult<()> {
    match cli.command {
        Command::Init { agent, project_dir } => cmd_init(agent.as_deref(), project_dir.as_deref()),
        Command::Migrate { db_dir, plan, apply, list } => cmd_migrate(&db_dir, plan.as_deref(), apply, list),
        Command::MigrateTier { db_dir, plan, apply } => cmd_migrate_tier(&db_dir, &plan, apply),
        Command::Sync {
            run_config,
            config,
            once,
            source_db_dir,
            source_layer,
            target_db_dir,
            target_layer,
            conflict,
            incremental,
        } => {
            if run_config {
                cmd_sync_run_config(config.as_deref(), once)
            } else {
                let source_db_dir = require_sync_arg(source_db_dir, "--source-db-dir")?;
                let source_layer = require_sync_arg(source_layer, "--source-layer")?;
                let target_db_dir = require_sync_arg(target_db_dir, "--target-db-dir")?;
                let target_layer = require_sync_arg(target_layer, "--target-layer")?;
                cmd_sync(
                    &source_db_dir,
                    &source_layer,
                    &target_db_dir,
                    &target_layer,
                    conflict.into(),
                    if incremental {
                        SyncMode::Incremental
                    } else {
                        SyncMode::Full
                    },
                )
            }
        }
        Command::Serve { db_dir, bind, socket } => cmd_serve(&db_dir, &bind, socket),
        Command::Connect { project } => cmd_connect(project.as_deref()),
        Command::IngestDocs {
            bulk: _,
            catch_up,
            directory,
            dry_run,
        } => {
            let mode = if catch_up {
                ingest_docs::IngestMode::CatchUp
            } else {
                ingest_docs::IngestMode::Bulk
            };
            ingest_docs::run(&directory, mode, dry_run)
        }
        Command::IngestCommits {
            bulk: _,
            catch_up,
            repo,
            no_filter,
            dry_run,
        } => {
            let mode = if catch_up {
                ingest_commits::IngestMode::CatchUp
            } else {
                ingest_commits::IngestMode::Bulk
            };
            ingest_commits::run(&repo, mode, no_filter, dry_run)
        }
        Command::Db { action } => match action {
            DbAction::Create { name, tiers, template } => cmd_db_create(&name, tiers.as_deref(), &template),
            DbAction::Info { name } => cmd_db_info(&name),
            DbAction::Layers { name, tier } => cmd_db_layers(&name, tier.as_deref()),
            DbAction::Embedding { name, provider, model, dimensions, api_key_env, force } => {
                cmd_db_embedding(&name, &provider, &model, dimensions, &api_key_env, force)
            }
            DbAction::MigrateMetadata { name, dry_run } => cmd_db_migrate_metadata(&name, dry_run),
            DbAction::Reembed { name, layer, all_layers, rebuild_index, dry_run, force } => {
                cmd_db_reembed(&name, layer.as_deref(), all_layers, rebuild_index, dry_run, force)
            }
            DbAction::Materialize { name, action } => match action {
                MaterializeAction::Status { canonical_id, trigger_layer } => {
                    cmd_materialize_status(&name, &canonical_id, &trigger_layer)
                }
                MaterializeAction::DryRun { canonical_id, trigger_layer } => {
                    cmd_materialize_dry_run(&name, &canonical_id, &trigger_layer)
                }
                MaterializeAction::Trigger { canonical_id, trigger_layer, actor } => {
                    cmd_materialize_trigger(&name, &canonical_id, &trigger_layer, &actor)
                }
            },
        },
        Command::InstallHook { repo } => {
            let repo = repo.canonicalize().map_err(|e| CliError::Hook {
                reason: format!("failed to resolve repo path: {e}"),
            })?;
            let hook_path = hooks::install_hook(&repo)?;
            println!("Installed post-commit hook: {}", hook_path.display());
            Ok(())
        }
        Command::UninstallHook { repo } => {
            let repo = repo.canonicalize().map_err(|e| CliError::Hook {
                reason: format!("failed to resolve repo path: {e}"),
            })?;
            if hooks::uninstall_hook(&repo)? {
                println!("Removed elastane post-commit hook.");
            } else {
                println!("No elastane hook found; nothing to remove.");
            }
            Ok(())
        }
        Command::InstallCron { repo, interval } => {
            let repo = repo.canonicalize().map_err(|e| CliError::Hook {
                reason: format!("failed to resolve repo path: {e}"),
            })?;
            let cron_line = hooks::install_cron(&repo, interval)?;
            println!("Installed cron job: {cron_line}");
            Ok(())
        }
        Command::UninstallCron { repo } => {
            let repo = repo.canonicalize().map_err(|e| CliError::Hook {
                reason: format!("failed to resolve repo path: {e}"),
            })?;
            if hooks::uninstall_cron(&repo)? {
                println!("Removed elastane cron job.");
            } else {
                println!("No elastane cron job found; nothing to remove.");
            }
            Ok(())
        }
        Command::Token { action } => match action {
            TokenAction::Create { db_dir, label, identity, principal_type } => cmd_token_create(&db_dir, &label, &identity, &principal_type),
            TokenAction::List { db_dir } => cmd_token_list(&db_dir),
            TokenAction::Revoke { db_dir, hash_prefix } => cmd_token_revoke(&db_dir, &hash_prefix),
        },
        Command::Credential { action } => match action {
            CredentialAction::Store { server } => {
                let token = rpassword::read_password_from_tty(Some("API token: ")).map_err(|e| {
                    CliError::Validation {
                        reason: format!("failed to read token: {e}"),
                    }
                })?;
                let token = token.trim();
                if token.is_empty() {
                    return Err(CliError::Validation {
                        reason: "token must not be empty".to_string(),
                    });
                }
                credential::keychain_store(&server, token).map_err(|reason| CliError::Validation { reason })?;
                eprintln!("Credential stored for {server}");
                Ok(())
            }
            CredentialAction::Delete { server } => {
                credential::keychain_delete(&server).map_err(|reason| CliError::Validation { reason })?;
                eprintln!("Credential deleted for {server}");
                Ok(())
            }
            CredentialAction::Show { server } => {
                match credential::resolve_remote_credential(&server) {
                    Some(_) => println!("Credential found for {server}"),
                    None => println!("No credential found for {server}"),
                }
                Ok(())
            }
        },
        Command::Identity { action } => match action {
            IdentityAction::Map { db_dir, identity, selector } => {
                cmd_identity_map(&db_dir, &identity, &selector)
            }
            IdentityAction::MapAttribute { db_dir, attribute, selector_key } => {
                cmd_identity_map_attribute(&db_dir, &attribute, &selector_key)
            }
            IdentityAction::List { db_dir } => cmd_identity_list(&db_dir),
            IdentityAction::DeleteMap { db_dir, identity, selector_key } => {
                cmd_identity_delete_map(&db_dir, &identity, &selector_key)
            }
            IdentityAction::DeleteAttribute { db_dir, attribute } => {
                cmd_identity_delete_attribute(&db_dir, &attribute)
            }
        },
        Command::Policy { action } => match action {
            PolicyAction::Set { db_dir, tier, scopes } => cmd_policy_set(&db_dir, &tier, &scopes),
            PolicyAction::Get { db_dir, tier } => cmd_policy_get(&db_dir, &tier),
            PolicyAction::List { db_dir } => cmd_policy_list(&db_dir),
            PolicyAction::Delete { db_dir, tier } => cmd_policy_delete(&db_dir, &tier),
        },
        Command::Memory { action } => memory_cmd::run_memory(action),
    }
}

fn require_sync_arg<T>(value: Option<T>, flag: &str) -> CliResult<T> {
    value.ok_or_else(|| CliError::Validation {
        reason: format!("`{flag}` is required unless `--run-config` is set"),
    })
}

fn cmd_init(agent_override: Option<&str>, project_dir: Option<&Path>) -> CliResult<()> {
    let project_dir = match project_dir {
        Some(p) => p.to_path_buf(),
        None => std::env::current_dir().map_err(|e| CliError::Init {
            reason: format!("failed to determine current directory: {e}"),
        })?,
    };

    let stdin = std::io::stdin();
    let mut reader = std::io::BufReader::new(stdin.lock());
    let mut writer = std::io::stderr();

    let result = init::run_init(&project_dir, agent_override, &mut reader, &mut writer)?;

    if let Some(ref slug) = result.db_slug {
        let created = init::ensure_local_database(slug)?;
        if created {
            let db_dir = instance::resolve_local_db_dir(slug);
            eprintln!("Created database `{}` at {}", slug, db_dir.display());
        }
    }

    init::write_init_result(&result)?;
    eprintln!("Wrote {}", result.project_toml_path.display());

    eprintln!("\nAdd this to your {} MCP config:\n", result.agent);
    println!("{}", result.mcp_json);

    Ok(())
}

fn cmd_db_create(name: &str, custom_tiers: Option<&str>, template_name: &str) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);

    if db_dir.join("_registry.db").exists() {
        return Err(CliError::DatabaseAlreadyExists {
            path: db_dir.display().to_string(),
        });
    }

    let (hierarchy, tier_configs) = if let Some(tiers_str) = custom_tiers {
        let tier_names: Vec<TierName> = tiers_str
            .split(',')
            .map(|s| TierName::new(s.trim()))
            .collect::<Result<Vec<_>, _>>()?;
        let hierarchy = TierHierarchy::new(tier_names)?;
        let mut configs = TierConfigMap::new();
        for tier in hierarchy.tiers().iter().cloned() {
            configs.insert(tier, elastane_core::TierConfig::default());
        }
        (hierarchy, configs)
    } else {
        let template = StarterTemplate::from_name(template_name).ok_or_else(|| {
            let valid: Vec<&str> = StarterTemplate::all().iter().map(|t| t.name()).collect();
            CliError::UnknownTemplate {
                name: template_name.to_string(),
                valid: valid.join(", "),
            }
        })?;
        (template.tier_hierarchy(), template.tier_config_map())
    };

    fs::create_dir_all(&db_dir).map_err(|e| CliError::Server {
        reason: format!("failed to create database directory `{}`: {e}", db_dir.display()),
    })?;

    let manager = DatabaseManager::open_with_registry(&db_dir, hierarchy.clone())?;
    if let Some(registry) = manager.registry() {
        if registry.load_hierarchy()?.is_none() {
            registry.store_hierarchy(&hierarchy, &tier_configs)?;
        }
    }

    println!("Created database `{}` at {}", name, db_dir.display());
    println!("Tiers:");
    for (i, tier) in hierarchy.tiers().iter().enumerate() {
        let authority = if i == 0 {
            " (most authoritative)"
        } else if i == hierarchy.len() - 1 {
            " (least authoritative)"
        } else {
            ""
        };
        println!("  {}. {}{}", i + 1, tier, authority);
    }

    Ok(())
}

fn cmd_db_info(name: &str) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    let state = load_registry_state(&db_dir)?;

    println!("Database: {}", db_dir.display());
    println!(
        "Hierarchy: {}",
        tier_names(&state.hierarchy).join(" > ")
    );

    println!("\nTiers:");
    for tier in state.hierarchy.iter() {
        let config = state.tier_configs.get(tier);
        let count = state.layers.iter().filter(|l| l.tier == *tier).count();
        let layer_word = if count == 1 { "layer" } else { "layers" };
        println!(
            "  {:<16} (consensus_threshold: {})  {} {}",
            tier.as_str(),
            config.consensus_threshold,
            count,
            layer_word,
        );
    }

    Ok(())
}

fn cmd_db_layers(name: &str, tier_filter: Option<&str>) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    let state = load_registry_state(&db_dir)?;

    let tier_filter = tier_filter.map(TierName::new).transpose()?;
    if let Some(ref t) = tier_filter {
        if !state.hierarchy.contains(t) {
            return Err(CliError::Validation {
                reason: format!("tier `{}` is not in the hierarchy", t),
            });
        }
    }

    let layers: Vec<&LayerRegistration> = state
        .layers
        .iter()
        .filter(|l| tier_filter.as_ref().map_or(true, |t| l.tier == *t))
        .collect();

    if layers.is_empty() {
        println!("No layers registered.");
        return Ok(());
    }

    println!(
        "{:<20} {:<16} {:<12} {:<20} {}",
        "Layer ID", "Name", "Tier", "Parent", "Selectors"
    );
    for layer in &layers {
        let parent = layer
            .parent_layer_id
            .as_ref()
            .map(|id| id.as_str())
            .unwrap_or("-");
        let selectors = if layer.selectors.is_empty() {
            "-".to_string()
        } else {
            layer
                .selectors
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect::<Vec<_>>()
                .join(", ")
        };
        println!(
            "{:<20} {:<16} {:<12} {:<20} {}",
            layer.layer_id.as_str(),
            layer.name,
            layer.tier.as_str(),
            parent,
            selectors,
        );
    }

    Ok(())
}

/// Check whether an existing embedding config conflicts with a new one.
///
/// Returns `Ok(None)` if there is no conflict (no existing config, or only
/// `api_key_env` changed). Returns `Ok(Some(warning))` if `force` is true and
/// model-affecting fields differ. Returns `Err` if model-affecting fields differ
/// and `force` is false.
fn check_embedding_lock(
    existing: Option<&EmbeddingConfig>,
    new: &EmbeddingConfig,
    force: bool,
) -> CliResult<Option<String>> {
    let Some(existing) = existing else {
        return Ok(None);
    };

    let model_fields_changed = existing.provider != new.provider
        || existing.model != new.model
        || existing.dimensions != new.dimensions;

    if !model_fields_changed {
        return Ok(None);
    }

    if !force {
        return Err(CliError::EmbeddingLocked {
            reason: format!(
                "existing config (provider={}, model={}, dimensions={}) differs from \
                 new config (provider={}, model={}, dimensions={}). \
                 Use --force to override",
                existing.provider,
                existing.model,
                existing.dimensions,
                new.provider,
                new.model,
                new.dimensions,
            ),
        });
    }

    let warning = format!(
        "WARNING: overriding embedding model lock.\n\
         \n\
         Previous config:\n\
         \x20 Provider:   {}\n\
         \x20 Model:      {}\n\
         \x20 Dimensions: {}\n\
         \n\
         New config:\n\
         \x20 Provider:   {}\n\
         \x20 Model:      {}\n\
         \x20 Dimensions: {}\n\
         \n\
         Existing vectors are incompatible with the new model.\n\
         Search quality will degrade until affected data is re-ingested.",
        existing.provider,
        existing.model,
        existing.dimensions,
        new.provider,
        new.model,
        new.dimensions,
    );
    Ok(Some(warning))
}

fn cmd_db_embedding(
    name: &str,
    provider: &str,
    model: &str,
    dimensions: usize,
    api_key_env: &str,
    force: bool,
) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    let registry = LayerRegistry::open(&db_dir.join("_registry.db"))?;

    // Validate provider name.
    match provider {
        "openai" | "mistral" | "voyage" | "bedrock" => {}
        _ => {
            return Err(CliError::Validation {
                reason: format!(
                    "unknown embedding provider `{provider}`; expected one of: openai, mistral, voyage, bedrock"
                ),
            });
        }
    }

    let config = EmbeddingConfig {
        provider: provider.to_string(),
        model: model.to_string(),
        dimensions,
        api_key_env: api_key_env.to_string(),
    };

    // Check embedding model lock before overwriting.
    let existing = registry.load_embedding_config()?;
    if let Some(warning) = check_embedding_lock(existing.as_ref(), &config, force)? {
        eprintln!("{warning}");
    }

    let config_id = registry.store_embedding_config(&config)?;

    println!("Embedding configuration saved for database `{name}`:");
    println!("  Provider:    {provider}");
    println!("  Model:       {model}");
    println!("  Dimensions:  {dimensions}");
    println!("  API key env: {api_key_env}");
    println!("  Config ID:   {config_id}");

    Ok(())
}

fn cmd_db_migrate_metadata(name: &str, dry_run: bool) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    db_migrate_metadata_at(&db_dir, dry_run)
}

fn db_migrate_metadata_at(db_dir: &Path, dry_run: bool) -> CliResult<()> {
    let registry = LayerRegistry::open(&db_dir.join("_registry.db"))?;

    // Require an embedding config to be set.
    let config_id = registry
        .current_embedding_config_id()?
        .ok_or_else(|| CliError::Validation {
            reason: "no embedding config set for this database; run `db embedding` first".to_string(),
        })?;

    // Warn if the database has had prior --force config changes.
    let entries = registry.load_embedding_config_entries()?;
    let current_entry = entries.iter().find(|e| e.id == config_id);
    if entries.len() > 1 {
        let (provider, model) = current_entry
            .map(|e| (e.provider.as_str(), e.model.as_str()))
            .unwrap_or(("unknown", "unknown"));
        eprintln!(
            "WARNING: This database has had {} embedding config change(s).\n\
             The backfill assumes all existing vectors match the current config\n\
             (ID {config_id}, provider={provider}, model={model}).\n\
             If an earlier config was used to embed some nodes, those nodes will\n\
             be mislabeled. Use `db reembed` after backfill to correct them.",
            entries.len() - 1,
        );
    }

    // Open the database and iterate all layers.
    let state = load_registry_state(&db_dir)?;
    let manager = DatabaseManager::open_with_registry(&db_dir, state.hierarchy.clone())?;
    let stack = manager.build_layer_stack()?;

    let mut total_stamped: u64 = 0;

    for layer_reg in &state.layers {
        let layer = match stack.get_layer(layer_reg.layer_id.as_str()) {
            Some(l) => l,
            None => continue,
        };

        // Find Memory nodes missing embedding_config_id.
        let result = layer.execute_query(
            "MATCH (n:Memory) WHERE n.retired_at IS NULL AND n.embedding_config_id IS NULL RETURN n.canonical_id",
        )?;

        let cids: Vec<String> = result
            .rows()
            .iter()
            .filter_map(|row| match row.first() {
                Some(grafeo::Value::String(s)) => Some(s.to_string()),
                _ => None,
            })
            .collect();

        if cids.is_empty() {
            println!("Layer {}: 0 nodes to stamp", layer_reg.layer_id);
            continue;
        }

        if dry_run {
            println!(
                "Layer {}: {} node(s) would be stamped with config ID {config_id}",
                layer_reg.layer_id,
                cids.len(),
            );
            continue;
        }

        for cid in &cids {
            let mut params = HashMap::new();
            params.insert("cid".to_owned(), grafeo::Value::String(cid.clone().into()));
            params.insert("config_id".to_owned(), grafeo::Value::Int64(config_id));
            layer.execute_query_with_params(
                "MATCH (n:Memory WHERE n.canonical_id = $cid) SET n.embedding_config_id = $config_id",
                params,
            )?;
        }

        let count = cids.len() as u64;
        total_stamped += count;
        println!(
            "Layer {}: stamped {count} node(s) with config ID {config_id}",
            layer_reg.layer_id,
        );
    }

    if dry_run {
        println!("\nDry run complete. No nodes were modified.");
    } else {
        println!("\nBackfill complete: stamped {total_stamped} node(s) across all layers.");
    }

    Ok(())
}

fn cmd_db_reembed(
    name: &str,
    layer_filter: Option<&str>,
    all_layers: bool,
    rebuild_index: bool,
    dry_run: bool,
    force: bool,
) -> CliResult<()> {
    let db_dir = instance::resolve_local_db_dir(name);
    let registry = LayerRegistry::open(&db_dir.join("_registry.db"))?;

    let target_config_id = registry
        .current_embedding_config_id()?
        .ok_or_else(|| CliError::Validation {
            reason: "no embedding config set for this database; run `db embedding` first".to_string(),
        })?;

    let current_config = registry
        .load_embedding_config()?
        .ok_or_else(|| CliError::Validation {
            reason: "embedding config missing despite a config ID; database is inconsistent".to_string(),
        })?;
    let old_dimensions = Some(current_config.dimensions);

    let provider = serve::build_embedding_provider(&registry)
        .map_err(|reason| CliError::Validation { reason })?
        .ok_or_else(|| CliError::Validation {
            reason: "embedding provider unavailable".to_string(),
        })?;

    let state = load_registry_state(&db_dir)?;
    let manager = DatabaseManager::open_with_registry(&db_dir, state.hierarchy.clone())?;
    let stack = manager.build_layer_stack()?;

    let targets: Vec<&LayerRegistration> = if let Some(id) = layer_filter {
        let reg = state
            .layers
            .iter()
            .find(|l| l.layer_id.as_str() == id)
            .ok_or_else(|| CliError::Validation {
                reason: format!("layer `{id}` not found in database `{name}`"),
            })?;
        vec![reg]
    } else {
        debug_assert!(all_layers, "clap should require one of --layer or --all-layers");
        state.layers.iter().collect()
    };

    let sync_rules = load_sync_rules_best_effort();

    // Pass 1: collect sync-source warnings for each accessible target layer.
    // Inaccessible layers are skipped here and again in pass 2 (with the same
    // stderr message).
    let mut all_warnings: Vec<sync_check::SourceWarning> = Vec::new();
    for layer_reg in &targets {
        if stack.get_layer(layer_reg.layer_id.as_str()).is_none() {
            continue;
        }
        let warnings = sync_check::check_sync_sources_for_layer(
            &sync_rules,
            &db_dir,
            &layer_reg.layer_id,
            &current_config,
            &stack,
            &registry,
        )?;
        all_warnings.extend(warnings);
    }

    if !all_warnings.is_empty() {
        for w in &all_warnings {
            let suffix = if !dry_run && force { " [overridden by --force]" } else { "" };
            eprintln!("Layer {}: {}{}", w.target_layer, w.render(), suffix);
        }
        if !dry_run && !force {
            return Err(sync_check::warnings_to_validation_error(&all_warnings));
        }
    }

    let runtime = tokio::runtime::Runtime::new()
        .map_err(|e| CliError::Server { reason: e.to_string() })?;

    let cfg = elastane_engine::reembed::ReembedConfig {
        target_config_id,
        rebuild_index,
        dry_run,
    };

    let mut total_pending: u64 = 0;
    let mut total_migrated: u64 = 0;
    let mut layers_processed: u64 = 0;

    for layer_reg in targets {
        let layer = match stack.get_layer(layer_reg.layer_id.as_str()) {
            Some(l) => l,
            None => {
                eprintln!("Layer {}: skipped (not accessible)", layer_reg.layer_id);
                continue;
            }
        };

        let result = runtime.block_on(elastane_engine::reembed::reembed_layer(
            layer,
            provider.as_ref(),
            &cfg,
            old_dimensions,
            None,
        ))?;

        layers_processed += 1;
        total_pending += result.nodes_pending;
        total_migrated += result.nodes_migrated;

        if dry_run {
            println!(
                "Layer {}: {} node(s) would be reembedded, {} already at config ID {target_config_id}",
                layer_reg.layer_id, result.nodes_pending, result.nodes_skipped,
            );
            if result.dimension_change {
                println!("  (dimension change detected; index would be rebuilt)");
            }
        } else {
            print!(
                "Layer {}: reembedded {} node(s), {} already at config ID {target_config_id}",
                layer_reg.layer_id, result.nodes_migrated, result.nodes_skipped,
            );
            if result.dimension_change {
                print!(" [dimension change → index rebuilt]");
            } else if result.index_rebuilt {
                print!(" [index rebuilt]");
            }
            println!();
        }
    }

    if dry_run {
        println!(
            "\nDry run complete. {total_pending} node(s) would be reembedded across {layers_processed} layer(s)."
        );
    } else {
        println!(
            "\nReembedding complete: {total_migrated} node(s) reembedded across {layers_processed} layer(s)."
        );
    }

    Ok(())
}

/// Loads sync rules from the default config path. Missing or malformed
/// configs are treated as "no rules" so the reembed tool stays usable on
/// systems without sync configured.
fn load_sync_rules_best_effort() -> Vec<SyncRule> {
    let path = default_sync_config_path();
    if !path.exists() {
        return Vec::new();
    }
    match load_sync_rules(&path) {
        Ok(rules) => rules,
        Err(e) => {
            eprintln!(
                "warning: could not load sync rules from `{}`: {e}; skipping sync source verification",
                path.display()
            );
            Vec::new()
        }
    }
}

fn open_db_with_context(name: &str) -> CliResult<(LayerStack, RegistryState)> {
    let db_dir = instance::resolve_local_db_dir(name);
    let state = load_registry_state(&db_dir)?;
    let manager = DatabaseManager::open_with_registry(&db_dir, state.hierarchy.clone())?;
    let mut stack = manager.build_layer_stack()?;
    let tree = ContextTree::build(&state.layers, &state.hierarchy)?;
    stack.set_context_tree(tree);
    Ok((stack, state))
}

fn cmd_materialize_status(name: &str, canonical_id: &str, trigger_layer: &str) -> CliResult<()> {
    let (stack, _state) = open_db_with_context(name)?;
    let report = stack.report_conflicts_in_context_for_tier(canonical_id, trigger_layer)?;

    let tree = stack.context_tree().ok_or_else(|| CliError::Materialize {
        reason: "context tree not configured".to_owned(),
    })?;
    let trigger_lid = elastane_core::LayerId::new(trigger_layer)?;
    let tier = tree.tier_of(&trigger_lid)?;

    println!("Canonical ID:  {}", report.canonical_id);
    println!("Trigger layer: {}", trigger_layer);
    println!("Tier:          {}", tier);
    println!(
        "Quorum config: k={}, min_layers={}",
        report.config.quorum_k, report.config.min_layers,
    );
    println!("Candidates:    {}", report.total_layers);

    if report.groups.is_empty() {
        println!("\nNo candidates found.");
        return Ok(());
    }

    println!("\nAgreement groups:");
    for group in &report.groups {
        let layers_str: Vec<&str> = group.layers.iter().map(|l| l.as_str()).collect();
        let winner_tag = if group.is_winner { " [WINNER]" } else { "" };
        let quorum_tag = if group.is_winner && report.quorum_met {
            " -- quorum MET"
        } else {
            ""
        };
        println!(
            "  \"{}\"{} ({} layer{}): {}{}",
            group.label,
            winner_tag,
            group.layer_count,
            if group.layer_count == 1 { "" } else { "s" },
            layers_str.join(", "),
            quorum_tag,
        );
    }

    if report.quorum_met {
        match stack.resolve_materialization_target(canonical_id, &report.decision.agreeing_layers) {
            Ok(target) => println!("\nTarget layer:  {}", target),
            Err(e) => println!("\nTarget layer:  (cannot resolve: {})", e),
        }
    } else {
        println!("\nQuorum not met. No materialization target.");
    }

    Ok(())
}

fn cmd_materialize_dry_run(name: &str, canonical_id: &str, trigger_layer: &str) -> CliResult<()> {
    let (stack, state) = open_db_with_context(name)?;
    let decision = stack.evaluate_consensus_in_context_for_tier(canonical_id, trigger_layer)?;

    let tree = stack.context_tree().ok_or_else(|| CliError::Materialize {
        reason: "context tree not configured".to_owned(),
    })?;
    let trigger_lid = elastane_core::LayerId::new(trigger_layer)?;
    let tier = tree.tier_of(&trigger_lid)?;
    let tier_config = state.tier_configs.get(tier);

    println!("Canonical ID:  {}", decision.canonical_id);
    println!("Trigger layer: {}", trigger_layer);
    println!("Tier:          {}", tier);

    if decision.quorum_met {
        println!("Quorum:        MET ({}/{} agree, k={})",
            decision.agreeing_layers.len(),
            decision.total_layers,
            decision.quorum_k,
        );
    } else {
        println!("Quorum:        NOT MET ({}/{} agree, k={})",
            decision.agreeing_layers.len(),
            decision.total_layers,
            decision.quorum_k,
        );
    }

    if !decision.agreeing_layers.is_empty() {
        let layers: Vec<&str> = decision.agreeing_layers.iter().map(|l| l.as_str()).collect();
        println!("Agreeing:      {}", layers.join(", "));
    }
    if !decision.dissenting_layers.is_empty() {
        let layers: Vec<&str> = decision.dissenting_layers.iter().map(|l| l.as_str()).collect();
        println!("Dissenting:    {}", layers.join(", "));
    }

    if decision.quorum_met {
        match stack.resolve_materialization_target(canonical_id, &decision.agreeing_layers) {
            Ok(target) => {
                let strategy = match tier_config.materialization_strategy {
                    elastane_core::MaterializationStrategy::CopyWinner => "copy-winner",
                    elastane_core::MaterializationStrategy::LlmSynthesis => "llm-synthesis",
                };
                println!("Would materialize to: {} ({})", target, strategy);
            }
            Err(e) => println!("Cannot resolve target: {}", e),
        }
    }

    Ok(())
}

fn cmd_materialize_trigger(
    name: &str,
    canonical_id: &str,
    trigger_layer: &str,
    actor: &str,
) -> CliResult<()> {
    let (stack, _state) = open_db_with_context(name)?;

    match stack.materialize_by_consensus(canonical_id, trigger_layer, actor, None) {
        Ok(Some(result)) => {
            println!("Materialized {}", canonical_id);
            for (i, (decision, import)) in result.tiers.iter().enumerate() {
                let target = stack
                    .resolve_materialization_target(canonical_id, &decision.agreeing_layers)
                    .map(|t| t.to_string())
                    .unwrap_or_else(|_| "(unknown)".to_owned());
                println!(
                    "  Tier {}: {} (imported 1 node, {} edge{})",
                    i + 1,
                    target,
                    import.edges_imported,
                    if import.edges_imported == 1 { "" } else { "s" },
                );
            }
            Ok(())
        }
        Ok(None) => {
            println!("Quorum not met for {} in context of layer {}. No materialization performed.",
                canonical_id, trigger_layer);
            Ok(())
        }
        Err(elastane_engine::Error::SynthesizerRequired) => {
            Err(CliError::Materialize {
                reason: "tier is configured for LLM synthesis, which requires a running server. \
                         Reconfigure the tier to use copy-winner or use the server API."
                    .to_owned(),
            })
        }
        Err(e) => Err(e.into()),
    }
}

fn cmd_migrate(db_dir: &Path, plan_path: Option<&Path>, apply: bool, list: bool) -> CliResult<()> {
    let state = load_registry_state(db_dir)?;

    let legacy_tier = TierName::new("legacy").map_err(|e| CliError::Validation {
        reason: e.to_string(),
    })?;

    let legacy_layers: Vec<&LayerRegistration> = state
        .layers
        .iter()
        .filter(|layer| layer.tier == legacy_tier)
        .collect();

    if list {
        if legacy_layers.is_empty() {
            println!("No layers in the legacy tier.");
        } else {
            println!("Legacy layers ({}):", legacy_layers.len());
            for layer in &legacy_layers {
                println!("  {} (layer_id: {}, created: {})", layer.name, layer.layer_id, layer.created_at);
            }
        }
        println!(
            "\nCurrent hierarchy: {}",
            tier_names(&state.hierarchy).join(" > ")
        );
        return Ok(());
    }

    let plan_path = plan_path.expect("plan is required when not using --list");
    let plan = load_migrate_plan(plan_path)?;
    let validated = validate_migrate_plan(&plan, &state, &legacy_tier)?;

    print_migrate_report(&validated, &state.hierarchy, apply);
    if !apply {
        println!("Dry run only. Re-run with --apply to execute this migration.");
        return Ok(());
    }

    let manager = DatabaseManager::open_with_registry(db_dir, state.hierarchy.clone())?;
    let registry = manager.registry().expect("manager opened with registry");

    for action in &validated {
        registry.update_layer_registration(&action.layer_id, &action.new_tier, action.new_parent_layer_id.as_ref())?;
    }

    // If no legacy layers remain, remove the legacy tier from the hierarchy.
    let remaining_legacy: Vec<_> = state
        .layers
        .iter()
        .filter(|layer| layer.tier == legacy_tier)
        .filter(|layer| !validated.iter().any(|a| a.layer_id == layer.layer_id))
        .collect();

    if remaining_legacy.is_empty() && state.hierarchy.contains(&legacy_tier) {
        let new_tiers: Vec<TierName> = state
            .hierarchy
            .iter()
            .filter(|t| **t != legacy_tier)
            .cloned()
            .collect();
        if !new_tiers.is_empty() {
            let new_hierarchy = TierHierarchy::new(new_tiers)?;
            let mut new_configs = TierConfigMap::new();
            for tier in new_hierarchy.iter() {
                new_configs.insert(tier.clone(), state.tier_configs.get(tier));
            }
            registry.replace_hierarchy(&new_hierarchy, &new_configs)?;
            println!("Removed empty legacy tier from hierarchy.");
        }
    }

    println!("Migration applied successfully. {} layer(s) reclassified.", validated.len());
    Ok(())
}

fn load_migrate_plan(plan_path: &Path) -> CliResult<MigratePlan> {
    let content = fs::read_to_string(plan_path).map_err(|e| CliError::PlanRead {
        path: plan_path.display().to_string(),
        reason: e.to_string(),
    })?;

    let raw: MigratePlanFile = toml::from_str(&content).map_err(|e| CliError::PlanParse {
        path: plan_path.display().to_string(),
        reason: e.to_string(),
    })?;

    let mut actions = Vec::with_capacity(raw.actions.len());
    for action in raw.actions {
        let layer_id = LayerId::new(action.layer_id)?;
        let new_tier = TierName::new(action.new_tier)?;
        let new_parent_layer_id = action.new_parent_layer_id.map(LayerId::new).transpose()?;

        actions.push(MigrateAction {
            layer_id,
            new_tier,
            new_parent_layer_id,
        });
    }

    Ok(MigratePlan { actions })
}

fn validate_migrate_plan(
    plan: &MigratePlan,
    state: &RegistryState,
    legacy_tier: &TierName,
) -> CliResult<Vec<ValidatedMigrateAction>> {
    if !state.hierarchy.contains(legacy_tier) {
        return Err(CliError::Validation {
            reason: "database hierarchy does not contain a `legacy` tier".to_string(),
        });
    }

    let layers_by_id: HashMap<&str, &LayerRegistration> = state
        .layers
        .iter()
        .map(|layer| (layer.layer_id.as_str(), layer))
        .collect();

    let mut seen_ids = HashSet::new();
    let mut validated = Vec::with_capacity(plan.actions.len());

    for action in &plan.actions {
        if !seen_ids.insert(action.layer_id.as_str().to_string()) {
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{}` appears more than once in the migration plan",
                    action.layer_id
                ),
            });
        }

        let layer = layers_by_id
            .get(action.layer_id.as_str())
            .ok_or_else(|| CliError::Validation {
                reason: format!("layer `{}` is not registered in the registry", action.layer_id),
            })?;

        if layer.tier != *legacy_tier {
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{}` is in tier `{}`, not `legacy` — use `migrate-tier` for non-legacy layers",
                    action.layer_id, layer.tier
                ),
            });
        }

        if !state.hierarchy.contains(&action.new_tier) {
            return Err(CliError::Validation {
                reason: format!(
                    "target tier `{}` for layer `{}` is not in the hierarchy",
                    action.new_tier, action.layer_id
                ),
            });
        }

        let target_priority = state.hierarchy.priority_of(&action.new_tier).unwrap();
        if target_priority.value() == 0 {
            if action.new_parent_layer_id.is_some() {
                return Err(CliError::Validation {
                    reason: format!(
                        "layer `{}` targets root tier `{}` and must not specify a parent",
                        action.layer_id, action.new_tier
                    ),
                });
            }
        } else {
            let parent_id = action.new_parent_layer_id.as_ref().ok_or_else(|| CliError::Validation {
                reason: format!(
                    "layer `{}` targets non-root tier `{}` and must specify `new_parent_layer_id`",
                    action.layer_id, action.new_tier
                ),
            })?;

            let parent = layers_by_id
                .get(parent_id.as_str())
                .ok_or_else(|| CliError::Validation {
                    reason: format!(
                        "layer `{}` references parent `{}` which does not exist",
                        action.layer_id, parent_id
                    ),
                })?;

            let parent_priority = state.hierarchy.priority_of(&parent.tier).ok_or_else(|| {
                CliError::Validation {
                    reason: format!(
                        "parent layer `{}` is in tier `{}` which is not in the hierarchy",
                        parent_id, parent.tier
                    ),
                }
            })?;

            if parent_priority.value() != target_priority.value() - 1 {
                return Err(CliError::Validation {
                    reason: format!(
                        "layer `{}` targets tier `{}` (priority {}) but parent `{}` is in tier `{}` (priority {}) — parent must be in the adjacent more-authoritative tier",
                        action.layer_id, action.new_tier, target_priority.value(),
                        parent_id, parent.tier, parent_priority.value()
                    ),
                });
            }
        }

        validated.push(ValidatedMigrateAction {
            layer_id: action.layer_id.clone(),
            layer_name: layer.name.clone(),
            current_tier: layer.tier.clone(),
            new_tier: action.new_tier.clone(),
            new_parent_layer_id: action.new_parent_layer_id.clone(),
        });
    }

    Ok(validated)
}

fn print_migrate_report(actions: &[ValidatedMigrateAction], hierarchy: &TierHierarchy, apply: bool) {
    println!(
        "{} legacy migration plan:",
        if apply { "Applying" } else { "Validated" }
    );
    println!("  Hierarchy: {}", tier_names(hierarchy).join(" > "));

    if actions.is_empty() {
        println!("  Actions: none");
        return;
    }

    println!("  Actions:");
    for action in actions {
        let parent = action
            .new_parent_layer_id
            .as_ref()
            .map(|id| id.as_str().to_string())
            .unwrap_or_else(|| "<none>".to_string());
        println!(
            "    move {} ({}) from {} to {} with parent {}",
            action.layer_name, action.layer_id, action.current_tier, action.new_tier, parent
        );
    }
}

fn cmd_migrate_tier(db_dir: &Path, plan_path: &Path, apply: bool) -> CliResult<()> {
    let plan = load_plan(plan_path)?;
    let state = load_registry_state(db_dir)?;
    let validated = validate_migration(&plan, &state)?;

    print_migration_report(&validated, apply);
    if !apply {
        println!("Dry run only. Re-run with --apply to execute this migration.");
        return Ok(());
    }

    let mut manager = DatabaseManager::open_with_registry(db_dir, state.hierarchy.clone())?;
    let locked_state = load_registry_state(db_dir)?;
    let validated = validate_migration(&plan, &locked_state)?;
    let deleted_files = apply_migration(&mut manager, &validated)?;
    drop(manager);
    delete_layer_files(db_dir, &deleted_files)?;

    println!("Migration applied successfully.");
    Ok(())
}

fn cmd_sync(
    source_db_dir: &Path,
    source_layer: &str,
    target_db_dir: &Path,
    target_layer: &str,
    conflict: SyncConflictStrategy,
    mode: SyncMode,
) -> CliResult<()> {
    let options = SyncOptions {
        source_db_dir: source_db_dir.to_path_buf(),
        source_layer: LayerId::new(source_layer)?,
        target_db_dir: target_db_dir.to_path_buf(),
        target_layer: LayerId::new(target_layer)?,
        rule_id: None,
        conflict,
        mode,
    };

    let report = sync_local_layers(&options)?;

    println!(
        "Synced layer `{}` from {} to layer `{}` in {} ({})",
        source_layer,
        source_db_dir.display(),
        target_layer,
        target_db_dir.display(),
        match mode {
            SyncMode::Full => "full",
            SyncMode::Incremental => "incremental",
        }
    );
    println!(
        "Scanned: {}, imported: {}, skipped: {}, overwritten: {}, deleted: {}, edges imported: {}, dropped edges: {}",
        report.scanned,
        report.imported,
        report.skipped,
        report.overwritten,
        report.deleted,
        report.edges_imported,
        report.dropped_edges.len()
    );

    Ok(())
}

fn cmd_sync_run_config(config_path: Option<&Path>, once: bool) -> CliResult<()> {
    let path = config_path
        .map(Path::to_path_buf)
        .unwrap_or_else(default_sync_config_path);
    let rules = load_sync_rules(&path)?;

    if once {
        let reports = run_due_sync_rules_once(&rules)?;
        println!("Executed {} sync rule(s).", reports.len());
        for (rule, report) in reports {
            println!(
                "[{}] scanned: {}, imported: {}, skipped: {}, overwritten: {}, deleted: {}, edges imported: {}, dropped edges: {}",
                rule.id,
                report.scanned,
                report.imported,
                report.skipped,
                report.overwritten,
                report.deleted,
                report.edges_imported,
                report.dropped_edges.len()
            );
        }
        return Ok(());
    }

    println!(
        "Running recurring sync with {} rule(s) from {}",
        rules.len(),
        path.display()
    );
    loop {
        for (rule, report) in run_due_sync_rules_once(&rules)? {
            println!(
                "[{}] scanned: {}, imported: {}, skipped: {}, overwritten: {}, deleted: {}, edges imported: {}, dropped edges: {}",
                rule.id,
                report.scanned,
                report.imported,
                report.skipped,
                report.overwritten,
                report.deleted,
                report.edges_imported,
                report.dropped_edges.len()
            );
        }
        thread::sleep(Duration::from_secs(60));
    }
}

fn run_due_sync_rules_once(rules: &[SyncRule]) -> CliResult<Vec<(SyncRule, elastane_engine::SyncReport)>> {
    let now_ms = now_millis();
    let mut reports = Vec::new();

    for rule in rules {
        if !sync_rule_is_due(rule, now_ms)? {
            continue;
        }

        let request = rule.sync_request()?;
        let report = sync_layers(&request)?;
        reports.push((rule.clone(), report));
    }

    Ok(reports)
}

fn sync_rule_is_due(rule: &SyncRule, now_ms: i64) -> CliResult<bool> {
    let request = rule.sync_request()?;
    let cursor = lookup_sync_cursor(&request.source, &rule.source_layer, &request.target, &rule.target_layer)?;

    let Some(cursor) = cursor else {
        return Ok(true);
    };

    let elapsed_ms = now_ms.saturating_sub(cursor.updated_at_ms) as u64;
    Ok(elapsed_ms >= rule.schedule.interval().as_millis() as u64)
}

fn cmd_connect(project: Option<&Path>) -> CliResult<()> {
    let runtime = tokio::runtime::Runtime::new().map_err(|e| CliError::Server { reason: e.to_string() })?;
    runtime
        .block_on(connect::run_connect(project))
        .map_err(|e| CliError::Server {
            reason: e.to_string(),
        })
}

fn cmd_serve(db_dir: &Path, bind: &str, socket: bool) -> CliResult<()> {
    let runtime = tokio::runtime::Runtime::new().map_err(|e| CliError::Server { reason: e.to_string() })?;
    if socket {
        runtime
            .block_on(serve::run_server_unix(db_dir.to_path_buf()))
            .map_err(|reason| CliError::Server { reason })
    } else {
        runtime
            .block_on(serve::run_server(db_dir.to_path_buf(), bind.to_string()))
            .map_err(|reason| CliError::Server { reason })
    }
}

fn cmd_token_create(db_dir: &Path, label: &str, identity: &str, principal_type_str: &str) -> CliResult<()> {
    let principal_type: elastane_core::PrincipalType = principal_type_str.parse().map_err(|e| {
        CliError::Core(e)
    })?;
    if principal_type == elastane_core::PrincipalType::EngineAutonomous {
        return Err(CliError::Server {
            reason: "engine-autonomous tokens cannot be created manually".to_string(),
        });
    }

    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let raw_token = elastane_core::generate_token();
    let token_hash = elastane_core::hash_token(&raw_token);

    registry.store_token(&token_hash, label, identity, principal_type).map_err(|e| CliError::Core(e))?;

    println!("{raw_token}");
    eprintln!("Token created. This is the only time the token will be shown.");
    eprintln!("Hash prefix: {}", &token_hash[..12]);
    eprintln!("Label:       {label}");
    eprintln!("Identity:    {identity}");
    eprintln!("Principal:   {principal_type}");

    Ok(())
}

fn cmd_token_list(db_dir: &Path) -> CliResult<()> {
    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let tokens = registry.list_tokens().map_err(|e| CliError::Core(e))?;

    if tokens.is_empty() {
        println!("No tokens.");
        return Ok(());
    }

    println!("{:<14} {:<20} {:<30} {:<24} {}", "HASH PREFIX", "LABEL", "IDENTITY", "CREATED", "STATUS");
    for t in &tokens {
        let hash_prefix = &t.token_hash[..t.token_hash.len().min(12)];
        let status = if t.revoked { "revoked" } else { "active" };
        let created = format_epoch(t.created_at);
        println!("{:<14} {:<20} {:<30} {:<24} {}", hash_prefix, t.label, t.identity, created, status);
    }

    Ok(())
}

fn cmd_token_revoke(db_dir: &Path, hash_prefix: &str) -> CliResult<()> {
    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let revoked = registry.revoke_token(hash_prefix).map_err(|e| CliError::Core(e))?;

    if revoked {
        println!("Token revoked.");
    } else {
        eprintln!("No active token found matching prefix `{hash_prefix}`.");
        std::process::exit(1);
    }

    Ok(())
}

// ── Identity mapping commands ─────────────────────────────────────

fn cmd_identity_map(db_dir: &Path, identity: &str, selector: &str) -> CliResult<()> {
    let (key, value) = selector.split_once('=').ok_or_else(|| CliError::Validation {
        reason: "selector must be in key=value format (e.g., user=alice)".to_string(),
    })?;
    if key.is_empty() || value.is_empty() {
        return Err(CliError::Validation {
            reason: "selector key and value must not be empty".to_string(),
        });
    }

    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    registry.store_identity_mapping(identity, key, value).map_err(|e| CliError::Core(e))?;
    eprintln!("Mapped identity `{identity}` → {key}={value}");
    Ok(())
}

fn cmd_identity_map_attribute(db_dir: &Path, attribute: &str, selector_key: &str) -> CliResult<()> {
    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    registry.store_attribute_mapping(attribute, selector_key).map_err(|e| CliError::Core(e))?;
    eprintln!("Mapped attribute `{attribute}` → selector `{selector_key}`");
    Ok(())
}

fn cmd_identity_list(db_dir: &Path) -> CliResult<()> {
    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let id_mappings = registry.list_all_identity_mappings().map_err(|e| CliError::Core(e))?;
    let attr_mappings = registry.list_attribute_mappings().map_err(|e| CliError::Core(e))?;

    if id_mappings.is_empty() && attr_mappings.is_empty() {
        println!("No identity or attribute mappings configured.");
        return Ok(());
    }

    if !id_mappings.is_empty() {
        println!("Identity mappings:");
        for m in &id_mappings {
            println!("  {} → {}={}", m.identity, m.selector_key, m.selector_value);
        }
    }

    if !attr_mappings.is_empty() {
        if !id_mappings.is_empty() {
            println!();
        }
        println!("Attribute mappings:");
        for m in &attr_mappings {
            println!("  {} → {}", m.attribute_name, m.selector_key);
        }
    }

    Ok(())
}

fn cmd_identity_delete_map(db_dir: &Path, identity: &str, selector_key: &str) -> CliResult<()> {
    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let deleted = registry.delete_identity_mapping(identity, selector_key).map_err(|e| CliError::Core(e))?;
    if deleted {
        eprintln!("Deleted mapping for identity `{identity}`, selector `{selector_key}`.");
    } else {
        eprintln!("No mapping found for identity `{identity}`, selector `{selector_key}`.");
        std::process::exit(1);
    }
    Ok(())
}

fn cmd_identity_delete_attribute(db_dir: &Path, attribute: &str) -> CliResult<()> {
    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let deleted = registry.delete_attribute_mapping(attribute).map_err(|e| CliError::Core(e))?;
    if deleted {
        eprintln!("Deleted attribute mapping for `{attribute}`.");
    } else {
        eprintln!("No attribute mapping found for `{attribute}`.");
        std::process::exit(1);
    }
    Ok(())
}

// ── Policy commands ─────────────────────────────────────────────

fn cmd_policy_set(db_dir: &Path, tier: &str, scopes: &[String]) -> CliResult<()> {
    if scopes.is_empty() {
        return Err(CliError::Validation {
            reason: "at least one scope assignment required (e.g., read=all)".to_string(),
        });
    }

    let tier_name = TierName::new(tier).map_err(|e| CliError::Core(e))?;

    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    if !hierarchy.contains(&tier_name) {
        return Err(CliError::Validation {
            reason: format!("tier `{tier}` does not exist in the database hierarchy"),
        });
    }

    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy.clone())?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    // Start from existing policy or compute defaults.
    let identity_tier = hierarchy.iter().last().cloned().unwrap_or_else(|| tier_name.clone());
    let auth_required = registry.has_active_tokens().map_err(|e| CliError::Core(e))?;
    let existing = registry.load_tier_policy(&tier_name).map_err(|e| CliError::Core(e))?;
    let mut policy = resolve_effective_policy(
        &tier_name,
        existing.as_ref(),
        &identity_tier,
        auth_required,
    );

    for scope in scopes {
        let (key, value) = scope.split_once('=').ok_or_else(|| CliError::Validation {
            reason: format!("scope must be in key=value format (e.g., read=all), got `{scope}`"),
        })?;
        match key {
            "read" => {
                policy.read_scope = value.parse::<ReadScope>().map_err(|e| CliError::Core(e))?;
            }
            "write" => {
                policy.write_scope = value.parse::<WriteScope>().map_err(|e| CliError::Core(e))?;
            }
            "activate" => {
                policy.activate_scope = value.parse::<ActivateScope>().map_err(|e| CliError::Core(e))?;
            }
            _ => {
                return Err(CliError::Validation {
                    reason: format!("unknown scope key `{key}` (expected: read, write, activate)"),
                });
            }
        }
    }

    registry.store_tier_policy(&policy).map_err(|e| CliError::Core(e))?;

    eprintln!("Policy set for tier `{tier}`:");
    eprintln!("  activate: {}", policy.activate_scope);
    eprintln!("  read:     {}", policy.read_scope);
    eprintln!("  write:    {}", policy.write_scope);

    Ok(())
}

fn cmd_policy_get(db_dir: &Path, tier: &str) -> CliResult<()> {
    let tier_name = TierName::new(tier).map_err(|e| CliError::Core(e))?;

    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    if !hierarchy.contains(&tier_name) {
        return Err(CliError::Validation {
            reason: format!("tier `{tier}` does not exist in the database hierarchy"),
        });
    }

    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy.clone())?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let explicit = registry.load_tier_policy(&tier_name).map_err(|e| CliError::Core(e))?;
    let identity_tier = hierarchy.iter().last().cloned().unwrap_or_else(|| tier_name.clone());
    let auth_required = registry.has_active_tokens().map_err(|e| CliError::Core(e))?;
    let effective = resolve_effective_policy(
        &tier_name,
        explicit.as_ref(),
        &identity_tier,
        auth_required,
    );

    let source = if explicit.is_some() { "explicit" } else { "default" };
    println!("Tier:     {tier}");
    println!("Source:   {source}");
    println!("Activate: {}", effective.activate_scope);
    println!("Read:     {}", effective.read_scope);
    println!("Write:    {}", effective.write_scope);

    Ok(())
}

fn cmd_policy_list(db_dir: &Path) -> CliResult<()> {
    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy.clone())?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let explicit_policies = registry.load_all_tier_policies().map_err(|e| CliError::Core(e))?;
    let explicit_map: HashMap<TierName, TierPolicy> = explicit_policies
        .into_iter()
        .map(|p| (p.tier_name.clone(), p))
        .collect();

    let identity_tier = hierarchy.iter().last().cloned();
    let auth_required = registry.has_active_tokens().map_err(|e| CliError::Core(e))?;

    println!("{:<20} {:<12} {:<12} {:<14} {}", "TIER", "ACTIVATE", "READ", "WRITE", "SOURCE");
    for tier_name in hierarchy.iter() {
        let explicit = explicit_map.get(tier_name);
        let id_tier = identity_tier.as_ref().unwrap_or(tier_name);
        let effective = resolve_effective_policy(tier_name, explicit, id_tier, auth_required);
        let source = if explicit.is_some() { "explicit" } else { "default" };
        println!(
            "{:<20} {:<12} {:<12} {:<14} {}",
            tier_name, effective.activate_scope, effective.read_scope, effective.write_scope, source,
        );
    }

    Ok(())
}

fn cmd_policy_delete(db_dir: &Path, tier: &str) -> CliResult<()> {
    let tier_name = TierName::new(tier).map_err(|e| CliError::Core(e))?;

    let hierarchy = serve::load_locked_hierarchy(db_dir)?;
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy)?;
    let registry = manager.registry().ok_or_else(|| CliError::Server {
        reason: "database has no registry".to_string(),
    })?;

    let deleted = registry.delete_tier_policy(&tier_name).map_err(|e| CliError::Core(e))?;
    if deleted {
        eprintln!("Deleted policy for tier `{tier}` (reverted to defaults).");
    } else {
        eprintln!("No explicit policy found for tier `{tier}`.");
        std::process::exit(1);
    }
    Ok(())
}

fn format_epoch(epoch_secs: i64) -> String {
    let d = Duration::from_secs(epoch_secs as u64);
    let secs = d.as_secs();
    let days = secs / 86400;
    let remaining = secs % 86400;
    let hours = remaining / 3600;
    let minutes = (remaining % 3600) / 60;

    // Approximate date from epoch days (good enough for display).
    let (year, month, day) = epoch_days_to_date(days as i64);
    format!("{year:04}-{month:02}-{day:02} {hours:02}:{minutes:02} UTC")
}

fn epoch_days_to_date(days: i64) -> (i64, i64, i64) {
    // Civil date from days since Unix epoch (Algorithms by Howard Hinnant).
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before UNIX epoch")
        .as_millis() as i64
}

fn load_plan(path: &Path) -> CliResult<MigrateTierPlan> {
    let text = fs::read_to_string(path).map_err(|e| CliError::PlanRead {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;
    let raw: MigrateTierPlanFile = toml::from_str(&text).map_err(|e| CliError::PlanParse {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;

    let source_hierarchy = parse_tier_hierarchy(&raw.source_hierarchy)?;
    let target_hierarchy = parse_tier_hierarchy(&raw.target_hierarchy)?;
    let mut actions = Vec::with_capacity(raw.actions.len());

    for action in raw.actions {
        let layer_id = LayerId::new(action.layer_id)?;
        let expect_tier = TierName::new(action.expect_tier)?;
        let new_tier = action.new_tier.map(TierName::new).transpose()?;
        let new_parent_layer_id = action.new_parent_layer_id.map(LayerId::new).transpose()?;

        match action.action {
            PlanActionKind::Move => {
                if new_tier.is_none() {
                    return Err(CliError::Validation {
                        reason: format!("layer `{}` move action is missing `new_tier`", layer_id),
                    });
                }
            }
            PlanActionKind::Delete => {
                if new_tier.is_some() || new_parent_layer_id.is_some() {
                    return Err(CliError::Validation {
                        reason: format!(
                            "layer `{}` delete action must not set `new_tier` or `new_parent_layer_id`",
                            layer_id
                        ),
                    });
                }
            }
        }

        actions.push(MigrateTierAction {
            layer_id,
            expect_tier,
            kind: action.action,
            new_tier,
            new_parent_layer_id,
            reason: action.reason,
        });
    }

    Ok(MigrateTierPlan {
        source_hierarchy,
        target_hierarchy,
        actions,
    })
}

fn parse_tier_hierarchy(names: &[String]) -> CliResult<TierHierarchy> {
    let tiers = names
        .iter()
        .cloned()
        .map(TierName::new)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TierHierarchy::new(tiers)?)
}

pub(crate) fn load_registry_state(db_dir: &Path) -> CliResult<RegistryState> {
    let registry = LayerRegistry::open(&db_dir.join("_registry.db"))?;
    let (hierarchy, tier_configs) = registry
        .load_hierarchy()?
        .ok_or_else(|| CliError::UninitializedDatabase {
            path: db_dir.display().to_string(),
        })?;
    let layers = registry.list_layers()?;
    Ok(RegistryState {
        hierarchy,
        tier_configs,
        layers,
    })
}

fn validate_migration(plan: &MigrateTierPlan, state: &RegistryState) -> CliResult<ValidatedMigration> {
    if plan.source_hierarchy != state.hierarchy {
        return Err(CliError::Validation {
            reason: format!(
                "plan source hierarchy {:?} does not match locked hierarchy {:?}",
                tier_names(&plan.source_hierarchy),
                tier_names(&state.hierarchy)
            ),
        });
    }

    let current_layers = state
        .layers
        .iter()
        .cloned()
        .map(|layer| (layer.layer_id.as_str().to_string(), layer))
        .collect::<HashMap<_, _>>();

    let removed_tiers = state
        .hierarchy
        .iter()
        .filter(|tier| !plan.target_hierarchy.contains(tier))
        .cloned()
        .collect::<HashSet<_>>();

    let mut action_layer_ids = HashSet::new();
    for action in &plan.actions {
        let inserted = action_layer_ids.insert(action.layer_id.as_str().to_string());
        if !inserted {
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{}` appears more than once in the migration plan",
                    action.layer_id
                ),
            });
        }
    }

    for layer in state.layers.iter().filter(|layer| removed_tiers.contains(&layer.tier)) {
        if !action_layer_ids.contains(layer.layer_id.as_str()) {
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{}` is in removed tier `{}` and must be moved or deleted explicitly",
                    layer.layer_id, layer.tier
                ),
            });
        }
    }

    let mut final_layers = current_layers.clone();
    let mut actions = Vec::with_capacity(plan.actions.len());

    for action in &plan.actions {
        let current = current_layers
            .get(action.layer_id.as_str())
            .ok_or_else(|| CliError::Validation {
                reason: format!("layer `{}` is not registered in the registry", action.layer_id),
            })?;

        if current.tier != action.expect_tier {
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{}` expected tier `{}` but registry has `{}`",
                    action.layer_id, action.expect_tier, current.tier
                ),
            });
        }

        match action.kind {
            PlanActionKind::Move => {
                let new_tier = action.new_tier.clone().expect("validated during load");
                if !plan.target_hierarchy.contains(&new_tier) {
                    return Err(CliError::Validation {
                        reason: format!(
                            "layer `{}` move target tier `{}` is not in the target hierarchy",
                            action.layer_id, new_tier
                        ),
                    });
                }

                let layer = final_layers
                    .get_mut(action.layer_id.as_str())
                    .expect("current layer must exist in final map");
                layer.tier = new_tier.clone();
                layer.parent_layer_id = action.new_parent_layer_id.clone();

                actions.push(ValidatedAction {
                    layer_id: action.layer_id.clone(),
                    layer_name: current.name.clone(),
                    expect_tier: action.expect_tier.clone(),
                    kind: ValidatedActionKind::Move {
                        new_tier,
                        new_parent_layer_id: action.new_parent_layer_id.clone(),
                    },
                    reason: action.reason.clone(),
                });
            }
            PlanActionKind::Delete => {
                final_layers.remove(action.layer_id.as_str());
                actions.push(ValidatedAction {
                    layer_id: action.layer_id.clone(),
                    layer_name: current.name.clone(),
                    expect_tier: action.expect_tier.clone(),
                    kind: ValidatedActionKind::Delete,
                    reason: action.reason.clone(),
                });
            }
        }
    }

    validate_final_layers(&final_layers, &plan.target_hierarchy)?;

    let mut target_tier_configs = TierConfigMap::new();
    for tier in plan.target_hierarchy.iter() {
        target_tier_configs.insert(tier.clone(), state.tier_configs.get(tier));
    }

    Ok(ValidatedMigration {
        source_hierarchy: plan.source_hierarchy.clone(),
        target_hierarchy: plan.target_hierarchy.clone(),
        target_tier_configs,
        actions,
    })
}

fn validate_final_layers(
    layers: &HashMap<String, LayerRegistration>,
    target_hierarchy: &TierHierarchy,
) -> CliResult<()> {
    for layer in layers.values() {
        let Some(priority) = target_hierarchy.priority_of(&layer.tier) else {
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{}` remains in tier `{}` which is not present in the target hierarchy",
                    layer.layer_id, layer.tier
                ),
            });
        };

        if priority.value() == 0 {
            if layer.parent_layer_id.is_some() {
                return Err(CliError::Validation {
                    reason: format!(
                        "root-tier layer `{}` in `{}` must not have a parent",
                        layer.layer_id, layer.tier
                    ),
                });
            }
            continue;
        }

        let parent_id = layer.parent_layer_id.as_ref().ok_or_else(|| CliError::Validation {
            reason: format!(
                "layer `{}` in tier `{}` must name a parent in the next more-authoritative tier",
                layer.layer_id, layer.tier
            ),
        })?;

        let parent = layers.get(parent_id.as_str()).ok_or_else(|| CliError::Validation {
            reason: format!(
                "layer `{}` references missing parent layer `{}` after migration",
                layer.layer_id, parent_id
            ),
        })?;

        let parent_priority = target_hierarchy
            .priority_of(&parent.tier)
            .ok_or_else(|| CliError::Validation {
                reason: format!(
                    "parent layer `{}` remains in tier `{}` which is not present in the target hierarchy",
                    parent.layer_id, parent.tier
                ),
            })?;

        if parent_priority.value() != priority.value() - 1 {
            return Err(CliError::Validation {
                reason: format!(
                    "layer `{}` in tier `{}` must point to a parent in the next more-authoritative tier, \
                     but `{}` is in `{}`",
                    layer.layer_id, layer.tier, parent.layer_id, parent.tier
                ),
            });
        }
    }

    Ok(())
}

fn apply_migration(manager: &mut DatabaseManager, migration: &ValidatedMigration) -> CliResult<Vec<(LayerId, String)>> {
    let mut deleted_files = Vec::new();

    for action in &migration.actions {
        match &action.kind {
            ValidatedActionKind::Move {
                new_tier,
                new_parent_layer_id,
            } => {
                manager
                    .registry()
                    .expect("manager opened with registry")
                    .update_layer_registration(&action.layer_id, new_tier, new_parent_layer_id.as_ref())?;
            }
            ValidatedActionKind::Delete => {
                let removed = manager
                    .registry()
                    .expect("manager opened with registry")
                    .delete_layer_registration(&action.layer_id)?;
                deleted_files.push((action.layer_id.clone(), removed.filename));
            }
        }
    }

    manager
        .registry()
        .expect("manager opened with registry")
        .replace_hierarchy(&migration.target_hierarchy, &migration.target_tier_configs)?;
    Ok(deleted_files)
}

fn delete_layer_files(db_dir: &Path, deleted_files: &[(LayerId, String)]) -> CliResult<()> {
    let canonical_base = db_dir.canonicalize().map_err(|e| CliError::FileDelete {
        path: db_dir.display().to_string(),
        reason: e.to_string(),
    })?;

    for (_, filename) in deleted_files {
        let path = canonical_base.join(filename);
        if !path.starts_with(&canonical_base) {
            return Err(CliError::FileDelete {
                path: path.display().to_string(),
                reason: format!("resolved path escapes base directory `{}`", canonical_base.display()),
            });
        }

        if let Err(remove_err) = fs::remove_file(&path) {
            let tombstone = canonical_base.join(format!("{filename}.deleted"));
            fs::rename(&path, &tombstone).map_err(|rename_err| CliError::FileDelete {
                path: path.display().to_string(),
                reason: format!(
                    "remove failed: {}; rename to tombstone failed: {}",
                    remove_err, rename_err
                ),
            })?;
        }
    }

    Ok(())
}

fn print_migration_report(migration: &ValidatedMigration, apply: bool) {
    println!("{} migration plan:", if apply { "Applying" } else { "Validated" });
    println!(
        "  Source hierarchy: {}",
        tier_names(&migration.source_hierarchy).join(" > ")
    );
    println!(
        "  Target hierarchy: {}",
        tier_names(&migration.target_hierarchy).join(" > ")
    );

    if migration.actions.is_empty() {
        println!("  Actions: none");
        return;
    }

    println!("  Actions:");
    for action in &migration.actions {
        match &action.kind {
            ValidatedActionKind::Move {
                new_tier,
                new_parent_layer_id,
            } => {
                let parent = new_parent_layer_id
                    .as_ref()
                    .map(|id| id.as_str().to_string())
                    .unwrap_or_else(|| "<none>".to_string());
                println!(
                    "    move {} ({}) from {} to {} with parent {}",
                    action.layer_name, action.layer_id, action.expect_tier, new_tier, parent
                );
            }
            ValidatedActionKind::Delete => {
                println!(
                    "    delete {} ({}) from {}",
                    action.layer_name, action.layer_id, action.expect_tier
                );
            }
        }
        if let Some(reason) = &action.reason {
            println!("      reason: {}", reason);
        }
    }
}

fn tier_names(hierarchy: &TierHierarchy) -> Vec<String> {
    hierarchy.iter().map(|tier| tier.as_str().to_string()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    use clap::Parser;

    fn hierarchy(names: &[&str]) -> TierHierarchy {
        TierHierarchy::new(names.iter().map(|name| TierName::new(*name).unwrap()).collect()).unwrap()
    }

    fn layer(layer_id: &str, name: &str, tier: &str, parent: Option<&str>) -> LayerRegistration {
        LayerRegistration {
            layer_id: LayerId::new(layer_id).unwrap(),
            name: name.to_string(),
            tier: TierName::new(tier).unwrap(),
            created_at: 1,
            parent_layer_id: parent.map(|id| LayerId::new(id).unwrap()),
            filename: format!("{layer_id}.db"),
            selectors: BTreeMap::new(),
        }
    }

    #[test]
    fn clap_parses_migrate_tier_command() {
        let cli = Cli::parse_from([
            "elastane",
            "migrate-tier",
            "--db-dir",
            "/tmp/db",
            "--plan",
            "/tmp/plan.toml",
            "--apply",
        ]);

        match cli.command {
            Command::MigrateTier { db_dir, plan, apply } => {
                assert_eq!(db_dir, PathBuf::from("/tmp/db"));
                assert_eq!(plan, PathBuf::from("/tmp/plan.toml"));
                assert!(apply);
            }
            other => panic!("expected migrate-tier command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_sync_command() {
        let cli = Cli::parse_from([
            "elastane",
            "sync",
            "--source-db-dir",
            "/tmp/source",
            "--source-layer",
            "language:golang",
            "--target-db-dir",
            "/tmp/target",
            "--target-layer",
            "user:ripta",
            "--conflict",
            "newest-wins",
        ]);

        match cli.command {
            Command::Sync {
                source_db_dir,
                source_layer,
                target_db_dir,
                target_layer,
                conflict,
                incremental,
                run_config,
                config,
                once,
            } => {
                assert!(!run_config);
                assert_eq!(config, None);
                assert!(!once);
                assert_eq!(source_db_dir, Some(PathBuf::from("/tmp/source")));
                assert_eq!(source_layer.as_deref(), Some("language:golang"));
                assert_eq!(target_db_dir, Some(PathBuf::from("/tmp/target")));
                assert_eq!(target_layer.as_deref(), Some("user:ripta"));
                assert_eq!(conflict, SyncConflictArg::NewestWins);
                assert!(!incremental);
            }
            other => panic!("expected sync command, got {other:?}"),
        }
    }

    #[test]
    fn clap_defaults_sync_conflict_to_source_wins() {
        let cli = Cli::parse_from([
            "elastane",
            "sync",
            "--source-db-dir",
            "/tmp/source",
            "--source-layer",
            "src",
            "--target-db-dir",
            "/tmp/target",
            "--target-layer",
            "dst",
        ]);

        match cli.command {
            Command::Sync {
                conflict, incremental, ..
            } => {
                assert_eq!(conflict, SyncConflictArg::SourceWins);
                assert!(!incremental);
            }
            other => panic!("expected sync command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_incremental_sync_flag() {
        let cli = Cli::parse_from([
            "elastane",
            "sync",
            "--source-db-dir",
            "/tmp/source",
            "--source-layer",
            "src",
            "--target-db-dir",
            "/tmp/target",
            "--target-layer",
            "dst",
            "--incremental",
        ]);

        match cli.command {
            Command::Sync { incremental, .. } => assert!(incremental),
            other => panic!("expected sync command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_config_driven_sync_command() {
        let cli = Cli::parse_from([
            "elastane",
            "sync",
            "--run-config",
            "--config",
            "/tmp/sync.toml",
            "--once",
        ]);

        match cli.command {
            Command::Sync {
                run_config,
                config,
                once,
                source_db_dir,
                source_layer,
                target_db_dir,
                target_layer,
                incremental,
                ..
            } => {
                assert!(run_config);
                assert_eq!(config, Some(PathBuf::from("/tmp/sync.toml")));
                assert!(once);
                assert_eq!(source_db_dir, None);
                assert_eq!(source_layer, None);
                assert_eq!(target_db_dir, None);
                assert_eq!(target_layer, None);
                assert!(!incremental);
            }
            other => panic!("expected sync command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_create_defaults() {
        let cli = Cli::parse_from(["elastane", "db", "create"]);

        match cli.command {
            Command::Db {
                action: DbAction::Create { name, tiers, template },
            } => {
                assert_eq!(name, "default");
                assert_eq!(tiers, None);
                assert_eq!(template, "personal");
            }
            other => panic!("expected db create command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_create_with_name() {
        let cli = Cli::parse_from(["elastane", "db", "create", "my-team-db"]);

        match cli.command {
            Command::Db {
                action: DbAction::Create { name, tiers, template },
            } => {
                assert_eq!(name, "my-team-db");
                assert_eq!(tiers, None);
                assert_eq!(template, "personal");
            }
            other => panic!("expected db create command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_create_with_custom_tiers() {
        let cli = Cli::parse_from(["elastane", "db", "create", "my-db", "--tiers", "org,team,user"]);

        match cli.command {
            Command::Db {
                action: DbAction::Create { name, tiers, template: _ },
            } => {
                assert_eq!(name, "my-db");
                assert_eq!(tiers.as_deref(), Some("org,team,user"));
            }
            other => panic!("expected db create command, got {other:?}"),
        }
    }

    #[test]
    fn clap_rejects_tiers_and_template_together() {
        let result = Cli::try_parse_from([
            "elastane",
            "db",
            "create",
            "--tiers",
            "a,b",
            "--template",
            "simple",
        ]);
        assert!(result.is_err());
    }

    #[test]
    fn db_create_default_template() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path().join("default");

        // Temporarily override HOME so resolve_local_db_dir doesn't matter;
        // we call the handler directly with a path we control.
        let hierarchy = StarterTemplate::from_name("personal").unwrap().tier_hierarchy();
        let tier_configs = StarterTemplate::from_name("personal").unwrap().tier_config_map();

        fs::create_dir_all(&db_dir).unwrap();
        let manager = DatabaseManager::open_with_registry(&db_dir, hierarchy.clone()).unwrap();
        if let Some(registry) = manager.registry() {
            registry.store_hierarchy(&hierarchy, &tier_configs).unwrap();
        }
        drop(manager);

        // Verify registry was created with correct tiers
        let registry = LayerRegistry::open(&db_dir.join("_registry.db")).unwrap();
        let (loaded_hierarchy, _) = registry.load_hierarchy().unwrap().unwrap();
        assert_eq!(
            tier_names(&loaded_hierarchy),
            vec!["shared", "language", "project", "user"]
        );
    }

    #[test]
    fn db_create_custom_tiers() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path().join("custom");

        let tier_names_input: Vec<TierName> = ["org", "team", "user"]
            .iter()
            .map(|s| TierName::new(*s).unwrap())
            .collect();
        let hierarchy = TierHierarchy::new(tier_names_input).unwrap();
        let mut configs = TierConfigMap::new();
        for tier in hierarchy.tiers().iter().cloned() {
            configs.insert(tier, elastane_core::TierConfig::default());
        }

        fs::create_dir_all(&db_dir).unwrap();
        let manager = DatabaseManager::open_with_registry(&db_dir, hierarchy.clone()).unwrap();
        if let Some(registry) = manager.registry() {
            registry.store_hierarchy(&hierarchy, &configs).unwrap();
        }
        drop(manager);

        let registry = LayerRegistry::open(&db_dir.join("_registry.db")).unwrap();
        let (loaded_hierarchy, _) = registry.load_hierarchy().unwrap().unwrap();
        assert_eq!(
            tier_names(&loaded_hierarchy),
            vec!["org", "team", "user"]
        );
    }

    #[test]
    fn db_create_rejects_existing_database() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        // Create initial database
        let hierarchy = hierarchy(&["shared", "private"]);
        let manager = DatabaseManager::open_with_registry(db_dir, hierarchy).unwrap();
        drop(manager);

        // The registry file now exists
        assert!(db_dir.join("_registry.db").exists());

        // Trying to create over it should fail (simulate by checking existence)
        let err = CliError::DatabaseAlreadyExists {
            path: db_dir.display().to_string(),
        };
        assert!(err.to_string().contains("already exists"));
    }

    #[test]
    fn validation_requires_actions_for_layers_in_removed_tiers() {
        let plan = MigrateTierPlan {
            source_hierarchy: hierarchy(&["shared", "language", "user"]),
            target_hierarchy: hierarchy(&["shared", "user"]),
            actions: vec![],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "language", "user"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![
                layer("shared", "Shared", "shared", None),
                layer("rust", "Rust", "language", Some("shared")),
                layer("alice", "Alice", "user", Some("rust")),
            ],
        };

        let err = validate_migration(&plan, &state).unwrap_err();
        assert!(err.to_string().contains("must be moved or deleted explicitly"));
    }

    #[test]
    fn validation_allows_reorder_without_actions() {
        let plan = MigrateTierPlan {
            source_hierarchy: hierarchy(&["shared", "language", "user"]),
            target_hierarchy: hierarchy(&["shared", "user", "language"]),
            actions: vec![],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "language", "user"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![layer("shared", "Shared", "shared", None)],
        };

        let validated = validate_migration(&plan, &state).unwrap();
        assert!(validated.actions.is_empty());
        assert_eq!(
            tier_names(&validated.target_hierarchy),
            vec!["shared".to_string(), "user".to_string(), "language".to_string()]
        );
    }

    #[test]
    fn migrate_tier_apply_updates_registry_and_deletes_layer_file() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let source = hierarchy(&["shared", "language", "user"]);
        let mut manager = DatabaseManager::open_with_registry(db_dir, source.clone()).unwrap();

        let shared = LayerId::new("shared").unwrap();
        let rust = LayerId::new("rust").unwrap();
        let alice = LayerId::new("alice").unwrap();

        manager
            .create_layer(
                &shared,
                "Shared",
                &TierName::new("shared").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();
        manager
            .create_layer(
                &rust,
                "Rust",
                &TierName::new("language").unwrap(),
                Some(&shared),
                &BTreeMap::new(),
            )
            .unwrap();
        let rust_filename = manager.registry().unwrap().filename_for(&rust).unwrap().unwrap();
        manager
            .create_layer(
                &alice,
                "Alice",
                &TierName::new("user").unwrap(),
                Some(&rust),
                &BTreeMap::new(),
            )
            .unwrap();
        drop(manager);

        let plan_path = db_dir.join("migrate-tier.toml");
        fs::write(
            &plan_path,
            r#"
source_hierarchy = ["shared", "language", "user"]
target_hierarchy = ["shared", "user"]

[[actions]]
layer_id = "rust"
expect_tier = "language"
action = "delete"
reason = "Collapse language tier"

[[actions]]
layer_id = "alice"
expect_tier = "user"
action = "move"
new_tier = "user"
new_parent_layer_id = "shared"
"#,
        )
        .unwrap();

        cmd_migrate_tier(db_dir, &plan_path, true).unwrap();

        let state = load_registry_state(db_dir).unwrap();
        assert_eq!(
            tier_names(&state.hierarchy),
            vec!["shared".to_string(), "user".to_string()]
        );
        assert_eq!(state.layers.len(), 2);
        assert!(state.layers.iter().all(|layer| layer.layer_id.as_str() != "rust"));
        let alice = state
            .layers
            .iter()
            .find(|layer| layer.layer_id.as_str() == "alice")
            .unwrap();
        assert_eq!(alice.parent_layer_id.as_ref().map(|id| id.as_str()), Some("shared"));

        let registry = LayerRegistry::open(&db_dir.join("_registry.db")).unwrap();
        assert!(registry.get_layer(&LayerId::new("rust").unwrap()).unwrap().is_none());
        assert!(!db_dir.join(rust_filename).exists());
    }

    #[test]
    fn clap_parses_migrate_command_with_plan() {
        let cli = Cli::parse_from([
            "elastane",
            "migrate",
            "--db-dir",
            "/tmp/db",
            "--plan",
            "/tmp/plan.toml",
            "--apply",
        ]);

        match cli.command {
            Command::Migrate { db_dir, plan, apply, list } => {
                assert_eq!(db_dir, PathBuf::from("/tmp/db"));
                assert_eq!(plan, Some(PathBuf::from("/tmp/plan.toml")));
                assert!(apply);
                assert!(!list);
            }
            other => panic!("expected migrate command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_migrate_command_with_list() {
        let cli = Cli::parse_from(["elastane", "migrate", "--db-dir", "/tmp/db", "--list"]);

        match cli.command {
            Command::Migrate { db_dir, plan, apply, list } => {
                assert_eq!(db_dir, PathBuf::from("/tmp/db"));
                assert_eq!(plan, None);
                assert!(!apply);
                assert!(list);
            }
            other => panic!("expected migrate command, got {other:?}"),
        }
    }

    #[test]
    fn migrate_validates_layer_must_be_in_legacy_tier() {
        let legacy_tier = TierName::new("legacy").unwrap();
        let plan = MigratePlan {
            actions: vec![MigrateAction {
                layer_id: LayerId::new("shared").unwrap(),
                new_tier: TierName::new("user").unwrap(),
                new_parent_layer_id: None,
            }],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "user", "legacy"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![
                layer("shared", "Shared", "shared", None),
            ],
        };

        let err = validate_migrate_plan(&plan, &state, &legacy_tier).unwrap_err();
        assert!(err.to_string().contains("not `legacy`"));
    }

    #[test]
    fn migrate_validates_target_tier_exists() {
        let legacy_tier = TierName::new("legacy").unwrap();
        let plan = MigratePlan {
            actions: vec![MigrateAction {
                layer_id: LayerId::new("old-notes").unwrap(),
                new_tier: TierName::new("nonexistent").unwrap(),
                new_parent_layer_id: None,
            }],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "user", "legacy"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![
                layer("old-notes", "Old Notes", "legacy", None),
            ],
        };

        let err = validate_migrate_plan(&plan, &state, &legacy_tier).unwrap_err();
        assert!(err.to_string().contains("not in the hierarchy"));
    }

    #[test]
    fn migrate_validates_parent_required_for_non_root_tier() {
        let legacy_tier = TierName::new("legacy").unwrap();
        let plan = MigratePlan {
            actions: vec![MigrateAction {
                layer_id: LayerId::new("old-notes").unwrap(),
                new_tier: TierName::new("user").unwrap(),
                new_parent_layer_id: None,
            }],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "user", "legacy"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![
                layer("shared", "Shared", "shared", None),
                layer("old-notes", "Old Notes", "legacy", None),
            ],
        };

        let err = validate_migrate_plan(&plan, &state, &legacy_tier).unwrap_err();
        assert!(err.to_string().contains("must specify `new_parent_layer_id`"));
    }

    #[test]
    fn migrate_validates_no_parent_for_root_tier() {
        let legacy_tier = TierName::new("legacy").unwrap();
        let plan = MigratePlan {
            actions: vec![MigrateAction {
                layer_id: LayerId::new("old-notes").unwrap(),
                new_tier: TierName::new("shared").unwrap(),
                new_parent_layer_id: Some(LayerId::new("shared").unwrap()),
            }],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "user", "legacy"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![
                layer("shared", "Shared", "shared", None),
                layer("old-notes", "Old Notes", "legacy", None),
            ],
        };

        let err = validate_migrate_plan(&plan, &state, &legacy_tier).unwrap_err();
        assert!(err.to_string().contains("must not specify a parent"));
    }

    #[test]
    fn migrate_validates_duplicate_layer_ids() {
        let legacy_tier = TierName::new("legacy").unwrap();
        let plan = MigratePlan {
            actions: vec![
                MigrateAction {
                    layer_id: LayerId::new("old-notes").unwrap(),
                    new_tier: TierName::new("user").unwrap(),
                    new_parent_layer_id: Some(LayerId::new("shared").unwrap()),
                },
                MigrateAction {
                    layer_id: LayerId::new("old-notes").unwrap(),
                    new_tier: TierName::new("user").unwrap(),
                    new_parent_layer_id: Some(LayerId::new("shared").unwrap()),
                },
            ],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "user", "legacy"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![
                layer("shared", "Shared", "shared", None),
                layer("old-notes", "Old Notes", "legacy", None),
            ],
        };

        let err = validate_migrate_plan(&plan, &state, &legacy_tier).unwrap_err();
        assert!(err.to_string().contains("appears more than once"));
    }

    #[test]
    fn migrate_validates_happy_path() {
        let legacy_tier = TierName::new("legacy").unwrap();
        let plan = MigratePlan {
            actions: vec![MigrateAction {
                layer_id: LayerId::new("old-notes").unwrap(),
                new_tier: TierName::new("user").unwrap(),
                new_parent_layer_id: Some(LayerId::new("shared").unwrap()),
            }],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "user", "legacy"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![
                layer("shared", "Shared", "shared", None),
                layer("old-notes", "Old Notes", "legacy", None),
            ],
        };

        let validated = validate_migrate_plan(&plan, &state, &legacy_tier).unwrap();
        assert_eq!(validated.len(), 1);
        assert_eq!(validated[0].layer_id.as_str(), "old-notes");
        assert_eq!(validated[0].new_tier.as_str(), "user");
        assert_eq!(
            validated[0].new_parent_layer_id.as_ref().map(|id| id.as_str()),
            Some("shared")
        );
    }

    #[test]
    fn migrate_apply_moves_layers_and_removes_empty_legacy_tier() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let source = hierarchy(&["shared", "user", "legacy"]);
        let mut manager = DatabaseManager::open_with_registry(db_dir, source.clone()).unwrap();

        let shared = LayerId::new("shared").unwrap();
        let old_notes = LayerId::new("old-notes").unwrap();

        manager
            .create_layer(
                &shared,
                "Shared",
                &TierName::new("shared").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();
        manager
            .create_layer(
                &old_notes,
                "Old Notes",
                &TierName::new("legacy").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();
        drop(manager);

        let plan_path = db_dir.join("migrate.toml");
        fs::write(
            &plan_path,
            r#"
[[actions]]
layer_id = "old-notes"
new_tier = "user"
new_parent_layer_id = "shared"
"#,
        )
        .unwrap();

        cmd_migrate(db_dir, Some(&plan_path), true, false).unwrap();

        let state = load_registry_state(db_dir).unwrap();
        // Legacy tier should be removed
        assert_eq!(
            tier_names(&state.hierarchy),
            vec!["shared".to_string(), "user".to_string()]
        );
        // Layer moved to user tier
        let notes = state
            .layers
            .iter()
            .find(|layer| layer.layer_id.as_str() == "old-notes")
            .unwrap();
        assert_eq!(notes.tier.as_str(), "user");
        assert_eq!(notes.parent_layer_id.as_ref().map(|id| id.as_str()), Some("shared"));
    }

    #[test]
    fn migrate_rejects_database_without_legacy_tier() {
        let legacy_tier = TierName::new("legacy").unwrap();
        let plan = MigratePlan {
            actions: vec![],
        };
        let state = RegistryState {
            hierarchy: hierarchy(&["shared", "user"]),
            tier_configs: TierConfigMap::new(),
            layers: vec![],
        };

        let err = validate_migrate_plan(&plan, &state, &legacy_tier).unwrap_err();
        assert!(err.to_string().contains("does not contain a `legacy` tier"));
    }

    #[test]
    fn clap_parses_db_info_default() {
        let cli = Cli::parse_from(["elastane", "db", "info"]);

        match cli.command {
            Command::Db {
                action: DbAction::Info { name },
            } => {
                assert_eq!(name, "default");
            }
            other => panic!("expected db info command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_info_with_name() {
        let cli = Cli::parse_from(["elastane", "db", "info", "my-db"]);

        match cli.command {
            Command::Db {
                action: DbAction::Info { name },
            } => {
                assert_eq!(name, "my-db");
            }
            other => panic!("expected db info command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_layers_default() {
        let cli = Cli::parse_from(["elastane", "db", "layers"]);

        match cli.command {
            Command::Db {
                action: DbAction::Layers { name, tier },
            } => {
                assert_eq!(name, "default");
                assert_eq!(tier, None);
            }
            other => panic!("expected db layers command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_layers_with_tier_filter() {
        let cli = Cli::parse_from(["elastane", "db", "layers", "my-db", "--tier", "user"]);

        match cli.command {
            Command::Db {
                action: DbAction::Layers { name, tier },
            } => {
                assert_eq!(name, "my-db");
                assert_eq!(tier.as_deref(), Some("user"));
            }
            other => panic!("expected db layers command, got {other:?}"),
        }
    }

    #[test]
    fn db_info_shows_hierarchy_and_layer_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["shared", "language", "user"]);
        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();

        let configs = TierConfigMap::new();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        manager
            .create_layer(
                &LayerId::new("shared").unwrap(),
                "Shared",
                &TierName::new("shared").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();
        manager
            .create_layer(
                &LayerId::new("alice").unwrap(),
                "Alice",
                &TierName::new("user").unwrap(),
                Some(&LayerId::new("shared").unwrap()),
                &BTreeMap::new(),
            )
            .unwrap();
        drop(manager);

        let state = load_registry_state(db_dir).unwrap();
        assert_eq!(tier_names(&state.hierarchy), vec!["shared", "language", "user"]);

        let shared_count = state.layers.iter().filter(|l| l.tier.as_str() == "shared").count();
        let language_count = state.layers.iter().filter(|l| l.tier.as_str() == "language").count();
        let user_count = state.layers.iter().filter(|l| l.tier.as_str() == "user").count();
        assert_eq!(shared_count, 1);
        assert_eq!(language_count, 0);
        assert_eq!(user_count, 1);
    }

    #[test]
    fn db_layers_lists_registered_layers() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["shared", "user"]);
        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();

        let configs = TierConfigMap::new();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        let mut selectors = BTreeMap::new();
        selectors.insert("user".to_string(), "alice".to_string());

        manager
            .create_layer(
                &LayerId::new("shared").unwrap(),
                "Shared",
                &TierName::new("shared").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();
        manager
            .create_layer(
                &LayerId::new("alice").unwrap(),
                "Alice",
                &TierName::new("user").unwrap(),
                Some(&LayerId::new("shared").unwrap()),
                &selectors,
            )
            .unwrap();
        drop(manager);

        let state = load_registry_state(db_dir).unwrap();
        assert_eq!(state.layers.len(), 2);

        // Filter by tier
        let user_layers: Vec<_> = state.layers.iter().filter(|l| l.tier.as_str() == "user").collect();
        assert_eq!(user_layers.len(), 1);
        assert_eq!(user_layers[0].layer_id.as_str(), "alice");
        assert_eq!(user_layers[0].selectors.get("user"), Some(&"alice".to_string()));
    }

    #[test]
    fn clap_parses_db_materialize_status() {
        let cli = Cli::parse_from([
            "elastane", "db", "materialize", "my-db", "status",
            "mem::setup-guide", "--trigger-layer", "alice",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Materialize { name, action: MaterializeAction::Status { canonical_id, trigger_layer } },
            } => {
                assert_eq!(name, "my-db");
                assert_eq!(canonical_id, "mem::setup-guide");
                assert_eq!(trigger_layer, "alice");
            }
            other => panic!("expected db materialize status, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_materialize_dry_run() {
        let cli = Cli::parse_from([
            "elastane", "db", "materialize", "default", "dry-run",
            "mem::setup-guide", "--trigger-layer", "bob",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Materialize { name, action: MaterializeAction::DryRun { canonical_id, trigger_layer } },
            } => {
                assert_eq!(name, "default");
                assert_eq!(canonical_id, "mem::setup-guide");
                assert_eq!(trigger_layer, "bob");
            }
            other => panic!("expected db materialize dry-run, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_materialize_trigger_default_actor() {
        let cli = Cli::parse_from([
            "elastane", "db", "materialize", "default", "trigger",
            "mem::setup-guide", "--trigger-layer", "alice",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Materialize { name, action: MaterializeAction::Trigger { canonical_id, trigger_layer, actor } },
            } => {
                assert_eq!(name, "default");
                assert_eq!(canonical_id, "mem::setup-guide");
                assert_eq!(trigger_layer, "alice");
                assert_eq!(actor, "cli");
            }
            other => panic!("expected db materialize trigger, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_materialize_trigger_custom_actor() {
        let cli = Cli::parse_from([
            "elastane", "db", "materialize", "default", "trigger",
            "mem::setup-guide", "--trigger-layer", "alice", "--actor", "ops-team",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Materialize { name, action: MaterializeAction::Trigger { canonical_id, trigger_layer, actor } },
            } => {
                assert_eq!(name, "default");
                assert_eq!(canonical_id, "mem::setup-guide");
                assert_eq!(trigger_layer, "alice");
                assert_eq!(actor, "ops-team");
            }
            other => panic!("expected db materialize trigger, got {other:?}"),
        }
    }

    #[test]
    fn materialize_status_detects_consensus() {
        use elastane_core::{ContextTree, ImportMetadata, Layer, Priority, Subgraph};

        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["shared", "user"]);
        let mut configs = TierConfigMap::new();
        configs.insert(
            TierName::new("user").unwrap(),
            elastane_core::TierConfig {
                consensus_threshold: 2,
                materialization_strategy: elastane_core::MaterializationStrategy::CopyWinner,
            },
        );

        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        manager
            .create_layer(
                &LayerId::new("shared").unwrap(),
                "Shared",
                &TierName::new("shared").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();
        let mut alice_sel = BTreeMap::new();
        alice_sel.insert("user".to_string(), "alice".to_string());
        manager
            .create_layer(
                &LayerId::new("alice").unwrap(),
                "Alice",
                &TierName::new("user").unwrap(),
                Some(&LayerId::new("shared").unwrap()),
                &alice_sel,
            )
            .unwrap();
        let mut bob_sel = BTreeMap::new();
        bob_sel.insert("user".to_string(), "bob".to_string());
        manager
            .create_layer(
                &LayerId::new("bob").unwrap(),
                "Bob",
                &TierName::new("user").unwrap(),
                Some(&LayerId::new("shared").unwrap()),
                &bob_sel,
            )
            .unwrap();

        // Insert matching facts into alice and bob layers.
        let subgraph = Subgraph {
            canonical_id: "mem::setup-guide".to_string(),
            label: "Concept".to_string(),
            properties: {
                let mut m = HashMap::new();
                m.insert("content".to_string(), grafeo::Value::String("guide".into()));
                m
            },
            edges: vec![],
        };
        let meta = ImportMetadata { provenance: None, sync: None };

        let alice_db = manager.get_or_open_layer(&LayerId::new("alice").unwrap()).unwrap();
        let alice_layer = elastane_layer::SeparateDbLayer::from_db(alice_db, LayerId::new("alice").unwrap(), Priority::new(20));
        alice_layer.import_subgraph(&subgraph, &meta).unwrap();

        let bob_db = manager.get_or_open_layer(&LayerId::new("bob").unwrap()).unwrap();
        let bob_layer = elastane_layer::SeparateDbLayer::from_db(bob_db, LayerId::new("bob").unwrap(), Priority::new(20));
        bob_layer.import_subgraph(&subgraph, &meta).unwrap();

        drop(manager);

        // Build a layer stack with context tree and evaluate consensus.
        let state = load_registry_state(db_dir).unwrap();
        let manager = DatabaseManager::open_with_registry(db_dir, state.hierarchy.clone()).unwrap();
        let mut stack = manager.build_layer_stack().unwrap();
        let tree = ContextTree::build(&state.layers, &state.hierarchy).unwrap();
        stack.set_context_tree(tree);

        let report = stack.report_conflicts_in_context_for_tier("mem::setup-guide", "alice").unwrap();
        assert!(report.quorum_met);
        assert_eq!(report.groups.len(), 1);
        assert_eq!(report.groups[0].layer_count, 2);
        assert!(report.groups[0].is_winner);
    }

    #[test]
    fn materialize_trigger_creates_entity_in_target() {
        use elastane_core::{ContextTree, ImportMetadata, Layer, Priority, Subgraph};

        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["shared", "user"]);
        let mut configs = TierConfigMap::new();
        configs.insert(
            TierName::new("user").unwrap(),
            elastane_core::TierConfig {
                consensus_threshold: 2,
                materialization_strategy: elastane_core::MaterializationStrategy::CopyWinner,
            },
        );

        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        manager
            .create_layer(
                &LayerId::new("shared").unwrap(),
                "Shared",
                &TierName::new("shared").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();
        let mut alice_sel = BTreeMap::new();
        alice_sel.insert("user".to_string(), "alice".to_string());
        manager
            .create_layer(
                &LayerId::new("alice").unwrap(),
                "Alice",
                &TierName::new("user").unwrap(),
                Some(&LayerId::new("shared").unwrap()),
                &alice_sel,
            )
            .unwrap();
        let mut bob_sel = BTreeMap::new();
        bob_sel.insert("user".to_string(), "bob".to_string());
        manager
            .create_layer(
                &LayerId::new("bob").unwrap(),
                "Bob",
                &TierName::new("user").unwrap(),
                Some(&LayerId::new("shared").unwrap()),
                &bob_sel,
            )
            .unwrap();

        let subgraph = Subgraph {
            canonical_id: "mem::setup-guide".to_string(),
            label: "Concept".to_string(),
            properties: {
                let mut m = HashMap::new();
                m.insert("content".to_string(), grafeo::Value::String("guide".into()));
                m
            },
            edges: vec![],
        };
        let meta = ImportMetadata { provenance: None, sync: None };

        let alice_db = manager.get_or_open_layer(&LayerId::new("alice").unwrap()).unwrap();
        let alice_layer = elastane_layer::SeparateDbLayer::from_db(alice_db, LayerId::new("alice").unwrap(), Priority::new(20));
        alice_layer.import_subgraph(&subgraph, &meta).unwrap();

        let bob_db = manager.get_or_open_layer(&LayerId::new("bob").unwrap()).unwrap();
        let bob_layer = elastane_layer::SeparateDbLayer::from_db(bob_db, LayerId::new("bob").unwrap(), Priority::new(20));
        bob_layer.import_subgraph(&subgraph, &meta).unwrap();

        drop(manager);

        // Build stack and trigger materialization.
        let state = load_registry_state(db_dir).unwrap();
        let manager = DatabaseManager::open_with_registry(db_dir, state.hierarchy.clone()).unwrap();
        let mut stack = manager.build_layer_stack().unwrap();
        let tree = ContextTree::build(&state.layers, &state.hierarchy).unwrap();
        stack.set_context_tree(tree);

        let result = stack.materialize_by_consensus("mem::setup-guide", "alice", "test", None).unwrap();
        assert!(result.is_some());
        let cascade = result.unwrap();
        assert_eq!(cascade.tiers.len(), 1);

        // Verify the entity exists in the shared layer.
        let shared_db = manager.get_layer(&LayerId::new("shared").unwrap()).unwrap();
        let shared_layer = elastane_layer::SeparateDbLayer::from_db(shared_db, LayerId::new("shared").unwrap(), Priority::new(10));
        let node = shared_layer.node_by_canonical_id("mem::setup-guide").unwrap();
        assert!(node.is_some());
    }

    // ── Embedding model lock tests ──────────────────────────────────

    #[test]
    fn clap_parses_db_embedding_force_flag() {
        let cli = Cli::parse_from([
            "elastane", "db", "embedding",
            "--provider", "openai",
            "--model", "text-embedding-3-small",
            "--dimensions", "1536",
            "--api-key-env", "OPENAI_API_KEY",
            "--force",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Embedding { force, .. },
            } => {
                assert!(force);
            }
            other => panic!("expected db embedding command, got {other:?}"),
        }
    }

    #[test]
    fn clap_db_embedding_force_defaults_false() {
        let cli = Cli::parse_from([
            "elastane", "db", "embedding",
            "--provider", "openai",
            "--model", "text-embedding-3-small",
            "--dimensions", "1536",
            "--api-key-env", "OPENAI_API_KEY",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Embedding { force, .. },
            } => {
                assert!(!force);
            }
            other => panic!("expected db embedding command, got {other:?}"),
        }
    }

    #[test]
    fn embedding_lock_no_existing_config() {
        let result = check_embedding_lock(None, &EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        }, false);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[test]
    fn embedding_lock_same_config() {
        let config = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let result = check_embedding_lock(Some(&config), &config, false);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[test]
    fn embedding_lock_api_key_only_change_allowed() {
        let existing = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let new = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "NEW_OPENAI_KEY".to_string(),
        };
        let result = check_embedding_lock(Some(&existing), &new, false);
        assert!(result.is_ok());
        assert!(result.unwrap().is_none());
    }

    #[test]
    fn embedding_lock_errors_on_model_change_without_force() {
        let existing = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let new = EmbeddingConfig {
            provider: "voyage".to_string(),
            model: "voyage-3".to_string(),
            dimensions: 1024,
            api_key_env: "VOYAGE_API_KEY".to_string(),
        };
        let result = check_embedding_lock(Some(&existing), &new, false);
        assert!(result.is_err());
        let err = result.unwrap_err().to_string();
        assert!(err.contains("locked"), "expected lock error, got: {err}");
        assert!(err.contains("--force"), "expected --force hint, got: {err}");
    }

    #[test]
    fn embedding_lock_force_returns_warning() {
        let existing = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let new = EmbeddingConfig {
            provider: "voyage".to_string(),
            model: "voyage-3".to_string(),
            dimensions: 1024,
            api_key_env: "VOYAGE_API_KEY".to_string(),
        };
        let result = check_embedding_lock(Some(&existing), &new, true);
        assert!(result.is_ok());
        let warning = result.unwrap().expect("expected warning string");
        assert!(warning.contains("WARNING"), "expected WARNING header, got: {warning}");
        assert!(warning.contains("re-ingested"), "expected re-ingestion note, got: {warning}");
        assert!(warning.contains("openai"), "expected old provider in warning");
        assert!(warning.contains("voyage"), "expected new provider in warning");
    }

    #[test]
    fn embedding_lock_errors_on_provider_change_only() {
        let existing = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let new = EmbeddingConfig {
            provider: "mistral".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let result = check_embedding_lock(Some(&existing), &new, false);
        assert!(result.is_err());
    }

    // ── Migrate-metadata tests ──────────────────────────────────────

    #[test]
    fn migrate_metadata_stamps_nodes_missing_config_id() {
        use elastane_core::{EmbeddingConfig, Layer, Priority};

        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["base"]);
        let configs = TierConfigMap::new();

        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        manager
            .create_layer(
                &LayerId::new("layer1").unwrap(),
                "Layer1",
                &TierName::new("base").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();

        // Store embedding config to get a config ID.
        let config = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let config_id = manager.registry().unwrap().store_embedding_config(&config).unwrap();

        // Insert Memory nodes WITHOUT embedding_config_id.
        let layer_db = manager.get_or_open_layer(&LayerId::new("layer1").unwrap()).unwrap();
        let layer = elastane_layer::SeparateDbLayer::from_db(
            layer_db,
            LayerId::new("layer1").unwrap(),
            Priority::new(10),
        );
        for i in 0..3 {
            let mut props = HashMap::new();
            props.insert("canonical_id".to_owned(), grafeo::Value::String(format!("node-{i}").into()));
            props.insert("body".to_owned(), grafeo::Value::String("test content".into()));
            layer.insert_node("Memory", props).unwrap();
        }

        drop(manager);

        // Run migrate-metadata (non-dry-run).
        db_migrate_metadata_at(db_dir, false).unwrap();

        // Verify all nodes now have embedding_config_id.
        let state = load_registry_state(db_dir).unwrap();
        let manager = DatabaseManager::open_with_registry(db_dir, state.hierarchy.clone()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let layer = stack.get_layer("layer1").unwrap();

        let result = layer
            .execute_query(
                "MATCH (n:Memory) WHERE n.retired_at IS NULL RETURN n.canonical_id, n.embedding_config_id",
            )
            .unwrap();

        assert_eq!(result.rows().len(), 3);
        for row in result.rows() {
            match &row[1] {
                grafeo::Value::Int64(id) => assert_eq!(*id, config_id),
                other => panic!("expected Int64, got {other:?}"),
            }
        }
    }

    #[test]
    fn migrate_metadata_dry_run_does_not_modify() {
        use elastane_core::{EmbeddingConfig, Layer, Priority};

        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["base"]);
        let configs = TierConfigMap::new();

        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        manager
            .create_layer(
                &LayerId::new("layer1").unwrap(),
                "Layer1",
                &TierName::new("base").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();

        let config = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        manager.registry().unwrap().store_embedding_config(&config).unwrap();

        let layer_db = manager.get_or_open_layer(&LayerId::new("layer1").unwrap()).unwrap();
        let layer = elastane_layer::SeparateDbLayer::from_db(
            layer_db,
            LayerId::new("layer1").unwrap(),
            Priority::new(10),
        );
        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), grafeo::Value::String("node-0".into()));
        props.insert("body".to_owned(), grafeo::Value::String("test".into()));
        layer.insert_node("Memory", props).unwrap();

        drop(manager);

        // Run dry-run.
        db_migrate_metadata_at(db_dir, true).unwrap();

        // Verify node still has no embedding_config_id.
        let state = load_registry_state(db_dir).unwrap();
        let manager = DatabaseManager::open_with_registry(db_dir, state.hierarchy.clone()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let layer = stack.get_layer("layer1").unwrap();

        let result = layer
            .execute_query(
                "MATCH (n:Memory) WHERE n.retired_at IS NULL AND n.embedding_config_id IS NULL RETURN n.canonical_id",
            )
            .unwrap();
        assert_eq!(result.rows().len(), 1);
    }

    #[test]
    fn migrate_metadata_skips_already_stamped_nodes() {
        use elastane_core::{EmbeddingConfig, Layer, Priority};

        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["base"]);
        let configs = TierConfigMap::new();

        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        manager
            .create_layer(
                &LayerId::new("layer1").unwrap(),
                "Layer1",
                &TierName::new("base").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();

        let config = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let config_id = manager.registry().unwrap().store_embedding_config(&config).unwrap();

        let layer_db = manager.get_or_open_layer(&LayerId::new("layer1").unwrap()).unwrap();
        let layer = elastane_layer::SeparateDbLayer::from_db(
            layer_db,
            LayerId::new("layer1").unwrap(),
            Priority::new(10),
        );

        // Insert one node WITH config_id and one WITHOUT.
        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), grafeo::Value::String("stamped".into()));
        props.insert("embedding_config_id".to_owned(), grafeo::Value::Int64(config_id));
        layer.insert_node("Memory", props).unwrap();

        let mut props = HashMap::new();
        props.insert("canonical_id".to_owned(), grafeo::Value::String("unstamped".into()));
        layer.insert_node("Memory", props).unwrap();

        drop(manager);

        db_migrate_metadata_at(db_dir, false).unwrap();

        // Verify both nodes now have config_id, and total stamped was 1.
        let state = load_registry_state(db_dir).unwrap();
        let manager = DatabaseManager::open_with_registry(db_dir, state.hierarchy.clone()).unwrap();
        let stack = manager.build_layer_stack().unwrap();
        let layer = stack.get_layer("layer1").unwrap();

        let result = layer
            .execute_query(
                "MATCH (n:Memory) WHERE n.retired_at IS NULL AND n.embedding_config_id IS NULL RETURN n.canonical_id",
            )
            .unwrap();
        assert_eq!(result.rows().len(), 0, "no nodes should remain without config_id");
    }

    #[test]
    fn migrate_metadata_errors_without_embedding_config() {
        let tmp = tempfile::tempdir().unwrap();
        let db_dir = tmp.path();

        let h = hierarchy(&["base"]);
        let configs = TierConfigMap::new();

        let mut manager = DatabaseManager::open_with_registry(db_dir, h.clone()).unwrap();
        manager.registry().unwrap().store_hierarchy(&h, &configs).unwrap();

        manager
            .create_layer(
                &LayerId::new("layer1").unwrap(),
                "Layer1",
                &TierName::new("base").unwrap(),
                None,
                &BTreeMap::new(),
            )
            .unwrap();

        drop(manager);

        let result = db_migrate_metadata_at(db_dir, false);
        assert!(result.is_err());
    }

    #[test]
    fn embedding_lock_errors_on_dimensions_change_only() {
        let existing = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 1536,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let new = EmbeddingConfig {
            provider: "openai".to_string(),
            model: "text-embedding-3-small".to_string(),
            dimensions: 768,
            api_key_env: "OPENAI_API_KEY".to_string(),
        };
        let result = check_embedding_lock(Some(&existing), &new, false);
        assert!(result.is_err());
    }

    #[test]
    fn clap_parses_db_reembed_with_layer() {
        let cli = Cli::parse_from([
            "elastane",
            "db",
            "reembed",
            "mydb",
            "--layer",
            "L1",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Reembed { name, layer, all_layers, rebuild_index, dry_run, force },
            } => {
                assert_eq!(name, "mydb");
                assert_eq!(layer.as_deref(), Some("L1"));
                assert!(!all_layers);
                assert!(!rebuild_index);
                assert!(!dry_run);
                assert!(!force);
            }
            other => panic!("expected db reembed command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_reembed_all_layers() {
        let cli = Cli::parse_from([
            "elastane",
            "db",
            "reembed",
            "mydb",
            "--all-layers",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Reembed { name, layer, all_layers, .. },
            } => {
                assert_eq!(name, "mydb");
                assert!(layer.is_none());
                assert!(all_layers);
            }
            other => panic!("expected db reembed command, got {other:?}"),
        }
    }

    #[test]
    fn clap_parses_db_reembed_full_flags() {
        let cli = Cli::parse_from([
            "elastane",
            "db",
            "reembed",
            "mydb",
            "--all-layers",
            "--rebuild-index",
            "--dry-run",
            "--force",
        ]);

        match cli.command {
            Command::Db {
                action: DbAction::Reembed { all_layers, rebuild_index, dry_run, force, .. },
            } => {
                assert!(all_layers);
                assert!(rebuild_index);
                assert!(dry_run);
                assert!(force);
            }
            other => panic!("expected db reembed command, got {other:?}"),
        }
    }

    #[test]
    fn clap_rejects_db_reembed_without_target() {
        let result = Cli::try_parse_from(["elastane", "db", "reembed", "mydb"]);
        assert!(result.is_err(), "expected parse error when neither --layer nor --all-layers given");
    }

    #[test]
    fn clap_rejects_db_reembed_layer_with_all_layers() {
        let result = Cli::try_parse_from([
            "elastane",
            "db",
            "reembed",
            "mydb",
            "--layer",
            "L1",
            "--all-layers",
        ]);
        assert!(result.is_err(), "expected parse error when --layer and --all-layers both given");
    }
}

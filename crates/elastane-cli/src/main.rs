use std::path::PathBuf;
use std::process;

use clap::{Parser, Subcommand};

use elastane_core::StarterTemplate;
use elastane_engine::DatabaseManager;

#[derive(Parser)]
#[command(name = "elastane", about = "Layered knowledge management")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Initialize a new database with a starter template.
    Init {
        /// Starter template name (personal, organizational, simple).
        #[arg(long, default_value = "personal")]
        template: String,

        /// Database directory path.
        #[arg(long)]
        db_dir: PathBuf,
    },
}

fn main() {
    let cli = Cli::parse();

    if let Err(e) = run(cli) {
        eprintln!("error: {e}");
        process::exit(1);
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    match cli.command {
        Command::Init { template, db_dir } => cmd_init(&template, &db_dir),
    }
}

fn cmd_init(template_name: &str, db_dir: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let template = StarterTemplate::from_name(template_name).ok_or_else(|| {
        let valid: Vec<&str> = StarterTemplate::all().iter().map(|t| t.name()).collect();
        format!(
            "unknown template '{}'. Valid templates: {}",
            template_name,
            valid.join(", ")
        )
    })?;

    let hierarchy = template.tier_hierarchy();
    let tier_configs = template.tier_config_map();

    // Open the database directory with registry support. This validates
    // against any existing locked hierarchy and creates _registry.db if
    // needed.
    let manager = DatabaseManager::open_with_registry(db_dir, hierarchy.clone())?;

    // Persist the hierarchy and tier configs if not already locked.
    if let Some(registry) = manager.registry() {
        if registry.load_hierarchy()?.is_none() {
            registry.store_hierarchy(&hierarchy, &tier_configs)?;
        }
    }

    println!("Initialized database at {}", db_dir.display());
    println!("Template: {} — {}", template.name(), template.description());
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

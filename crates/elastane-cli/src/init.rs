use std::fmt;
use std::fs;
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::instance;
use crate::transport;
use crate::{CliError, CliResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Agent {
    ClaudeCode,
    Cursor,
}

impl Agent {
    fn name(&self) -> &'static str {
        match self {
            Agent::ClaudeCode => "claude-code",
            Agent::Cursor => "cursor",
        }
    }
}

impl fmt::Display for Agent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug)]
pub(crate) struct InitResult {
    pub project_toml: String,
    pub project_toml_path: PathBuf,
    pub mcp_json: String,
    pub agent: Agent,
    pub agent_detected: bool,
    pub db_slug: Option<String>,
    pub db_template: Option<String>,
}

pub(crate) fn detect_agents(home: &Path, project_dir: &Path) -> Vec<Agent> {
    let mut agents = Vec::new();

    let claude_paths = [home.join(".claude.json"), home.join(".claude").join("mcp.json")];
    if claude_paths.iter().any(|p| p.exists()) {
        agents.push(Agent::ClaudeCode);
    }

    let cursor_path = project_dir.join(".cursor").join("mcp.json");
    if cursor_path.exists() {
        agents.push(Agent::Cursor);
    }

    agents
}

fn prompt_value(
    label: &str,
    default: Option<&str>,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> io::Result<String> {
    loop {
        if let Some(d) = default {
            write!(writer, "{label} [{d}]: ")?;
        } else {
            write!(writer, "{label}: ")?;
        }
        writer.flush()?;

        let mut line = String::new();
        reader.read_line(&mut line)?;
        let value = line.trim().to_string();

        if value.is_empty() {
            if let Some(d) = default {
                return Ok(d.to_string());
            }
            writeln!(writer, "  A value is required.")?;
            continue;
        }

        return Ok(value);
    }
}

fn prompt_choice(
    label: &str,
    choices: &[&str],
    default: Option<&str>,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> io::Result<String> {
    for (i, choice) in choices.iter().enumerate() {
        let marker = if default == Some(choice) { " (default)" } else { "" };
        writeln!(writer, "  {}. {}{}", i + 1, choice, marker)?;
    }

    loop {
        if let Some(d) = default {
            write!(writer, "{label} [{d}]: ")?;
        } else {
            write!(writer, "{label}: ")?;
        }
        writer.flush()?;

        let mut line = String::new();
        reader.read_line(&mut line)?;
        let raw = line.trim();

        if raw.is_empty() {
            if let Some(d) = default {
                return Ok(d.to_string());
            }
        }

        if let Ok(idx) = raw.parse::<usize>() {
            if idx >= 1 && idx <= choices.len() {
                return Ok(choices[idx - 1].to_string());
            }
            writeln!(writer, "  Enter a number 1-{}.", choices.len())?;
            continue;
        }

        if choices.contains(&raw) {
            return Ok(raw.to_string());
        }

        writeln!(writer, "  Enter a number 1-{} or a choice name.", choices.len())?;
    }
}

fn toml_quote(value: &str) -> String {
    let escaped = value.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{escaped}\"")
}

pub(crate) fn render_project_toml(slug: &str, instance: &str) -> String {
    let mut sections = Vec::new();

    sections.push(format!("[defaults]\ninstance = {}", toml_quote(instance)));
    sections.push(format!(
        "[project]\n\n[project.selectors]\nproject = {}",
        toml_quote(slug)
    ));

    sections.join("\n\n") + "\n"
}

#[derive(Serialize)]
struct McpServerEntry {
    command: String,
    args: Vec<String>,
}

/// The inner `elastane` entry value (`{command, args}`) shared by the
/// stdout fragment and the merge planner so the two never drift.
fn render_mcp_entry(project_toml_path: &Path) -> serde_json::Value {
    let entry = McpServerEntry {
        command: "elastane".to_string(),
        args: vec![
            "connect".to_string(),
            "--project".to_string(),
            project_toml_path.display().to_string(),
        ],
    };
    serde_json::to_value(entry).expect("MCP entry serialization cannot fail")
}

pub(crate) fn render_mcp_json(project_toml_path: &Path) -> String {
    let mut servers = serde_json::Map::new();
    servers.insert("elastane".to_string(), render_mcp_entry(project_toml_path));

    let fragment = serde_json::json!({ "mcpServers": servers });
    serde_json::to_string_pretty(&fragment).expect("MCP fragment serialization cannot fail")
}

/// Project-local MCP config path for the detected agent. The wizard always
/// writes project-local, never a home-level file: the entry uses a single
/// fixed `elastane` key with the project path inside `args`, so a shared
/// home-level config could hold only one project's entry.
pub(crate) fn mcp_config_path(agent: Agent, project_dir: &Path) -> PathBuf {
    match agent {
        Agent::ClaudeCode => project_dir.join(".mcp.json"),
        Agent::Cursor => project_dir.join(".cursor").join("mcp.json"),
    }
}

/// Outcome of planning a per-key merge of the `elastane` entry into an
/// existing (or absent) MCP config file.
#[derive(Debug)]
enum McpMergePlan {
    /// The existing `elastane` entry already matches; nothing to write.
    Matches,
    /// The entry is absent (or the file is); `String` is the full file
    /// content to write.
    Write(String),
    /// An existing `elastane` entry differs. `overwrite` is the full file
    /// content to write only if the user confirms.
    Conflict {
        existing: serde_json::Value,
        overwrite: String,
    },
}

/// Plan a per-key merge of `new_entry` under the `elastane` key of
/// `mcpServers`, leaving every other key untouched. `existing` is the current
/// file content, or `None` when the file does not exist. Malformed JSON is
/// refused, never repaired: unbounded repair risks destroying hand-written
/// config.
fn plan_mcp_merge(existing: Option<&str>, new_entry: &serde_json::Value) -> CliResult<McpMergePlan> {
    let mut root = match existing {
        None => serde_json::json!({}),
        Some(content) if content.trim().is_empty() => serde_json::json!({}),
        Some(content) => serde_json::from_str(content).map_err(|e| CliError::Init {
            reason: format!("malformed JSON: {e}"),
        })?,
    };

    let root_obj = root.as_object_mut().ok_or_else(|| CliError::Init {
        reason: "malformed JSON: top-level value is not an object".to_string(),
    })?;

    let servers = root_obj.entry("mcpServers").or_insert_with(|| serde_json::json!({}));
    let servers_obj = servers.as_object_mut().ok_or_else(|| CliError::Init {
        reason: "malformed JSON: `mcpServers` is not an object".to_string(),
    })?;

    match servers_obj.get("elastane") {
        Some(existing_entry) if existing_entry == new_entry => Ok(McpMergePlan::Matches),
        Some(existing_entry) => {
            let existing = existing_entry.clone();
            servers_obj.insert("elastane".to_string(), new_entry.clone());
            Ok(McpMergePlan::Conflict {
                existing,
                overwrite: serialize_pretty(&root),
            })
        }
        None => {
            servers_obj.insert("elastane".to_string(), new_entry.clone());
            Ok(McpMergePlan::Write(serialize_pretty(&root)))
        }
    }
}

fn serialize_pretty(value: &serde_json::Value) -> String {
    let mut out = serde_json::to_string_pretty(value).expect("MCP config serialization cannot fail");
    out.push('\n');
    out
}

/// What `write_mcp_config` did, for the caller's status messaging and tests.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum McpWriteOutcome {
    /// Wrote (or merged into) the config file at this path.
    Wrote(PathBuf),
    /// An existing matching entry was already present; no write performed.
    AlreadyMatches,
    /// The user declined the write or kept a differing existing entry.
    Skipped,
}

/// Prompt to auto-install the `elastane` MCP entry into the agent's
/// project-local config, merging per-key and refusing to clobber a differing
/// entry without confirmation. Human-readable status is written to `writer`;
/// the machine-readable fragment is printed by the caller.
pub(crate) fn write_mcp_config(
    agent: Agent,
    project_dir: &Path,
    project_toml_path: &Path,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> CliResult<McpWriteOutcome> {
    let path = mcp_config_path(agent, project_dir);

    if !prompt_yes_no(
        &format!("Write MCP config to {}?", path.display()),
        true,
        reader,
        writer,
    )
    .map_err(|e| CliError::Init { reason: e.to_string() })?
    {
        return Ok(McpWriteOutcome::Skipped);
    }

    let existing = match fs::read_to_string(&path) {
        Ok(content) => Some(content),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => {
            return Err(CliError::Init {
                reason: format!("failed to read {}: {e}", path.display()),
            });
        }
    };

    let new_entry = render_mcp_entry(project_toml_path);
    let plan = plan_mcp_merge(existing.as_deref(), &new_entry).map_err(|e| match e {
        CliError::Init { reason } => CliError::Init {
            reason: format!("{}: {reason}", path.display()),
        },
        other => other,
    })?;

    match plan {
        McpMergePlan::Matches => {
            writeln!(
                writer,
                "MCP config already has matching elastane entry at {}",
                path.display()
            )
            .map_err(|e| CliError::Init { reason: e.to_string() })?;
            Ok(McpWriteOutcome::AlreadyMatches)
        }
        McpMergePlan::Write(content) => {
            persist_mcp_config(&path, &content)?;
            writeln!(writer, "Wrote MCP config to {}", path.display())
                .map_err(|e| CliError::Init { reason: e.to_string() })?;
            Ok(McpWriteOutcome::Wrote(path))
        }
        McpMergePlan::Conflict { existing, overwrite } => {
            writeln!(writer, "{} already has a different elastane entry:", path.display())
                .map_err(|e| CliError::Init { reason: e.to_string() })?;
            writeln!(
                writer,
                "  existing: {}",
                serde_json::to_string(&existing).unwrap_or_default()
            )
            .map_err(|e| CliError::Init { reason: e.to_string() })?;
            writeln!(
                writer,
                "  new:      {}",
                serde_json::to_string(&new_entry).unwrap_or_default()
            )
            .map_err(|e| CliError::Init { reason: e.to_string() })?;

            if prompt_yes_no("Overwrite?", false, reader, writer)
                .map_err(|e| CliError::Init { reason: e.to_string() })?
            {
                persist_mcp_config(&path, &overwrite)?;
                writeln!(writer, "Wrote MCP config to {}", path.display())
                    .map_err(|e| CliError::Init { reason: e.to_string() })?;
                Ok(McpWriteOutcome::Wrote(path))
            } else {
                writeln!(writer, "Keeping existing entry.").map_err(|e| CliError::Init { reason: e.to_string() })?;
                Ok(McpWriteOutcome::Skipped)
            }
        }
    }
}

fn persist_mcp_config(path: &Path, content: &str) -> CliResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| CliError::Init {
            reason: format!("failed to create {}: {e}", parent.display()),
        })?;
    }
    fs::write(path, content).map_err(|e| CliError::Init {
        reason: format!("failed to write {}: {e}", path.display()),
    })
}

/// Prompt a `[Y/n]` / `[y/N]` question, returning the boolean answer. Empty
/// input takes `default_yes`. Mirrors the inline idiom used for the
/// `.elastane.toml` overwrite confirmation.
fn prompt_yes_no(
    label: &str,
    default_yes: bool,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> io::Result<bool> {
    let hint = if default_yes { "[Y/n]" } else { "[y/N]" };
    write!(writer, "{label} {hint}: ")?;
    writer.flush()?;

    let mut line = String::new();
    reader.read_line(&mut line)?;
    let answer = line.trim().to_lowercase();

    if answer.is_empty() {
        return Ok(default_yes);
    }
    Ok(answer == "y" || answer == "yes")
}

pub(crate) fn run_init(
    project_dir: &Path,
    agent_override: Option<&str>,
    reader: &mut impl BufRead,
    writer: &mut impl Write,
) -> CliResult<InitResult> {
    let project_toml_path = project_dir.join(".elastane.toml");

    if project_toml_path.exists() {
        write!(
            writer,
            "{} already exists. Overwrite? [y/N]: ",
            project_toml_path.display()
        )
        .map_err(|e| CliError::Init { reason: e.to_string() })?;
        writer.flush().map_err(|e| CliError::Init { reason: e.to_string() })?;

        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|e| CliError::Init { reason: e.to_string() })?;
        let answer = line.trim().to_lowercase();
        if answer != "y" && answer != "yes" {
            return Err(CliError::InitAborted);
        }
    }

    writeln!(writer, "\nInitializing elastane for this project.\n")
        .map_err(|e| CliError::Init { reason: e.to_string() })?;

    let default_slug = project_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("default")
        .to_string();

    let slug = prompt_value("Project slug", Some(&default_slug), reader, writer)
        .map_err(|e| CliError::Init { reason: e.to_string() })?;

    let default_instance = format!("local://{slug}");
    let instance = prompt_value("Instance", Some(&default_instance), reader, writer)
        .map_err(|e| CliError::Init { reason: e.to_string() })?;

    let db_slug = instance.strip_prefix("local://").map(|s| s.to_string());

    let db_template = if db_slug.is_some() {
        let templates = elastane_core::StarterTemplate::all();
        let names: Vec<&str> = templates.iter().map(|t| t.name()).collect();
        writeln!(writer, "\nStarter template (tier topology for the new database):")
            .map_err(|e| CliError::Init { reason: e.to_string() })?;
        for template in templates {
            writeln!(writer, "  - {}: {}", template.name(), template.description())
                .map_err(|e| CliError::Init { reason: e.to_string() })?;
        }
        let chosen = prompt_choice("Template", &names, Some("personal"), reader, writer)
            .map_err(|e| CliError::Init { reason: e.to_string() })?;
        Some(chosen)
    } else {
        None
    };

    let home = home_dir();
    let detected = detect_agents(&home, project_dir);
    let mut agent_detected = true;
    let agent = if let Some(override_name) = agent_override {
        match override_name {
            "claude-code" => Agent::ClaudeCode,
            "cursor" => Agent::Cursor,
            other => {
                return Err(CliError::Init {
                    reason: format!("unknown agent `{other}`. Valid: claude-code, cursor"),
                });
            }
        }
    } else if detected.is_empty() {
        writeln!(writer, "No coding agent detected. Defaulting to claude-code.")
            .map_err(|e| CliError::Init { reason: e.to_string() })?;
        agent_detected = false;
        Agent::ClaudeCode
    } else if detected.len() == 1 {
        detected[0]
    } else {
        let names: Vec<&str> = detected.iter().map(|a| a.name()).collect();
        let chosen = prompt_choice(
            "Multiple agents detected, pick one",
            &names,
            Some(names[0]),
            reader,
            writer,
        )
        .map_err(|e| CliError::Init { reason: e.to_string() })?;
        match chosen.as_str() {
            "claude-code" => Agent::ClaudeCode,
            "cursor" => Agent::Cursor,
            _ => Agent::ClaudeCode,
        }
    };

    let project_toml = render_project_toml(&slug, &instance);
    let mcp_json = render_mcp_json(&project_toml_path);

    Ok(InitResult {
        project_toml,
        project_toml_path,
        mcp_json,
        agent,
        agent_detected,
        db_slug,
        db_template,
    })
}

pub(crate) fn write_init_result(result: &InitResult) -> CliResult<()> {
    fs::write(&result.project_toml_path, &result.project_toml).map_err(|e| CliError::Init {
        reason: format!("failed to write {}: {}", result.project_toml_path.display(), e),
    })?;
    Ok(())
}

pub(crate) fn ensure_local_database(slug: &str, template_name: &str) -> CliResult<bool> {
    let db_dir = instance::resolve_local_db_dir(slug);

    if elastane_engine::registry_present(&db_dir) {
        return Ok(false);
    }

    let template = elastane_core::StarterTemplate::from_name(template_name).ok_or_else(|| CliError::Init {
        reason: format!("unknown starter template `{template_name}`"),
    })?;
    let hierarchy = template.tier_hierarchy();
    let tier_configs = template.tier_config_map();

    fs::create_dir_all(&db_dir).map_err(|e| CliError::Init {
        reason: format!("failed to create database directory `{}`: {e}", db_dir.display()),
    })?;

    let manager = transport::open_with_registry(&db_dir, hierarchy.clone())?;
    if let Some(registry) = manager.registry() {
        if registry.load_hierarchy()?.is_none() {
            registry.store_hierarchy(&hierarchy, &tier_configs)?;
        }
    }

    Ok(true)
}

fn home_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn detect_agents_finds_claude_code() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(home.join(".claude").join("mcp.json"), "{}").unwrap();

        let project = tmp.path().join("project");
        fs::create_dir_all(&project).unwrap();

        let agents = detect_agents(&home, &project);
        assert_eq!(agents, vec![Agent::ClaudeCode]);
    }

    #[test]
    fn detect_agents_finds_cursor() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();

        let project = tmp.path().join("project");
        fs::create_dir_all(project.join(".cursor")).unwrap();
        fs::write(project.join(".cursor").join("mcp.json"), "{}").unwrap();

        let agents = detect_agents(&home, &project);
        assert_eq!(agents, vec![Agent::Cursor]);
    }

    #[test]
    fn detect_agents_finds_both() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        fs::create_dir_all(&home).unwrap();
        fs::write(home.join(".claude.json"), "{}").unwrap();

        let project = tmp.path().join("project");
        fs::create_dir_all(project.join(".cursor")).unwrap();
        fs::write(project.join(".cursor").join("mcp.json"), "{}").unwrap();

        let agents = detect_agents(&home, &project);
        assert_eq!(agents, vec![Agent::ClaudeCode, Agent::Cursor]);
    }

    #[test]
    fn detect_agents_finds_none() {
        let tmp = tempfile::tempdir().unwrap();
        let agents = detect_agents(tmp.path(), tmp.path());
        assert!(agents.is_empty());
    }

    #[test]
    fn render_project_toml_produces_valid_toml() {
        let toml = render_project_toml("my-project", "local://my-project");
        assert!(toml.contains("[defaults]"));
        assert!(toml.contains("instance = \"local://my-project\""));
        assert!(toml.contains("[project.selectors]"));
        assert!(toml.contains("project = \"my-project\""));

        // Verify it parses as valid TOML
        let parsed: toml::Value = toml::from_str(&toml).unwrap();
        assert_eq!(parsed["defaults"]["instance"].as_str().unwrap(), "local://my-project");
    }

    #[test]
    fn render_project_toml_is_loadable_by_project_config() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".elastane.toml");
        let toml = render_project_toml("test-proj", "local://test-proj");
        fs::write(&path, &toml).unwrap();

        let instance = crate::project_config::load_project_defaults(&path).unwrap();
        assert_eq!(instance, Some("local://test-proj".to_string()));
    }

    #[test]
    fn render_mcp_json_has_expected_structure() {
        let json = render_mcp_json(Path::new("/path/to/.elastane.toml"));
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();

        let server = &parsed["mcpServers"]["elastane"];
        assert_eq!(server["command"].as_str().unwrap(), "elastane");

        let args: Vec<&str> = server["args"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(args, vec!["connect", "--project", "/path/to/.elastane.toml"]);
    }

    #[test]
    fn run_init_with_defaults() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("my-cool-project");
        fs::create_dir_all(&project_dir).unwrap();

        // Simulate user pressing Enter for each prompt (slug, instance, template)
        let input = "\n\n\n";
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();

        let result = run_init(&project_dir, None, &mut reader, &mut writer).unwrap();

        assert!(result.project_toml.contains("local://my-cool-project"));
        assert!(result.project_toml.contains("project = \"my-cool-project\""));
        assert_eq!(result.db_slug, Some("my-cool-project".to_string()));
        assert_eq!(result.db_template, Some("personal".to_string()));
        assert_eq!(result.agent, Agent::ClaudeCode);
    }

    #[test]
    fn run_init_selects_non_default_template() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("proj");
        fs::create_dir_all(&project_dir).unwrap();

        // slug (default), instance (default local), template = simple
        let input = "\n\nsimple\n";
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();

        let result = run_init(&project_dir, None, &mut reader, &mut writer).unwrap();
        assert_eq!(result.db_template, Some("simple".to_string()));
    }

    #[test]
    fn run_init_with_custom_values() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("project");
        fs::create_dir_all(&project_dir).unwrap();

        let input = "custom-slug\nhttps://elastane.example.com\n";
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();

        let result = run_init(&project_dir, None, &mut reader, &mut writer).unwrap();

        assert!(result.project_toml.contains("https://elastane.example.com"));
        assert!(result.project_toml.contains("project = \"custom-slug\""));
        assert_eq!(result.db_slug, None);
        // Non-local instance creates no database, so no template prompt.
        assert_eq!(result.db_template, None);
    }

    #[test]
    fn run_init_aborts_on_existing_config() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join(".elastane.toml"), "existing").unwrap();

        let input = "n\n";
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();

        let err = run_init(tmp.path(), None, &mut reader, &mut writer).unwrap_err();
        assert!(matches!(err, CliError::InitAborted));
    }

    #[test]
    fn run_init_with_agent_override() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("proj");
        fs::create_dir_all(&project_dir).unwrap();

        let input = "\n\n\n";
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();

        let result = run_init(&project_dir, Some("cursor"), &mut reader, &mut writer).unwrap();
        assert_eq!(result.agent, Agent::Cursor);
        // An explicit `--agent` override is a confident write target.
        assert!(result.agent_detected);
    }

    #[test]
    fn run_init_rejects_invalid_agent() {
        let tmp = tempfile::tempdir().unwrap();
        let project_dir = tmp.path().join("proj");
        fs::create_dir_all(&project_dir).unwrap();

        let input = "\n\n\n";
        let mut reader = Cursor::new(input.as_bytes());
        let mut writer = Vec::new();

        let err = run_init(&project_dir, Some("vscode"), &mut reader, &mut writer).unwrap_err();
        assert!(err.to_string().contains("unknown agent"));
    }

    #[test]
    fn write_init_result_creates_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(".elastane.toml");

        let result = InitResult {
            project_toml: render_project_toml("test", "local://test"),
            project_toml_path: path.clone(),
            mcp_json: render_mcp_json(&path),
            agent: Agent::ClaudeCode,
            agent_detected: true,
            db_slug: Some("test".to_string()),
            db_template: Some("personal".to_string()),
        };

        write_init_result(&result).unwrap();
        assert!(path.exists());

        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains("local://test"));
    }

    #[test]
    fn toml_quote_handles_special_characters() {
        assert_eq!(toml_quote("simple"), "\"simple\"");
        assert_eq!(toml_quote("has \"quotes\""), "\"has \\\"quotes\\\"\"");
        assert_eq!(toml_quote("has\\backslash"), "\"has\\\\backslash\"");
    }

    #[test]
    fn mcp_config_path_is_project_local_per_agent() {
        let dir = Path::new("/proj");
        assert_eq!(mcp_config_path(Agent::ClaudeCode, dir), dir.join(".mcp.json"));
        assert_eq!(
            mcp_config_path(Agent::Cursor, dir),
            dir.join(".cursor").join("mcp.json")
        );
    }

    #[test]
    fn plan_mcp_merge_writes_when_absent() {
        let entry = render_mcp_entry(Path::new("/proj/.elastane.toml"));
        let plan = plan_mcp_merge(None, &entry).unwrap();
        match plan {
            McpMergePlan::Write(content) => {
                let parsed: serde_json::Value = serde_json::from_str(&content).unwrap();
                assert_eq!(parsed["mcpServers"]["elastane"], entry);
            }
            _ => panic!("expected Write"),
        }
    }

    #[test]
    fn plan_mcp_merge_skips_matching_entry() {
        let path = Path::new("/proj/.elastane.toml");
        let entry = render_mcp_entry(path);
        let existing = render_mcp_json(path);
        let plan = plan_mcp_merge(Some(&existing), &entry).unwrap();
        assert!(matches!(plan, McpMergePlan::Matches));
    }

    #[test]
    fn plan_mcp_merge_preserves_other_keys_and_flags_conflict() {
        let entry = render_mcp_entry(Path::new("/proj/.elastane.toml"));
        let existing = r#"{
            "mcpServers": {
                "other": {"command": "other-tool", "args": []},
                "elastane": {"command": "elastane", "args": ["connect", "--project", "/old/.elastane.toml"]}
            }
        }"#;
        let plan = plan_mcp_merge(Some(existing), &entry).unwrap();
        match plan {
            McpMergePlan::Conflict { existing: _, overwrite } => {
                let parsed: serde_json::Value = serde_json::from_str(&overwrite).unwrap();
                // The elastane entry is updated.
                assert_eq!(parsed["mcpServers"]["elastane"], entry);
                // The unrelated entry is left untouched.
                assert_eq!(parsed["mcpServers"]["other"]["command"], "other-tool");
            }
            _ => panic!("expected Conflict"),
        }
    }

    #[test]
    fn plan_mcp_merge_refuses_malformed_json() {
        let entry = render_mcp_entry(Path::new("/proj/.elastane.toml"));
        let err = plan_mcp_merge(Some("{not valid json"), &entry).unwrap_err();
        assert!(err.to_string().contains("malformed JSON"));
    }

    #[test]
    fn write_mcp_config_skips_when_declined() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join(".elastane.toml");

        let mut reader = Cursor::new(b"n\n".to_vec());
        let mut writer = Vec::new();

        let outcome = write_mcp_config(Agent::ClaudeCode, tmp.path(), &toml_path, &mut reader, &mut writer).unwrap();
        assert_eq!(outcome, McpWriteOutcome::Skipped);
        assert!(!mcp_config_path(Agent::ClaudeCode, tmp.path()).exists());
    }

    #[test]
    fn write_mcp_config_writes_to_missing_parent_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join(".elastane.toml");

        // Cursor writes to `.cursor/mcp.json`; the `.cursor` dir does not exist.
        let mut reader = Cursor::new(b"\n".to_vec());
        let mut writer = Vec::new();

        let outcome = write_mcp_config(Agent::Cursor, tmp.path(), &toml_path, &mut reader, &mut writer).unwrap();

        let path = mcp_config_path(Agent::Cursor, tmp.path());
        assert_eq!(outcome, McpWriteOutcome::Wrote(path.clone()));
        assert!(path.exists());

        let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["elastane"], render_mcp_entry(&toml_path));
    }

    #[test]
    fn write_mcp_config_skips_matching_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join(".elastane.toml");
        let path = mcp_config_path(Agent::ClaudeCode, tmp.path());

        let seed = render_mcp_json(&toml_path);
        fs::write(&path, &seed).unwrap();

        let mut reader = Cursor::new(b"\n".to_vec());
        let mut writer = Vec::new();

        let outcome = write_mcp_config(Agent::ClaudeCode, tmp.path(), &toml_path, &mut reader, &mut writer).unwrap();
        assert_eq!(outcome, McpWriteOutcome::AlreadyMatches);
        // Matching entry: file is left untouched.
        assert_eq!(fs::read_to_string(&path).unwrap(), seed);
    }

    #[test]
    fn write_mcp_config_overwrites_differing_entry_on_confirm() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join(".elastane.toml");
        let path = mcp_config_path(Agent::ClaudeCode, tmp.path());

        let seed = r#"{
            "mcpServers": {
                "other": {"command": "other-tool", "args": []},
                "elastane": {"command": "elastane", "args": ["connect", "--project", "/old/.elastane.toml"]}
            }
        }"#;
        fs::write(&path, seed).unwrap();

        // Proceed with the write, then confirm the overwrite.
        let mut reader = Cursor::new(b"y\ny\n".to_vec());
        let mut writer = Vec::new();

        let outcome = write_mcp_config(Agent::ClaudeCode, tmp.path(), &toml_path, &mut reader, &mut writer).unwrap();
        assert_eq!(outcome, McpWriteOutcome::Wrote(path.clone()));

        let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["mcpServers"]["elastane"], render_mcp_entry(&toml_path));
        // The unrelated entry is preserved.
        assert_eq!(written["mcpServers"]["other"]["command"], "other-tool");
    }

    #[test]
    fn write_mcp_config_keeps_differing_entry_when_declined() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join(".elastane.toml");
        let path = mcp_config_path(Agent::ClaudeCode, tmp.path());

        let seed = r#"{
            "mcpServers": {
                "elastane": {"command": "elastane", "args": ["connect", "--project", "/old/.elastane.toml"]}
            }
        }"#;
        fs::write(&path, seed).unwrap();

        // Proceed with the write, then decline the overwrite.
        let mut reader = Cursor::new(b"y\nn\n".to_vec());
        let mut writer = Vec::new();

        let outcome = write_mcp_config(Agent::ClaudeCode, tmp.path(), &toml_path, &mut reader, &mut writer).unwrap();
        assert_eq!(outcome, McpWriteOutcome::Skipped);
        // Declined: the original entry stays on disk.
        assert_eq!(fs::read_to_string(&path).unwrap(), seed);
    }

    #[test]
    fn write_mcp_config_refuses_malformed_json() {
        let tmp = tempfile::tempdir().unwrap();
        let toml_path = tmp.path().join(".elastane.toml");
        let path = mcp_config_path(Agent::ClaudeCode, tmp.path());

        let seed = "{not valid json";
        fs::write(&path, seed).unwrap();

        let mut reader = Cursor::new(b"\n".to_vec());
        let mut writer = Vec::new();

        let err = write_mcp_config(Agent::ClaudeCode, tmp.path(), &toml_path, &mut reader, &mut writer).unwrap_err();
        assert!(err.to_string().contains("malformed JSON"));
        // Refused without repair: the file is left exactly as it was.
        assert_eq!(fs::read_to_string(&path).unwrap(), seed);
    }
}

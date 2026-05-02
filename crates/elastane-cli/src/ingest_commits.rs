use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use regex::RegexSet;
use serde::{Deserialize, Serialize};

use elastane_core::LayerId;
use elastane_engine::DatabaseManager;
use elastane_timeline::Timeline;

use crate::instance;
use crate::project_config;
use crate::{CliError, CliResult};

// ---------------------------------------------------------------------------
// Field / record separators — must match the Python implementation.
// ---------------------------------------------------------------------------

const FIELD_SEP: char = '\x00';
const RECORD_SEP: char = '\x01';

// ---------------------------------------------------------------------------
// Skip patterns and ignore globs — match Python defaults exactly.
// ---------------------------------------------------------------------------

const SKIP_PATTERNS: &[&str] = &[
    r"(?i)^fix typo",
    r"(?i)^wip\b",
    r"(?i)^formatting\b",
    r"(?i)^lint\b",
];

const IGNORE_GLOBS: &[&str] = &["*.lock", ".gitignore"];

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Mode of ingestion.
#[derive(Debug, Clone, Copy)]
pub(crate) enum IngestMode {
    Bulk,
    CatchUp,
}

// ---------------------------------------------------------------------------
// Internal types
// ---------------------------------------------------------------------------

/// A parsed git commit.
#[derive(Debug, Clone)]
struct Commit {
    sha: String,
    author: String,
    date: String,
    subject: String,
    body: String,
    parents: Vec<String>,
    diffstat: String,
}

/// Persisted catch-up state.
#[derive(Debug, Serialize, Deserialize)]
struct CommitState {
    last_commit_sha: String,
}

// ---------------------------------------------------------------------------
// Git interaction
// ---------------------------------------------------------------------------

/// Run a git command in the given repo and return stdout.
fn run_git(repo_path: &Path, args: &[&str]) -> CliResult<String> {
    let output = std::process::Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .output()
        .map_err(|e| CliError::GitCommand {
            reason: format!("failed to run git: {e}"),
        })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CliError::GitCommand {
            reason: format!(
                "git {} failed (exit {}): {}",
                args.join(" "),
                output.status.code().unwrap_or(-1),
                stderr.trim()
            ),
        });
    }

    String::from_utf8(output.stdout).map_err(|e| CliError::GitCommand {
        reason: format!("non-UTF-8 git output: {e}"),
    })
}

/// Check whether a SHA exists in the repository.
fn sha_exists(repo_path: &Path, sha: &str) -> bool {
    run_git(repo_path, &["cat-file", "-t", sha]).is_ok()
}

/// Fetch diffstat for a single commit.
fn get_diffstat(repo_path: &Path, commit: &Commit) -> CliResult<String> {
    if commit.parents.is_empty() {
        // Root commit: use diff-tree --root to avoid requiring the empty tree object.
        run_git(repo_path, &["diff-tree", "--stat", "--root", &commit.sha])
    } else {
        let range = format!("{}^..{}", commit.sha, commit.sha);
        run_git(repo_path, &["diff", "--stat", &range])
    }
}

/// Parse git log output into Commit structs, fetching diffstat for each.
fn read_commits(repo_path: &Path, revision_range: Option<&str>) -> CliResult<Vec<Commit>> {
    // Use git's %x00 / %x01 hex escapes to embed NUL and SOH bytes in the
    // format string, since std::process::Command rejects literal NUL in args.
    let format_flag = format!(
        "--format={}",
        ["%H", "%an", "%aI", "%P", "%s", "%b"].join("%x00") + "%x01"
    );
    let mut log_args = vec!["log", "--reverse"];
    log_args.push(&format_flag);
    if let Some(range) = revision_range {
        log_args.push(range);
    }

    let raw = run_git(repo_path, &log_args)?;
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }

    let mut commits = Vec::new();
    for record in raw.split(RECORD_SEP) {
        let record = record.trim();
        if record.is_empty() {
            continue;
        }

        let fields: Vec<&str> = record.splitn(6, FIELD_SEP).collect();
        if fields.len() < 6 {
            eprintln!(
                "warning: skipping malformed commit record: {:?}",
                &record[..record.len().min(80)]
            );
            continue;
        }

        let parents_str = fields[3].trim();
        let parents: Vec<String> = if parents_str.is_empty() {
            Vec::new()
        } else {
            parents_str.split(' ').map(String::from).collect()
        };

        let mut commit = Commit {
            sha: fields[0].to_string(),
            author: fields[1].to_string(),
            date: fields[2].to_string(),
            subject: fields[4].to_string(),
            body: fields[5].trim().to_string(),
            parents,
            diffstat: String::new(),
        };

        commit.diffstat = get_diffstat(repo_path, &commit)?;
        commits.push(commit);
    }

    Ok(commits)
}

// ---------------------------------------------------------------------------
// Filtering
// ---------------------------------------------------------------------------

/// Extract file paths from git diff --stat output.
fn parse_diffstat_files(diffstat: &str) -> Vec<String> {
    diffstat
        .lines()
        .filter_map(|line| {
            let (path_part, _) = line.split_once('|')?;
            let path = path_part.trim();
            if path.is_empty() {
                None
            } else {
                Some(path.to_string())
            }
        })
        .collect()
}

/// Check whether a filename matches any of the ignore globs.
fn matches_ignore_glob(filename: &str, path: &str) -> bool {
    for glob_pat in IGNORE_GLOBS {
        if glob::Pattern::new(glob_pat)
            .map(|p| p.matches(filename) || p.matches(path))
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

/// Check whether a commit is trivial and should be skipped.
fn is_trivial(commit: &Commit, skip_set: &RegexSet) -> bool {
    // Merge commit.
    if commit.parents.len() > 1 {
        return true;
    }

    // Subject matches a skip pattern.
    if skip_set.is_match(&commit.subject) {
        return true;
    }

    // All changed files match ignore globs.
    let changed_files = parse_diffstat_files(&commit.diffstat);
    if !changed_files.is_empty() {
        let all_ignored = changed_files.iter().all(|f| {
            let basename = Path::new(f).file_name().unwrap_or_default().to_string_lossy();
            matches_ignore_glob(&basename, f)
        });
        if all_ignored {
            return true;
        }
    }

    false
}

/// Filter out trivial commits. Returns (kept, skipped_count).
fn filter_commits(commits: Vec<Commit>, no_filter: bool) -> (Vec<Commit>, usize) {
    if no_filter {
        return (commits, 0);
    }

    let skip_set = RegexSet::new(SKIP_PATTERNS).expect("hard-coded patterns are valid");
    let total = commits.len();
    let kept: Vec<Commit> = commits
        .into_iter()
        .filter(|c| !is_trivial(c, &skip_set))
        .collect();
    let skipped = total - kept.len();
    (kept, skipped)
}

// ---------------------------------------------------------------------------
// Enriched text formatting
// ---------------------------------------------------------------------------

/// Format a commit as enriched text for memory ingestion.
fn format_enriched_text(commit: &Commit, repo_name: &str) -> String {
    let mut lines = vec![
        format!("[Commit: {}]", &commit.sha[..7]),
        format!("[Author: {}]", commit.author),
        format!("[Date: {}]", commit.date),
        format!("[Repository: {repo_name}]"),
        String::new(),
        format!("Subject: {}", commit.subject),
    ];

    if !commit.body.is_empty() {
        lines.push(String::new());
        lines.push("Body:".to_string());
        lines.push(commit.body.clone());
    }

    let diffstat_trimmed = commit.diffstat.trim();
    if !diffstat_trimmed.is_empty() {
        lines.push(String::new());
        lines.push("Files changed:".to_string());
        lines.push(diffstat_trimmed.to_string());
    }

    lines.join("\n") + "\n"
}

// ---------------------------------------------------------------------------
// Commit state management
// ---------------------------------------------------------------------------

/// Path to the commit state file for a repo within a database dir.
fn commit_state_path(db_dir: &Path, repo_name: &str) -> PathBuf {
    db_dir.join(format!(".commit-state-{repo_name}.json"))
}

/// Load the last ingested SHA from disk.
fn load_commit_state(path: &Path) -> Option<String> {
    let data = std::fs::read_to_string(path).ok()?;
    let state: CommitState = serde_json::from_str(&data).ok()?;
    Some(state.last_commit_sha)
}

/// Atomically save the last ingested SHA to disk.
fn save_commit_state(path: &Path, sha: &str) -> CliResult<()> {
    let state = CommitState {
        last_commit_sha: sha.to_string(),
    };
    let json = serde_json::to_string(&state).map_err(|e| CliError::IngestCommits {
        reason: format!("failed to serialize commit state: {e}"),
    })?;

    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &json).map_err(|e| CliError::IngestCommits {
        reason: format!("failed to write commit state: {e}"),
    })?;
    std::fs::rename(&tmp, path).map_err(|e| CliError::IngestCommits {
        reason: format!("failed to rename commit state: {e}"),
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Database resolution
// ---------------------------------------------------------------------------

/// Derive a repository name from the repo path.
fn repo_name(repo_path: &Path) -> String {
    repo_path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string()
}

/// Resolve the database directory from .elastane.toml in the repo.
fn resolve_db_dir(repo_path: &Path) -> CliResult<PathBuf> {
    let config_path = repo_path.join(".elastane.toml");

    let instance_uri = if config_path.exists() {
        project_config::load_project_defaults(&config_path)?
            .unwrap_or_else(|| "local://default".to_string())
    } else {
        "local://default".to_string()
    };

    if let Some(slug) = instance_uri.strip_prefix("local://") {
        if slug.is_empty() {
            return Err(CliError::IngestCommits {
                reason: format!("empty database slug in instance URI `{instance_uri}`"),
            });
        }
        Ok(instance::resolve_local_db_dir(slug))
    } else {
        Err(CliError::IngestCommits {
            reason: format!(
                "ingest-commits requires a local instance, got `{instance_uri}`"
            ),
        })
    }
}

/// Resolve the target layer ID (least-authoritative layer).
fn resolve_target_layer(manager: &DatabaseManager) -> CliResult<LayerId> {
    let hierarchy = manager.hierarchy().ok_or_else(|| CliError::IngestCommits {
        reason: "no hierarchy loaded".to_string(),
    })?;
    let registry = manager.registry().ok_or_else(|| CliError::IngestCommits {
        reason: "no registry loaded".to_string(),
    })?;
    let layers = registry.list_layers().map_err(|e| CliError::IngestCommits {
        reason: format!("failed to list layers: {e}"),
    })?;

    layers
        .into_iter()
        .filter_map(|reg| {
            hierarchy
                .priority_of(&reg.tier)
                .map(|p| (reg.layer_id, p))
        })
        .max_by_key(|(_, p)| p.value())
        .map(|(id, _)| id)
        .ok_or_else(|| CliError::IngestCommits {
            reason: "no writable layer available".to_string(),
        })
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

/// Entry point: run the ingest-commits pipeline.
pub(crate) fn run(
    repo_path: &Path,
    mode: IngestMode,
    no_filter: bool,
    dry_run: bool,
) -> CliResult<()> {
    let repo_path = repo_path.canonicalize().map_err(|e| CliError::IngestCommits {
        reason: format!("invalid repo path `{}`: {e}", repo_path.display()),
    })?;
    let repo_name = repo_name(&repo_path);
    let db_dir = resolve_db_dir(&repo_path)?;

    // Determine revision range for catch-up mode.
    let revision_range = match mode {
        IngestMode::Bulk => None,
        IngestMode::CatchUp => {
            let state_path = commit_state_path(&db_dir, &repo_name);
            match load_commit_state(&state_path) {
                Some(sha) if sha_exists(&repo_path, &sha) => Some(format!("{sha}..HEAD")),
                Some(sha) => {
                    eprintln!(
                        "warning: stored SHA {} not found (rebase?); falling back to bulk",
                        &sha[..sha.len().min(7)]
                    );
                    None
                }
                None => None,
            }
        }
    };

    // Read commits.
    let all_commits = read_commits(&repo_path, revision_range.as_deref())?;
    if all_commits.is_empty() {
        println!("No commits to ingest.");
        return Ok(());
    }

    let latest_sha = all_commits.last().unwrap().sha.clone();

    // Filter.
    let (filtered, skipped) = filter_commits(all_commits, no_filter);
    let total = filtered.len();

    if dry_run {
        for (idx, commit) in filtered.iter().enumerate() {
            println!("[{}/{}] {} {}", idx + 1, total, &commit.sha[..7], commit.subject);
        }
        println!("\nDry run: {total} commits would be ingested, {skipped} skipped");
        return Ok(());
    }

    // Open database.
    let reg_state = crate::load_registry_state(&db_dir)?;
    let mut manager = DatabaseManager::open_with_registry(&db_dir, reg_state.hierarchy)?;
    let layer_id = resolve_target_layer(&manager)?;

    let timeline_db = manager.open_timeline().map_err(|e| CliError::IngestCommits {
        reason: format!("failed to open timeline: {e}"),
    })?;
    let timeline =
        Timeline::from_db(timeline_db).map_err(|e| CliError::IngestCommits {
            reason: format!("failed to load timeline: {e}"),
        })?;
    let mut stack = manager.build_layer_stack().map_err(|e| CliError::IngestCommits {
        reason: format!("failed to build layer stack: {e}"),
    })?;
    stack.set_timeline(Arc::new(timeline));

    let embedding_config_id = manager
        .registry()
        .and_then(|r| r.current_embedding_config_id().ok().flatten());

    let mut processed = 0usize;
    let mut errors: Vec<String> = Vec::new();

    for (idx, commit) in filtered.iter().enumerate() {
        let enriched = format_enriched_text(commit, &repo_name);
        let canonical_id = uuid::Uuid::new_v4().to_string();

        let mut properties: HashMap<String, grafeo::Value> = HashMap::new();
        properties.insert(
            "canonical_id".to_owned(),
            grafeo::Value::String(canonical_id.into()),
        );
        properties.insert(
            "body".to_owned(),
            grafeo::Value::String(enriched.into()),
        );
        properties.insert(
            "memory_type".to_owned(),
            grafeo::Value::String("episodic".into()),
        );
        properties.insert(
            "commit_sha".to_owned(),
            grafeo::Value::String(commit.sha.clone().into()),
        );
        properties.insert(
            "commit_author".to_owned(),
            grafeo::Value::String(commit.author.clone().into()),
        );
        properties.insert(
            "commit_date".to_owned(),
            grafeo::Value::String(commit.date.clone().into()),
        );
        properties.insert(
            "repository".to_owned(),
            grafeo::Value::String(repo_name.clone().into()),
        );
        if let Some(config_id) = embedding_config_id {
            properties.insert("embedding_config_id".to_owned(), grafeo::Value::Int64(config_id));
        }

        match stack.insert_node(layer_id.as_str(), "Memory", properties, "ingest-commits") {
            Ok(_) => processed += 1,
            Err(e) => errors.push(format!("{}: {e}", &commit.sha[..7])),
        }

        println!(
            "[{}/{}] {} {}",
            idx + 1,
            total,
            &commit.sha[..7],
            commit.subject
        );
    }

    // Save commit state (both bulk and catch-up).
    let state_path = commit_state_path(&db_dir, &repo_name);
    save_commit_state(&state_path, &latest_sha)?;

    println!("\nDone: {processed} commits ingested, {skipped} skipped");
    if !errors.is_empty() {
        eprintln!("{} error(s):", errors.len());
        for err in &errors {
            eprintln!("  {err}");
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ── parse_diffstat_files ──────────────────────────────────────────

    #[test]
    fn parse_diffstat_files_single() {
        let stat = " src/foo.py | 42 +++\n";
        assert_eq!(parse_diffstat_files(stat), vec!["src/foo.py"]);
    }

    #[test]
    fn parse_diffstat_files_multiple() {
        let stat = " src/a.rs | 10 ++\n src/b.rs | 5 -\n 2 files changed, 10 insertions(+)\n";
        assert_eq!(parse_diffstat_files(stat), vec!["src/a.rs", "src/b.rs"]);
    }

    #[test]
    fn parse_diffstat_files_empty() {
        assert!(parse_diffstat_files("").is_empty());
    }

    #[test]
    fn parse_diffstat_files_binary() {
        let stat = " image.png | Bin 0 -> 1234 bytes\n";
        assert_eq!(parse_diffstat_files(stat), vec!["image.png"]);
    }

    // ── is_trivial ───────────────────────────────────────────────────

    fn make_commit(subject: &str, parents: usize, diffstat: &str) -> Commit {
        Commit {
            sha: "abcdef1234567890".to_string(),
            author: "Test User".to_string(),
            date: "2026-01-01T00:00:00+00:00".to_string(),
            subject: subject.to_string(),
            body: String::new(),
            parents: (0..parents).map(|i| format!("parent{i}")).collect(),
            diffstat: diffstat.to_string(),
        }
    }

    fn skip_set() -> RegexSet {
        RegexSet::new(SKIP_PATTERNS).unwrap()
    }

    #[test]
    fn trivial_merge_commit() {
        let c = make_commit("Merge branch", 2, "");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_fix_typo() {
        let c = make_commit("fix typo in readme", 1, " README.md | 1 +\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_wip() {
        let c = make_commit("wip", 1, " src/foo.rs | 5 ++\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_wip_with_message() {
        let c = make_commit("wip: trying something", 1, " src/foo.rs | 5 ++\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_formatting() {
        let c = make_commit("formatting fixes", 1, " src/foo.rs | 5 ++\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_lint() {
        let c = make_commit("lint cleanup", 1, " src/foo.rs | 5 ++\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_case_insensitive() {
        let c = make_commit("Fix Typo in docs", 1, " docs/api.md | 1 +\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn not_trivial_normal_commit() {
        let c = make_commit("Implement feature X", 1, " src/foo.rs | 50 +++++\n");
        assert!(!is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_only_lock_files() {
        let c = make_commit("Update deps", 1, " Cargo.lock | 100 +++++\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn not_trivial_lock_plus_source() {
        let c = make_commit(
            "Update deps",
            1,
            " Cargo.lock | 100 +++++\n src/lib.rs | 2 +-\n",
        );
        assert!(!is_trivial(&c, &skip_set()));
    }

    #[test]
    fn trivial_only_gitignore() {
        let c = make_commit("Update gitignore", 1, " .gitignore | 1 +\n");
        assert!(is_trivial(&c, &skip_set()));
    }

    #[test]
    fn not_trivial_empty_diffstat() {
        let c = make_commit("Empty commit", 1, "");
        assert!(!is_trivial(&c, &skip_set()));
    }

    // ── filter_commits ───────────────────────────────────────────────

    #[test]
    fn filter_removes_trivial() {
        let commits = vec![
            make_commit("Implement X", 1, " src/x.rs | 10 ++\n"),
            make_commit("wip", 1, " src/y.rs | 1 +\n"),
            make_commit("Add feature Y", 1, " src/y.rs | 20 ++\n"),
        ];
        let (kept, skipped) = filter_commits(commits, false);
        assert_eq!(kept.len(), 2);
        assert_eq!(skipped, 1);
        assert_eq!(kept[0].subject, "Implement X");
        assert_eq!(kept[1].subject, "Add feature Y");
    }

    #[test]
    fn filter_no_filter_keeps_all() {
        let commits = vec![
            make_commit("wip", 1, ""),
            make_commit("fix typo", 1, ""),
        ];
        let (kept, skipped) = filter_commits(commits, true);
        assert_eq!(kept.len(), 2);
        assert_eq!(skipped, 0);
    }

    // ── format_enriched_text ─────────────────────────────────────────

    #[test]
    fn format_all_fields() {
        let c = Commit {
            sha: "abcdef1234567890".to_string(),
            author: "Alice".to_string(),
            date: "2026-01-15T10:00:00+00:00".to_string(),
            subject: "Add login".to_string(),
            body: "Adds OAuth support.".to_string(),
            parents: vec!["parent0".to_string()],
            diffstat: " src/auth.rs | 50 +++++\n 1 file changed\n".to_string(),
        };
        let text = format_enriched_text(&c, "my-project");
        assert!(text.starts_with("[Commit: abcdef1]"));
        assert!(text.contains("[Author: Alice]"));
        assert!(text.contains("[Repository: my-project]"));
        assert!(text.contains("Subject: Add login"));
        assert!(text.contains("Body:\nAdds OAuth support."));
        assert!(text.contains("Files changed:\n"));
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn format_no_body() {
        let c = Commit {
            sha: "abcdef1234567890".to_string(),
            author: "Bob".to_string(),
            date: "2026-01-15T10:00:00+00:00".to_string(),
            subject: "Quick fix".to_string(),
            body: String::new(),
            parents: vec!["parent0".to_string()],
            diffstat: " src/fix.rs | 1 +\n".to_string(),
        };
        let text = format_enriched_text(&c, "proj");
        assert!(!text.contains("Body:"));
    }

    #[test]
    fn format_no_diffstat() {
        let c = Commit {
            sha: "abcdef1234567890".to_string(),
            author: "Bob".to_string(),
            date: "2026-01-15T10:00:00+00:00".to_string(),
            subject: "Empty".to_string(),
            body: String::new(),
            parents: vec!["parent0".to_string()],
            diffstat: String::new(),
        };
        let text = format_enriched_text(&c, "proj");
        assert!(!text.contains("Files changed:"));
    }

    #[test]
    fn format_sha_truncated_to_seven() {
        let c = make_commit("Test", 1, "");
        let text = format_enriched_text(&c, "repo");
        assert!(text.contains("[Commit: abcdef1]"));
        assert!(!text.contains("abcdef12"));
    }

    // ── commit state ─────────────────────────────────────────────────

    #[test]
    fn commit_state_path_format() {
        let path = commit_state_path(Path::new("/data/db"), "my-repo");
        assert_eq!(path, PathBuf::from("/data/db/.commit-state-my-repo.json"));
    }

    #[test]
    fn load_commit_state_missing_file() {
        assert!(load_commit_state(Path::new("/nonexistent/path.json")).is_none());
    }

    #[test]
    fn commit_state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".commit-state-test.json");
        let sha = "abc123def456";

        save_commit_state(&path, sha).unwrap();
        let loaded = load_commit_state(&path);
        assert_eq!(loaded.as_deref(), Some(sha));
    }

    // ── integration: read_commits from real git repo ─────────────────

    #[test]
    fn read_commits_from_temp_repo() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();

        // Init repo and create commits.
        std::process::Command::new("git")
            .args(["init"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(repo)
            .output()
            .unwrap();

        std::fs::write(repo.join("a.txt"), "hello").unwrap();
        std::process::Command::new("git")
            .args(["add", "a.txt"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "First commit"])
            .current_dir(repo)
            .output()
            .unwrap();

        std::fs::write(repo.join("b.txt"), "world").unwrap();
        std::process::Command::new("git")
            .args(["add", "b.txt"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "Second commit"])
            .current_dir(repo)
            .output()
            .unwrap();

        let commits = read_commits(repo, None).unwrap();
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].subject, "First commit");
        assert_eq!(commits[1].subject, "Second commit");
        assert_eq!(commits[0].author, "Test");
        assert!(commits[0].parents.is_empty()); // root commit
        assert_eq!(commits[1].parents.len(), 1);
        assert!(!commits[0].diffstat.is_empty());
    }

    #[test]
    fn read_commits_with_revision_range() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();

        std::process::Command::new("git")
            .args(["init"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(repo)
            .output()
            .unwrap();

        // Create 3 commits, then use range to get only the last one.
        for i in 1..=3 {
            let file = format!("{i}.txt");
            std::fs::write(repo.join(&file), format!("content {i}")).unwrap();
            std::process::Command::new("git")
                .args(["add", &file])
                .current_dir(repo)
                .output()
                .unwrap();
            std::process::Command::new("git")
                .args(["commit", "-m", &format!("Commit {i}")])
                .current_dir(repo)
                .output()
                .unwrap();
        }

        // Get the SHA of the second commit.
        let output = std::process::Command::new("git")
            .args(["log", "--format=%H", "--reverse"])
            .current_dir(repo)
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let shas: Vec<&str> = stdout.trim().lines().collect();
        assert_eq!(shas.len(), 3);

        let range = format!("{}..HEAD", shas[1]);
        let commits = read_commits(repo, Some(&range)).unwrap();
        assert_eq!(commits.len(), 1);
        assert_eq!(commits[0].subject, "Commit 3");
    }

    #[test]
    fn sha_exists_valid_and_invalid() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();

        std::process::Command::new("git")
            .args(["init"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(repo)
            .output()
            .unwrap();

        std::fs::write(repo.join("f.txt"), "x").unwrap();
        std::process::Command::new("git")
            .args(["add", "f.txt"])
            .current_dir(repo)
            .output()
            .unwrap();
        std::process::Command::new("git")
            .args(["commit", "-m", "test"])
            .current_dir(repo)
            .output()
            .unwrap();

        let output = std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(repo)
            .output()
            .unwrap();
        let sha = String::from_utf8(output.stdout).unwrap().trim().to_string();

        assert!(sha_exists(repo, &sha));
        assert!(!sha_exists(repo, "0000000000000000000000000000000000000000"));
    }
}

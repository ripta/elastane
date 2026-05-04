use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pulldown_cmark::{Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use elastane_core::LayerId;
use elastane_engine::DatabaseManager;
use elastane_timeline::Timeline;

use crate::instance;
use crate::project_config;
use crate::slug::slug_section_anchor;
use crate::{CliError, CliResult};

// ---------------------------------------------------------------------------
// Canonical ID construction
// ---------------------------------------------------------------------------

/// Maximum byte length accepted for the `--directory` basename used as
/// `source_dir` in canonical IDs.
const SOURCE_DIR_BYTE_CAP: usize = 256;

/// Static prefix shared by every document canonical ID.
const DOC_CANONICAL_ID_PREFIX: &str = "ingest:doc:";

/// Maximum byte length of an assembled document canonical ID.
const DOC_CANONICAL_ID_BYTE_CAP: usize = 2048;

/// Sentinel section anchor used for content appearing before the first
/// heading. The leading underscore cannot collide with any heading-derived
/// slug (the slug alphabet is `[a-z0-9/-]`).
const ROOT_SECTION_ANCHOR: &str = "_root";

/// Number of hex characters from the sub-chunk content's sha256 digest used
/// as the disambiguator suffix when a section is split into N>=2 sub-chunks.
const SUB_CHUNK_HASH_LEN: usize = 8;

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
// Frontmatter
// ---------------------------------------------------------------------------

/// Parsed YAML-style frontmatter as a string-keyed map.
#[derive(Debug, Clone, Default)]
struct Frontmatter {
    raw: HashMap<String, String>,
}

impl Frontmatter {
    /// Case-insensitive lookup.
    fn get_ci(&self, key: &str) -> Option<&str> {
        let lower = key.to_lowercase();
        self.raw
            .iter()
            .find(|(k, _)| k.to_lowercase() == lower)
            .map(|(_, v)| v.as_str())
    }
}

/// Extract YAML-style frontmatter delimited by `---`.
///
/// Returns the frontmatter and the byte offset where the remaining content starts.
fn extract_frontmatter(text: &str) -> (Frontmatter, &str) {
    let lines: Vec<&str> = text.split('\n').collect();

    if lines.is_empty() || lines[0].trim() != "---" {
        return (Frontmatter::default(), text);
    }

    let mut raw: HashMap<String, String> = HashMap::new();
    for (i, line) in lines.iter().enumerate().skip(1) {
        if line.trim() == "---" {
            let remainder_start = lines[..=i]
                .iter()
                .map(|l| l.len() + 1) // +1 for the '\n'
                .sum::<usize>();
            let remainder = if remainder_start <= text.len() {
                &text[remainder_start..]
            } else {
                ""
            };
            // Strip single leading blank line after frontmatter.
            let remainder = remainder.strip_prefix('\n').unwrap_or(remainder);
            return (Frontmatter { raw }, remainder);
        }
        if let Some((key, value)) = line.split_once(':') {
            let key = key.trim();
            let value = value.trim();
            if !key.is_empty() {
                raw.insert(key.to_string(), value.to_string());
            }
        }
    }

    // No closing delimiter — treat entire text as content, no frontmatter.
    (Frontmatter::default(), text)
}

// ---------------------------------------------------------------------------
// Markdown chunking
// ---------------------------------------------------------------------------

/// A single content chunk from a Markdown document.
#[derive(Debug, Clone)]
struct Chunk {
    heading_hierarchy: Vec<String>,
    #[allow(dead_code)]
    heading_level: u8,
    content: String,
    #[allow(dead_code)]
    index: usize,
    /// Number of sub-chunks the parent section was split into. When this is
    /// 2 or more the canonical ID gets a content-hash suffix to keep each
    /// sub-chunk independently addressable.
    sub_chunk_total: usize,
}

fn heading_level_to_u8(level: HeadingLevel) -> u8 {
    match level {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Estimate token count using word-count approximation (matches Python).
fn estimate_tokens(text: &str) -> usize {
    text.split_whitespace().count()
}

/// Build heading prefix for prepending to sub-chunks.
fn build_heading_prefix(hierarchy: &[(String, u8)]) -> String {
    if hierarchy.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = hierarchy
        .iter()
        .map(|(text, level)| format!("{} {text}", "#".repeat(*level as usize)))
        .collect();
    parts.join("\n\n") + "\n\n"
}

/// Split oversized content at paragraph boundaries, prepending heading context.
fn split_oversized(content: &str, heading_stack: &[(String, u8)], max_tokens: usize) -> Vec<String> {
    if estimate_tokens(content) <= max_tokens {
        return vec![content.to_string()];
    }

    let paragraphs: Vec<&str> = content.split("\n\n").collect();
    if paragraphs.len() <= 1 {
        return vec![content.to_string()];
    }

    let heading_prefix = build_heading_prefix(heading_stack);
    let prefix_tokens = estimate_tokens(&heading_prefix);

    let mut chunks: Vec<String> = Vec::new();
    let mut current_paras: Vec<&str> = Vec::new();
    let mut current_tokens = 0;

    for para in &paragraphs {
        let para_tokens = estimate_tokens(para);
        let effective_limit = if chunks.is_empty() {
            max_tokens
        } else {
            max_tokens.saturating_sub(prefix_tokens)
        };

        if !current_paras.is_empty() && current_tokens + para_tokens > effective_limit {
            chunks.push(current_paras.join("\n\n"));
            current_paras = vec![para];
            current_tokens = para_tokens;
        } else {
            current_paras.push(para);
            current_tokens += para_tokens;
        }
    }

    if !current_paras.is_empty() {
        chunks.push(current_paras.join("\n\n"));
    }

    // Prepend heading context to sub-chunks after the first.
    for chunk in chunks.iter_mut().skip(1) {
        *chunk = format!("{heading_prefix}{chunk}");
    }

    chunks
}

/// Split markdown text into heading-based chunks using pulldown-cmark.
///
/// `pulldown-cmark` handles code fences natively, so `#` inside fenced blocks
/// is not mistaken for a heading.
fn chunk_markdown(text: &str, max_tokens: usize) -> Vec<Chunk> {
    // We parse with pulldown-cmark to identify heading boundaries, but store
    // the original text per section so the enriched body preserves formatting.
    // Strategy: scan events to find the byte offsets of headings, then slice
    // the source text.

    let opts = Options::ENABLE_TABLES;
    let parser = Parser::new_ext(text, opts);

    // Collect heading boundary offsets and their text/level.
    struct HeadingInfo {
        /// Byte offset in `text` where this heading's *content* section begins
        /// (i.e. after the heading line itself).
        content_start: usize,
        level: u8,
        title: String,
    }

    let mut headings: Vec<HeadingInfo> = Vec::new();
    let mut in_heading = false;
    let mut current_heading_title = String::new();
    let mut current_heading_level: u8 = 0;
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(Tag::Heading { level, .. }) => {
                in_heading = true;
                current_heading_level = heading_level_to_u8(level);
                current_heading_title.clear();
            }
            Event::End(TagEnd::Heading(_)) => {
                in_heading = false;
                // Content starts after the heading line.
                let mut heading_line_end = range.end;
                // Skip past trailing newline.
                if heading_line_end < text.len() && text.as_bytes()[heading_line_end] == b'\n' {
                    heading_line_end += 1;
                }
                headings.push(HeadingInfo {
                    content_start: heading_line_end,
                    level: current_heading_level,
                    title: current_heading_title.clone(),
                });
            }
            Event::Text(ref t) | Event::Code(ref t) if in_heading => {
                current_heading_title.push_str(t);
            }
            _ => {}
        }
    }

    // Now slice the source text at heading boundaries.
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut heading_stack: Vec<(String, u8)> = Vec::new();

    // Content before the first heading (if any).
    let first_content_end = if headings.is_empty() {
        text.len()
    } else {
        // The heading line starts some bytes before `content_start`.
        // We find the start of the heading line by looking for '#' backwards.
        let h = &headings[0];
        // Find the start of the heading line: walk back from content_start
        // past the newline and the heading text.
        text[..h.content_start].rfind('#').unwrap_or(h.content_start)
    };

    let pre_content = text[..first_content_end].trim();
    if !pre_content.is_empty() {
        let sub_contents = split_oversized(pre_content, &heading_stack, max_tokens);
        let total = sub_contents.len();
        for sub in sub_contents {
            chunks.push(Chunk {
                heading_hierarchy: Vec::new(),
                heading_level: 0,
                content: sub,
                index: chunks.len(),
                sub_chunk_total: total,
            });
        }
    }

    // Process each heading section.
    for (i, heading) in headings.iter().enumerate() {
        let section_end = if i + 1 < headings.len() {
            // Find start of next heading line.
            let next = &headings[i + 1];
            text[..next.content_start].rfind('#').unwrap_or(next.content_start)
        } else {
            text.len()
        };

        // Update heading stack: pop headings at same or lower level (higher number = lower level).
        while heading_stack.last().is_some_and(|(_, lv)| *lv >= heading.level) {
            heading_stack.pop();
        }
        heading_stack.push((heading.title.clone(), heading.level));

        let content = text[heading.content_start..section_end].trim();
        if content.is_empty() {
            continue;
        }

        let hierarchy: Vec<String> = heading_stack.iter().map(|(t, _)| t.clone()).collect();
        let level = heading.level;

        let sub_contents = split_oversized(content, &heading_stack, max_tokens);
        let total = sub_contents.len();
        for sub in sub_contents {
            chunks.push(Chunk {
                heading_hierarchy: hierarchy.clone(),
                heading_level: level,
                content: sub,
                index: chunks.len(),
                sub_chunk_total: total,
            });
        }
    }

    chunks
}

// ---------------------------------------------------------------------------
// Metadata enrichment
// ---------------------------------------------------------------------------

/// Build the structured metadata prefix for a chunk.
fn build_metadata_prefix(path: &Path, frontmatter: &Frontmatter, chunk: &Chunk) -> String {
    let mut lines = vec![format!("[Document: {}]", path.display())];

    if let Some(status) = frontmatter.get_ci("status") {
        lines.push(format!("[Status: {status}]"));
    }

    if !chunk.heading_hierarchy.is_empty() {
        let section = chunk.heading_hierarchy.join(" > ");
        lines.push(format!("[Section: {section}]"));
    }

    lines.join("\n")
}

/// Build the enriched content string for a chunk.
fn enrich_chunk(path: &Path, frontmatter: &Frontmatter, chunk: &Chunk) -> String {
    let prefix = build_metadata_prefix(path, frontmatter, chunk);
    format!("{prefix}\n\n{}", chunk.content)
}

// ---------------------------------------------------------------------------
// Deterministic canonical ID construction
// ---------------------------------------------------------------------------

/// Derive `source_dir` from the `--directory` flag's basename.
///
/// Operators must keep `--directory` stable across CI runs and developer
/// machines for cross-client dedup to hold; the basename is what gets
/// embedded in every canonical ID. The 256-byte cap turns a pathological
/// path component into a clear error rather than a downstream length-cap
/// failure.
fn derive_source_dir(directory: &Path) -> CliResult<String> {
    let basename = directory.file_name().unwrap_or_default().to_string_lossy().to_string();
    if basename.is_empty() {
        return Err(CliError::IngestDocs {
            reason: format!(
                "could not derive source directory name from `{}` (path has no basename); \
                pass an explicit subdirectory via --directory",
                directory.display()
            ),
        });
    }
    if basename.len() > SOURCE_DIR_BYTE_CAP {
        return Err(CliError::IngestDocs {
            reason: format!(
                "source directory basename `{}` is {} bytes, exceeds {}-byte cap",
                basename,
                basename.len(),
                SOURCE_DIR_BYTE_CAP
            ),
        });
    }
    Ok(basename)
}

/// First `SUB_CHUNK_HASH_LEN` hex characters of `sha256(text)`.
fn sub_chunk_hash(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    digest[..SUB_CHUNK_HASH_LEN].to_string()
}

/// Construct `ingest:doc:{source_dir}:{relative_path}:{section_anchor}`
/// (with `#hash` suffix when the parent section was split into N>=2
/// sub-chunks) and validate the total byte length.
///
/// On overflow, the error names the components that contributed and their
/// byte counts. An anchor that contains empty `/`-separated segments (a
/// non-ASCII or all-punctuation heading slugged to `""`) is also rejected
/// loudly here — the proposal explicitly leans on this check to surface
/// silent-collision risks rather than letting them through.
fn build_doc_canonical_id(source_dir: &str, relative_path: &str, chunk: &Chunk) -> CliResult<String> {
    let section_anchor = if chunk.heading_hierarchy.is_empty() {
        ROOT_SECTION_ANCHOR.to_string()
    } else {
        slug_section_anchor(&chunk.heading_hierarchy)
    };

    if section_anchor != ROOT_SECTION_ANCHOR && section_anchor.split('/').any(|seg| seg.is_empty()) {
        return Err(CliError::IngestDocs {
            reason: format!(
                "section anchor derived from heading hierarchy {:?} contains empty segment(s) \
                (a heading slugged to the empty string — non-ASCII or punctuation-only). \
                Rename the offending heading so it contains ASCII alphanumerics",
                chunk.heading_hierarchy
            ),
        });
    }

    let mut id = format!("{DOC_CANONICAL_ID_PREFIX}{source_dir}:{relative_path}:{section_anchor}");
    if chunk.sub_chunk_total >= 2 {
        let hash = sub_chunk_hash(&chunk.content);
        id.push('#');
        id.push_str(&hash);
    }

    if id.len() <= DOC_CANONICAL_ID_BYTE_CAP {
        return Ok(id);
    }

    let mut offenders: Vec<String> = Vec::new();
    if source_dir.len() > SOURCE_DIR_BYTE_CAP {
        offenders.push(format!("source_dir is {} bytes", source_dir.len()));
    }
    if relative_path.len() > 1024 {
        offenders.push(format!("relative_path is {} bytes", relative_path.len()));
    }
    if section_anchor.len() > 1024 {
        offenders.push(format!("section_anchor is {} bytes", section_anchor.len()));
    }
    if offenders.is_empty() {
        offenders.push(format!(
            "combined source_dir ({} bytes) + relative_path ({} bytes) + section_anchor ({} bytes){} exceed budget",
            source_dir.len(),
            relative_path.len(),
            section_anchor.len(),
            if chunk.sub_chunk_total >= 2 {
                format!(" + sub-chunk hash ({} bytes)", SUB_CHUNK_HASH_LEN + 1)
            } else {
                String::new()
            },
        ));
    }
    Err(CliError::IngestDocs {
        reason: format!(
            "canonical ID is {} bytes, exceeds {}-byte cap: {}",
            id.len(),
            DOC_CANONICAL_ID_BYTE_CAP,
            offenders.join("; ")
        ),
    })
}

// ---------------------------------------------------------------------------
// Document discovery and sorting
// ---------------------------------------------------------------------------

/// Recursively find markdown files matching a glob pattern.
fn discover_documents(directory: &Path, pattern: &str) -> CliResult<Vec<PathBuf>> {
    let full_pattern = directory.join(pattern).display().to_string();
    let paths: Vec<PathBuf> = glob::glob(&full_pattern)
        .map_err(|e| CliError::IngestDocs {
            reason: format!("invalid glob pattern `{full_pattern}`: {e}"),
        })?
        .filter_map(|entry| entry.ok())
        .filter(|p| p.is_file())
        .collect();
    Ok(paths)
}

/// Parse a date string from frontmatter (YYYY-MM-DD) to a sortable timestamp.
fn parse_frontmatter_date(date_str: &str) -> Option<i64> {
    let trimmed = date_str.trim();
    // Match YYYY-MM-DD at the start.
    if trimmed.len() >= 10 {
        let parts: Vec<&str> = trimmed[..10].split('-').collect();
        if parts.len() == 3 {
            let y: i64 = parts[0].parse().ok()?;
            let m: i64 = parts[1].parse().ok()?;
            let d: i64 = parts[2].parse().ok()?;
            if (1..=12).contains(&m) && (1..=31).contains(&d) {
                return Some(y * 10000 + m * 100 + d);
            }
        }
    }
    None
}

/// Sort files by frontmatter Created/Date field, falling back to mtime.
fn sort_by_date(files: &mut [PathBuf]) {
    files.sort_by_key(|path| {
        if let Ok(content) = fs::read_to_string(path) {
            let (fm, _) = extract_frontmatter(&content);
            for key in &["Created", "created", "Date", "date"] {
                if let Some(date_str) = fm.get_ci(key) {
                    if let Some(ts) = parse_frontmatter_date(date_str) {
                        return ts;
                    }
                }
            }
        }
        // Fall back to mtime (seconds since epoch).
        path.metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    });
}

// ---------------------------------------------------------------------------
// Document state (incremental ingestion)
// ---------------------------------------------------------------------------

/// Persisted state tracking which files have been ingested.
#[derive(Debug, Default, Serialize, Deserialize)]
struct DocState {
    files: BTreeMap<String, String>, // relative path -> SHA-256 hex
}

/// Path to the doc state file within a database dir.
fn doc_state_path(db_dir: &Path, dir_name: &str) -> PathBuf {
    db_dir.join(format!(".doc-state-{dir_name}.json"))
}

/// Load doc state from disk.
fn load_doc_state(path: &Path) -> DocState {
    fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str(&data).ok())
        .unwrap_or_default()
}

/// Atomically save doc state to disk.
fn save_doc_state(path: &Path, state: &DocState) -> CliResult<()> {
    let json = serde_json::to_string_pretty(state).map_err(|e| CliError::IngestDocs {
        reason: format!("failed to serialize doc state: {e}"),
    })?;
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, &json).map_err(|e| CliError::IngestDocs {
        reason: format!("failed to write doc state: {e}"),
    })?;
    fs::rename(&tmp, path).map_err(|e| CliError::IngestDocs {
        reason: format!("failed to rename doc state: {e}"),
    })?;
    Ok(())
}

/// Compute SHA-256 hex digest of file content.
fn hash_content(content: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Filter files to only those whose content hash differs from state.
fn filter_changed(files: &[PathBuf], directory: &Path, state: &DocState) -> Vec<(PathBuf, String, String)> {
    // Returns (path, content, hash) for changed files.
    let mut changed = Vec::new();
    for path in files {
        let Ok(content) = fs::read_to_string(path) else {
            continue;
        };
        let hash = hash_content(&content);
        let rel = path.strip_prefix(directory).unwrap_or(path).display().to_string();
        if state.files.get(&rel).map(|h| h.as_str()) != Some(hash.as_str()) {
            changed.push((path.clone(), content, hash));
        }
    }
    changed
}

// ---------------------------------------------------------------------------
// Database resolution (shared pattern with ingest_commits)
// ---------------------------------------------------------------------------

/// Resolve the database directory from .elastane.toml in the given directory.
fn resolve_db_dir(base_dir: &Path) -> CliResult<PathBuf> {
    let config_path = base_dir.join(".elastane.toml");

    let instance_uri = if config_path.exists() {
        project_config::load_project_defaults(&config_path)?.unwrap_or_else(|| "local://default".to_string())
    } else {
        "local://default".to_string()
    };

    if let Some(slug) = instance_uri.strip_prefix("local://") {
        if slug.is_empty() {
            return Err(CliError::IngestDocs {
                reason: format!("empty database slug in instance URI `{instance_uri}`"),
            });
        }
        Ok(instance::resolve_local_db_dir(slug))
    } else {
        Err(CliError::IngestDocs {
            reason: format!("ingest-docs requires a local instance, got `{instance_uri}`"),
        })
    }
}

/// Resolve the target layer ID (least-authoritative layer).
fn resolve_target_layer(manager: &DatabaseManager) -> CliResult<LayerId> {
    let hierarchy = manager.hierarchy().ok_or_else(|| CliError::IngestDocs {
        reason: "no hierarchy loaded".to_string(),
    })?;
    let registry = manager.registry().ok_or_else(|| CliError::IngestDocs {
        reason: "no registry loaded".to_string(),
    })?;
    let layers = registry.list_layers().map_err(|e| CliError::IngestDocs {
        reason: format!("failed to list layers: {e}"),
    })?;

    layers
        .into_iter()
        .filter_map(|reg| hierarchy.priority_of(&reg.tier).map(|p| (reg.layer_id, p)))
        .max_by_key(|(_, p)| p.value())
        .map(|(id, _)| id)
        .ok_or_else(|| CliError::IngestDocs {
            reason: "no writable layer available".to_string(),
        })
}

// ---------------------------------------------------------------------------
// Orchestrator
// ---------------------------------------------------------------------------

/// Entry point: run the ingest-docs pipeline.
pub(crate) fn run(directory: &Path, mode: IngestMode, dry_run: bool) -> CliResult<()> {
    let directory = directory.canonicalize().map_err(|e| CliError::IngestDocs {
        reason: format!("invalid directory `{}`: {e}", directory.display()),
    })?;
    let source_dir = derive_source_dir(&directory)?;

    let db_dir = resolve_db_dir(&directory)?;

    // Discover documents.
    let mut all_files = discover_documents(&directory, "**/*.md")?;
    if all_files.is_empty() {
        println!("No markdown files found in {}.", directory.display());
        return Ok(());
    }

    sort_by_date(&mut all_files);

    // Load state and determine which files to process.
    let state_path = doc_state_path(&db_dir, &source_dir);
    let mut doc_state = match mode {
        IngestMode::Bulk => DocState::default(),
        IngestMode::CatchUp => load_doc_state(&state_path),
    };

    let to_process: Vec<(PathBuf, String, String)> = match mode {
        IngestMode::Bulk => all_files
            .iter()
            .filter_map(|p| {
                let content = fs::read_to_string(p).ok()?;
                let hash = hash_content(&content);
                Some((p.clone(), content, hash))
            })
            .collect(),
        IngestMode::CatchUp => filter_changed(&all_files, &directory, &doc_state),
    };

    let files_skipped = all_files.len() - to_process.len();
    let total = to_process.len();

    if to_process.is_empty() {
        println!(
            "No {}files to ingest ({} already up-to-date).",
            if matches!(mode, IngestMode::CatchUp) {
                "changed "
            } else {
                ""
            },
            files_skipped
        );
        return Ok(());
    }

    // Parse, chunk, enrich, and assemble canonical IDs for all documents.
    struct PreparedChunk {
        canonical_id: String,
        enriched_text: String,
    }

    struct PreparedDoc {
        relative_path: PathBuf,
        chunks: Vec<PreparedChunk>,
        hash: String,
    }

    let mut prepared: Vec<PreparedDoc> = Vec::new();
    let mut total_chunks = 0usize;

    for (path, content, hash) in &to_process {
        let (frontmatter, body) = extract_frontmatter(content);
        let chunks = chunk_markdown(body, 800);
        let relative_path = path.strip_prefix(&directory).unwrap_or(path).to_path_buf();
        let relative_path_str = relative_path.display().to_string();

        let mut prepared_chunks = Vec::with_capacity(chunks.len());
        for chunk in &chunks {
            let canonical_id = build_doc_canonical_id(&source_dir, &relative_path_str, chunk)?;
            let enriched_text = enrich_chunk(&relative_path, &frontmatter, chunk);
            prepared_chunks.push(PreparedChunk {
                canonical_id,
                enriched_text,
            });
        }

        if dry_run {
            println!(
                "[{}/{}] {} ({} chunks)",
                prepared.len() + 1,
                total,
                relative_path.display(),
                prepared_chunks.len()
            );
        }

        total_chunks += prepared_chunks.len();
        prepared.push(PreparedDoc {
            relative_path,
            chunks: prepared_chunks,
            hash: hash.clone(),
        });
    }

    if dry_run {
        println!(
            "\nDry run: {} files, {} chunks would be ingested, {} skipped",
            total, total_chunks, files_skipped
        );
        return Ok(());
    }

    // Open database.
    let reg_state = crate::load_registry_state(&db_dir)?;
    let mut manager = DatabaseManager::open_with_registry(&db_dir, reg_state.hierarchy)?;
    let layer_id = resolve_target_layer(&manager)?;

    let timeline_db = manager.open_timeline().map_err(|e| CliError::IngestDocs {
        reason: format!("failed to open timeline: {e}"),
    })?;
    let timeline = Timeline::from_db(timeline_db).map_err(|e| CliError::IngestDocs {
        reason: format!("failed to load timeline: {e}"),
    })?;
    let mut stack = manager.build_layer_stack().map_err(|e| CliError::IngestDocs {
        reason: format!("failed to build layer stack: {e}"),
    })?;
    stack.set_timeline(Arc::new(timeline));

    let embedding_config_id = manager
        .registry()
        .and_then(|r| r.current_embedding_config_id().ok().flatten());

    let mut processed = 0usize;
    let mut chunk_count = 0usize;
    let mut already_ingested = 0usize;
    let mut errors: Vec<String> = Vec::new();

    for (idx, doc) in prepared.iter().enumerate() {
        let mut doc_errors = 0usize;
        for prepared_chunk in &doc.chunks {
            let mut properties: HashMap<String, grafeo::Value> = HashMap::new();
            properties.insert(
                "canonical_id".to_owned(),
                grafeo::Value::String(prepared_chunk.canonical_id.clone().into()),
            );
            properties.insert(
                "body".to_owned(),
                grafeo::Value::String(prepared_chunk.enriched_text.clone().into()),
            );
            properties.insert("memory_type".to_owned(), grafeo::Value::String("semantic".into()));
            properties.insert(
                "source_file".to_owned(),
                grafeo::Value::String(doc.relative_path.display().to_string().into()),
            );
            properties.insert(
                "source_directory".to_owned(),
                grafeo::Value::String(source_dir.clone().into()),
            );
            if let Some(config_id) = embedding_config_id {
                properties.insert("embedding_config_id".to_owned(), grafeo::Value::Int64(config_id));
            }

            match stack.insert_node(layer_id.as_str(), "Memory", properties, "ingest-docs") {
                Ok(_) => chunk_count += 1,
                Err(e) => {
                    let msg = e.to_string();
                    if msg.contains("node already exists") {
                        already_ingested += 1;
                    } else {
                        errors.push(format!("{}: {e}", doc.relative_path.display()));
                        doc_errors += 1;
                    }
                }
            }
        }

        if doc_errors == 0 {
            // Update state for this file.
            let rel_key = doc.relative_path.display().to_string();
            doc_state.files.insert(rel_key, doc.hash.clone());
        }

        println!(
            "[{}/{}] {} ({} chunks)",
            idx + 1,
            total,
            doc.relative_path.display(),
            doc.chunks.len()
        );
        processed += 1;
    }

    // Save state.
    save_doc_state(&state_path, &doc_state)?;

    println!(
        "\nDone: {} files, {} chunks ingested, {} already ingested, {} skipped",
        processed, chunk_count, already_ingested, files_skipped
    );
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

    // ── extract_frontmatter ─────────────────────────────────────────

    #[test]
    fn frontmatter_basic() {
        let text = "---\nStatus: draft\nCreated: 2026-04-12\n---\n\n# Hello\n\nWorld.\n";
        let (fm, body) = extract_frontmatter(text);
        assert_eq!(fm.raw.get("Status").map(|s| s.as_str()), Some("draft"));
        assert_eq!(fm.raw.get("Created").map(|s| s.as_str()), Some("2026-04-12"));
        assert!(body.starts_with("# Hello"));
    }

    #[test]
    fn frontmatter_none() {
        let text = "# No frontmatter\n\nJust content.\n";
        let (fm, body) = extract_frontmatter(text);
        assert!(fm.raw.is_empty());
        assert_eq!(body, text);
    }

    #[test]
    fn frontmatter_no_closing() {
        let text = "---\nKey: value\nMore text without closing.\n";
        let (fm, body) = extract_frontmatter(text);
        assert!(fm.raw.is_empty());
        assert_eq!(body, text);
    }

    #[test]
    fn frontmatter_case_insensitive_lookup() {
        let text = "---\nSTATUS: active\n---\n\ncontent";
        let (fm, _) = extract_frontmatter(text);
        assert_eq!(fm.get_ci("status"), Some("active"));
        assert_eq!(fm.get_ci("Status"), Some("active"));
    }

    // ── chunk_markdown ──────────────────────────────────────────────

    #[test]
    fn chunk_basic_headings() {
        let text = "# Introduction\n\nHello world.\n\n## Subsection\n\nDetails here.\n\n# Another\n\nMore.\n";
        let chunks = chunk_markdown(text, 800);
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].heading_hierarchy, vec!["Introduction"]);
        assert!(chunks[0].content.contains("Hello world."));
        assert_eq!(chunks[1].heading_hierarchy, vec!["Introduction", "Subsection"]);
        assert!(chunks[1].content.contains("Details here."));
        assert_eq!(chunks[2].heading_hierarchy, vec!["Another"]);
        assert!(chunks[2].content.contains("More."));
    }

    #[test]
    fn chunk_content_before_first_heading() {
        let text = "Preamble text.\n\n# First Heading\n\nContent.\n";
        let chunks = chunk_markdown(text, 800);
        assert_eq!(chunks.len(), 2);
        assert!(chunks[0].heading_hierarchy.is_empty());
        assert!(chunks[0].content.contains("Preamble text."));
        assert_eq!(chunks[1].heading_hierarchy, vec!["First Heading"]);
    }

    #[test]
    fn chunk_code_fence_hash_not_heading() {
        let text = "# Heading\n\n```\n# This is not a heading\nsome code\n```\n\nAfter fence.\n";
        let chunks = chunk_markdown(text, 800);
        assert_eq!(chunks.len(), 1);
        assert!(chunks[0].content.contains("# This is not a heading"));
        assert!(chunks[0].content.contains("After fence."));
    }

    #[test]
    fn chunk_nested_headings_maintain_hierarchy() {
        let text = "# A\n\n## B\n\n### C\n\nDeep.\n\n## D\n\nBack to h2.\n";
        let chunks = chunk_markdown(text, 800);
        // A (empty content), B (empty content), C (Deep.), D (Back to h2.)
        // But empty content sections are skipped, so:
        let c_chunk = chunks.iter().find(|c| c.content.contains("Deep.")).unwrap();
        assert_eq!(c_chunk.heading_hierarchy, vec!["A", "B", "C"]);
        let d_chunk = chunks.iter().find(|c| c.content.contains("Back to h2.")).unwrap();
        assert_eq!(d_chunk.heading_hierarchy, vec!["A", "D"]);
    }

    #[test]
    fn chunk_oversized_splits_at_paragraphs() {
        // Create content that exceeds 10 tokens per section.
        let text =
            "# Big Section\n\nParagraph one has several words here.\n\nParagraph two also has several words here.\n";
        let chunks = chunk_markdown(text, 5); // Very low token limit.
        assert!(chunks.len() > 1);
    }

    #[test]
    fn chunk_indexes_are_sequential() {
        let text = "# A\n\nContent a.\n\n# B\n\nContent b.\n\n# C\n\nContent c.\n";
        let chunks = chunk_markdown(text, 800);
        for (i, chunk) in chunks.iter().enumerate() {
            assert_eq!(chunk.index, i);
        }
    }

    // ── build_metadata_prefix ───────────────────────────────────────

    #[test]
    fn metadata_prefix_all_fields() {
        let mut fm = Frontmatter::default();
        fm.raw.insert("Status".to_string(), "implemented".to_string());
        let chunk = Chunk {
            heading_hierarchy: vec!["Design".to_string(), "Details".to_string()],
            heading_level: 2,
            content: "test".to_string(),
            index: 0,
            sub_chunk_total: 1,
        };
        let prefix = build_metadata_prefix(Path::new("spec/proposal.md"), &fm, &chunk);
        assert!(prefix.contains("[Document: spec/proposal.md]"));
        assert!(prefix.contains("[Status: implemented]"));
        assert!(prefix.contains("[Section: Design > Details]"));
    }

    #[test]
    fn metadata_prefix_no_status() {
        let fm = Frontmatter::default();
        let chunk = Chunk {
            heading_hierarchy: vec!["Intro".to_string()],
            heading_level: 1,
            content: "test".to_string(),
            index: 0,
            sub_chunk_total: 1,
        };
        let prefix = build_metadata_prefix(Path::new("doc.md"), &fm, &chunk);
        assert!(prefix.contains("[Document: doc.md]"));
        assert!(!prefix.contains("[Status:"));
        assert!(prefix.contains("[Section: Intro]"));
    }

    #[test]
    fn metadata_prefix_no_section() {
        let fm = Frontmatter::default();
        let chunk = Chunk {
            heading_hierarchy: Vec::new(),
            heading_level: 0,
            content: "test".to_string(),
            index: 0,
            sub_chunk_total: 1,
        };
        let prefix = build_metadata_prefix(Path::new("doc.md"), &fm, &chunk);
        assert!(!prefix.contains("[Section:"));
    }

    // ── enrich_chunk ────────────────────────────────────────────────

    #[test]
    fn enrich_combines_prefix_and_content() {
        let fm = Frontmatter::default();
        let chunk = Chunk {
            heading_hierarchy: vec!["Intro".to_string()],
            heading_level: 1,
            content: "Hello world.".to_string(),
            index: 0,
            sub_chunk_total: 1,
        };
        let enriched = enrich_chunk(Path::new("doc.md"), &fm, &chunk);
        assert!(enriched.starts_with("[Document: doc.md]"));
        assert!(enriched.contains("\n\nHello world."));
    }

    // ── doc state ───────────────────────────────────────────────────

    #[test]
    fn doc_state_path_format() {
        let path = doc_state_path(Path::new("/data/db"), "my-docs");
        assert_eq!(path, PathBuf::from("/data/db/.doc-state-my-docs.json"));
    }

    #[test]
    fn doc_state_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".doc-state-test.json");

        let mut state = DocState::default();
        state.files.insert("file.md".to_string(), "abc123".to_string());
        save_doc_state(&path, &state).unwrap();

        let loaded = load_doc_state(&path);
        assert_eq!(loaded.files.get("file.md").map(|s| s.as_str()), Some("abc123"));
    }

    #[test]
    fn load_doc_state_missing_file() {
        let state = load_doc_state(Path::new("/nonexistent/path.json"));
        assert!(state.files.is_empty());
    }

    // ── hash_content ────────────────────────────────────────────────

    #[test]
    fn hash_content_deterministic() {
        let h1 = hash_content("hello world");
        let h2 = hash_content("hello world");
        assert_eq!(h1, h2);
        assert_ne!(h1, hash_content("different"));
    }

    // ── filter_changed ──────────────────────────────────────────────

    #[test]
    fn filter_changed_detects_new_and_modified() {
        let dir = tempfile::tempdir().unwrap();

        let file_a = dir.path().join("a.md");
        let file_b = dir.path().join("b.md");
        fs::write(&file_a, "content a").unwrap();
        fs::write(&file_b, "content b").unwrap();

        let mut state = DocState::default();
        state.files.insert("a.md".to_string(), hash_content("content a"));
        // b.md is not in state (new file).

        let files = vec![file_a.clone(), file_b.clone()];
        let changed = filter_changed(&files, dir.path(), &state);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, file_b);
    }

    #[test]
    fn filter_changed_detects_modified() {
        let dir = tempfile::tempdir().unwrap();

        let file = dir.path().join("a.md");
        fs::write(&file, "new content").unwrap();

        let mut state = DocState::default();
        state.files.insert("a.md".to_string(), hash_content("old content"));

        let changed = filter_changed(std::slice::from_ref(&file), dir.path(), &state);
        assert_eq!(changed.len(), 1);
    }

    // ── discover_documents ──────────────────────────────────────────

    #[test]
    fn discover_finds_md_files() {
        let dir = tempfile::tempdir().unwrap();

        fs::write(dir.path().join("readme.md"), "# Hello").unwrap();
        fs::write(dir.path().join("notes.txt"), "not markdown").unwrap();
        fs::create_dir_all(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("sub/nested.md"), "# Nested").unwrap();

        let found = discover_documents(dir.path(), "**/*.md").unwrap();
        assert_eq!(found.len(), 2);
    }

    // ── sort_by_date ────────────────────────────────────────────────

    #[test]
    fn sort_by_date_uses_frontmatter() {
        let dir = tempfile::tempdir().unwrap();

        let file_a = dir.path().join("a.md");
        let file_b = dir.path().join("b.md");
        fs::write(&file_a, "---\nCreated: 2026-04-20\n---\n\nLater.").unwrap();
        fs::write(&file_b, "---\nCreated: 2026-04-10\n---\n\nEarlier.").unwrap();

        let mut files = vec![file_a.clone(), file_b.clone()];
        sort_by_date(&mut files);
        assert_eq!(files[0], file_b); // Earlier date first.
        assert_eq!(files[1], file_a);
    }

    // ── parse_frontmatter_date ──────────────────────────────────────

    #[test]
    fn parse_date_valid() {
        assert_eq!(parse_frontmatter_date("2026-04-12"), Some(20260412));
    }

    #[test]
    fn parse_date_invalid() {
        assert_eq!(parse_frontmatter_date("not-a-date"), None);
    }

    #[test]
    fn parse_date_with_trailing_text() {
        assert_eq!(parse_frontmatter_date("2026-04-12 some extra"), Some(20260412));
    }

    // ── integration: full chunking + enrichment ─────────────────────

    #[test]
    fn full_parse_enrich_pipeline() {
        let text = "---\nStatus: draft\n---\n\n# Design\n\nSome design notes.\n\n## Details\n\nMore details here.\n";
        let (fm, body) = extract_frontmatter(text);
        let chunks = chunk_markdown(body, 800);
        assert!(!chunks.is_empty());

        let path = Path::new("spec/proposals/test.md");
        for chunk in &chunks {
            let enriched = enrich_chunk(path, &fm, chunk);
            assert!(enriched.contains("[Document: spec/proposals/test.md]"));
            assert!(enriched.contains("[Status: draft]"));
        }
    }

    // ── derive_source_dir ───────────────────────────────────────────

    #[test]
    fn derive_source_dir_uses_basename() {
        let dir = tempfile::tempdir().unwrap();
        let sub = dir.path().join("my-docs");
        fs::create_dir_all(&sub).unwrap();
        assert_eq!(derive_source_dir(&sub).unwrap(), "my-docs");
    }

    #[test]
    fn derive_source_dir_rejects_root_path() {
        let err = derive_source_dir(Path::new("/")).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("no basename"), "got: {msg}");
    }

    #[test]
    fn derive_source_dir_rejects_over_cap() {
        // Build a basename longer than the cap. We don't need an actual filesystem
        // entry — derive_source_dir only inspects the path's terminal component.
        let long: String = "a".repeat(SOURCE_DIR_BYTE_CAP + 1);
        let path = PathBuf::from(format!("/tmp/{long}"));
        let err = derive_source_dir(&path).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("256"), "got: {msg}");
    }

    #[test]
    fn derive_source_dir_byte_cap_uses_bytes_not_chars() {
        // 100 chars of 3-byte UTF-8 = 300 bytes — over the 256-byte cap.
        let multibyte = "日".repeat(100);
        assert!(multibyte.len() > SOURCE_DIR_BYTE_CAP);
        let path = PathBuf::from(format!("/tmp/{multibyte}"));
        assert!(derive_source_dir(&path).is_err());
    }

    // ── build_doc_canonical_id ──────────────────────────────────────

    fn make_chunk(hierarchy: &[&str], content: &str, sub_chunk_total: usize) -> Chunk {
        Chunk {
            heading_hierarchy: hierarchy.iter().map(|s| s.to_string()).collect(),
            heading_level: hierarchy.len() as u8,
            content: content.to_string(),
            index: 0,
            sub_chunk_total,
        }
    }

    #[test]
    fn canonical_id_typical_shape() {
        let chunk = make_chunk(&["Setup", "Configure DB"], "body", 1);
        let id = build_doc_canonical_id("docs", "guide.md", &chunk).unwrap();
        assert_eq!(id, "ingest:doc:docs:guide.md:setup/configure-db");
    }

    #[test]
    fn canonical_id_root_sentinel_when_no_heading() {
        let chunk = make_chunk(&[], "preamble", 1);
        let id = build_doc_canonical_id("docs", "intro.md", &chunk).unwrap();
        assert_eq!(id, "ingest:doc:docs:intro.md:_root");
    }

    #[test]
    fn canonical_id_appends_hash_when_split() {
        let chunk = make_chunk(&["Big Section"], "first half", 2);
        let id = build_doc_canonical_id("docs", "long.md", &chunk).unwrap();
        let expected_hash = sub_chunk_hash("first half");
        assert_eq!(expected_hash.len(), SUB_CHUNK_HASH_LEN);
        assert_eq!(id, format!("ingest:doc:docs:long.md:big-section#{expected_hash}"));
    }

    #[test]
    fn canonical_id_omits_hash_when_single() {
        let chunk = make_chunk(&["Section"], "body", 1);
        let id = build_doc_canonical_id("docs", "f.md", &chunk).unwrap();
        assert!(!id.contains('#'), "single-chunk section should have no `#`: {id}");
    }

    #[test]
    fn canonical_id_root_with_hash_when_split() {
        let chunk = make_chunk(&[], "preamble part one", 2);
        let id = build_doc_canonical_id("docs", "intro.md", &chunk).unwrap();
        let expected_hash = sub_chunk_hash("preamble part one");
        assert_eq!(id, format!("ingest:doc:docs:intro.md:_root#{expected_hash}"));
    }

    #[test]
    fn canonical_id_unchanged_neighbour_keeps_id() {
        // Three sub-chunks; mid edit doesn't perturb the outer two.
        let first = make_chunk(&["S"], "alpha", 3);
        let mid = make_chunk(&["S"], "beta", 3);
        let last = make_chunk(&["S"], "gamma", 3);
        let id_first = build_doc_canonical_id("d", "f.md", &first).unwrap();
        let id_mid = build_doc_canonical_id("d", "f.md", &mid).unwrap();
        let id_last = build_doc_canonical_id("d", "f.md", &last).unwrap();

        let mid_edited = make_chunk(&["S"], "beta-edited", 3);
        let id_mid_edited = build_doc_canonical_id("d", "f.md", &mid_edited).unwrap();

        assert_eq!(id_first, build_doc_canonical_id("d", "f.md", &first).unwrap());
        assert_eq!(id_last, build_doc_canonical_id("d", "f.md", &last).unwrap());
        assert_ne!(id_mid, id_mid_edited);
    }

    #[test]
    fn canonical_id_collapses_trivial_heading_edits() {
        let baseline = make_chunk(&["Setup"], "body", 1);
        let id_baseline = build_doc_canonical_id("d", "f.md", &baseline).unwrap();
        for variant in [
            make_chunk(&["setup"], "body", 1),
            make_chunk(&["Setup."], "body", 1),
            make_chunk(&["Setup:"], "body", 1),
            make_chunk(&[" Setup "], "body", 1),
            make_chunk(&["SETUP"], "body", 1),
        ] {
            assert_eq!(build_doc_canonical_id("d", "f.md", &variant).unwrap(), id_baseline);
        }
    }

    #[test]
    fn canonical_id_rejects_over_cap_relative_path() {
        // Push relative_path past 1024 bytes (the per-component diagnostic
        // threshold) and the total over 2048.
        let long_path = "a".repeat(2100);
        let chunk = make_chunk(&["x"], "body", 1);
        let err = build_doc_canonical_id("d", &long_path, &chunk).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("relative_path"), "got: {msg}");
        assert!(msg.contains("2048"), "got: {msg}");
    }

    #[test]
    fn canonical_id_rejects_over_cap_section_anchor() {
        let long_heading = "a".repeat(2100);
        let chunk = make_chunk(&[&long_heading], "body", 1);
        let err = build_doc_canonical_id("d", "f.md", &chunk).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("section_anchor"), "got: {msg}");
        assert!(msg.contains("2048"), "got: {msg}");
    }

    #[test]
    fn canonical_id_rejects_empty_anchor_segment() {
        // A non-ASCII heading slugs to "" — combined with a real heading it
        // produces an anchor with an empty segment, which is collision-prone
        // and should fail loudly.
        let chunk = make_chunk(&["日本語", "Setup"], "body", 1);
        let err = build_doc_canonical_id("d", "f.md", &chunk).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("empty segment"), "got: {msg}");
    }

    #[test]
    fn canonical_id_at_total_cap_boundary() {
        // Build a relative_path that puts the assembled ID exactly at the cap.
        let chunk = make_chunk(&["s"], "body", 1);
        // Fixed bytes: prefix("ingest:doc:") + "d" + ":" + ":s" with anchor "s"
        let prefix = format!("{DOC_CANONICAL_ID_PREFIX}d:");
        let suffix = ":s";
        let budget = DOC_CANONICAL_ID_BYTE_CAP - prefix.len() - suffix.len();
        let path = "p".repeat(budget);
        let id = build_doc_canonical_id("d", &path, &chunk).unwrap();
        assert_eq!(id.len(), DOC_CANONICAL_ID_BYTE_CAP);
    }

    #[test]
    fn canonical_id_re_ingest_is_stable() {
        // Same inputs always produce the same canonical ID — the property the
        // collision check leans on for re-ingest no-ops.
        let chunk_a = make_chunk(&["Setup", "Steps"], "body", 1);
        let chunk_b = make_chunk(&["Setup", "Steps"], "body", 1);
        assert_eq!(
            build_doc_canonical_id("d", "f.md", &chunk_a).unwrap(),
            build_doc_canonical_id("d", "f.md", &chunk_b).unwrap()
        );
    }

    // ── chunk_markdown.sub_chunk_total ──────────────────────────────

    #[test]
    fn chunk_markdown_sets_sub_chunk_total_to_one_for_unsplit_section() {
        let text = "# Section\n\nShort body.\n";
        let chunks = chunk_markdown(text, 800);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].sub_chunk_total, 1);
    }

    #[test]
    fn chunk_markdown_sets_sub_chunk_total_to_n_for_split_section() {
        // Force a split with a tiny token limit and multiple paragraphs.
        let text = "# Section\n\nFirst para has several words here.\n\nSecond para also has several words here.\n\nThird para has even more words inside.\n";
        let chunks = chunk_markdown(text, 5);
        assert!(chunks.len() >= 2);
        let total = chunks[0].sub_chunk_total;
        assert!(total >= 2);
        for chunk in &chunks {
            assert_eq!(chunk.sub_chunk_total, total);
        }
    }
}

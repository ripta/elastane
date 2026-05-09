use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const DEFAULT_LOCAL_DB_BASE_DIR: &str = "~/.local/share/elastane/dbs";

/// Number of hex chars from `sha256(canonical_url)` used as the per-instance
/// directory name. Bounded so the path stays filesystem-safe and the hash is
/// for boundedness, not opacity — the sibling `instance.json` records the
/// original URL for inspectability.
const INSTANCE_KEY_HEX_LEN: usize = 16;

pub(crate) fn expand_tilde(path: &str) -> PathBuf {
    if let Some(suffix) = path.strip_prefix("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join(suffix);
        }
    }

    PathBuf::from(path)
}

pub(crate) fn local_db_base_dir() -> PathBuf {
    expand_tilde(DEFAULT_LOCAL_DB_BASE_DIR)
}

pub(crate) fn resolve_local_db_dir(slug: &str) -> PathBuf {
    local_db_base_dir().join(slug)
}

// ---------------------------------------------------------------------------
// XDG cache resolution for remote-mode ingestion state files
// ---------------------------------------------------------------------------

/// Resolve the XDG cache root: `$XDG_CACHE_HOME` if set and non-empty, else
/// `~/.cache` (per the XDG Base Directory spec).
pub(crate) fn xdg_cache_home() -> PathBuf {
    xdg_cache_home_with_env(|k| std::env::var(k).ok())
}

fn xdg_cache_home_with_env<F: Fn(&str) -> Option<String>>(getter: F) -> PathBuf {
    if let Some(val) = getter("XDG_CACHE_HOME") {
        if !val.is_empty() {
            return PathBuf::from(val);
        }
    }
    expand_tilde("~/.cache")
}

/// Filesystem-safe per-instance directory name: first
/// [`INSTANCE_KEY_HEX_LEN`] hex chars of `Sha256(canonical_url)`. Two
/// different URLs produce two different keys; the hash is for boundedness, not
/// opacity.
pub(crate) fn instance_key(canonical_url: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_url.as_bytes());
    let digest = format!("{:x}", hasher.finalize());
    digest[..INSTANCE_KEY_HEX_LEN].to_string()
}

/// Path of the per-instance remote-state directory under
/// `$XDG_CACHE_HOME/elastane/state/`. Pure path math — no I/O.
pub(crate) fn remote_state_dir(canonical_url: &str) -> PathBuf {
    remote_state_dir_with_root(&xdg_cache_home(), canonical_url)
}

fn remote_state_dir_with_root(root: &Path, canonical_url: &str) -> PathBuf {
    root.join("elastane").join("state").join(instance_key(canonical_url))
}

/// Ensure the per-instance remote-state directory exists and refresh its
/// sibling `instance.json` to record the canonical URL. Idempotent: safe to
/// call on every invocation; the JSON sidecar is rewritten atomically (tmp +
/// rename) so a partial write self-heals on the next run.
pub(crate) fn ensure_remote_state_dir(canonical_url: &str) -> io::Result<PathBuf> {
    let dir = remote_state_dir(canonical_url);
    std::fs::create_dir_all(&dir)?;

    let json = format!("{{\"instance_url\":{}}}\n", json_string(canonical_url));
    let final_path = dir.join("instance.json");
    let tmp_path = final_path.with_extension("tmp");
    std::fs::write(&tmp_path, json.as_bytes())?;
    std::fs::rename(&tmp_path, &final_path)?;

    Ok(dir)
}

/// Minimal JSON string encoder (escapes `"`, `\`, and ASCII control chars).
/// Avoids a `serde_json` dependency for a one-key sidecar.
fn json_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that mutate `HOME` and `XDG_CACHE_HOME` so they don't
    /// race against each other or against parallel-running tests in this
    /// module.
    static XDG_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn expand_tilde_with_home() {
        let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let original = std::env::var_os("HOME");
        unsafe { std::env::set_var("HOME", "/test/home") };
        let result = expand_tilde("~/.local/share/elastane");
        assert_eq!(result, PathBuf::from("/test/home/.local/share/elastane"));
        match original {
            Some(val) => unsafe { std::env::set_var("HOME", val) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }

    #[test]
    fn expand_tilde_without_prefix() {
        let result = expand_tilde("/absolute/path");
        assert_eq!(result, PathBuf::from("/absolute/path"));
    }

    #[test]
    fn resolve_local_db_dir_appends_slug() {
        let result = resolve_local_db_dir("my-team-db");
        assert!(result.ends_with("elastane/dbs/my-team-db"));
    }

    // ── XDG cache resolution ────────────────────────────────────────────

    #[test]
    fn xdg_cache_home_uses_env_var_when_set() {
        let result = xdg_cache_home_with_env(|k| match k {
            "XDG_CACHE_HOME" => Some("/explicit/cache".to_string()),
            _ => None,
        });
        assert_eq!(result, PathBuf::from("/explicit/cache"));
    }

    #[test]
    fn xdg_cache_home_ignores_empty_env_var() {
        let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let original_home = std::env::var_os("HOME");
        unsafe { std::env::set_var("HOME", "/h") };
        let result = xdg_cache_home_with_env(|k| match k {
            "XDG_CACHE_HOME" => Some(String::new()),
            _ => None,
        });
        assert_eq!(result, PathBuf::from("/h/.cache"));
        match original_home {
            Some(val) => unsafe { std::env::set_var("HOME", val) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }

    #[test]
    fn xdg_cache_home_falls_back_to_home_cache() {
        let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let original_home = std::env::var_os("HOME");
        unsafe { std::env::set_var("HOME", "/h") };
        let result = xdg_cache_home_with_env(|_| None);
        assert_eq!(result, PathBuf::from("/h/.cache"));
        match original_home {
            Some(val) => unsafe { std::env::set_var("HOME", val) },
            None => unsafe { std::env::remove_var("HOME") },
        }
    }

    #[test]
    fn instance_key_is_16_hex_chars() {
        let key = instance_key("https://elastane.example.com");
        assert_eq!(key.len(), INSTANCE_KEY_HEX_LEN);
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn instance_key_stable_for_same_url() {
        let url = "https://elastane.example.com";
        assert_eq!(instance_key(url), instance_key(url));
    }

    #[test]
    fn instance_key_differs_for_different_urls() {
        let a = instance_key("https://a.example.com");
        let b = instance_key("https://b.example.com");
        assert_ne!(a, b);
    }

    #[test]
    fn instance_key_differs_for_scheme_change() {
        // https vs http are different inputs and must hash to different keys.
        assert_ne!(
            instance_key("https://elastane.example.com"),
            instance_key("http://elastane.example.com")
        );
    }

    #[test]
    fn remote_state_dir_layout_with_root() {
        let url = "https://elastane.example.com";
        let dir = remote_state_dir_with_root(Path::new("/cache"), url);
        let expected = Path::new("/cache")
            .join("elastane")
            .join("state")
            .join(instance_key(url));
        assert_eq!(dir, expected);
    }

    #[test]
    fn ensure_remote_state_dir_creates_dir_and_writes_instance_json() {
        let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let original = std::env::var_os("XDG_CACHE_HOME");
        unsafe { std::env::set_var("XDG_CACHE_HOME", tmp.path()) };

        let url = "https://elastane.example.com";
        let dir = ensure_remote_state_dir(url).unwrap();
        assert!(dir.is_dir());
        let json_path = dir.join("instance.json");
        assert!(
            json_path.exists(),
            "instance.json must exist at {}",
            json_path.display()
        );

        let contents = std::fs::read_to_string(&json_path).unwrap();
        assert!(contents.contains(url), "expected URL in instance.json, got: {contents}");

        match original {
            Some(val) => unsafe { std::env::set_var("XDG_CACHE_HOME", val) },
            None => unsafe { std::env::remove_var("XDG_CACHE_HOME") },
        }
    }

    #[test]
    fn ensure_remote_state_dir_is_idempotent() {
        let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let original = std::env::var_os("XDG_CACHE_HOME");
        unsafe { std::env::set_var("XDG_CACHE_HOME", tmp.path()) };

        let url = "https://elastane.example.com";
        let dir1 = ensure_remote_state_dir(url).unwrap();
        let dir2 = ensure_remote_state_dir(url).unwrap();
        assert_eq!(dir1, dir2);
        let contents = std::fs::read_to_string(dir2.join("instance.json")).unwrap();
        assert!(contents.contains(url));

        match original {
            Some(val) => unsafe { std::env::set_var("XDG_CACHE_HOME", val) },
            None => unsafe { std::env::remove_var("XDG_CACHE_HOME") },
        }
    }

    #[test]
    fn ensure_remote_state_dir_isolates_two_instances() {
        // Acceptance criterion: two CI runners targeting different instances
        // do not trample each other's state.
        let _lock = XDG_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let original = std::env::var_os("XDG_CACHE_HOME");
        unsafe { std::env::set_var("XDG_CACHE_HOME", tmp.path()) };

        let dir_a = ensure_remote_state_dir("https://a.example.com").unwrap();
        let dir_b = ensure_remote_state_dir("https://b.example.com").unwrap();
        assert_ne!(dir_a, dir_b);

        let contents_a = std::fs::read_to_string(dir_a.join("instance.json")).unwrap();
        let contents_b = std::fs::read_to_string(dir_b.join("instance.json")).unwrap();
        assert!(contents_a.contains("a.example.com"));
        assert!(contents_b.contains("b.example.com"));

        match original {
            Some(val) => unsafe { std::env::set_var("XDG_CACHE_HOME", val) },
            None => unsafe { std::env::remove_var("XDG_CACHE_HOME") },
        }
    }

    #[test]
    fn json_string_escapes_quotes_and_backslashes() {
        assert_eq!(json_string(r#"foo"bar\baz"#), r#""foo\"bar\\baz""#);
    }

    #[test]
    fn json_string_escapes_control_chars() {
        assert_eq!(json_string("a\nb\tc"), r#""a\nb\tc""#);
    }
}

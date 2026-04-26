use std::path::PathBuf;

const DEFAULT_LOCAL_DB_BASE_DIR: &str = "~/.local/share/elastane/dbs";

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_tilde_with_home() {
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
}

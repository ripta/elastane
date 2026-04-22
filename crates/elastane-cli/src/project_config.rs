use std::fs;
use std::path::Path;

use serde::Deserialize;

use elastane_core::{PathLanguageContext, ProjectActivationConfig};

use crate::{CliError, CliResult};

#[derive(Debug, Default, Deserialize)]
struct ProjectConfigFile {
    #[serde(default)]
    project: ProjectSection,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectSection {
    default_languages: Option<Vec<String>>,
    #[serde(default)]
    contexts: Vec<ProjectContextFile>,
}

#[derive(Debug, Deserialize)]
struct ProjectContextFile {
    path: String,
    language: Option<String>,
    languages: Option<Vec<String>>,
}

#[allow(dead_code)]
pub(crate) fn load_project_activation_config(path: &Path) -> CliResult<ProjectActivationConfig> {
    let text = fs::read_to_string(path).map_err(|e| CliError::ConfigRead {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;

    let raw: ProjectConfigFile = toml::from_str(&text).map_err(|e| CliError::ConfigParse {
        path: path.display().to_string(),
        reason: e.to_string(),
    })?;

    let mut contexts = Vec::with_capacity(raw.project.contexts.len());
    for context in raw.project.contexts {
        let languages = match (context.language, context.languages) {
            (Some(language), None) => vec![language],
            (None, Some(languages)) => languages,
            (Some(_), Some(_)) => {
                return Err(CliError::Validation {
                    reason: format!(
                        "path context `{}` must not set both `language` and `languages`",
                        context.path
                    ),
                });
            }
            (None, None) => {
                return Err(CliError::Validation {
                    reason: format!(
                        "path context `{}` must set either `language` or `languages`",
                        context.path
                    ),
                });
            }
        };

        contexts.push(PathLanguageContext {
            path_prefix: context.path,
            languages,
        });
    }

    let config = ProjectActivationConfig {
        default_languages: raw.project.default_languages,
        contexts,
    };
    config.validate()?;
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_language_context() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".elastane.toml");
        fs::write(
            &path,
            r#"
[project]

[[project.contexts]]
path = "backend/"
language = "golang"
"#,
        )
        .unwrap();

        let config = load_project_activation_config(&path).unwrap();
        assert_eq!(config.default_languages, None);
        assert_eq!(config.contexts.len(), 1);
        assert_eq!(config.contexts[0].path_prefix, "backend/");
        assert_eq!(config.contexts[0].languages, vec!["golang".to_string()]);
    }

    #[test]
    fn parses_multi_language_context_and_default_languages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".elastane.toml");
        fs::write(
            &path,
            r#"
[project]
default_languages = []

[[project.contexts]]
path = "frontend/"
languages = ["typescript", "svelte"]
"#,
        )
        .unwrap();

        let config = load_project_activation_config(&path).unwrap();
        assert_eq!(config.default_languages, Some(vec![]));
        assert_eq!(
            config.contexts[0].languages,
            vec!["typescript".to_string(), "svelte".to_string()]
        );
    }

    #[test]
    fn rejects_both_language_and_languages() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".elastane.toml");
        fs::write(
            &path,
            r#"
[project]

[[project.contexts]]
path = "frontend/"
language = "typescript"
languages = ["svelte"]
"#,
        )
        .unwrap();

        let err = load_project_activation_config(&path).unwrap_err();
        assert!(matches!(err, CliError::Validation { .. }));
    }

    #[test]
    fn rejects_missing_language_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".elastane.toml");
        fs::write(
            &path,
            r#"
[project]

[[project.contexts]]
path = "frontend/"
"#,
        )
        .unwrap();

        let err = load_project_activation_config(&path).unwrap_err();
        assert!(matches!(err, CliError::Validation { .. }));
    }
}

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::{Error, LayerRegistration, Result, TierHierarchy};

/// Project-level activation config loaded from `.elastane.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectActivationConfig {
    /// Fallback language set when no path context matches.
    ///
    /// `None` means "use the union of languages from all path contexts".
    /// `Some(vec![])` means "activate no languages by fallback".
    pub default_languages: Option<Vec<String>>,
    /// Path-prefix language contexts.
    pub contexts: Vec<PathLanguageContext>,
}

/// A path-prefix rule that activates one or more languages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathLanguageContext {
    /// Prefix to match against an optional file path.
    pub path_prefix: String,
    /// Languages associated with the prefix.
    pub languages: Vec<String>,
}

/// Selector-driven activation input from the caller.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActivationContext {
    /// Selector keys mapped to one or more requested values.
    pub selectors: BTreeMap<String, BTreeSet<String>>,
    /// Optional file path used for path-prefix language narrowing.
    pub file_path: Option<PathBuf>,
}

/// The resolved active layer set plus any config-derived languages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedActivation {
    /// Layers whose selector chains are satisfied by the activation context.
    pub active_layers: Vec<LayerRegistration>,
    /// Languages derived from project config and/or `file_path`.
    pub resolved_languages: BTreeSet<String>,
}

/// Resolves the active layers for a session using selector matching, optional
/// file-path language narrowing, and the persisted registry topology.
pub fn resolve_activation(
    hierarchy: &TierHierarchy,
    layers: &[LayerRegistration],
    activation: &ActivationContext,
    project: &ProjectActivationConfig,
) -> Result<ResolvedActivation> {
    project.validate()?;
    validate_layer_topology(hierarchy, layers)?;

    let resolved_languages = project.resolve_languages(activation.file_path.as_deref())?;
    let mut effective_selectors = activation.selectors.clone();
    if !resolved_languages.is_empty() {
        effective_selectors
            .entry("language".to_string())
            .or_default()
            .extend(resolved_languages.iter().cloned());
    }

    let by_id: HashMap<&str, &LayerRegistration> =
        layers.iter().map(|layer| (layer.layer_id.as_str(), layer)).collect();
    let mut memo = HashMap::new();
    let mut active_layers = Vec::new();

    for layer in layers {
        if layer_matches(layer, &effective_selectors, &by_id, &mut memo, &mut HashSet::new())? {
            active_layers.push(layer.clone());
        }
    }

    Ok(ResolvedActivation {
        active_layers,
        resolved_languages,
    })
}

impl ProjectActivationConfig {
    /// Resolves the language selector set implied by the current config and an
    /// optional file path.
    pub fn resolve_languages(&self, file_path: Option<&Path>) -> Result<BTreeSet<String>> {
        self.validate()?;

        if let Some(path) = file_path {
            let normalized_path = normalize_path(path);
            let mut best_match: Option<&PathLanguageContext> = None;

            for context in &self.contexts {
                if normalized_path.starts_with(&context.path_prefix) {
                    let replace = best_match
                        .map(|current| context.path_prefix.len() > current.path_prefix.len())
                        .unwrap_or(true);
                    if replace {
                        best_match = Some(context);
                    }
                }
            }

            if let Some(context) = best_match {
                return Ok(context.languages.iter().cloned().collect());
            }
        }

        if let Some(default_languages) = &self.default_languages {
            return Ok(default_languages.iter().cloned().collect());
        }

        Ok(self
            .contexts
            .iter()
            .flat_map(|context| context.languages.iter().cloned())
            .collect())
    }

    /// Validates the project activation config.
    pub fn validate(&self) -> Result<()> {
        if let Some(default_languages) = &self.default_languages {
            for language in default_languages {
                validate_language(language)?;
            }
        }

        for context in &self.contexts {
            let prefix = normalize_prefix(&context.path_prefix);
            if prefix.is_empty() {
                return Err(Error::InvalidProjectActivationConfig {
                    reason: "path prefix must not be empty".to_string(),
                });
            }
            if context.languages.is_empty() {
                return Err(Error::InvalidProjectActivationConfig {
                    reason: format!("path context `{prefix}` must declare at least one language"),
                });
            }
            for language in &context.languages {
                validate_language(language)?;
            }
        }

        Ok(())
    }
}

fn validate_layer_topology(hierarchy: &TierHierarchy, layers: &[LayerRegistration]) -> Result<()> {
    for (left_index, left) in layers.iter().enumerate() {
        if !hierarchy.contains(&left.tier) {
            return Err(Error::ActivationTopologyInconsistent {
                reason: format!(
                    "layer `{}` uses tier `{}` which is not present in the hierarchy",
                    left.layer_id, left.tier
                ),
            });
        }

        if let Some(parent) = &left.parent_layer_id {
            if !layers.iter().any(|candidate| candidate.layer_id == *parent) {
                return Err(Error::ActivationTopologyInconsistent {
                    reason: format!("layer `{}` references missing parent `{}`", left.layer_id, parent),
                });
            }
        }

        for right in layers.iter().skip(left_index + 1) {
            if left.tier == right.tier
                && left.parent_layer_id == right.parent_layer_id
                && left.selectors == right.selectors
            {
                return Err(Error::DuplicateLayerBranchIdentity {
                    layer_id: left.layer_id.to_string(),
                    conflicting_layer_id: right.layer_id.to_string(),
                    tier: left.tier.to_string(),
                    parent_layer_id: left
                        .parent_layer_id
                        .as_ref()
                        .map(ToString::to_string)
                        .unwrap_or_else(|| "<root>".to_string()),
                    selectors_json: selectors_json(&left.selectors),
                });
            }
        }
    }

    Ok(())
}

fn layer_matches<'a>(
    layer: &'a LayerRegistration,
    selectors: &BTreeMap<String, BTreeSet<String>>,
    by_id: &HashMap<&'a str, &'a LayerRegistration>,
    memo: &mut HashMap<String, bool>,
    stack: &mut HashSet<String>,
) -> Result<bool> {
    if let Some(matched) = memo.get(layer.layer_id.as_str()) {
        return Ok(*matched);
    }

    if !stack.insert(layer.layer_id.to_string()) {
        return Err(Error::ActivationTopologyInconsistent {
            reason: format!("cycle detected while resolving layer `{}`", layer.layer_id),
        });
    }

    let matched = if selectors_satisfied(&layer.selectors, selectors) {
        if let Some(parent_id) = &layer.parent_layer_id {
            let parent = by_id
                .get(parent_id.as_str())
                .ok_or_else(|| Error::ActivationTopologyInconsistent {
                    reason: format!("layer `{}` references missing parent `{}`", layer.layer_id, parent_id),
                })?;
            layer_matches(parent, selectors, by_id, memo, stack)?
        } else {
            true
        }
    } else {
        false
    };

    stack.remove(layer.layer_id.as_str());
    memo.insert(layer.layer_id.to_string(), matched);
    Ok(matched)
}

fn selectors_satisfied(
    layer_selectors: &BTreeMap<String, String>,
    requested: &BTreeMap<String, BTreeSet<String>>,
) -> bool {
    layer_selectors
        .iter()
        .all(|(key, value)| requested.get(key).map(|values| values.contains(value)).unwrap_or(false))
}

fn normalize_path(path: &Path) -> String {
    normalize_slashes(&path.to_string_lossy())
}

fn normalize_prefix(prefix: &str) -> String {
    let normalized = normalize_slashes(prefix);
    normalized.trim_start_matches("./").trim_start_matches('/').to_string()
}

fn normalize_slashes(value: &str) -> String {
    value.replace('\\', "/")
}

fn validate_language(language: &str) -> Result<()> {
    if language.trim().is_empty() {
        return Err(Error::InvalidProjectActivationConfig {
            reason: "language names must not be empty".to_string(),
        });
    }
    Ok(())
}

fn selectors_json(selectors: &BTreeMap<String, String>) -> String {
    serde_json::to_string(selectors).expect("BTreeMap<String, String> serialization cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LayerId, TierHierarchy, TierName};

    fn tier(name: &str) -> TierName {
        TierName::new(name).unwrap()
    }

    fn hierarchy(names: &[&str]) -> TierHierarchy {
        TierHierarchy::new(names.iter().map(|name| tier(name)).collect()).unwrap()
    }

    fn layer(id: &str, tier_name: &str, parent: Option<&str>, selectors: &[(&str, &str)]) -> LayerRegistration {
        let selectors = selectors
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect();

        LayerRegistration {
            layer_id: LayerId::new(id).unwrap(),
            name: id.to_string(),
            tier: tier(tier_name),
            created_at: 1,
            parent_layer_id: parent.map(|value| LayerId::new(value).unwrap()),
            filename: format!("{id}.db"),
            selectors,
        }
    }

    fn activation(selectors: &[(&str, &[&str])], file_path: Option<&str>) -> ActivationContext {
        let selectors = selectors
            .iter()
            .map(|(key, values)| {
                (
                    key.to_string(),
                    values.iter().map(|value| value.to_string()).collect::<BTreeSet<_>>(),
                )
            })
            .collect();

        ActivationContext {
            selectors,
            file_path: file_path.map(PathBuf::from),
        }
    }

    #[test]
    fn resolve_activation_single_branch() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("typescript", "language", Some("shared"), &[("language", "typescript")]),
            layer(
                "web-frontend",
                "project",
                Some("typescript"),
                &[("project", "web-frontend")],
            ),
            layer("bob", "user", Some("web-frontend"), &[("user", "bob")]),
        ];

        let resolved = resolve_activation(
            &hierarchy(&["shared", "language", "project", "user"]),
            &layers,
            &activation(
                &[("user", &["bob"]), ("project", &["web-frontend"])],
                Some("frontend/src/App.tsx"),
            ),
            &ProjectActivationConfig {
                default_languages: None,
                contexts: vec![PathLanguageContext {
                    path_prefix: "frontend/".to_string(),
                    languages: vec!["typescript".to_string()],
                }],
            },
        )
        .unwrap();

        let active_ids: Vec<String> = resolved
            .active_layers
            .iter()
            .map(|layer| layer.layer_id.to_string())
            .collect();
        assert_eq!(active_ids, vec!["shared", "typescript", "web-frontend", "bob"]);
        assert_eq!(resolved.resolved_languages, BTreeSet::from(["typescript".to_string()]));
    }

    #[test]
    fn resolve_activation_allows_multi_branch_same_tier() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
            layer("typescript", "language", Some("shared"), &[("language", "typescript")]),
            layer("backend", "project", Some("golang"), &[("project", "backend")]),
            layer("frontend", "project", Some("typescript"), &[("project", "frontend")]),
        ];

        let resolved = resolve_activation(
            &hierarchy(&["shared", "language", "project"]),
            &layers,
            &activation(
                &[
                    ("project", &["backend", "frontend"]),
                    ("language", &["golang", "typescript"]),
                ],
                None,
            ),
            &ProjectActivationConfig::default(),
        )
        .unwrap();

        let active_ids: Vec<String> = resolved
            .active_layers
            .iter()
            .map(|layer| layer.layer_id.to_string())
            .collect();
        assert_eq!(
            active_ids,
            vec!["shared", "golang", "typescript", "backend", "frontend"]
        );
    }

    #[test]
    fn resolve_activation_requires_matching_ancestry() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("typescript", "language", Some("shared"), &[("language", "typescript")]),
            layer("frontend", "project", Some("typescript"), &[("project", "frontend")]),
            layer("bob", "user", Some("frontend"), &[("user", "bob")]),
        ];

        let resolved = resolve_activation(
            &hierarchy(&["shared", "language", "project", "user"]),
            &layers,
            &activation(&[("user", &["bob"])], None),
            &ProjectActivationConfig::default(),
        )
        .unwrap();

        let active_ids: Vec<String> = resolved
            .active_layers
            .iter()
            .map(|layer| layer.layer_id.to_string())
            .collect();
        assert_eq!(active_ids, vec!["shared"]);
    }

    #[test]
    fn resolve_activation_rejects_duplicate_branch_identity() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("frontend-a", "project", Some("shared"), &[("project", "frontend")]),
            layer("frontend-b", "project", Some("shared"), &[("project", "frontend")]),
        ];

        let err = resolve_activation(
            &hierarchy(&["shared", "project"]),
            &layers,
            &activation(&[("project", &["frontend"])], None),
            &ProjectActivationConfig::default(),
        )
        .unwrap_err();

        assert!(matches!(err, Error::DuplicateLayerBranchIdentity { .. }));
    }

    #[test]
    fn resolve_activation_rejects_missing_parent() {
        let layers = vec![layer(
            "frontend",
            "project",
            Some("missing"),
            &[("project", "frontend")],
        )];

        let err = resolve_activation(
            &hierarchy(&["project"]),
            &layers,
            &activation(&[("project", &["frontend"])], None),
            &ProjectActivationConfig::default(),
        )
        .unwrap_err();

        assert!(matches!(err, Error::ActivationTopologyInconsistent { .. }));
    }

    #[test]
    fn resolve_languages_uses_longest_matching_prefix() {
        let config = ProjectActivationConfig {
            default_languages: None,
            contexts: vec![
                PathLanguageContext {
                    path_prefix: "frontend/".to_string(),
                    languages: vec!["typescript".to_string()],
                },
                PathLanguageContext {
                    path_prefix: "frontend/admin/".to_string(),
                    languages: vec!["svelte".to_string()],
                },
            ],
        };

        let languages = config
            .resolve_languages(Some(Path::new("frontend/admin/users/page.svelte")))
            .unwrap();
        assert_eq!(languages, BTreeSet::from(["svelte".to_string()]));
    }

    #[test]
    fn resolve_languages_uses_union_fallback_when_default_omitted() {
        let config = ProjectActivationConfig {
            default_languages: None,
            contexts: vec![
                PathLanguageContext {
                    path_prefix: "backend/".to_string(),
                    languages: vec!["golang".to_string()],
                },
                PathLanguageContext {
                    path_prefix: "frontend/".to_string(),
                    languages: vec!["typescript".to_string(), "svelte".to_string()],
                },
            ],
        };

        let languages = config.resolve_languages(None).unwrap();
        assert_eq!(
            languages,
            BTreeSet::from(["golang".to_string(), "svelte".to_string(), "typescript".to_string()])
        );
    }

    #[test]
    fn resolve_languages_respects_empty_default_languages() {
        let config = ProjectActivationConfig {
            default_languages: Some(vec![]),
            contexts: vec![PathLanguageContext {
                path_prefix: "frontend/".to_string(),
                languages: vec!["typescript".to_string()],
            }],
        };

        assert!(config.resolve_languages(None).unwrap().is_empty());
    }

    #[test]
    fn resolve_languages_respects_explicit_defaults() {
        let config = ProjectActivationConfig {
            default_languages: Some(vec!["golang".to_string()]),
            contexts: vec![PathLanguageContext {
                path_prefix: "frontend/".to_string(),
                languages: vec!["typescript".to_string()],
            }],
        };

        assert_eq!(
            config.resolve_languages(None).unwrap(),
            BTreeSet::from(["golang".to_string()])
        );
    }
}

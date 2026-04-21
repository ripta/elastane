//! Starter templates for common tier hierarchy topologies.
//!
//! Templates are pure configuration — they produce a [`TierHierarchy`] and
//! [`TierConfigMap`] for common deployment patterns. They follow safe defaults
//! that the user can override or replace entirely.

use crate::{TierConfig, TierConfigMap, TierHierarchy, TierName};

/// A pre-built tier configuration for a common deployment topology.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StarterTemplate {
    /// Personal multi-project: `shared > language > project > user`
    Personal,
    /// Organizational multi-user: `org > team > repo > contributor`
    Organizational,
    /// Simple two-tier: `shared > private`
    Simple,
}

const ALL_TEMPLATES: &[StarterTemplate] = &[
    StarterTemplate::Personal,
    StarterTemplate::Organizational,
    StarterTemplate::Simple,
];

impl StarterTemplate {
    /// Returns all available starter templates.
    pub fn all() -> &'static [StarterTemplate] {
        ALL_TEMPLATES
    }

    /// Looks up a template by its CLI name. Case-insensitive.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "personal" => Some(Self::Personal),
            "organizational" => Some(Self::Organizational),
            "simple" => Some(Self::Simple),
            _ => None,
        }
    }

    /// Returns the CLI name for this template.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Personal => "personal",
            Self::Organizational => "organizational",
            Self::Simple => "simple",
        }
    }

    /// Returns a one-line description of this template.
    pub fn description(&self) -> &'static str {
        match self {
            Self::Personal => "Personal multi-project (shared > language > project > user)",
            Self::Organizational => "Organizational multi-user (org > team > repo > contributor)",
            Self::Simple => "Simple two-tier (shared > private)",
        }
    }

    /// Builds the tier hierarchy for this template.
    pub fn tier_hierarchy(&self) -> TierHierarchy {
        let names: &[&str] = match self {
            Self::Personal => &["shared", "language", "project", "user"],
            Self::Organizational => &["org", "team", "repo", "contributor"],
            Self::Simple => &["shared", "private"],
        };
        // All template tier names are valid by construction.
        let tiers = names
            .iter()
            .map(|n| TierName::new(*n).expect("template tier name is valid"))
            .collect();
        TierHierarchy::new(tiers).expect("template hierarchy is valid")
    }

    /// Builds the default per-tier consensus config for this template.
    ///
    /// All tiers use the default consensus threshold (K=2) unless overridden
    /// here. Currently no template overrides the default.
    pub fn tier_config_map(&self) -> TierConfigMap {
        let mut map = TierConfigMap::new();
        for tier in self.tier_hierarchy().tiers().iter().cloned() {
            map.insert(tier, TierConfig::default());
        }
        map
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_returns_three_templates() {
        assert_eq!(StarterTemplate::all().len(), 3);
    }

    #[test]
    fn from_name_round_trips() {
        for template in StarterTemplate::all() {
            let recovered = StarterTemplate::from_name(template.name());
            assert_eq!(recovered, Some(*template));
        }
    }

    #[test]
    fn from_name_case_insensitive() {
        assert_eq!(StarterTemplate::from_name("Personal"), Some(StarterTemplate::Personal));
        assert_eq!(StarterTemplate::from_name("SIMPLE"), Some(StarterTemplate::Simple));
    }

    #[test]
    fn from_name_unknown_returns_none() {
        assert_eq!(StarterTemplate::from_name("nonexistent"), None);
        assert_eq!(StarterTemplate::from_name(""), None);
    }

    #[test]
    fn each_template_produces_valid_hierarchy() {
        for template in StarterTemplate::all() {
            let h = template.tier_hierarchy();
            assert!(!h.is_empty(), "{} produced empty hierarchy", template.name());
        }
    }

    #[test]
    fn personal_template_tiers() {
        let h = StarterTemplate::Personal.tier_hierarchy();
        let names: Vec<&str> = h.tiers().iter().map(|t| t.as_str()).collect();
        assert_eq!(names, vec!["shared", "language", "project", "user"]);
    }

    #[test]
    fn organizational_template_tiers() {
        let h = StarterTemplate::Organizational.tier_hierarchy();
        let names: Vec<&str> = h.tiers().iter().map(|t| t.as_str()).collect();
        assert_eq!(names, vec!["org", "team", "repo", "contributor"]);
    }

    #[test]
    fn simple_template_tiers() {
        let h = StarterTemplate::Simple.tier_hierarchy();
        let names: Vec<&str> = h.tiers().iter().map(|t| t.as_str()).collect();
        assert_eq!(names, vec!["shared", "private"]);
    }

    #[test]
    fn templates_have_distinct_hierarchies() {
        let all = StarterTemplate::all();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(
                    a.tier_hierarchy(),
                    b.tier_hierarchy(),
                    "{} and {} should differ",
                    a.name(),
                    b.name()
                );
            }
        }
    }

    #[test]
    fn tier_config_map_has_entry_per_tier() {
        for template in StarterTemplate::all() {
            let h = template.tier_hierarchy();
            let map = template.tier_config_map();
            for tier in h.tiers() {
                let config = map.get(tier);
                assert_eq!(config.consensus_threshold, 2);
            }
        }
    }

    #[test]
    fn each_template_has_nonempty_description() {
        for template in StarterTemplate::all() {
            assert!(!template.description().is_empty());
        }
    }
}

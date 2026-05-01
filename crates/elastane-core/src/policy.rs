use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::{Error, LayerId, LayerRegistration, Result, TierHierarchy, TierName};

// ── Scope enums ──────────────────────────────────────────────────────

/// Controls which selector values a client may request during activation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ActivateScope {
    /// Requested selectors must be a subset of identity-derived selectors.
    #[default]
    Mapped,
    /// Any selector value is allowed regardless of identity mapping.
    All,
    /// Selector combinations validated against an explicit allow-list (future).
    Explicit,
}

impl fmt::Display for ActivateScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mapped => f.write_str("mapped"),
            Self::All => f.write_str("all"),
            Self::Explicit => f.write_str("explicit"),
        }
    }
}

impl FromStr for ActivateScope {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "mapped" => Ok(Self::Mapped),
            "all" => Ok(Self::All),
            "explicit" => Ok(Self::Explicit),
            _ => Err(Error::InvalidPolicyScope {
                field: "activate_scope".to_string(),
                value: s.to_string(),
            }),
        }
    }
}

/// Controls which layers are visible during reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReadScope {
    /// Only ancestor layers in the hierarchy chain.
    #[default]
    Ancestors,
    /// All layers regardless of hierarchy position.
    All,
    /// Explicit allow-list of readable tiers (future).
    Explicit,
}

impl fmt::Display for ReadScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ancestors => f.write_str("ancestors"),
            Self::All => f.write_str("all"),
            Self::Explicit => f.write_str("explicit"),
        }
    }
}

impl FromStr for ReadScope {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "ancestors" => Ok(Self::Ancestors),
            "all" => Ok(Self::All),
            "explicit" => Ok(Self::Explicit),
            _ => Err(Error::InvalidPolicyScope {
                field: "read_scope".to_string(),
                value: s.to_string(),
            }),
        }
    }
}

/// Controls which layers are writable.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WriteScope {
    /// Only the user's own layer (identity tier default).
    #[default]
    Own,
    /// Only service identities may write (ancestor tier default).
    ServiceOnly,
    /// Explicit allow-list of writable identities (future).
    Explicit,
}

impl fmt::Display for WriteScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Own => f.write_str("own"),
            Self::ServiceOnly => f.write_str("service-only"),
            Self::Explicit => f.write_str("explicit"),
        }
    }
}

impl FromStr for WriteScope {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self> {
        match s {
            "own" => Ok(Self::Own),
            "service-only" => Ok(Self::ServiceOnly),
            "explicit" => Ok(Self::Explicit),
            _ => Err(Error::InvalidPolicyScope {
                field: "write_scope".to_string(),
                value: s.to_string(),
            }),
        }
    }
}

// ── TierPolicy ───────────────────────────────────────────────────────

/// Per-tier authorization policy stored in `_registry.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TierPolicy {
    pub tier_name: TierName,
    pub activate_scope: ActivateScope,
    pub read_scope: ReadScope,
    pub write_scope: WriteScope,
}

// ── Default resolution ───────────────────────────────────────────────

/// Returns the effective policy for a tier, using an explicit policy if one
/// exists, otherwise computing defaults from the tier's position in the
/// hierarchy and the auth configuration.
///
/// Default rules:
/// - `activate_scope`: always `Mapped`
/// - `read_scope`: `Ancestors` when auth is enabled, `All` when not
/// - `write_scope`: `Own` if tier is the identity tier, `ServiceOnly` otherwise
pub fn resolve_effective_policy(
    tier_name: &TierName,
    explicit_policy: Option<&TierPolicy>,
    identity_tier: &TierName,
    auth_required: bool,
) -> TierPolicy {
    if let Some(policy) = explicit_policy {
        return policy.clone();
    }
    TierPolicy {
        tier_name: tier_name.clone(),
        activate_scope: ActivateScope::Mapped,
        read_scope: if auth_required {
            ReadScope::Ancestors
        } else {
            ReadScope::All
        },
        write_scope: if tier_name == identity_tier {
            WriteScope::Own
        } else {
            WriteScope::ServiceOnly
        },
    }
}

// ── Activation evaluation ────────────────────────────────────────────

/// Validates requested selectors against derived (identity-mapped) selectors
/// using the per-tier `activate_scope` policies.
///
/// For each key present in `requested_selectors`:
/// - Look up the tier whose name matches the key. If found, use its
///   `activate_scope`; otherwise default to `Mapped`.
/// - `Mapped`: requested values must be a subset of derived values.
/// - `All`: any requested value is allowed.
/// - `Explicit`: returns an error (not yet implemented).
///
/// Returns the merged selector map (derived ∪ validated requested) on success,
/// or an `ActivationPolicyViolation` error naming the disallowed selectors.
pub fn evaluate_activation_selectors(
    derived_selectors: &BTreeMap<String, BTreeSet<String>>,
    requested_selectors: &BTreeMap<String, BTreeSet<String>>,
    tier_policies: &HashMap<TierName, TierPolicy>,
    hierarchy: &TierHierarchy,
) -> Result<BTreeMap<String, BTreeSet<String>>> {
    let mut result = derived_selectors.clone();

    for (key, requested_values) in requested_selectors {
        // Determine the activate_scope for this key.
        let scope = tier_name_for_key(key, hierarchy)
            .and_then(|tn| tier_policies.get(&tn))
            .map(|p| p.activate_scope)
            .unwrap_or(ActivateScope::Mapped);

        match scope {
            ActivateScope::Mapped => {
                let derived_values = derived_selectors.get(key);
                let disallowed: BTreeSet<&String> = requested_values
                    .iter()
                    .filter(|v| {
                        derived_values
                            .map(|dv| !dv.contains(*v))
                            .unwrap_or(true)
                    })
                    .collect();

                if !disallowed.is_empty() {
                    let list: Vec<&str> = disallowed.iter().map(|s| s.as_str()).collect();
                    return Err(Error::ActivationPolicyViolation {
                        tier: key.clone(),
                        reason: format!(
                            "selector values not allowed under mapped scope: [{}]",
                            list.join(", ")
                        ),
                    });
                }

                // Requested is a valid subset of derived; derived already in result.
            }
            ActivateScope::All => {
                // Merge requested values into the result.
                result
                    .entry(key.clone())
                    .or_default()
                    .extend(requested_values.iter().cloned());
            }
            ActivateScope::Explicit => {
                return Err(Error::ActivationPolicyViolation {
                    tier: key.clone(),
                    reason: "explicit activate_scope is not yet implemented".to_string(),
                });
            }
        }
    }

    Ok(result)
}

// ── Read-scope filtering ────────────────────────────────────────────

/// Layers that passed read-scope filtering, paired with `(layer_id, reason)`
/// entries for layers that were excluded.
pub type ReadScopeFilterResult = (Vec<LayerRegistration>, Vec<(LayerId, String)>);

/// Filters a resolved active-layer set according to the identity tier's
/// `read_scope` policy.
///
/// `own_layer_id` is the layer that identity mapping resolved as the user's
/// writable layer (used to distinguish own vs peer layers at the same tier).
///
/// Returns the kept layers and a list of `(layer_id, reason)` pairs for
/// layers that were excluded.
///
/// The identity tier's effective read_scope determines visibility:
/// - `All`: all layers are kept.
/// - `Ancestors`: own layer plus all ancestor (more-authoritative) tiers
///   are kept; peer layers at the same tier are excluded.
/// - `Explicit`: returns an error (not yet implemented).
pub fn filter_layers_by_read_scope(
    active_layers: Vec<LayerRegistration>,
    identity_tier: &TierName,
    own_layer_id: Option<&LayerId>,
    tier_policies: &HashMap<TierName, TierPolicy>,
    hierarchy: &TierHierarchy,
    auth_required: bool,
) -> Result<ReadScopeFilterResult> {
    let effective = resolve_effective_policy(
        identity_tier,
        tier_policies.get(identity_tier),
        identity_tier,
        auth_required,
    );

    match effective.read_scope {
        ReadScope::All => Ok((active_layers, Vec::new())),
        ReadScope::Ancestors => {
            let identity_priority = hierarchy.priority_of(identity_tier);
            let mut kept = Vec::new();
            let mut filtered = Vec::new();

            for layer in active_layers {
                let layer_priority = hierarchy.priority_of(&layer.tier);
                match (layer_priority, identity_priority) {
                    (Some(lp), Some(ip)) => {
                        if lp.value() < ip.value() {
                            // Ancestor tier (more authoritative) — always keep.
                            kept.push(layer);
                        } else if lp.value() == ip.value() {
                            // Same tier — keep only the user's own layer.
                            if own_layer_id == Some(&layer.layer_id) {
                                kept.push(layer);
                            } else {
                                filtered.push((
                                    layer.layer_id.clone(),
                                    format!(
                                        "read_scope ancestors: peer layer at tier `{}`",
                                        layer.tier
                                    ),
                                ));
                            }
                        } else {
                            // Descendant tier — should not normally appear in an
                            // ancestor-scoped view, but keep for safety since
                            // activation already scoped it in.
                            kept.push(layer);
                        }
                    }
                    _ => {
                        // Tier not in hierarchy — keep for safety.
                        kept.push(layer);
                    }
                }
            }

            Ok((kept, filtered))
        }
        ReadScope::Explicit => Err(Error::ActivationPolicyViolation {
            tier: identity_tier.as_str().to_owned(),
            reason: "explicit read_scope is not yet implemented".to_string(),
        }),
    }
}

/// Returns the `TierName` in the hierarchy that matches the given selector key,
/// if any.
fn tier_name_for_key(key: &str, hierarchy: &TierHierarchy) -> Option<TierName> {
    hierarchy
        .iter()
        .find(|tn| tn.as_str() == key)
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tier(name: &str) -> TierName {
        TierName::new(name).unwrap()
    }

    fn hierarchy(names: &[&str]) -> TierHierarchy {
        let tiers: Vec<TierName> = names.iter().map(|n| tier(n)).collect();
        TierHierarchy::new(tiers).unwrap()
    }

    fn set(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|s| s.to_string()).collect()
    }

    // ── Enum defaults ────────────────────────────────────────────────

    #[test]
    fn activate_scope_default_is_mapped() {
        assert_eq!(ActivateScope::default(), ActivateScope::Mapped);
    }

    #[test]
    fn read_scope_default_is_ancestors() {
        assert_eq!(ReadScope::default(), ReadScope::Ancestors);
    }

    #[test]
    fn write_scope_default_is_own() {
        assert_eq!(WriteScope::default(), WriteScope::Own);
    }

    // ── Display / FromStr round-trips ────────────────────────────────

    #[test]
    fn activate_scope_display_fromstr() {
        for variant in [ActivateScope::Mapped, ActivateScope::All, ActivateScope::Explicit] {
            let s = variant.to_string();
            let parsed: ActivateScope = s.parse().unwrap();
            assert_eq!(parsed, variant);
        }
    }

    #[test]
    fn read_scope_display_fromstr() {
        for variant in [ReadScope::Ancestors, ReadScope::All, ReadScope::Explicit] {
            let s = variant.to_string();
            let parsed: ReadScope = s.parse().unwrap();
            assert_eq!(parsed, variant);
        }
    }

    #[test]
    fn write_scope_display_fromstr() {
        for variant in [WriteScope::Own, WriteScope::ServiceOnly, WriteScope::Explicit] {
            let s = variant.to_string();
            let parsed: WriteScope = s.parse().unwrap();
            assert_eq!(parsed, variant);
        }
    }

    #[test]
    fn invalid_scope_string_returns_error() {
        assert!(ActivateScope::from_str("bogus").is_err());
        assert!(ReadScope::from_str("bogus").is_err());
        assert!(WriteScope::from_str("bogus").is_err());
    }

    // ── resolve_effective_policy ─────────────────────────────────────

    #[test]
    fn explicit_policy_wins() {
        let explicit = TierPolicy {
            tier_name: tier("contributor"),
            activate_scope: ActivateScope::All,
            read_scope: ReadScope::All,
            write_scope: WriteScope::Explicit,
        };
        let result = resolve_effective_policy(
            &tier("contributor"),
            Some(&explicit),
            &tier("contributor"),
            true,
        );
        assert_eq!(result, explicit);
    }

    #[test]
    fn default_identity_tier_auth_enabled() {
        let result = resolve_effective_policy(
            &tier("contributor"),
            None,
            &tier("contributor"),
            true,
        );
        assert_eq!(result.activate_scope, ActivateScope::Mapped);
        assert_eq!(result.read_scope, ReadScope::Ancestors);
        assert_eq!(result.write_scope, WriteScope::Own);
    }

    #[test]
    fn default_ancestor_tier_auth_enabled() {
        let result = resolve_effective_policy(
            &tier("org"),
            None,
            &tier("contributor"),
            true,
        );
        assert_eq!(result.activate_scope, ActivateScope::Mapped);
        assert_eq!(result.read_scope, ReadScope::Ancestors);
        assert_eq!(result.write_scope, WriteScope::ServiceOnly);
    }

    #[test]
    fn default_auth_disabled() {
        let result = resolve_effective_policy(
            &tier("contributor"),
            None,
            &tier("contributor"),
            false,
        );
        assert_eq!(result.read_scope, ReadScope::All);
    }

    // ── evaluate_activation_selectors ────────────────────────────────

    #[test]
    fn mapped_subset_passes() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
            ("org".to_string(), set(&["acme"])),
        ]);
        let requested = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
        ]);
        let policies = HashMap::new(); // defaults to Mapped

        let result = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap();
        assert_eq!(result["contributor"], set(&["alice"]));
        assert_eq!(result["org"], set(&["acme"]));
    }

    #[test]
    fn mapped_superset_fails() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
        ]);
        let requested = BTreeMap::from([
            ("contributor".to_string(), set(&["alice", "bob"])),
        ]);
        let policies = HashMap::new();

        let err = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap_err();
        assert!(err.to_string().contains("bob"));
        assert!(err.to_string().contains("mapped scope"));
    }

    #[test]
    fn mapped_no_derived_for_key_fails() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::new();
        let requested = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
        ]);
        let policies = HashMap::new();

        let err = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap_err();
        assert!(err.to_string().contains("alice"));
    }

    #[test]
    fn all_scope_allows_anything() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
        ]);
        let requested = BTreeMap::from([
            ("contributor".to_string(), set(&["alice", "bob"])),
        ]);
        let mut policies = HashMap::new();
        policies.insert(
            tier("contributor"),
            TierPolicy {
                tier_name: tier("contributor"),
                activate_scope: ActivateScope::All,
                read_scope: ReadScope::default(),
                write_scope: WriteScope::default(),
            },
        );

        let result = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap();
        assert_eq!(result["contributor"], set(&["alice", "bob"]));
    }

    #[test]
    fn explicit_scope_returns_error() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
        ]);
        let requested = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
        ]);
        let mut policies = HashMap::new();
        policies.insert(
            tier("contributor"),
            TierPolicy {
                tier_name: tier("contributor"),
                activate_scope: ActivateScope::Explicit,
                read_scope: ReadScope::default(),
                write_scope: WriteScope::default(),
            },
        );

        let err = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap_err();
        assert!(err.to_string().contains("not yet implemented"));
    }

    #[test]
    fn mixed_tiers_different_scopes() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
            ("org".to_string(), set(&["acme"])),
        ]);
        let requested = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
            ("org".to_string(), set(&["acme", "other-org"])),
        ]);
        let mut policies = HashMap::new();
        // contributor: Mapped (default), org: All
        policies.insert(
            tier("org"),
            TierPolicy {
                tier_name: tier("org"),
                activate_scope: ActivateScope::All,
                read_scope: ReadScope::default(),
                write_scope: WriteScope::default(),
            },
        );

        let result = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap();
        assert_eq!(result["contributor"], set(&["alice"]));
        assert_eq!(result["org"], set(&["acme", "other-org"]));
    }

    #[test]
    fn empty_requested_passes() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
        ]);
        let requested = BTreeMap::new();
        let policies = HashMap::new();

        let result = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap();
        assert_eq!(result["contributor"], set(&["alice"]));
    }

    #[test]
    fn non_tier_key_defaults_to_mapped() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
            ("custom-key".to_string(), set(&["val1"])),
        ]);
        let requested = BTreeMap::from([
            ("custom-key".to_string(), set(&["val1", "val2"])),
        ]);
        let policies = HashMap::new();

        // "val2" is not in derived for "custom-key", so this should fail
        let err = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap_err();
        assert!(err.to_string().contains("val2"));
    }

    #[test]
    fn non_tier_key_subset_passes() {
        let h = hierarchy(&["org", "contributor"]);
        let derived = BTreeMap::from([
            ("contributor".to_string(), set(&["alice"])),
            ("custom-key".to_string(), set(&["val1", "val2"])),
        ]);
        let requested = BTreeMap::from([
            ("custom-key".to_string(), set(&["val1"])),
        ]);
        let policies = HashMap::new();

        let result = evaluate_activation_selectors(&derived, &requested, &policies, &h).unwrap();
        assert_eq!(result["custom-key"], set(&["val1", "val2"]));
    }

    // ── filter_layers_by_read_scope ─────────────────────────────────

    fn layer_reg(id: &str, tier_name: &str) -> LayerRegistration {
        LayerRegistration {
            layer_id: LayerId::new(id).unwrap(),
            name: id.to_string(),
            tier: tier(tier_name),
            created_at: 0,
            parent_layer_id: None,
            filename: format!("{id}.db"),
            selectors: Default::default(),
        }
    }

    #[test]
    fn read_scope_all_keeps_everything() {
        let h = hierarchy(&["shared", "user"]);
        let layers = vec![
            layer_reg("shared", "shared"),
            layer_reg("alice", "user"),
            layer_reg("bob", "user"),
        ];
        let own = LayerId::new("alice").unwrap();
        let mut policies = HashMap::new();
        policies.insert(
            tier("user"),
            TierPolicy {
                tier_name: tier("user"),
                activate_scope: ActivateScope::Mapped,
                read_scope: ReadScope::All,
                write_scope: WriteScope::Own,
            },
        );

        let (kept, filtered) =
            filter_layers_by_read_scope(layers, &tier("user"), Some(&own), &policies, &h, true)
                .unwrap();
        assert_eq!(kept.len(), 3);
        assert!(filtered.is_empty());
    }

    #[test]
    fn read_scope_ancestors_filters_peers() {
        let h = hierarchy(&["shared", "user"]);
        let layers = vec![
            layer_reg("shared", "shared"),
            layer_reg("alice", "user"),
            layer_reg("bob", "user"),
        ];
        let own = LayerId::new("alice").unwrap();
        let policies = HashMap::new(); // defaults: read_scope=Ancestors when auth enabled

        let (kept, filtered) =
            filter_layers_by_read_scope(layers, &tier("user"), Some(&own), &policies, &h, true)
                .unwrap();

        let kept_ids: Vec<&str> = kept.iter().map(|r| r.layer_id.as_str()).collect();
        assert!(kept_ids.contains(&"shared"), "ancestor should be kept");
        assert!(kept_ids.contains(&"alice"), "own layer should be kept");
        assert!(!kept_ids.contains(&"bob"), "peer should be filtered");

        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].0.as_str(), "bob");
    }

    #[test]
    fn read_scope_ancestors_no_auth_defaults_to_all() {
        let h = hierarchy(&["shared", "user"]);
        let layers = vec![
            layer_reg("shared", "shared"),
            layer_reg("alice", "user"),
            layer_reg("bob", "user"),
        ];
        let own = LayerId::new("alice").unwrap();
        let policies = HashMap::new(); // defaults: read_scope=All when auth disabled

        let (kept, filtered) =
            filter_layers_by_read_scope(layers, &tier("user"), Some(&own), &policies, &h, false)
                .unwrap();
        assert_eq!(kept.len(), 3);
        assert!(filtered.is_empty());
    }

    #[test]
    fn read_scope_explicit_returns_error() {
        let h = hierarchy(&["shared", "user"]);
        let layers = vec![layer_reg("alice", "user")];
        let own = LayerId::new("alice").unwrap();
        let mut policies = HashMap::new();
        policies.insert(
            tier("user"),
            TierPolicy {
                tier_name: tier("user"),
                activate_scope: ActivateScope::Mapped,
                read_scope: ReadScope::Explicit,
                write_scope: WriteScope::Own,
            },
        );

        let err =
            filter_layers_by_read_scope(layers, &tier("user"), Some(&own), &policies, &h, true)
                .unwrap_err();
        assert!(err.to_string().contains("not yet implemented"));
    }
}

use std::collections::HashMap;

use crate::{Error, LayerId, LayerRegistration, Result, TierHierarchy, TierName};

/// One root-to-leaf path through the layer tree.
///
/// Layers are ordered from the root (most-authoritative, index 0) to the
/// leaf (least-authoritative, last index). Every path has at least one
/// layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextPath {
    layers: Vec<LayerId>,
}

impl ContextPath {
    /// Returns the root (most-authoritative) layer ID.
    pub fn root(&self) -> &LayerId {
        self.layers.first().expect("ContextPath is never empty")
    }

    /// Returns the leaf (least-authoritative) layer ID.
    pub fn leaf(&self) -> &LayerId {
        self.layers.last().expect("ContextPath is never empty")
    }

    /// Returns the number of layers in the path.
    pub fn len(&self) -> usize {
        self.layers.len()
    }

    /// Returns whether the path is empty (always false after construction).
    pub fn is_empty(&self) -> bool {
        self.layers.is_empty()
    }

    /// Returns the ordered slice of layer IDs.
    pub fn layers(&self) -> &[LayerId] {
        &self.layers
    }

    /// Returns whether the path contains the given layer ID.
    pub fn contains(&self, id: &LayerId) -> bool {
        self.layers.iter().any(|l| l == id)
    }

    /// Returns the zero-based depth of the given layer in the path, or `None`
    /// if the layer is not in the path.
    pub fn depth_of(&self, id: &LayerId) -> Option<usize> {
        self.layers.iter().position(|l| l == id)
    }
}

/// Internal node in the context tree.
#[derive(Debug, Clone)]
struct ContextNode {
    layer_id: LayerId,
    tier: TierName,
    parent: Option<LayerId>,
    children: Vec<LayerId>,
}

/// The full tree of active layers, where branches share common prefixes.
///
/// Built from the output of [`resolve_activation()`](crate::resolve_activation)
/// using `parent_layer_id` links. The tree may be a forest (multiple roots)
/// when multiple root-tier layers are active.
#[derive(Debug, Clone)]
pub struct ContextTree {
    nodes: HashMap<LayerId, ContextNode>,
    roots: Vec<LayerId>,
}

impl ContextTree {
    /// Builds a context tree from resolved active layers and the tier hierarchy.
    ///
    /// Validates that every `parent_layer_id` reference points to a layer in
    /// the input set. Children within each node are sorted by tier priority
    /// (lower = more authoritative first), then by `LayerId` for determinism.
    pub fn build(layers: &[LayerRegistration], hierarchy: &TierHierarchy) -> Result<Self> {
        let by_id: HashMap<&str, &LayerRegistration> =
            layers.iter().map(|l| (l.layer_id.as_str(), l)).collect();

        // Build nodes, validating parent references.
        let mut nodes: HashMap<LayerId, ContextNode> = HashMap::with_capacity(layers.len());
        for reg in layers {
            if let Some(parent_id) = &reg.parent_layer_id {
                if !by_id.contains_key(parent_id.as_str()) {
                    return Err(Error::ContextTreeOrphan {
                        layer_id: reg.layer_id.to_string(),
                        parent_id: parent_id.to_string(),
                    });
                }
            }
            nodes.insert(
                reg.layer_id.clone(),
                ContextNode {
                    layer_id: reg.layer_id.clone(),
                    tier: reg.tier.clone(),
                    parent: reg.parent_layer_id.clone(),
                    children: Vec::new(),
                },
            );
        }

        // Populate children lists.
        let child_parent_pairs: Vec<(LayerId, LayerId)> = nodes
            .values()
            .filter_map(|n| n.parent.as_ref().map(|p| (n.layer_id.clone(), p.clone())))
            .collect();
        for (child_id, parent_id) in child_parent_pairs {
            if let Some(parent_node) = nodes.get_mut(&parent_id) {
                parent_node.children.push(child_id);
            }
        }

        // Pre-compute tier priorities for sorting.
        let priorities: HashMap<LayerId, i32> = nodes
            .values()
            .map(|n| {
                let pri = hierarchy.priority_of(&n.tier).map(|p| p.value()).unwrap_or(i32::MAX);
                (n.layer_id.clone(), pri)
            })
            .collect();

        // Sort children by tier priority then by LayerId.
        let layer_ids: Vec<LayerId> = nodes.keys().cloned().collect();
        for id in &layer_ids {
            let node = nodes.get_mut(id).unwrap();
            node.children.sort_by(|a, b| {
                let a_pri = priorities[a];
                let b_pri = priorities[b];
                a_pri.cmp(&b_pri).then_with(|| a.cmp(b))
            });
        }

        // Identify roots.
        let mut roots: Vec<LayerId> = nodes
            .values()
            .filter(|n| n.parent.is_none())
            .map(|n| n.layer_id.clone())
            .collect();
        roots.sort_by(|a, b| {
            let a_tier = &nodes[a].tier;
            let b_tier = &nodes[b].tier;
            let a_pri = hierarchy.priority_of(a_tier).map(|p| p.value()).unwrap_or(i32::MAX);
            let b_pri = hierarchy.priority_of(b_tier).map(|p| p.value()).unwrap_or(i32::MAX);
            a_pri.cmp(&b_pri).then_with(|| a.cmp(b))
        });

        Ok(Self { nodes, roots })
    }

    /// Returns all root-to-leaf paths. A leaf is any node with no children.
    ///
    /// If the tree is empty, returns an empty vec.
    pub fn paths(&self) -> Vec<ContextPath> {
        let mut result = Vec::new();
        let mut stack: Vec<LayerId> = Vec::new();
        for root in &self.roots {
            self.collect_paths(root, &mut stack, &mut result);
        }
        result
    }

    fn collect_paths(&self, id: &LayerId, stack: &mut Vec<LayerId>, result: &mut Vec<ContextPath>) {
        stack.push(id.clone());
        let node = &self.nodes[id];
        if node.children.is_empty() {
            result.push(ContextPath {
                layers: stack.clone(),
            });
        } else {
            for child in &node.children {
                self.collect_paths(child, stack, result);
            }
        }
        stack.pop();
    }

    /// Returns the path from root to the given layer.
    pub fn path_to(&self, id: &LayerId) -> Result<ContextPath> {
        if !self.nodes.contains_key(id) {
            return Err(Error::LayerNotInContextTree {
                id: id.to_string(),
            });
        }
        let mut layers = Vec::new();
        let mut current = id.clone();
        loop {
            layers.push(current.clone());
            match &self.nodes[&current].parent {
                Some(parent) => current = parent.clone(),
                None => break,
            }
        }
        layers.reverse();
        Ok(ContextPath { layers })
    }

    /// Finds the nearest (deepest) common ancestor of the given layers.
    ///
    /// Returns `None` if the layers share no common ancestor (different root
    /// subtrees). Returns the layer itself when called with a single layer.
    pub fn nearest_common_ancestor(&self, ids: &[&LayerId]) -> Result<Option<LayerId>> {
        if ids.is_empty() {
            return Ok(None);
        }
        // Build ancestor chain (root-to-node) for the first layer.
        let first_path = self.path_to(ids[0])?;
        let mut common: Vec<&LayerId> = first_path.layers().iter().collect();

        // Intersect with each subsequent layer's ancestor chain.
        for &id in &ids[1..] {
            let path = self.path_to(id)?;
            let path_layers: Vec<&LayerId> = path.layers().iter().collect();
            let shared_len = common
                .iter()
                .zip(path_layers.iter())
                .take_while(|(a, b)| a == b)
                .count();
            common.truncate(shared_len);
            if common.is_empty() {
                return Ok(None);
            }
        }

        Ok(common.last().map(|id| (*id).clone()))
    }

    /// Returns layers sharing the same parent as the given layer, excluding the
    /// given layer itself. For root layers, returns other root layers.
    pub fn siblings(&self, id: &LayerId) -> Result<Vec<LayerId>> {
        let node = self
            .nodes
            .get(id)
            .ok_or_else(|| Error::LayerNotInContextTree {
                id: id.to_string(),
            })?;

        let sibling_source = match &node.parent {
            Some(parent_id) => &self.nodes[parent_id].children,
            None => &self.roots,
        };

        Ok(sibling_source
            .iter()
            .filter(|s| *s != id)
            .cloned()
            .collect())
    }

    /// Returns the direct children of the given layer.
    pub fn children_of(&self, id: &LayerId) -> Result<Vec<LayerId>> {
        let node = self
            .nodes
            .get(id)
            .ok_or_else(|| Error::LayerNotInContextTree {
                id: id.to_string(),
            })?;
        Ok(node.children.clone())
    }

    /// Returns whether the tree contains the given layer.
    pub fn contains(&self, id: &LayerId) -> bool {
        self.nodes.contains_key(id)
    }

    /// Returns the root layer IDs.
    pub fn roots(&self) -> &[LayerId] {
        &self.roots
    }

    /// Returns the total number of layers in the tree.
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Returns whether the tree is empty.
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Returns the tier of the given layer.
    pub fn tier_of(&self, id: &LayerId) -> Result<&TierName> {
        let node = self
            .nodes
            .get(id)
            .ok_or_else(|| Error::LayerNotInContextTree {
                id: id.to_string(),
            })?;
        Ok(&node.tier)
    }

    /// Returns the parent of the given layer, or `None` for root layers.
    pub fn parent_of(&self, id: &LayerId) -> Result<Option<&LayerId>> {
        let node = self
            .nodes
            .get(id)
            .ok_or_else(|| Error::LayerNotInContextTree {
                id: id.to_string(),
            })?;
        Ok(node.parent.as_ref())
    }

    /// Returns whether the given layer is a leaf (no children).
    pub fn is_leaf(&self, id: &LayerId) -> Result<bool> {
        let node = self
            .nodes
            .get(id)
            .ok_or_else(|| Error::LayerNotInContextTree {
                id: id.to_string(),
            })?;
        Ok(node.children.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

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
            .collect::<BTreeMap<_, _>>();

        LayerRegistration {
            layer_id: LayerId::new(id).unwrap(),
            name: id.to_string(),
            tier: tier(tier_name),
            created_at: 1,
            parent_layer_id: parent.map(|v| LayerId::new(v).unwrap()),
            filename: format!("{id}.db"),
            selectors,
        }
    }

    fn lid(id: &str) -> LayerId {
        LayerId::new(id).unwrap()
    }

    // --- ContextPath ---

    #[test]
    fn context_path_accessors() {
        let path = ContextPath {
            layers: vec![lid("a"), lid("b"), lid("c")],
        };
        assert_eq!(path.root(), &lid("a"));
        assert_eq!(path.leaf(), &lid("c"));
        assert_eq!(path.len(), 3);
        assert!(!path.is_empty());
        assert_eq!(path.layers(), &[lid("a"), lid("b"), lid("c")]);
        assert!(path.contains(&lid("b")));
        assert!(!path.contains(&lid("z")));
        assert_eq!(path.depth_of(&lid("a")), Some(0));
        assert_eq!(path.depth_of(&lid("c")), Some(2));
        assert_eq!(path.depth_of(&lid("z")), None);
    }

    // --- ContextTree::build ---

    #[test]
    fn build_single_root_no_children() {
        let layers = vec![layer("shared", "shared", None, &[])];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared"])).unwrap();
        assert_eq!(tree.len(), 1);
        assert_eq!(tree.roots(), &[lid("shared")]);
        let paths = tree.paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(paths[0].layers(), &[lid("shared")]);
    }

    #[test]
    fn build_linear_chain() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
            layer("team-foo", "team", Some("golang"), &[("team", "foo")]),
            layer("bob", "user", Some("team-foo"), &[("user", "bob")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language", "team", "user"])).unwrap();
        assert_eq!(tree.len(), 4);
        let paths = tree.paths();
        assert_eq!(paths.len(), 1);
        assert_eq!(
            paths[0].layers(),
            &[lid("shared"), lid("golang"), lid("team-foo"), lid("bob")]
        );
    }

    #[test]
    fn build_branching_tree() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
            layer("team-foo", "team", Some("golang"), &[("team", "foo")]),
            layer("team-bar", "team", Some("golang"), &[("team", "bar")]),
            layer("bob", "user", Some("team-foo"), &[("user", "bob")]),
            layer("alice", "user", Some("team-foo"), &[("user", "alice")]),
            layer("charlie", "user", Some("team-bar"), &[("user", "charlie")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language", "team", "user"])).unwrap();
        assert_eq!(tree.len(), 7);
        let paths = tree.paths();
        assert_eq!(paths.len(), 3);
        // Children sorted by tier priority then LayerId, so team-bar < team-foo,
        // and alice < bob.
        assert_eq!(
            paths[0].layers(),
            &[lid("shared"), lid("golang"), lid("team-bar"), lid("charlie")]
        );
        assert_eq!(
            paths[1].layers(),
            &[lid("shared"), lid("golang"), lid("team-foo"), lid("alice")]
        );
        assert_eq!(
            paths[2].layers(),
            &[lid("shared"), lid("golang"), lid("team-foo"), lid("bob")]
        );
    }

    #[test]
    fn build_forest() {
        let layers = vec![
            layer("root-a", "shared", None, &[]),
            layer("root-b", "shared", None, &[]),
            layer("child-a", "language", Some("root-a"), &[("language", "go")]),
            layer("child-b", "language", Some("root-b"), &[("language", "ts")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        assert_eq!(tree.roots().len(), 2);
        let paths = tree.paths();
        assert_eq!(paths.len(), 2);
    }

    #[test]
    fn build_empty_layers() {
        let tree = ContextTree::build(&[], &hierarchy(&["shared"])).unwrap();
        assert!(tree.is_empty());
        assert!(tree.roots().is_empty());
        assert!(tree.paths().is_empty());
    }

    #[test]
    fn build_rejects_orphan_parent() {
        let layers = vec![
            layer("bob", "user", Some("missing-parent"), &[("user", "bob")]),
        ];
        let err = ContextTree::build(&layers, &hierarchy(&["user"])).unwrap_err();
        assert!(matches!(err, Error::ContextTreeOrphan { .. }));
    }

    // --- path_to ---

    #[test]
    fn path_to_leaf() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
            layer("bob", "user", Some("golang"), &[("user", "bob")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language", "user"])).unwrap();
        let path = tree.path_to(&lid("bob")).unwrap();
        assert_eq!(path.layers(), &[lid("shared"), lid("golang"), lid("bob")]);
    }

    #[test]
    fn path_to_root() {
        let layers = vec![layer("shared", "shared", None, &[])];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared"])).unwrap();
        let path = tree.path_to(&lid("shared")).unwrap();
        assert_eq!(path.layers(), &[lid("shared")]);
    }

    #[test]
    fn path_to_unknown_layer_errors() {
        let tree = ContextTree::build(&[], &hierarchy(&["shared"])).unwrap();
        let err = tree.path_to(&lid("missing")).unwrap_err();
        assert!(matches!(err, Error::LayerNotInContextTree { .. }));
    }

    // --- nearest_common_ancestor ---

    #[test]
    fn nca_of_siblings() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("team-foo", "team", Some("shared"), &[("team", "foo")]),
            layer("bob", "user", Some("team-foo"), &[("user", "bob")]),
            layer("alice", "user", Some("team-foo"), &[("user", "alice")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "team", "user"])).unwrap();
        let nca = tree
            .nearest_common_ancestor(&[&lid("bob"), &lid("alice")])
            .unwrap();
        assert_eq!(nca, Some(lid("team-foo")));
    }

    #[test]
    fn nca_of_same_layer() {
        let layers = vec![layer("shared", "shared", None, &[])];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared"])).unwrap();
        let nca = tree
            .nearest_common_ancestor(&[&lid("shared"), &lid("shared")])
            .unwrap();
        assert_eq!(nca, Some(lid("shared")));
    }

    #[test]
    fn nca_across_branches() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
            layer("team-foo", "team", Some("golang"), &[("team", "foo")]),
            layer("team-bar", "team", Some("golang"), &[("team", "bar")]),
            layer("bob", "user", Some("team-foo"), &[("user", "bob")]),
            layer("charlie", "user", Some("team-bar"), &[("user", "charlie")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language", "team", "user"])).unwrap();
        let nca = tree
            .nearest_common_ancestor(&[&lid("bob"), &lid("charlie")])
            .unwrap();
        assert_eq!(nca, Some(lid("golang")));
    }

    #[test]
    fn nca_of_unrelated_roots() {
        let layers = vec![
            layer("root-a", "shared", None, &[]),
            layer("root-b", "shared", None, &[]),
            layer("child-a", "language", Some("root-a"), &[("language", "go")]),
            layer("child-b", "language", Some("root-b"), &[("language", "ts")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        let nca = tree
            .nearest_common_ancestor(&[&lid("child-a"), &lid("child-b")])
            .unwrap();
        assert_eq!(nca, None);
    }

    #[test]
    fn nca_of_empty_slice() {
        let tree = ContextTree::build(&[], &hierarchy(&["shared"])).unwrap();
        let nca = tree.nearest_common_ancestor(&[]).unwrap();
        assert_eq!(nca, None);
    }

    #[test]
    fn nca_with_unknown_layer_errors() {
        let tree = ContextTree::build(&[], &hierarchy(&["shared"])).unwrap();
        let err = tree
            .nearest_common_ancestor(&[&lid("missing")])
            .unwrap_err();
        assert!(matches!(err, Error::LayerNotInContextTree { .. }));
    }

    // --- siblings ---

    #[test]
    fn siblings_of_user_layers() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("team-foo", "team", Some("shared"), &[("team", "foo")]),
            layer("alice", "user", Some("team-foo"), &[("user", "alice")]),
            layer("bob", "user", Some("team-foo"), &[("user", "bob")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "team", "user"])).unwrap();
        let siblings = tree.siblings(&lid("alice")).unwrap();
        assert_eq!(siblings, vec![lid("bob")]);
    }

    #[test]
    fn siblings_of_root_layers() {
        let layers = vec![
            layer("root-a", "shared", None, &[]),
            layer("root-b", "shared", None, &[]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared"])).unwrap();
        let siblings = tree.siblings(&lid("root-a")).unwrap();
        assert_eq!(siblings, vec![lid("root-b")]);
    }

    #[test]
    fn siblings_of_only_child() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        let siblings = tree.siblings(&lid("golang")).unwrap();
        assert!(siblings.is_empty());
    }

    #[test]
    fn siblings_of_unknown_layer_errors() {
        let tree = ContextTree::build(&[], &hierarchy(&["shared"])).unwrap();
        let err = tree.siblings(&lid("missing")).unwrap_err();
        assert!(matches!(err, Error::LayerNotInContextTree { .. }));
    }

    // --- children_of ---

    #[test]
    fn children_of_node() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
            layer("typescript", "language", Some("shared"), &[("language", "typescript")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        let children = tree.children_of(&lid("shared")).unwrap();
        assert_eq!(children, vec![lid("golang"), lid("typescript")]);
    }

    #[test]
    fn children_of_leaf() {
        let layers = vec![layer("shared", "shared", None, &[])];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared"])).unwrap();
        let children = tree.children_of(&lid("shared")).unwrap();
        assert!(children.is_empty());
    }

    #[test]
    fn children_of_unknown_layer_errors() {
        let tree = ContextTree::build(&[], &hierarchy(&["shared"])).unwrap();
        let err = tree.children_of(&lid("missing")).unwrap_err();
        assert!(matches!(err, Error::LayerNotInContextTree { .. }));
    }

    // --- inspection ---

    #[test]
    fn is_leaf_for_leaf_and_internal_nodes() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        assert!(!tree.is_leaf(&lid("shared")).unwrap());
        assert!(tree.is_leaf(&lid("golang")).unwrap());
    }

    #[test]
    fn tier_of_returns_correct_tier() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        assert_eq!(tree.tier_of(&lid("shared")).unwrap(), &tier("shared"));
        assert_eq!(tree.tier_of(&lid("golang")).unwrap(), &tier("language"));
    }

    #[test]
    fn parent_of_root_is_none() {
        let layers = vec![layer("shared", "shared", None, &[])];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared"])).unwrap();
        assert_eq!(tree.parent_of(&lid("shared")).unwrap(), None);
    }

    #[test]
    fn parent_of_child_is_correct() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        assert_eq!(tree.parent_of(&lid("golang")).unwrap(), Some(&lid("shared")));
    }

    #[test]
    fn contains_and_len() {
        let layers = vec![
            layer("shared", "shared", None, &[]),
            layer("golang", "language", Some("shared"), &[("language", "golang")]),
        ];
        let tree = ContextTree::build(&layers, &hierarchy(&["shared", "language"])).unwrap();
        assert!(tree.contains(&lid("shared")));
        assert!(tree.contains(&lid("golang")));
        assert!(!tree.contains(&lid("missing")));
        assert_eq!(tree.len(), 2);
        assert!(!tree.is_empty());
    }
}

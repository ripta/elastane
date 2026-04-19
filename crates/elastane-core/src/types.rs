use std::collections::HashMap;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use grafeo::Value;

use crate::Error;

/// Unique identifier for a layer. Also serves as the Grafeo named-graph name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LayerId(String);

impl LayerId {
    /// Creates a new `LayerId`, rejecting empty strings.
    pub fn new(id: impl Into<String>) -> crate::Result<Self> {
        let id = id.into();
        if id.is_empty() {
            return Err(Error::InvalidLayerId {
                id,
                reason: "layer ID must not be empty".to_string(),
            });
        }
        Ok(Self(id))
    }

    /// Returns the layer ID as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for LayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for LayerId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// Layer priority for conflict resolution. Lower values indicate higher priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Priority(i32);

impl Priority {
    /// Creates a new priority value.
    pub const fn new(value: i32) -> Self {
        Self(value)
    }

    /// Returns the underlying priority value.
    pub const fn value(&self) -> i32 {
        self.0
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Tracks the origin and transfer history of an entity across layers.
#[derive(Debug, Clone, PartialEq)]
pub struct Provenance {
    /// The layer this entity was originally created in.
    pub origin_layer: LayerId,
    /// Who created this entity.
    pub created_by: String,
    /// When this entity was created (UTC milliseconds since Unix epoch).
    pub created_at: i64,
    /// If promoted, which layer it came from.
    pub promoted_from: Option<LayerId>,
    /// If promoted, who performed the promotion.
    pub promoted_by: Option<String>,
    /// If demoted, which layer it came from.
    pub demoted_from: Option<LayerId>,
    /// If demoted, who performed the demotion.
    pub demoted_by: Option<String>,
    /// When the transfer (promotion or demotion) occurred.
    pub transferred_at: Option<i64>,
    /// Layers that agreed during consensus-driven promotion.
    pub agreeing_layers: Vec<LayerId>,
    /// Layers that dissented during consensus-driven promotion.
    pub dissenting_layers: Vec<LayerId>,
}

impl Provenance {
    /// Creates a new provenance record with no transfer history.
    pub fn new(origin_layer: LayerId, created_by: impl Into<String>, created_at: i64) -> Self {
        Self {
            origin_layer,
            created_by: created_by.into(),
            created_at,
            promoted_from: None,
            promoted_by: None,
            demoted_from: None,
            demoted_by: None,
            transferred_at: None,
            agreeing_layers: Vec::new(),
            dissenting_layers: Vec::new(),
        }
    }
}

/// A user-provided conflict resolution function.
pub type ConflictResolver = Arc<dyn Fn(&[LayeredEntity]) -> LayeredEntity + Send + Sync>;

/// Policy for resolving conflicts when the same entity exists in multiple layers.
pub enum ConflictPolicy {
    /// Return the entity from the highest-priority (lowest value) layer.
    HigherPriorityWins,
    /// Return the entity with the most recent `updated_at` timestamp.
    MostRecentWins,
    /// Return all versions, each tagged with its source layer.
    ReturnAll,
    /// Call a user-provided function to resolve conflicts.
    Custom(ConflictResolver),
}

#[allow(clippy::derivable_impls)]
impl Default for ConflictPolicy {
    fn default() -> Self {
        Self::HigherPriorityWins
    }
}

impl Clone for ConflictPolicy {
    fn clone(&self) -> Self {
        match self {
            Self::HigherPriorityWins => Self::HigherPriorityWins,
            Self::MostRecentWins => Self::MostRecentWins,
            Self::ReturnAll => Self::ReturnAll,
            Self::Custom(f) => Self::Custom(Arc::clone(f)),
        }
    }
}

impl fmt::Debug for ConflictPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HigherPriorityWins => write!(f, "HigherPriorityWins"),
            Self::MostRecentWins => write!(f, "MostRecentWins"),
            Self::ReturnAll => write!(f, "ReturnAll"),
            Self::Custom(_) => write!(f, "Custom(<closure>)"),
        }
    }
}

impl PartialEq for ConflictPolicy {
    fn eq(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::HigherPriorityWins, Self::HigherPriorityWins)
                | (Self::MostRecentWins, Self::MostRecentWins)
                | (Self::ReturnAll, Self::ReturnAll)
        )
    }
}

impl Eq for ConflictPolicy {}

impl Hash for ConflictPolicy {
    fn hash<H: Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
    }
}

/// A single outgoing edge within a [`Subgraph`].
#[derive(Debug, Clone, PartialEq)]
pub struct SubgraphEdge {
    /// The canonical ID of the target node.
    pub target_canonical_id: String,
    /// The edge type (relationship label).
    pub edge_type: String,
    /// Edge properties.
    pub properties: HashMap<String, Value>,
}

/// A portable representation of a node, its properties, and its immediate
/// outgoing edges. Used as the transfer unit for promotion and demotion.
#[derive(Debug, Clone, PartialEq)]
pub struct Subgraph {
    /// The canonical ID of the node.
    pub canonical_id: String,
    /// The node's label.
    pub label: String,
    /// Node properties (excludes `canonical_id`, which is stored separately).
    pub properties: HashMap<String, Value>,
    /// Outgoing edges from this node.
    pub edges: Vec<SubgraphEdge>,
}

/// A single search result from vector, text, or hybrid search.
///
/// Score semantics differ by search type: distance for vector search,
/// BM25 score for text search, fused score for hybrid search. Scores
/// are not normalized across search types.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchHit {
    /// The canonical ID of the matched node, if present.
    pub canonical_id: Option<String>,
    /// The Grafeo node ID of the matched node.
    pub node_id: grafeo::NodeId,
    /// The relevance/similarity score.
    pub score: f64,
    /// The node's label.
    pub label: String,
    /// The node's properties.
    pub properties: HashMap<String, Value>,
}

/// Parameters for a vector similarity search.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorQuery {
    /// The property containing the vector index.
    pub property: String,
    /// The query vector to search for similar vectors.
    pub query_vector: Vec<f32>,
    /// Optional HNSW ef parameter for search quality.
    pub ef: Option<usize>,
    /// Optional property filters to narrow the search.
    pub filters: Option<HashMap<String, Value>>,
}

/// Parameters for a text (BM25) search.
#[derive(Debug, Clone, PartialEq)]
pub struct TextQuery {
    /// The property containing the text index.
    pub property: String,
    /// The query text to search for.
    pub query_text: String,
}

/// Policy for fusing search results across layers and search types.
///
/// Determines how per-layer result lists are combined into a single ranked
/// result set during stage-2 (cross-layer) fusion.
pub enum RankingPolicy {
    /// Reciprocal Rank Fusion across layers. Each layer's result list is a
    /// source. Entities appearing in multiple layers get boosted.
    /// Deduplicates by `canonical_id`, keeping the highest-fused-score version.
    Rrf { k: usize },

    /// Weighted fusion across layers. Each layer's scores are normalized to
    /// \[0, 1\], then weighted by layer priority. The highest-priority layer
    /// gets `base_weight`; remaining weight is distributed proportionally.
    PriorityWeighted { base_weight: f64 },

    /// Pure relevance ranking. Scores normalized per-layer, sorted together.
    /// Layer priority is ignored. Deduplicates by `canonical_id`, keeping the
    /// highest-scoring version.
    RelevanceOnly,

    /// Backward compatibility fallback using conflict policy dedup semantics.
    ConflictPolicy(ConflictPolicy),
}

impl Default for RankingPolicy {
    fn default() -> Self {
        Self::Rrf { k: 60 }
    }
}

impl Clone for RankingPolicy {
    fn clone(&self) -> Self {
        match self {
            Self::Rrf { k } => Self::Rrf { k: *k },
            Self::PriorityWeighted { base_weight } => Self::PriorityWeighted {
                base_weight: *base_weight,
            },
            Self::RelevanceOnly => Self::RelevanceOnly,
            Self::ConflictPolicy(p) => Self::ConflictPolicy(p.clone()),
        }
    }
}

impl fmt::Debug for RankingPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rrf { k } => f.debug_struct("Rrf").field("k", k).finish(),
            Self::PriorityWeighted { base_weight } => f
                .debug_struct("PriorityWeighted")
                .field("base_weight", base_weight)
                .finish(),
            Self::RelevanceOnly => write!(f, "RelevanceOnly"),
            Self::ConflictPolicy(p) => f.debug_tuple("ConflictPolicy").field(p).finish(),
        }
    }
}

impl PartialEq for RankingPolicy {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Rrf { k: a }, Self::Rrf { k: b }) => a == b,
            (Self::PriorityWeighted { base_weight: a }, Self::PriorityWeighted { base_weight: b }) => a == b,
            (Self::RelevanceOnly, Self::RelevanceOnly) => true,
            (Self::ConflictPolicy(a), Self::ConflictPolicy(b)) => a == b,
            _ => false,
        }
    }
}

/// Policy for fusing text and vector results within a single layer (stage-1).
///
/// Only takes effect for hybrid searches (both `vector` and `text` set).
/// When only one search type is active, this is silently ignored.
pub enum PerLayerFusion {
    /// Reciprocal Rank Fusion. Text and vector result lists are fused using
    /// RRF with the given `k` parameter.
    Rrf { k: usize },

    /// Weighted fusion. Text and vector scores are normalized and combined
    /// using the given weights.
    Weighted { text_weight: f64, vector_weight: f64 },
}

impl Clone for PerLayerFusion {
    fn clone(&self) -> Self {
        match self {
            Self::Rrf { k } => Self::Rrf { k: *k },
            Self::Weighted {
                text_weight,
                vector_weight,
            } => Self::Weighted {
                text_weight: *text_weight,
                vector_weight: *vector_weight,
            },
        }
    }
}

impl fmt::Debug for PerLayerFusion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rrf { k } => f.debug_struct("Rrf").field("k", k).finish(),
            Self::Weighted {
                text_weight,
                vector_weight,
            } => f
                .debug_struct("Weighted")
                .field("text_weight", text_weight)
                .field("vector_weight", vector_weight)
                .finish(),
        }
    }
}

impl PartialEq for PerLayerFusion {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Rrf { k: a }, Self::Rrf { k: b }) => a == b,
            (
                Self::Weighted {
                    text_weight: tw_a,
                    vector_weight: vw_a,
                },
                Self::Weighted {
                    text_weight: tw_b,
                    vector_weight: vw_b,
                },
            ) => tw_a == tw_b && vw_a == vw_b,
            _ => false,
        }
    }
}

/// A composable search request specifying what to search and how to rank.
///
/// At least one of `vector` or `text` must be set. When both are set, the
/// search is hybrid: each layer runs both searches internally and fuses them
/// before cross-layer ranking.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchRequest {
    /// Label to search (e.g., "Memory", "Fact").
    pub label: String,
    /// Optional vector similarity query.
    pub vector: Option<VectorQuery>,
    /// Optional text (BM25) query.
    pub text: Option<TextQuery>,
    /// Maximum results to return.
    pub k: usize,
    /// How to fuse results across layers (stage-2).
    pub ranking: RankingPolicy,
    /// How to fuse text and vector results within each layer (stage-1).
    /// `None` uses the default (RRF k=60). Silently ignored for non-hybrid searches.
    pub per_layer_fusion: Option<PerLayerFusion>,
}

/// A single search result with cross-layer fused score and source layer info.
///
/// Unlike [`SearchHit`], the `score` is always the fused score (not a raw
/// per-index score), so it is comparable across all hits in the result set.
#[derive(Debug, Clone, PartialEq)]
pub struct RankedHit {
    /// The canonical ID of the matched node, if present.
    pub canonical_id: Option<String>,
    /// The Grafeo node ID of the matched node.
    pub node_id: grafeo::NodeId,
    /// The fused relevance score, comparable across all hits.
    pub score: f64,
    /// The node's label.
    pub label: String,
    /// The node's properties.
    pub properties: HashMap<String, Value>,
    /// The layer this hit came from.
    pub source_layer: LayerId,
    /// The priority of the source layer.
    pub source_priority: Priority,
}

/// Result of importing a [`Subgraph`] into a layer.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportResult {
    /// The canonical ID of the imported node.
    pub canonical_id: String,
    /// Number of edges successfully imported.
    pub edges_imported: usize,
    /// Edges dropped because their target canonical IDs were not found in the
    /// destination layer. Each entry is `(target_canonical_id, edge_type)`.
    pub dropped_edges: Vec<(String, String)>,
}

/// A single result row from a federated query, annotated with its source layer.
#[derive(Debug, Clone, PartialEq)]
pub struct LayeredEntity {
    /// The layer this row came from.
    pub layer: LayerId,
    /// The priority of the source layer.
    pub priority: Priority,
    /// The row values (column order matches [`LayeredQueryResult::columns`]).
    pub row: Vec<Value>,
}

/// A single layer-local candidate for consensus evaluation.
///
/// Produced by scanning user layers for one `canonical_id`. The properties
/// match the exported node properties for that layer and therefore exclude the
/// top-level `canonical_id` field.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsensusCandidate {
    /// The layer the candidate was found in.
    pub layer: LayerId,
    /// The priority of the source layer.
    pub priority: Priority,
    /// The canonical ID shared by all candidates in the scan.
    pub canonical_id: String,
    /// The node label in the source layer.
    pub label: String,
    /// Node properties exported from the source layer.
    pub properties: HashMap<String, Value>,
}

/// Configuration for consensus quorum evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsensusConfig {
    /// Minimum number of agreeing layers required to form consensus.
    pub quorum_k: usize,
    /// Minimum number of matching layers required before consensus is evaluated.
    pub min_layers: usize,
}

impl Default for ConsensusConfig {
    fn default() -> Self {
        Self {
            quorum_k: 3,
            min_layers: 3,
        }
    }
}

/// The outcome of evaluating consensus for a single canonical ID.
#[derive(Debug, Clone, PartialEq)]
pub struct ConsensusDecision {
    /// The canonical ID that was evaluated.
    pub canonical_id: String,
    /// The total number of matching user layers that contained the entity.
    pub total_layers: usize,
    /// The quorum threshold used for evaluation.
    pub quorum_k: usize,
    /// The minimum layer count required before quorum is considered.
    pub min_layers: usize,
    /// Whether the winning agreement group satisfied the configured quorum.
    pub quorum_met: bool,
    /// The label shared by the winning agreement group, if any candidates existed.
    pub label: Option<String>,
    /// The normalized properties for the winning agreement group when quorum is met.
    pub properties: Option<HashMap<String, Value>>,
    /// The layers that belong to the winning agreement group.
    pub agreeing_layers: Vec<LayerId>,
    /// The layers that disagree with the winning agreement group when quorum is met.
    pub dissenting_layers: Vec<LayerId>,
}

/// A group of layers that agree on the same label and normalized properties
/// for a single `canonical_id`.
///
/// Produced by [`ConflictReport`] to expose all agreement groups, not just the
/// deterministic winner.
#[derive(Debug, Clone, PartialEq)]
pub struct AgreementGroup {
    /// The node label shared by all members of this group.
    pub label: String,
    /// The normalized properties shared by all members (system fields excluded).
    pub properties: HashMap<String, Value>,
    /// The layers in this group, ordered by priority (highest first).
    pub layers: Vec<LayerId>,
    /// Number of layers in this group.
    pub layer_count: usize,
    /// Whether this group is the deterministic winner.
    pub is_winner: bool,
}

/// A structured conflict report for a single `canonical_id` across all
/// non-shared layers.
///
/// Unlike [`ConsensusDecision`], which only exposes the winning group and
/// dissenting layer IDs, a `ConflictReport` breaks down every agreement group
/// with its label, normalized properties, and member layers. This enables
/// callers to answer "what does each faction believe?"
#[derive(Debug, Clone, PartialEq)]
pub struct ConflictReport {
    /// The canonical ID that was evaluated.
    pub canonical_id: String,
    /// Total user layers that contained the entity.
    pub total_layers: usize,
    /// The quorum configuration used.
    pub config: ConsensusConfig,
    /// Whether the winning group met quorum.
    pub quorum_met: bool,
    /// All agreement groups, sorted by the deterministic tiebreaker.
    /// `groups[0]` is always the winner (if any groups exist).
    pub groups: Vec<AgreementGroup>,
    /// The flat consensus decision for backward compatibility.
    pub decision: ConsensusDecision,
}

/// The result of a federated query across multiple layers.
#[derive(Debug, Clone)]
pub struct LayeredQueryResult {
    /// Column names from the RETURN clause (shared across all entities).
    pub columns: Vec<String>,
    /// Deduplicated, layer-annotated result entities.
    pub entities: Vec<LayeredEntity>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer_id_rejects_empty() {
        let result = LayerId::new("");
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("must not be empty"));
    }

    #[test]
    fn layer_id_accepts_valid() {
        let id = LayerId::new("alice").unwrap();
        assert_eq!(id.as_str(), "alice");
        assert_eq!(id.to_string(), "alice");
    }

    #[test]
    fn layer_id_equality_and_hash() {
        use std::collections::HashSet;
        let a = LayerId::new("shared").unwrap();
        let b = LayerId::new("shared").unwrap();
        assert_eq!(a, b);

        let mut set = HashSet::new();
        set.insert(a);
        assert!(set.contains(&b));
    }

    #[test]
    fn priority_ordering() {
        let high = Priority::new(0);
        let low = Priority::new(10);
        assert!(high < low);
    }

    #[test]
    fn priority_default_is_zero() {
        assert_eq!(Priority::default().value(), 0);
    }

    #[test]
    fn conflict_policy_default() {
        assert_eq!(ConflictPolicy::default(), ConflictPolicy::HigherPriorityWins);
    }

    #[test]
    fn ranking_policy_default_is_rrf() {
        assert_eq!(RankingPolicy::default(), RankingPolicy::Rrf { k: 60 });
    }

    #[test]
    fn search_request_hybrid() {
        let req = SearchRequest {
            label: "Memory".to_string(),
            vector: Some(VectorQuery {
                property: "embedding".to_string(),
                query_vector: vec![0.1, 0.2, 0.3],
                ef: None,
                filters: None,
            }),
            text: Some(TextQuery {
                property: "content".to_string(),
                query_text: "hello world".to_string(),
            }),
            k: 10,
            ranking: RankingPolicy::default(),
            per_layer_fusion: None,
        };
        assert!(req.vector.is_some());
        assert!(req.text.is_some());
        assert_eq!(req.k, 10);
    }

    #[test]
    fn search_request_vector_only() {
        let req = SearchRequest {
            label: "Fact".to_string(),
            vector: Some(VectorQuery {
                property: "embedding".to_string(),
                query_vector: vec![1.0, 2.0],
                ef: Some(128),
                filters: None,
            }),
            text: None,
            k: 5,
            ranking: RankingPolicy::RelevanceOnly,
            per_layer_fusion: None,
        };
        assert!(req.vector.is_some());
        assert!(req.text.is_none());
    }

    #[test]
    fn search_request_text_only() {
        let req = SearchRequest {
            label: "Fact".to_string(),
            vector: None,
            text: Some(TextQuery {
                property: "content".to_string(),
                query_text: "search term".to_string(),
            }),
            k: 20,
            ranking: RankingPolicy::PriorityWeighted { base_weight: 0.6 },
            per_layer_fusion: None,
        };
        assert!(req.text.is_some());
        assert!(req.vector.is_none());
    }

    #[test]
    fn ranked_hit_includes_source_info() {
        let layer = LayerId::new("private").unwrap();
        let priority = Priority::new(10);
        let hit = RankedHit {
            canonical_id: Some("entity-1".to_string()),
            node_id: grafeo::NodeId(42),
            score: 0.85,
            label: "Memory".to_string(),
            properties: HashMap::new(),
            source_layer: layer.clone(),
            source_priority: priority,
        };
        assert_eq!(hit.source_layer, layer);
        assert_eq!(hit.source_priority, priority);
        assert_eq!(hit.score, 0.85);
    }

    #[test]
    fn per_layer_fusion_rrf_clone_debug_eq() {
        let a = PerLayerFusion::Rrf { k: 30 };
        let b = a.clone();
        assert_eq!(a, b);
        let dbg = format!("{:?}", a);
        assert!(dbg.contains("Rrf"));
        assert!(dbg.contains("30"));
    }

    #[test]
    fn per_layer_fusion_weighted_clone_debug_eq() {
        let a = PerLayerFusion::Weighted {
            text_weight: 0.7,
            vector_weight: 0.3,
        };
        let b = a.clone();
        assert_eq!(a, b);
        let dbg = format!("{:?}", a);
        assert!(dbg.contains("Weighted"));
        assert!(dbg.contains("0.7"));
        assert!(dbg.contains("0.3"));
    }

    #[test]
    fn per_layer_fusion_variants_not_equal() {
        let rrf = PerLayerFusion::Rrf { k: 60 };
        let weighted = PerLayerFusion::Weighted {
            text_weight: 0.5,
            vector_weight: 0.5,
        };
        assert_ne!(rrf, weighted);
    }

    #[test]
    fn search_request_with_per_layer_fusion() {
        let req = SearchRequest {
            label: "Memory".to_string(),
            vector: Some(VectorQuery {
                property: "embedding".to_string(),
                query_vector: vec![0.1, 0.2],
                ef: None,
                filters: None,
            }),
            text: Some(TextQuery {
                property: "content".to_string(),
                query_text: "test".to_string(),
            }),
            k: 10,
            ranking: RankingPolicy::default(),
            per_layer_fusion: Some(PerLayerFusion::Weighted {
                text_weight: 0.8,
                vector_weight: 0.2,
            }),
        };
        assert!(req.per_layer_fusion.is_some());
        assert_eq!(
            req.per_layer_fusion,
            Some(PerLayerFusion::Weighted {
                text_weight: 0.8,
                vector_weight: 0.2,
            })
        );
    }

    #[test]
    fn provenance_new_has_no_transfer_history() {
        let layer = LayerId::new("alice").unwrap();
        let prov = Provenance::new(layer, "alice", 1_000_000);
        assert!(prov.promoted_from.is_none());
        assert!(prov.promoted_by.is_none());
        assert!(prov.demoted_from.is_none());
        assert!(prov.demoted_by.is_none());
        assert!(prov.transferred_at.is_none());
        assert!(prov.agreeing_layers.is_empty());
        assert!(prov.dissenting_layers.is_empty());
    }
}

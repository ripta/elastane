use std::collections::HashMap;
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use serde::Serialize;

use elastane_protocol::{
    AnchorKindDto, GraphNeighborsRequest, GraphNeighborsResponse, GraphNodeDto, GraphOrphansRequest,
    GraphOrphansResponse, GraphPathDto, GraphPathRequest, GraphPathResponse, NeighborNodeDto, PathEdgeDto,
};

use crate::transport::{Transport, connect_transport_with_instance, destroy_session, post_json};
use crate::{CliError, CliResult};

// ---------------------------------------------------------------------------
// Output format
// ---------------------------------------------------------------------------

/// Graph queries render tree-shaped results, so they use a `tree | json` set
/// rather than the flat `table`/`jsonl` formats the memory commands use.
#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub(crate) enum GraphOutput {
    #[default]
    Tree,
    Json,
}

// ---------------------------------------------------------------------------
// Subcommand definitions
// ---------------------------------------------------------------------------

#[derive(Debug, Subcommand)]
pub(crate) enum GraphAction {
    /// Walk outward from a node and print the nodes reachable within a depth.
    Neighbors {
        /// Anchor node: a `canonical_id` by default, or an entity name with `--by-name`.
        anchor: String,

        /// Maximum number of hops to walk out from the anchor.
        #[arg(long, default_value_t = 1)]
        depth: usize,

        /// Maximum number of nodes to return.
        #[arg(long, default_value_t = 50)]
        limit: usize,

        /// Only traverse to entities of this type.
        #[arg(long)]
        entity_type: Option<String>,

        /// Only walk `RELATES_TO` edges carrying this relation type.
        #[arg(long)]
        relation_type: Option<String>,

        /// Treat the anchor as an entity name to resolve rather than a canonical ID.
        #[arg(long)]
        by_name: bool,

        #[arg(short, long, value_enum, default_value_t = GraphOutput::Tree)]
        output: GraphOutput,

        #[arg(short, long)]
        project: Option<PathBuf>,

        #[arg(short, long)]
        instance: Option<String>,
    },

    /// Find the shortest path connecting two nodes.
    Path {
        /// Source node: a `canonical_id` by default, or an entity name with `--by-name`.
        source: String,

        /// Target node: a `canonical_id` by default, or an entity name with `--by-name`.
        target: String,

        /// Maximum number of hops to search before giving up.
        #[arg(long, default_value_t = 5)]
        max_depth: usize,

        /// Treat both endpoints as entity names to resolve rather than canonical IDs.
        #[arg(long)]
        by_name: bool,

        #[arg(short, long, value_enum, default_value_t = GraphOutput::Tree)]
        output: GraphOutput,

        #[arg(short, long)]
        project: Option<PathBuf>,

        #[arg(short, long)]
        instance: Option<String>,
    },

    /// List nodes missing a given edge type (an absence query).
    Orphans {
        /// Report entities with no edge of this relation type (a `RELATES_TO`
        /// relation such as `owns`) or grafeo edge type (such as `MENTIONS`).
        #[arg(long)]
        missing: String,

        /// Only scan entities of this type.
        #[arg(long)]
        entity_type: Option<String>,

        /// Maximum number of nodes to return.
        #[arg(long, default_value_t = 50)]
        limit: usize,

        #[arg(short, long, value_enum, default_value_t = GraphOutput::Tree)]
        output: GraphOutput,

        #[arg(short, long)]
        project: Option<PathBuf>,

        #[arg(short, long)]
        instance: Option<String>,
    },
}

pub(crate) fn run_graph(action: GraphAction) -> CliResult<()> {
    let runtime = tokio::runtime::Runtime::new().map_err(|e| CliError::Server {
        reason: format!("failed to create tokio runtime: {e}"),
    })?;
    runtime.block_on(run_graph_async(action))
}

async fn run_graph_async(action: GraphAction) -> CliResult<()> {
    let (project, instance) = extract_common(&action);
    let (transport, session_id) = connect_transport_with_instance(project, instance).await?;

    let result = match action {
        GraphAction::Neighbors {
            anchor,
            depth,
            limit,
            entity_type,
            relation_type,
            by_name,
            output,
            ..
        } => {
            cmd_neighbors(
                &transport,
                session_id.as_deref(),
                &anchor,
                depth,
                limit,
                entity_type,
                relation_type,
                by_name,
                output,
            )
            .await
        }
        GraphAction::Path {
            source,
            target,
            max_depth,
            by_name,
            output,
            ..
        } => {
            cmd_path(
                &transport,
                session_id.as_deref(),
                &source,
                &target,
                max_depth,
                by_name,
                output,
            )
            .await
        }
        GraphAction::Orphans {
            missing,
            entity_type,
            limit,
            output,
            ..
        } => cmd_orphans(&transport, session_id.as_deref(), &missing, entity_type, limit, output).await,
    };

    if let Some(sid) = &session_id {
        destroy_session(&transport, sid).await;
    }

    result
}

/// Extract the common `--project` and `--instance` fields from any variant.
fn extract_common(action: &GraphAction) -> (Option<&Path>, Option<&str>) {
    match action {
        GraphAction::Neighbors { project, instance, .. }
        | GraphAction::Path { project, instance, .. }
        | GraphAction::Orphans { project, instance, .. } => (project.as_deref(), instance.as_deref()),
    }
}

fn anchor_kind(by_name: bool) -> AnchorKindDto {
    if by_name {
        AnchorKindDto::EntityName
    } else {
        AnchorKindDto::CanonicalId
    }
}

// ---------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn cmd_neighbors(
    transport: &Transport,
    session_id: Option<&str>,
    anchor: &str,
    depth: usize,
    limit: usize,
    entity_type: Option<String>,
    relation_type: Option<String>,
    by_name: bool,
    output: GraphOutput,
) -> CliResult<()> {
    let request = GraphNeighborsRequest {
        anchor: anchor.to_string(),
        anchor_kind: anchor_kind(by_name),
        depth,
        entity_type,
        relation_type,
        limit,
    };
    let bytes = post_json(transport, "/graph/neighbors", &request, session_id)
        .await
        .map_err(|msg| CliError::Server { reason: msg })?;
    let response: GraphNeighborsResponse = parse_response(&bytes)?;

    match output {
        GraphOutput::Json => print_json(&response),
        GraphOutput::Tree => render_neighbors_tree(anchor, &response.neighbors),
    }
    Ok(())
}

async fn cmd_path(
    transport: &Transport,
    session_id: Option<&str>,
    source: &str,
    target: &str,
    max_depth: usize,
    by_name: bool,
    output: GraphOutput,
) -> CliResult<()> {
    let request = GraphPathRequest {
        source: source.to_string(),
        target: target.to_string(),
        anchor_kind: anchor_kind(by_name),
        max_depth,
    };
    let bytes = post_json(transport, "/graph/path", &request, session_id)
        .await
        .map_err(|msg| CliError::Server { reason: msg })?;
    let response: GraphPathResponse = parse_response(&bytes)?;

    match output {
        GraphOutput::Json => print_json(&response),
        GraphOutput::Tree => match &response.path {
            Some(path) => render_path_tree(path),
            None => println!("no path from {source} to {target} within {max_depth} hop(s)"),
        },
    }
    Ok(())
}

async fn cmd_orphans(
    transport: &Transport,
    session_id: Option<&str>,
    missing: &str,
    entity_type: Option<String>,
    limit: usize,
    output: GraphOutput,
) -> CliResult<()> {
    let request = GraphOrphansRequest {
        entity_type,
        missing: missing.to_string(),
        limit,
    };
    let bytes = post_json(transport, "/graph/orphans", &request, session_id)
        .await
        .map_err(|msg| CliError::Server { reason: msg })?;
    let response: GraphOrphansResponse = parse_response(&bytes)?;

    match output {
        GraphOutput::Json => print_json(&response),
        GraphOutput::Tree => render_orphans_tree(missing, &response.orphans),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tree rendering
// ---------------------------------------------------------------------------

/// Display label for the edge a node was reached through: the relation type for
/// a `RELATES_TO` edge, the edge type otherwise.
fn via_label(edge: &PathEdgeDto) -> &str {
    edge.relation_type.as_deref().unwrap_or(&edge.edge_type)
}

/// Renders the neighbor set as an indented tree rooted at the anchor, using the
/// `parent` pointers each neighbor carries.
fn render_neighbors_tree(anchor: &str, neighbors: &[NeighborNodeDto]) {
    println!("{anchor}");
    if neighbors.is_empty() {
        println!("  (no neighbors)");
        return;
    }

    let mut children: HashMap<&str, Vec<&NeighborNodeDto>> = HashMap::new();
    for neighbor in neighbors {
        let parent = neighbor.parent.as_deref().unwrap_or(anchor);
        children.entry(parent).or_default().push(neighbor);
    }
    for kids in children.values_mut() {
        kids.sort_by(|a, b| a.node.canonical_id.cmp(&b.node.canonical_id));
    }

    print_children(&children, anchor, 1);
}

fn print_children(children: &HashMap<&str, Vec<&NeighborNodeDto>>, parent: &str, indent: usize) {
    let Some(kids) = children.get(parent) else {
        return;
    };
    for kid in kids {
        println!(
            "{}{} ({}) [{}]",
            "  ".repeat(indent),
            kid.node.canonical_id,
            kid.node.label,
            via_label(&kid.via),
        );
        print_children(children, &kid.node.canonical_id, indent + 1);
    }
}

/// Renders a path as a linear indented chain from source to target, annotating
/// each step with the connecting edge.
fn render_path_tree(path: &GraphPathDto) {
    let Some(source) = path.nodes.first() else {
        return;
    };
    println!("{} ({})", source.canonical_id, source.label);
    for (i, edge) in path.edges.iter().enumerate() {
        let node = &path.nodes[i + 1];
        println!(
            "{}-[{}]-> {} ({})",
            "  ".repeat(i + 1),
            via_label(edge),
            node.canonical_id,
            node.label,
        );
    }
}

/// Renders the orphan set as a flat indented list under a header naming the
/// missing relation. An empty set is an explicit `(none)`, never silent.
fn render_orphans_tree(missing: &str, orphans: &[GraphNodeDto]) {
    println!("entities missing `{missing}`:");
    if orphans.is_empty() {
        println!("  (none)");
        return;
    }
    for node in orphans {
        println!("  {} ({})", node.canonical_id, node.label);
    }
}

// ---------------------------------------------------------------------------
// Output helpers
// ---------------------------------------------------------------------------

fn parse_response<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> CliResult<T> {
    serde_json::from_slice(bytes).map_err(|e| CliError::Server {
        reason: format!("failed to parse response: {e}"),
    })
}

fn print_json(value: &impl Serialize) {
    println!("{}", serde_json::to_string_pretty(value).expect("serialize to JSON"));
}

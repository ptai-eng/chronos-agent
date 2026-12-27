//! # Graph Schema — Nodes and Edges of the 4D Knowledge Graph
//!
//! Defines the complete type system for CHRONOS's in-memory graph.
//!
//! ## Node Types
//! Static topology nodes covering the full code structure:
//! - File → Class → Function (containment hierarchy)  
//! - API Routes extracted from Express/Fastify patterns
//!
//! ## 4D Telemetry Overlay
//! Each node carries an optional `TelemetrySnapshot` populated after runtime profiling.
//! When cold (no telemetry yet), heuristics fill in static complexity scores.

use crate::ast::ts_parser::{CallRef, ImportRef};
use chrono::{DateTime, Utc};
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub use super::algorithms::ArchCluster;
pub use super::resolver::normalize_http_route;

/// Normalize a file path to workspace-relative POSIX format (`src/lib.rs`).
/// Strips Windows verbatim prefixes (`\\?\UNC\` -> `//`, `\\?\` -> ``), converts `\` -> `/`,
/// strips `workspace_root` prefix when present (case-insensitive on Windows), and trims `./`.
pub fn normalize_graph_path(file: &Path, workspace_root: Option<&Path>) -> String {
    fn to_clean_posix(p: &Path) -> String {
        let raw = p.to_string_lossy();
        let unverbatim = if raw.len() >= 8 && raw[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
            format!("//{}", &raw[8..])
        } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
            rest.to_string()
        } else {
            raw.into_owned()
        };
        unverbatim.replace('\\', "/")
    }

    let mut norm = to_clean_posix(file);

    if let Some(root) = workspace_root {
        let root_norm = to_clean_posix(root);
        let root_trimmed = root_norm.trim_end_matches('/');
        if !root_trimmed.is_empty() {
            let prefix_matches = if norm.starts_with(root_trimmed) {
                true
            } else {
                cfg!(windows)
                    && norm.len() >= root_trimmed.len()
                    && norm
                        .get(..root_trimmed.len())
                        .is_some_and(|p| p.eq_ignore_ascii_case(root_trimmed))
            };
            if prefix_matches {
                let tail = &norm[root_trimmed.len()..];
                if tail.is_empty() {
                    norm = String::new();
                } else if let Some(stripped) = tail.strip_prefix('/') {
                    norm = stripped.to_string();
                }
            }
        }
    }

    while let Some(stripped) = norm.strip_prefix("./") {
        norm = stripped.to_string();
    }
    norm
}

/// Unique identifier for graph nodes — stable across re-parses.
/// Derived from: workspace-relative POSIX file path + kind + symbol name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeId(pub String);

impl NodeId {
    pub fn new(file: &str, name: &str, kind: &NodeKind) -> Self {
        let norm = normalize_graph_path(Path::new(file), None);
        let kind_str = format!("{:?}", kind);
        NodeId(format!("{norm}::{kind_str}::{name}"))
    }

    pub fn file(path: &str) -> Self {
        let norm = normalize_graph_path(Path::new(path), None);
        NodeId(format!("file::{norm}"))
    }
}

pub(crate) fn rewrite_node_id_file(
    id: &NodeId,
    kind: &NodeKind,
    name: &str,
    rel_file: &str,
) -> NodeId {
    if *kind == NodeKind::File || id.0.starts_with("file::") {
        return NodeId::file(rel_file);
    }
    let marker = format!("::{kind:?}::");
    if let Some(pos) = id.0.find(&marker) {
        NodeId(format!("{rel_file}{}", &id.0[pos..]))
    } else {
        NodeId::new(rel_file, name, kind)
    }
}

impl std::fmt::Display for NodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::borrow::Borrow<str> for NodeId {
    #[inline]
    fn borrow(&self) -> &str {
        self.0.as_str()
    }
}

/// The kind of a node in the 4D knowledge graph.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum NodeKind {
    /// A source file (TypeScript/Python module)
    File,
    /// A class or interface definition
    Class,
    /// A function, method, or arrow function
    Function,
    /// An API route endpoint (e.g., `app.get('/users', handler)`)
    ApiRoute,
    /// A TypeScript interface or type alias (structural contract)
    TypeDefinition,
    /// A test function/describe block
    TestCase,
}

/// The kind of edge connecting two nodes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind {
    /// A calls B: function invocation
    Calls,
    /// A contains B: file contains class, class contains method
    Contains,
    /// A exposes B: file exports a function/class  
    Exposes,
    /// A imports B: file imports from another module
    Imports,
    /// A implements B: class implements interface
    Implements,
    /// A tests B: test case covers a specific function
    Tests,
    /// A co-changes with B in Git commit history (temporal coupling)
    CoChangesWith,
}

/// Confidence / provenance hierarchy for graph edges: `Ast (1) < Scip (2) < Lsp (3)`.
/// Merging duplicate `(from, to, kind)` edges promotes provenance by `max`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EdgeProvenance {
    #[default]
    Ast = 1,
    Scip = 2,
    Lsp = 3,
}

impl EdgeProvenance {
    pub fn as_str(&self) -> &'static str {
        match self {
            EdgeProvenance::Ast => "ast",
            EdgeProvenance::Scip => "scip",
            EdgeProvenance::Lsp => "lsp",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "scip" => EdgeProvenance::Scip,
            "lsp" => EdgeProvenance::Lsp,
            _ => EdgeProvenance::Ast,
        }
    }
}

/// Source location in the original file
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourceLocation {
    pub file: PathBuf,
    pub start_line: usize,
    pub start_col: usize,
    pub end_line: usize,
    pub end_col: usize,
    /// UTF-8 start byte offset in source file (0 when constructed synthetically)
    #[serde(default)]
    pub start_byte: usize,
    /// UTF-8 end byte offset in source file (0 when constructed synthetically)
    #[serde(default)]
    pub end_byte: usize,
}

impl SourceLocation {
    /// Construct a `SourceLocation` directly from a Tree-sitter CST node with exact byte spans.
    pub fn from_ts_node(node: tree_sitter::Node<'_>, file_path: &Path) -> Self {
        let start = node.start_position();
        let end = node.end_position();
        Self {
            file: file_path.to_path_buf(),
            start_line: start.row + 1,
            start_col: start.column,
            end_line: end.row + 1,
            end_col: end.column,
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
        }
    }

    /// Construct a line-only `SourceLocation` (byte offsets default to 0).
    pub fn lines(file: impl Into<PathBuf>, start_line: usize, end_line: usize) -> Self {
        Self {
            file: file.into(),
            start_line,
            start_col: 0,
            end_line,
            end_col: 0,
            start_byte: 0,
            end_byte: 0,
        }
    }
}

/// Static complexity heuristics — computed from AST alone, available immediately (cold-start).
/// These serve as the Dimension-1..3 "spatial" data before runtime telemetry arrives.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaticHeuristics {
    /// Cyclomatic complexity: counts branching (if/else/for/while/match/ternary/&&/||)
    pub cyclomatic_complexity: u32,
    /// Number of distinct callers (how many places call this function)
    pub fan_in: u32,
    /// Number of distinct callees (how many other functions this calls)
    pub fan_out: u32,
    /// Number of parameters
    pub param_count: u32,
    /// Approximate lines of code (excluding blank lines and comments)
    pub sloc: u32,
    /// Derived cognitive load score (0-100): higher = harder to understand/change
    pub cognitive_load_score: f32,
    /// Number of loop statements inside the function body
    #[serde(default)]
    pub loop_count: u32,
    /// Maximum nested loop depth inside the function body (polynomial-degree proxy O(N^k))
    #[serde(default)]
    pub loop_depth: u32,
    /// Worst-case nested loop depth propagated along outbound CALLS edges
    #[serde(default)]
    pub transitive_loop_depth: u32,
    /// Count of linear scans (.find/.contains/.indexOf/.includes) inside a loop (hidden O(N^2))
    #[serde(default)]
    pub linear_scan_in_loop: u32,
    /// Count of heap allocations/appends (.push/.append/new/vec!/make) inside a loop
    #[serde(default)]
    pub alloc_in_loop: u32,
    /// True if this function calls itself directly or participates in a call cycle
    #[serde(default)]
    pub is_recursive: bool,
}

impl StaticHeuristics {
    /// Compute cognitive load score from component metrics.
    /// Formula combines branching, fan-out, parameters, SLOC, and polynomial loop/scan penalties.
    pub fn compute_cognitive_load(&mut self) {
        if self.transitive_loop_depth < self.loop_depth {
            self.transitive_loop_depth = self.loop_depth;
        }
        let loop_penalty = self.loop_depth.saturating_sub(1) as f32 * 8.0
            + self.linear_scan_in_loop as f32 * 10.0
            + if self.is_recursive { 6.0 } else { 0.0 };
        self.cognitive_load_score = (
            self.cyclomatic_complexity as f32 * 2.0
            + self.fan_out as f32 * 1.5
            + self.param_count as f32 * 1.0
            + (self.sloc as f32 / 10.0).min(20.0)
            + loop_penalty
        ).min(100.0);
    }

    /// Single source of truth for Efficiency diagnostic & blast-radius finding thresholds.
    pub fn is_efficiency_hotspot(&self) -> bool {
        self.linear_scan_in_loop > 0
            || self.alloc_in_loop > 0
            || self.transitive_loop_depth >= 3
    }

    /// Single source of truth for Simplification diagnostic & blast-radius finding thresholds.
    pub fn is_simplification_candidate(&self) -> bool {
        self.cyclomatic_complexity >= 5
            || self.cognitive_load_score >= 25.0
            || self.loop_depth >= 2
    }
}

/// 4th Dimension: Runtime telemetry snapshot captured from a profiling session.
/// Populated after running `chronos profile` or via CDP WebSocket adapter.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySnapshot {
    /// When this measurement was taken
    pub captured_at: DateTime<Utc>,
    /// Total wall-clock execution time (milliseconds), p50
    pub exec_time_ms_p50: f64,
    /// Total wall-clock execution time (milliseconds), p95
    pub exec_time_ms_p95: f64,
    /// Total wall-clock execution time (milliseconds), p99
    pub exec_time_ms_p99: f64,
    /// Memory allocation delta in kilobytes (positive = allocating, negative = freeing)
    pub alloc_delta_kb: f64,
    /// Number of times this function was invoked in the profiling session
    pub invocation_count: u64,
    /// Whether this function is on a hot path (called frequently & takes significant time)
    pub is_hot_path: bool,
    /// Percentage of total profiling session CPU time attributed to this function (self time)
    pub cpu_percent_self: f32,
    /// Whether this function shows signs of being a bottleneck
    pub is_bottleneck: bool,
    /// Human-readable bottleneck reason (e.g., "N+1 pattern detected via call frequency")
    pub bottleneck_reason: Option<String>,
}

impl TelemetrySnapshot {
    /// Mark this node as a bottleneck with a reason.
    pub fn flag_bottleneck(&mut self, reason: impl Into<String>) {
        self.is_bottleneck = true;
        self.bottleneck_reason = Some(reason.into());
    }
}

/// A node in the CHRONOS 4D Knowledge Graph.
/// Combines static AST data (Dimensions 1-3) with live telemetry (Dimension 4).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChronosNode {
    /// Stable identifier
    pub id: NodeId,
    /// The kind of code entity this node represents
    pub kind: NodeKind,
    /// Symbol name (function name, class name, file stem, etc.)
    pub name: String,
    /// Fully-qualified name including module path
    pub qualified_name: String,
    /// Source location in the original file
    pub location: SourceLocation,
    /// Static complexity scores (always available; populated at parse time)
    pub heuristics: StaticHeuristics,
    /// 4D runtime telemetry (None until profiling session completes)
    pub telemetry: Option<TelemetrySnapshot>,
    /// Public interface signature (for contract tracking)
    /// For functions: serialized parameter types + return type
    /// For API routes: HTTP method + path pattern
    pub contract_signature: Option<String>,
    /// Whether this node's public contract was recently mutated
    pub contract_mutated: bool,
    /// Optional canonical SCIP symbol string populated by SCIP overlay ingestion
    #[serde(default)]
    pub scip_symbol: Option<String>,
}

impl ChronosNode {
    pub fn new(
        id: NodeId,
        kind: NodeKind,
        name: impl Into<String>,
        qualified_name: impl Into<String>,
        location: SourceLocation,
    ) -> Self {
        Self {
            id,
            kind,
            name: name.into(),
            qualified_name: qualified_name.into(),
            location,
            heuristics: StaticHeuristics::default(),
            telemetry: None,
            contract_signature: None,
            contract_mutated: false,
            scip_symbol: None,
        }
    }

    /// Returns true if this node has live telemetry data (4D mode)
    pub fn is_hydrated(&self) -> bool {
        self.telemetry.is_some()
    }

    /// Hydrate this node with runtime telemetry data.
    pub fn hydrate(&mut self, telemetry: TelemetrySnapshot) {
        self.telemetry = Some(telemetry);
    }

    /// Get the display label for visualization (truncated name + risk indicator).
    pub fn display_label(&self) -> String {
        let risk = self.risk_indicator();
        format!("{risk}{}", self.name)
    }

    /// Returns a risk emoji prefix based on telemetry (or heuristics if cold).
    pub fn risk_indicator(&self) -> &'static str {
        if let Some(telem) = &self.telemetry {
            if telem.is_bottleneck { return "🔴 "; }
            if telem.is_hot_path { return "🟡 "; }
            return "🟢 ";
        }
        // Cold-start: fall back to cognitive load heuristic
        if self.heuristics.cognitive_load_score >= 70.0 { return "⚠️ "; }
        if self.heuristics.cognitive_load_score >= 40.0 { return "📊 "; }
        "📄 "
    }
}

/// An edge in the CHRONOS 4D Knowledge Graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChronosEdge {
    pub kind: EdgeKind,
    /// Optional: the first call site line number (for CALLS edges)
    pub call_site_line: Option<usize>,
    /// All distinct 1-based call site lines for multi-site CALLS edges (sorted, deduplicated)
    #[serde(default)]
    pub call_site_lines: Vec<usize>,
    /// Maximum enclosing loop depth across all call sites on this edge
    #[serde(default)]
    pub call_loop_depth: u32,
    /// For test edges: the coverage path discovered during test tracing
    pub coverage_traced: bool,
    /// Source of truth that established this edge (`ast < scip < lsp`)
    #[serde(default)]
    pub provenance: EdgeProvenance,
}

impl ChronosEdge {
    pub fn new(kind: EdgeKind) -> Self {
        Self {
            kind,
            call_site_line: None,
            call_site_lines: Vec::new(),
            call_loop_depth: 0,
            coverage_traced: false,
            provenance: EdgeProvenance::Ast,
        }
    }

    /// Return all distinct 1-based call site lines recorded on this edge in sorted order.
    pub fn all_call_site_lines(&self) -> Vec<usize> {
        let mut lines = self.call_site_lines.clone();
        if let Some(line) = self.call_site_line {
            if !lines.contains(&line) {
                lines.push(line);
            }
        }
        lines.sort_unstable();
        lines.dedup();
        lines
    }
}

type PageRankCacheEntry = (usize, u64, HashMap<NodeId, f64>);
type StructFieldEntry = (String, String, String);
type LocalTypeEntry = (NodeId, String, String);

/// Retained pending call reference awaiting cross-file resolution.
#[derive(Debug, Clone)]
pub(crate) struct PendingCallRef {
    pub caller_id: NodeId,
    pub file_norm: String,
    pub call_ref: CallRef,
}

/// The main CHRONOS 4D Knowledge Graph store.
///
/// Uses petgraph's DiGraph as the underlying structure.
/// Node lookup is O(1) via a HashMap index from NodeId → petgraph NodeIndex.
pub struct ChronosGraph {
    /// The underlying directed graph
    pub(crate) graph: DiGraph<ChronosNode, ChronosEdge>,
    /// Fast lookup: NodeId → petgraph NodeIndex
    pub(crate) node_index: HashMap<NodeId, NodeIndex>,
    /// Optional workspace root used to normalize graph paths to workspace-relative POSIX
    /// and resolve them back to disk when reading source snippets or manifests.
    pub workspace_root: Option<PathBuf>,
    /// Timestamp when last rebuilt from AST parse
    pub last_parsed: Option<DateTime<Utc>>,
    /// Timestamp when last hydrated with telemetry
    pub last_hydrated: Option<DateTime<Utc>>,
    /// Number of call references successfully resolved to graph edges
    pub resolved_call_sites: usize,
    /// Number of call sites classified as stdlib or external library calls (out of workspace scope)
    pub external_calls: usize,
    /// Number of dynamic or ambiguous workspace call sites that could not be statically resolved
    pub unresolved_call_sites: usize,
    /// Pending cross-file / cross-boundary call references retained so parse order never drops edges
    pub(crate) pending_call_refs: Vec<PendingCallRef>,
    /// Per-file import statements indexed by normalized file path
    pub(crate) file_imports: HashMap<String, Vec<ImportRef>>,
    /// Per-file struct/class field types `(OwnerType, field_name, FieldType)`
    pub(crate) file_struct_fields: HashMap<String, Vec<StructFieldEntry>>,
    /// Per-file local variable and parameter types `(caller_id, var_name, TypeName)`
    pub(crate) file_local_types: HashMap<String, Vec<LocalTypeEntry>>,
    /// Per-file syntax-level dynamic/unnamable call site counts from AST parsers
    pub(crate) parser_unresolved_by_file: HashMap<String, usize>,
    /// Memoized PageRank vector `(iterations, damping.to_bits(), ranks)` invalidated on graph mutations.
    pub(super) pagerank_cache: std::sync::RwLock<Option<PageRankCacheEntry>>,
}

impl ChronosGraph {
    pub fn new() -> Self {
        Self {
            graph: DiGraph::new(),
            node_index: HashMap::new(),
            workspace_root: None,
            last_parsed: None,
            last_hydrated: None,
            resolved_call_sites: 0,
            external_calls: 0,
            unresolved_call_sites: 0,
            pending_call_refs: Vec::new(),
            file_imports: HashMap::new(),
            file_struct_fields: HashMap::new(),
            file_local_types: HashMap::new(),
            parser_unresolved_by_file: HashMap::new(),
            pagerank_cache: std::sync::RwLock::new(None),
        }
    }

    pub fn with_workspace_root(workspace_root: PathBuf) -> Self {
        let mut g = Self::new();
        g.workspace_root = Some(workspace_root);
        g
    }

    pub fn set_workspace_root(&mut self, workspace_root: PathBuf) {
        self.workspace_root = Some(workspace_root);
    }

    /// Normalize `file` to a workspace-relative POSIX path string when `workspace_root` is set.
    pub fn normalize_file_path(&self, file: &Path) -> String {
        normalize_graph_path(file, self.workspace_root.as_deref())
    }

    /// Resolve a stored workspace-relative path back to an on-disk path using `workspace_root`.
    pub fn resolve_disk_path(&self, file: &Path) -> PathBuf {
        if file.is_absolute() {
            return file.to_path_buf();
        }
        if let Some(root) = &self.workspace_root {
            root.join(file)
        } else {
            file.to_path_buf()
        }
    }

    #[inline]
    pub(super) fn invalidate_caches(&self) {
        if let Ok(mut guard) = self.pagerank_cache.write() {
            *guard = None;
        }
    }

    /// Remove all nodes (and incident edges) belonging to `file_path`, rebuilding the node index.
    /// Used by Incremental `xxHash64` indexing when a single file is re-parsed.
    pub fn remove_nodes_for_file(&mut self, file_path: &std::path::Path) -> usize {
        let mut targets = HashSet::with_capacity(1);
        targets.insert(self.normalize_file_path(file_path));
        self.remove_nodes_for_normalized_files(&targets)
    }

    /// Batch 1-pass `O(N)` eviction for a set of files, rebuilding `node_index` once.
    pub fn remove_nodes_for_files(&mut self, files: &HashSet<PathBuf>) -> usize {
        if files.is_empty() {
            return 0;
        }
        let targets: HashSet<String> = files
            .iter()
            .map(|p| self.normalize_file_path(p))
            .collect();
        self.remove_nodes_for_normalized_files(&targets)
    }

    fn remove_nodes_for_normalized_files(&mut self, targets: &HashSet<String>) -> usize {
        if targets.is_empty() {
            return 0;
        }
        let mut to_remove: Vec<NodeIndex> = self
            .graph
            .node_indices()
            .filter(|&idx| {
                let norm = self.normalize_file_path(&self.graph[idx].location.file);
                targets.contains(&norm)
            })
            .collect();
        let count = to_remove.len();
        to_remove.sort_by_key(|b| std::cmp::Reverse(b.index()));
        for idx in to_remove {
            self.graph.remove_node(idx);
        }
        for target_norm in targets {
            self.file_imports.remove(target_norm);
            self.file_struct_fields.remove(target_norm);
            self.file_local_types.remove(target_norm);
            self.parser_unresolved_by_file.remove(target_norm);
        }
        if count > 0 {
            self.node_index.clear();
            for idx in self.graph.node_indices() {
                let id = self.graph[idx].id.clone();
                self.node_index.insert(id, idx);
            }
            self.pending_call_refs.retain(|p| {
                self.node_index.contains_key(&p.caller_id) && !targets.contains(&p.file_norm)
            });
            self.invalidate_caches();
        } else {
            self.pending_call_refs
                .retain(|p| !targets.contains(&p.file_norm));
        }
        count
    }

    /// Add or replace a node in the graph.
    pub fn add_node(&mut self, node: ChronosNode) -> NodeIndex {
        self.invalidate_caches();
        let id = node.id.clone();
        if let Some(&existing_idx) = self.node_index.get(&id) {
            // Replace existing node data (re-parse update)
            self.graph[existing_idx] = node;
            existing_idx
        } else {
            let idx = self.graph.add_node(node);
            self.node_index.insert(id, idx);
            idx
        }
    }

    /// Add a directed edge between two nodes identified by their NodeIds.
    /// On duplicate `(from, to, kind)` edges, merges sorted/deduplicated `call_site_lines`
    /// (keeping `call_site_line` as the earliest line) and retains max `call_loop_depth`.
    /// Returns Ok(()) if both nodes exist, Err if either is missing.
    pub fn add_edge(&mut self, from: &NodeId, to: &NodeId, mut edge: ChronosEdge) -> anyhow::Result<()> {
        let from_idx = self.node_index.get(from)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Source node not found: {from}"))?;
        let to_idx = self.node_index.get(to)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("Target node not found: {to}"))?;

        let incoming_lines = edge.all_call_site_lines();
        edge.call_site_line = incoming_lines.first().copied();
        edge.call_site_lines = incoming_lines;

        let existing_edge_id = self
            .graph
            .edges_directed(from_idx, petgraph::Direction::Outgoing)
            .find(|e| e.target() == to_idx && e.weight().kind == edge.kind)
            .map(|e| e.id());

        if let Some(edge_id) = existing_edge_id {
            let existing = &mut self.graph[edge_id];
            let mut merged = existing.all_call_site_lines();
            merged.extend_from_slice(&edge.call_site_lines);
            merged.sort_unstable();
            merged.dedup();
            existing.call_site_line = merged.first().copied();
            existing.call_site_lines = merged;
            existing.call_loop_depth = existing.call_loop_depth.max(edge.call_loop_depth);
            existing.coverage_traced |= edge.coverage_traced;
            existing.provenance = existing.provenance.max(edge.provenance);
            self.invalidate_caches();
        } else {
            self.graph.add_edge(from_idx, to_idx, edge);
            self.invalidate_caches();
        }
        Ok(())
    }

    /// Return all directed edges in the graph as `(source_id, target_id, edge)` triples.
    pub fn all_edges(&self) -> Vec<(NodeId, NodeId, ChronosEdge)> {
        self.graph
            .edge_references()
            .map(|e| {
                let src = self.graph[e.source()].id.clone();
                let dst = self.graph[e.target()].id.clone();
                (src, dst, e.weight().clone())
            })
            .collect()
    }

    /// Look up a node by its stable NodeId.
    pub fn get_node(&self, id: &NodeId) -> Option<&ChronosNode> {
        self.node_index.get(id).map(|&idx| &self.graph[idx])
    }

    /// Get a mutable reference to a node.
    pub fn get_node_mut(&mut self, id: &NodeId) -> Option<&mut ChronosNode> {
        self.node_index.get(id).copied().map(|idx| &mut self.graph[idx])
    }

    /// Hydrate a node with telemetry data. Returns true if node was found.
    pub fn hydrate_node(&mut self, id: &NodeId, telemetry: TelemetrySnapshot) -> bool {
        if let Some(node) = self.get_node_mut(id) {
            node.hydrate(telemetry);
            self.invalidate_caches();
            true
        } else {
            false
        }
    }

    /// Get all nodes of a specific kind.
    pub fn nodes_by_kind(&self, kind: &NodeKind) -> Vec<&ChronosNode> {
        self.graph.node_weights()
            .filter(|n| &n.kind == kind)
            .collect()
    }

    /// Get all hot-path nodes (requires hydration).
    pub fn hot_path_nodes(&self) -> Vec<&ChronosNode> {
        self.graph.node_weights()
            .filter(|n| n.telemetry.as_ref().is_some_and(|t| t.is_hot_path))
            .collect()
    }

    /// Get all bottleneck nodes.
    pub fn bottleneck_nodes(&self) -> Vec<&ChronosNode> {
        self.graph.node_weights()
            .filter(|n| n.telemetry.as_ref().is_some_and(|t| t.is_bottleneck))
            .collect()
    }

    /// Total node count in the graph.
    pub fn node_count(&self) -> usize {
        self.graph.node_count()
    }

    /// Total edge count in the graph.
    pub fn edge_count(&self) -> usize {
        self.graph.edge_count()
    }

    /// Count `EdgeKind::Calls` edges grouped by provenance `(ast, scip, lsp)`.
    pub fn edge_provenance_counts(&self) -> (usize, usize, usize) {
        let mut ast = 0usize;
        let mut scip = 0usize;
        let mut lsp = 0usize;
        for edge in self.graph.edge_weights() {
            if edge.kind == EdgeKind::Calls {
                match edge.provenance {
                    EdgeProvenance::Ast => ast += 1,
                    EdgeProvenance::Scip => scip += 1,
                    EdgeProvenance::Lsp => lsp += 1,
                }
            }
        }
        (ast, scip, lsp)
    }

    /// Return references to all nodes in the graph.
    pub fn all_nodes(&self) -> Vec<&ChronosNode> {
        self.graph.node_weights().collect()
    }

    /// Whether the graph has any telemetry data at all.
    pub fn is_hydrated(&self) -> bool {
        self.last_hydrated.is_some()
    }

    /// Generate a brief status report for CLI/MCP output.
    pub fn status_report(&self) -> GraphStatusReport {
        let total_nodes = self.node_count();
        let mut hydrated_nodes = 0;
        let mut hot_paths = 0;
        let mut bottlenecks = 0;
        let mut function_nodes = 0;
        let mut test_nodes = 0;

        // O(1) pass through node weights instead of 5 separate filters O(5N)
        for n in self.graph.node_weights() {
            if n.is_hydrated() {
                hydrated_nodes += 1;
                if let Some(t) = &n.telemetry {
                    if t.is_hot_path { hot_paths += 1; }
                    if t.is_bottleneck { bottlenecks += 1; }
                }
            }
            if n.kind == NodeKind::Function { function_nodes += 1; }
            if n.kind == NodeKind::TestCase { test_nodes += 1; }
        }

        GraphStatusReport {
            total_nodes,
            total_edges: self.edge_count(),
            resolved_calls: self.resolved_call_sites,
            external_calls: self.external_calls,
            unresolved_calls: self.unresolved_call_sites,
            hydrated_nodes,
            hot_paths,
            bottlenecks,
            function_nodes,
            test_nodes,
            last_parsed: self.last_parsed,
            last_hydrated: self.last_hydrated,
        }
    }
}

impl Default for ChronosGraph {
    fn default() -> Self {
        Self::new()
    }
}

/// Summary report on graph status for display.
#[derive(Debug, Serialize, Deserialize)]
pub struct GraphStatusReport {
    pub total_nodes: usize,
    pub total_edges: usize,
    pub resolved_calls: usize,
    #[serde(default)]
    pub external_calls: usize,
    pub unresolved_calls: usize,
    pub hydrated_nodes: usize,
    pub hot_paths: usize,
    pub bottlenecks: usize,
    pub function_nodes: usize,
    pub test_nodes: usize,
    pub last_parsed: Option<DateTime<Utc>>,
    pub last_hydrated: Option<DateTime<Utc>>,
}

impl std::fmt::Display for GraphStatusReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let hydration_status = if self.hydrated_nodes > 0 {
            format!("🌡️  4D Hydrated ({}/{})", self.hydrated_nodes, self.total_nodes)
        } else {
            "❄️  Cold (Static AST only)".to_string()
        };
        write!(f,
            "📊 CHRONOS Graph Status\n\
             {hydration_status}\n\
             📁 Nodes: {} total ({} functions, {} tests)\n\
             🔥 Hot paths: {} | ⚠️  Bottlenecks: {}\n\
             🕸️  Edges: {} total (resolved calls: {}, external: {}, unresolved: {})",
            self.total_nodes, self.function_nodes, self.test_nodes,
            self.hot_paths, self.bottlenecks,
            self.total_edges, self.resolved_calls, self.external_calls, self.unresolved_calls
        )
    }
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;

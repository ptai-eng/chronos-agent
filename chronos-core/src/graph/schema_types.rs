//! # Graph Schema Core Types
//!
//! Pure identifier, kind, provenance, location, heuristic, and telemetry types
//! shared across the 5D Knowledge Graph. Re-exported from `graph::schema`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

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

/// Per-node runtime coverage snapshot mirrored 1:1 with the 5 SQLite `v4` `nodes` coverage columns
/// (`line_coverage_pct`, `covered_lines`, `coverable_lines`, `branch_coverage_pct`, `coverage_hydrated`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct NodeCoverageSnapshot {
    pub line_coverage_pct: Option<f32>,
    pub covered_lines: u32,
    pub coverable_lines: u32,
    pub branch_coverage_pct: Option<f32>,
}

/// Per-file runtime coverage record mirrored 1:1 with SQLite `v4` `file_coverage`.
/// Consumers MUST compare `content_hash` against live disk `xxHash64` before trusting hits/misses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct FileCoverageRecord {
    pub file: String,
    pub format: String,
    pub content_hash: String,
    pub lines_found: u32,
    pub lines_hit: u32,
    pub branches_found: u32,
    pub branches_hit: u32,
    pub covered_lines: Vec<usize>,
    pub uncovered_lines: Vec<usize>,
    pub hydrated_at: String,
}

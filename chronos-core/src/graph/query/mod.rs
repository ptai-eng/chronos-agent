//! # Graph Query Engine
//!
//! High-level query API for the 4D Knowledge Graph.
//! Used by MCP tools and CLI to answer questions like:
//! - "What functions are bottlenecks?"
//! - "What is the blast radius of changing this function?"
//! - "What tests cover this code path?"
//! - BM25 + Regex symbol search (`search_graph`)
//! - Verbatim source snippet extraction with callers/callees/tests (`get_code_snippet`)
//! - Community-clustered architecture & O(N^2) hotspot overview (`get_architecture`)

pub mod audit;
pub mod explore;
pub mod search;

#[cfg(test)]
mod tests;

pub use audit::{FourAngleDiagnostic, VerificationSurface};
pub use explore::{
    ArchitectureReport, ExploreBlastSummary, ExploreOptions, ExploreResponse, ExploreSymbolBundle,
};
pub use search::{
    tokenize_identifier, CodeSnippetResult, GraphSearchRequest, GraphSearchResponse,
    ScoredNodeMatch,
};

use crate::blast_radius::impact_matrix::CoverageReport;
use crate::graph::schema::{ChronosGraph, ChronosNode, NodeId, NodeKind};
use serde::{Deserialize, Serialize};

/// Result of a 4D graph query — structured for MCP tool responses.
#[derive(Debug, Serialize, Deserialize)]
pub struct QueryResult {
    pub query_type: String,
    pub nodes_found: usize,
    pub summary: String,
    pub details: Vec<NodeSummary>,
}

/// A compact summary of a single node for query results.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeSummary {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub file: String,
    pub line: usize,
    pub end_line: usize,
    pub risk_level: RiskLevel,
    pub cognitive_load: f32,
    pub cyclomatic: u32,
    pub fan_in: u32,
    pub fan_out: u32,
    pub loop_depth: u32,
    pub transitive_loop_depth: u32,
    pub linear_scan_in_loop: u32,
    pub alloc_in_loop: u32,
    pub is_recursive: bool,
    /// Present only when telemetry is available
    pub telemetry_summary: Option<TelemetrySummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetrySummary {
    pub exec_time_p50_ms: f64,
    pub exec_time_p99_ms: f64,
    pub invocation_count: u64,
    pub cpu_percent: f32,
    pub is_hot_path: bool,
    pub is_bottleneck: bool,
    pub bottleneck_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskLevel {
    Low,
    Medium,
    High,
    Critical,
}

impl NodeSummary {
    pub fn from_node(node: &ChronosNode) -> Self {
        let risk_level = if let Some(t) = &node.telemetry {
            if t.is_bottleneck {
                RiskLevel::Critical
            } else if t.is_hot_path {
                RiskLevel::High
            } else if t.cpu_percent_self > 10.0 {
                RiskLevel::Medium
            } else {
                RiskLevel::Low
            }
        } else if node.heuristics.cognitive_load_score >= 70.0
            || node.heuristics.transitive_loop_depth >= 3
            || node.heuristics.linear_scan_in_loop >= 2
        {
            RiskLevel::High
        } else if node.heuristics.cognitive_load_score >= 40.0
            || node.heuristics.transitive_loop_depth >= 2
            || node.heuristics.linear_scan_in_loop >= 1
        {
            RiskLevel::Medium
        } else {
            RiskLevel::Low
        };

        let telemetry_summary = node.telemetry.as_ref().map(|t| TelemetrySummary {
            exec_time_p50_ms: t.exec_time_ms_p50,
            exec_time_p99_ms: t.exec_time_ms_p99,
            invocation_count: t.invocation_count,
            cpu_percent: t.cpu_percent_self,
            is_hot_path: t.is_hot_path,
            is_bottleneck: t.is_bottleneck,
            bottleneck_reason: t.bottleneck_reason.clone(),
        });

        NodeSummary {
            id: node.id.to_string(),
            name: node.name.clone(),
            kind: format!("{:?}", node.kind),
            file: node.location.file.to_string_lossy().replace('\\', "/"),
            line: node.location.start_line,
            end_line: node.location.end_line,
            risk_level,
            cognitive_load: node.heuristics.cognitive_load_score,
            cyclomatic: node.heuristics.cyclomatic_complexity,
            fan_in: node.heuristics.fan_in,
            fan_out: node.heuristics.fan_out,
            loop_depth: node.heuristics.loop_depth,
            transitive_loop_depth: node.heuristics.transitive_loop_depth,
            linear_scan_in_loop: node.heuristics.linear_scan_in_loop,
            alloc_in_loop: node.heuristics.alloc_in_loop,
            is_recursive: node.heuristics.is_recursive,
            telemetry_summary,
        }
    }
}

/// High-level query operations on the ChronosGraph.
pub struct GraphQueryEngine<'g> {
    pub(super) graph: &'g ChronosGraph,
}

impl<'g> GraphQueryEngine<'g> {
    pub fn new(graph: &'g ChronosGraph) -> Self {
        Self { graph }
    }

    /// Query: Find all bottleneck nodes (requires telemetry, falls back to O(N^2) static signals).
    pub fn find_bottlenecks(&self) -> QueryResult {
        let nodes = self.graph.bottleneck_nodes();
        let details: Vec<NodeSummary> = nodes.iter().map(|n| NodeSummary::from_node(n)).collect();
        let summary = if details.is_empty() {
            "✅ No bottlenecks detected in current telemetry data.".to_string()
        } else {
            format!(
                "⚠️  {} bottleneck(s) detected. Top offender: '{}' ({})",
                details.len(),
                details[0].name,
                details[0]
                    .telemetry_summary
                    .as_ref()
                    .map(|t| format!("p99={}ms, cpu={:.1}%", t.exec_time_p99_ms, t.cpu_percent))
                    .unwrap_or_default()
            )
        };

        QueryResult {
            query_type: "find_bottlenecks".to_string(),
            nodes_found: details.len(),
            summary,
            details,
        }
    }

    /// Query: Find all hot-path nodes.
    pub fn find_hot_paths(&self) -> QueryResult {
        let nodes = self.graph.hot_path_nodes();
        let details: Vec<NodeSummary> = nodes.iter().map(|n| NodeSummary::from_node(n)).collect();
        QueryResult {
            query_type: "find_hot_paths".to_string(),
            nodes_found: details.len(),
            summary: format!("🔥 {} hot-path function(s) identified.", details.len()),
            details,
        }
    }

    /// Query: What functions call the given target? (Blast-radius caller chain)
    pub fn callers_chain(&self, target_id: &NodeId, max_depth: usize) -> QueryResult {
        let mut all_callers = std::collections::HashSet::new();
        let mut queue = std::collections::VecDeque::new();

        queue.push_back((target_id.clone(), 0));

        while let Some((current_id, depth)) = queue.pop_front() {
            if depth >= max_depth {
                continue;
            }

            for caller in self.graph.callers_of(&current_id) {
                if all_callers.insert(caller.id.clone()) {
                    queue.push_back((caller.id.clone(), depth + 1));
                }
            }
        }

        let details: Vec<NodeSummary> = all_callers
            .into_iter()
            .filter_map(|id| self.graph.get_node(&id))
            .map(NodeSummary::from_node)
            .collect();

        let target_name = self
            .graph
            .get_node(target_id)
            .map(|n| n.name.as_str())
            .unwrap_or("unknown");

        QueryResult {
            query_type: "callers_chain".to_string(),
            nodes_found: details.len(),
            summary: format!(
                "📡 '{}' is called by {} function(s) (up to depth {}).",
                target_name,
                details.len(),
                max_depth
            ),
            details,
        }
    }

    /// Query: What test cases cover a given function?
    pub fn covering_tests(&self, target_id: &NodeId) -> QueryResult {
        let tests = self.graph.find_covering_tests(target_id);
        let details: Vec<NodeSummary> = tests.iter().map(|n| NodeSummary::from_node(n)).collect();
        let target_name = self
            .graph
            .get_node(target_id)
            .map(|n| n.name.as_str())
            .unwrap_or("unknown");
        QueryResult {
            query_type: "covering_tests".to_string(),
            nodes_found: details.len(),
            summary: format!(
                "🧪 Found {} test case(s) that cover '{}'. Mutation arena will run only these.",
                details.len(),
                target_name
            ),
            details,
        }
    }

    /// Query: Functions with high cognitive complexity (cold-start quality signal).
    pub fn high_complexity_functions(&self, min_score: f32) -> QueryResult {
        let mut nodes: Vec<&ChronosNode> = self
            .graph
            .nodes_by_kind(&NodeKind::Function)
            .into_iter()
            .filter(|n| n.heuristics.cognitive_load_score >= min_score)
            .collect();

        nodes.sort_by(|a, b| {
            b.heuristics
                .cognitive_load_score
                .partial_cmp(&a.heuristics.cognitive_load_score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let details: Vec<NodeSummary> = nodes.iter().map(|n| NodeSummary::from_node(n)).collect();

        QueryResult {
            query_type: "high_complexity_functions".to_string(),
            nodes_found: details.len(),
            summary: format!(
                "🧩 {} function(s) with cognitive load score >= {:.0} (high refactoring risk).",
                details.len(),
                min_score
            ),
            details,
        }
    }
}

/// Seam alias highlighting the deepened index role of `GraphQueryEngine`.
pub type CodeIndex<'g> = GraphQueryEngine<'g>;

/// File/line/byte location resolved across the `SemanticResolver` seam.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticReference {
    pub file: String,
    /// 1-based line number.
    pub line: usize,
    /// 1-based column (UTF-8 / UTF-16 character index when known).
    pub column: usize,
    #[serde(default)]
    pub start_byte: Option<usize>,
    #[serde(default)]
    pub end_byte: Option<usize>,
    #[serde(default)]
    pub is_definition: bool,
}

/// Semantic diagnostics + caller/callee summary returned across the `SemanticResolver` seam.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticDiagnosticsSummary {
    pub adapter_name: String,
    pub resolved_symbol: Option<String>,
    pub callers: Vec<String>,
    pub callees: Vec<String>,
    pub compiler_diagnostics: Vec<String>,
    #[serde(default)]
    pub references: Vec<SemanticReference>,
    #[serde(default)]
    pub coverage: Option<CoverageReport>,
    #[serde(default)]
    pub residual_unknowns: Vec<String>,
}

/// Ports & Adapters seam unifying fast in-process Tree-sitter resolution (`AstSemanticAdapter`)
/// and optional `v1.8` compiler-grade LSP resolution (`LspAdapter`).
pub trait SemanticResolver: Send + Sync {
    fn adapter_name(&self) -> &'static str;
    fn resolve_references(&self, symbol: &str, file_hint: Option<&str>) -> SemanticDiagnosticsSummary;
}

/// Default `<15ms` zero-dependency adapter backed by the in-memory `ChronosGraph`.
pub struct AstSemanticAdapter<'g> {
    graph: &'g ChronosGraph,
}

impl<'g> AstSemanticAdapter<'g> {
    pub fn new(graph: &'g ChronosGraph) -> Self {
        Self { graph }
    }
}

impl<'g> SemanticResolver for AstSemanticAdapter<'g> {
    fn adapter_name(&self) -> &'static str {
        "chronos-ast-adapter"
    }

    fn resolve_references(&self, symbol: &str, file_hint: Option<&str>) -> SemanticDiagnosticsSummary {
        let (cov, residual_unknowns, _) = CoverageReport::from_graph(self.graph);
        let coverage = Some(cov);
        if let Some(node) = self.graph.resolve_first_symbol(symbol, file_hint) {
            let callers = self.graph.callers_of(&node.id);
            let mut references = vec![SemanticReference {
                file: node.location.file.to_string_lossy().replace('\\', "/"),
                line: node.location.start_line,
                column: 1,
                start_byte: Some(node.location.start_byte),
                end_byte: Some(node.location.end_byte),
                is_definition: true,
            }];
            for caller in &callers {
                references.push(SemanticReference {
                    file: caller.location.file.to_string_lossy().replace('\\', "/"),
                    line: caller.location.start_line,
                    column: 1,
                    start_byte: Some(caller.location.start_byte),
                    end_byte: Some(caller.location.end_byte),
                    is_definition: false,
                });
            }
            SemanticDiagnosticsSummary {
                adapter_name: self.adapter_name().to_string(),
                resolved_symbol: Some(node.qualified_name.clone()),
                callers: callers.into_iter().map(|n| n.name.clone()).collect(),
                callees: self
                    .graph
                    .callees_of(&node.id)
                    .into_iter()
                    .map(|n| n.name.clone())
                    .collect(),
                compiler_diagnostics: Vec::new(),
                references,
                coverage,
                residual_unknowns,
            }
        } else {
            SemanticDiagnosticsSummary {
                adapter_name: self.adapter_name().to_string(),
                resolved_symbol: None,
                callers: Vec::new(),
                callees: Vec::new(),
                compiler_diagnostics: Vec::new(),
                references: Vec::new(),
                coverage,
                residual_unknowns,
            }
        }
    }
}

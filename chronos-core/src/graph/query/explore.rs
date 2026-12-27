//! # Architecture Overview & 1-Call Context Explorer
//!
//! Provides workspace architecture synthesis (`get_architecture`) and progressive
//! single-call context bundling (`explore_graph`, `explore_graph_with_options`).

use crate::blast_radius::ImpactAnalyzer;
use crate::graph::schema::{ArchCluster, ChronosNode, NodeKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use super::audit::{FourAngleDiagnostic, VerificationSurface};
use super::search::{CodeSnippetResult, GraphSearchRequest, ScoredNodeMatch};
use super::{GraphQueryEngine, NodeSummary};

/// Workspace architecture overview with community clusters and algorithmic bottleneck candidates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchitectureReport {
    pub total_nodes: usize,
    pub total_edges: usize,
    pub languages: HashMap<String, usize>,
    pub node_counts_by_kind: HashMap<String, usize>,
    pub clusters: Vec<ArchCluster>,
    pub entry_points: Vec<NodeSummary>,
    pub top_pagerank_hubs: Vec<ScoredNodeMatch>,
    pub algorithmic_hotspots: Vec<NodeSummary>,
}

/// Compact inline blast-radius summary attached to `chronos_explore` bundles when `include_blast_radius: true`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploreBlastSummary {
    pub risk_zone: String,
    pub impact_score: f32,
    pub direct_callers_count: usize,
    pub transitive_callers_count: usize,
    pub affected_routes: Vec<String>,
}

/// Progressive options controlling `chronos_explore` token budget, depth, and batch queries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploreOptions {
    #[serde(default)]
    pub queries: Vec<String>,
    #[serde(default)]
    pub file_filter: Option<String>,
    #[serde(default)]
    pub max_symbols: usize,
    #[serde(default = "default_explore_true")]
    pub include_body: bool,
    #[serde(default = "default_explore_depth")]
    pub depth: usize,
    #[serde(default)]
    pub include_blast_radius: bool,
}

fn default_explore_true() -> bool {
    true
}

fn default_explore_depth() -> usize {
    1
}

impl Default for ExploreOptions {
    fn default() -> Self {
        Self {
            queries: Vec::new(),
            file_filter: None,
            max_symbols: 3,
            include_body: true,
            depth: 1,
            include_blast_radius: false,
        }
    }
}

/// Complete context bundle for a single symbol returned by `chronos_explore`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploreSymbolBundle {
    pub score: f32,
    pub snippet: CodeSnippetResult,
    pub verification_surfaces: Vec<VerificationSurface>,
    pub four_angle_diagnostics: Vec<FourAngleDiagnostic>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blast_radius: Option<ExploreBlastSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children_outline: Vec<NodeSummary>,
}

/// 1-Call Subagent Context (`chronos_explore`) combining BM25 search, verbatim source code,
/// caller/callee topology, verification surfaces, and 4-angle review diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExploreResponse {
    pub query: String,
    pub symbols_returned: usize,
    pub total_matches: usize,
    pub summary: String,
    pub bundles: Vec<ExploreSymbolBundle>,
    pub verification_surfaces: Vec<VerificationSurface>,
    pub four_angle_diagnostics: Vec<FourAngleDiagnostic>,
}

impl<'g> GraphQueryEngine<'g> {
    /// Generate a comprehensive architecture overview: community clusters (Cohesion/Coupling),
    /// language breakdown, entry points, top PageRank hubs, and hidden O(N^2) hotspot candidates.
    pub fn get_architecture(&self, path_prefix: Option<&str>) -> ArchitectureReport {
        let normalized_prefix = path_prefix.map(|p| p.replace('\\', "/"));
        let all_nodes: Vec<&ChronosNode> = self
            .graph
            .all_nodes()
            .into_iter()
            .filter(|n| {
                normalized_prefix.as_ref().is_none_or(|pref| {
                    n.location
                        .file
                        .to_string_lossy()
                        .replace('\\', "/")
                        .contains(pref)
                })
            })
            .collect();

        let mut languages: HashMap<String, usize> = HashMap::new();
        let mut node_counts_by_kind: HashMap<String, usize> = HashMap::new();

        for node in &all_nodes {
            *node_counts_by_kind
                .entry(format!("{:?}", node.kind))
                .or_insert(0) += 1;
            let ext = node
                .location
                .file
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("unknown");
            let lang = match ext {
                "ts" | "tsx" => "TypeScript",
                "js" | "jsx" | "mjs" | "cjs" => "JavaScript",
                "py" => "Python",
                "rs" => "Rust",
                "go" => "Go",
                "c" | "h" => "C",
                "cpp" | "cc" | "cxx" | "hpp" => "C++",
                "java" => "Java",
                other => other,
            };
            *languages.entry(lang.to_string()).or_insert(0) += 1;
        }

        let pagerank = self.graph.compute_pagerank(15, 0.85);
        let mut hubs: Vec<ScoredNodeMatch> = all_nodes
            .iter()
            .filter(|n| matches!(n.kind, NodeKind::Function | NodeKind::Class))
            .map(|n| {
                let pr = pagerank.get(&n.id).copied().unwrap_or(0.0);
                ScoredNodeMatch {
                    score: (pr * 100.0) as f32,
                    pagerank: pr,
                    node: NodeSummary::from_node(n),
                }
            })
            .collect();
        hubs.sort_by(|a, b| {
            b.pagerank
                .partial_cmp(&a.pagerank)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hubs.truncate(10);

        let entry_points: Vec<NodeSummary> = all_nodes
            .iter()
            .filter(|n| {
                matches!(n.kind, NodeKind::ApiRoute)
                    || (n.kind == NodeKind::Function
                        && n.heuristics.fan_in == 0
                        && n.heuristics.fan_out > 0)
            })
            .take(15)
            .map(|n| NodeSummary::from_node(n))
            .collect();

        let mut algorithmic_hotspots: Vec<NodeSummary> = all_nodes
            .iter()
            .filter(|n| {
                n.heuristics.transitive_loop_depth >= 2
                    || n.heuristics.linear_scan_in_loop >= 1
                    || n.heuristics.is_recursive
            })
            .map(|n| NodeSummary::from_node(n))
            .collect();
        algorithmic_hotspots.sort_by(|a, b| {
            b.transitive_loop_depth
                .cmp(&a.transitive_loop_depth)
                .then_with(|| b.linear_scan_in_loop.cmp(&a.linear_scan_in_loop))
                .then_with(|| {
                    b.cognitive_load
                        .partial_cmp(&a.cognitive_load)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        algorithmic_hotspots.truncate(15);

        let clusters = self.graph.detect_communities();

        ArchitectureReport {
            total_nodes: all_nodes.len(),
            total_edges: self.graph.edge_count(),
            languages,
            node_counts_by_kind,
            clusters,
            entry_points,
            top_pagerank_hubs: hubs,
            algorithmic_hotspots,
        }
    }

    /// 1-Call Subagent Context (`chronos_explore`):
    /// Answers code exploration questions in a single call by returning the top matching symbols,
    /// their verbatim source snippets, caller/callee chains, covering tests, user-facing
    /// verification surfaces, and 4-angle code review diagnostics.
    pub fn explore_graph(
        &self,
        query: &str,
        file_filter: Option<&str>,
        max_symbols: usize,
    ) -> ExploreResponse {
        self.explore_graph_with_options(
            query,
            &ExploreOptions {
                queries: Vec::new(),
                file_filter: file_filter.map(|s| s.to_string()),
                max_symbols,
                include_body: true,
                depth: 1,
                include_blast_radius: false,
            },
        )
    }

    /// Progressive multi-query `chronos_explore` supporting `Parent/*` wildcard outlines,
    /// `include_body: false` signature-only slices, `depth > 1` class child expansion,
    /// batch `queries[]`, and inline `include_blast_radius`.
    pub fn explore_graph_with_options(&self, query: &str, opts: &ExploreOptions) -> ExploreResponse {
        let cap = if opts.max_symbols == 0 {
            3
        } else {
            opts.max_symbols.min(20)
        };

        let mut raw_queries: Vec<String> = Vec::new();
        if !query.trim().is_empty() {
            raw_queries.push(query.trim().to_string());
        }
        for q in &opts.queries {
            let trimmed = q.trim();
            if !trimmed.is_empty() && !raw_queries.iter().any(|existing| existing == trimmed) {
                raw_queries.push(trimmed.to_string());
            }
        }
        if raw_queries.is_empty() {
            raw_queries.push(String::new());
        }

        let pagerank = self.graph.compute_pagerank(15, 0.85);
        let impact_analyzer = ImpactAnalyzer::new(self.graph);

        let mut total_matches = 0usize;
        let mut direct_selected: Vec<(f32, &ChronosNode)> = Vec::new();
        let mut bm25_pool: Vec<(f32, &ChronosNode)> = Vec::new();
        let mut has_keyword_query = false;
        let mut seen_direct = HashSet::new();

        let bm25_limit = (cap * 4).max(12);

        for q in &raw_queries {
            // 1. Direct/wildcard name_path resolution (`ClassName/*`, `ClassName/method`)
            if q.contains('/') || q.ends_with("/*") {
                let direct_hits = self
                    .graph
                    .resolve_symbols(q, opts.file_filter.as_deref());
                total_matches += direct_hits.len();
                for node in direct_hits {
                    if node.kind == NodeKind::File || !seen_direct.insert(node.id.clone()) {
                        continue;
                    }
                    let pr = pagerank.get(&node.id).copied().unwrap_or(0.0);
                    direct_selected.push(((100.0 + pr * 25.0) as f32, node));
                    if direct_selected.len() >= cap {
                        break;
                    }
                }
                if direct_selected.len() >= cap {
                    break;
                }
                continue;
            }

            if !q.is_empty() {
                has_keyword_query = true;
            }

            // 2. Standard BM25 + name_pattern fallback
            let mut search_res = self.search_graph(&GraphSearchRequest {
                query: if q.is_empty() {
                    None
                } else {
                    Some(q.clone())
                },
                file_pattern: opts.file_filter.clone(),
                limit: bm25_limit,
                ..Default::default()
            });

            if search_res.results.is_empty() && !q.is_empty() {
                search_res = self.search_graph(&GraphSearchRequest {
                    name_pattern: Some(q.clone()),
                    file_pattern: opts.file_filter.clone(),
                    limit: bm25_limit,
                    ..Default::default()
                });
            }

            total_matches += search_res.total;

            for hit in search_res.results.iter().filter(|m| m.node.kind != "File") {
                if let Some(node) = self
                    .graph
                    .resolve_first_symbol(&hit.node.name, Some(&hit.node.file))
                {
                    bm25_pool.push((hit.score, node));
                }
            }
        }

        let mut selected: Vec<(f32, &ChronosNode)> = direct_selected;
        let mut seen_ids: HashSet<_> = selected.iter().map(|(_, n)| n.id.clone()).collect();

        if selected.len() < cap && !bm25_pool.is_empty() {
            let remaining = cap - selected.len();
            let ranked_bm25 = if has_keyword_query {
                self.fuse_bm25_with_ppr(bm25_pool, opts.file_filter.as_deref(), remaining + selected.len())
            } else {
                bm25_pool
            };
            for (score, node) in ranked_bm25 {
                if seen_ids.insert(node.id.clone()) {
                    selected.push((score, node));
                    if selected.len() >= cap {
                        break;
                    }
                }
            }
        }

        // If depth > 1 and a Class node was selected, expand its immediate children (`Class/*`)
        if opts.depth > 1 && selected.len() < cap {
            let class_names: Vec<(String, String)> = selected
                .iter()
                .filter(|(_, n)| n.kind == NodeKind::Class)
                .map(|(_, n)| {
                    (
                        n.name.clone(),
                        n.location.file.to_string_lossy().replace('\\', "/"),
                    )
                })
                .collect();
            for (cname, cfile) in class_names {
                let children = self
                    .graph
                    .resolve_symbols(&format!("{cname}/*"), Some(&cfile));
                for child in children {
                    if seen_ids.insert(child.id.clone()) {
                        let pr = pagerank.get(&child.id).copied().unwrap_or(0.0);
                        selected.push(((50.0 + pr * 25.0) as f32, child));
                        if selected.len() >= cap {
                            break;
                        }
                    }
                }
                if selected.len() >= cap {
                    break;
                }
            }
        }

        let mut bundles = Vec::new();
        let mut all_surfaces = Vec::new();
        let mut seen_surfaces = HashSet::new();
        let mut all_diagnostics = Vec::new();

        let mut fresh_cache = HashMap::new();
        for (score, node) in selected.into_iter().take(cap) {
            if let Some(snippet) =
                self.build_snippet_for_node_cached(node, opts.include_body, &mut fresh_cache)
            {
                let surfaces = self.trace_verification_surfaces(&node.id, 5);
                let diags = self.audit_four_angles(&node.id);

                for s in &surfaces {
                    let key = format!("{}:{}:{}", s.surface_kind, s.file, s.name);
                    if seen_surfaces.insert(key) {
                        all_surfaces.push(s.clone());
                    }
                }
                all_diagnostics.extend(diags.clone());

                let blast_radius = if opts.include_blast_radius {
                    let report = impact_analyzer.analyze(&node.id, false);
                    Some(ExploreBlastSummary {
                        risk_zone: report.overall_risk.label().to_string(),
                        impact_score: report.impact_score,
                        direct_callers_count: report.direct_callers_count,
                        transitive_callers_count: report.transitive_callers_count,
                        affected_routes: report.affected_routes,
                    })
                } else {
                    None
                };

                let children_outline = if node.kind == NodeKind::Class && opts.depth > 1 {
                    let file_str = node.location.file.to_string_lossy().replace('\\', "/");
                    self.graph
                        .resolve_symbols(&format!("{}/*", node.name), Some(&file_str))
                        .into_iter()
                        .filter(|c| c.id != node.id)
                        .map(NodeSummary::from_node)
                        .collect()
                } else {
                    Vec::new()
                };

                bundles.push(ExploreSymbolBundle {
                    score,
                    snippet,
                    verification_surfaces: surfaces,
                    four_angle_diagnostics: diags,
                    blast_radius,
                    children_outline,
                });
            }
        }

        let display_query = raw_queries.join(", ");
        let summary = if bundles.is_empty() {
            format!(
                "No symbols matched query '{}'. Try broader keywords or call chronos_get_architecture.",
                display_query
            )
        } else {
            format!(
                "Explored {} symbol(s) for '{}' (out of {} matches, include_body={}) with {} verification surface(s) and {} 4-angle review diagnostic(s).",
                bundles.len(),
                display_query,
                total_matches,
                opts.include_body,
                all_surfaces.len(),
                all_diagnostics.len()
            )
        };

        ExploreResponse {
            query: display_query,
            symbols_returned: bundles.len(),
            total_matches,
            summary,
            bundles,
            verification_surfaces: all_surfaces,
            four_angle_diagnostics: all_diagnostics,
        }
    }
}

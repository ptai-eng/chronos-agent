//! # Impact Matrix — Blast-Radius Risk Engine
//!
//! Computes the impact score for a code change (git diff or node mutation).
//!
//! ## Risk Zones (3-tier)
//! - 🔴 Zone 1 CRITICAL: Direct callers + API routes with contract changes
//! - 🟡 Zone 2 HIGH: Transitive callers through hot-path functions  
//! - 🟠 Zone 3 MEDIUM: Performance-sensitive paths that may be affected

use crate::graph::algorithms::PprDirection;
use crate::graph::query::{GraphQueryEngine, VerificationSurface};
use crate::graph::schema::{ChronosGraph, ChronosNode, NodeId, NodeKind};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

/// Weight constants for impact score calculation
const W1_CALL_DEPTH: f32 = 0.4;
const W2_TELEMETRY_HOTNESS: f32 = 0.4;
const W3_CONTRACT_SEVERITY: f32 = 0.2;
const MAX_BLAST_DEPTH: usize = 5;
const TRANSITIVE_DEPTH_DECAY: f32 = 0.72;

/// Risk zone classification
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum RiskZone {
    /// 🟢 Safe — No blast radius detected
    Safe,
    /// 🟡 Medium — Some indirect impact possible
    Medium,
    /// 🟠 High — Hot path affected or many callers
    High,
    /// 🔴 Critical — Direct API contract change + hot path
    Critical,
}

impl RiskZone {
    pub fn emoji(&self) -> &'static str {
        match self {
            RiskZone::Safe => "🟢",
            RiskZone::Medium => "🟡",
            RiskZone::High => "🟠",
            RiskZone::Critical => "🔴",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            RiskZone::Safe => "SAFE",
            RiskZone::Medium => "MEDIUM",
            RiskZone::High => "HIGH",
            RiskZone::Critical => "CRITICAL",
        }
    }

    pub fn from_score(score: f32) -> Self {
        if score >= 0.75 { RiskZone::Critical }
        else if score >= 0.50 { RiskZone::High }
        else if score >= 0.25 { RiskZone::Medium }
        else { RiskZone::Safe }
    }
}

/// A single affected node in the blast radius
#[derive(Debug, Serialize, Deserialize)]
pub struct AffectedNode {
    pub node_name: String,
    pub file: String,
    pub line: usize,
    pub risk_zone: RiskZone,
    pub reason: String,
    pub impact_score: f32,
}

/// Coverage and completeness diagnostics for call-graph and runtime telemetry
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    pub call_edges_available: bool,
    pub completeness: String, // "complete" | "partial" | "unknown"
    pub resolved_calls: usize,
    #[serde(default)]
    pub external_calls: usize,
    pub unresolved_calls: usize,
    pub telemetry_hydrated: bool,
}

impl Default for CoverageReport {
    fn default() -> Self {
        Self {
            call_edges_available: false,
            completeness: "unknown".to_string(),
            resolved_calls: 0,
            external_calls: 0,
            unresolved_calls: 0,
            telemetry_hydrated: false,
        }
    }
}

impl CoverageReport {
    /// Unified single source of truth computing call-graph + telemetry coverage and uncertainty bounds.
    pub fn from_graph(graph: &ChronosGraph) -> (Self, Vec<String>, f32) {
        let status = graph.status_report();
        let call_edges_available = status.total_edges > 0;
        let telemetry_hydrated = status.hydrated_nodes > 0;
        let completeness = if !call_edges_available {
            "unknown".to_string()
        } else if status.unresolved_calls == 0 && telemetry_hydrated {
            "complete".to_string()
        } else {
            "partial".to_string()
        };

        let mut unknowns = Vec::new();
        let mut uncertainty: f32 = 0.05;

        if !call_edges_available {
            unknowns.push(
                "0 call edges in graph: callers may be unobserved if dependent files were not analyzed".to_string()
            );
            uncertainty += 0.20;
        }
        if status.external_calls > 0 {
            unknowns.push(format!(
                "{} stdlib/external library call site(s) classified outside workspace scope",
                status.external_calls
            ));
        }
        if status.unresolved_calls > 0 {
            unknowns.push(format!(
                "{} dynamic/ambiguous workspace call site(s) could not be statically resolved",
                status.unresolved_calls
            ));
            uncertainty += 0.10;
        }
        if !telemetry_hydrated {
            unknowns.push(
                "Runtime telemetry is cold; hot-path weighting uses static complexity + PageRank fallback".to_string()
            );
            uncertainty += 0.15;
        }

        (
            Self {
                call_edges_available,
                completeness,
                resolved_calls: status.resolved_calls,
                external_calls: status.external_calls,
                unresolved_calls: status.unresolved_calls,
                telemetry_hydrated,
            },
            unknowns,
            uncertainty,
        )
    }
}

/// Structured, line-anchored code review finding with concrete failure scenario.
/// Inspired by Anthropic Claude Code `report-findings-tool.md` and OpenAI Codex `codex-auto-review.md`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuredFinding {
    pub file: String,
    /// 1-indexed source line number
    pub line: usize,
    pub summary: String,
    /// Concise title (<= 60 characters)
    pub short_summary: String,
    /// Concrete trigger -> propagation -> observable failure sequence
    pub failure_scenario: String,
    /// `"correctness"` | `"efficiency"` | `"simplification"` | `"test-coverage"`
    pub category: String,
    /// `"CONFIRMED"` | `"PLAUSIBLE"`
    pub verdict: String,
}

/// The full blast-radius analysis report
#[derive(Debug, Serialize, Deserialize)]
pub struct BlastRadiusReport {
    /// The changed function(s) that triggered the analysis
    pub changed_nodes: Vec<String>,
    /// Overall risk zone for this change
    pub overall_risk: RiskZone,
    /// Overall impact score (0.0..=1.0)
    pub impact_score: f32,
    /// Uncertainty interval (lower_bound, upper_bound) in 0.0..=1.0
    #[serde(default)]
    pub confidence_interval: (f32, f32),
    /// Structural centrality score (PageRank) of the primary changed symbol
    #[serde(default)]
    pub pagerank_score: f64,
    /// Explicit call-graph & telemetry coverage status
    #[serde(default)]
    pub coverage: CoverageReport,
    /// Unresolved edges or missing runtime signals that bound confidence
    #[serde(default)]
    pub residual_unknowns: Vec<String>,
    /// All affected nodes, organized by risk zone
    pub affected_nodes: Vec<AffectedNode>,
    /// API routes that will be impacted
    pub affected_routes: Vec<String>,
    /// Number of direct callers impacted
    pub direct_callers_count: usize,
    /// Number of transitive callers impacted
    pub transitive_callers_count: usize,
    /// Whether any hot-path nodes are in the blast radius
    pub hot_path_affected: bool,
    /// Whether any contract-breaking changes were detected
    pub contract_breaking: bool,
    /// Real user-facing entrypoints (`ApiRoute`, `CliCommand`, `RootEntrypoint`, `TestCase`)
    /// traced backwards from the changed node(s)
    #[serde(default)]
    pub verification_surfaces: Vec<VerificationSurface>,
    /// Line-anchored structured findings with concrete failure scenarios
    #[serde(default)]
    pub structured_findings: Vec<StructuredFinding>,
}

impl BlastRadiusReport {
    /// Whether this report warrants a full HTML dashboard
    pub fn needs_visual_dashboard(&self) -> bool {
        matches!(self.overall_risk, RiskZone::High | RiskZone::Critical)
    }
}

struct MultiHopCallers<'g> {
    direct: Vec<&'g ChronosNode>,
    transitive: Vec<(&'g ChronosNode, usize)>,
    routes: Vec<String>,
    seen: HashSet<String>,
}

/// The impact analysis engine
pub struct ImpactAnalyzer<'g> {
    graph: &'g ChronosGraph,
}

impl<'g> ImpactAnalyzer<'g> {
    pub fn new(graph: &'g ChronosGraph) -> Self {
        Self { graph }
    }

    fn build_coverage_and_unknowns(&self) -> (CoverageReport, Vec<String>, f32) {
        CoverageReport::from_graph(self.graph)
    }

    fn collect_multihop_callers(&self, seeds: &[&NodeId]) -> MultiHopCallers<'g> {
        let mut seen: HashSet<String> = seeds.iter().map(|id| id.to_string()).collect();
        let mut seen_routes: HashSet<String> = HashSet::new();
        let mut routes: Vec<String> = Vec::new();
        let mut queue: VecDeque<(NodeId, usize)> =
            seeds.iter().map(|&id| (id.clone(), 0usize)).collect();
        let mut direct: Vec<&'g ChronosNode> = Vec::new();
        let mut transitive: Vec<(&'g ChronosNode, usize)> = Vec::new();

        while let Some((curr_id, depth)) = queue.pop_front() {
            if depth >= MAX_BLAST_DEPTH {
                continue;
            }
            let next_depth = depth + 1;
            for caller in self.graph.callers_of(&curr_id) {
                if !seen.insert(caller.id.to_string()) {
                    continue;
                }
                if matches!(caller.kind, NodeKind::ApiRoute)
                    && seen_routes.insert(caller.name.clone())
                {
                    routes.push(caller.name.clone());
                }
                if next_depth == 1 {
                    direct.push(caller);
                } else {
                    transitive.push((caller, next_depth));
                }
                queue.push_back((caller.id.clone(), next_depth));
            }
        }

        MultiHopCallers { direct, transitive, routes, seen }
    }

    /// Analyze the blast radius of changing a specific node.
    pub fn analyze(&self, changed_node_id: &NodeId, contract_breaking: bool) -> BlastRadiusReport {
        let changed_node = match self.graph.get_node(changed_node_id) {
            Some(n) => n,
            None => return self.empty_report(changed_node_id, contract_breaking),
        };

        let mut affected_nodes: Vec<AffectedNode> = vec![];
        let mut hot_path_affected = false;

        let pagerank_map = self.graph.compute_pagerank(20, 0.85);
        let pagerank_score = pagerank_map.get(changed_node_id).copied().unwrap_or(0.0);
        let reverse_ppr = self.graph.compute_personalized_pagerank(
            &[(changed_node_id.clone(), 1.0)],
            PprDirection::Reverse,
            20,
            0.85,
        );

        let MultiHopCallers {
            direct: direct_callers,
            transitive: transitive_callers,
            routes: affected_routes,
            mut seen,
        } = self.collect_multihop_callers(&[changed_node_id]);

        let max_caller_ppr = direct_callers
            .iter()
            .map(|n| reverse_ppr.get(&n.id).copied().unwrap_or(0.0))
            .chain(
                transitive_callers
                    .iter()
                    .map(|(n, _)| reverse_ppr.get(&n.id).copied().unwrap_or(0.0)),
            )
            .fold(0.0_f64, f64::max);

        // Zone 1: Direct callers (hop 1)
        let direct_count = direct_callers.len();
        let mut zone1_nodes: Vec<AffectedNode> = Vec::with_capacity(direct_count);
        for caller in &direct_callers {
            let is_hot = caller.telemetry.as_ref().is_some_and(|t| t.is_hot_path);
            if is_hot {
                hot_path_affected = true;
            }
            let ppr = reverse_ppr.get(&caller.id).copied().unwrap_or(0.0);
            let norm_ppr = if max_caller_ppr > 0.0 { (ppr / max_caller_ppr) as f32 } else { 0.0 };
            let base = if contract_breaking { 0.85 } else { 0.65 };

            zone1_nodes.push(AffectedNode {
                node_name: caller.name.clone(),
                file: caller.location.file.to_string_lossy().to_string(),
                line: caller.location.start_line,
                risk_zone: if is_hot || contract_breaking { RiskZone::Critical } else { RiskZone::High },
                reason: if contract_breaking {
                    "Direct caller + contract breaking change".to_string()
                } else {
                    "Direct caller".to_string()
                },
                impact_score: (base + 0.15 * norm_ppr).min(1.0),
            });
        }
        zone1_nodes.sort_by(|a, b| {
            b.impact_score
                .partial_cmp(&a.impact_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.node_name.cmp(&b.node_name))
        });
        affected_nodes.extend(zone1_nodes);

        // Zone 2: Transitive callers (hops 2..=MAX_BLAST_DEPTH), ranked by reverse PPR & depth decay
        let transitive_count = transitive_callers.len();
        let mut weighted_transitive = 0.0_f32;
        let mut zone2_scored: Vec<(f64, AffectedNode)> = Vec::with_capacity(transitive_count);
        for (trans_caller, hop) in &transitive_callers {
            let is_hot = trans_caller.telemetry.as_ref().is_some_and(|t| t.is_hot_path);
            if is_hot {
                hot_path_affected = true;
            }
            let depth_decay = TRANSITIVE_DEPTH_DECAY.powi((*hop as i32) - 1);
            weighted_transitive += depth_decay;
            let ppr = reverse_ppr.get(&trans_caller.id).copied().unwrap_or(0.0);
            let norm_ppr = if max_caller_ppr > 0.0 { (ppr / max_caller_ppr) as f32 } else { 0.0 };
            let hot_bonus = if is_hot { 0.20 } else { 0.0 };
            let score = (0.15 + 0.30 * depth_decay + 0.20 * norm_ppr + hot_bonus).clamp(0.15, 0.85);

            zone2_scored.push((
                ppr,
                AffectedNode {
                    node_name: trans_caller.name.clone(),
                    file: trans_caller.location.file.to_string_lossy().to_string(),
                    line: trans_caller.location.start_line,
                    risk_zone: if is_hot { RiskZone::High } else { RiskZone::Medium },
                    reason: format!("Transitive caller (hop {hop}, ppr={ppr:.3})"),
                    impact_score: score,
                },
            ));
        }
        zone2_scored.sort_by(|a, b| {
            b.1.impact_score
                .partial_cmp(&a.1.impact_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
                .then_with(|| a.1.node_name.cmp(&b.1.node_name))
        });
        affected_nodes.extend(zone2_scored.into_iter().map(|(_, node)| node));

        // Zone 2.5: 5th-Dimension Git Temporal Co-Change Coupling (EdgeKind::CoChangesWith)
        let co_change_partners = self.graph.co_change_partners_of(changed_node_id);
        let mut structured_findings: Vec<StructuredFinding> = Vec::new();
        let changed_file = changed_node.location.file.to_string_lossy().replace('\\', "/");
        let changed_line = changed_node.location.start_line.max(1);

        if contract_breaking {
            for caller in direct_callers.iter().take(3) {
                let caller_file = caller.location.file.to_string_lossy().replace('\\', "/");
                let caller_line = caller.location.start_line.max(1);
                structured_findings.push(make_finding(
                    caller_file.clone(),
                    caller_line,
                    format!("Contract-breaking modification in '{}' directly impacts caller '{}'", changed_node.name, caller.name),
                    &format!("Contract break on caller '{}'", caller.name),
                    format!("When '{}' is invoked at {}:{}, incompatible signature or return invariants in '{}' will cause a compile or runtime contract failure.", caller.name, caller_file, caller_line, changed_node.name),
                    "correctness",
                    "CONFIRMED",
                ));
            }
        }
        if changed_node.heuristics.is_efficiency_hotspot() {
            structured_findings.push(make_finding(
                changed_file.clone(),
                changed_line,
                format!("Algorithmic loop amplification in '{}' (transitive_loop_depth={}, linear_scan_in_loop={}, alloc_in_loop={})", changed_node.name, changed_node.heuristics.transitive_loop_depth, changed_node.heuristics.linear_scan_in_loop, changed_node.heuristics.alloc_in_loop),
                &format!("Loop amplification in '{}'", changed_node.name),
                format!("Under non-trivial input sizes, '{}' executes nested iteration/linear scans across {} upstream caller(s), risking p99 latency spikes.", changed_node.name, direct_count + transitive_count),
                "efficiency",
                "CONFIRMED",
            ));
        }
        if changed_node.heuristics.is_simplification_candidate() {
            structured_findings.push(make_finding(
                changed_file.clone(),
                changed_line,
                format!("High control-flow complexity in '{}' (cyclomatic={}, cognitive_load={:.0})", changed_node.name, changed_node.heuristics.cyclomatic_complexity, changed_node.heuristics.cognitive_load_score),
                &format!("High branch complexity in '{}'", changed_node.name),
                format!("Modifying deeply nested branches in '{}' at {}:{} without guard-clause simplification increases unhandled edge-case regressions.", changed_node.name, changed_file, changed_line),
                "simplification",
                "PLAUSIBLE",
            ));
        }
        if self.graph.find_covering_tests(changed_node_id).is_empty()
            && (direct_count > 0 || changed_node.heuristics.cyclomatic_complexity >= 2)
        {
            structured_findings.push(make_finding(
                changed_file.clone(),
                changed_line,
                format!("Symbol '{}' has {} direct caller(s) but 0 covering TestCase edges", changed_node.name, direct_count),
                &format!("Missing test coverage for '{}'", changed_node.name),
                format!("Behavioral regressions introduced in '{}' at {}:{} will not be caught by existing unit tests before reaching {} caller(s).", changed_node.name, changed_file, changed_line, direct_count),
                "test-coverage",
                "CONFIRMED",
            ));
        }
        for (partner, confidence_pct) in co_change_partners {
            if !seen.insert(partner.id.to_string()) {
                continue;
            }
            let partner_file = partner.location.file.to_string_lossy().replace('\\', "/");
            let partner_line = partner.location.start_line.max(1);
            affected_nodes.push(AffectedNode {
                node_name: partner.name.clone(),
                file: partner.location.file.to_string_lossy().to_string(),
                line: partner.location.start_line,
                risk_zone: if confidence_pct >= 75 { RiskZone::High } else { RiskZone::Medium },
                reason: format!("Git temporal co-change partner ({}% confidence)", confidence_pct),
                impact_score: ((confidence_pct as f32) / 100.0 * 0.65).clamp(0.30, 0.65),
            });
            structured_findings.push(make_finding(
                partner_file.clone(),
                partner_line,
                format!("Temporal co-change coupling ({}% confidence) between '{}' and '{}'", confidence_pct, changed_node.name, partner.name),
                &format!("Co-change drift risk with '{}'", partner.name),
                format!("Historical commits modify '{}' ({}:{}) alongside '{}' {}% of the time; updating only one side risks schema or state desynchronization.", partner.name, partner_file, partner_line, changed_node.name, confidence_pct),
                "correctness",
                "PLAUSIBLE",
            ));
        }

        let qe = GraphQueryEngine::new(self.graph);
        let verification_surfaces = qe.trace_verification_surfaces(changed_node_id, 5);

        // Zone 3: Performance risk from changed node itself (incorporating PageRank)
        let self_impact = compute_node_impact(changed_node, contract_breaking, pagerank_score);

        // Overall impact score
        let impact_score = compute_overall_impact(
            direct_count,
            weighted_transitive,
            hot_path_affected,
            contract_breaking,
            self_impact,
        );

        let (coverage, residual_unknowns, uncertainty) = self.build_coverage_and_unknowns();
        let confidence_interval = (
            (impact_score - uncertainty).max(0.0),
            (impact_score + uncertainty).min(1.0),
        );

        let overall_risk = RiskZone::from_score(impact_score);

        BlastRadiusReport {
            changed_nodes: vec![changed_node.name.clone()],
            overall_risk,
            impact_score,
            confidence_interval,
            pagerank_score,
            coverage,
            residual_unknowns,
            affected_nodes,
            affected_routes,
            direct_callers_count: direct_count,
            transitive_callers_count: transitive_count,
            hot_path_affected,
            contract_breaking,
            verification_surfaces,
            structured_findings,
        }
    }

    /// Analyze blast radius of multiple changed nodes (git diff scenario)
    pub fn analyze_diff(&self, changed_ids: &[&NodeId]) -> BlastRadiusReport {
        let (coverage, residual_unknowns, uncertainty) = self.build_coverage_and_unknowns();
        if changed_ids.is_empty() {
            return BlastRadiusReport {
                changed_nodes: vec![],
                overall_risk: RiskZone::Safe,
                impact_score: 0.0,
                confidence_interval: (0.0, uncertainty.min(1.0)),
                pagerank_score: 0.0,
                coverage,
                residual_unknowns,
                affected_nodes: vec![],
                affected_routes: vec![],
                direct_callers_count: 0,
                transitive_callers_count: 0,
                hot_path_affected: false,
                contract_breaking: false,
                verification_surfaces: vec![],
                structured_findings: vec![],
            };
        }

        // Merge all individual reports
        let reports: Vec<BlastRadiusReport> = changed_ids.iter()
            .map(|id| self.analyze(id, false))
            .collect();

        // Compound risk: N simultaneous changes raise risk beyond any individual score.
        // Formula: base = max individual score; compound = base + sum_of_rest * 0.15 (capped at 1.0)
        // This prevents "10 medium-risk changes = still medium" false comfort.
        let mut scores: Vec<f32> = reports.iter().map(|r| r.impact_score).collect();
        scores.sort_by(|a, b| a.total_cmp(b));
        
        let max_score = scores.pop().unwrap_or(0.0);
        let compound_bonus: f32 = scores.iter()
            .map(|&s| s * 0.15)
            .sum::<f32>()
            .min(0.40); // cap bonus at +40 pp so single-file changes aren't punished
        let compound_score = (max_score + compound_bonus).min(1.0);
        let max_pagerank = reports.iter().map(|r| r.pagerank_score).fold(0.0_f64, f64::max);
        let any_hot_path = reports.iter().any(|r| r.hot_path_affected);
        let any_contract = reports.iter().any(|r| r.contract_breaking);
        let changed_names: Vec<String> = reports.iter()
            .flat_map(|r| r.changed_nodes.iter().cloned())
            .collect();
        let mut all_routes: Vec<String> = reports.iter()
            .flat_map(|r| r.affected_routes.iter().cloned())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        all_routes.sort();

        // Deduplicate direct and transitive caller counts across overlapping changed nodes.
        let dedup = self.collect_multihop_callers(changed_ids);
        let total_direct = dedup.direct.len();
        let total_transitive = dedup.transitive.len();

        let mut seen_surf = HashSet::new();
        let mut all_surfaces: Vec<VerificationSurface> = Vec::new();
        let mut seen_find = HashSet::new();
        let mut all_findings: Vec<StructuredFinding> = Vec::new();
        let mut dedup_nodes: HashMap<(String, usize, String), AffectedNode> = HashMap::new();

        for r in reports {
            for s in r.verification_surfaces {
                let key = format!("{}:{}:{}", s.surface_kind, s.file, s.name);
                if seen_surf.insert(key) {
                    all_surfaces.push(s);
                }
            }
            for f in r.structured_findings {
                let key = format!("{}:{}:{}", f.file, f.line, f.short_summary);
                if seen_find.insert(key) {
                    all_findings.push(f);
                }
            }
            for node in r.affected_nodes {
                let key = (
                    node.file.replace('\\', "/"),
                    node.line,
                    node.node_name.clone(),
                );
                dedup_nodes
                    .entry(key)
                    .and_modify(|existing| {
                        let incoming_direct = node.reason.starts_with("Direct caller");
                        let existing_direct = existing.reason.starts_with("Direct caller");
                        if node.impact_score > existing.impact_score
                            || (incoming_direct && !existing_direct)
                        {
                            existing.impact_score = existing.impact_score.max(node.impact_score);
                            existing.reason = node.reason.clone();
                        }
                        if node.risk_zone > existing.risk_zone {
                            existing.risk_zone = node.risk_zone.clone();
                        }
                    })
                    .or_insert(node);
            }
        }

        let mut all_nodes: Vec<AffectedNode> = dedup_nodes.into_values().collect();
        all_nodes.sort_by(|a, b| {
            b.impact_score
                .partial_cmp(&a.impact_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.node_name.cmp(&b.node_name))
        });

        BlastRadiusReport {
            changed_nodes: changed_names,
            overall_risk: RiskZone::from_score(compound_score),
            impact_score: compound_score,
            confidence_interval: (
                (compound_score - uncertainty).max(0.0),
                (compound_score + uncertainty).min(1.0),
            ),
            pagerank_score: max_pagerank,
            coverage,
            residual_unknowns,
            affected_nodes: all_nodes,
            affected_routes: all_routes,
            direct_callers_count: total_direct,
            transitive_callers_count: total_transitive,
            hot_path_affected: any_hot_path,
            contract_breaking: any_contract,
            verification_surfaces: all_surfaces,
            structured_findings: all_findings,
        }
    }

    fn empty_report(&self, id: &NodeId, contract_breaking: bool) -> BlastRadiusReport {
        let (coverage, mut residual_unknowns, uncertainty) = self.build_coverage_and_unknowns();
        residual_unknowns.push(format!("Target node `{}` not found in graph", id));
        let score = if contract_breaking { 0.3 } else { 0.0 };
        BlastRadiusReport {
            changed_nodes: vec![id.to_string()],
            overall_risk: if contract_breaking { RiskZone::Medium } else { RiskZone::Safe },
            impact_score: score,
            confidence_interval: ((score - uncertainty).max(0.0), (score + uncertainty).min(1.0)),
            pagerank_score: 0.0,
            coverage,
            residual_unknowns,
            affected_nodes: vec![],
            affected_routes: vec![],
            direct_callers_count: 0,
            transitive_callers_count: 0,
            hot_path_affected: false,
            contract_breaking,
            verification_surfaces: vec![],
            structured_findings: vec![],
        }
    }
}

fn make_finding(
    file: String,
    line: usize,
    summary: String,
    short: &str,
    failure_scenario: String,
    category: &str,
    verdict: &str,
) -> StructuredFinding {
    StructuredFinding {
        file,
        line,
        summary,
        short_summary: truncate_60(short),
        failure_scenario,
        category: category.to_string(),
        verdict: verdict.to_string(),
    }
}

fn truncate_60(s: &str) -> String {
    if s.chars().count() <= 60 {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(57).collect();
        out.push_str("...");
        out
    }
}

/// Compute impact contribution from the changed node itself
fn compute_node_impact(node: &ChronosNode, contract_breaking: bool, pagerank_score: f64) -> f32 {
    let telemetry_hotness = if let Some(t) = &node.telemetry {
        if t.is_bottleneck { 1.0 }
        else if t.is_hot_path { 0.6 }
        else { t.cpu_percent_self / 100.0 }
    } else {
        let cog = (node.heuristics.cognitive_load_score / 100.0).min(1.0) * 0.5;
        let pr_boost = (pagerank_score as f32 * 1.5).min(0.5);
        (cog + pr_boost).min(1.0)
    };

    let contract_score = if contract_breaking { 1.0 } else { 0.0 };
    let call_depth_score = (node.heuristics.fan_in as f32 / 20.0).min(1.0);

    W1_CALL_DEPTH * call_depth_score
        + W2_TELEMETRY_HOTNESS * telemetry_hotness
        + W3_CONTRACT_SEVERITY * contract_score
}

/// Compute the overall impact score for the blast radius
fn compute_overall_impact(
    direct_callers: usize,
    weighted_transitive_callers: f32,
    hot_path_affected: bool,
    contract_breaking: bool,
    self_impact: f32,
) -> f32 {
    // 1 direct caller → 0.25 (Medium), 2+ → approaching High
    let caller_score =
        ((direct_callers as f32 * 0.25) + (weighted_transitive_callers * 0.05)).min(0.5);
    let hot_path_bonus = if hot_path_affected { 0.25 } else { 0.0 };
    let contract_bonus = if contract_breaking { 0.25 } else { 0.0 };

    (self_impact + caller_score + hot_path_bonus + contract_bonus).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::schema::*;

    fn make_simple_graph() -> (ChronosGraph, NodeId, NodeId) {
        let mut graph = ChronosGraph::new();
        let fn_id = add_fn(&mut graph, "src/user.ts", "getUser", 5);
        let caller_id = add_fn(&mut graph, "src/api.ts", "handleRequest", 20);
        graph.add_edge(&caller_id, &fn_id, ChronosEdge::new(EdgeKind::Calls)).ok();
        (graph, fn_id, caller_id)
    }

    #[test]
    fn test_blast_radius_with_callers() {
        let (graph, fn_id, _) = make_simple_graph();
        let analyzer = ImpactAnalyzer::new(&graph);
        let report = analyzer.analyze(&fn_id, false);

        assert_eq!(report.direct_callers_count, 1);
        assert!(!report.affected_nodes.is_empty());
        assert!(matches!(report.overall_risk, RiskZone::High | RiskZone::Medium | RiskZone::Critical));
    }

    #[test]
    fn test_contract_breaking_raises_risk() {
        let (graph, fn_id, _) = make_simple_graph();
        let analyzer = ImpactAnalyzer::new(&graph);
        let report_no_contract = analyzer.analyze(&fn_id, false);
        let report_with_contract = analyzer.analyze(&fn_id, true);

        assert!(
            report_with_contract.impact_score >= report_no_contract.impact_score,
            "Contract breaking should raise impact score"
        );
    }

    #[test]
    fn test_safe_report_for_isolated_function() {
        let mut graph = ChronosGraph::new();
        let fn_id = NodeId::new("src/isolated.ts", "unusedHelper", &NodeKind::Function);
        let fn_node = ChronosNode::new(
            fn_id.clone(),
            NodeKind::Function,
            "unusedHelper",
            "isolated::unusedHelper",
            SourceLocation::lines("src/isolated.ts", 1, 5),
        );
        graph.add_node(fn_node);

        let analyzer = ImpactAnalyzer::new(&graph);
        let report = analyzer.analyze(&fn_id, false);

        assert_eq!(report.direct_callers_count, 0);
        assert!(matches!(report.overall_risk, RiskZone::Safe | RiskZone::Medium));
    }

    #[test]
    fn test_risk_zone_from_score() {
        assert_eq!(RiskZone::from_score(0.9), RiskZone::Critical);
        assert_eq!(RiskZone::from_score(0.6), RiskZone::High);
        assert_eq!(RiskZone::from_score(0.3), RiskZone::Medium);
        assert_eq!(RiskZone::from_score(0.1), RiskZone::Safe);
    }

    fn add_fn(graph: &mut ChronosGraph, file: &str, name: &str, line: usize) -> NodeId {
        let id = NodeId::new(file, name, &NodeKind::Function);
        graph.add_node(ChronosNode::new(
            id.clone(),
            NodeKind::Function,
            name,
            format!("{file}::{name}"),
            SourceLocation::lines(file, line, line + 5),
        ));
        id
    }

    #[test]
    fn test_multihop_blast_radius_reaches_hop3_and_hop4_and_ranks_by_ppr() {
        let mut graph = ChronosGraph::new();
        let target = add_fn(&mut graph, "src/core.rs", "chargeCard", 10);
        let hop1 = add_fn(&mut graph, "src/pay.rs", "executePayment", 20);
        let hop2 = add_fn(&mut graph, "src/order.rs", "finalizeOrder", 30);
        let hop3 = NodeId::new("src/api.rs", "POST /checkout", &NodeKind::ApiRoute);
        graph.add_node(ChronosNode::new(
            hop3.clone(),
            NodeKind::ApiRoute,
            "POST /checkout",
            "api::POST /checkout",
            SourceLocation::lines("src/api.rs", 40, 50),
        ));
        let hop4 = add_fn(&mut graph, "src/web.rs", "submitCheckoutForm", 60);

        // hop4 -> hop3 -> hop2 -> hop1 -> target
        graph.add_edge(&hop1, &target, ChronosEdge::new(EdgeKind::Calls)).unwrap();
        graph.add_edge(&hop2, &hop1, ChronosEdge::new(EdgeKind::Calls)).unwrap();
        graph.add_edge(&hop3, &hop2, ChronosEdge::new(EdgeKind::Calls)).unwrap();
        graph.add_edge(&hop4, &hop3, ChronosEdge::new(EdgeKind::Calls)).unwrap();

        let report = ImpactAnalyzer::new(&graph).analyze(&target, false);
        assert_eq!(report.direct_callers_count, 1);
        assert_eq!(report.transitive_callers_count, 3, "Must discover hops 2, 3, and 4");
        assert!(
            report.affected_routes.contains(&"POST /checkout".to_string()),
            "ApiRoute at hop 3 must be collected into affected_routes"
        );

        let pos_hop2 = report.affected_nodes.iter().position(|n| n.node_name == "finalizeOrder").unwrap();
        let pos_hop3 = report.affected_nodes.iter().position(|n| n.node_name == "POST /checkout").unwrap();
        let pos_hop4 = report.affected_nodes.iter().position(|n| n.node_name == "submitCheckoutForm").unwrap();
        assert!(pos_hop2 < pos_hop3 && pos_hop3 < pos_hop4, "Closer/higher-PPR callers must outrank distant ones");
        assert!(report.affected_nodes[pos_hop2].impact_score > report.affected_nodes[pos_hop4].impact_score);
    }

    #[test]
    fn test_analyze_diff_deduplicates_overlapping_callers() {
        let mut graph = ChronosGraph::new();
        let fn_a = add_fn(&mut graph, "src/a.rs", "computeTax", 10);
        let fn_b = add_fn(&mut graph, "src/b.rs", "computeShipping", 20);
        let shared = add_fn(&mut graph, "src/c.rs", "checkoutOrder", 30);
        let upstream = add_fn(&mut graph, "src/d.rs", "handleCheckout", 40);

        graph.add_edge(&shared, &fn_a, ChronosEdge::new(EdgeKind::Calls)).unwrap();
        graph.add_edge(&shared, &fn_b, ChronosEdge::new(EdgeKind::Calls)).unwrap();
        graph.add_edge(&upstream, &shared, ChronosEdge::new(EdgeKind::Calls)).unwrap();

        let report = ImpactAnalyzer::new(&graph).analyze_diff(&[&fn_a, &fn_b]);
        assert_eq!(report.direct_callers_count, 1, "shared caller must not be double-counted");
        assert_eq!(report.transitive_callers_count, 1, "upstream caller must not be double-counted");
        let shared_hits = report.affected_nodes.iter().filter(|n| n.node_name == "checkoutOrder").count();
        let upstream_hits = report.affected_nodes.iter().filter(|n| n.node_name == "handleCheckout").count();
        assert_eq!(shared_hits, 1, "affected_nodes must deduplicate overlapping direct caller");
        assert_eq!(upstream_hits, 1, "affected_nodes must deduplicate overlapping transitive caller");
    }
}

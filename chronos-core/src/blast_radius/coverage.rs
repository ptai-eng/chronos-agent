//! Call-graph and telemetry coverage diagnostics extracted from `impact_matrix.rs`
//! (ADR-005 `< 800` LOC cap).

use crate::graph::schema::ChronosGraph;
use serde::{Deserialize, Serialize};

/// Counts of `Calls` edges grouped by provenance tier (`ast < scip < lsp`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeProvenanceCounts {
    pub ast: usize,
    pub scip: usize,
    pub lsp: usize,
}

/// Coverage and completeness diagnostics for call-graph and runtime telemetry.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    pub call_edges_available: bool,
    pub completeness: String, // "complete" | "partial" | "unknown"
    pub resolved_calls: usize,
    #[serde(default)]
    pub external_calls: usize,
    pub unresolved_calls: usize,
    pub telemetry_hydrated: bool,
    #[serde(default)]
    pub edge_provenance: EdgeProvenanceCounts,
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
            edge_provenance: EdgeProvenanceCounts::default(),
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
                "0 call edges in graph: callers may be unobserved if dependent files were not analyzed"
                    .to_string(),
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
                "Runtime telemetry is cold; hot-path weighting uses static complexity + PageRank fallback"
                    .to_string(),
            );
            uncertainty += 0.15;
        }

        let (ast, scip, lsp) = graph.edge_provenance_counts();
        (
            Self {
                call_edges_available,
                completeness,
                resolved_calls: status.resolved_calls,
                external_calls: status.external_calls,
                unresolved_calls: status.unresolved_calls,
                telemetry_hydrated,
                edge_provenance: EdgeProvenanceCounts { ast, scip, lsp },
            },
            unknowns,
            uncertainty,
        )
    }
}

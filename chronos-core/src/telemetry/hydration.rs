//! # Graph Hydration Engine
//!
//! Bridges the telemetry session data into the 4D Knowledge Graph.
//! Maps function names from profiler output to graph nodes.

use crate::graph::schema::{ChronosGraph, NodeId, NodeKind, TelemetrySnapshot};
use crate::graph::store::TelemetryUpsertRow;
use crate::telemetry::adapter::TelemetrySession;
use chrono::Utc;
use tracing::{debug, info};

/// Hydrate graph nodes with telemetry data from a profiling session.
///
/// Strategy: Try exact match first, then suffix match (for qualified names).
/// Nodes that don't match any profiler data remain in cold-start mode.
pub fn hydrate_graph(graph: &mut ChronosGraph, session: &TelemetrySession) -> HydrationReport {
    let mut report = HydrationReport {
        total_profiled: session.functions.len(),
        ..Default::default()
    };

    // Build a lookup: function_name → telemetry data
    let telem_lookup: std::collections::HashMap<&str, &crate::telemetry::adapter::TelemetryData> = session
        .functions
        .iter()
        .map(|f| (f.function_name.as_str(), f))
        .collect();

    // Get all executable node IDs (Function, ApiRoute) that can be hydrated
    let node_ids: Vec<NodeId> = graph
        .all_nodes()
        .into_iter()
        .filter(|n| matches!(n.kind, NodeKind::Function | NodeKind::ApiRoute))
        .map(|n| n.id.clone())
        .collect();

    let _total_session_cpu = session.functions.iter().map(|f| f.cpu_self_us).sum::<u64>().max(1);

    for node_id in node_ids {
        let node_name = graph.get_node(&node_id)
            .map(|n| n.name.clone())
            .unwrap_or_default();

        // Try to find matching telemetry data
        let telem_data = telem_lookup.get(node_name.as_str())
            .or_else(|| {
                // Suffix match: "getUser" matches "UserService::getUser", "UserService.getUser", or "pkg/user.getUser"
                telem_lookup.iter()
                    .find(|(k, _)| {
                        **k == node_name
                            || k.ends_with(&format!("::{}", node_name))
                            || k.ends_with(&format!(".{}", node_name))
                            || k.ends_with(&format!("/{}", node_name))
                    })
                    .map(|(_, v)| v)
            });

        if let Some(data) = telem_data {
            let snapshot = TelemetrySnapshot {
                captured_at: Utc::now(),
                exec_time_ms_p50: data.p50_ms(),
                exec_time_ms_p95: data.p95_ms(),
                exec_time_ms_p99: data.p99_ms(),
                alloc_delta_kb: data.alloc_delta_kb,
                invocation_count: data.invocation_count,
                is_hot_path: data.is_hot_path(),
                cpu_percent_self: data.cpu_percent_self(),
                is_bottleneck: data.is_bottleneck(),
                bottleneck_reason: data.bottleneck_reason(),
            };

            if graph.hydrate_node(&node_id, snapshot) {
                report.hydrated_count += 1;
                if data.is_bottleneck() {
                    report.bottlenecks_found += 1;
                }
                debug!("Hydrated node: {} (cpu={:.1}%)", node_name, data.cpu_percent_self());
            }
        } else {
            report.cold_count += 1;
        }
    }

    graph.last_hydrated = Some(Utc::now());

    info!(
        "Hydration complete: {}/{} nodes hydrated, {} bottlenecks found",
        report.hydrated_count,
        report.hydrated_count + report.cold_count,
        report.bottlenecks_found
    );

    report
}

/// Extract batch-persistence rows for every hydrated node in `graph` alongside
/// the ISO-8601 `last_hydrated` timestamp for `GraphStore::upsert_telemetry_batch`.
pub fn collect_telemetry_upsert_rows(graph: &ChronosGraph) -> (Vec<TelemetryUpsertRow>, String) {
    let last_hydrated = graph
        .last_hydrated
        .unwrap_or_else(Utc::now)
        .to_rfc3339();
    let mut rows: Vec<TelemetryUpsertRow> = graph
        .all_nodes()
        .into_iter()
        .filter_map(|node| {
            let t = node.telemetry.as_ref()?;
            Some(TelemetryUpsertRow {
                node_id: node.id.0.clone(),
                captured_at: t.captured_at.to_rfc3339(),
                exec_time_p50: t.exec_time_ms_p50,
                exec_time_p95: t.exec_time_ms_p95,
                exec_time_p99: t.exec_time_ms_p99,
                alloc_delta_kb: t.alloc_delta_kb,
                invocation_count: t.invocation_count,
                cpu_percent: t.cpu_percent_self,
                is_hot_path: t.is_hot_path,
                is_bottleneck: t.is_bottleneck,
                bottleneck_reason: t.bottleneck_reason.clone(),
            })
        })
        .collect();
    rows.sort_by(|a, b| a.node_id.cmp(&b.node_id));
    (rows, last_hydrated)
}

/// Report on the hydration operation
#[derive(Debug, Default)]
pub struct HydrationReport {
    pub total_profiled: usize,
    pub hydrated_count: usize,
    pub cold_count: usize,
    pub bottlenecks_found: usize,
}

impl std::fmt::Display for HydrationReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "🌡️  Hydration: {}/{} nodes now 4D | {} still cold | {} bottlenecks",
            self.hydrated_count,
            self.hydrated_count + self.cold_count,
            self.cold_count,
            self.bottlenecks_found
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::schema::*;
    use crate::telemetry::adapter::TelemetryData;

    fn make_graph_with_functions(names: &[&str]) -> ChronosGraph {
        let mut graph = ChronosGraph::new();
        for name in names {
            let id = NodeId::new("src/api.ts", name, &NodeKind::Function);
            let node = ChronosNode::new(
                id, NodeKind::Function, *name, format!("Module::{}", name),
                SourceLocation::lines("src/api.ts", 1, 10),
            );
            graph.add_node(node);
        }
        graph
    }

    fn make_session(functions: Vec<(&str, u64, u64, u64)>) -> TelemetrySession {
        let mut session = TelemetrySession::new("test");
        for (name, count, cpu_us, total_cpu) in functions {
            session.functions.push(TelemetryData {
                function_name: name.to_string(),
                execution_times_ms: vec![10.0; count as usize],
                alloc_delta_kb: 0.0,
                invocation_count: count,
                cpu_self_us: cpu_us,
                session_cpu_total_us: total_cpu,
                source_url: None,
                line_number: None,
            });
        }
        session
    }

    #[test]
    fn test_hydration_exact_match() {
        let mut graph = make_graph_with_functions(&["getUser", "processOrder"]);
        let session = make_session(vec![
            ("getUser", 100, 50_000, 100_000),
            ("processOrder", 50, 40_000, 100_000),
        ]);

        let report = hydrate_graph(&mut graph, &session);
        assert_eq!(report.hydrated_count, 2);
        assert_eq!(report.cold_count, 0);
        assert!(graph.is_hydrated());
    }

    #[test]
    fn test_hydration_partial_match() {
        let mut graph = make_graph_with_functions(&["getUser"]);
        let session = make_session(vec![
            ("UserService::getUser", 100, 50_000, 100_000),
        ]);

        let report = hydrate_graph(&mut graph, &session);
        assert_eq!(report.hydrated_count, 1, "Should match via suffix");
    }

    #[test]
    fn test_cold_nodes_remain_cold() {
        let mut graph = make_graph_with_functions(&["unusedFunc"]);
        let session = make_session(vec![
            ("someOtherFunc", 10, 1_000, 100_000),
        ]);

        let report = hydrate_graph(&mut graph, &session);
        assert_eq!(report.cold_count, 1, "Unmatched node should remain cold");
        assert_eq!(report.hydrated_count, 0);
    }

    #[test]
    fn test_bottleneck_detection_during_hydration() {
        let mut graph = make_graph_with_functions(&["slowQuery"]);
        let session = make_session(vec![
            // High CPU + many invocations = bottleneck
            ("slowQuery", 100, 80_000, 100_000),
        ]);
        // Need to add execution times to trigger bottleneck
        let mut session = session;
        session.functions[0].execution_times_ms = vec![500.0; 100]; // high p99

        let report = hydrate_graph(&mut graph, &session);
        assert_eq!(report.bottlenecks_found, 1);

        let (rows, last_hydrated) = collect_telemetry_upsert_rows(&graph);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].node_id, "src/api.ts::Function::slowQuery");
        assert!(rows[0].is_bottleneck);
        assert!(!last_hydrated.is_empty());
    }
}

use super::*;

fn make_location(file: &str, line: usize) -> SourceLocation {
    SourceLocation::lines(file, line, line + 10)
}

fn make_function_node(file: &str, name: &str) -> ChronosNode {
    let id = NodeId::new(file, name, &NodeKind::Function);
    ChronosNode::new(
        id,
        NodeKind::Function,
        name,
        format!("{file}::{name}"),
        make_location(file, 1),
    )
}

#[test]
fn test_add_and_retrieve_node() {
    let mut graph = ChronosGraph::new();
    let node = make_function_node("src/api.ts", "getUser");
    let id = node.id.clone();
    graph.add_node(node);

    let retrieved = graph.get_node(&id).expect("Node should exist");
    assert_eq!(retrieved.name, "getUser");
    assert_eq!(retrieved.kind, NodeKind::Function);
    assert!(!retrieved.is_hydrated());
}

#[test]
fn test_add_edge_calls() {
    let mut graph = ChronosGraph::new();
    let caller = make_function_node("src/api.ts", "handleRequest");
    let callee = make_function_node("src/db.ts", "queryUser");
    let caller_id = caller.id.clone();
    let callee_id = callee.id.clone();
    graph.add_node(caller);
    graph.add_node(callee);

    graph
        .add_edge(&caller_id, &callee_id, ChronosEdge::new(EdgeKind::Calls))
        .expect("Edge should be added");

    assert_eq!(graph.callers_of(&callee_id).len(), 1);
    assert_eq!(graph.callees_of(&caller_id).len(), 1);
}

#[test]
fn test_hydration() {
    let mut graph = ChronosGraph::new();
    let node = make_function_node("src/api.ts", "processOrder");
    let id = node.id.clone();
    graph.add_node(node);

    assert!(!graph.get_node(&id).unwrap().is_hydrated());

    let telemetry = TelemetrySnapshot {
        captured_at: Utc::now(),
        exec_time_ms_p50: 120.0,
        exec_time_ms_p95: 450.0,
        exec_time_ms_p99: 890.0,
        alloc_delta_kb: 512.0,
        invocation_count: 1000,
        is_hot_path: true,
        cpu_percent_self: 45.0,
        is_bottleneck: true,
        bottleneck_reason: Some("High p99 latency (890ms) with 1000 calls".to_string()),
    };

    let hydrated = graph.hydrate_node(&id, telemetry);
    assert!(hydrated);
    assert!(graph.get_node(&id).unwrap().is_hydrated());
    assert_eq!(graph.hot_path_nodes().len(), 1);
    assert_eq!(graph.bottleneck_nodes().len(), 1);
}

#[test]
fn test_cold_start_heuristics() {
    let mut graph = ChronosGraph::new();
    let mut node = make_function_node("src/complex.ts", "processEverything");
    node.heuristics.cyclomatic_complexity = 25;
    node.heuristics.fan_out = 10;
    node.heuristics.param_count = 5;
    node.heuristics.sloc = 80;
    node.heuristics.compute_cognitive_load();

    let id = node.id.clone();
    graph.add_node(node);

    let retrieved = graph.get_node(&id).unwrap();
    // High complexity → warning indicator
    assert_eq!(retrieved.risk_indicator(), "⚠️ ");
    assert!(retrieved.heuristics.cognitive_load_score >= 70.0);
}

#[test]
fn test_reachability() {
    let mut graph = ChronosGraph::new();
    let a = make_function_node("src/a.ts", "funcA");
    let b = make_function_node("src/b.ts", "funcB");
    let c = make_function_node("src/c.ts", "funcC");
    let id_a = a.id.clone();
    let id_b = b.id.clone();
    let id_c = c.id.clone();
    graph.add_node(a);
    graph.add_node(b);
    graph.add_node(c);

    graph
        .add_edge(&id_a, &id_b, ChronosEdge::new(EdgeKind::Calls))
        .unwrap();
    graph
        .add_edge(&id_b, &id_c, ChronosEdge::new(EdgeKind::Calls))
        .unwrap();

    let reachable = graph.reachable_from(&id_a);
    assert_eq!(reachable.len(), 2); // B and C
    let names: Vec<&str> = reachable.iter().map(|n| n.name.as_str()).collect();
    assert!(names.contains(&"funcB"));
    assert!(names.contains(&"funcC"));
}

#[test]
fn test_status_report() {
    let graph = ChronosGraph::new();
    let report = graph.status_report();
    assert_eq!(report.total_nodes, 0);
    assert!(!graph.is_hydrated());

    let display = report.to_string();
    assert!(display.contains("Cold"));
}

#[test]
fn test_add_edge_merges_multi_site_lines_and_max_loop_depth() {
    let mut graph = ChronosGraph::new();
    let caller = make_function_node("src/a.rs", "driver");
    let callee = make_function_node("src/b.rs", "worker");
    let caller_id = caller.id.clone();
    let callee_id = callee.id.clone();
    graph.add_node(caller);
    graph.add_node(callee);

    graph
        .add_edge(
            &caller_id,
            &callee_id,
            ChronosEdge {
                kind: EdgeKind::Calls,
                call_site_line: Some(42),
                call_site_lines: vec![42],
                call_loop_depth: 1,
                coverage_traced: false,
            },
        )
        .unwrap();
    graph
        .add_edge(
            &caller_id,
            &callee_id,
            ChronosEdge {
                kind: EdgeKind::Calls,
                call_site_line: Some(15),
                call_site_lines: vec![],
                call_loop_depth: 3,
                coverage_traced: true,
            },
        )
        .unwrap();
    graph
        .add_edge(
            &caller_id,
            &callee_id,
            ChronosEdge {
                kind: EdgeKind::Calls,
                call_site_line: Some(42),
                call_site_lines: vec![42, 99],
                call_loop_depth: 2,
                coverage_traced: false,
            },
        )
        .unwrap();

    assert_eq!(graph.edge_count(), 1);
    let edges = graph.all_edges();
    assert_eq!(edges.len(), 1);
    let edge = &edges[0].2;
    assert_eq!(edge.call_site_line, Some(15));
    assert_eq!(edge.all_call_site_lines(), vec![15, 42, 99]);
    assert_eq!(edge.call_loop_depth, 3);
    assert!(edge.coverage_traced);
}

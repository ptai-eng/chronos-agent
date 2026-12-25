use super::*;
use crate::graph::schema::*;

fn make_fn_node(file: &str, name: &str) -> ChronosNode {
    let id = NodeId::new(file, name, &NodeKind::Function);
    ChronosNode::new(
        id,
        NodeKind::Function,
        name,
        format!("{file}::{name}"),
        SourceLocation::lines(file, 1, 10),
    )
}

#[test]
fn test_find_bottlenecks_empty() {
    let graph = ChronosGraph::new();
    let qe = GraphQueryEngine::new(&graph);
    let result = qe.find_bottlenecks();
    assert_eq!(result.nodes_found, 0);
    assert!(result.summary.contains("No bottlenecks"));
}

#[test]
fn test_find_bottlenecks_with_data() {
    let mut graph = ChronosGraph::new();
    let mut node = make_fn_node("src/api.ts", "slowFunction");
    let id = node.id.clone();
    node.heuristics.cyclomatic_complexity = 10;
    node.heuristics.compute_cognitive_load();
    graph.add_node(node);

    graph.hydrate_node(
        &id,
        TelemetrySnapshot {
            captured_at: chrono::Utc::now(),
            exec_time_ms_p50: 200.0,
            exec_time_ms_p95: 800.0,
            exec_time_ms_p99: 1500.0,
            alloc_delta_kb: 1024.0,
            invocation_count: 500,
            is_hot_path: true,
            cpu_percent_self: 60.0,
            is_bottleneck: true,
            bottleneck_reason: Some("Test bottleneck".to_string()),
        },
    );

    let qe = GraphQueryEngine::new(&graph);
    let result = qe.find_bottlenecks();
    assert_eq!(result.nodes_found, 1);
    assert_eq!(result.details[0].name, "slowFunction");
    assert_eq!(result.details[0].risk_level, RiskLevel::Critical);
}

#[test]
fn test_tokenize_camel_and_snake_case() {
    let toks = tokenize_identifier("processOrdersWithUserInfo_v2");
    assert_eq!(
        toks,
        vec!["process", "orders", "with", "user", "info", "v2"]
    );
}

#[test]
fn test_bm25_search_and_architecture() {
    let mut graph = ChronosGraph::new();
    let mut n1 = make_fn_node("src/orders.ts", "processOrdersWithUserInfo");
    n1.heuristics.loop_depth = 2;
    n1.heuristics.transitive_loop_depth = 2;
    n1.heuristics.linear_scan_in_loop = 1;
    n1.heuristics.compute_cognitive_load();
    let id1 = n1.id.clone();
    let n2 = make_fn_node("src/users.py", "fetch_user_profile");
    let id2 = n2.id.clone();

    graph.add_node(n1);
    graph.add_node(n2);
    graph
        .add_edge(&id1, &id2, ChronosEdge::new(EdgeKind::Calls))
        .unwrap();

    let qe = GraphQueryEngine::new(&graph);
    let res = qe.search_graph(&GraphSearchRequest {
        query: Some("order user".to_string()),
        limit: 10,
        ..Default::default()
    });
    assert!(!res.results.is_empty());
    assert_eq!(res.results[0].node.name, "processOrdersWithUserInfo");

    let arch = qe.get_architecture(None);
    assert_eq!(arch.total_nodes, 2);
    assert_eq!(arch.algorithmic_hotspots.len(), 1);
    assert!(!arch.clusters.is_empty());
}

#[test]
fn test_wildcard_name_path_outline_without_body() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("calculator.py");
    std::fs::write(
        &file,
        "class Calculator:\n    def add(self, a: int, b: int) -> int:\n        return a + b\n\n    def subtract(self, a: int, b: int) -> int:\n        return a - b\n",
    )
    .unwrap();

    let mut graph = ChronosGraph::new();
    let mut dispatcher = crate::ast::LanguageDispatcher::new().unwrap();
    let parsed = dispatcher.parse_file(&file).unwrap();
    graph.ingest_parsed_module(&parsed);

    let qe = GraphQueryEngine::new(&graph);
    let res = qe.explore_graph_with_options(
        "Calculator/*",
        &ExploreOptions {
            include_body: false,
            max_symbols: 10,
            depth: 1,
            ..Default::default()
        },
    );

    assert_eq!(res.symbols_returned, 2);
    let names: Vec<&str> = res.bundles.iter().map(|b| b.snippet.name.as_str()).collect();
    assert!(names.contains(&"Calculator.add"));
    assert!(names.contains(&"Calculator.subtract"));
    for b in &res.bundles {
        assert!(
            b.snippet.source_code.contains("[signature outline]"),
            "include_body=false must omit body and return signature outline"
        );
        assert!(!b.snippet.source_code.contains("return a"));
    }
}

#[test]
fn test_multi_query_explore_with_inline_blast_radius() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ops.rs");
    std::fs::write(
        &file,
        "pub fn alpha(x: i32) -> i32 { x + 1 }\npub fn beta(y: i32) -> i32 { alpha(y) * 2 }\npub fn gamma(z: i32) -> i32 { z - 1 }\n",
    )
    .unwrap();

    let mut graph = ChronosGraph::new();
    let mut dispatcher = crate::ast::LanguageDispatcher::new().unwrap();
    let parsed = dispatcher.parse_file(&file).unwrap();
    graph.ingest_parsed_module(&parsed);
    graph.resolve_pending_calls_and_routes();

    let qe = GraphQueryEngine::new(&graph);
    let res = qe.explore_graph_with_options(
        "alpha",
        &ExploreOptions {
            queries: vec!["gamma".to_string()],
            include_body: true,
            max_symbols: 5,
            depth: 1,
            include_blast_radius: true,
            ..Default::default()
        },
    );

    assert!(res.symbols_returned >= 2);
    let alpha_bundle = res
        .bundles
        .iter()
        .find(|b| b.snippet.name == "alpha")
        .expect("Expected alpha bundle");
    let blast = alpha_bundle
        .blast_radius
        .as_ref()
        .expect("include_blast_radius=true must populate blast_radius");
    assert_eq!(blast.direct_callers_count, 1);

    assert!(
        res.bundles.iter().any(|b| b.snippet.name == "gamma"),
        "Batch query 'gamma' must also be explored in one round-trip"
    );
}

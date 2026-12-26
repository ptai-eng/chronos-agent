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

#[test]
fn test_flat_pagerank_mass_conservation_and_hub_ranking() {
    let mut graph = ChronosGraph::new();
    let hub = make_fn_node("src/core.rs", "centralHub");
    let hub_id = hub.id.clone();
    graph.add_node(hub);

    let mut leaf_ids = Vec::new();
    for i in 0..5 {
        let leaf = make_fn_node("src/leaf.rs", &format!("caller_{i}"));
        let id = leaf.id.clone();
        graph.add_node(leaf);
        graph
            .add_edge(&id, &hub_id, ChronosEdge::new(EdgeKind::Calls))
            .unwrap();
        leaf_ids.push(id);
    }
    // Add an isolated sink node to verify dangling-node redistribution
    let isolated = make_fn_node("src/iso.rs", "isolatedSink");
    let iso_id = isolated.id.clone();
    graph.add_node(isolated);

    let pr = graph.compute_pagerank(20, 0.85);
    let total_mass: f64 = pr.values().sum();
    assert!(
        (total_mass - 1.0).abs() < 1e-6,
        "PageRank mass must sum to 1.0, got {total_mass}"
    );
    assert!(
        pr[&hub_id] > pr[&leaf_ids[0]] && pr[&hub_id] > pr[&iso_id],
        "High fan-in hub must outrank leaves and isolated sinks"
    );
}

#[test]
fn test_ppr_invariants_mass_locality_determinism_and_empty_seeds() {
    use crate::graph::algorithms::PprDirection;

    let mut graph = ChronosGraph::new();
    let seed = make_fn_node("src/billing.rs", "reconcileInvoice");
    let neighbor = make_fn_node("src/billing.rs", "settleLedger");
    let distant = make_fn_node("src/billing.rs", "archiveStatement");
    let seed_id = seed.id.clone();
    let neighbor_id = neighbor.id.clone();
    let distant_id = distant.id.clone();
    graph.add_node(seed);
    graph.add_node(neighbor);
    graph.add_node(distant);
    graph
        .add_edge(&seed_id, &neighbor_id, ChronosEdge::new(EdgeKind::Calls))
        .unwrap();
    graph
        .add_edge(&neighbor_id, &distant_id, ChronosEdge::new(EdgeKind::Calls))
        .unwrap();

    // Unrelated high-degree global hub (10 incoming callers)
    let hub = make_fn_node("src/common.rs", "globalUtilityHub");
    let hub_id = hub.id.clone();
    graph.add_node(hub);
    for i in 0..10 {
        let c = make_fn_node("src/misc.rs", &format!("miscCaller_{i}"));
        let cid = c.id.clone();
        graph.add_node(c);
        graph
            .add_edge(&cid, &hub_id, ChronosEdge::new(EdgeKind::Calls))
            .unwrap();
    }

    // Empty / missing / non-positive seeds return empty map
    assert!(graph
        .compute_personalized_pagerank(&[], PprDirection::Bidirectional, 20, 0.85)
        .is_empty());
    let missing = NodeId::new("src/none.rs", "ghost", &NodeKind::Function);
    assert!(graph
        .compute_personalized_pagerank(&[(missing, 1.0)], PprDirection::Bidirectional, 20, 0.85)
        .is_empty());
    assert!(graph
        .compute_personalized_pagerank(
            &[(seed_id.clone(), 0.0), (seed_id.clone(), -2.0)],
            PprDirection::Bidirectional,
            20,
            0.85
        )
        .is_empty());

    let ppr1 = graph.compute_personalized_pagerank(
        &[(seed_id.clone(), 3.0)],
        PprDirection::Bidirectional,
        20,
        0.85,
    );
    let ppr2 = graph.compute_personalized_pagerank(
        &[(seed_id.clone(), 3.0)],
        PprDirection::Bidirectional,
        20,
        0.85,
    );
    assert_eq!(ppr1, ppr2, "PPR must be deterministic across calls");

    let sum_bi: f64 = ppr1.values().sum();
    assert!(
        (sum_bi - 1.0).abs() < 1e-5,
        "Bidirectional PPR must conserve mass (~1.0), got {sum_bi}"
    );
    assert!(
        ppr1[&neighbor_id] > ppr1[&hub_id] && ppr1[&neighbor_id] > ppr1[&distant_id],
        "1-hop local neighbor ({}) must outrank unrelated global hub ({}) and 2-hop node ({})",
        ppr1[&neighbor_id],
        ppr1[&hub_id],
        ppr1[&distant_id]
    );
    assert_eq!(
        ppr1[&hub_id], 0.0,
        "Disconnected global hub must receive zero PPR mass"
    );

    // Reverse PPR: callee -> caller (weight 1.0) dominates CoChangesWith (0.35 * confidence)
    let co_partner = make_fn_node("src/billing_cfg.rs", "invoiceConfig");
    let co_id = co_partner.id.clone();
    graph.add_node(co_partner);
    graph
        .add_edge(
            &distant_id,
            &co_id,
            ChronosEdge {
                kind: EdgeKind::CoChangesWith,
                call_site_line: Some(80),
                call_site_lines: Vec::new(),
                call_loop_depth: 0,
                coverage_traced: false,
                provenance: EdgeProvenance::Ast,
            },
        )
        .unwrap();

    let rev = graph.compute_personalized_pagerank(
        &[(distant_id.clone(), 1.0)],
        PprDirection::Reverse,
        20,
        0.85,
    );
    let sum_rev: f64 = rev.values().sum();
    assert!(
        (sum_rev - 1.0).abs() < 1e-5,
        "Reverse PPR must conserve mass (~1.0), got {sum_rev}"
    );
    assert!(
        rev[&neighbor_id] > rev[&co_id] && rev[&co_id] > 0.0,
        "Reverse Calls caller ({}) must dominate CoChangesWith partner ({}) while both surface",
        rev[&neighbor_id],
        rev[&co_id]
    );
    assert!(
        rev[&seed_id] > 0.0,
        "Reverse PPR must propagate 2 hops upstream from distant -> neighbor -> seed"
    );
}

#[test]
fn test_explore_graph_ranks_ppr_subsystem_neighbor_ahead_of_global_hub() {
    let mut graph = ChronosGraph::new();

    // Subsystem A: target invoice function + directly connected subsystem neighbor
    let seed = make_fn_node("src/billing.rs", "processInvoicePayment");
    let neighbor = make_fn_node("src/billing.rs", "processLedgerEntry");
    let seed_id = seed.id.clone();
    let neighbor_id = neighbor.id.clone();
    graph.add_node(seed);
    graph.add_node(neighbor);
    graph
        .add_edge(&seed_id, &neighbor_id, ChronosEdge::new(EdgeKind::Calls))
        .unwrap();

    // Unrelated Subsystem B: high-degree global hub that shares a generic token ("process")
    let hub = make_fn_node("src/shared.rs", "processSharedEvent");
    let hub_id = hub.id.clone();
    graph.add_node(hub);
    for i in 0..12 {
        let caller = make_fn_node("src/other.rs", &format!("dispatchEvent_{i}"));
        let cid = caller.id.clone();
        graph.add_node(caller);
        graph
            .add_edge(&cid, &hub_id, ChronosEdge::new(EdgeKind::Calls))
            .unwrap();
    }

    let qe = GraphQueryEngine::new(&graph);
    let resp = qe.explore_graph("process invoice", None, 3);
    let names: Vec<&str> = resp
        .bundles
        .iter()
        .map(|b| b.snippet.name.as_str())
        .collect();

    assert_eq!(names[0], "processInvoicePayment");
    let pos_neighbor = names
        .iter()
        .position(|&n| n == "processLedgerEntry")
        .expect("PPR-connected subsystem neighbor must be returned");
    if let Some(pos_hub) = names.iter().position(|&n| n == "processSharedEvent") {
        assert!(
            pos_neighbor < pos_hub,
            "PPR-connected subsystem neighbor must rank ahead of unrelated global hub; got {:?}",
            names
        );
    }
}

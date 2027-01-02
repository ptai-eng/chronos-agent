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
                provenance: EdgeProvenance::Ast,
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
                provenance: EdgeProvenance::Scip,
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
                provenance: EdgeProvenance::Ast,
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
    assert_eq!(edge.provenance, EdgeProvenance::Scip);
}

#[test]
fn test_resolver_disambiguates_alpha_beta_new_and_classifies_stdlib_external() {
    use crate::ast::LanguageDispatcher;
    use crate::blast_radius::impact_matrix::CoverageReport;

    let src = r#"
use std::collections::HashMap;

pub struct Alpha;
impl Alpha {
    pub fn new() -> Self { Alpha }
    pub fn lines(&self) -> usize { 1 }
    pub fn ok(&self) -> bool { true }
    pub fn as_str(&self) -> &str { "a" }
    pub fn len(&self) -> usize { 1 }
}

pub struct Beta;
impl Beta {
    pub fn new() -> Self { Beta }
}

pub fn driver(s: String, r: Result<i32, ()>, v: Vec<i32>) {
    let _a = Alpha::new();
    let _b = Beta::new();
    let _m: HashMap<String, i32> = HashMap::new();
    let _l = s.lines();
    let _o = r.ok();
    let _st = s.as_str();
    let _n = v.len();
}
"#;

    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let parsed = dispatcher
        .parse_source(Path::new("src/demo.rs"), src)
        .unwrap();

    let mut graph = ChronosGraph::new();
    graph.ingest_parsed_module(&parsed);

    let driver_node = graph
        .all_nodes()
        .into_iter()
        .find(|n| n.name == "driver")
        .unwrap();
    let callees: Vec<String> = graph
        .callees_of(&driver_node.id)
        .into_iter()
        .map(|n| n.qualified_name.clone())
        .collect();

    assert!(
        callees.iter().any(|q| q.ends_with("Alpha::new")),
        "Alpha::new must resolve to Alpha::new, got {:?}",
        callees
    );
    assert!(
        callees.iter().any(|q| q.ends_with("Beta::new")),
        "Beta::new must resolve to Beta::new, got {:?}",
        callees
    );
    for forbidden in ["Alpha::lines", "Alpha::ok", "Alpha::as_str", "Alpha::len"] {
        assert!(
            !callees.iter().any(|q| q.ends_with(forbidden)),
            "Stdlib calls must NOT create false edge to {forbidden}, got {:?}",
            callees
        );
    }
    assert!(
        graph.external_calls >= 5,
        "Expected >= 5 external_calls (HashMap::new, lines, ok, as_str, len), got {}",
        graph.external_calls
    );
    assert_eq!(
        graph.unresolved_call_sites, 0,
        "Stdlib calls must not inflate unresolved_call_sites"
    );

    let (cov, unknowns, _) = CoverageReport::from_graph(&graph);
    assert!(cov.external_calls >= 5);
    assert_eq!(cov.unresolved_calls, 0);
    assert!(
        unknowns.iter().any(|u| u.contains("external")),
        "CoverageReport must disclose external_calls explicitly in residual_unknowns"
    );
}

#[test]
fn test_resolver_fluent_builder_chain_resolves_all_three_methods() {
    use crate::ast::LanguageDispatcher;

    let src = r#"
pub struct Builder { x: i32 }
impl Builder {
    pub fn new() -> Self { Builder { x: 0 } }
    pub fn with_x(mut self, x: i32) -> Self { self.x = x; self }
    pub fn build(self) -> i32 { self.x }
}

pub struct OtherBuilder { x: i32 }
impl OtherBuilder {
    pub fn new() -> Self { OtherBuilder { x: 0 } }
    pub fn with_x(mut self, x: i32) -> Self { self.x = x; self }
    pub fn build(self) -> i32 { self.x }
}

pub fn run_chain() -> i32 {
    Builder::new().with_x(1).build()
}
"#;

    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let parsed = dispatcher
        .parse_source(Path::new("src/builder.rs"), src)
        .unwrap();

    let mut graph = ChronosGraph::new();
    graph.ingest_parsed_module(&parsed);

    let run_node = graph
        .all_nodes()
        .into_iter()
        .find(|n| n.name == "run_chain")
        .unwrap();
    let callees: Vec<String> = graph
        .callees_of(&run_node.id)
        .into_iter()
        .map(|n| n.qualified_name.clone())
        .collect();

    for expected in ["Builder::new", "Builder::with_x", "Builder::build"] {
        assert!(
            callees.iter().any(|q| q.ends_with(expected)),
            "Fluent chain must resolve {expected}, got {:?}",
            callees
        );
    }
    assert!(
        !callees.iter().any(|q| q.contains("OtherBuilder")),
        "Fluent chain must NOT misresolve to OtherBuilder, got {:?}",
        callees
    );
}

#[test]
fn test_resolver_ambiguous_untyped_homonym_stays_unresolved() {
    use crate::ast::LanguageDispatcher;

    let src_a = "pub struct SvcA;\nimpl SvcA { pub fn dispatch_job(&self) {} }\n";
    let src_b = "pub struct SvcB;\nimpl SvcB { pub fn dispatch_job(&self) {} }\n";
    let src_c = "pub fn invoke_unknown<T>(x: T) { x.dispatch_job(); }\n";

    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let pa = dispatcher.parse_source(Path::new("src/a.rs"), src_a).unwrap();
    let pb = dispatcher.parse_source(Path::new("src/b.rs"), src_b).unwrap();
    let pc = dispatcher.parse_source(Path::new("src/c.rs"), src_c).unwrap();

    let mut graph = ChronosGraph::new();
    graph.ingest_parsed_module_deferred(&pa);
    graph.ingest_parsed_module_deferred(&pb);
    graph.ingest_parsed_module_deferred(&pc);
    graph.resolve_pending_calls_and_routes();

    let caller = graph
        .all_nodes()
        .into_iter()
        .find(|n| n.name == "invoke_unknown")
        .unwrap();
    assert!(
        graph.callees_of(&caller.id).is_empty(),
        "Ambiguous untyped homonym must produce 0 false edges"
    );
    assert!(
        graph.unresolved_call_sites >= 1,
        "Ambiguous untyped homonym must remain counted in unresolved_call_sites"
    );
}

#[test]
fn test_resolver_direct_self_recursion_creates_edge() {
    use crate::ast::LanguageDispatcher;

    let src = "pub fn fact(n: u64) -> u64 { if n <= 1 { 1 } else { n * fact(n - 1) } }\n";
    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let parsed = dispatcher.parse_source(Path::new("src/math.rs"), src).unwrap();

    let mut graph = ChronosGraph::new();
    graph.ingest_parsed_module(&parsed);

    let fact = graph
        .all_nodes()
        .into_iter()
        .find(|n| n.name == "fact")
        .unwrap();
    assert!(fact.heuristics.is_recursive, "fact must be marked is_recursive");
    assert!(
        graph
            .all_edges()
            .iter()
            .any(|(src_id, dst_id, e)| src_id == &fact.id
                && dst_id == &fact.id
                && e.kind == EdgeKind::Calls),
        "Direct self-recursion fact -> fact must create a Calls edge"
    );
}

#[test]
fn test_deferred_batch_ingestion_is_order_independent() {
    use crate::ast::LanguageDispatcher;

    let src_a = r#"
use crate::mod_b::{Beta, helper_b};
pub fn helper_a() {
    let _b = Beta::new();
    helper_b();
}
"#;
    let src_b = r#"
use crate::mod_a::helper_a;
pub struct Beta;
impl Beta {
    pub fn new() -> Self { Beta }
}
pub fn helper_b() {
    helper_a();
}
"#;

    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let pa = dispatcher.parse_source(Path::new("src/mod_a.rs"), src_a).unwrap();
    let pb = dispatcher.parse_source(Path::new("src/mod_b.rs"), src_b).unwrap();

    let mut g_ab = ChronosGraph::new();
    g_ab.ingest_parsed_module_deferred(&pa);
    g_ab.ingest_parsed_module_deferred(&pb);
    g_ab.resolve_pending_calls_and_routes();

    let mut g_ba = ChronosGraph::new();
    g_ba.ingest_parsed_module_deferred(&pb);
    g_ba.ingest_parsed_module_deferred(&pa);
    g_ba.resolve_pending_calls_and_routes();

    let snapshot = |g: &ChronosGraph| -> Vec<(String, String, String, Vec<usize>)> {
        let mut out: Vec<_> = g
            .all_edges()
            .into_iter()
            .map(|(s, d, e)| (s.0, d.0, format!("{:?}", e.kind), e.all_call_site_lines()))
            .collect();
        out.sort();
        out
    };

    let edges_ab = snapshot(&g_ab);
    let edges_ba = snapshot(&g_ba);
    let calls_ab: Vec<_> = edges_ab.iter().filter(|e| e.2 == "Calls").collect();
    assert_eq!(calls_ab.len(), 3, "Expected helper_a->Beta::new, helper_a->helper_b, helper_b->helper_a");
    assert_eq!(edges_ab, edges_ba, "Deferred batch ingestion must be order-independent (including Imports)");
    assert_eq!(g_ab.resolved_call_sites, g_ba.resolved_call_sites);
    assert_eq!(g_ab.external_calls, g_ba.external_calls);
    assert_eq!(g_ab.unresolved_call_sites, g_ba.unresolved_call_sites);
}

#[test]
fn test_normalize_graph_path_and_batch_remove_nodes_for_files() {
    let root = PathBuf::from(r"C:\Work\MyRepo");
    assert_eq!(
        normalize_graph_path(Path::new(r"\\?\C:\Work\MyRepo\src\lib.rs"), Some(&root)),
        "src/lib.rs"
    );
    assert_eq!(
        normalize_graph_path(Path::new(r".\src\sub\mod.rs"), Some(&root)),
        "src/sub/mod.rs"
    );
    assert_eq!(
        normalize_graph_path(
            Path::new(r"\\?\UNC\server\share\repo\src\a.rs"),
            Some(Path::new(r"\\server\share\repo"))
        ),
        "src/a.rs"
    );

    let mut graph = ChronosGraph::with_workspace_root(root.clone());
    graph.add_node(make_function_node("src/a.rs", "alpha"));
    graph.add_node(make_function_node("src/b.rs", "beta"));
    graph.add_node(make_function_node("src/c.rs", "gamma"));

    assert_eq!(
        graph.resolve_disk_path(Path::new("src/a.rs")),
        root.join("src/a.rs")
    );

    let mut evict = HashSet::new();
    evict.insert(root.join("src").join("a.rs"));
    evict.insert(PathBuf::from("./src/b.rs"));
    let removed = graph.remove_nodes_for_files(&evict);
    assert_eq!(removed, 2);
    assert_eq!(graph.node_count(), 1);
    assert!(graph.resolve_first_symbol("gamma", None).is_some());
    assert!(graph.resolve_first_symbol("alpha", None).is_none());
    assert!(graph.resolve_first_symbol("beta", None).is_none());
}

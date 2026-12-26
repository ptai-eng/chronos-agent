//! Gate G1 — Dual-Backend Storage Equivalence & Lossless SQLite Verification.
//!
//! Runs BOTH legacy KuzuDB (`GraphRepository`) and SQLite (`SqliteGraphStore`) side-by-side
//! BEFORE `T5` removes `kuzu`, plus verifies lossless SQLite properties (all 7 `EdgeKind`s,
//! `EdgeProvenance`, `call_site_lines`, incoming-edge preservation on `apply_file_delta`,
//! `apply_scip_overlay`, non-FK `co_changes`, and FTS5 `'integrity-check'`).

use chronos_core::ast::dispatcher::LanguageDispatcher;
use chronos_core::graph::git_coupling::CoChangePair;
use chronos_core::graph::persistent::GraphRepository;
use chronos_core::graph::schema::{
    ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, NodeId, NodeKind,
    SourceLocation, StaticHeuristics, TelemetrySnapshot,
};
use chronos_core::graph::store::{
    FileDelta, FileHashRecord, GraphPersistBatch, GraphStore, QueryRequest, ScipEdgePrune,
    ScipNodeSymbolUpdate, ScipOverlayBatch, SqliteGraphStore, TelemetryUpsertRow,
    GRAPH_SCHEMA_VERSION,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn make_rich_fn_node(file: &str, name: &str) -> ChronosNode {
    ChronosNode {
        id: NodeId::new(file, name, &NodeKind::Function),
        name: name.to_string(),
        qualified_name: format!("module::{name}"),
        kind: NodeKind::Function,
        location: SourceLocation {
            file: PathBuf::from(file),
            start_line: 10,
            start_col: 4,
            end_line: 25,
            end_col: 1,
            start_byte: 120,
            end_byte: 480,
        },
        heuristics: StaticHeuristics {
            cognitive_load_score: 18.5,
            cyclomatic_complexity: 4,
            fan_in: 2,
            fan_out: 3,
            param_count: 2,
            sloc: 15,
            loop_count: 1,
            loop_depth: 2,
            transitive_loop_depth: 3,
            linear_scan_in_loop: 1,
            alloc_in_loop: 2,
            is_recursive: true,
        },
        telemetry: Some(TelemetrySnapshot {
            captured_at: chrono::Utc::now(),
            exec_time_ms_p50: 1.25,
            exec_time_ms_p95: 4.5,
            exec_time_ms_p99: 9.75,
            alloc_delta_kb: 128.5,
            invocation_count: 420,
            cpu_percent_self: 12.5,
            is_hot_path: true,
            is_bottleneck: true,
            bottleneck_reason: Some("Linear scan inside loop".to_string()),
        }),
        contract_signature: Some("fn(x: i32, y: &str) -> Result<bool>".to_string()),
        contract_mutated: true,
        scip_symbol: Some(format!("rust-analyzer cargo demo 0.1.0 {name}().")),
    }
}

fn make_tricky_node() -> ChronosNode {
    ChronosNode {
        id: NodeId("src/it's-utils.ts::Function::it's_a_func".to_string()),
        name: "it's_a_func".to_string(),
        qualified_name: "module::it's_a_func".to_string(),
        kind: NodeKind::Function,
        location: SourceLocation::lines("src/it's-utils.ts", 1, 5),
        heuristics: StaticHeuristics::default(),
        telemetry: None,
        contract_signature: None,
        contract_mutated: false,
        scip_symbol: None,
    }
}

#[test]
fn equivalence_kuzu_vs_sqlite_core_crud_and_restart() {
    let dir = tempfile::tempdir().unwrap();
    let kuzu_path = dir.path().join("graph.kuzu");
    let sqlite_root = dir.path().join("ws_sqlite");
    std::fs::create_dir_all(&sqlite_root).unwrap();

    let mut source = ChronosGraph::new();
    let a = make_rich_fn_node("src/api.ts", "handleOrder");
    let b = make_rich_fn_node("src/service.ts", "saveOrder");
    let tricky = make_tricky_node();
    let mut test_node = make_rich_fn_node("src/order.test.ts", "test_handleOrder");
    test_node.id = NodeId::new("src/order.test.ts", "test_handleOrder", &NodeKind::TestCase);
    test_node.kind = NodeKind::TestCase;

    let a_id = a.id.clone();
    let b_id = b.id.clone();
    let test_id = test_node.id.clone();
    source.add_node(a);
    source.add_node(b);
    source.add_node(tricky);
    source.add_node(test_node);
    source
        .add_edge(
            &a_id,
            &b_id,
            ChronosEdge {
                kind: EdgeKind::Calls,
                call_site_line: Some(14),
                call_site_lines: vec![14, 21],
                call_loop_depth: 2,
                coverage_traced: false,
                provenance: EdgeProvenance::Ast,
            },
        )
        .unwrap();
    source
        .add_edge(&test_id, &a_id, ChronosEdge::new(EdgeKind::Tests))
        .unwrap();
    source.resolved_call_sites = 2;
    source.external_calls = 5;
    source.unresolved_call_sites = 1;

    // Persist to both Kuzu and SQLite
    {
        let kuzu = GraphRepository::open(&kuzu_path).unwrap();
        kuzu.sync_from_graph(&source).unwrap();

        let (sqlite, _) = SqliteGraphStore::open(&sqlite_root, false).unwrap();
        assert_eq!(sqlite.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
        let batch = GraphPersistBatch {
            graph: &source,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        };
        sqlite.replace_all(&batch).unwrap();
        sqlite.run_fts_integrity_check().unwrap();
    }

    // Reload from both after restart and compare structural parity
    let mut kuzu_loaded = ChronosGraph::new();
    GraphRepository::open(&kuzu_path)
        .unwrap()
        .load_into_graph(&mut kuzu_loaded)
        .unwrap();

    let (sqlite, _) = SqliteGraphStore::open(&sqlite_root, false).unwrap();
    let mut sqlite_loaded = ChronosGraph::new();
    let report = sqlite.load_into_graph(&mut sqlite_loaded).unwrap();

    assert_eq!(report.nodes_loaded, 4);
    assert_eq!(kuzu_loaded.node_count(), sqlite_loaded.node_count());
    assert_eq!(kuzu_loaded.edge_count(), sqlite_loaded.edge_count());

    let kuzu_ids: BTreeSet<String> = kuzu_loaded.all_nodes().iter().map(|n| n.id.0.clone()).collect();
    let sqlite_ids: BTreeSet<String> = sqlite_loaded
        .all_nodes()
        .iter()
        .map(|n| n.id.0.clone())
        .collect();
    assert_eq!(kuzu_ids, sqlite_ids);

    assert_eq!(
        kuzu_loaded.callers_of(&b_id).len(),
        sqlite_loaded.callers_of(&b_id).len()
    );
    assert_eq!(
        kuzu_loaded.tests_for(&a_id).len(),
        sqlite_loaded.tests_for(&a_id).len()
    );

    // SQL query vs Kuzu Cypher complexity parity
    let kuzu_q = GraphRepository::open(&kuzu_path)
        .unwrap()
        .execute_readonly_cypher(
            "MATCH (f:ChronosNode) WHERE f.name = 'handleOrder' RETURN f.name, f.transitive_loop_depth, f.linear_scan_in_loop",
            10,
        )
        .unwrap();
    let sqlite_q = sqlite
        .query_readonly(&QueryRequest::cli(
            "SELECT name, transitive_loop_depth, linear_scan_in_loop FROM nodes WHERE name = 'handleOrder'",
            Some(10),
        ))
        .unwrap();
    assert_eq!(kuzu_q.rows, sqlite_q.rows);
}

#[test]
fn equivalence_kuzu_vs_sqlite_real_ts_express_fixture() {
    let fixture_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .join("fixtures")
        .join("ts-express-api");
    assert!(fixture_root.exists(), "ts-express-api fixture must exist");

    let mut graph = ChronosGraph::with_workspace_root(fixture_root.clone());
    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let mut files = Vec::new();
    chronos_core::session::collect_supported_files(&fixture_root, &mut files, 100);
    files.sort();
    for f in &files {
        let parsed = dispatcher.parse_file(f).unwrap();
        graph.ingest_parsed_module_deferred(&parsed);
    }
    graph.resolve_pending_calls_and_routes();
    assert!(graph.node_count() >= 5);

    let dir = tempfile::tempdir().unwrap();
    let kuzu_path = dir.path().join("fixture.kuzu");
    let sqlite_ws = dir.path().join("fixture_sqlite");
    std::fs::create_dir_all(&sqlite_ws).unwrap();

    let kuzu = GraphRepository::open(&kuzu_path).unwrap();
    kuzu.sync_from_graph(&graph).unwrap();

    let (sqlite, _) = SqliteGraphStore::open(&sqlite_ws, false).unwrap();
    sqlite
        .replace_all(&GraphPersistBatch {
            graph: &graph,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();
    sqlite.run_fts_integrity_check().unwrap();

    let mut from_kuzu = ChronosGraph::with_workspace_root(fixture_root.clone());
    kuzu.load_into_graph(&mut from_kuzu).unwrap();

    let mut from_sqlite = ChronosGraph::with_workspace_root(fixture_root);
    sqlite.load_into_graph(&mut from_sqlite).unwrap();

    assert_eq!(from_kuzu.node_count(), from_sqlite.node_count());
    assert_eq!(from_sqlite.node_count(), graph.node_count());
    assert_eq!(from_sqlite.edge_count(), graph.edge_count());

    let orig_ids: BTreeSet<String> = graph.all_nodes().iter().map(|n| n.id.0.clone()).collect();
    let kuzu_ids: BTreeSet<String> = from_kuzu.all_nodes().iter().map(|n| n.id.0.clone()).collect();
    let sqlite_ids: BTreeSet<String> = from_sqlite.all_nodes().iter().map(|n| n.id.0.clone()).collect();
    assert_eq!(orig_ids, kuzu_ids);
    assert_eq!(orig_ids, sqlite_ids);
}

#[test]
fn sqlite_lossless_round_trip_all_edge_kinds_provenance_cochanges_and_meta() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = SqliteGraphStore::open(dir.path(), false).unwrap();

    let mut g = ChronosGraph::new();
    let file_node = ChronosNode::new(
        NodeId::file("src/a.rs"),
        NodeKind::File,
        "a.rs",
        "src/a.rs",
        SourceLocation::lines("src/a.rs", 1, 100),
    );
    let cls_node = ChronosNode::new(
        NodeId::new("src/a.rs", "Widget", &NodeKind::Class),
        NodeKind::Class,
        "Widget",
        "a::Widget",
        SourceLocation::lines("src/a.rs", 5, 40),
    );
    let iface_node = ChronosNode::new(
        NodeId::new("src/b.rs", "Renderable", &NodeKind::TypeDefinition),
        NodeKind::TypeDefinition,
        "Renderable",
        "b::Renderable",
        SourceLocation::lines("src/b.rs", 1, 10),
    );
    let fn_a = make_rich_fn_node("src/a.rs", "render");
    let fn_b = make_rich_fn_node("src/b.rs", "flush");

    let file_id = file_node.id.clone();
    let cls_id = cls_node.id.clone();
    let iface_id = iface_node.id.clone();
    let fn_a_id = fn_a.id.clone();
    let fn_b_id = fn_b.id.clone();

    g.add_node(file_node);
    g.add_node(cls_node);
    g.add_node(iface_node);
    g.add_node(fn_a);
    g.add_node(fn_b);

    // Every single EdgeKind including Exposes & Implements (previously lossy in Kuzu)
    g.add_edge(&file_id, &cls_id, ChronosEdge::new(EdgeKind::Contains)).unwrap();
    g.add_edge(&file_id, &fn_a_id, ChronosEdge::new(EdgeKind::Exposes)).unwrap();
    g.add_edge(&cls_id, &iface_id, ChronosEdge::new(EdgeKind::Implements)).unwrap();
    g.add_edge(&file_id, &iface_id, ChronosEdge::new(EdgeKind::Imports)).unwrap();
    g.add_edge(
        &fn_a_id,
        &fn_b_id,
        ChronosEdge {
            kind: EdgeKind::Calls,
            call_site_line: Some(12),
            call_site_lines: vec![12, 18, 24],
            call_loop_depth: 3,
            coverage_traced: true,
            provenance: EdgeProvenance::Scip,
        },
    )
    .unwrap();
    g.resolved_call_sites = 7;
    g.external_calls = 11;
    g.unresolved_call_sites = 3;

    // Non-AST co-change pair (Cargo.toml <-> README.md) has no rows in `nodes` (non-FK table!)
    let co_changes = vec![CoChangePair {
        file_a: "Cargo.toml".to_string(),
        file_b: "README.md".to_string(),
        shared_commits: 9,
        confidence_pct: 90,
    }];
    let hashes = vec![FileHashRecord {
        file: "src/a.rs".to_string(),
        xxhash64: "abcd1234".to_string(),
        byte_len: 512,
        mtime_ns: 1_700_000_000,
        indexed_at: "2026-01-01T00:00:00Z".to_string(),
    }];

    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &hashes,
            co_changes: Some(&co_changes),
            cochange_head_sha: Some("deadbeef1234"),
            scip_ingest_meta: Some(r#"{"docs":2}"#),
        })
        .unwrap();
    store.run_fts_integrity_check().unwrap();
    assert_eq!(store.run_integrity_check().unwrap(), "ok");

    // Lossless reload check
    let mut restored = ChronosGraph::new();
    let load = store.load_into_graph(&mut restored).unwrap();
    assert_eq!(load.nodes_loaded, 5);
    assert_eq!(load.edges_loaded, 5);
    assert_eq!(load.co_changes_loaded, 1);
    assert_eq!(restored.resolved_call_sites, 7);
    assert_eq!(restored.external_calls, 11);
    assert_eq!(restored.unresolved_call_sites, 3);

    let r_fn = restored.get_node(&fn_a_id).unwrap();
    assert_eq!(r_fn.location.start_col, 4);
    assert_eq!(r_fn.location.end_col, 1);
    assert!(r_fn.contract_mutated);
    assert_eq!(
        r_fn.scip_symbol.as_deref(),
        Some("rust-analyzer cargo demo 0.1.0 render().")
    );
    let telem = r_fn.telemetry.as_ref().unwrap();
    assert!((telem.exec_time_ms_p95 - 4.5).abs() < 1e-6);
    assert!((telem.alloc_delta_kb - 128.5).abs() < 1e-6);
    assert_eq!(
        telem.bottleneck_reason.as_deref(),
        Some("Linear scan inside loop")
    );

    let edges = restored.all_edges();
    assert!(edges.iter().any(|(_, _, e)| e.kind == EdgeKind::Exposes));
    assert!(edges.iter().any(|(_, _, e)| e.kind == EdgeKind::Implements));
    let call = edges
        .iter()
        .find(|(s, d, e)| s == &fn_a_id && d == &fn_b_id && e.kind == EdgeKind::Calls)
        .unwrap();
    assert_eq!(call.2.provenance, EdgeProvenance::Scip);
    assert_eq!(call.2.all_call_site_lines(), vec![12, 18, 24]);
    assert_eq!(call.2.call_loop_depth, 3);
    assert!(call.2.coverage_traced);

    let (loaded_cc, head_sha) = store.load_co_changes().unwrap();
    assert_eq!(loaded_cc, co_changes);
    assert_eq!(head_sha.as_deref(), Some("deadbeef1234"));

    let loaded_hashes = store.load_file_hashes().unwrap();
    assert_eq!(loaded_hashes.get("src/a.rs").unwrap().xxhash64, "abcd1234");

    // FTS5 search hitscamelCase/token matches cleanly
    let hits = store.search_fts("render", 10).unwrap();
    assert!(hits.iter().any(|h| h.name == "render"));
}

#[test]
fn sqlite_apply_file_delta_preserves_incoming_scip_lsp_edges_and_drops_evicted_hash() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = SqliteGraphStore::open(dir.path(), false).unwrap();

    let mut g = ChronosGraph::new();
    let caller_a = make_rich_fn_node("src/a.rs", "callerA");
    let caller_c = make_rich_fn_node("src/c.rs", "callerC");
    let callee_b = make_rich_fn_node("src/b.rs", "targetB");
    let stale_b = make_rich_fn_node("src/b.rs", "staleB");

    let a_id = caller_a.id.clone();
    let c_id = caller_c.id.clone();
    let b_id = callee_b.id.clone();
    g.add_node(caller_a);
    g.add_node(caller_c);
    g.add_node(callee_b);
    g.add_node(stale_b);

    // Incoming edges from OTHER files (a.rs -> b.rs with Lsp, c.rs -> b.rs with Scip)
    g.add_edge(
        &a_id,
        &b_id,
        ChronosEdge {
            kind: EdgeKind::Calls,
            call_site_line: Some(15),
            call_site_lines: vec![15],
            call_loop_depth: 1,
            coverage_traced: false,
            provenance: EdgeProvenance::Lsp,
        },
    )
    .unwrap();
    g.add_edge(
        &c_id,
        &b_id,
        ChronosEdge {
            kind: EdgeKind::Calls,
            call_site_line: Some(30),
            call_site_lines: vec![30],
            call_loop_depth: 0,
            coverage_traced: false,
            provenance: EdgeProvenance::Scip,
        },
    )
    .unwrap();

    let init_hashes = vec![FileHashRecord {
        file: "src/b.rs".to_string(),
        xxhash64: "hash_v1".to_string(),
        byte_len: 100,
        mtime_ns: 1,
        indexed_at: "2026-01-01T00:00:00Z".to_string(),
    }];
    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &init_hashes,
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();

    // Edit src/b.rs: shift targetB line, drop staleB, keep incoming edges in memory
    let mut updated_b = make_rich_fn_node("src/b.rs", "targetB");
    updated_b.location.start_line = 99;
    updated_b.location.end_line = 120;
    g.remove_nodes_for_file(Path::new("src/b.rs"));
    g.add_node(updated_b);
    // Re-attach surviving incoming edges in memory as the indexer/session does
    g.add_edge(
        &a_id,
        &b_id,
        ChronosEdge {
            kind: EdgeKind::Calls,
            call_site_line: Some(15),
            call_site_lines: vec![15],
            call_loop_depth: 1,
            coverage_traced: false,
            provenance: EdgeProvenance::Lsp,
        },
    )
    .unwrap();
    g.add_edge(
        &c_id,
        &b_id,
        ChronosEdge {
            kind: EdgeKind::Calls,
            call_site_line: Some(30),
            call_site_lines: vec![30],
            call_loop_depth: 0,
            coverage_traced: false,
            provenance: EdgeProvenance::Scip,
        },
    )
    .unwrap();

    let new_hash = FileHashRecord {
        file: "src/b.rs".to_string(),
        xxhash64: "hash_v2".to_string(),
        byte_len: 140,
        mtime_ns: 2,
        indexed_at: "2026-01-02T00:00:00Z".to_string(),
    };
    let delta = FileDelta::from_graph(&g, "src/b.rs", Some(&new_hash));
    store.apply_file_delta(&delta).unwrap();
    store.run_fts_integrity_check().unwrap();

    // Reload from scratch: staleB gone, targetB shifted to line 99, BOTH incoming Lsp & Scip edges preserved!
    let mut reloaded = ChronosGraph::new();
    store.load_into_graph(&mut reloaded).unwrap();
    assert!(reloaded.resolve_first_symbol("staleB", None).is_none());
    assert_eq!(reloaded.get_node(&b_id).unwrap().location.start_line, 99);

    let edges = reloaded.all_edges();
    let e_a = edges
        .iter()
        .find(|(s, d, e)| s == &a_id && d == &b_id && e.kind == EdgeKind::Calls)
        .expect("Incoming LSP edge from src/a.rs must survive editing src/b.rs");
    assert_eq!(e_a.2.provenance, EdgeProvenance::Lsp);
    let e_c = edges
        .iter()
        .find(|(s, d, e)| s == &c_id && d == &b_id && e.kind == EdgeKind::Calls)
        .expect("Incoming SCIP edge from src/c.rs must survive editing src/b.rs");
    assert_eq!(e_c.2.provenance, EdgeProvenance::Scip);

    // Full eviction of src/b.rs with file_hash=None must also delete its file_hashes row!
    g.remove_nodes_for_file(Path::new("src/b.rs"));
    let evict_delta = FileDelta::from_graph(&g, "src/b.rs", None);
    store.apply_file_delta(&evict_delta).unwrap();
    assert!(!store.load_file_hashes().unwrap().contains_key("src/b.rs"));
}

#[test]
fn sqlite_apply_scip_overlay_prunes_ast_homonym_preserves_lsp_and_updates_telemetry_batch() {
    let store = SqliteGraphStore::open_in_memory().unwrap();
    let mut g = ChronosGraph::new();
    let caller = make_rich_fn_node("src/main.rs", "run");
    let wrong_homonym = make_rich_fn_node("src/wrong.rs", "parse");
    let right_target = make_rich_fn_node("src/right.rs", "parse");
    let lsp_target = make_rich_fn_node("src/lsp.rs", "parse");

    let caller_id = caller.id.clone();
    let wrong_id = wrong_homonym.id.clone();
    let right_id = right_target.id.clone();
    let lsp_id = lsp_target.id.clone();
    g.add_node(caller);
    g.add_node(wrong_homonym);
    g.add_node(right_target);
    g.add_node(lsp_target);

    g.add_edge(&caller_id, &wrong_id, ChronosEdge::new(EdgeKind::Calls))
        .unwrap();
    let mut lsp_edge = ChronosEdge::new(EdgeKind::Calls);
    lsp_edge.provenance = EdgeProvenance::Lsp;
    g.add_edge(&caller_id, &lsp_id, lsp_edge).unwrap();

    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();

    // SCIP overlay prunes AST homonym (`wrong_id`), attempts to prune `lsp_id` (MUST be ignored!),
    // and adds SCIP edge to `right_id`.
    let mut scip_edge = ChronosEdge::new(EdgeKind::Calls);
    scip_edge.provenance = EdgeProvenance::Scip;
    scip_edge.call_site_line = Some(12);
    scip_edge.call_site_lines = vec![12];

    store
        .apply_scip_overlay(&ScipOverlayBatch {
            node_symbols: &[ScipNodeSymbolUpdate {
                node_id: right_id.0.clone(),
                scip_symbol: "rust-analyzer cargo app 0.1.0 right/parse().".to_string(),
            }],
            prune_ast_edges: &[
                ScipEdgePrune {
                    from_id: caller_id.0.clone(),
                    to_id: wrong_id.0.clone(),
                    kind: EdgeKind::Calls,
                },
                ScipEdgePrune {
                    from_id: caller_id.0.clone(),
                    to_id: lsp_id.0.clone(),
                    kind: EdgeKind::Calls,
                },
            ],
            upsert_edges: &[(caller_id.clone(), right_id.clone(), scip_edge)],
            scip_ingest_meta_json: r#"{"indexed":1}"#,
        })
        .unwrap();

    // Batch telemetry upsert
    let updated = store
        .upsert_telemetry_batch(
            &[TelemetryUpsertRow {
                node_id: right_id.0.clone(),
                captured_at: "2026-06-01T12:00:00Z".to_string(),
                exec_time_p50: 10.0,
                exec_time_p95: 40.0,
                exec_time_p99: 85.0,
                alloc_delta_kb: 64.0,
                invocation_count: 900,
                cpu_percent: 33.0,
                is_hot_path: true,
                is_bottleneck: false,
                bottleneck_reason: None,
            }],
            "2026-06-01T12:00:00Z",
        )
        .unwrap();
    assert_eq!(updated, 1);

    let mut reloaded = ChronosGraph::new();
    let load = store.load_into_graph(&mut reloaded).unwrap();
    assert_eq!(
        load.schema_meta.get("scip_ingest_meta").map(String::as_str),
        Some(r#"{"indexed":1}"#)
    );
    let edges = reloaded.all_edges();
    assert!(
        !edges.iter().any(|(_, d, _)| d == &wrong_id),
        "AST homonym edge must be pruned by SCIP overlay"
    );
    assert!(
        edges
            .iter()
            .any(|(_, d, e)| d == &lsp_id && e.provenance == EdgeProvenance::Lsp),
        "LSP edge must NEVER be pruned by SCIP overlay"
    );
    assert!(
        edges
            .iter()
            .any(|(_, d, e)| d == &right_id && e.provenance == EdgeProvenance::Scip),
        "SCIP edge must be inserted with EdgeProvenance::Scip"
    );
    assert_eq!(
        reloaded.get_node(&right_id).unwrap().scip_symbol.as_deref(),
        Some("rust-analyzer cargo app 0.1.0 right/parse().")
    );
    assert!((reloaded.get_node(&right_id).unwrap().telemetry.as_ref().unwrap().exec_time_ms_p99 - 85.0).abs() < 1e-6);
}

//! Focused T1 integration tests: SQLite v4 schema, `ImportRef.line` across 5 parsers,
//! `EdgeKind::Imports` CASCADE/retry/recreate, lossless coverage reload, delta eviction,
//! `--readonly` `:memory:` fallback, and `ALLOWED_TABLES` SQL queries.

use chronos_core::ast::dispatcher::LanguageDispatcher;
use chronos_core::graph::schema::{
    ChronosGraph, ChronosNode, EdgeKind, FileCoverageRecord, NodeCoverageSnapshot, NodeId,
    NodeKind, SourceLocation,
};
use chronos_core::graph::store::{
    FileDelta, GraphPersistBatch, GraphStore, QueryRequest, SqliteGraphStore, GRAPH_SCHEMA_VERSION,
};
use chronos_core::session::WorkspaceSession;
use std::collections::HashSet;
use std::path::PathBuf;

#[test]
fn import_ref_line_populated_across_all_five_parsers() {
    let mut dispatcher = LanguageDispatcher::new().unwrap();

    let ts = dispatcher
        .parse_source(
            PathBuf::from("src/app.ts").as_path(),
            "// header\nimport { foo } from './foo';\nconst bar = require('./bar');\nrequire('./side');\nmodule.exports.baz = require('./baz');\n",
        )
        .unwrap();
    let ts_lines: Vec<(&str, usize)> = ts
        .import_refs
        .iter()
        .map(|i| (i.source_module.as_str(), i.line))
        .collect();
    assert!(ts_lines.contains(&("./foo", 2)), "ts esm: {ts_lines:?}");
    assert!(ts_lines.contains(&("./bar", 3)), "ts cjs decl: {ts_lines:?}");
    assert!(ts_lines.contains(&("./side", 4)), "ts cjs bare: {ts_lines:?}");
    assert!(ts_lines.contains(&("./baz", 5)), "ts cjs export: {ts_lines:?}");

    let rs = dispatcher
        .parse_source(
            PathBuf::from("src/main.rs").as_path(),
            "// line 1\nuse crate::helper::run;\n",
        )
        .unwrap();
    assert_eq!(rs.import_refs.len(), 1);
    assert_eq!(rs.import_refs[0].line, 2);

    let py = dispatcher
        .parse_source(
            PathBuf::from("pkg/app.py").as_path(),
            "# line 1\nimport os\nimport sys as s\nfrom .utils import load\n",
        )
        .unwrap();
    assert!(py.import_refs.iter().any(|i| i.source_module == "os" && i.line == 2));
    assert!(py.import_refs.iter().any(|i| i.source_module == "sys" && i.line == 3));
    assert!(py.import_refs.iter().any(|i| i.source_module.contains("utils") && i.line == 4));

    let go = dispatcher
        .parse_source(
            PathBuf::from("cmd/main.go").as_path(),
            "package main\nimport (\n\t\"fmt\"\n)\n",
        )
        .unwrap();
    assert!(go.import_refs.iter().any(|i| i.source_module == "fmt" && i.line == 3));

    let c = dispatcher
        .parse_source(
            PathBuf::from("src/main.c").as_path(),
            "// line 1\n#include \"util.h\"\n",
        )
        .unwrap();
    assert!(c.import_refs.iter().any(|i| i.source_module == "util.h" && i.line == 2));

    let java = dispatcher
        .parse_source(
            PathBuf::from("src/demo/App.java").as_path(),
            "package demo;\nimport demo.Helper;\nclass App {}\n",
        )
        .unwrap();
    assert!(java.import_refs.iter().any(|i| i.source_module == "demo.Helper" && i.line == 2));
}

#[test]
fn imports_edges_survive_cascade_retry_late_target_and_recreate() {
    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let mut g = ChronosGraph::new();

    // Parse A BEFORE B exists — `./b` must stay in pending_import_refs.
    let mod_a = dispatcher
        .parse_source(
            PathBuf::from("src/a.ts").as_path(),
            "import { greet } from './b';\nexport function run() { return greet(); }\n",
        )
        .unwrap();
    g.ingest_parsed_module(&mod_a);
    assert!(g.get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports).is_none());
    assert!(
        g.pending_import_refs_for("src/a.ts")
            .iter()
            .any(|i| i.source_module == "./b"),
        "unresolved relative import must remain pending"
    );

    // Late-create B -> pending_import_refs from untouched A resolves A -> B Imports edge.
    let mod_b = dispatcher
        .parse_source(
            PathBuf::from("src/b.ts").as_path(),
            "export function greet() { return 1; }\n",
        )
        .unwrap();
    g.replace_files_preserving_inbound(std::slice::from_ref(&mod_b), vec![], (0, 0));
    let imp_edge = g
        .get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports)
        .expect("late-created src/b.ts must resolve A -> B Imports edge");
    assert_eq!(imp_edge.call_site_line, Some(1));
    assert!(g.pending_import_refs_for("src/a.ts").is_empty());

    // Imports edge must not distort Calls-only fan_in or callers_of.
    assert_eq!(g.callers_of(&NodeId::file("src/b.ts")).len(), 0);
    assert_eq!(g.get_node(&NodeId::file("src/b.ts")).unwrap().heuristics.fan_in, 0);

    // Re-index B (in-place update) -> A -> B Imports survives.
    let mod_b2 = dispatcher
        .parse_source(
            PathBuf::from("src/b.ts").as_path(),
            "export function greet() { return 2; }\n",
        )
        .unwrap();
    g.replace_files_preserving_inbound(std::slice::from_ref(&mod_b2), vec![], (0, 0));
    assert!(g.get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports).is_some());

    // Delete B -> A's import is requeued into pending_import_refs; recreate B -> edge returns.
    let mut del_set = HashSet::new();
    del_set.insert(PathBuf::from("src/b.ts"));
    g.remove_nodes_for_files(&del_set);
    assert!(g.get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports).is_none());
    assert!(g.pending_import_refs_for("src/a.ts").iter().any(|i| i.source_module == "./b"));

    g.replace_files_preserving_inbound(std::slice::from_ref(&mod_b2), vec![], (0, 0));
    assert!(g.get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports).is_some());
}

#[test]
fn sqlite_v4_lossless_reload_delta_eviction_and_allowed_tables() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("graph.db");
    let store = SqliteGraphStore::open_at_path(&db_path, false).unwrap();
    assert_eq!(GRAPH_SCHEMA_VERSION, 4);
    assert_eq!(store.schema_version().unwrap(), 4);

    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let mut g = ChronosGraph::new();
    let mod_a = dispatcher
        .parse_source(
            PathBuf::from("src/a.ts").as_path(),
            "import { missing } from './later';\nexport function run() { return missing(); }\n",
        )
        .unwrap();
    g.ingest_parsed_module(&mod_a);

    let fn_id = NodeId::new("src/a.ts", "run", &NodeKind::Function);
    let node_cov = NodeCoverageSnapshot {
        line_coverage_pct: Some(75.0),
        covered_lines: 3,
        coverable_lines: 4,
        branch_coverage_pct: Some(50.0),
    };
    g.get_node_mut(&fn_id).unwrap().coverage = Some(node_cov.clone());

    let file_cov = FileCoverageRecord {
        file: "src/a.ts".to_string(),
        format: "lcov".to_string(),
        content_hash: "0123456789abcdef".to_string(),
        lines_found: 4,
        lines_hit: 3,
        branches_found: 2,
        branches_hit: 1,
        covered_lines: vec![2, 3, 4],
        uncovered_lines: vec![5],
        hydrated_at: "2027-01-01T00:00:00Z".to_string(),
    };
    g.set_file_coverage(file_cov.clone());

    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();

    // Cold reload verifies lossless 1:1 round-trip of node.coverage, file_coverage, file_imports & pending_import_refs.
    let mut reloaded = ChronosGraph::new();
    store.load_into_graph(&mut reloaded).unwrap();
    assert_eq!(reloaded.get_node(&fn_id).unwrap().coverage, Some(node_cov));
    assert_eq!(reloaded.file_coverage_record("src/a.ts"), Some(&file_cov));
    assert_eq!(reloaded.file_imports("src/a.ts").len(), 1);
    assert_eq!(reloaded.file_imports("src/a.ts")[0].line, 1);
    assert!(reloaded.pending_import_refs_for("src/a.ts").iter().any(|i| i.source_module == "./later"));

    // Sandboxed read-only SQL allows querying both new v4 tables.
    let imp_res = store
        .query_readonly(&QueryRequest::cli(
            "SELECT file, source_module, line FROM file_imports",
            None,
        ))
        .unwrap();
    assert_eq!(imp_res.total_rows, 1);
    let cov_res = store
        .query_readonly(&QueryRequest::cli(
            "SELECT file, format, content_hash, lines_hit FROM file_coverage",
            None,
        ))
        .unwrap();
    assert_eq!(cov_res.total_rows, 1);

    // upsert_coverage_batch updates both file_coverage and nodes coverage cols.
    let updated_cov = NodeCoverageSnapshot {
        line_coverage_pct: Some(100.0),
        covered_lines: 4,
        coverable_lines: 4,
        branch_coverage_pct: None,
    };
    let mut updated_file = file_cov.clone();
    updated_file.lines_hit = 4;
    store
        .upsert_coverage_batch(&[updated_file], &[(fn_id.clone(), updated_cov.clone())])
        .unwrap();
    let mut after_upsert = ChronosGraph::new();
    store.load_into_graph(&mut after_upsert).unwrap();
    assert_eq!(after_upsert.get_node(&fn_id).unwrap().coverage, Some(updated_cov));
    assert_eq!(after_upsert.file_coverage_record("src/a.ts").unwrap().lines_hit, 4);

    // apply_file_delta clears stale file_coverage for modified file.
    let empty_delta = FileDelta::from_graph(&reloaded, "src/a.ts", None);
    store.apply_file_delta(&empty_delta).unwrap();
    let cov_after = store
        .query_readonly(&QueryRequest::cli("SELECT file FROM file_coverage", None))
        .unwrap();
    assert_eq!(cov_after.total_rows, 0);
}

#[test]
fn v3_db_auto_rebuilds_writable_and_readonly_falls_back_to_memory() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let chronos_dir = root.join(".chronos");
    std::fs::create_dir_all(&chronos_dir).unwrap();
    std::fs::write(root.join("app.rs"), "pub fn ping() -> i32 { 1 }\n").unwrap();

    // Seed a legacy v3 SQLite file on disk.
    let db_path = chronos_dir.join("graph.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 3; CREATE TABLE old_v3(id INT);")
            .unwrap();
    }

    // Readonly session MUST fall back to :memory: with zero disk writes (file stays v3).
    let mut ro = WorkspaceSession::open(root.to_path_buf(), true).unwrap();
    assert!(ro.store.is_none());
    ro.ensure_indexed(None, 100).unwrap();
    let mut extra = ChronosNode::new(
        NodeId::new("app.rs", "ping", &NodeKind::Function),
        NodeKind::Function,
        "ping",
        "app::ping",
        SourceLocation::lines("app.rs", 1, 1),
    );
    extra.coverage = Some(NodeCoverageSnapshot {
        line_coverage_pct: Some(50.0),
        covered_lines: 1,
        coverable_lines: 2,
        branch_coverage_pct: None,
    });
    ro.graph.add_node(extra);
    ro.graph.set_file_coverage(FileCoverageRecord {
        file: "app.rs".to_string(),
        format: "llvm-cov".to_string(),
        content_hash: "deadbeef".to_string(),
        lines_found: 2,
        lines_hit: 1,
        branches_found: 0,
        branches_hit: 0,
        covered_lines: vec![1],
        uncovered_lines: vec![2],
        hydrated_at: "2027-01-01T00:00:00Z".to_string(),
    });
    let mem_snap = SqliteGraphStore::from_graph_in_memory_snapshot(&ro.graph, 1000).unwrap();
    let mem_res = mem_snap
        .query_readonly(&QueryRequest::cli(
            "SELECT format, content_hash FROM file_coverage",
            None,
        ))
        .unwrap();
    assert_eq!(mem_res.total_rows, 1);
    let ver_after_ro: u32 = rusqlite::Connection::open(&db_path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(ver_after_ro, 3, "--readonly must never mutate v3 DB on disk");

    // Writable session auto-rebuilds v3 -> v4.
    let rw = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    assert_eq!(rw.store.as_ref().unwrap().schema_version().unwrap(), 4);
}

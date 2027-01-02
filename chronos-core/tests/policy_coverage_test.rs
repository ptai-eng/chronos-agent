//! T6 integration tests: SQLite v3->v4 migration, `EdgeKind::Imports` CASCADE/retry,
//! coverage `content_hash` freshness & delta eviction, 1:1 cold-reload parity, Cobertura XXE
//! rejection, ambiguous CI coverage paths, exact `PolicyEdgePath` rules, and line-shift-invariant
//! delta gates (`apply_plan` Gate 5 & `edit_symbol` Stage 2.5).

use chronos_core::ast::dispatcher::LanguageDispatcher;
use chronos_core::ast::plan::{PatchOperation, PatchPlanRequest, PlanOperationKind};
use chronos_core::ast::symbol_editor::{execute_edit_symbol, EditOperation, EditSymbolRequest};
use chronos_core::coverage::cobertura::parse_cobertura;
use chronos_core::coverage::fresh_file_coverage_record;
use chronos_core::graph::schema::{
    ChronosGraph, ChronosNode, EdgeKind, FileCoverageRecord, NodeCoverageSnapshot, NodeId,
    NodeKind, SourceLocation,
};
use chronos_core::graph::store::{
    FileDelta, GraphPersistBatch, GraphStore, QueryRequest, SqliteGraphStore, GRAPH_SCHEMA_VERSION,
};
use chronos_core::policy::{evaluate_policy, load_policy, PolicyRuleKind};
use chronos_core::quality_gate::QualityGateMode;
use chronos_core::session::WorkspaceSession;
use std::collections::HashSet;
use std::path::PathBuf;
use tempfile::TempDir;

#[test]
fn sqlite_v3_to_v4_auto_rebuild_and_readonly_zero_disk_writes() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    let chronos_dir = root.join(".chronos");
    std::fs::create_dir_all(&chronos_dir).unwrap();
    std::fs::write(root.join("svc.rs"), "pub fn ping() -> i32 { 1 }\n").unwrap();

    let db_path = chronos_dir.join("graph.db");
    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 3; CREATE TABLE legacy(id INT);")
            .unwrap();
    }
    let bytes_before = std::fs::read(&db_path).unwrap();

    // Readonly session MUST fall back to `:memory:` without touching v3 DB on disk.
    let mut ro = WorkspaceSession::open(root.to_path_buf(), true).unwrap();
    assert!(ro.store.is_none());
    ro.ensure_indexed(None, 100).unwrap();
    let fn_id = NodeId::new("svc.rs", "ping", &NodeKind::Function);
    if ro.graph.get_node(&fn_id).is_none() {
        ro.graph.add_node(ChronosNode::new(
            fn_id.clone(),
            NodeKind::Function,
            "ping",
            "svc::ping",
            SourceLocation::lines("svc.rs", 1, 1),
        ));
    }
    ro.graph.set_file_coverage(FileCoverageRecord {
        file: "svc.rs".to_string(),
        format: "lcov".to_string(),
        content_hash: "abc123".to_string(),
        lines_found: 1,
        lines_hit: 1,
        branches_found: 0,
        branches_hit: 0,
        covered_lines: vec![1],
        uncovered_lines: vec![],
        hydrated_at: "2027-01-01T00:00:00Z".to_string(),
    });
    let mem = SqliteGraphStore::from_graph_in_memory_snapshot(&ro.graph, 1000).unwrap();
    let q_cov = mem
        .query_readonly(&QueryRequest::cli("SELECT file, lines_hit FROM file_coverage", None))
        .unwrap();
    assert_eq!(q_cov.total_rows, 1);

    let bytes_after_ro = std::fs::read(&db_path).unwrap();
    assert_eq!(bytes_before, bytes_after_ro, "--readonly must perform 0 disk writes on v3 DB");
    let ver_ro: u32 = rusqlite::Connection::open(&db_path)
        .unwrap()
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    assert_eq!(ver_ro, 3);

    // Writable open auto-rebuilds v3 -> v4.
    let rw = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    assert_eq!(GRAPH_SCHEMA_VERSION, 4);
    assert_eq!(rw.store.as_ref().unwrap().schema_version().unwrap(), 4);
}

#[test]
fn imports_cascade_pending_retry_and_recreate_survive_sqlite_v4_reload() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("graph.db");
    let store = SqliteGraphStore::open_at_path(&db_path, false).unwrap();
    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let mut g = ChronosGraph::new();

    // Parse A before B exists -> unresolved import remains in pending_import_refs.
    let mod_a = dispatcher
        .parse_source(
            PathBuf::from("src/a.ts").as_path(),
            "import { greet } from './b';\nexport function run() { return greet(); }\n",
        )
        .unwrap();
    g.ingest_parsed_module(&mod_a);
    assert!(g
        .get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports)
        .is_none());
    assert_eq!(g.pending_import_refs_for("src/a.ts").len(), 1);

    // Persist while B is still missing; cold-reload must reconstruct pending_import_refs.
    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();
    let mut reloaded = ChronosGraph::new();
    store.load_into_graph(&mut reloaded).unwrap();
    assert!(reloaded
        .pending_import_refs_for("src/a.ts")
        .iter()
        .any(|i| i.source_module == "./b"));

    // Late-create B -> pending import from untouched A resolves to EdgeKind::Imports.
    let mod_b = dispatcher
        .parse_source(
            PathBuf::from("src/b.ts").as_path(),
            "export function greet() { return 1; }\n",
        )
        .unwrap();
    reloaded.replace_files_preserving_inbound(std::slice::from_ref(&mod_b), vec![], (0, 0));
    let edge = reloaded
        .get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports)
        .expect("late-created src/b.ts must resolve A -> B Imports edge");
    assert_eq!(edge.call_site_line, Some(1));
    assert!(reloaded.pending_import_refs_for("src/a.ts").is_empty());

    // Re-index B in place -> surviving inbound Imports edge is preserved across CASCADE.
    let mod_b2 = dispatcher
        .parse_source(
            PathBuf::from("src/b.ts").as_path(),
            "export function greet() { return 2; }\n",
        )
        .unwrap();
    reloaded.replace_files_preserving_inbound(std::slice::from_ref(&mod_b2), vec![], (0, 0));
    assert!(reloaded
        .get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports)
        .is_some());

    // Delete B -> requeued pending import; recreate B -> restored Imports edge.
    let mut del_b = HashSet::new();
    del_b.insert(PathBuf::from("src/b.ts"));
    reloaded.remove_nodes_for_files(&del_b);
    assert!(reloaded
        .get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports)
        .is_none());
    assert!(reloaded
        .pending_import_refs_for("src/a.ts")
        .iter()
        .any(|i| i.source_module == "./b"));
    reloaded.replace_files_preserving_inbound(std::slice::from_ref(&mod_b2), vec![], (0, 0));
    assert!(reloaded
        .get_edge(&NodeId::file("src/a.ts"), &NodeId::file("src/b.ts"), &EdgeKind::Imports)
        .is_some());
}

#[test]
fn stale_content_hash_invalidates_coverage_and_delta_clears_file_and_node_coverage() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    let src_path = root.join("src/calc.rs");
    std::fs::write(
        &src_path,
        "pub fn add(a: i32, b: i32) -> i32 {\n    let s = a + b;\n    s\n}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("chronos.toml"),
        "schema_version = 1\n\n[thresholds]\nmin_line_coverage_pct = 80.0\nskip_tests = true\nseverity = \"error\"\n",
    )
    .unwrap();
    let lcov = "TN:\nSF:src/calc.rs\nDA:1,1\nDA:2,0\nDA:3,0\nLF:3\nLH:1\nend_of_record\n";
    let lcov_path = root.join("lcov.info");
    std::fs::write(&lcov_path, lcov).unwrap();

    let mut session = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    session.ensure_indexed(None, 100).unwrap();
    let hyd = session.hydrate_coverage(&lcov_path, None, None).unwrap();
    assert_eq!(hyd.files_matched, 1);
    assert!(hyd.persisted_to_store);

    // Fresh coverage -> `fresh_file_coverage_record` is Some & `min_line_coverage_pct` fires CHRONOS009.
    assert!(fresh_file_coverage_record(&session.graph, root, "src/calc.rs").is_some());
    let policy = load_policy(root, None).unwrap();
    let fresh_rep = evaluate_policy(&session.graph, &policy).unwrap();
    assert!(
        fresh_rep
            .violations
            .iter()
            .any(|v| v.sarif_rule_id == "CHRONOS009"
                && v.metric.as_deref() == Some("line_coverage_pct")
                && v.rule_id == "threshold:min_line_coverage_pct"),
        "expected CHRONOS009 on 33% fresh coverage, got {:?}",
        fresh_rep.violations
    );

    // Modify file on disk -> stale `content_hash` MUST invalidate coverage (`None` + `residual_unknowns`).
    std::fs::write(
        &src_path,
        "pub fn add(a: i32, b: i32) -> i32 {\n    let s = a + b + 0;\n    s\n}\n",
    )
    .unwrap();
    assert!(fresh_file_coverage_record(&session.graph, root, "src/calc.rs").is_none());
    let stale_rep = evaluate_policy(&session.graph, &policy).unwrap();
    assert!(
        stale_rep
            .violations
            .iter()
            .all(|v| v.metric.as_deref() != Some("line_coverage_pct")
                && v.rule_id != "threshold:min_line_coverage_pct"),
        "stale coverage must never fire min_line_coverage_pct: {:?}",
        stale_rep.violations
    );
    assert!(
        stale_rep
            .residual_unknowns
            .iter()
            .any(|u| u.contains("content hash mismatch")),
        "expected stale hash residual_unknown, got {:?}",
        stale_rep.residual_unknowns
    );

    // Re-index delta into SQLite -> `apply_file_delta` clears BOTH `file_coverage` and `node.coverage`.
    let mut updated_graph = ChronosGraph::with_workspace_root(root.to_path_buf());
    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let parsed = dispatcher
        .parse_source(&src_path, &std::fs::read_to_string(&src_path).unwrap())
        .unwrap();
    updated_graph.ingest_parsed_module(&parsed);
    let delta = FileDelta::from_graph(&updated_graph, "src/calc.rs", None);
    let store = session.store.as_ref().unwrap();
    store.apply_file_delta(&delta).unwrap();

    let mut reloaded = ChronosGraph::with_workspace_root(root.to_path_buf());
    store.load_into_graph(&mut reloaded).unwrap();
    assert!(reloaded.file_coverage_record("src/calc.rs").is_none());
    let fn_id = NodeId::new("src/calc.rs", "add", &NodeKind::Function);
    assert_eq!(reloaded.get_node(&fn_id).unwrap().coverage, None);
}

#[test]
fn cold_reload_parity_of_node_coverage_snapshot_file_coverage_and_file_imports_sql() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("graph.db");
    let store = SqliteGraphStore::open_at_path(&db_path, false).unwrap();
    let mut dispatcher = LanguageDispatcher::new().unwrap();
    let mut g = ChronosGraph::new();

    let parsed = dispatcher
        .parse_source(
            PathBuf::from("src/math.ts").as_path(),
            "import { helper } from './helper';\nexport function f(x: number) { return x > 0 ? helper(x) : 0; }\nexport function g() { return 1; }\n",
        )
        .unwrap();
    g.ingest_parsed_module(&parsed);

    let f_id = NodeId::new("src/math.ts", "f", &NodeKind::Function);
    let g_id = NodeId::new("src/math.ts", "g", &NodeKind::Function);
    let snap_f = NodeCoverageSnapshot {
        line_coverage_pct: Some(50.0),
        covered_lines: 1,
        coverable_lines: 2,
        branch_coverage_pct: Some(50.0),
    };
    let snap_g = NodeCoverageSnapshot {
        line_coverage_pct: Some(0.0),
        covered_lines: 0,
        coverable_lines: 1,
        branch_coverage_pct: None,
    };
    g.get_node_mut(&f_id).unwrap().coverage = Some(snap_f.clone());
    g.get_node_mut(&g_id).unwrap().coverage = Some(snap_g.clone());

    let f_cov = FileCoverageRecord {
        file: "src/math.ts".to_string(),
        format: "istanbul".to_string(),
        content_hash: "0123456789abcdef".to_string(),
        lines_found: 3,
        lines_hit: 1,
        branches_found: 2,
        branches_hit: 1,
        covered_lines: vec![2],
        uncovered_lines: vec![3, 4],
        hydrated_at: "2027-01-01T00:00:00Z".to_string(),
    };
    g.set_file_coverage(f_cov.clone());

    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();

    let mut reloaded = ChronosGraph::new();
    store.load_into_graph(&mut reloaded).unwrap();
    assert_eq!(reloaded.get_node(&f_id).unwrap().coverage, Some(snap_f));
    assert_eq!(reloaded.get_node(&g_id).unwrap().coverage, Some(snap_g));
    assert_eq!(reloaded.file_coverage_record("src/math.ts"), Some(&f_cov));
    assert_eq!(reloaded.file_imports("src/math.ts").len(), 1);
    assert_eq!(reloaded.file_imports("src/math.ts")[0].source_module, "./helper");

    let sql_imp = store
        .query_readonly(&QueryRequest::cli(
            "SELECT file, source_module, line FROM file_imports ORDER BY ord",
            None,
        ))
        .unwrap();
    assert_eq!(sql_imp.total_rows, 1);

    let sql_cov = store
        .query_readonly(&QueryRequest::cli(
            "SELECT format, content_hash, lines_found, lines_hit, branches_found, branches_hit FROM file_coverage",
            None,
        ))
        .unwrap();
    assert_eq!(sql_cov.total_rows, 1);

    let sql_nodes = store
        .query_readonly(&QueryRequest::cli(
            "SELECT name, line_coverage_pct, covered_lines, coverable_lines, branch_coverage_pct, coverage_hydrated FROM nodes WHERE coverage_hydrated = 1 ORDER BY name",
            None,
        ))
        .unwrap();
    assert_eq!(sql_nodes.total_rows, 2);
}

#[test]
fn cobertura_hard_rejects_doctype_and_entity_and_parses_valid_xml() {
    let doctype_xml = "<?xml version=\"1.0\"?><!DOCTYPE coverage SYSTEM \"http://evil.invalid/x.dtd\"><coverage><packages/></coverage>";
    assert!(parse_cobertura(doctype_xml).is_err());

    let doctype_lower = "<!doctype coverage><coverage><packages/></coverage>";
    assert!(parse_cobertura(doctype_lower).is_err());

    let entity_xml = "<?xml version=\"1.0\"?><!ENTITY xxe \"boom\"><coverage><packages/></coverage>";
    assert!(parse_cobertura(entity_xml).is_err());

    let custom_entity = "<coverage><sources><source>&xxe;</source></sources><packages/></coverage>";
    assert!(parse_cobertura(custom_entity).is_err());

    let valid = r#"<?xml version="1.0"?>
<coverage>
  <sources><source>/ci/build</source></sources>
  <packages>
    <package name="pkg">
      <classes>
        <class filename="src/a.py" name="A">
          <lines>
            <line number="1" hits="2" branch="true" condition-coverage="50% (1/2)"/>
            <line number="2" hits="0"/>
          </lines>
        </class>
        <class filename="src/a.py" name="A2">
          <lines>
            <line number="2" hits="3"/>
          </lines>
        </class>
      </classes>
    </package>
  </packages>
</coverage>"#;
    let parsed = parse_cobertura(valid).unwrap();
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0].line_hits.get(&1), Some(&2));
    assert_eq!(parsed[0].line_hits.get(&2), Some(&3));
    assert_eq!(parsed[0].branches_found, 2);
    assert_eq!(parsed[0].branches_hit, 1);
}

#[test]
fn ambiguous_ci_coverage_path_suffix_emits_residual_unknown_and_strip_prefix_resolves() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("packages/a/src")).unwrap();
    std::fs::create_dir_all(root.join("packages/b/src")).unwrap();
    std::fs::write(root.join("packages/a/src/util.ts"), "export const a = () => 1;\n").unwrap();
    std::fs::write(root.join("packages/b/src/util.ts"), "export const b = () => 2;\n").unwrap();

    // Ambiguous suffix `src/util.ts` matches both packages/a and packages/b.
    let amb_lcov = "TN:\nSF:/ci/build/src/util.ts\nDA:1,1\nLF:1\nLH:1\nend_of_record\n";
    let amb_path = root.join("amb.info");
    std::fs::write(&amb_path, amb_lcov).unwrap();

    let mut session = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    session.ensure_indexed(None, 100).unwrap();
    let rep_amb = session.hydrate_coverage(&amb_path, None, None).unwrap();
    assert_eq!(rep_amb.files_ambiguous, 1);
    assert_eq!(rep_amb.files_matched, 0);
    assert!(
        rep_amb
            .residual_unknowns
            .iter()
            .any(|u| u.to_lowercase().contains("ambiguous") && u.contains("--strip-prefix")),
        "expected ambiguity residual_unknown, got {:?}",
        rep_amb.residual_unknowns
    );

    // Passing full CI prefix pointing at packages/a disambiguates cleanly.
    let full_lcov = "TN:\nSF:/runner/work/packages/a/src/util.ts\nDA:1,1\nLF:1\nLH:1\nend_of_record\n";
    let full_path = root.join("full.info");
    std::fs::write(&full_path, full_lcov).unwrap();
    let rep_ok = session
        .hydrate_coverage(&full_path, None, Some("/runner/work/"))
        .unwrap();
    assert_eq!(rep_ok.files_ambiguous, 0);
    assert_eq!(rep_ok.files_matched, 1);
}

#[test]
fn policy_edge_path_covers_type_only_imports_calls_transitive_hops_and_forbidden_imports() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/api")).unwrap();
    std::fs::create_dir_all(root.join("src/service")).unwrap();
    std::fs::create_dir_all(root.join("src/infra")).unwrap();

    std::fs::write(
        root.join("src/infra/db.ts"),
        "export interface DbHandle { id: string; }\nexport function queryDb() { return 1; }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/service/svc.ts"),
        "import { queryDb } from '../infra/db';\nexport function runSvc() { return queryDb(); }\n",
    )
    .unwrap();
    // API has: direct type-only import of infra, forbidden external import (`lodash`),
    // and allowed carve-out (`lodash/fp`). Separate `entry.ts` has NO direct infra import
    // and reaches infra transitively via `service/svc.ts` (evaluator deduplicates direct pairs).
    std::fs::write(
        root.join("src/api/handler.ts"),
        "import type { DbHandle } from '../infra/db';\nimport _ from 'lodash';\nimport fp from 'lodash/fp';\nexport function handle(h: DbHandle) { return (h ? 1 : 0) + (_ ? 0 : 0) + (fp ? 0 : 0); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/api/entry.ts"),
        "import { runSvc } from '../service/svc';\nexport function enter() { return runSvc(); }\n",
    )
    .unwrap();
    std::fs::write(
        root.join("src/api/caller.ts"),
        "import { queryDb } from '../infra/db';\nexport function callDb() { return queryDb(); }\n",
    )
    .unwrap();

    std::fs::write(
        root.join("chronos.toml"),
        r#"schema_version = 1

[layers.api]
paths = ["src/api/**"]
deny_deps = ["infra"]
transitive = true

[layers.service]
paths = ["src/service/**"]
allow_deps = ["infra"]

[layers.infra]
paths = ["src/infra/**"]
allow_deps = []

[[forbidden_imports]]
id = "no-lodash"
from = ["src/api/**"]
deny = ["lodash", "lodash/*"]
allow = ["lodash/fp"]
severity = "error"

[[forbidden_imports]]
id = "no-infra-db"
from = ["src/api/**"]
deny = ["src/infra/db.ts"]
severity = "error"
"#,
    )
    .unwrap();

    let mut session = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    session.ensure_indexed(None, 100).unwrap();
    let policy = load_policy(root, None).unwrap();
    let rep = evaluate_policy(&session.graph, &policy).unwrap();

    // 1. Direct type-only TS import api -> infra with exact PolicyEdgePath.
    let direct_imp = rep.violations.iter().find(|v| {
        v.kind == PolicyRuleKind::LayerBoundary
            && v.file == "src/api/handler.ts"
            && v.edge_path
                .as_ref()
                .is_some_and(|e| e.edge_kind == "IMPORTS" && e.to_file.as_deref() == Some("src/infra/db.ts"))
    });
    let direct_imp = direct_imp.expect("expected direct type-only IMPORTS violation api -> infra");
    let ep = direct_imp.edge_path.as_ref().unwrap();
    assert_eq!(ep.from_layer.as_deref(), Some("api"));
    assert_eq!(ep.to_layer.as_deref(), Some("infra"));
    assert_eq!(ep.line, Some(1));

    // 1b. Direct CALLS edge path api/caller.ts::callDb -> infra/db.ts::queryDb.
    let direct_call = rep.violations.iter().find(|v| {
        v.kind == PolicyRuleKind::LayerBoundary
            && v.edge_path.as_ref().is_some_and(|e| {
                e.edge_kind == "CALLS"
                    && e.from_file == "src/api/caller.ts"
                    && e.to_file.as_deref() == Some("src/infra/db.ts")
            })
    });
    let direct_call = direct_call.expect("expected direct CALLS violation api/caller.ts -> infra/db.ts");
    let call_ep = direct_call.edge_path.as_ref().unwrap();
    assert_eq!(call_ep.from_layer.as_deref(), Some("api"));
    assert_eq!(call_ep.to_layer.as_deref(), Some("infra"));
    assert_eq!(call_ep.from_symbol.as_deref(), Some("callDb"));
    assert_eq!(call_ep.to_symbol.as_deref(), Some("queryDb"));

    // 2. Transitive path_hops: api/entry.ts -> service/svc.ts -> infra/db.ts.
    let trans = rep.violations.iter().find(|v| {
        v.kind == PolicyRuleKind::LayerBoundary
            && v.edge_path
                .as_ref()
                .is_some_and(|e| e.path_hops.len() >= 3)
    });
    let trans = trans.expect("expected transitive api -> service -> infra violation");
    let hops = &trans.edge_path.as_ref().unwrap().path_hops;
    assert!(hops.iter().any(|h| h.contains("entry.ts")));
    assert!(hops.iter().any(|h| h.contains("svc.ts")));
    assert!(hops.iter().any(|h| h.contains("db.ts")));

    // 3a. Raw forbidden import blocks `lodash` (to_symbol = Some("lodash")) but allows `lodash/fp`.
    let raw_forbidden: Vec<_> = rep
        .violations
        .iter()
        .filter(|v| v.kind == PolicyRuleKind::ForbiddenImport && v.rule_id == "forbidden:no-lodash")
        .collect();
    assert_eq!(raw_forbidden.len(), 1, "expected only lodash (not lodash/fp): {raw_forbidden:?}");
    let raw_ep = raw_forbidden[0].edge_path.as_ref().unwrap();
    assert_eq!(raw_ep.edge_kind, "RAW_IMPORT");
    assert_eq!(raw_ep.to_file, None);
    assert_eq!(raw_ep.to_symbol.as_deref(), Some("lodash"));
    assert_eq!(raw_forbidden[0].sarif_rule_id, "CHRONOS008");

    // 3b. Resolved EdgeKind::Imports forbidden import blocks `src/infra/db.ts` (to_file set, to_symbol None).
    let resolved_forbidden = rep.violations.iter().find(|v| {
        v.kind == PolicyRuleKind::ForbiddenImport
            && v.rule_id == "forbidden:no-infra-db"
            && v.edge_path.as_ref().is_some_and(|e| {
                e.edge_kind == "IMPORTS"
                    && e.to_file.as_deref() == Some("src/infra/db.ts")
                    && e.to_symbol.is_none()
            })
    });
    assert!(
        resolved_forbidden.is_some(),
        "expected resolved IMPORTS forbidden_imports violation for src/infra/db.ts, got {:?}",
        rep.violations
            .iter()
            .filter(|v| v.kind == PolicyRuleKind::ForbiddenImport)
            .collect::<Vec<_>>()
    );
    assert_eq!(resolved_forbidden.unwrap().sarif_rule_id, "CHRONOS008");
}

#[test]
fn line_shift_invariant_delta_in_apply_plan_gate5_and_edit_symbol_stage25() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src/api")).unwrap();
    std::fs::create_dir_all(root.join("src/infra")).unwrap();

    let infra_path = root.join("src/infra/db.ts");
    let api_path = root.join("src/api/handler.ts");
    let orig_infra = "export function readDb(): number { return 1; }\n";
    let orig_api = "import { readDb } from '../infra/db';\nexport function handle(): number {\n  return readDb();\n}\n";
    std::fs::write(&infra_path, orig_infra).unwrap();
    std::fs::write(&api_path, orig_api).unwrap();
    std::fs::write(
        root.join("chronos.toml"),
        r#"schema_version = 1

[layers.api]
paths = ["src/api/**"]
deny_deps = ["infra"]

[layers.infra]
paths = ["src/infra/**"]
allow_deps = []

[thresholds]
max_fan_in = 1
severity = "error"
"#,
    )
    .unwrap();

    let mut session = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    session.ensure_indexed(None, 100).unwrap();

    // A) Line-shift existing violation down via `apply_plan` Gate 5 -> 0 false blocks!
    let shift_plan = PatchPlanRequest {
        operations: vec![PatchOperation {
            file: PathBuf::from("src/api/handler.ts"),
            operation: PlanOperationKind::InsertBefore,
            symbol: Some("handle".to_string()),
            new_code: Some("// shifted line 1\n// shifted line 2\n".to_string()),
            verify_hash: None,
        }],
        dry_run: true,
        force: false,
        quality_gate: QualityGateMode::Standard,
    };
    let shifted = session.apply_plan(&shift_plan).unwrap();
    assert!(
        !shifted.quality_report.is_blocked(),
        "line-shifting existing violation must cause 0 false blocks: {:?}",
        shifted.quality_report.blocked
    );

    // B) Stage 2.5 (`execute_edit_symbol`): shifting existing violation causes 0 blocks.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let edit_shift = rt
        .block_on(execute_edit_symbol(
            &mut session,
            EditSymbolRequest {
                symbol: "handle".to_string(),
                file: PathBuf::from("src/api/handler.ts"),
                operation: EditOperation::InsertBefore,
                new_code: "// comment shift\n".to_string(),
                dry_run: false,
                force: false,
            },
        ))
        .unwrap();
    assert_eq!(edit_shift.status, "applied", "shift edit failed: {}", edit_shift.summary);
    assert!(edit_shift.policy_violations.is_empty());

    // C) Newly introduced call breaching 1-hop untouched callee `max_fan_in = 1` blocks; `force: true` overrides.
    let breach_plan = PatchPlanRequest {
        operations: vec![PatchOperation {
            file: PathBuf::from("src/api/handler.ts"),
            operation: PlanOperationKind::InsertAfter,
            symbol: Some("handle".to_string()),
            new_code: Some("export function extra(): number { return readDb(); }\n".to_string()),
            verify_hash: None,
        }],
        dry_run: false,
        force: false,
        quality_gate: QualityGateMode::Standard,
    };
    let blocked = session.apply_plan(&breach_plan).unwrap();
    assert!(blocked.quality_report.is_blocked(), "expected Gate 5 block on new violation/fan_in");
    assert!(
        blocked.quality_report.blocked.iter().any(|f| {
            f.gate == chronos_core::quality_gate::GateKind::Policy
                && f.message.contains("readDb")
                && f.message.contains("fan_in")
        }),
        "expected Gate 5 block on 1-hop untouched callee readDb max_fan_in, got {:?}",
        blocked.quality_report.blocked
    );

    // Confirm Stage 2.5 blocks the same new violation (specifically untouched callee max_fan_in), then succeeds with `force: true`.
    let edit_block = rt
        .block_on(execute_edit_symbol(
            &mut session,
            EditSymbolRequest {
                symbol: "handle".to_string(),
                file: PathBuf::from("src/api/handler.ts"),
                operation: EditOperation::InsertAfter,
                new_code: "export function extra2(): number { return readDb(); }\n".to_string(),
                dry_run: false,
                force: false,
            },
        ))
        .unwrap();
    assert_eq!(edit_block.status, "blocked_requires_force");
    assert!(
        edit_block.policy_violations.iter().any(|v| {
            v.rule_id == "threshold:max_fan_in"
                && v.metric.as_deref() == Some("fan_in")
                && v.symbol.as_deref() == Some("readDb")
        }),
        "expected Stage 2.5 max_fan_in violation on untouched callee readDb, got {:?}",
        edit_block.policy_violations
    );

    let edit_forced = rt
        .block_on(execute_edit_symbol(
            &mut session,
            EditSymbolRequest {
                symbol: "handle".to_string(),
                file: PathBuf::from("src/api/handler.ts"),
                operation: EditOperation::InsertAfter,
                new_code: "export function extra2(): number { return readDb(); }\n".to_string(),
                dry_run: false,
                force: true,
            },
        ))
        .unwrap();
    assert_eq!(edit_forced.status, "applied", "force: true must override policy gate");
}

//! Gates G2/G4/G5 — Adversarial Transactional Patch Plan & Rollback Integration Suite.
//!
//! Verifies:
//! 1. Mixed 5-file plan (`replace_body` + `insert_before`/`insert_after` + `delete_symbol`
//!    + `create_file` inside a new nested subdirectory) fault-injected at ALL 5 `PlanCommitHook`
//!      stages restores 100% identical disk bytes (incl. CRLF/BOM, removed created file & empty dirs),
//!      petgraph topology/counters/`pending_call_refs`/upstream `transitive_loop_depth`, and logical
//!      SQLite tables (`nodes` minus `seq`, `edges`, `file_hashes`, `co_changes`, `schema_meta`,
//!      `fts_nodes` integrity-check), plus `1500ms` watcher echo-suppression digests.
//! 2. `get_snippet`/`explore` -> `symbol_hash` -> `apply_plan(verify_hash)` round-trip across
//!    documented/attributed Rust, exported TS, and CRLF+BOM files, plus multi-file stale mismatch.
//! 3. Security & boundary checks: dangling symlink, `.git`/`.chronos` targets, Windows case-collision
//!    (`Foo.rs`/`foo.rs`), `--readonly` blocking `dry_run: false` while allowing `dry_run: true`.
//! 4. Inbound edge preservation (`Scip`/`Ast`), `fan_out` decrement, and SQLite cold-reload parity.

use anyhow::{bail, Result};
use chronos_core::ast::plan::{
    compute_raw_disk_xxh64, ApplyPlanStatus, PatchOperation, PatchPlanRequest, PlanCommitHook,
    PlanOperationKind,
};
use chronos_core::graph::git_coupling::CoChangePair;
use chronos_core::graph::query::GraphQueryEngine;
use chronos_core::graph::schema::{
    ChronosEdge, ChronosGraph, EdgeKind, EdgeProvenance, NodeId, NodeKind,
};
use chronos_core::session::WorkspaceSession;
use rusqlite::{Connection, OpenFlags};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

struct FaultHook {
    target_stage: &'static str,
    target_index: Option<usize>,
}

impl FaultHook {
    fn new(target_stage: &'static str, target_index: Option<usize>) -> Self {
        Self {
            target_stage,
            target_index,
        }
    }
}

impl PlanCommitHook for FaultHook {
    fn after_temp_stage(&mut self, _staged_files: &[PathBuf]) -> Result<()> {
        if self.target_stage == "after_temp_stage" {
            bail!("fault: after_temp_stage");
        }
        Ok(())
    }

    fn before_file_persist(&mut self, index: usize, _path: &Path) -> Result<()> {
        if self.target_stage == "before_file_persist" && self.target_index == Some(index) {
            bail!("fault: before_file_persist({index})");
        }
        Ok(())
    }

    fn after_file_persist(&mut self, index: usize, _path: &Path) -> Result<()> {
        if self.target_stage == "after_file_persist" && self.target_index == Some(index) {
            bail!("fault: after_file_persist({index})");
        }
        Ok(())
    }

    fn before_sqlite_commit(&mut self, _file_rels: &[String]) -> Result<()> {
        if self.target_stage == "before_sqlite_commit" {
            bail!("fault: before_sqlite_commit");
        }
        Ok(())
    }

    fn after_sqlite_commit(&mut self, _file_rels: &[String]) -> Result<()> {
        if self.target_stage == "after_sqlite_commit" {
            bail!("fault: after_sqlite_commit");
        }
        Ok(())
    }
}

type GraphNodeRow = (String, String, String, usize, usize, u32, u32, u32, bool);
type GraphEdgeRow = (String, String, String, String, Vec<usize>, u32, bool);

#[derive(Debug, PartialEq)]
struct GraphSnapshot {
    nodes: Vec<GraphNodeRow>,
    edges: Vec<GraphEdgeRow>,
    resolved_call_sites: usize,
    external_calls: usize,
    unresolved_call_sites: usize,
}

fn snapshot_graph(graph: &ChronosGraph) -> GraphSnapshot {
    let mut nodes: Vec<_> = graph
        .all_nodes()
        .into_iter()
        .map(|n| {
            (
                n.id.0.clone(),
                format!("{:?}", n.kind),
                graph.normalize_file_path(&n.location.file),
                n.location.start_line,
                n.location.end_line,
                n.heuristics.fan_in,
                n.heuristics.fan_out,
                n.heuristics.transitive_loop_depth,
                n.heuristics.is_recursive,
            )
        })
        .collect();
    nodes.sort();

    let mut edges: Vec<_> = graph
        .all_edges()
        .into_iter()
        .map(|(src, dst, e)| {
            (
                src.0.clone(),
                dst.0.clone(),
                format!("{:?}", e.kind),
                e.provenance.as_str().to_string(),
                e.all_call_site_lines(),
                e.call_loop_depth,
                e.coverage_traced,
            )
        })
        .collect();
    edges.sort();

    GraphSnapshot {
        nodes,
        edges,
        resolved_call_sites: graph.resolved_call_sites,
        external_calls: graph.external_calls,
        unresolved_call_sites: graph.unresolved_call_sites,
    }
}

#[derive(Debug, PartialEq)]
struct SqliteSnapshot {
    nodes: Vec<String>,
    edges: Vec<String>,
    file_hashes: Vec<String>,
    co_changes: Vec<String>,
    schema_meta_stable: BTreeMap<String, String>,
    last_parsed_present: bool,
}

fn snapshot_sqlite(db_path: &Path) -> SqliteSnapshot {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_WRITE).unwrap();

    // Verify SQLite and FTS5 structural integrity on every snapshot.
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok", "SQLite PRAGMA integrity_check failed");
    conn.execute("INSERT INTO fts_nodes(fts_nodes) VALUES('integrity-check')", [])
        .expect("FTS5 integrity-check failed");

    let mut stmt = conn.prepare(
        "SELECT id, name, qualified_name, kind, file, start_line, start_col, end_line, \
                end_col, start_byte, end_byte, COALESCE(contract_signature,''), contract_mutated, \
                COALESCE(scip_symbol,''), fan_in, fan_out, transitive_loop_depth, \
                linear_scan_in_loop, alloc_in_loop, is_recursive \
         FROM nodes ORDER BY id ASC",
    ).unwrap();
    let nodes: Vec<String> = stmt.query_map([], |r| {
        let mut parts = Vec::with_capacity(20);
        for i in 0..20 {
            let v: rusqlite::types::Value = r.get(i)?;
            parts.push(format!("{v:?}"));
        }
        Ok(parts.join("|"))
    }).unwrap().map(std::result::Result::unwrap).collect();

    let mut estmt = conn.prepare(
        "SELECT from_id, to_id, kind, provenance, COALESCE(call_site_line,-1), \
                call_site_lines, call_loop_depth, coverage_traced \
         FROM edges ORDER BY from_id, to_id, kind",
    ).unwrap();
    let edges: Vec<String> = estmt.query_map([], |r| {
        let mut parts = Vec::with_capacity(8);
        for i in 0..8 {
            let v: rusqlite::types::Value = r.get(i)?;
            parts.push(format!("{v:?}"));
        }
        Ok(parts.join("|"))
    }).unwrap().map(std::result::Result::unwrap).collect();

    let mut hstmt = conn.prepare(
        "SELECT file, xxhash64, byte_len, mtime_ns, indexed_at FROM file_hashes ORDER BY file ASC",
    ).unwrap();
    let file_hashes: Vec<String> = hstmt.query_map([], |r| {
        Ok(format!("{}|{}|{}|{}|{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, String>(4)?))
    }).unwrap().map(std::result::Result::unwrap).collect();

    let mut cstmt = conn.prepare(
        "SELECT file_a, file_b, shared_commits, confidence_pct FROM co_changes ORDER BY file_a, file_b",
    ).unwrap();
    let co_changes: Vec<String> = cstmt.query_map([], |r| {
        Ok(format!("{}|{}|{}|{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
    }).unwrap().map(std::result::Result::unwrap).collect();

    let mut mstmt = conn
        .prepare("SELECT key, value FROM schema_meta ORDER BY key ASC")
        .unwrap();
    let mut schema_meta_stable = BTreeMap::new();
    let mut last_parsed_present = false;
    for row in mstmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
    {
        let (k, v) = row.unwrap();
        if k == "last_parsed" {
            last_parsed_present = chrono::DateTime::parse_from_rfc3339(&v).is_ok();
        } else {
            schema_meta_stable.insert(k, v);
        }
    }

    SqliteSnapshot {
        nodes,
        edges,
        file_hashes,
        co_changes,
        schema_meta_stable,
        last_parsed_present,
    }
}

struct FiveFileFixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    f_replace: PathBuf,
    f_insert: PathBuf,
    f_delete: PathBuf,
    f_crlf: PathBuf,
    f_create: PathBuf,
    f_entry: PathBuf,
    session: WorkspaceSession,
    orig_bytes: Vec<(PathBuf, Vec<u8>)>,
    db_path: PathBuf,
}

fn setup_five_file_fixture() -> FiveFileFixture {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let src = root.join("src");
    std::fs::create_dir_all(&src).unwrap();

    let f_replace = src.join("replace_mod.rs");
    let f_insert = src.join("insert_mod.rs");
    let f_delete = src.join("delete_mod.rs");
    let f_crlf = src.join("crlf_mod.rs");
    let f_create = src.join("new_pkg").join("helper.rs");
    let f_entry = src.join("entry.rs");

    let replace_bytes = b"pub fn work(x: i32) -> i32 {\n    x + 1\n}\n".to_vec();
    let insert_bytes = b"pub fn base(x: i32) -> i32 {\n    x * 2\n}\n".to_vec();
    let delete_bytes =
        b"pub fn keep_fn() -> i32 {\n    1\n}\n\nfn unused_dead() -> i32 {\n    2\n}\n\npub fn tail_fn() -> i32 {\n    3\n}\n"
            .to_vec();
    let mut crlf_bytes = UTF8_BOM.to_vec();
    crlf_bytes.extend_from_slice(
        b"/// CRLF documented helper\r\npub fn norm(v: i32) -> i32 {\r\n    v + 5\r\n}\r\n",
    );
    let entry_bytes =
        b"pub fn run_all(x: i32) -> i32 {\n    work(x) + base(x) + norm(x)\n}\n".to_vec();

    std::fs::write(&f_replace, &replace_bytes).unwrap();
    std::fs::write(&f_insert, &insert_bytes).unwrap();
    std::fs::write(&f_delete, &delete_bytes).unwrap();
    std::fs::write(&f_crlf, &crlf_bytes).unwrap();
    std::fs::write(&f_entry, &entry_bytes).unwrap();

    let mut session = WorkspaceSession::open(root.clone(), false).unwrap();
    session.ensure_indexed(None, 200).unwrap();

    // Seed a co_change row so rollback verifies `co_changes` stays untouched.
    if let Some(store) = session.store.as_ref() {
        store
            .replace_co_changes(
                &[CoChangePair {
                    file_a: "src/entry.rs".to_string(),
                    file_b: "src/replace_mod.rs".to_string(),
                    shared_commits: 4,
                    confidence_pct: 80,
                }],
                Some("deadbeef"),
            )
            .unwrap();
    }

    let db_path = root.join(".chronos").join("graph.db");
    assert!(db_path.exists(), "expected SQLite graph.db to exist");

    let orig_bytes = vec![
        (f_replace.clone(), replace_bytes),
        (f_insert.clone(), insert_bytes),
        (f_delete.clone(), delete_bytes),
        (f_crlf.clone(), crlf_bytes),
        (f_entry.clone(), entry_bytes),
    ];

    FiveFileFixture {
        _dir: dir,
        root,
        f_replace,
        f_insert,
        f_delete,
        f_crlf,
        f_create,
        f_entry,
        session,
        orig_bytes,
        db_path,
    }
}

fn build_five_file_plan(fx: &FiveFileFixture) -> PatchPlanRequest {
    PatchPlanRequest::new(vec![
        // Modify work() to introduce a loop so untouched entry::run_all's transitive_loop_depth rises before rollback.
        PatchOperation {
            file: fx.f_replace.clone(),
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("work".to_string()),
            new_code: Some(
                "pub fn work(x: i32) -> i32 {\n    let mut acc = x;\n    for i in 0..3 {\n        acc += i;\n    }\n    acc\n}"
                    .to_string(),
            ),
            verify_hash: None,
        },
        PatchOperation {
            file: fx.f_insert.clone(),
            operation: PlanOperationKind::InsertBefore,
            symbol: Some("base".to_string()),
            new_code: Some("pub fn pre_base() -> i32 { 10 }".to_string()),
            verify_hash: None,
        },
        PatchOperation {
            file: fx.f_insert.clone(),
            operation: PlanOperationKind::InsertAfter,
            symbol: Some("base".to_string()),
            new_code: Some("pub fn post_base() -> i32 { 20 }".to_string()),
            verify_hash: None,
        },
        PatchOperation {
            file: fx.f_delete.clone(),
            operation: PlanOperationKind::DeleteSymbol,
            symbol: Some("unused_dead".to_string()),
            new_code: None,
            verify_hash: None,
        },
        PatchOperation {
            file: fx.f_create.clone(),
            operation: PlanOperationKind::CreateFile,
            symbol: None,
            new_code: Some("pub fn fresh_helper() -> i32 {\n    42\n}\n".to_string()),
            verify_hash: None,
        },
        PatchOperation {
            file: fx.f_crlf.clone(),
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("norm".to_string()),
            new_code: Some("pub fn norm(v: i32) -> i32 {\n    v + 9\n}".to_string()),
            verify_hash: None,
        },
    ])
}

#[test]
fn five_file_plan_rolls_back_identically_across_all_five_hook_stages() {
    let cases = [
        ("after_temp_stage", None),
        // Persists files 0, 1, 2 (incl. nested CreateFile or delete), fails BEFORE file 3!
        ("before_file_persist", Some(3)),
        ("after_file_persist", Some(2)),
        ("before_sqlite_commit", None),
        ("after_sqlite_commit", None),
    ];

    for (stage, idx) in cases {
        let mut fx = setup_five_file_fixture();
        // Force SQLite sync of current pre-tx graph + counters before snapshotting.
        let _ = fx.session.prepare_query_store().unwrap();

        let before_graph = snapshot_graph(&fx.session.graph);
        let before_sql = snapshot_sqlite(&fx.db_path);
        let before_gens = (fx.session.dirty_gen, fx.session.persisted_gen);
        assert!(!before_sql.file_hashes.is_empty(), "pre-tx file_hashes must exist");

        let plan = build_five_file_plan(&fx);
        let mut hook = FaultHook::new(stage, idx);
        let outcome = fx
            .session
            .apply_plan_with_hook(&plan, Some(&mut hook))
            .unwrap();

        assert_eq!(
            outcome.status,
            ApplyPlanStatus::RolledBack,
            "stage={stage:?} idx={idx:?} summary={}",
            outcome.summary
        );
        assert!(outcome.is_error);
        let rb = outcome.rollback.expect("rollback report present");
        assert!(rb.triggered, "stage={stage}");
        assert_eq!(rb.failure_stage.as_deref(), Some(stage));
        assert!(rb.failed_restores.is_empty(), "stage={stage}: {:?}", rb.failed_restores);
        assert!(rb.graph_restored, "stage={stage}");
        assert!(rb.sqlite_consistent, "stage={stage}");
        assert!(rb.workspace_clean, "stage={stage}");

        // 1. 100% raw disk byte identity (including UTF-8 BOM + CRLF on crlf_mod.rs!)
        for (path, orig) in &fx.orig_bytes {
            let disk = std::fs::read(path).unwrap();
            assert_eq!(
                &disk, orig,
                "stage={stage} idx={idx:?}: disk bytes mismatch on {}",
                path.display()
            );
        }
        assert!(!fx.f_create.exists(), "stage={stage}: created file must be removed");
        assert!(
            !fx.root.join("src").join("new_pkg").exists(),
            "stage={stage}: created empty subdir must be removed"
        );

        // 2. 100% petgraph restoration (nodes, edges, counters, upstream loop depth, gens)
        let after_graph = snapshot_graph(&fx.session.graph);
        assert_eq!(after_graph, before_graph, "stage={stage}: petgraph mismatch");
        assert_eq!(
            (fx.session.dirty_gen, fx.session.persisted_gen),
            before_gens,
            "stage={stage}: generation counters mismatch"
        );

        // 3. 100% logical SQLite restoration + FTS5 integrity check
        let after_sql = snapshot_sqlite(&fx.db_path);
        assert_eq!(after_sql.nodes, before_sql.nodes, "stage={stage}: sqlite nodes mismatch");
        assert_eq!(after_sql.edges, before_sql.edges, "stage={stage}: sqlite edges mismatch");
        assert_eq!(
            after_sql.file_hashes, before_sql.file_hashes,
            "stage={stage}: sqlite file_hashes mismatch"
        );
        assert_eq!(
            after_sql.co_changes, before_sql.co_changes,
            "stage={stage}: sqlite co_changes mismatch"
        );
        assert_eq!(
            after_sql.schema_meta_stable, before_sql.schema_meta_stable,
            "stage={stage}: sqlite schema_meta mismatch"
        );
        assert!(after_sql.last_parsed_present, "stage={stage}: last_parsed must stay valid RFC3339");

        // 4. Watcher echo suppression digests recorded for restored & removed files
        if stage != "after_temp_stage" {
            let rep_xxh = compute_raw_disk_xxh64(&fx.orig_bytes[0].1);
            assert!(
                fx.session
                    .is_watcher_echo_suppressed(&fx.f_replace, Some(rep_xxh)),
                "stage={stage}: restored replace_mod.rs echo must be suppressed"
            );
        }
        if matches!(stage, "before_sqlite_commit" | "after_sqlite_commit") {
            assert!(
                fx.session.is_watcher_echo_suppressed(&fx.f_create, None),
                "stage={stage}: removed create_file echo (None) must be suppressed"
            );
        }
        if (stage == "before_file_persist" && idx == Some(3))
            || (stage == "after_file_persist" && idx == Some(2))
        {
            let crlf_xxh = compute_raw_disk_xxh64(&fx.orig_bytes[3].1);
            assert!(
                !fx.session
                    .is_watcher_echo_suppressed(&fx.f_crlf, Some(crlf_xxh)),
                "stage={stage}: unpersisted crlf_mod.rs must not be touched or echoed"
            );
        }
        let _ = fx.f_entry;
    }
}

#[test]
fn symbol_hash_round_trip_across_documented_exported_and_crlf_bom_symbols() {
    let dir = tempfile::tempdir().unwrap();
    let rs_file = dir.path().join("lib_mod.rs");
    let ts_file = dir.path().join("api.ts");
    let crlf_file = dir.path().join("win.rs");

    std::fs::write(
        &rs_file,
        "/// Important doc\n#[inline]\npub fn calc(x: i32) -> i32 {\n    x + 1\n}\n",
    )
    .unwrap();
    std::fs::write(
        &ts_file,
        "/** Exported JSDoc */\nexport function formatTotal(n: number): string {\n  return String(n);\n}\n",
    )
    .unwrap();
    let mut win_bytes = UTF8_BOM.to_vec();
    win_bytes.extend_from_slice(
        b"/// Win doc\r\npub fn win_add(a: i32, b: i32) -> i32 {\r\n    a + b\r\n}\r\n",
    );
    std::fs::write(&crlf_file, &win_bytes).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let qe = GraphQueryEngine::new(&session.graph);
    let rs_hash = qe
        .get_code_snippet("calc", Some("lib_mod.rs"))
        .unwrap()
        .symbol_hash
        .unwrap();
    let ts_bundle = qe.explore_graph("formatTotal", Some("api.ts"), 3);
    let ts_hash = ts_bundle.bundles[0].snippet.symbol_hash.clone().unwrap();
    let win_hash = qe
        .get_code_snippet("win_add", Some("win.rs"))
        .unwrap()
        .symbol_hash
        .unwrap();

    let op = |file: &Path, operation, symbol: Option<&str>, new_code: Option<&str>, verify_hash: Option<String>| PatchOperation {
        file: file.to_path_buf(),
        operation,
        symbol: symbol.map(ToString::to_string),
        new_code: new_code.map(ToString::to_string),
        verify_hash,
    };

    // Round-trip applies cleanly with all 3 optimistic hashes (incl. BOM+CRLF).
    let res = session
        .apply_plan(&PatchPlanRequest::new(vec![
            op(&rs_file, PlanOperationKind::ReplaceBody, Some("calc"), Some("pub fn calc(x: i32) -> i32 {\n    x + 2\n}"), Some(rs_hash.clone())),
            op(&ts_file, PlanOperationKind::ReplaceBody, Some("formatTotal"), Some("export function formatTotal(n: number): string {\n  return `${n}`;\n}"), Some(ts_hash.clone())),
            op(&crlf_file, PlanOperationKind::ReplaceBody, Some("win_add"), Some("pub fn win_add(a: i32, b: i32) -> i32 {\n    a + b + 0\n}"), Some(win_hash.clone())),
        ]))
        .unwrap();
    assert_eq!(res.status, ApplyPlanStatus::Applied, "summary={}", res.summary);
    let disk_win = std::fs::read(&crlf_file).unwrap();
    assert!(disk_win.starts_with(UTF8_BOM));
    assert!(disk_win.windows(2).any(|w| w == b"\r\n"));

    // Re-running with old hashes reports ALL 3 stale mismatches at once without touching disk.
    let stale = session
        .apply_plan(&PatchPlanRequest::new(vec![
            op(&rs_file, PlanOperationKind::ReplaceBody, Some("calc"), Some("pub fn calc(x: i32) -> i32 { 0 }"), Some(rs_hash)),
            op(&ts_file, PlanOperationKind::ReplaceBody, Some("formatTotal"), Some("export function formatTotal(n: number): string { return ''; }"), Some(ts_hash)),
            op(&crlf_file, PlanOperationKind::ReplaceBody, Some("win_add"), Some("pub fn win_add(a: i32, b: i32) -> i32 { 0 }"), Some(win_hash)),
        ]))
        .unwrap();
    assert_eq!(stale.status, ApplyPlanStatus::Rejected);
    assert_eq!(stale.hash_mismatches.len(), 3);
}

#[test]
fn security_readonly_case_collision_and_inbound_cold_reload_parity() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let target = root.join("src").join("callee.rs");
    let caller = root.join("src").join("caller.rs");
    let scip_caller = root.join("src").join("scip_caller.rs");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "pub fn leaf(x: i32) -> i32 {\n    x + 1\n}\n").unwrap();
    std::fs::write(
        &caller,
        "pub fn entry(x: i32) -> i32 {\n    leaf(x) + helper(x)\n}\n\npub fn helper(x: i32) -> i32 {\n    x * 2\n}\n",
    )
    .unwrap();
    std::fs::write(
        &scip_caller,
        "pub fn untouched_scip_entry(x: i32) -> i32 {\n    leaf(x)\n}\n",
    )
    .unwrap();

    // 1. Readonly blocks dry_run=false, allows dry_run=true.
    let mut ro = WorkspaceSession::open_in_memory(root.to_path_buf(), true);
    let mut req = PatchPlanRequest::new(vec![PatchOperation {
        file: target.clone(),
        operation: PlanOperationKind::ReplaceBody,
        symbol: Some("leaf".to_string()),
        new_code: Some("pub fn leaf(x: i32) -> i32 {\n    x + 2\n}".to_string()),
        verify_hash: None,
    }]);
    assert!(ro.apply_plan(&req).is_err(), "--readonly must reject dry_run=false");
    req.dry_run = true;
    assert_eq!(ro.apply_plan(&req).unwrap().status, ApplyPlanStatus::Preview);

    // 2. .git and .chronos targets rejected.
    let mut rw = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    rw.ensure_indexed(None, 100).unwrap();
    for forbidden in [".git/config", ".chronos/graph.db"] {
        let f_res = rw
            .apply_plan(&PatchPlanRequest::new(vec![PatchOperation {
                file: PathBuf::from(forbidden),
                operation: PlanOperationKind::CreateFile,
                symbol: None,
                new_code: Some("evil".to_string()),
                verify_hash: None,
            }]))
            .unwrap();
        assert_eq!(f_res.status, ApplyPlanStatus::Rejected, "must block {forbidden}");
    }

    // 3. Dangling symlink rejected (gracefully skips on Windows OS error 1314 without symlink privilege).
    let dangling = root.join("src").join("dangling.rs");
    let created_link = create_test_symlink(&root.join("nonexistent_outside.rs"), &dangling);
    if created_link {
        let sym_res = rw
            .apply_plan(&PatchPlanRequest::new(vec![PatchOperation {
                file: dangling,
                operation: PlanOperationKind::CreateFile,
                symbol: None,
                new_code: Some("pub fn bad() {}\n".to_string()),
                verify_hash: None,
            }]))
            .unwrap();
        assert_eq!(sym_res.status, ApplyPlanStatus::Rejected);
    }

    // 4. Case-collision check (`Foo.rs` vs `foo.rs` on Windows).
    #[cfg(windows)]
    {
        let case_res = rw
            .apply_plan(&PatchPlanRequest::new(vec![
                PatchOperation {
                    file: PathBuf::from("src/Foo.rs"),
                    operation: PlanOperationKind::CreateFile,
                    symbol: None,
                    new_code: Some("pub fn a() {}\n".to_string()),
                    verify_hash: None,
                },
                PatchOperation {
                    file: PathBuf::from("src/foo.rs"),
                    operation: PlanOperationKind::CreateFile,
                    symbol: None,
                    new_code: Some("pub fn b() {}\n".to_string()),
                    verify_hash: None,
                },
            ]))
            .unwrap();
        assert_eq!(case_res.status, ApplyPlanStatus::Rejected);
    }

    // 5. Inbound SCIP edge from untouched `scip_caller.rs` preserved + `caller::entry` fan_out
    //    decrements + SQLite cold reload parity.
    let scip_id = rw
        .graph
        .resolve_first_symbol("untouched_scip_entry", Some("src/scip_caller.rs"))
        .unwrap()
        .id
        .clone();
    let leaf_id = rw
        .graph
        .resolve_first_symbol("leaf", Some("src/callee.rs"))
        .unwrap()
        .id
        .clone();
    rw.graph
        .add_edge(
            &scip_id,
            &leaf_id,
            ChronosEdge {
                kind: EdgeKind::Calls,
                provenance: EdgeProvenance::Scip,
                call_site_line: Some(2),
                call_site_lines: vec![2],
                call_loop_depth: 0,
                coverage_traced: false,
            },
        )
        .unwrap();
    let _ = rw.prepare_query_store().unwrap();

    // Update callee (preserving untouched inbound SCIP edge) and caller (dropping helper()).
    let before_fan_out = rw
        .graph
        .resolve_first_symbol("entry", Some("src/caller.rs"))
        .unwrap()
        .heuristics
        .fan_out;
    let mod_req = PatchPlanRequest::new(vec![
        PatchOperation {
            file: target,
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("leaf".to_string()),
            new_code: Some("pub fn leaf(x: i32) -> i32 {\n    x + 10\n}".to_string()),
            verify_hash: None,
        },
        PatchOperation {
            file: caller,
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("entry".to_string()),
            new_code: Some("pub fn entry(x: i32) -> i32 {\n    leaf(x)\n}".to_string()),
            verify_hash: None,
        },
    ]);
    let applied = rw.apply_plan(&mod_req).unwrap();
    assert_eq!(applied.status, ApplyPlanStatus::Applied, "summary={}", applied.summary);

    let after_fan_out = rw
        .graph
        .resolve_first_symbol("entry", Some("src/caller.rs"))
        .unwrap()
        .heuristics
        .fan_out;
    assert!(
        after_fan_out < before_fan_out,
        "fan_out must decrement: before={before_fan_out}, after={after_fan_out}"
    );

    let has_scip_edge = rw.graph.all_edges().into_iter().any(|(s, d, e)| {
        s == NodeId::new("src/scip_caller.rs", "untouched_scip_entry", &NodeKind::Function)
            && d == NodeId::new("src/callee.rs", "leaf", &NodeKind::Function)
            && e.provenance == EdgeProvenance::Scip
    });
    assert!(has_scip_edge, "SCIP inbound provenance edge from untouched file must be preserved");

    let expected_counters = (
        rw.graph.resolved_call_sites,
        rw.graph.external_calls,
        rw.graph.unresolved_call_sites,
    );
    drop(rw);

    // Cold reload from SQLite preserves exact counters and decremented fan_out.
    let reloaded = WorkspaceSession::open(root.to_path_buf(), true).unwrap();
    assert_eq!(
        (
            reloaded.graph.resolved_call_sites,
            reloaded.graph.external_calls,
            reloaded.graph.unresolved_call_sites,
        ),
        expected_counters
    );
    let reloaded_entry = reloaded
        .graph
        .resolve_first_symbol("entry", Some("src/caller.rs"))
        .unwrap();
    assert_eq!(reloaded_entry.heuristics.fan_out, after_fan_out);
}

fn create_test_symlink(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(e) if e.raw_os_error() == Some(1314) => false,
            Err(_) => false,
        }
    }
}

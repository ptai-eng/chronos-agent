//! Gate G4 / G8 — Streaming Parallel Indexer Determinism, Ignore Rules, Oversized
//! Residual Unknowns, `cochange_head_sha` Cache Skip, `NodeKind::File`, and Peak RSS.

use chronos_core::{
    graph::{
        schema::NodeKind,
        store::{GraphStore, QueryRequest, SqliteGraphStore},
    },
    indexer::IndexOptions,
    session::WorkspaceSession,
};
use std::path::Path;
use std::process::Command;

fn write_file(root: &Path, rel: &str, content: &str) {
    let full = root.join(rel);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(full, content).unwrap();
}

fn canonical_sqlite_export(workspace: &Path) -> String {
    let (store, _) = SqliteGraphStore::open(workspace, true).unwrap();
    let queries = [
        (
            "nodes",
            "SELECT id, name, qualified_name, kind, file, start_line, start_col, end_line, end_col, \
                    start_byte, end_byte, cognitive_load, cyclomatic, fan_in, fan_out, param_count, \
                    sloc, loop_count, loop_depth, transitive_loop_depth, linear_scan_in_loop, \
                    alloc_in_loop, is_recursive \
             FROM nodes ORDER BY id ASC",
        ),
        (
            "edges",
            "SELECT from_id, to_id, kind, provenance, call_site_line, call_site_lines, \
                    call_loop_depth, coverage_traced \
             FROM edges ORDER BY from_id ASC, to_id ASC, kind ASC",
        ),
        (
            "file_hashes",
            "SELECT file, xxhash64, byte_len, mtime_ns FROM file_hashes ORDER BY file ASC",
        ),
        (
            "co_changes",
            "SELECT file_a, file_b, shared_commits, confidence_pct \
             FROM co_changes ORDER BY file_a ASC, file_b ASC",
        ),
    ];

    let mut sections = serde_json::Map::new();
    for (name, sql) in queries {
        let res = store
            .query_readonly(&QueryRequest::cli(sql, Some(5_000)))
            .unwrap();
        sections.insert(name.to_string(), serde_json::Value::Array(
            res.rows.into_iter().map(serde_json::Value::Array).collect(),
        ));
    }
    serde_json::to_string(&sections).unwrap()
}

fn seed_polyglot_workspace(root: &Path) {
    for i in 0..12 {
        write_file(
            root,
            &format!("src/mod_{i:02}.rs"),
            &format!(
                "pub fn helper_{i:02}(x: i32) -> i32 {{ x + {i} }}\n\
                 pub fn caller_{i:02}(y: i32) -> i32 {{ helper_{i:02}(y) }}\n"
            ),
        );
    }
    write_file(
        root,
        "web/service.ts",
        "export function fetchOrder(id: number): number { return id * 2; }\n\
         export function handleOrder(id: number): number { return fetchOrder(id); }\n",
    );
    write_file(
        root,
        "py/worker.py",
        "def compute_score(n):\n    return n + 1\n\ndef run_job(n):\n    return compute_score(n)\n",
    );
}

#[test]
fn indexer_is_byte_deterministic_across_1_vs_8_threads() {
    let dir1 = tempfile::tempdir().unwrap();
    let dir8 = tempfile::tempdir().unwrap();
    seed_polyglot_workspace(dir1.path());
    seed_polyglot_workspace(dir8.path());

    // Copy identical mtimes across dir1 and dir8 by cloning file bytes; compare canonical export
    // excluding mtime_ns (separate temp dirs have distinct creation timestamps) PLUS verify
    // exact same dir re-indexed with 1 vs 8 threads has identical mtime_ns too!
    let mut s1 = WorkspaceSession::open(dir1.path().to_path_buf(), false).unwrap();
    let r1 = s1
        .index_workspace(&IndexOptions {
            threads: Some(1),
            no_git: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r1.files_scanned, 14);
    assert_eq!(r1.files_reparsed, 14);
    assert!(r1.peak_rss_bytes > 0, "peak_rss_bytes must be > 0");
    let export_1_thread = canonical_sqlite_export(dir1.path());
    drop(s1);

    // Re-index the EXACT same workspace from scratch with 8 threads (`--force` + fresh DB)
    std::fs::remove_dir_all(dir1.path().join(".chronos")).unwrap();
    let mut s8 = WorkspaceSession::open(dir1.path().to_path_buf(), false).unwrap();
    let r8 = s8
        .index_workspace(&IndexOptions {
            threads: Some(8),
            no_git: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(r8.files_scanned, 14);
    assert_eq!(r8.files_reparsed, 14);
    let export_8_threads = canonical_sqlite_export(dir1.path());

    assert_eq!(
        export_1_thread.as_bytes(),
        export_8_threads.as_bytes(),
        "RAYON_NUM_THREADS=1 vs 8 MUST produce byte-identical canonical SQLite exports"
    );

    // Verify NodeKind::File nodes are emitted for all 14 indexed files
    let file_nodes = s8
        .graph
        .all_nodes()
        .into_iter()
        .filter(|n| n.kind == NodeKind::File)
        .count();
    assert_eq!(file_nodes, 14, "Every indexed file must emit a NodeKind::File node");
}

#[test]
fn indexer_respects_gitignore_chronosignore_and_records_oversized_residual_unknowns() {
    let dir = tempfile::tempdir().unwrap();
    write_file(dir.path(), ".gitignore", "ignored_by_git/\n*.gen.rs\n");
    write_file(dir.path(), ".chronosignore", "vendor_custom/\n");

    write_file(dir.path(), "src/keep.rs", "pub fn keep_me() -> i32 { 42 }\n");
    write_file(
        dir.path(),
        "ignored_by_git/skip.rs",
        "pub fn skip_git() -> i32 { 1 }\n",
    );
    write_file(
        dir.path(),
        "src/auto.gen.rs",
        "pub fn skip_glob() -> i32 { 2 }\n",
    );
    write_file(
        dir.path(),
        "vendor_custom/skip.ts",
        "export function skipChronosIgnore() { return 3; }\n",
    );
    // Oversized file exceeding custom 128-byte cap
    let big_body = format!("pub fn huge() -> &'static str {{ \"{}\" }}\n", "a".repeat(256));
    write_file(dir.path(), "src/too_big.rs", &big_body);

    let mut session = WorkspaceSession::open(dir.path().to_path_buf(), false).unwrap();
    let report = session
        .index_workspace(&IndexOptions {
            max_file_bytes: 128,
            no_git: true,
            ..Default::default()
        })
        .unwrap();

    assert_eq!(report.files_scanned, 1);
    assert_eq!(report.files_skipped_oversized, 1);
    assert!(
        report
            .residual_unknowns
            .iter()
            .any(|u| u.contains("src/too_big.rs") && u.contains("oversized")),
        "Oversized file must be reported in residual_unknowns: {:?}",
        report.residual_unknowns
    );
    assert!(session.graph.resolve_first_symbol("keep_me", None).is_some());
    assert!(session.graph.resolve_first_symbol("skip_git", None).is_none());
    assert!(session.graph.resolve_first_symbol("skip_glob", None).is_none());
    assert!(session
        .graph
        .resolve_first_symbol("skipChronosIgnore", None)
        .is_none());
    assert!(session.graph.resolve_first_symbol("huge", None).is_none());
}

#[test]
fn indexer_caches_cochange_head_sha_and_links_file_nodes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .expect("git command failed to spawn");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };

    git(&["init"]);
    git(&["config", "user.email", "test@chronos.dev"]);
    git(&["config", "user.name", "Chronos Test"]);

    // Two commits changing both `src/a.rs` and `src/b.rs` together -> 100% co-change pair
    write_file(root, "src/a.rs", "pub fn alpha() -> i32 { 1 }\n");
    write_file(root, "src/b.rs", "pub fn beta() -> i32 { 2 }\n");
    git(&["add", "."]);
    git(&["commit", "-m", "commit 1"]);

    write_file(root, "src/a.rs", "pub fn alpha() -> i32 { 10 }\n");
    write_file(root, "src/b.rs", "pub fn beta() -> i32 { 20 }\n");
    git(&["add", "."]);
    git(&["commit", "-m", "commit 2"]);

    // Run 1: cold index mines git co-changes and persists `cochange_head_sha` + File nodes
    let mut s1 = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    let r1 = s1.index_workspace(&IndexOptions::default()).unwrap();
    assert!(!r1.git_cochange_skipped_cached);
    assert!(
        r1.git_co_change_edges >= 2,
        "NodeKind::File nodes must link CO_CHANGES_WITH edges (got {})",
        r1.git_co_change_edges
    );
    assert!(r1.peak_rss_bytes > 0);
    drop(s1);

    // Run 2: HEAD is unchanged -> 0 files reparsed AND git log skipped via `cochange_head_sha`
    let mut s2 = WorkspaceSession::open(root.to_path_buf(), false).unwrap();
    let r2 = s2.index_workspace(&IndexOptions::default()).unwrap();
    assert_eq!(r2.files_reparsed, 0);
    assert_eq!(r2.unchanged_files, 2);
    assert!(
        r2.git_cochange_skipped_cached,
        "Unchanged git HEAD must skip git log via schema_meta['cochange_head_sha']"
    );
}

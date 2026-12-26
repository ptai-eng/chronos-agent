//! Gate G3 — Legacy Migration, Windows Symlink/NTFS Junction Safety, `--readonly`
//! Zero-Write Guarantee, and Concurrent WAL Reader/Writer Stress Tests.

use chronos_core::graph::schema::{
    ChronosGraph, ChronosNode, NodeId, NodeKind, SourceLocation,
};
use chronos_core::graph::store::{
    FileDelta, FileHashRecord, GraphPersistBatch, GraphStore, QueryRequest, SqliteGraphStore,
    StoreError, GRAPH_SCHEMA_VERSION,
};
use std::path::Path;
use std::sync::Arc;

fn make_node(file: &str, name: &str) -> ChronosNode {
    ChronosNode::new(
        NodeId::new(file, name, &NodeKind::Function),
        NodeKind::Function,
        name,
        format!("m::{name}"),
        SourceLocation::lines(file, 1, 10),
    )
}

#[test]
fn migration_cleans_v1_6_kuzu_dir_and_preserves_unrelated_user_files() {
    let dir = tempfile::tempdir().unwrap();
    let chronos_dir = dir.path().join(".chronos");
    let legacy_dir = chronos_dir.join("graph.kuzu");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join("stale.db"), b"v1.6 kuzu dir").unwrap();

    // Unrelated user file MUST NEVER be deleted
    let user_file = chronos_dir.join("user-notes.txt");
    std::fs::write(&user_file, b"do not touch").unwrap();

    let (store, report) = SqliteGraphStore::open(dir.path(), false).unwrap();
    assert_eq!(store.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
    assert!(report.cleaned_legacy_artifacts.contains(&"graph.kuzu".to_string()));
    assert!(!legacy_dir.exists(), "Legacy v1.6 graph.kuzu dir must be removed");
    assert!(user_file.exists(), "Unrelated user file in .chronos must be preserved");
    assert_eq!(std::fs::read(&user_file).unwrap(), b"do not touch");
}

#[test]
fn migration_cleans_v1_10_kuzu_file_wal_lock_shadow_and_rebuilds_corrupt_db() {
    let dir = tempfile::tempdir().unwrap();
    let chronos_dir = dir.path().join(".chronos");
    std::fs::create_dir_all(&chronos_dir).unwrap();

    for name in ["graph.kuzu", "graph.kuzu.wal", "graph.kuzu.lock", "graph.kuzu.shadow"] {
        std::fs::write(chronos_dir.join(name), b"legacy v1.10").unwrap();
    }
    let user_cfg = chronos_dir.join("custom.json");
    std::fs::write(&user_cfg, br#"{"keep":true}"#).unwrap();

    // Also plant a corrupt graph.db header to verify clean auto-rebuild
    std::fs::write(chronos_dir.join("graph.db"), b"NOT A VALID SQLITE HEADER").unwrap();

    let (store, report) = SqliteGraphStore::open(dir.path(), false).unwrap();
    assert_eq!(report.cleaned_legacy_artifacts.len(), 4);
    assert!(report.rebuilt_corrupt_db);
    assert!(report.needs_full_reindex);
    assert_eq!(store.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
    assert_eq!(store.run_integrity_check().unwrap(), "ok");
    assert!(user_cfg.exists(), "Unrelated custom.json must never be deleted");
    for name in ["graph.kuzu", "graph.kuzu.wal", "graph.kuzu.lock", "graph.kuzu.shadow"] {
        assert!(!chronos_dir.join(name).exists(), "{name} must be removed");
    }
}

#[test]
fn migration_rebuilds_mismatched_user_version_database() {
    let dir = tempfile::tempdir().unwrap();
    let chronos_dir = dir.path().join(".chronos");
    std::fs::create_dir_all(&chronos_dir).unwrap();
    let db_path = chronos_dir.join("graph.db");

    {
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch("PRAGMA user_version = 1; CREATE TABLE old_tbl(x INT);")
            .unwrap();
    }

    let (store, report) = SqliteGraphStore::open(dir.path(), false).unwrap();
    assert!(report.rebuilt_corrupt_db);
    assert!(report.needs_full_reindex);
    assert_eq!(store.schema_version().unwrap(), GRAPH_SCHEMA_VERSION);
}

#[test]
fn migration_rejects_chronos_symlink_or_ntfs_junction_without_deleting_target() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("workspace");
    let decoy = dir.path().join("external_decoy");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&decoy).unwrap();

    let sentinel = decoy.join("graph.kuzu");
    std::fs::write(&sentinel, b"DO NOT DELETE OUTSIDE WORKSPACE").unwrap();

    let chronos_link = ws.join(".chronos");

    #[cfg(windows)]
    {
        // Create an NTFS directory junction (requires NO admin privileges on Windows!)
        let status = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &chronos_link.to_string_lossy(),
                &decoy.to_string_lossy(),
            ])
            .status()
            .expect("cmd mklink /J should spawn");
        assert!(status.success(), "mklink /J must succeed to test junction defense");
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&decoy, &chronos_link).unwrap();
    }

    let err = SqliteGraphStore::open(&ws, false)
        .err()
        .expect("Opening .chronos symlink/NTFS junction MUST fail");
    assert!(
        matches!(err, StoreError::UnsafePath(_)),
        "Expected UnsafePath error, got {err:?}"
    );
    assert!(
        sentinel.exists(),
        "External decoy target file MUST NOT be deleted or modified"
    );
    assert_eq!(
        std::fs::read(&sentinel).unwrap(),
        b"DO NOT DELETE OUTSIDE WORKSPACE"
    );
}

#[test]
fn readonly_mode_makes_zero_disk_writes_and_handles_os_readonly_db() {
    let dir = tempfile::tempdir().unwrap();

    // 1. Opening --readonly when `.chronos/` does not exist creates NOTHING on disk
    assert!(SqliteGraphStore::open(dir.path(), true).is_err());
    assert!(
        !dir.path().join(".chronos").exists(),
        "--readonly must never create .chronos directory"
    );

    // 2. Plant a legacy graph.kuzu without graph.db; --readonly must NOT delete it
    let chronos_dir = dir.path().join(".chronos");
    std::fs::create_dir_all(&chronos_dir).unwrap();
    let legacy = chronos_dir.join("graph.kuzu");
    std::fs::write(&legacy, b"legacy").unwrap();
    assert!(SqliteGraphStore::open(dir.path(), true).is_err());
    assert!(legacy.exists(), "--readonly must never delete legacy artifacts");

    // 3. Build a real DB in writable mode, checkpoint, then mark graph.db OS read-only
    {
        let (rw, _) = SqliteGraphStore::open(dir.path(), false).unwrap();
        let mut g = ChronosGraph::new();
        g.add_node(make_node("src/ro.rs", "readOnlyFn"));
        rw.replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();
        rw.checkpoint().unwrap();
    }

    let db_path = chronos_dir.join("graph.db");
    // Switch journal_mode to DELETE briefly or leave WAL; either way test zero-write under --readonly
    let mut perms = std::fs::metadata(&db_path).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&db_path, perms).unwrap();
    let mtime_before = std::fs::metadata(&db_path).unwrap().modified().unwrap();

    let (ro, _) = SqliteGraphStore::open(dir.path(), true).unwrap();
    assert!(ro.is_readonly());

    let mut loaded = ChronosGraph::new();
    ro.load_into_graph(&mut loaded).unwrap();
    assert_eq!(loaded.node_count(), 1);

    let q = ro
        .query_readonly(&QueryRequest::mcp("SELECT name FROM nodes", Some(10)))
        .unwrap();
    assert_eq!(q.rows[0][0], serde_json::json!("readOnlyFn"));

    // All write methods MUST return ReadonlyViolation
    assert!(matches!(
        ro.replace_all(&GraphPersistBatch {
            graph: &loaded,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        }),
        Err(StoreError::ReadonlyViolation(_))
    ));
    assert!(matches!(
        ro.replace_co_changes(&[], None),
        Err(StoreError::ReadonlyViolation(_))
    ));
    assert!(matches!(
        ro.upsert_telemetry_batch(&[], "2026-01-01T00:00:00Z"),
        Err(StoreError::ReadonlyViolation(_))
    ));

    let mtime_after = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    assert_eq!(mtime_before, mtime_after, "--readonly must never modify graph.db");

    // Restore writable permission so TempDir cleanup succeeds on Windows
    let mut cleanup_perms = std::fs::metadata(&db_path).unwrap().permissions();
    #[allow(clippy::permissions_set_readonly_false)]
    cleanup_perms.set_readonly(false);
    std::fs::set_permissions(&db_path, cleanup_perms).unwrap();
}

#[test]
fn concurrent_wal_readers_and_writer_have_zero_errors_or_corruption() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = SqliteGraphStore::open(dir.path(), false).unwrap();

    let mut g = ChronosGraph::new();
    for i in 0..20 {
        g.add_node(make_node(&format!("src/f{i}.rs"), &format!("fn_{i}")));
    }
    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();

    let store = Arc::new(store);
    let mut handles = Vec::new();

    // 4 concurrent reader threads running 30 sandboxed SQL queries each
    for _ in 0..4 {
        let s = Arc::clone(&store);
        handles.push(std::thread::spawn(move || {
            for _ in 0..30 {
                let res = s
                    .query_readonly(&QueryRequest::mcp(
                        "SELECT COUNT(*) FROM nodes WHERE kind = 'Function'",
                        Some(5),
                    ))
                    .expect("Concurrent WAL reader must never fail");
                assert_eq!(res.total_rows, 1);
            }
        }));
    }

    // 1 writer thread running 15 incremental file-delta commits concurrently
    let s_writer = Arc::clone(&store);
    handles.push(std::thread::spawn(move || {
        for round in 0..15 {
            let file_rel = format!("src/f{}.rs", round % 5);
            let mut local_g = ChronosGraph::new();
            local_g.add_node(make_node(&file_rel, &format!("fn_round_{round}")));
            let hash = FileHashRecord {
                file: file_rel.clone(),
                xxhash64: format!("h_{round}"),
                byte_len: 100 + round as u64,
                mtime_ns: round as i64,
                indexed_at: "2026-01-01T00:00:00Z".to_string(),
            };
            let delta = FileDelta::from_graph(&local_g, &file_rel, Some(&hash));
            s_writer
                .apply_file_delta(&delta)
                .expect("Concurrent WAL writer delta commit must succeed");
        }
    }));

    for h in handles {
        h.join().expect("Worker thread must not panic");
    }

    assert_eq!(store.run_integrity_check().unwrap(), "ok");
    store.run_fts_integrity_check().unwrap();
    // Ensure path helper wasn't unused
    assert!(Path::new(store.db_path().unwrap()).exists());
}

use super::*;

#[tokio::test]
async fn test_index_file_evicts_deleted_symbols_and_updates_store_delta() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src").join("service.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        "pub fn legacy_alpha(x: i32) -> i32 { x + 1 }\npub fn keep_beta(y: i32) -> i32 { y * 2 }\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open(dir.path().to_path_buf(), false).unwrap();
    let first = session.index_file(&file).await.unwrap();
    assert_eq!(first.functions, 2);
    assert!(session.graph.resolve_first_symbol("legacy_alpha", None).is_some());
    assert!(session.graph.resolve_first_symbol("keep_beta", None).is_some());

    std::fs::write(
        &file,
        "pub fn keep_beta(y: i32) -> i32 { y * 2 }\npub fn fresh_gamma(z: i32) -> i32 { z + 3 }\n",
    )
    .unwrap();

    let second = session.index_file(&file).await.unwrap();
    assert_eq!(second.functions, 2);
    assert!(
        session.graph.resolve_first_symbol("legacy_alpha", None).is_none(),
        "BUG-02 regression: deleted symbol legacy_alpha must be evicted on re-index"
    );
    assert!(session.graph.resolve_first_symbol("keep_beta", None).is_some());
    assert!(session.graph.resolve_first_symbol("fresh_gamma", None).is_some());

    drop(session);
    let restored = WorkspaceSession::open(dir.path().to_path_buf(), false).unwrap();
    assert!(
        restored.graph.resolve_first_symbol("legacy_alpha", None).is_none(),
        "Evicted symbol must not reappear from persisted SQLite graph"
    );
    assert!(restored.graph.resolve_first_symbol("fresh_gamma", None).is_some());
}

#[test]
fn test_validate_workspace_path_rejects_escape_and_enforces_readonly() {
    let dir = tempfile::tempdir().unwrap();
    let outside = dir.path().parent().unwrap().join("escape_target.rs");
    let session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), true);

    assert!(session.validate_workspace_path(&outside).is_err());
    assert!(session
        .validate_workspace_path(Path::new("../outside_rel.rs"))
        .is_err());
    assert!(session
        .validate_workspace_path(Path::new("src/new_file.rs"))
        .is_ok());
    assert!(session.ensure_writable().is_err());
}

#[test]
fn test_collect_supported_files_respects_canonical_ignore_list() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
    std::fs::create_dir_all(dir.path().join("target/debug")).unwrap();
    std::fs::create_dir_all(dir.path().join("__pycache__")).unwrap();

    std::fs::write(dir.path().join("src/app.ts"), "export function ok() {}").unwrap();
    std::fs::write(
        dir.path().join("node_modules/pkg/index.ts"),
        "export function ignoreMe() {}",
    )
    .unwrap();
    std::fs::write(dir.path().join("target/debug/gen.rs"), "fn ignore_me() {}").unwrap();
    std::fs::write(dir.path().join("__pycache__/mod.py"), "def ignore_me(): pass").unwrap();

    let mut out = Vec::new();
    collect_supported_files(dir.path(), &mut out, 100);
    assert_eq!(out.len(), 1);
    assert!(out[0].ends_with("app.ts"));
}

#[tokio::test]
async fn test_index_file_skips_unchanged_xxhash64() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src").join("cached.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "pub fn stable() -> i32 { 42 }\n").unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    let first = session.index_file(&file).await.unwrap();
    assert!(!first.skipped_unchanged);
    assert_eq!(first.functions, 1);

    let second = session.index_file(&file).await.unwrap();
    assert!(second.skipped_unchanged);
    assert_eq!(second.functions, 0);

    std::fs::write(&file, "pub fn stable() -> i32 { 43 }\n").unwrap();
    let third = session.index_file(&file).await.unwrap();
    assert!(!third.skipped_unchanged);
    assert_eq!(third.functions, 1);

    let node = session.graph.resolve_first_symbol("stable", None).unwrap();
    assert_eq!(node.location.file.to_string_lossy(), "src/cached.rs");
    assert_eq!(node.id.0, "src/cached.rs::Function::stable");
    assert_eq!(session.graph.resolve_disk_path(&node.location.file), file);
}

#[test]
fn test_strip_windows_verbatim_preserves_unc_paths() {
    assert_eq!(
        strip_windows_verbatim(PathBuf::from(r"\\?\C:\Project\CHRONOS-AGENT")),
        PathBuf::from(r"C:\Project\CHRONOS-AGENT")
    );
    assert_eq!(
        strip_windows_verbatim(PathBuf::from(r"\\?\UNC\fileserver\share\repo")),
        PathBuf::from(r"\\fileserver\share\repo")
    );
    assert_eq!(
        strip_windows_verbatim(PathBuf::from(r"\\?\unc\fileserver\share\repo")),
        PathBuf::from(r"\\fileserver\share\repo")
    );
}

#[tokio::test]
async fn test_readonly_evict_file_makes_zero_disk_writes_and_in_memory_sql_snapshot_works() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src").join("ro.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "pub fn ro_fn() -> i32 { 1 }\n").unwrap();

    // 1. `--readonly` without any `.chronos/graph.db` must NOT create `.chronos/`
    //    yet must execute SQL queries via on-demand `:memory:` snapshot.
    let mut ro_no_db = WorkspaceSession::open(dir.path().to_path_buf(), true).unwrap();
    assert!(ro_no_db.store.is_none());
    assert!(!dir.path().join(".chronos").exists());
    ro_no_db.ensure_indexed(None, 50).unwrap();
    let mem_res = ro_no_db
        .query_readonly_sql(&QueryRequest::mcp(
            "SELECT name FROM nodes WHERE kind = 'Function'",
            Some(10),
        ))
        .unwrap();
    assert!(mem_res.in_memory_fallback);
    assert_eq!(mem_res.rows, vec![vec![serde_json::json!("ro_fn")]]);
    assert!(!dir.path().join(".chronos").exists());

    // 2. Persist in writable mode, then verify `--readonly` evict_file makes 0 disk writes.
    {
        let mut rw = WorkspaceSession::open(dir.path().to_path_buf(), false).unwrap();
        rw.index_file(&file).await.unwrap();
        rw.store().unwrap().checkpoint().unwrap();
    }
    let db_path = dir.path().join(".chronos").join("graph.db");
    assert!(db_path.exists());
    let mut ro = WorkspaceSession::open(dir.path().to_path_buf(), true).unwrap();
    assert!(ro.graph.resolve_first_symbol("ro_fn", None).is_some());
    let mtime_before = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    ro.evict_file(&file);
    assert!(ro.graph.resolve_first_symbol("ro_fn", None).is_none());
    let mtime_after = std::fs::metadata(&db_path).unwrap().modified().unwrap();
    assert_eq!(
        mtime_before, mtime_after,
        "evict_file must not write to disk in --readonly"
    );
    drop(ro);

    let reopened = WorkspaceSession::open(dir.path().to_path_buf(), true).unwrap();
    assert!(reopened.graph.resolve_first_symbol("ro_fn", None).is_some());
}

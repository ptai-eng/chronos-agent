use super::*;

#[tokio::test]
async fn test_replace_body_internal_change_writes_and_syncs_graph() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src").join("calc.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        "pub fn multiply(a: i32, b: i32) -> i32 {\n    a * b\n}\n\npub fn caller() -> i32 {\n    multiply(2, 3)\n}\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let outcome = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "multiply".to_string(),
            file: file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn multiply(a: i32, b: i32) -> i32 {\n    (a * b) + 0\n}".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome.status, "applied");
    assert!(!outcome.is_error);
    assert!(!outcome.signature_changed);
    let disk = std::fs::read_to_string(&file).unwrap();
    assert!(disk.contains("(a * b) + 0"));
    assert!(session.graph.resolve_first_symbol("multiply", None).is_some());
}

#[tokio::test]
async fn test_replace_body_deduplicates_rust_attributes_and_python_decorators() {
    let dir = tempfile::tempdir().unwrap();
    let rs_file = dir.path().join("svc.rs");
    let py_file = dir.path().join("svc.py");

    std::fs::write(
        &rs_file,
        "#[inline]\n/// Old Rust doc\npub fn ping(x: i32) -> i32 {\n    x\n}\n",
    )
    .unwrap();
    std::fs::write(
        &py_file,
        "class Worker:\n    @staticmethod\n    def compute(x):\n        return x + 1\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    // Rust replacement WITH attributes updates existing attribute/doc without duplication
    let rs_res = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "ping".to_string(),
            file: rs_file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "#[inline]\n/// New Rust doc\npub fn ping(x: i32) -> i32 {\n    x + 1\n}".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(rs_res.status, "applied");
    let rs_disk = std::fs::read_to_string(&rs_file).unwrap();
    assert_eq!(rs_disk.matches("#[inline]").count(), 1);
    assert!(rs_disk.contains("New Rust doc"));
    assert!(!rs_disk.contains("Old Rust doc"));

    // Python replacement WITHOUT decorator preserves existing @staticmethod and preserves 4-space class indent
    let py_res = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "Worker/compute".to_string(),
            file: py_file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "def compute(x):\n    return x * 10".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(py_res.status, "applied");
    let py_disk = std::fs::read_to_string(&py_file).unwrap();
    assert_eq!(py_disk.matches("@staticmethod").count(), 1);
    assert!(py_disk.contains("    def compute(x):\n        return x * 10"));
}

#[tokio::test]
async fn test_replace_body_rejects_syntax_error_without_touching_disk() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("broken.rs");
    let orig = "pub fn safe(x: i32) -> i32 {\n    x + 1\n}\n";
    std::fs::write(&file, orig).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    let outcome = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "safe".to_string(),
            file: file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn safe(x: i32) -> i32 {\n    let broken = ;\n".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome.status, "syntax_error");
    assert!(outcome.is_error);
    assert!(outcome.syntax_error.is_some());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), orig);
}

#[tokio::test]
async fn test_replace_body_blocks_breaking_signature_when_callers_exist_until_forced() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("api.rs");
    let orig = "pub fn charge(amount: i32) -> i32 {\n    amount * 2\n}\n\npub fn checkout() -> i32 {\n    charge(50)\n}\n";
    std::fs::write(&file, orig).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let blocked = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "charge".to_string(),
            file: file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn charge(amount: i32, currency: &str) -> i32 {\n    let _ = currency;\n    amount * 2\n}".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(blocked.status, "blocked_requires_force");
    assert!(blocked.is_error);
    assert!(blocked.signature_changed);
    assert_eq!(blocked.fan_in, 1);
    assert!(blocked.affected_callers.contains(&"checkout".to_string()));
    assert!(!blocked.unified_diff.is_empty());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), orig);

    let forced = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "charge".to_string(),
            file: file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn charge(amount: i32, currency: &str) -> i32 {\n    let _ = currency;\n    amount * 2\n}".to_string(),
            dry_run: false,
            force: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(forced.status, "applied");
    assert!(!forced.is_error);
    assert!(std::fs::read_to_string(&file).unwrap().contains("currency: &str"));
}

#[tokio::test]
async fn test_insert_after_and_insert_before_preserve_indentation() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("service.py");
    std::fs::write(
        &file,
        "class Service:\n    def target(self):\n        return 1\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let after_res = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "Service/target".to_string(),
            file: file.clone(),
            operation: EditOperation::InsertAfter,
            new_code: "def helper_after(self):\n    return 2".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(after_res.status, "applied");

    let before_res = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "Service/target".to_string(),
            file: file.clone(),
            operation: EditOperation::InsertBefore,
            new_code: "def helper_before(self):\n    return 0".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(before_res.status, "applied");

    let disk = std::fs::read_to_string(&file).unwrap();
    assert!(disk.contains("    def helper_before(self):\n        return 0\n    def target(self):"));
    assert!(disk.contains("    def target(self):\n        return 1\n\n    def helper_after(self):\n        return 2"));
}

#[tokio::test]
async fn test_unindexed_file_does_not_inherit_callers_from_other_file() {
    let dir = tempfile::tempdir().unwrap();
    let indexed = dir.path().join("src").join("existing.rs");
    let unindexed = dir.path().join("src").join("fresh_new.rs");
    std::fs::create_dir_all(indexed.parent().unwrap()).unwrap();
    std::fs::write(
        &indexed,
        "pub fn process(x: i32) -> i32 {\n    x\n}\n\npub fn caller() -> i32 {\n    process(1)\n}\n",
    )
    .unwrap();
    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    std::fs::write(&unindexed, "pub fn process(x: i32) -> i32 {\n    x + 1\n}\n").unwrap();
    let outcome = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "process".to_string(),
            file: unindexed,
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn process(x: i32, y: i32) -> i32 {\n    x + y\n}".to_string(),
            dry_run: true,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(outcome.file, "src/fresh_new.rs");
    assert_eq!(outcome.fan_in, 0);
    assert!(outcome.affected_callers.is_empty());
}

#[tokio::test]
async fn test_stage25_policy_gate_blocks_new_violation_before_write_and_allows_force() {
    let dir = tempfile::tempdir().unwrap();
    let ui_file = dir.path().join("src").join("ui").join("page.rs");
    let db_file = dir.path().join("src").join("db").join("repo.rs");
    std::fs::create_dir_all(ui_file.parent().unwrap()).unwrap();
    std::fs::create_dir_all(db_file.parent().unwrap()).unwrap();

    let orig_ui = "pub fn render() -> i32 {\n    1\n}\n";
    std::fs::write(&ui_file, orig_ui).unwrap();
    std::fs::write(&db_file, "pub fn query() -> i32 {\n    42\n}\n").unwrap();
    std::fs::write(
        dir.path().join("chronos.toml"),
        "schema_version = 1\n[layers.ui]\npaths = [\"src/ui/**\"]\nallow_deps = []\nseverity = \"error\"\n[layers.db]\npaths = [\"src/db/**\"]\nallow_deps = []\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    // Dry-run surfaces Stage 2.5 policy violations without touching disk.
    let dry = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "render".to_string(),
            file: ui_file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn render() -> i32 {\n    query()\n}".to_string(),
            dry_run: true,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(dry.status, "dry_run");
    assert!(!dry.is_error);
    assert!(dry.policy_violations.iter().any(|v| v.sarif_rule_id == "CHRONOS007"));
    assert_eq!(std::fs::read_to_string(&ui_file).unwrap(), orig_ui);

    // Non-forced write blocks and leaves disk untouched.
    let blocked = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "render".to_string(),
            file: ui_file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn render() -> i32 {\n    query()\n}".to_string(),
            dry_run: false,
            force: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(blocked.status, "blocked_requires_force");
    assert!(blocked.is_error);
    assert!(blocked.policy_violations.iter().any(|v| v.sarif_rule_id == "CHRONOS007"));
    assert_eq!(std::fs::read_to_string(&ui_file).unwrap(), orig_ui);

    // Forced write overrides bypassable policy block.
    let forced = execute_edit_symbol(
        &mut session,
        EditSymbolRequest {
            symbol: "render".to_string(),
            file: ui_file.clone(),
            operation: EditOperation::ReplaceBody,
            new_code: "pub fn render() -> i32 {\n    query()\n}".to_string(),
            dry_run: false,
            force: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(forced.status, "applied");
    assert!(!forced.is_error);
    assert!(std::fs::read_to_string(&ui_file).unwrap().contains("query()"));
}

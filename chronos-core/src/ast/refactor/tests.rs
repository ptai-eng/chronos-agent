use super::{execute_refactor_symbol, RefactorAction, RefactorSymbolRequest};
use crate::session::WorkspaceSession;

#[tokio::test]
async fn test_rename_updates_declaration_and_verified_callers_across_files_ignoring_comments_and_strings(
) {
    let dir = tempfile::tempdir().unwrap();
    let math_file = dir.path().join("src").join("math.rs");
    let app_file = dir.path().join("src").join("app.rs");
    std::fs::create_dir_all(math_file.parent().unwrap()).unwrap();

    std::fs::write(
        &math_file,
        "// compute_tax calculates VAT\npub fn compute_tax(v: i32) -> i32 {\n    let label = \"compute_tax\";\n    let _ = label;\n    v * 2\n}\n",
    )
    .unwrap();
    std::fs::write(
        &app_file,
        "use crate::math::compute_tax;\n// note about compute_tax\npub fn run() -> i32 {\n    let tag = \"compute_tax\";\n    let _ = tag;\n    compute_tax(10)\n}\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let outcome = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "compute_tax".to_string(),
            action: RefactorAction::Rename,
            new_name: Some("calculate_vat".to_string()),
            file: Some(math_file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome.status, "applied", "Unexpected blockers: {:?}", outcome.blockers);
    assert!(!outcome.is_error);
    assert_eq!(outcome.files_modified.len(), 2);

    let math_after = std::fs::read_to_string(&math_file).unwrap();
    let app_after = std::fs::read_to_string(&app_file).unwrap();
    assert!(math_after.contains("pub fn calculate_vat(v: i32)"));
    assert!(math_after.contains("// compute_tax calculates VAT"), "Comments must remain untouched");
    assert!(math_after.contains("\"compute_tax\""), "Strings must remain untouched");

    assert!(app_after.contains("use crate::math::calculate_vat;"));
    assert!(app_after.contains("calculate_vat(10)"));
    assert!(app_after.contains("// note about compute_tax"), "Comments must remain untouched");
    assert!(app_after.contains("\"compute_tax\""), "Strings must remain untouched");
}

#[tokio::test]
async fn test_rename_blocks_on_homonym_or_ambiguous_member_access_without_force() {
    let dir = tempfile::tempdir().unwrap();
    let a_file = dir.path().join("src").join("alpha.rs");
    let b_file = dir.path().join("src").join("beta.rs");
    std::fs::create_dir_all(a_file.parent().unwrap()).unwrap();

    std::fs::write(
        &a_file,
        "pub fn process_item(x: i32) -> i32 {\n    x + 1\n}\n",
    )
    .unwrap();
    // Second file has BOTH a homonym definition AND an unverified member access `svc.process_item()`
    let b_orig = "pub fn call_member(svc: &Other) -> i32 {\n    svc.process_item()\n}\npub fn caller() -> i32 {\n    process_item(5)\n}\n";
    std::fs::write(&b_file, b_orig).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let blocked = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "process_item".to_string(),
            action: RefactorAction::Rename,
            new_name: Some("transform_item".to_string()),
            file: Some(a_file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(blocked.status, "blocked_ambiguous_rename");
    assert!(blocked.is_error);
    assert!(!blocked.candidate_sites.is_empty());
    assert_eq!(std::fs::read_to_string(&b_file).unwrap(), b_orig);

    let forced = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "process_item".to_string(),
            action: RefactorAction::Rename,
            new_name: Some("transform_item".to_string()),
            file: Some(a_file.clone()),
            dry_run: false,
            force: true,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(forced.status, "applied");
    assert!(std::fs::read_to_string(&a_file).unwrap().contains("pub fn transform_item("));
    // Unverified member access `svc.process_item()` must remain untouched even with force
    assert!(std::fs::read_to_string(&b_file).unwrap().contains("svc.process_item()"));
}

#[tokio::test]
async fn test_rename_rolls_back_all_files_if_second_file_fails_syntax_check() {
    let dir = tempfile::tempdir().unwrap();
    let file1 = dir.path().join("src").join("one.rs");
    let file2 = dir.path().join("src").join("two.rs");
    std::fs::create_dir_all(file1.parent().unwrap()).unwrap();

    let orig1 = "pub fn shared_op() -> i32 {\n    1\n}\n";
    // Pre-existing broken syntax elsewhere in `two.rs` ensures multi-file Stage 1 syntax gate aborts ALL files
    let orig2 = "pub fn consumer() -> i32 {\n    shared_op()\n}\npub fn broken( {\n";
    std::fs::write(&file1, orig1).unwrap();
    std::fs::write(&file2, orig2).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let aborted = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "shared_op".to_string(),
            action: RefactorAction::Rename,
            new_name: Some("renamed_op".to_string()),
            file: Some(file1.clone()),
            dry_run: false,
            force: true,
            use_lsp: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(aborted.status, "syntax_error");
    assert!(aborted.is_error);
    // File 1 must remain completely untouched when File 2 fails validation
    assert_eq!(std::fs::read_to_string(&file1).unwrap(), orig1);
    assert_eq!(std::fs::read_to_string(&file2).unwrap(), orig2);
}

#[tokio::test]
async fn test_safe_delete_blocks_when_callers_or_tests_or_entrypoint_exist() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src").join("mod.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    let src = "fn callee() -> i32 {\n    7\n}\n\nfn main() {\n    let _ = callee();\n}\n";
    std::fs::write(&file, src).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    // 1. Delete callee blocked by active caller (`main`)
    let block_caller = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "callee".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(block_caller.status, "blocked_active_dependents");
    assert!(block_caller.is_error);

    // 2. Delete `main` blocked by entrypoint guard
    let block_main = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "main".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(block_main.status, "blocked_active_dependents");
    assert!(block_main.is_error);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), src);
}

#[tokio::test]
async fn test_safe_delete_removes_symbol_and_leading_attributes_when_unreferenced() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src").join("cleanup.rs");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    std::fs::write(
        &file,
        "pub fn keep_me() -> i32 {\n    1\n}\n\n#[inline]\n/// Legacy helper\nfn dead_helper() -> i32 {\n    99\n}\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let outcome = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "dead_helper".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome.status, "applied", "Blockers: {:?}", outcome.blockers);
    assert!(!outcome.is_error);
    let after = std::fs::read_to_string(&file).unwrap();
    assert!(!after.contains("dead_helper"));
    assert!(!after.contains("Legacy helper"));
    assert!(!after.contains("#[inline]"));
    assert!(after.contains("pub fn keep_me()"));
    assert!(session.graph.resolve_first_symbol("dead_helper", None).is_none());
}

#[tokio::test]
async fn test_rename_preserves_module_path_when_symbol_matches_module_name() {
    let dir = tempfile::tempdir().unwrap();
    let math_file = dir.path().join("src").join("math.rs");
    let app_file = dir.path().join("src").join("app.rs");
    std::fs::create_dir_all(math_file.parent().unwrap()).unwrap();

    // Symbol name `math` is identical to its defining file/module stem `math.rs`
    std::fs::write(&math_file, "pub fn math(x: i32) -> i32 {\n    x + 1\n}\n").unwrap();
    std::fs::write(
        &app_file,
        "use crate::math::math;\npub fn run() -> i32 {\n    math(5)\n}\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let outcome = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "math".to_string(),
            action: RefactorAction::Rename,
            new_name: Some("compute_math".to_string()),
            file: Some(math_file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();

    assert_eq!(outcome.status, "applied", "Blockers: {:?}", outcome.blockers);
    let app_after = std::fs::read_to_string(&app_file).unwrap();
    assert!(
        app_after.contains("use crate::math::compute_math;"),
        "Module path 'crate::math' must stay intact, got: {app_after}"
    );
    assert!(app_after.contains("compute_math(5)"));
}

#[tokio::test]
async fn test_safe_delete_guards_typescript_implements_and_allows_private_helper() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("src").join("gateway.ts");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();

    let src = concat!(
        "interface PaymentGateway { charge(cents: number): boolean; }\n",
        "class StripePay implements PaymentGateway {\n",
        "  charge(cents: number): boolean { return cents > 0; }\n",
        "  private debugTrace(): number { return 1; }\n",
        "}\n"
    );
    std::fs::write(&file, src).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let blocked = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "StripePay.charge".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(blocked.status, "blocked_active_dependents");
    assert!(
        blocked.blockers.iter().any(|b| b.contains("PaymentGateway")),
        "Expected PaymentGateway blocker, got: {:?}",
        blocked.blockers
    );

    let allowed_private = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "StripePay.debugTrace".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        allowed_private.status, "applied",
        "Private helper should delete safely, blockers: {:?}",
        allowed_private.blockers
    );
    let after = std::fs::read_to_string(&file).unwrap();
    assert!(!after.contains("debugTrace"));
    assert!(after.contains("charge(cents: number)"));
}

#[tokio::test]
async fn test_safe_delete_guards_java_override_and_implements() {
    let dir = tempfile::tempdir().unwrap();
    let iface_file = dir.path().join("Job.java");
    let file = dir.path().join("Worker.java");

    std::fs::write(&iface_file, "interface Job { void run(); }\n").unwrap();
    let src = concat!(
        "class Worker implements Job {\n",
        "  @Override\n",
        "  public void run() {}\n",
        "  private void unusedLocalHelper() {}\n",
        "}\n"
    );
    std::fs::write(&file, src).unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let blocked = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "Worker.run".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(blocked.status, "blocked_active_dependents");
    assert!(
        blocked.blockers.iter().any(|b| b.contains("@Override")),
        "Expected @Override blocker, got: {:?}",
        blocked.blockers
    );

    let allowed = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "Worker.unusedLocalHelper".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(allowed.status, "applied", "Blockers: {:?}", allowed.blockers);
}

#[tokio::test]
async fn test_safe_delete_guards_go_interface_cross_file_and_allows_unmatched() {
    let dir = tempfile::tempdir().unwrap();
    let iface_file = dir.path().join("iface.go");
    let store_file = dir.path().join("store.go");

    std::fs::write(
        &iface_file,
        "package store\n\ntype Saver interface {\n\tSave(key string, val int) error\n}\n",
    )
    .unwrap();
    std::fs::write(
        &store_file,
        "package store\n\ntype MemStore struct{}\n\nfunc (m *MemStore) Save(key, val string) error {\n\treturn nil\n}\n\nfunc (m *MemStore) unusedDebug() int {\n\treturn 42\n}\n",
    )
    .unwrap();

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 100).unwrap();

    let blocked = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "Save".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(store_file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(blocked.status, "blocked_active_dependents");
    assert!(
        blocked.blockers.iter().any(|b| b.contains("Saver.Save")),
        "Expected Saver.Save interface blocker, got: {:?}",
        blocked.blockers
    );

    let allowed = execute_refactor_symbol(
        &mut session,
        RefactorSymbolRequest {
            symbol: "unusedDebug".to_string(),
            action: RefactorAction::SafeDelete,
            new_name: None,
            file: Some(store_file.clone()),
            dry_run: false,
            force: false,
            use_lsp: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(allowed.status, "applied", "Blockers: {:?}", allowed.blockers);
    let after = std::fs::read_to_string(&store_file).unwrap();
    assert!(!after.contains("unusedDebug"));
    assert!(after.contains("func (m *MemStore) Save"));
}

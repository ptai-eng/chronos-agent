use super::*;
use crate::ast::edit::FreshParsedFile;
use crate::graph::query::GraphQueryEngine;
use crate::quality_gate::QualityGateMode;
use crate::session::WorkspaceSession;
use std::path::Path;

const UTF8_BOM: &[u8] = &[0xEF, 0xBB, 0xBF];

struct FailAtHook {
    stage: &'static str,
    persist_idx: Option<usize>,
    calls: Vec<String>,
}

impl FailAtHook {
    fn at(stage: &'static str, persist_idx: Option<usize>) -> Self {
        Self {
            stage,
            persist_idx,
            calls: Vec::new(),
        }
    }
}

impl PlanCommitHook for FailAtHook {
    fn after_temp_stage(&mut self, _staged_files: &[PathBuf]) -> Result<()> {
        self.calls.push("after_temp_stage".to_string());
        if self.stage == "after_temp_stage" {
            anyhow::bail!("injected after_temp_stage fault");
        }
        Ok(())
    }

    fn before_file_persist(&mut self, index: usize, _path: &Path) -> Result<()> {
        self.calls.push(format!("before_file_persist:{index}"));
        if self.stage == "before_file_persist" && self.persist_idx == Some(index) {
            anyhow::bail!("injected before_file_persist fault at {index}");
        }
        Ok(())
    }

    fn after_file_persist(&mut self, index: usize, _path: &Path) -> Result<()> {
        self.calls.push(format!("after_file_persist:{index}"));
        if self.stage == "after_file_persist" && self.persist_idx == Some(index) {
            anyhow::bail!("injected after_file_persist fault at {index}");
        }
        Ok(())
    }

    fn before_sqlite_commit(&mut self, _file_rels: &[String]) -> Result<()> {
        self.calls.push("before_sqlite_commit".to_string());
        if self.stage == "before_sqlite_commit" {
            anyhow::bail!("injected before_sqlite_commit fault");
        }
        Ok(())
    }

    fn after_sqlite_commit(&mut self, _file_rels: &[String]) -> Result<()> {
        self.calls.push("after_sqlite_commit".to_string());
        if self.stage == "after_sqlite_commit" {
            anyhow::bail!("injected after_sqlite_commit fault");
        }
        Ok(())
    }
}

#[test]
fn hash_helpers_normalize_crlf_and_bom_and_verify_formats() {
    let dir = tempfile::tempdir().unwrap();
    let lf_path = dir.path().join("lf.rs");
    let crlf_path = dir.path().join("crlf.rs");

    let lf_src = "/// Doc\n#[inline]\npub fn compute(x: i32) -> i32 {\n    x + 1\n}\n";
    let mut crlf_raw = UTF8_BOM.to_vec();
    crlf_raw.extend_from_slice(lf_src.replace('\n', "\r\n").as_bytes());
    std::fs::write(&lf_path, lf_src).unwrap();
    std::fs::write(&crlf_path, &crlf_raw).unwrap();

    let fresh_lf = FreshParsedFile::from_disk(&lf_path).unwrap();
    let fresh_crlf = FreshParsedFile::from_disk(&crlf_path).unwrap();
    let sym_lf = fresh_lf.resolve_symbol("compute").unwrap();
    let sym_crlf = fresh_crlf.resolve_symbol("compute").unwrap();

    let h_lf = compute_symbol_hash_for_fresh(&fresh_lf, sym_lf);
    let h_crlf = compute_symbol_hash_for_fresh(&fresh_crlf, sym_crlf);
    assert_eq!(h_lf, h_crlf);
    assert!(h_lf.starts_with(SYMBOL_HASH_PREFIX));
    assert_eq!(h_lf.len(), SYMBOL_HASH_PREFIX.len() + 16);

    let file_hash = compute_canonical_file_hash(&normalize_lf_no_bom(&fresh_crlf.source));
    assert_eq!(file_hash, compute_canonical_file_hash(&fresh_lf.source));
    assert!(file_hash.starts_with(FILE_HASH_PREFIX));

    let bare_hex = h_lf.strip_prefix(SYMBOL_HASH_PREFIX).unwrap();
    assert!(verify_optimistic_hash(&h_lf, Some(&h_lf), &file_hash).is_ok());
    assert!(verify_optimistic_hash(&h_lf.to_ascii_uppercase(), Some(&h_lf), &file_hash).is_ok());
    assert!(verify_optimistic_hash(bare_hex, Some(&h_lf), &file_hash).is_ok());
    assert!(verify_optimistic_hash(&file_hash, None, &file_hash).is_ok());

    assert!(verify_optimistic_hash("sym:xxh64:0000000000000000", Some(&h_lf), &file_hash).is_err());
    assert!(verify_optimistic_hash("file:xxh64:0000000000000000", Some(&h_lf), &file_hash).is_err());
    assert!(verify_optimistic_hash("bad-format", Some(&h_lf), &file_hash).is_err());
    assert!(verify_optimistic_hash(bare_hex, None, &file_hash).is_err());
    assert_ne!(
        compute_raw_disk_xxh64(lf_src.as_bytes()),
        compute_raw_disk_xxh64(&crlf_raw)
    );
}

#[test]
fn staging_enforces_caps_and_collects_all_stale_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("a.rs");
    let f2 = dir.path().join("b.rs");
    std::fs::write(&f1, "pub fn alpha() -> i32 { 1 }\n").unwrap();
    std::fs::write(&f2, "pub fn beta() -> i32 { 2 }\n").unwrap();
    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 50).unwrap();

    // Empty plan rejected
    let empty_res = session.apply_plan(&PatchPlanRequest::new(vec![])).unwrap();
    assert_eq!(empty_res.status, ApplyPlanStatus::Rejected);

    // MAX_PLAN_OPS cap
    let too_many_ops: Vec<PatchOperation> = (0..=MAX_PLAN_OPS)
        .map(|i| PatchOperation {
            file: PathBuf::from(format!("new_{i}.rs")),
            operation: PlanOperationKind::CreateFile,
            symbol: None,
            new_code: Some(String::new()),
            verify_hash: None,
        })
        .collect();
    let cap_res = session.apply_plan(&PatchPlanRequest::new(too_many_ops)).unwrap();
    assert_eq!(cap_res.status, ApplyPlanStatus::Rejected);
    assert!(cap_res.rejection_reasons.iter().any(|r| r.contains("MAX_PLAN_OPS")));
    assert!(cap_res.rejection_reasons.iter().any(|r| r.contains("MAX_PLAN_FILES")));

    // MAX_OP_BYTES cap
    let huge_op = PatchOperation {
        file: PathBuf::from("huge.rs"),
        operation: PlanOperationKind::CreateFile,
        symbol: None,
        new_code: Some("x".repeat(MAX_OP_BYTES + 1)),
        verify_hash: None,
    };
    let huge_res = session.apply_plan(&PatchPlanRequest::new(vec![huge_op])).unwrap();
    assert_eq!(huge_res.status, ApplyPlanStatus::Rejected);
    assert!(huge_res.rejection_reasons.iter().any(|r| r.contains("MAX_OP_BYTES")));

    // MAX_TOTAL_BYTES cap
    let chunk = "x".repeat(MAX_OP_BYTES);
    let total_ops: Vec<PatchOperation> = (0..5)
        .map(|i| PatchOperation {
            file: PathBuf::from(format!("c_{i}.rs")),
            operation: PlanOperationKind::CreateFile,
            symbol: None,
            new_code: Some(chunk.clone()),
            verify_hash: None,
        })
        .collect();
    let total_res = session.apply_plan(&PatchPlanRequest::new(total_ops)).unwrap();
    assert_eq!(total_res.status, ApplyPlanStatus::Rejected);
    assert!(total_res.rejection_reasons.iter().any(|r| r.contains("MAX_TOTAL_BYTES")));

    // Collects ALL stale mismatches across both files without short-circuiting.
    let stale_req = PatchPlanRequest::new(vec![
        PatchOperation {
            file: f1,
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("alpha".to_string()),
            new_code: Some("pub fn alpha() -> i32 { 10 }".to_string()),
            verify_hash: Some("sym:xxh64:1111111111111111".to_string()),
        },
        PatchOperation {
            file: f2,
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("beta".to_string()),
            new_code: Some("pub fn beta() -> i32 { 20 }".to_string()),
            verify_hash: Some("file:xxh64:2222222222222222".to_string()),
        },
    ]);
    let stale_res = session.apply_plan(&stale_req).unwrap();
    assert_eq!(stale_res.status, ApplyPlanStatus::Rejected);
    assert_eq!(stale_res.hash_mismatches.len(), 2);
}

#[test]
fn conflict_matrix_and_local_delete_blank_line_trim() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("ops.rs");
    let orig = "pub fn keep_top() {}\n\n\n\npub fn a() -> i32 { 1 }\n\npub fn target() -> i32 { 2 }\n\npub fn c() -> i32 { 3 }\n";
    std::fs::write(&file, orig).unwrap();
    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 50).unwrap();

    // DeleteSymbol + ReplaceBody on same symbol -> rejected
    let conflict_del = session
        .apply_plan(&PatchPlanRequest::new(vec![
            PatchOperation {
                file: file.clone(),
                operation: PlanOperationKind::DeleteSymbol,
                symbol: Some("target".to_string()),
                new_code: None,
                verify_hash: None,
            },
            PatchOperation {
                file: file.clone(),
                operation: PlanOperationKind::ReplaceBody,
                symbol: Some("target".to_string()),
                new_code: Some("pub fn target() -> i32 { 9 }".to_string()),
                verify_hash: None,
            },
        ]))
        .unwrap();
    assert_eq!(conflict_del.status, ApplyPlanStatus::Rejected);

    // ReplaceBody + ReplaceBody on same symbol -> rejected
    let conflict_rep = session
        .apply_plan(&PatchPlanRequest::new(vec![
            PatchOperation {
                file: file.clone(),
                operation: PlanOperationKind::ReplaceBody,
                symbol: Some("a".to_string()),
                new_code: Some("pub fn a() -> i32 { 10 }".to_string()),
                verify_hash: None,
            },
            PatchOperation {
                file: file.clone(),
                operation: PlanOperationKind::ReplaceBody,
                symbol: Some("a".to_string()),
                new_code: Some("pub fn a() -> i32 { 20 }".to_string()),
                verify_hash: None,
            },
        ]))
        .unwrap();
    assert_eq!(conflict_rep.status, ApplyPlanStatus::Rejected);

    // ReplaceBody + InsertBefore + InsertAfter on `a` + DeleteSymbol on `target` -> allowed!
    let ok_plan = PatchPlanRequest::new(vec![
        PatchOperation {
            file: file.clone(),
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("a".to_string()),
            new_code: Some("pub fn a() -> i32 { 42 }".to_string()),
            verify_hash: None,
        },
        PatchOperation {
            file: file.clone(),
            operation: PlanOperationKind::InsertBefore,
            symbol: Some("a".to_string()),
            new_code: Some("pub fn before_a() -> i32 { 0 }".to_string()),
            verify_hash: None,
        },
        PatchOperation {
            file: file.clone(),
            operation: PlanOperationKind::InsertAfter,
            symbol: Some("a".to_string()),
            new_code: Some("pub fn after_a() -> i32 { 99 }".to_string()),
            verify_hash: None,
        },
        PatchOperation {
            file: file.clone(),
            operation: PlanOperationKind::DeleteSymbol,
            symbol: Some("target".to_string()),
            new_code: None,
            verify_hash: None,
        },
    ]);
    let res = session.apply_plan(&ok_plan).unwrap();
    assert_eq!(res.status, ApplyPlanStatus::Applied, "summary={}", res.summary);
    let updated = std::fs::read_to_string(&file).unwrap();
    assert!(updated.contains("keep_top() {}\n\n\n\n"), "distant 3 blank lines preserved:\n{updated}");
    assert!(updated.contains("before_a() -> i32 { 0 }\npub fn a() -> i32 { 42 }\n\npub fn after_a() -> i32 { 99 }\n\npub fn c() -> i32 { 3 }"), "unexpected output:\n{updated}");
    assert!(!updated.contains("fn target"));
    assert_eq!(res.unified_diffs.len(), 1);
    assert!(res.unified_diffs[0].unified_diff.contains("@@ "));
}

#[test]
fn create_file_allows_empty_and_rejects_existing_or_mixed_ops() {
    let dir = tempfile::tempdir().unwrap();
    let existing = dir.path().join("exist.rs");
    std::fs::write(&existing, "pub fn e() {}\n").unwrap();
    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);

    // Existing file rejected
    let exist_res = session
        .apply_plan(&PatchPlanRequest::new(vec![PatchOperation {
            file: existing.clone(),
            operation: PlanOperationKind::CreateFile,
            symbol: None,
            new_code: Some(String::new()),
            verify_hash: None,
        }]))
        .unwrap();
    assert_eq!(exist_res.status, ApplyPlanStatus::Rejected);

    // Mixed CreateFile + symbol op on same path rejected
    let new_file = dir.path().join("brand_new.rs");
    let mixed_res = session
        .apply_plan(&PatchPlanRequest::new(vec![
            PatchOperation {
                file: new_file.clone(),
                operation: PlanOperationKind::CreateFile,
                symbol: None,
                new_code: Some("pub fn n() {}\n".to_string()),
                verify_hash: None,
            },
            PatchOperation {
                file: new_file,
                operation: PlanOperationKind::InsertAfter,
                symbol: Some("n".to_string()),
                new_code: Some("pub fn m() {}\n".to_string()),
                verify_hash: None,
            },
        ]))
        .unwrap();
    assert_eq!(mixed_res.status, ApplyPlanStatus::Rejected);

    // Empty CreateFile in new subdir succeeds
    let empty_target = dir.path().join("sub").join("empty.rs");
    let empty_res = session
        .apply_plan(&PatchPlanRequest::new(vec![PatchOperation {
            file: empty_target.clone(),
            operation: PlanOperationKind::CreateFile,
            symbol: None,
            new_code: Some(String::new()),
            verify_hash: None,
        }]))
        .unwrap();
    assert_eq!(empty_res.status, ApplyPlanStatus::Applied);
    assert_eq!(std::fs::read(&empty_target).unwrap(), b"");
}

#[test]
fn syntax_gate_is_unbypassable_and_after_temp_stage_cleans_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("bad.rs");
    let orig = "pub fn ok() -> i32 { 1 }\n";
    std::fs::write(&f, orig).unwrap();
    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 50).unwrap();

    // Unbypassable even with force=true and Advisory mode
    let mut req = PatchPlanRequest::new(vec![PatchOperation {
        file: f.clone(),
        operation: PlanOperationKind::ReplaceBody,
        symbol: Some("ok".to_string()),
        new_code: Some("pub fn ok() -> i32 { let = ; }".to_string()),
        verify_hash: None,
    }]);
    req.force = true;
    req.quality_gate = QualityGateMode::Advisory;
    let res = session.apply_plan(&req).unwrap();
    assert_eq!(res.status, ApplyPlanStatus::Rejected);
    assert!(res.quality_report.is_syntax_blocked);
    assert_eq!(std::fs::read_to_string(&f).unwrap(), orig);

    // Dry-run returns Preview while still surfacing syntax_blocked
    req.dry_run = true;
    let preview = session.apply_plan(&req).unwrap();
    assert_eq!(preview.status, ApplyPlanStatus::Preview);
    assert!(preview.quality_report.is_syntax_blocked);

    // after_temp_stage fault cleans up nested dir created for CreateFile
    let nested = dir.path().join("new_dir").join("inner").join("file.rs");
    let create_req = PatchPlanRequest::new(vec![PatchOperation {
        file: nested.clone(),
        operation: PlanOperationKind::CreateFile,
        symbol: None,
        new_code: Some("pub fn created() -> i32 { 7 }\n".to_string()),
        verify_hash: None,
    }]);
    let mut hook = FailAtHook::at("after_temp_stage", None);
    let rolled = session
        .apply_plan_with_hook(&create_req, Some(&mut hook))
        .unwrap();
    assert_eq!(rolled.status, ApplyPlanStatus::RolledBack);
    let rb = rolled.rollback.unwrap();
    assert!(rb.triggered && rb.workspace_clean && rb.graph_restored && rb.sqlite_consistent);
    assert_eq!(rb.failure_stage.as_deref(), Some("after_temp_stage"));
    assert!(!nested.exists());
    assert!(!dir.path().join("new_dir").exists());
    assert!(hook.calls.contains(&"after_temp_stage".to_string()));
}

#[test]
fn snippet_symbol_hash_matches_apply_plan_verification() {
    let dir = tempfile::tempdir().unwrap();
    let f = dir.path().join("mod.rs");
    let src = "/// Doc\npub fn greet() -> &'static str {\n    \"hi\"\n}\n";
    std::fs::write(&f, src).unwrap();
    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), false);
    session.ensure_indexed(None, 50).unwrap();

    let snippet = GraphQueryEngine::new(&session.graph)
        .get_code_snippet("greet", Some("mod.rs"))
        .expect("greet snippet");
    let sym_hash = snippet.symbol_hash.expect("symbol_hash populated");

    let res = session
        .apply_plan(&PatchPlanRequest::new(vec![PatchOperation {
            file: f.clone(),
            operation: PlanOperationKind::ReplaceBody,
            symbol: Some("greet".to_string()),
            new_code: Some("pub fn greet() -> &'static str {\n    \"hello\"\n}".to_string()),
            verify_hash: Some(sym_hash),
        }]))
        .unwrap();
    assert_eq!(res.status, ApplyPlanStatus::Applied);
    assert!(std::fs::read_to_string(&f).unwrap().contains("\"hello\""));
}

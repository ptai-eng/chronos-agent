//! # Patch Plan Phase 2 Commit & Complete Rollback Orchestrator
//!
//! Executes atomic multi-file commit with `WatcherSuppressionGuard`, TOCTOU raw `xxHash64`
//! re-verification, temp-file pre-staging, exact `persisted` tracking across 5 deterministic
//! `PlanCommitHook` stages, `replace_files_preserving_inbound`, single-WAL-transaction SQLite
//! delta sync, and full disk + petgraph + SQLite rollback on any error.

use super::hash::compute_raw_disk_xxh64;
use super::staging::{stage_patch_plan, StagedPlanFile};
use super::{
    ApplyPlanOutcome, ApplyPlanStatus, PatchPlanRequest, PlanCommitHook, RollbackReport,
};
use crate::ast::atomic_writer::{
    create_missing_dirs_tracked, is_symlink_or_reparse_point, persist_with_retry,
    remove_created_dirs_reverse, remove_file_with_retry, stage_temp_file,
};
use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::ts_parser::ParsedModule;
use crate::contract::broker::{ContractEngine, ContractEvent};
use crate::graph::resolver::GraphFileBackup;
use crate::graph::schema::ChronosGraph;
use crate::graph::store::{
    build_file_hash_record, compute_bytes_xxhash64, FileDelta, FileHashRecord,
};
use crate::quality_gate::QualityGateReport;
use crate::session::WorkspaceSession;
use anyhow::{bail, Context, Result};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::task::{Context as TaskContext, Poll, Waker};
use tempfile::NamedTempFile;

struct PreparedEntry {
    file: StagedPlanFile,
    tmp: Option<NamedTempFile>,
    persisted: bool,
}

impl WorkspaceSession {
    /// Execute a transactional multi-file patch plan with full 4-gate quality delta checking
    /// and automatic disk + petgraph + SQLite rollback on any commit failure.
    pub fn apply_plan(&mut self, req: &PatchPlanRequest) -> Result<ApplyPlanOutcome> {
        self.apply_plan_with_hook(req, None)
    }

    /// Execute a transactional multi-file patch plan with an optional deterministic
    /// `PlanCommitHook` invoked at all 5 Phase 2 boundaries.
    pub fn apply_plan_with_hook(
        &mut self,
        req: &PatchPlanRequest,
        mut hook: Option<&mut dyn PlanCommitHook>,
    ) -> Result<ApplyPlanOutcome> {
        let staged = stage_patch_plan(self, req)?;

        if !staged.hash_mismatches.is_empty() || !staged.rejection_reasons.is_empty() {
            let summary = if !staged.hash_mismatches.is_empty() {
                format!(
                    "Patch plan rejected: {} stale/invalid verify_hash mismatch(es) and {} validation error(s).",
                    staged.hash_mismatches.len(),
                    staged.rejection_reasons.len()
                )
            } else {
                format!(
                    "Patch plan rejected: {} validation error(s).",
                    staged.rejection_reasons.len()
                )
            };
            return Ok(ApplyPlanOutcome::rejected(
                req.dry_run,
                staged.quality_report,
                staged.hash_mismatches,
                staged.rejection_reasons,
                staged.unified_diffs,
                summary,
            ));
        }

        let files_modified: Vec<String> = staged
            .files
            .iter()
            .filter(|f| !f.is_create)
            .map(|f| f.file_rel.clone())
            .collect();
        let files_created: Vec<String> = staged
            .files
            .iter()
            .filter(|f| f.is_create)
            .map(|f| f.file_rel.clone())
            .collect();

        if req.dry_run {
            let summary = if staged.quality_report.is_blocked() {
                format!(
                    "Dry-run preview: {} file(s) staged; {} blocking quality-gate finding(s) (syntax_blocked={}).",
                    staged.files.len(),
                    staged.quality_report.blocked.len(),
                    staged.quality_report.is_syntax_blocked
                )
            } else {
                format!(
                    "Dry-run preview: {} file(s) ({} modified, {} created), {} operation(s) ready to apply.",
                    staged.files.len(),
                    files_modified.len(),
                    files_created.len(),
                    staged.total_ops
                )
            };
            return Ok(ApplyPlanOutcome {
                status: ApplyPlanStatus::Preview,
                is_error: false,
                dry_run: true,
                files_modified,
                files_created,
                operations_applied: staged.total_ops,
                unified_diffs: staged.unified_diffs,
                hash_mismatches: Vec::new(),
                quality_report: staged.quality_report,
                rollback: None,
                rejection_reasons: Vec::new(),
                summary,
                contract_events: Vec::new(),
                dangling_inbound_edges: 0,
                reattached_inbound_edges: 0,
            });
        }

        if staged.quality_report.is_syntax_blocked {
            let reasons = vec![format!(
                "Syntax gate blocked plan with {} unbypassable syntax error(s).",
                staged
                    .quality_report
                    .blocked
                    .iter()
                    .filter(|f| f.unbypassable)
                    .count()
            )];
            return Ok(ApplyPlanOutcome::rejected(
                false,
                staged.quality_report,
                Vec::new(),
                reasons,
                staged.unified_diffs,
                "Patch plan rejected by unbypassable syntax gate (disk untouched).",
            ));
        }

        if staged.quality_report.is_blocked() && !req.force {
            let reasons = vec![format!(
                "Quality gate blocked plan with {} finding(s); fix findings or pass force=true.",
                staged.quality_report.blocked.len()
            )];
            return Ok(ApplyPlanOutcome::rejected(
                false,
                staged.quality_report,
                Vec::new(),
                reasons,
                staged.unified_diffs,
                "Patch plan rejected by quality gate (pass force=true to override non-syntax blocks).",
            ));
        }

        // Phase 2a: Quiesce background FileWatcher + TOCTOU re-verify before creating dirs or temps.
        let _watcher_guard = self.acquire_watcher_suppression_guard();
        if let Err(reason) = reverify_toctou(&staged.files) {
            return Ok(ApplyPlanOutcome::rejected(
                false,
                staged.quality_report,
                Vec::new(),
                vec![reason.clone()],
                staged.unified_diffs,
                format!("Patch plan rejected during TOCTOU re-verification: {reason}"),
            ));
        }

        let mut created_dirs: Vec<PathBuf> = Vec::new();
        let mut entries: Vec<PreparedEntry> = Vec::with_capacity(staged.files.len());
        let mut staged_paths: Vec<PathBuf> = Vec::with_capacity(staged.files.len());

        for file in staged.files {
            let parent = parent_dir_of(&file.abs_path);
            let tmp_res = create_missing_dirs_tracked(parent, &mut created_dirs)
                .and_then(|()| stage_temp_file(parent, &file.encoded_bytes, file.unix_mode));
            let tmp = match tmp_res {
                Ok(t) => t,
                Err(err) => {
                    let rollback = rollback_all(
                        self,
                        &mut entries,
                        &created_dirs,
                        None,
                        false,
                        "stage_temp_file",
                        &err.to_string(),
                    );
                    return Ok(rolled_back_outcome(
                        staged.unified_diffs,
                        staged.quality_report,
                        rollback,
                    ));
                }
            };
            staged_paths.push(file.abs_path.clone());
            entries.push(PreparedEntry {
                file,
                tmp: Some(tmp),
                persisted: false,
            });
        }

        if let Some(h) = hook.as_deref_mut() {
            if let Err(err) = h.after_temp_stage(&staged_paths) {
                let rollback = rollback_all(
                    self,
                    &mut entries,
                    &created_dirs,
                    None,
                    false,
                    "after_temp_stage",
                    &err.to_string(),
                );
                return Ok(rolled_back_outcome(
                    staged.unified_diffs,
                    staged.quality_report,
                    rollback,
                ));
            }
        }

        // Phase 2b: Persist every staged temp file, tracking `persisted` strictly after rename.
        for idx in 0..entries.len() {
            let path = entries[idx].file.abs_path.clone();
            if let Some(h) = hook.as_deref_mut() {
                if let Err(err) = h.before_file_persist(idx, &path) {
                    let rollback = rollback_all(
                        self,
                        &mut entries,
                        &created_dirs,
                        None,
                        false,
                        "before_file_persist",
                        &err.to_string(),
                    );
                    return Ok(rolled_back_outcome(
                        staged.unified_diffs,
                        staged.quality_report,
                        rollback,
                    ));
                }
            }

            let Some(tmp) = entries[idx].tmp.take() else {
                let rollback = rollback_all(
                    self,
                    &mut entries,
                    &created_dirs,
                    None,
                    false,
                    "persist_file",
                    "Internal error: missing staged NamedTempFile handle",
                );
                return Ok(rolled_back_outcome(
                    staged.unified_diffs,
                    staged.quality_report,
                    rollback,
                ));
            };

            if let Err(err) = persist_with_retry(tmp, &path) {
                let rollback = rollback_all(
                    self,
                    &mut entries,
                    &created_dirs,
                    None,
                    false,
                    "persist_file",
                    &err.to_string(),
                );
                return Ok(rolled_back_outcome(
                    staged.unified_diffs,
                    staged.quality_report,
                    rollback,
                ));
            }
            entries[idx].persisted = true;

            if let Some(h) = hook.as_deref_mut() {
                if let Err(err) = h.after_file_persist(idx, &path) {
                    let rollback = rollback_all(
                        self,
                        &mut entries,
                        &created_dirs,
                        None,
                        false,
                        "after_file_persist",
                        &err.to_string(),
                    );
                    return Ok(rolled_back_outcome(
                        staged.unified_diffs,
                        staged.quality_report,
                        rollback,
                    ));
                }
            }
        }

        // Phase 2c: Re-parse staged sources, replace live graph preserving inbound edges,
        // and commit one atomic SQLite WAL multi-file delta (never swallowing errors).
        let parsed_modules = match parse_staged_sources(&entries) {
            Ok(mods) => mods,
            Err(err) => {
                let rollback = rollback_all(
                    self,
                    &mut entries,
                    &created_dirs,
                    None,
                    false,
                    "parse_post_persist",
                    &err.to_string(),
                );
                return Ok(rolled_back_outcome(
                    staged.unified_diffs,
                    staged.quality_report,
                    rollback,
                ));
            }
        };

        let file_rels: Vec<String> = entries.iter().map(|e| e.file.file_rel.clone()).collect();
        let touched_rel_set: HashSet<&str> = file_rels.iter().map(String::as_str).collect();
        let pre_tx_file_hashes: Vec<FileHashRecord> = if !self.readonly {
            if let Some(store) = self.store.as_ref() {
                match store.load_file_hashes() {
                    Ok(map) => map
                        .into_iter()
                        .filter(|(rel, _)| touched_rel_set.contains(rel.as_str()))
                        .map(|(_, rec)| rec)
                        .collect(),
                    Err(err) => {
                        let rollback = rollback_all(
                            self,
                            &mut entries,
                            &created_dirs,
                            None,
                            false,
                            "load_pre_tx_hashes",
                            &err.to_string(),
                        );
                        return Ok(rolled_back_outcome(
                            staged.unified_diffs,
                            staged.quality_report,
                            rollback,
                        ));
                    }
                }
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };

        let (backup, dangling_inbound_edges, reattached_inbound_edges) =
            if !parsed_modules.is_empty() {
                let (b, rep) = self.graph.replace_files_preserving_inbound(
                    &parsed_modules,
                    pre_tx_file_hashes,
                    (self.dirty_gen, self.persisted_gen),
                );
                self.mark_dirty();
                (
                    Some(b),
                    rep.dangling_inbound_edges.len(),
                    rep.reattached_inbound_edges,
                )
            } else {
                (None, 0, 0)
            };

        if let Some(h) = hook.as_deref_mut() {
            if let Err(err) = h.before_sqlite_commit(&file_rels) {
                let rollback = rollback_all(
                    self,
                    &mut entries,
                    &created_dirs,
                    backup.as_ref(),
                    false,
                    "before_sqlite_commit",
                    &err.to_string(),
                );
                return Ok(rolled_back_outcome(
                    staged.unified_diffs,
                    staged.quality_report,
                    rollback,
                ));
            }
        }

        let mut sqlite_committed = false;
        if !self.readonly && !parsed_modules.is_empty() {
            if let Some(store) = self.store.as_ref().cloned() {
                let hash_records: Vec<FileHashRecord> = entries
                    .iter()
                    .filter(|e| e.file.is_supported_source)
                    .map(|e| {
                        let hex = compute_bytes_xxhash64(&e.file.encoded_bytes);
                        build_file_hash_record(e.file.file_rel.clone(), &e.file.abs_path, hex)
                    })
                    .collect();
                let deltas: Vec<FileDelta<'_>> = entries
                    .iter()
                    .filter(|e| e.file.is_supported_source)
                    .zip(hash_records.iter())
                    .map(|(e, rec)| {
                        FileDelta::from_graph(&self.graph, e.file.file_rel.clone(), Some(rec))
                    })
                    .collect();
                if let Err(err) = store.apply_multi_file_delta(&deltas) {
                    let rollback = rollback_all(
                        self,
                        &mut entries,
                        &created_dirs,
                        backup.as_ref(),
                        false,
                        "sqlite_commit",
                        &err.to_string(),
                    );
                    return Ok(rolled_back_outcome(
                        staged.unified_diffs,
                        staged.quality_report,
                        rollback,
                    ));
                }
                sqlite_committed = true;
                self.mark_persisted();
            }
        }

        if let Some(h) = hook {
            if let Err(err) = h.after_sqlite_commit(&file_rels) {
                let rollback = rollback_all(
                    self,
                    &mut entries,
                    &created_dirs,
                    backup.as_ref(),
                    sqlite_committed,
                    "after_sqlite_commit",
                    &err.to_string(),
                );
                return Ok(rolled_back_outcome(
                    staged.unified_diffs,
                    staged.quality_report,
                    rollback,
                ));
            }
        }

        // Commit succeeded: record watcher echoes, update hash cache, and publish ContractEngine diffs.
        for entry in &entries {
            let raw_digest = compute_raw_disk_xxh64(&entry.file.encoded_bytes);
            self.record_watcher_echo(&entry.file.abs_path, Some(raw_digest));
            let hex = compute_bytes_xxhash64(&entry.file.encoded_bytes);
            update_indexed_hash_entry(self, &entry.file.abs_path, hex);
        }

        let contract_events = update_contracts_sync(&self.contracts, &parsed_modules, &entries, &self.graph);
        let summary = format!(
            "Applied patch plan: {} file(s) ({} modified, {} created), {} operation(s), {} reattached / {} dangling inbound edge(s).",
            entries.len(),
            files_modified.len(),
            files_created.len(),
            staged.total_ops,
            reattached_inbound_edges,
            dangling_inbound_edges
        );

        Ok(ApplyPlanOutcome {
            status: ApplyPlanStatus::Applied,
            is_error: false,
            dry_run: false,
            files_modified,
            files_created,
            operations_applied: staged.total_ops,
            unified_diffs: staged.unified_diffs,
            hash_mismatches: Vec::new(),
            quality_report: staged.quality_report,
            rollback: None,
            rejection_reasons: Vec::new(),
            summary,
            contract_events,
            dangling_inbound_edges,
            reattached_inbound_edges,
        })
    }
}

fn reverify_toctou(files: &[StagedPlanFile]) -> std::result::Result<(), String> {
    for file in files {
        let parent = parent_dir_of(&file.abs_path);
        if let Ok(true) = is_symlink_or_reparse_point(parent) {
            return Err(format!(
                "Parent directory '{}' became a symlink or reparse point before commit.",
                parent.display()
            ));
        }
        if file.is_create {
            if std::fs::symlink_metadata(&file.abs_path).is_ok() {
                return Err(format!(
                    "create_file target '{}' appeared on disk before commit.",
                    file.file_rel
                ));
            }
            continue;
        }
        match is_symlink_or_reparse_point(&file.abs_path) {
            Ok(true) => {
                return Err(format!(
                    "Target '{}' became a symlink or reparse point before commit.",
                    file.file_rel
                ));
            }
            Ok(false) => {}
            Err(e) => return Err(format!("Failed inspecting '{}': {e}", file.file_rel)),
        }
        let disk_bytes = std::fs::read(&file.abs_path)
            .map_err(|e| format!("Failed re-reading '{}' for TOCTOU check: {e}", file.file_rel))?;
        let current_xxh64 = compute_raw_disk_xxh64(&disk_bytes);
        if Some(current_xxh64) != file.pre_tx_raw_xxh64 {
            return Err(format!(
                "TOCTOU conflict on '{}': file changed on disk between staging and commit.",
                file.file_rel
            ));
        }
    }
    Ok(())
}

fn parse_staged_sources(entries: &[PreparedEntry]) -> Result<Vec<ParsedModule>> {
    let mut dispatcher = LanguageDispatcher::new()?;
    let mut modules = Vec::new();
    for entry in entries {
        if !entry.file.is_supported_source {
            continue;
        }
        let parsed = dispatcher
            .parse_source(&entry.file.abs_path, &entry.file.after_source_no_bom)
            .with_context(|| format!("Failed parsing staged file '{}'", entry.file.file_rel))?;
        modules.push(parsed);
    }
    Ok(modules)
}

fn rollback_all(
    session: &mut WorkspaceSession,
    entries: &mut [PreparedEntry],
    created_dirs: &[PathBuf],
    backup: Option<&GraphFileBackup>,
    sqlite_committed: bool,
    stage: &str,
    reason: &str,
) -> RollbackReport {
    // 1. Drop ALL unpersisted NamedTempFile handles BEFORE any directory cleanup.
    for entry in entries.iter_mut() {
        entry.tmp.take();
    }

    // 2. Restore live petgraph state + session generation counters.
    let mut graph_restored = true;
    if let Some(b) = backup {
        b.restore_into(&mut session.graph);
        session.dirty_gen = b.dirty_gen;
        session.persisted_gen = b.persisted_gen;
        graph_restored = true;
    }

    let mut failed_restores: Vec<String> = Vec::new();

    // 3. Apply inverse SQLite WAL delta when the forward commit already landed.
    let mut sqlite_consistent = true;
    if sqlite_committed {
        if let Some(store) = session.store.as_ref().cloned() {
            let pre_hash_map: HashMap<&str, &FileHashRecord> = backup
                .map(|b| {
                    b.pre_tx_file_hashes
                        .iter()
                        .map(|r| (r.file.as_str(), r))
                        .collect()
                })
                .unwrap_or_default();
            let inverse_deltas: Vec<FileDelta<'_>> = entries
                .iter()
                .filter(|e| e.file.is_supported_source)
                .map(|e| {
                    let hash_ref = if e.file.is_create {
                        None
                    } else {
                        pre_hash_map.get(e.file.file_rel.as_str()).copied()
                    };
                    FileDelta::from_graph(&session.graph, e.file.file_rel.clone(), hash_ref)
                })
                .collect();
            if let Err(err) = store.apply_multi_file_delta(&inverse_deltas) {
                sqlite_consistent = false;
                failed_restores.push(format!("sqlite_inverse_delta: {err}"));
            }
        }
    }

    // 4. Reverse-restore strictly persisted entries (never touch unpersisted target k).
    let mut restored_files: Vec<String> = Vec::new();
    let mut removed_created_files: Vec<String> = Vec::new();
    for entry in entries.iter().rev() {
        if !entry.persisted {
            continue;
        }
        if entry.file.is_create {
            match remove_file_with_retry(&entry.file.abs_path) {
                Ok(()) => {
                    removed_created_files.push(entry.file.file_rel.clone());
                    session.record_watcher_echo(&entry.file.abs_path, None);
                }
                Err(err) => failed_restores.push(format!("{}: {err}", entry.file.file_rel)),
            }
        } else if let Some(orig_bytes) = entry.file.original_raw_bytes.as_deref() {
            let parent = parent_dir_of(&entry.file.abs_path);
            let res = ensure_safe_restore_target(&entry.file.abs_path, parent)
                .and_then(|()| stage_temp_file(parent, orig_bytes, entry.file.unix_mode))
                .and_then(|tmp| persist_with_retry(tmp, &entry.file.abs_path));
            match res {
                Ok(()) => {
                    restored_files.push(entry.file.file_rel.clone());
                    session.record_watcher_echo(&entry.file.abs_path, entry.file.pre_tx_raw_xxh64);
                }
                Err(err) => failed_restores.push(format!("{}: {err}", entry.file.file_rel)),
            }
        }
    }

    // 5. Remove newly created empty parent directories deepest-first.
    failed_restores.extend(remove_created_dirs_reverse(created_dirs));

    let workspace_clean = failed_restores.is_empty() && graph_restored && sqlite_consistent;
    RollbackReport {
        triggered: true,
        failure_stage: Some(stage.to_string()),
        failure_reason: Some(reason.to_string()),
        restored_files,
        removed_created_files,
        failed_restores,
        graph_restored,
        sqlite_consistent,
        workspace_clean,
    }
}

fn ensure_safe_restore_target(target: &Path, parent: &Path) -> Result<()> {
    if is_symlink_or_reparse_point(target)? || is_symlink_or_reparse_point(parent)? {
        bail!(
            "Refusing rollback restore through symlink or NTFS reparse point '{}'",
            target.display()
        );
    }
    Ok(())
}

fn rolled_back_outcome(
    unified_diffs: Vec<super::FileDiffSummary>,
    quality_report: QualityGateReport,
    rollback: RollbackReport,
) -> ApplyPlanOutcome {
    let summary = format!(
        "Patch plan rolled back at '{}' ({}); restored={} removed={} failed={} clean={}.",
        rollback.failure_stage.as_deref().unwrap_or("unknown"),
        rollback.failure_reason.as_deref().unwrap_or("unknown"),
        rollback.restored_files.len(),
        rollback.removed_created_files.len(),
        rollback.failed_restores.len(),
        rollback.workspace_clean
    );
    ApplyPlanOutcome {
        status: ApplyPlanStatus::RolledBack,
        is_error: true,
        dry_run: false,
        files_modified: Vec::new(),
        files_created: Vec::new(),
        operations_applied: 0,
        unified_diffs,
        hash_mismatches: Vec::new(),
        quality_report,
        rollback: Some(rollback),
        rejection_reasons: Vec::new(),
        summary,
        contract_events: Vec::new(),
        dangling_inbound_edges: 0,
        reattached_inbound_edges: 0,
    }
}

fn update_indexed_hash_entry(session: &mut WorkspaceSession, abs_path: &Path, hex: String) {
    #[cfg(windows)]
    {
        use crate::ast::atomic_writer::canonical_dedup_key;
        let target_key = canonical_dedup_key(abs_path);
        let stale: Vec<PathBuf> = session
            .last_indexed_hashes
            .keys()
            .filter(|k| {
                k.as_path() != abs_path && canonical_dedup_key(k.as_path()) == target_key
            })
            .cloned()
            .collect();
        for key in stale {
            session.last_indexed_hashes.remove(&key);
        }
    }
    session
        .last_indexed_hashes
        .insert(abs_path.to_path_buf(), hex);
}

fn update_contracts_sync(
    contracts: &ContractEngine,
    modules: &[ParsedModule],
    entries: &[PreparedEntry],
    graph: &ChronosGraph,
) -> Vec<ContractEvent> {
    let source_by_path: HashMap<&Path, &str> = entries
        .iter()
        .map(|e| (e.file.abs_path.as_path(), e.file.after_source_no_bom.as_str()))
        .collect();
    let mut events = Vec::new();
    for parsed in modules {
        let Some(&source) = source_by_path.get(parsed.file_path.as_path()) else {
            continue;
        };
        if let Some(ev) = poll_once_or_scoped_block(contracts, parsed, source, graph) {
            events.push(ev);
        }
    }
    events
}

fn poll_once_or_scoped_block(
    contracts: &ContractEngine,
    parsed: &ParsedModule,
    source: &str,
    graph: &ChronosGraph,
) -> Option<ContractEvent> {
    let mut cx = TaskContext::from_waker(Waker::noop());
    let mut fut = std::pin::pin!(contracts.update_from_parsed(parsed, source, Some(graph)));
    if let Poll::Ready(ev) = fut.as_mut().poll(&mut cx) {
        return ev;
    }
    // Contended fallback: block on a dedicated current_thread runtime without touching caller's runtime.
    let engine = contracts.clone();
    std::thread::scope(|s| {
        s.spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread().build().ok()?;
            rt.block_on(engine.update_from_parsed(parsed, source, Some(graph)))
        })
        .join()
        .ok()
        .flatten()
    })
}

fn parent_dir_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

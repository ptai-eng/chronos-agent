//! # Transactional Multi-File Patch Plan Engine (`ast::plan`)
//!
//! Coordinates atomic multi-file AST edits (`replace_body`, `insert_before`, `insert_after`,
//! `delete_symbol`, `create_file`) with single-source `xxHash64` optimistic concurrency,
//! `ShadowGraphOverlay` 4-gate quality delta checks, watcher quiescing, TOCTOU re-verification,
//! single-WAL-transaction SQLite delta sync, and full disk + petgraph + SQLite rollback.

pub mod commit;
pub mod hash;
pub mod staging;

#[cfg(test)]
mod tests;

use crate::contract::broker::ContractEvent;
use crate::quality_gate::{QualityGateMode, QualityGateReport};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub use hash::{
    compute_canonical_file_hash, compute_raw_disk_xxh64, compute_symbol_hash_for_fresh,
    normalize_lf_no_bom, verify_optimistic_hash, HashMismatch, FILE_HASH_PREFIX,
    SYMBOL_HASH_PREFIX,
};
pub use staging::{stage_patch_plan, StagedPlanFile, StagedPlanResult};

/// Maximum number of operations permitted in a single patch plan.
pub const MAX_PLAN_OPS: usize = 64;
/// Maximum number of distinct canonical files touched by a single patch plan.
pub const MAX_PLAN_FILES: usize = 32;
/// Maximum UTF-8 byte length of a single operation's `new_code`.
pub const MAX_OP_BYTES: usize = 256 * 1024;
/// Maximum aggregate UTF-8 byte length across all operations' `new_code`.
pub const MAX_TOTAL_BYTES: usize = 1024 * 1024;

/// Closed 5-variant operation set supported by the transactional patch plan engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanOperationKind {
    ReplaceBody,
    InsertBefore,
    InsertAfter,
    DeleteSymbol,
    CreateFile,
}

/// Convenience alias for `PlanOperationKind`.
pub type PlanOperation = PlanOperationKind;

impl PlanOperationKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            PlanOperationKind::ReplaceBody => "replace_body",
            PlanOperationKind::InsertBefore => "insert_before",
            PlanOperationKind::InsertAfter => "insert_after",
            PlanOperationKind::DeleteSymbol => "delete_symbol",
            PlanOperationKind::CreateFile => "create_file",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "replace_body" | "replace" => Ok(PlanOperationKind::ReplaceBody),
            "insert_before" | "before" => Ok(PlanOperationKind::InsertBefore),
            "insert_after" | "after" => Ok(PlanOperationKind::InsertAfter),
            "delete_symbol" | "delete" => Ok(PlanOperationKind::DeleteSymbol),
            "create_file" | "create" => Ok(PlanOperationKind::CreateFile),
            other => Err(anyhow!(
                "Unsupported plan operation '{}'. Expected replace_body, insert_before, insert_after, delete_symbol, or create_file.",
                other
            )),
        }
    }
}

/// A single atomic operation inside a `PatchPlanRequest`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchOperation {
    pub file: PathBuf,
    pub operation: PlanOperationKind,
    #[serde(default)]
    pub symbol: Option<String>,
    #[serde(default)]
    pub new_code: Option<String>,
    #[serde(default)]
    pub verify_hash: Option<String>,
}

/// Request payload for `WorkspaceSession::apply_plan` / `apply_plan_with_hook`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchPlanRequest {
    pub operations: Vec<PatchOperation>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub quality_gate: QualityGateMode,
}

impl PatchPlanRequest {
    pub fn new(operations: Vec<PatchOperation>) -> Self {
        Self {
            operations,
            dry_run: false,
            force: false,
            quality_gate: QualityGateMode::Standard,
        }
    }
}

/// Terminal status of an `apply_plan` invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyPlanStatus {
    Preview,
    Applied,
    RolledBack,
    Rejected,
}

/// Diagnostic summary produced whenever Phase 2 rolls back after an injected or runtime fault.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackReport {
    pub triggered: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<String>,
    #[serde(default)]
    pub restored_files: Vec<String>,
    #[serde(default)]
    pub removed_created_files: Vec<String>,
    #[serde(default)]
    pub failed_restores: Vec<String>,
    pub graph_restored: bool,
    pub sqlite_consistent: bool,
    pub workspace_clean: bool,
}

/// Deterministic fault-injection / instrumentation hooks fired at the 5 Phase 2 boundaries.
pub trait PlanCommitHook {
    fn after_temp_stage(&mut self, _staged_files: &[PathBuf]) -> Result<()> {
        Ok(())
    }

    fn before_file_persist(&mut self, _index: usize, _path: &Path) -> Result<()> {
        Ok(())
    }

    fn after_file_persist(&mut self, _index: usize, _path: &Path) -> Result<()> {
        Ok(())
    }

    fn before_sqlite_commit(&mut self, _file_rels: &[String]) -> Result<()> {
        Ok(())
    }

    fn after_sqlite_commit(&mut self, _file_rels: &[String]) -> Result<()> {
        Ok(())
    }
}

/// Per-operation optimistic hash mismatch captured during Phase 1 validation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashMismatchEntry {
    pub op_index: usize,
    pub file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    pub expected: String,
    pub actual: String,
    pub reason: String,
}

/// Unified diff and post-edit canonical hash for one touched file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileDiffSummary {
    pub file: String,
    pub created: bool,
    pub unified_diff: String,
    pub new_file_hash: String,
}

/// Complete structured response returned by `apply_plan` and `apply_plan_with_hook`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyPlanOutcome {
    pub status: ApplyPlanStatus,
    pub is_error: bool,
    pub dry_run: bool,
    pub files_modified: Vec<String>,
    pub files_created: Vec<String>,
    pub operations_applied: usize,
    pub unified_diffs: Vec<FileDiffSummary>,
    pub hash_mismatches: Vec<HashMismatchEntry>,
    pub quality_report: QualityGateReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollback: Option<RollbackReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rejection_reasons: Vec<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contract_events: Vec<ContractEvent>,
    #[serde(default)]
    pub dangling_inbound_edges: usize,
    #[serde(default)]
    pub reattached_inbound_edges: usize,
}

impl ApplyPlanOutcome {
    pub(crate) fn rejected(
        dry_run: bool,
        quality_report: QualityGateReport,
        hash_mismatches: Vec<HashMismatchEntry>,
        rejection_reasons: Vec<String>,
        unified_diffs: Vec<FileDiffSummary>,
        summary: impl Into<String>,
    ) -> Self {
        Self {
            status: ApplyPlanStatus::Rejected,
            is_error: true,
            dry_run,
            files_modified: Vec::new(),
            files_created: Vec::new(),
            operations_applied: 0,
            unified_diffs,
            hash_mismatches,
            quality_report,
            rollback: None,
            rejection_reasons,
            summary: summary.into(),
            contract_events: Vec::new(),
            dangling_inbound_edges: 0,
            reattached_inbound_edges: 0,
        }
    }
}

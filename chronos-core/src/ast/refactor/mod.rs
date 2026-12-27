//! # Graph-Edge-Verified Multi-File Refactoring Engine (`chronos_refactor_symbol`)
//!
//! Performs safe, edge-verified multi-file refactoring (`rename`, `safe_delete`, `preview_usages`):
//! 1. Freshly parses defining and connected workspace files from disk (never writes using cached offsets)
//! 2. Walks Tree-sitter CST skipping comments and string literals
//! 3. Separates `verified_edits` (declaration, verified `CALLS`/`TESTS` call sites, `import`/`use` specifiers)
//!    from `candidate_sites` (unverified member accesses `obj.sym`, shadowed local bindings, callback values)
//! 4. Blocks ambiguous renames (`blocked_ambiguous_rename`) whenever `candidate_sites`, `homonyms > 1`,
//!    or `unresolved_calls > 0` exist without `force: true`
//! 5. Validates 100% of modified buffers in memory via Tree-sitter before executing an all-or-nothing
//!    atomic multi-file transaction (`AtomicFileWriter::commit_transaction`)
//! 6. Hardens `safe_delete` against `CALLS`, `TESTS`, `ApiRoute`, entrypoint (`main`/`#[test]`/`#[tokio::main]`),
//!    visibility (`pub`/`export` under incomplete coverage), and Rust trait impl guards.

mod cst_walk;
mod rename;
mod safe_delete;
mod target;
mod usage;

#[cfg(test)]
mod tests;

use crate::graph::query::{GraphQueryEngine, VerificationSurface};
use crate::session::WorkspaceSession;
use anyhow::{anyhow, Result};
use rename::execute_rename;
use safe_delete::execute_safe_delete;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use target::{resolve_refactor_target, to_rel_display};
use usage::{collect_usage_classification, promote_candidates_via_lsp};

/// Supported actions for `chronos_refactor_symbol`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefactorAction {
    PreviewUsages,
    Rename,
    SafeDelete,
}

impl RefactorAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            RefactorAction::PreviewUsages => "preview_usages",
            RefactorAction::Rename => "rename",
            RefactorAction::SafeDelete => "safe_delete",
        }
    }

    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "preview_usages" | "preview" | "usages" => Ok(RefactorAction::PreviewUsages),
            "rename" => Ok(RefactorAction::Rename),
            "safe_delete" | "delete" => Ok(RefactorAction::SafeDelete),
            other => Err(anyhow!(
                "Unsupported refactor action '{}'. Expected 'preview_usages', 'rename', or 'safe_delete'.",
                other
            )),
        }
    }
}

/// Request payload for `WorkspaceSession::refactor_symbol`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefactorSymbolRequest {
    pub symbol: String,
    pub action: RefactorAction,
    #[serde(default)]
    pub new_name: Option<String>,
    #[serde(default)]
    pub file: Option<PathBuf>,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub force: bool,
    #[serde(default)]
    pub use_lsp: bool,
}

/// A classified AST occurrence discovered during fresh usage/rename analysis.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefSite {
    pub index: usize,
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    /// `"declaration"` | `"call"` | `"test_call"` | `"import"` | `"member_access"` | `"shadowed_local"` | `"unverified_call"`
    pub kind: String,
    pub reason: String,
    pub snippet: String,
}

/// Structured result returned by `WorkspaceSession::refactor_symbol`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefactorSymbolOutcome {
    /// `"preview"` | `"dry_run"` | `"applied"` | `"blocked_ambiguous_rename"` | `"blocked_active_dependents"` | `"syntax_error"`
    pub status: String,
    pub is_error: bool,
    pub action: String,
    pub symbol: String,
    pub target_file: String,
    pub new_name: Option<String>,
    pub homonyms: usize,
    pub unresolved_calls: usize,
    pub verified_edits: Vec<RefSite>,
    pub candidate_sites: Vec<RefSite>,
    pub files_modified: Vec<String>,
    pub blockers: Vec<String>,
    pub verification_surfaces: Vec<VerificationSurface>,
    pub unified_diff: String,
    pub summary: String,
}

/// Execute `preview_usages`, `rename`, or `safe_delete` within `session`.
pub async fn execute_refactor_symbol(
    session: &mut WorkspaceSession,
    req: RefactorSymbolRequest,
) -> Result<RefactorSymbolOutcome> {
    if !matches!(req.action, RefactorAction::PreviewUsages) && !req.dry_run {
        session.ensure_writable()?;
    }

    let resolved = resolve_refactor_target(session, &req.symbol, req.file.as_deref())?;
    let target_file_rel = to_rel_display(&session.workspace_root, &resolved.fresh_file.abs_path);

    match req.action {
        RefactorAction::PreviewUsages => {
            let mut analysis = collect_usage_classification(session, &resolved)?;
            let mut blockers = Vec::new();
            if req.use_lsp && !analysis.candidate_sites.is_empty() {
                if let Some(note) = promote_candidates_via_lsp(session, &resolved, &mut analysis).await {
                    blockers.push(note);
                }
            }
            let mut surfaces = Vec::new();
            if let Some(ref gnode) = resolved.graph_node {
                surfaces = GraphQueryEngine::new(&session.graph).trace_verification_surfaces(&gnode.id, 5);
            }
            Ok(RefactorSymbolOutcome {
                status: "preview".to_string(),
                is_error: false,
                action: req.action.as_str().to_string(),
                symbol: resolved.fresh_symbol.name.clone(),
                target_file: target_file_rel,
                new_name: req.new_name.clone(),
                homonyms: analysis.homonyms,
                unresolved_calls: analysis.unresolved_calls,
                summary: format!(
                    "Previewed '{}' usages: {} verified site(s), {} candidate site(s), {} homonym(s), {} unresolved call(s).",
                    resolved.fresh_symbol.name,
                    analysis.verified_sites.len(),
                    analysis.candidate_sites.len(),
                    analysis.homonyms,
                    analysis.unresolved_calls
                ),
                verified_edits: analysis.verified_sites,
                candidate_sites: analysis.candidate_sites,
                files_modified: Vec::new(),
                blockers,
                verification_surfaces: surfaces,
                unified_diff: String::new(),
            })
        }
        RefactorAction::Rename => execute_rename(session, &req, resolved, target_file_rel).await,
        RefactorAction::SafeDelete => {
            execute_safe_delete(session, &req, resolved, target_file_rel).await
        }
    }
}

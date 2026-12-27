//! # Epistemic Verification Engine (`chronos verify`)
//!
//! Coordinates hardened git diff scoping (`git_scope`), uncapped multi-tier test selection
//! (`selector`), and zero-shell-injection polyglot test execution (`runner`) under strict
//! epistemic status reporting.
//!
//! ## Epistemic Honesty Rules
//! Decoupled from cold runtime telemetry (`coverage.rs:51` requires `telemetry_hydrated` for
//! `"complete"`). Here, `VerifyStatus::Passed` requires ONLY:
//! - `executed_tests > 0` and all executed tests passed (zero failures, timeouts, or spawn errors)
//! - Every changed symbol covered by Tier-1 `graph_traced`
//! - `!truncated`
//! - `coverage.unresolved_calls == 0`
//! - Zero unverified non-AST or unindexed files

pub mod git_scope;
pub mod runner;
pub mod selector;

#[cfg(test)]
mod tests;

pub use git_scope::{
    collect_git_scope, decode_git_c_quoted, git_show_file, parse_range, parse_unified_diff_files,
    read_head_source, run_git, validate_git_ref, validate_git_rel_path, ChangedFile, ChangedHunk,
    GitScope, GitScopeResult, EMPTY_TREE_SHA,
};
pub use runner::{
    escape_js_test_pattern, execute_commands, parse_test_counts, plan_commands,
    resolve_js_test_runner, strip_ansi, translate_python_test_node, unwrap_js_test_label,
    utf8_safe_truncate_bytes, validate_js_test_name, validate_rust_package_name,
    CommandExecutionResult, ParsedTestCounts, PlannedCommand, DEFAULT_TIMEOUT_SECS,
    MAX_OUTPUT_BYTES, MAX_TIMEOUT_SECS,
};
pub use selector::{
    is_test_file_path, map_diff_to_symbols, select_tests_for_diff, select_tests_for_symbols,
    ChangedSymbolRef, SelectedTest, SelectionPlan, SelectionTier, UnverifiedSymbol,
};

use crate::blast_radius::coverage::CoverageReport;
use crate::graph::query::VerificationSurface;
use crate::graph::schema::ChronosGraph;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Epistemic outcome classification for `chronos verify`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyStatus {
    NoChanges,
    Passed,
    Failed,
    Unverified,
    PartialCoverage,
}

impl VerifyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoChanges => "no_changes",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Unverified => "unverified",
            Self::PartialCoverage => "partial_coverage",
        }
    }

    /// Exit code mapping: `0` pass/no_changes (or advisory unverified/partial),
    /// `1` test failure/timeout/error, `2` unverified/partial with `--fail-on-unverified`.
    pub fn exit_code(self, fail_on_unverified: bool) -> i32 {
        match self {
            Self::NoChanges | Self::Passed => 0,
            Self::Failed => 1,
            Self::Unverified | Self::PartialCoverage => {
                if fail_on_unverified {
                    2
                } else {
                    0
                }
            }
        }
    }
}

/// Provenance marker emitted under `_meta.provenance` per `rea-tool-design` contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceMeta {
    pub untrusted_content: bool,
    pub source: String,
}

/// Envelope metadata carried in JSON output from `chronos verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyMeta {
    pub provenance: ProvenanceMeta,
}

impl Default for VerifyMeta {
    fn default() -> Self {
        Self {
            provenance: ProvenanceMeta {
                untrusted_content: true,
                source: "chronos-verify".to_string(),
            },
        }
    }
}

/// Execution options for `run_verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyConfig {
    pub scope: GitScope,
    pub dry_run: bool,
    pub fail_on_unverified: bool,
    pub timeout_secs: u64,
    pub max_output_bytes: usize,
    pub max_tests: Option<usize>,
}

impl Default for VerifyConfig {
    fn default() -> Self {
        Self {
            scope: GitScope::Unstaged,
            dry_run: false,
            fail_on_unverified: false,
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            max_output_bytes: MAX_OUTPUT_BYTES,
            max_tests: None,
        }
    }
}

/// Pure inputs to `evaluate_verify_status` for deterministic unit testing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatusInputs {
    pub changed_files_count: usize,
    pub changed_symbols_count: usize,
    pub executed_tests: usize,
    pub failed_tests: usize,
    pub any_command_failed: bool,
    pub any_timed_out: bool,
    pub had_unexecuted_command: bool,
    pub has_non_tier1_selection: bool,
    pub unverified_symbols_count: usize,
    pub unverified_files_count: usize,
    pub truncated: bool,
    pub unresolved_calls: usize,
}

/// Evaluate epistemic `VerifyStatus` independently of runtime telemetry hydration.
pub fn evaluate_verify_status(inputs: &StatusInputs) -> VerifyStatus {
    if inputs.changed_files_count == 0 && inputs.changed_symbols_count == 0 {
        return VerifyStatus::NoChanges;
    }
    if inputs.any_command_failed || inputs.any_timed_out || inputs.failed_tests > 0 {
        return VerifyStatus::Failed;
    }
    if inputs.executed_tests == 0 {
        return VerifyStatus::Unverified;
    }
    if !inputs.has_non_tier1_selection
        && inputs.unverified_symbols_count == 0
        && inputs.unverified_files_count == 0
        && !inputs.truncated
        && inputs.unresolved_calls == 0
        && !inputs.had_unexecuted_command
    {
        VerifyStatus::Passed
    } else {
        VerifyStatus::PartialCoverage
    }
}

/// Complete structured verification report emitted by `chronos verify`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyReport {
    #[serde(rename = "_meta")]
    pub meta: VerifyMeta,
    pub status: VerifyStatus,
    pub exit_code: i32,
    pub dry_run: bool,
    pub diff_spec: String,
    pub changed_files: Vec<ChangedFile>,
    pub changed_symbols: Vec<ChangedSymbolRef>,
    pub selected_tests: Vec<SelectedTest>,
    pub verification_surfaces: Vec<VerificationSurface>,
    pub unverified_symbols: Vec<UnverifiedSymbol>,
    pub unverified_files: Vec<String>,
    pub fallback_tiers_used: Vec<SelectionTier>,
    pub planned_commands: Vec<PlannedCommand>,
    pub command_results: Vec<CommandExecutionResult>,
    pub executed_tests: usize,
    pub passed_tests: usize,
    pub failed_tests: usize,
    pub skipped_tests: usize,
    pub truncated: bool,
    pub coverage: CoverageReport,
    pub fallback_commands: Vec<String>,
    pub residual_unknowns: Vec<String>,
}

/// Build safe advisory fallback commands when verification is `unverified` or `partial_coverage`.
pub fn build_fallback_commands(workspace_root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if workspace_root.join("Cargo.toml").is_file() {
        out.push("cargo test --workspace".to_string());
    }
    if workspace_root.join("uv.lock").is_file() {
        out.push("uv run pytest".to_string());
    } else if workspace_root.join("pyproject.toml").is_file()
        || workspace_root.join("pytest.ini").is_file()
    {
        out.push("pytest".to_string());
    }
    if workspace_root.join("package.json").is_file() {
        out.push("npm test".to_string());
    }
    if workspace_root.join("go.mod").is_file() {
        out.push("go test ./...".to_string());
    }
    if workspace_root.join("pom.xml").is_file() {
        out.push("mvn test".to_string());
    } else if workspace_root.join("build.gradle").is_file()
        || workspace_root.join("build.gradle.kts").is_file()
    {
        out.push("gradle test".to_string());
    }
    out
}

struct AssemblyInputs<'a> {
    workspace_root: &'a Path,
    graph: &'a ChronosGraph,
    diff: &'a GitScopeResult,
    config: &'a VerifyConfig,
    selection: SelectionPlan,
    planned_commands: Vec<PlannedCommand>,
    command_results: Vec<CommandExecutionResult>,
    extra_unknowns: Vec<String>,
    fallback_commands: Vec<String>,
}

fn assemble_report(mut inputs: AssemblyInputs<'_>) -> VerifyReport {
    let (coverage, _cov_unknowns, _uncertainty) = CoverageReport::from_graph(inputs.graph);
    let mut executed_tests = 0usize;
    let mut passed_tests = 0usize;
    let mut failed_tests = 0usize;
    let mut skipped_tests = 0usize;
    let mut any_command_failed = false;
    let mut any_timed_out = false;
    let mut had_unexecuted_command = false;

    for res in &inputs.command_results {
        executed_tests += res.counts.executed;
        passed_tests += res.counts.passed;
        failed_tests += res.counts.failed;
        skipped_tests += res.counts.skipped;
        if res.timed_out {
            any_timed_out = true;
        }
        if res.spawn_error.is_some() || res.exit_code != Some(0) {
            any_command_failed = true;
        }
        if res.exit_code == Some(0) && res.counts.executed == 0 {
            had_unexecuted_command = true;
            inputs.extra_unknowns.push(format!(
                "Command '{} {}' executed 0 tests; zero-test runs never count as passed",
                res.command.program,
                res.command.args.join(" ")
            ));
        }
    }

    let has_non_tier1_selection = inputs
        .selection
        .fallback_tiers_used
        .iter()
        .any(|t| !t.is_tier1());

    let mut residual_unknowns = inputs.diff.residual_unknowns.clone();
    residual_unknowns.append(&mut inputs.extra_unknowns);
    if coverage.unresolved_calls > 0 {
        residual_unknowns.push(format!(
            "{} unresolved dynamic/ambiguous call site(s) in graph prevent strict 'passed' claim",
            coverage.unresolved_calls
        ));
    }
    if !inputs.selection.unverified_symbols.is_empty() {
        residual_unknowns.push(format!(
            "{} changed symbol(s) have no covering tests in graph or fallback tiers",
            inputs.selection.unverified_symbols.len()
        ));
    }
    if !inputs.selection.unverified_files.is_empty() {
        residual_unknowns.push(format!(
            "{} changed file(s) are unsupported by AST indexing and require manual/fallback verification",
            inputs.selection.unverified_files.len()
        ));
    }
    if has_non_tier1_selection {
        let tiers = inputs
            .selection
            .fallback_tiers_used
            .iter()
            .filter(|t| !t.is_tier1())
            .map(|t| t.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        residual_unknowns.push(format!(
            "Test selection used non-Tier-1 fallback tier(s): {tiers}"
        ));
    }
    if inputs.selection.truncated {
        residual_unknowns.push(
            "Selected test list was truncated by max_tests cap; remaining tests were not executed"
                .to_string(),
        );
    }
    if inputs.config.dry_run {
        residual_unknowns.push("Dry-run mode: planned commands were not executed".to_string());
    }

    let status = evaluate_verify_status(&StatusInputs {
        changed_files_count: inputs.diff.files.len(),
        changed_symbols_count: inputs.selection.changed_symbols.len(),
        executed_tests,
        failed_tests,
        any_command_failed,
        any_timed_out,
        had_unexecuted_command: had_unexecuted_command
            || (inputs.config.dry_run && !inputs.planned_commands.is_empty()),
        has_non_tier1_selection,
        unverified_symbols_count: inputs.selection.unverified_symbols.len(),
        unverified_files_count: inputs.selection.unverified_files.len(),
        truncated: inputs.selection.truncated,
        unresolved_calls: coverage.unresolved_calls,
    });

    if matches!(status, VerifyStatus::Unverified | VerifyStatus::PartialCoverage) {
        if residual_unknowns.is_empty() {
            residual_unknowns.push(format!(
                "Verification status is '{}' because test execution did not fully cover the diff",
                status.as_str()
            ));
        }
        if inputs.fallback_commands.is_empty() {
            inputs.fallback_commands = build_fallback_commands(inputs.workspace_root);
        }
    }

    let exit_code = status.exit_code(inputs.config.fail_on_unverified);
    VerifyReport {
        meta: VerifyMeta::default(),
        status,
        exit_code,
        dry_run: inputs.config.dry_run,
        diff_spec: inputs.diff.diff_spec.clone(),
        changed_files: inputs.diff.files.clone(),
        changed_symbols: inputs.selection.changed_symbols,
        selected_tests: inputs.selection.selected_tests,
        verification_surfaces: inputs.selection.verification_surfaces,
        unverified_symbols: inputs.selection.unverified_symbols,
        unverified_files: inputs.selection.unverified_files,
        fallback_tiers_used: inputs.selection.fallback_tiers_used,
        planned_commands: inputs.planned_commands,
        command_results: inputs.command_results,
        executed_tests,
        passed_tests,
        failed_tests,
        skipped_tests,
        truncated: inputs.selection.truncated,
        coverage,
        fallback_commands: inputs.fallback_commands,
        residual_unknowns,
    }
}

/// Synchronously build a dry-run `VerifyReport` from an already-collected `GitScopeResult`.
pub fn build_verify_report_dry_run(
    workspace_root: &Path,
    graph: &ChronosGraph,
    diff: &GitScopeResult,
    config: &VerifyConfig,
) -> VerifyReport {
    let selection = select_tests_for_diff(graph, diff, config.max_tests);
    let (planned, fallbacks, plan_unknowns) = plan_commands(workspace_root, &selection.selected_tests);
    let mut cfg = config.clone();
    cfg.dry_run = true;
    assemble_report(AssemblyInputs {
        workspace_root,
        graph,
        diff,
        config: &cfg,
        selection,
        planned_commands: planned,
        command_results: Vec::new(),
        extra_unknowns: plan_unknowns,
        fallback_commands: fallbacks,
    })
}

/// Execute full end-to-end verification for `config.scope` against `graph`.
pub async fn run_verify(
    workspace_root: &Path,
    graph: &ChronosGraph,
    config: &VerifyConfig,
) -> Result<VerifyReport> {
    let diff = collect_git_scope(workspace_root, &config.scope)?;
    let selection = select_tests_for_diff(graph, &diff, config.max_tests);
    let (planned, fallbacks, mut plan_unknowns) =
        plan_commands(workspace_root, &selection.selected_tests);

    if config.dry_run || planned.is_empty() {
        return Ok(assemble_report(AssemblyInputs {
            workspace_root,
            graph,
            diff: &diff,
            config,
            selection,
            planned_commands: planned,
            command_results: Vec::new(),
            extra_unknowns: plan_unknowns,
            fallback_commands: fallbacks,
        }));
    }

    let (results, mut run_notes) =
        execute_commands(&planned, config.timeout_secs, config.max_output_bytes).await;
    plan_unknowns.append(&mut run_notes);

    Ok(assemble_report(AssemblyInputs {
        workspace_root,
        graph,
        diff: &diff,
        config,
        selection,
        planned_commands: planned,
        command_results: results,
        extra_unknowns: plan_unknowns,
        fallback_commands: fallbacks,
    }))
}

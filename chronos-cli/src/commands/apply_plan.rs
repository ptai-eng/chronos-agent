//! `chronos apply-plan` — Transactional multi-file AST patch-plan CLI.
//!
//! Preview-first by default (`dry_run = !args.apply`). In preview mode opens
//! `WorkspaceSession::open_in_memory(workspace, true)` so zero bytes are written
//! to disk (not even `.chronos/graph.db`). In `--apply` mode opens a writable
//! session, delegates to `WorkspaceSession::apply_plan`, prints JSON or a
//! human-readable summary, and exits `0` on `preview`/`applied` or `1` on
//! `rejected`/`rolled_back`/error.
//! Note: `--workspace` is inherited from the top-level global CLI flag.

use anyhow::{bail, Context, Result};
use chronos_core::{
    ast::plan::{ApplyPlanOutcome, ApplyPlanStatus, PatchPlanRequest},
    indexer::DEFAULT_MAX_FILES,
    quality_gate::{GateKind, QualityGateMode},
    session::WorkspaceSession,
};
use clap::{Args, ValueEnum};
use std::fs::File;
use std::io::Read;
use std::path::PathBuf;

/// Maximum plan payload size accepted from stdin or a JSON file (2 MiB).
pub const MAX_PLAN_INPUT_BYTES: usize = 2 * 1024 * 1024;

/// CLI quality-gate policy overriding `PatchPlanRequest.quality_gate` when specified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum QualityGateArg {
    Standard,
    Strict,
    Advisory,
}

impl QualityGateArg {
    pub fn into_mode(self) -> QualityGateMode {
        match self {
            QualityGateArg::Standard => QualityGateMode::Standard,
            QualityGateArg::Strict => QualityGateMode::Strict,
            QualityGateArg::Advisory => QualityGateMode::Advisory,
        }
    }
}

/// CLI arguments for `chronos apply-plan` (`--workspace` is provided globally on `Cli`).
#[derive(Debug, Clone, Args)]
pub struct ApplyPlanArgs {
    /// Path to JSON PatchPlanRequest file, or `-` to read from stdin (max 2 MiB)
    #[arg(long)]
    pub plan: String,
    /// Apply staged edits to disk atomically (defaults to dry-run preview)
    #[arg(long)]
    pub apply: bool,
    /// Override non-syntax quality-gate blocks (syntax errors remain unbypassable)
    #[arg(long)]
    pub force: bool,
    /// Quality gate mode: standard (default) | strict | advisory
    #[arg(long, value_enum)]
    pub quality_gate: Option<QualityGateArg>,
    /// Output full structured JSON ApplyPlanOutcome envelope
    #[arg(long)]
    pub json: bool,
}

fn read_bounded_bytes<R: Read>(reader: R, source: &str) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader
        .take((MAX_PLAN_INPUT_BYTES as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed to read patch plan input from {source}"))?;
    if buf.len() > MAX_PLAN_INPUT_BYTES {
        bail!(
            "Patch plan input from {source} exceeds maximum allowed size of 2 MiB ({MAX_PLAN_INPUT_BYTES} bytes)."
        );
    }
    Ok(buf)
}

fn load_plan_request(args: &ApplyPlanArgs) -> Result<PatchPlanRequest> {
    let bytes = if args.plan == "-" {
        read_bounded_bytes(std::io::stdin().lock(), "stdin")?
    } else {
        let file = File::open(&args.plan)
            .with_context(|| format!("Failed to open patch plan file '{}'", args.plan))?;
        read_bounded_bytes(file, &args.plan)?
    };
    let mut req: PatchPlanRequest = serde_json::from_slice(&bytes)
        .with_context(|| format!("Failed to parse PatchPlanRequest JSON from '{}'", args.plan))?;
    // Always enforce preview-first safety unless `--apply` is explicitly supplied.
    req.dry_run = !args.apply;
    if args.force {
        req.force = true;
    }
    if let Some(mode) = args.quality_gate {
        req.quality_gate = mode.into_mode();
    }
    Ok(req)
}

fn gate_label(gate: GateKind) -> &'static str {
    match gate {
        GateKind::Syntax => "syntax",
        GateKind::Contract => "contract",
        GateKind::Complexity => "complexity",
        GateKind::Orphan => "orphan",
        GateKind::Policy => "policy",
    }
}

pub fn format_human_summary(outcome: &ApplyPlanOutcome) -> String {
    let badge = match outcome.status {
        ApplyPlanStatus::Preview => "PREVIEW",
        ApplyPlanStatus::Applied => "APPLIED",
        ApplyPlanStatus::Rejected => "REJECTED",
        ApplyPlanStatus::RolledBack => "ROLLED BACK",
    };
    let mut lines = vec![
        format!("CHRONOS APPLY-PLAN — {badge}"),
        outcome.summary.clone(),
        format!(
            "Operations: {} | Modified: {} file(s) | Created: {} file(s)",
            outcome.operations_applied,
            outcome.files_modified.len(),
            outcome.files_created.len(),
        ),
    ];
    if !outcome.files_modified.is_empty() {
        lines.push(format!("Modified files: {}", outcome.files_modified.join(", ")));
    }
    if !outcome.files_created.is_empty() {
        lines.push(format!("Created files: {}", outcome.files_created.join(", ")));
    }
    if !outcome.hash_mismatches.is_empty() {
        lines.push(format!("Hash mismatches ({}):", outcome.hash_mismatches.len()));
        for mm in &outcome.hash_mismatches {
            let sym = mm.symbol.as_deref().unwrap_or("<file>");
            lines.push(format!(
                "  - op #{} {} ({}): {} (expected {}, actual {})",
                mm.op_index, mm.file, sym, mm.reason, mm.expected, mm.actual
            ));
        }
    }
    if !outcome.rejection_reasons.is_empty() {
        lines.push("Rejection reasons:".to_string());
        for reason in &outcome.rejection_reasons {
            lines.push(format!("  - {reason}"));
        }
    }
    if !outcome.quality_report.blocked.is_empty() {
        lines.push(format!(
            "Quality gate blocks ({}, syntax_blocked={}):",
            outcome.quality_report.blocked.len(),
            outcome.quality_report.is_syntax_blocked
        ));
        for f in &outcome.quality_report.blocked {
            let loc = f.line.map(|l| format!(":{l}")).unwrap_or_default();
            let lock = if f.unbypassable { " [unbypassable]" } else { "" };
            lines.push(format!(
                "  - [{}]{} {}{}: {}",
                gate_label(f.gate),
                lock,
                f.file,
                loc,
                f.message
            ));
        }
    }
    if !outcome.quality_report.warnings.is_empty() {
        lines.push(format!(
            "Quality gate warnings ({}):",
            outcome.quality_report.warnings.len()
        ));
        for f in outcome.quality_report.warnings.iter().take(10) {
            lines.push(format!("  - [{}] {}: {}", gate_label(f.gate), f.file, f.message));
        }
    }
    if !outcome.unified_diffs.is_empty() {
        lines.push("Diffs:".to_string());
        for diff in &outcome.unified_diffs {
            let tag = if diff.created { " [new]" } else { "" };
            lines.push(format!("  --- {}{} ({})", diff.file, tag, diff.new_file_hash));
            if !diff.unified_diff.is_empty() {
                lines.push(diff.unified_diff.clone());
            }
        }
    }
    if let Some(ref rb) = outcome.rollback {
        lines.push(format!(
            "Rollback: triggered={}, graph_restored={}, sqlite_consistent={}, workspace_clean={}",
            rb.triggered, rb.graph_restored, rb.sqlite_consistent, rb.workspace_clean
        ));
        if let Some(ref stage) = rb.failure_stage {
            lines.push(format!("  stage: {stage}"));
        }
        if let Some(ref reason) = rb.failure_reason {
            lines.push(format!("  reason: {reason}"));
        }
        if !rb.failed_restores.is_empty() {
            lines.push(format!("  failed_restores: {}", rb.failed_restores.join(", ")));
        }
    }
    lines.join("\n")
}

/// Execute `chronos apply-plan` and return exit code `0` (`preview`/`applied`) or `1`.
pub fn run(workspace: PathBuf, args: ApplyPlanArgs) -> Result<i32> {
    let req = load_plan_request(&args)?;
    let mut session = if req.dry_run {
        WorkspaceSession::open_in_memory(workspace, true)
    } else {
        WorkspaceSession::open(workspace, false)?
    };
    session.ensure_indexed(None, DEFAULT_MAX_FILES)?;

    let outcome = session.apply_plan(&req)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("{}", format_human_summary(&outcome));
    }

    let code = match outcome.status {
        ApplyPlanStatus::Preview | ApplyPlanStatus::Applied => 0,
        ApplyPlanStatus::Rejected | ApplyPlanStatus::RolledBack => 1,
    };
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::io::Cursor;

    #[derive(Parser)]
    struct TestCli {
        #[arg(short, long, global = true, default_value = ".")]
        workspace: PathBuf,
        #[command(flatten)]
        apply_plan: ApplyPlanArgs,
    }

    #[test]
    fn test_apply_plan_args_parse_defaults_and_overrides() {
        let preview = TestCli::try_parse_from([
            "apply-plan",
            "--workspace",
            "repo",
            "--plan",
            "plan.json",
        ])
        .unwrap();
        assert_eq!(preview.workspace, PathBuf::from("repo"));
        assert_eq!(preview.apply_plan.plan, "plan.json");
        assert!(!preview.apply_plan.apply);
        assert!(!preview.apply_plan.force);
        assert_eq!(preview.apply_plan.quality_gate, None);
        assert!(!preview.apply_plan.json);

        let applied = TestCli::try_parse_from([
            "apply-plan",
            "--plan",
            "-",
            "--apply",
            "--force",
            "--quality-gate",
            "advisory",
            "--json",
        ])
        .unwrap();
        assert_eq!(applied.apply_plan.plan, "-");
        assert!(applied.apply_plan.apply);
        assert!(applied.apply_plan.force);
        assert_eq!(
            applied.apply_plan.quality_gate.map(QualityGateArg::into_mode),
            Some(QualityGateMode::Advisory)
        );
        assert!(applied.apply_plan.json);
    }

    #[test]
    fn test_read_bounded_bytes_enforces_2mib_cap() {
        let ok_buf = vec![b'x'; MAX_PLAN_INPUT_BYTES];
        let read_ok = read_bounded_bytes(Cursor::new(ok_buf), "stdin").unwrap();
        assert_eq!(read_ok.len(), MAX_PLAN_INPUT_BYTES);

        let too_big = vec![b'x'; MAX_PLAN_INPUT_BYTES + 1];
        let err = read_bounded_bytes(Cursor::new(too_big), "stdin").unwrap_err();
        assert!(err.to_string().contains("2 MiB"));
    }
}

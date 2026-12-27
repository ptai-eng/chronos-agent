//! `chronos verify` — Epistemic diff-scoped verification command.
//!
//! Opens the workspace strictly read-only via `WorkspaceSession::open_in_memory`,
//! delegates to `chronos_core::verify::run_verify`, prints JSON (with `_meta.provenance`)
//! or a concise human summary, and returns exit code `0`, `1`, or `2`.
//! Note: `--workspace` is inherited from the top-level global CLI flag.

use anyhow::Result;
use chronos_core::{
    session::WorkspaceSession,
    verify::{
        run_verify, GitScope, VerifyConfig, VerifyReport, VerifyStatus, DEFAULT_TIMEOUT_SECS,
        MAX_OUTPUT_BYTES,
    },
};
use clap::Args;
use std::path::PathBuf;

const DEFAULT_MAX_FILES: usize = 50_000;

/// CLI arguments for `chronos verify` (`--workspace` is provided globally on `Cli`).
#[derive(Debug, Clone, Args)]
pub struct VerifyArgs {
    /// Verify unstaged working-tree changes plus untracked files (default scope)
    #[arg(long)]
    pub changed: bool,
    /// Verify staged index changes against HEAD (or empty tree on unborn HEAD)
    #[arg(long)]
    pub staged: bool,
    /// Verify a single commit SHA (shallow-safe; never diffs EMPTY_TREE_SHA silently)
    #[arg(long)]
    pub commit: Option<String>,
    /// Verify a git range `<base>...<head>` or `<base>..<head>`
    #[arg(long)]
    pub range: Option<String>,
    /// Base git ref for 3-dot merge-base comparison
    #[arg(long)]
    pub base: Option<String>,
    /// Head git ref for 3-dot comparison (defaults to HEAD when --base is set)
    #[arg(long)]
    pub head: Option<String>,
    /// Print planned commands and selected tests without executing them
    #[arg(long)]
    pub dry_run: bool,
    /// Exit with code 2 when status is `unverified` or `partial_coverage`
    #[arg(long)]
    pub fail_on_unverified: bool,
    /// Per-command timeout in seconds (clamped to 1..=1800)
    #[arg(long, default_value_t = DEFAULT_TIMEOUT_SECS)]
    pub timeout: u64,
    /// Optional cap on selected tests (omitted = uncapped Tier-1 graph selection)
    #[arg(long)]
    pub max_tests: Option<usize>,
    /// Output structured JSON report including `_meta.provenance`
    #[arg(long)]
    pub json: bool,
}

impl VerifyArgs {
    pub fn resolve_scope(&self) -> Result<GitScope> {
        let staged = self.staged && !self.changed;
        GitScope::resolve_cli(
            staged,
            self.commit.clone(),
            self.range.clone(),
            self.base.clone(),
            self.head.clone(),
        )
    }
}

pub fn format_human_summary(report: &VerifyReport) -> String {
    let badge = match report.status {
        VerifyStatus::NoChanges => "NO CHANGES",
        VerifyStatus::Passed => "PASSED",
        VerifyStatus::Failed => "FAILED",
        VerifyStatus::Unverified => "UNVERIFIED",
        VerifyStatus::PartialCoverage => "PARTIAL COVERAGE",
    };
    let mut lines = vec![
        format!(
            "CHRONOS VERIFY — {} [{}]{}",
            badge,
            report.diff_spec,
            if report.dry_run { " (dry-run)" } else { "" }
        ),
        format!(
            "Changed: {} file(s), {} symbol(s) | Selected tests: {} | Executed: {} (passed: {}, failed: {}, skipped: {})",
            report.changed_files.len(),
            report.changed_symbols.len(),
            report.selected_tests.len(),
            report.executed_tests,
            report.passed_tests,
            report.failed_tests,
            report.skipped_tests,
        ),
    ];
    if !report.planned_commands.is_empty() {
        lines.push("Commands:".to_string());
        for cmd in &report.planned_commands {
            lines.push(format!("  - {} {}", cmd.program, cmd.args.join(" ")));
        }
    }
    if !report.unverified_symbols.is_empty() {
        lines.push(format!("Unverified symbols ({}):", report.unverified_symbols.len()));
        for sym in report.unverified_symbols.iter().take(10) {
            lines.push(format!("  - {} ({}:{})", sym.name, sym.file, sym.line));
        }
    }
    if !report.unverified_files.is_empty() {
        lines.push(format!(
            "Unverified files ({}): {}",
            report.unverified_files.len(),
            report.unverified_files.iter().take(10).cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    if !report.fallback_commands.is_empty() {
        lines.push(format!("Fallback commands: {}", report.fallback_commands.join(" | ")));
    }
    if !report.residual_unknowns.is_empty() {
        lines.push("Residual unknowns:".to_string());
        for note in report.residual_unknowns.iter().take(8) {
            lines.push(format!("  - {note}"));
        }
    }
    lines.push(format!("Exit code: {}", report.exit_code));
    lines.join("\n")
}

/// Execute `chronos verify` read-only and return the epistemic exit code (`0`/`1`/`2`).
pub async fn run(workspace: PathBuf, args: VerifyArgs) -> Result<i32> {
    let scope = args.resolve_scope()?;
    let mut session = WorkspaceSession::open_in_memory(workspace.clone(), true);
    session.ensure_indexed(None, DEFAULT_MAX_FILES)?;

    let config = VerifyConfig {
        scope,
        dry_run: args.dry_run,
        fail_on_unverified: args.fail_on_unverified,
        timeout_secs: args.timeout,
        max_output_bytes: MAX_OUTPUT_BYTES,
        max_tests: args.max_tests,
    };

    let report = run_verify(&workspace, &session.graph, &config).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", format_human_summary(&report));
    }
    Ok(report.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct TestCli {
        #[arg(short, long, global = true, default_value = ".")]
        workspace: PathBuf,
        #[command(flatten)]
        verify: VerifyArgs,
    }

    #[test]
    fn test_verify_args_parse_and_scope_resolution() {
        let cli = TestCli::try_parse_from([
            "verify",
            "--workspace",
            "repo",
            "--base",
            "main",
            "--head",
            "HEAD",
            "--dry-run",
            "--fail-on-unverified",
            "--timeout",
            "60",
            "--max-tests",
            "25",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.workspace, PathBuf::from("repo"));
        assert!(cli.verify.dry_run);
        assert!(cli.verify.fail_on_unverified);
        assert_eq!(cli.verify.timeout, 60);
        assert_eq!(cli.verify.max_tests, Some(25));
        assert!(cli.verify.json);
        assert_eq!(
            cli.verify.resolve_scope().unwrap(),
            GitScope::Range {
                base: "main".to_string(),
                head: "HEAD".to_string(),
                two_dot: false,
            }
        );

        let staged = TestCli::try_parse_from(["verify", "--staged"]).unwrap();
        assert_eq!(staged.verify.resolve_scope().unwrap(), GitScope::Staged);
    }
}

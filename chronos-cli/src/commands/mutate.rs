//! `chronos mutate --changed` — CST-aware `OnceLock` Super-Mutant gate.
//!
//! Opens the workspace read-only via `WorkspaceSession::open(..., true)` so hydrated
//! SQLite `v4` `file_coverage` (when present) is loaded without modifying `graph.db`,
//! falling back cleanly to pure in-memory indexing on missing or older DBs.

use anyhow::{bail, Result};
use chronos_core::{
    mutation::{
        arena::{MUTATION_SCORE_THRESHOLD, MUTATION_SCORE_THRESHOLD_STRICT},
        run_changed_mutation, ChangedMutationConfig,
    },
    session::WorkspaceSession,
    verify::GitScope,
};
use clap::Args;
use std::path::PathBuf;

const DEFAULT_MAX_FILES: usize = 50_000;

/// CLI arguments for `chronos mutate` (`--workspace` is provided globally on `Cli`).
#[derive(Debug, Clone, Args)]
pub struct MutateArgs {
    /// Mutate strictly changed non-test hunks from git diff
    #[arg(long)]
    pub changed: bool,
    /// Base git ref for 3-dot merge-base comparison
    #[arg(long)]
    pub base: Option<String>,
    /// Head git ref for 3-dot comparison (defaults to HEAD when --base is set)
    #[arg(long)]
    pub head: Option<String>,
    /// Mutate staged index changes against HEAD
    #[arg(long)]
    pub staged: bool,
    /// Minimum effective mutation score threshold in [0.0, 1.0] (default: 0.80, or 0.90 with --strict)
    #[arg(long)]
    pub threshold: Option<f32>,
    /// Use strict 0.90 effective mutation score threshold
    #[arg(long)]
    pub strict: bool,
    /// Plan changed-hunk mutants and commands without copying sandboxes, building, or running tests
    #[arg(long)]
    pub dry_run: bool,
    /// Exit with code 2 when status is `unverified` (default advisory exit code is 0)
    #[arg(long)]
    pub fail_on_unverified: bool,
    /// Maximum concurrent mutant test runner processes
    #[arg(long, default_value_t = 4)]
    pub max_concurrency: usize,
    /// Optional cap on selected tests (omitted = uncapped Tier-1 graph selection)
    #[arg(long)]
    pub max_tests: Option<usize>,
    /// Output structured JSON report including `_meta.provenance`, `coverage`, and `residual_unknowns`
    #[arg(long)]
    pub json: bool,
}

impl MutateArgs {
    pub fn resolve_scope(&self) -> Result<GitScope> {
        GitScope::resolve_cli(
            self.staged,
            None,
            None,
            self.base.clone(),
            self.head.clone(),
        )
    }

    pub fn resolve_threshold(&self) -> Result<f32> {
        let t = match self.threshold {
            Some(v) => v,
            None if self.strict => MUTATION_SCORE_THRESHOLD_STRICT,
            None => MUTATION_SCORE_THRESHOLD,
        };
        if !t.is_finite() || !(0.0..=1.0).contains(&t) {
            bail!("Invalid --threshold '{t}'; expected a finite value in 0.0..=1.0");
        }
        Ok(t)
    }
}

/// Execute `chronos mutate --changed` and return exit code `0`, `1`, or `2`.
pub async fn run(workspace: PathBuf, args: MutateArgs) -> Result<i32> {
    if !args.changed {
        bail!("Missing required flag: --changed (e.g., `chronos mutate --changed --dry-run --json`)");
    }
    let scope = args.resolve_scope()?;
    let threshold = args.resolve_threshold()?;

    let mut session = WorkspaceSession::open(workspace.clone(), true)?;
    session.ensure_indexed(None, DEFAULT_MAX_FILES)?;

    let config = ChangedMutationConfig {
        scope,
        threshold,
        dry_run: args.dry_run,
        fail_on_unverified: args.fail_on_unverified,
        max_concurrency: args.max_concurrency.max(1),
        max_tests: args.max_tests,
        readonly: false,
    };

    let report = run_changed_mutation(&workspace, &session.graph, &config).await?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!("{}", report.format_human_summary());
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
        mutate: MutateArgs,
    }

    #[test]
    fn test_mutate_args_parse_and_validate() {
        let cli = TestCli::try_parse_from([
            "mutate",
            "--workspace",
            "repo",
            "--changed",
            "--base",
            "main",
            "--head",
            "HEAD",
            "--strict",
            "--dry-run",
            "--fail-on-unverified",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.workspace, PathBuf::from("repo"));
        assert!(cli.mutate.changed);
        assert!(cli.mutate.dry_run);
        assert!(cli.mutate.fail_on_unverified);
        assert!(cli.mutate.json);
        assert!((cli.mutate.resolve_threshold().unwrap() - 0.90).abs() < 1e-6);
        assert_eq!(
            cli.mutate.resolve_scope().unwrap(),
            GitScope::Range {
                base: "main".to_string(),
                head: "HEAD".to_string(),
                two_dot: false,
            }
        );

        let bad = TestCli::try_parse_from(["mutate", "--changed", "--threshold", "1.5"]).unwrap();
        assert!(bad.mutate.resolve_threshold().is_err());

        let staged = TestCli::try_parse_from(["mutate", "--changed", "--staged"]).unwrap();
        assert_eq!(staged.mutate.resolve_scope().unwrap(), GitScope::Staged);
    }
}

//! `chronos check` — Full-repo or diff-scoped `chronos.toml` architecture governance gate.
//!
//! Opens the workspace read-only via `WorkspaceSession::open(..., true)` so SQLite `v4`
//! `file_imports` and `file_coverage` (with `content_hash` freshness) are loaded without
//! modifying `.chronos/graph.db`, falling back transparently to in-memory on v3/missing DBs.

use anyhow::Result;
use chronos_core::{
    blast_radius::{
        coverage::CoverageReport,
        diff_report_policy::{build_policy_sarif_payload, format_policy_text},
        sarif::export_sarif,
    },
    policy::{evaluate_policy, evaluate_policy_for_files, load_policy, PolicyMode, PolicyReport},
    session::WorkspaceSession,
    verify::{collect_git_scope, GitScope, ProvenanceMeta, VerifyMeta},
};
use clap::Args;
use serde::Serialize;
use std::collections::HashSet;
use std::path::PathBuf;

const DEFAULT_MAX_FILES: usize = 50_000;

/// Output format for `chronos check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFormat {
    Text,
    Json,
    Sarif,
}

impl CheckFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "txt" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "sarif" => Ok(Self::Sarif),
            other => anyhow::bail!(
                "Invalid --format '{}'. Expected one of: text, json, sarif",
                other
            ),
        }
    }
}

/// CLI arguments for `chronos check` (`--workspace` is inherited from global `Cli`).
#[derive(Debug, Clone, Args)]
pub struct CheckArgs {
    /// Explicit path to a chronos.toml policy file inside the workspace
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Evaluate only files changed in the git scope
    #[arg(long)]
    pub changed: bool,
    /// Base git ref for 3-dot merge-base comparison (implies --changed)
    #[arg(long)]
    pub base: Option<String>,
    /// Head git ref for 3-dot comparison (defaults to HEAD when --base is set)
    #[arg(long)]
    pub head: Option<String>,
    /// Evaluate staged index changes against HEAD (implies --changed)
    #[arg(long)]
    pub staged: bool,
    /// Output format: text | json | sarif
    #[arg(long, default_value = "text")]
    pub format: String,
    /// Enforce CI exit code 1 when error_count > 0 (unless policy mode is advisory)
    #[arg(long)]
    pub ci: bool,
    /// Alias for --format json
    #[arg(long)]
    pub json: bool,
    /// Maximum supported source files to index across workspace
    #[arg(long, default_value_t = DEFAULT_MAX_FILES)]
    pub max_files: usize,
}

/// JSON envelope emitted by `chronos check --json` / `--format json`.
#[derive(Debug, Serialize)]
pub struct CheckJsonReport {
    #[serde(rename = "_meta")]
    pub meta: VerifyMeta,
    pub policy_loaded: bool,
    pub policy_path: Option<String>,
    pub mode: String,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_spec: Option<String>,
    pub evaluated_files: usize,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub gate_blocked: bool,
    pub exit_code: i32,
    pub violations: Vec<chronos_core::policy::PolicyViolation>,
    pub coverage: CoverageReport,
    pub residual_unknowns: Vec<String>,
}

fn push_unique(target: &mut Vec<String>, items: impl IntoIterator<Item = String>) {
    for item in items {
        if !target.contains(&item) {
            target.push(item);
        }
    }
}

/// Execute `chronos check` and return exit code (`0` pass, `1` blocking `--ci` failure).
/// Config/argument/parse errors return `Err`, which `main.rs` maps to exit code `2`.
pub fn run(workspace: PathBuf, args: CheckArgs) -> Result<i32> {
    let format = if args.json {
        CheckFormat::Json
    } else {
        CheckFormat::parse(&args.format)?
    };
    let use_changed =
        args.changed || args.staged || args.base.is_some() || args.head.is_some();

    // Fail closed immediately on malformed chronos.toml or missing explicit --config.
    let loaded_policy = load_policy(&workspace, args.config.as_deref())?;

    let mut session = WorkspaceSession::open(workspace.clone(), true)?;
    session.ensure_indexed(None, args.max_files)?;

    let (coverage, mut residual_unknowns, _uncertainty) =
        CoverageReport::from_graph(&session.graph);
    let mut diff_spec: Option<String> = None;
    let mut merge_base: Option<String> = None;

    let (scope_label, policy_report): (&str, PolicyReport) = if use_changed {
        let git_scope = GitScope::resolve_cli(
            args.staged,
            None,
            None,
            args.base.clone(),
            args.head.clone(),
        )?;
        let scoped = collect_git_scope(&workspace, &git_scope)?;
        diff_spec = Some(scoped.diff_spec.clone());
        merge_base = scoped.merge_base.clone();
        push_unique(&mut residual_unknowns, scoped.warnings);
        push_unique(&mut residual_unknowns, scoped.residual_unknowns);

        let mut changed_files: HashSet<String> = HashSet::new();
        for cf in &scoped.files {
            if let Some(p) = cf.primary_rel_path() {
                let norm = p.trim_start_matches("./").replace('\\', "/");
                if !norm.is_empty() {
                    changed_files.insert(norm);
                }
            }
        }
        let rep = evaluate_policy_for_files(&session.graph, &loaded_policy, &changed_files)?;
        ("changed", rep)
    } else {
        ("full", evaluate_policy(&session.graph, &loaded_policy)?)
    };

    push_unique(
        &mut residual_unknowns,
        policy_report.residual_unknowns.clone(),
    );

    if !loaded_policy.policy_loaded {
        push_unique(
            &mut residual_unknowns,
            ["No chronos.toml found at workspace root; 0 policy rules evaluated".to_string()],
        );
    }

    let gate_blocked = args.ci
        && loaded_policy.policy_loaded
        && loaded_policy.mode() != PolicyMode::Advisory
        && policy_report.error_count > 0;
    let exit_code = if gate_blocked { 1 } else { 0 };

    match format {
        CheckFormat::Json => {
            let out = CheckJsonReport {
                meta: VerifyMeta {
                    provenance: ProvenanceMeta {
                        untrusted_content: true,
                        source: "chronos-check".to_string(),
                    },
                },
                policy_loaded: policy_report.policy_loaded,
                policy_path: policy_report.policy_path,
                mode: policy_report.mode.as_str().to_string(),
                scope: scope_label.to_string(),
                diff_spec,
                evaluated_files: policy_report.evaluated_files,
                error_count: policy_report.error_count,
                warning_count: policy_report.warning_count,
                info_count: policy_report.info_count,
                gate_blocked,
                exit_code,
                violations: policy_report.violations,
                coverage,
                residual_unknowns,
            };
            println!("{}", serde_json::to_string_pretty(&out)?);
        }
        CheckFormat::Sarif => {
            let ws_str = workspace.to_string_lossy();
            let spec = diff_spec.as_deref().unwrap_or("full-repo");
            let sarif_payload = build_policy_sarif_payload(
                &ws_str,
                spec,
                merge_base,
                &policy_report,
                coverage,
                residual_unknowns,
                gate_blocked,
                exit_code,
            );
            println!("{}", export_sarif(&sarif_payload));
        }
        CheckFormat::Text => {
            let status = if gate_blocked {
                "BLOCKED"
            } else if !policy_report.policy_loaded {
                "NO POLICY"
            } else if policy_report.error_count > 0 {
                "ERRORS (NON-BLOCKING)"
            } else {
                "PASSED"
            };
            println!(
                "CHRONOS CHECK — {} [scope={}, mode={}, files={}, errors={}, warnings={}, info={}]",
                status,
                scope_label,
                policy_report.mode.as_str(),
                policy_report.evaluated_files,
                policy_report.error_count,
                policy_report.warning_count,
                policy_report.info_count,
            );
            let body = format_policy_text(&policy_report.violations);
            if !body.is_empty() {
                print!("{body}");
            }
            if !residual_unknowns.is_empty() {
                println!("Residual unknowns:");
                for u in residual_unknowns.iter().take(8) {
                    println!("  - {u}");
                }
            }
        }
    }

    Ok(exit_code)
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
        check: CheckArgs,
    }

    #[test]
    fn test_check_args_and_format_parse() {
        let cli = TestCli::try_parse_from([
            "check",
            "--workspace",
            "repo",
            "--config",
            "chronos.toml",
            "--changed",
            "--base",
            "main",
            "--head",
            "HEAD",
            "--format",
            "sarif",
            "--ci",
        ])
        .unwrap();
        assert_eq!(cli.check.config, Some(PathBuf::from("chronos.toml")));
        assert!(cli.check.changed && cli.check.ci);
        assert_eq!(
            CheckFormat::parse(&cli.check.format).unwrap(),
            CheckFormat::Sarif
        );
        assert!(CheckFormat::parse("xml").is_err());
    }
}

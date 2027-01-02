//! `chronos coverage <file>` — Hydrate freshness-checked runtime coverage into SQLite `v4`.
//!
//! Supports `lcov`, `llvm-cov` JSON, `cobertura` XML (hard-rejecting `<!DOCTYPE`/`<!ENTITY`),
//! and `istanbul` JSON (`coverage-final.json`) with `--format auto` sniffing and `--strip-prefix`.

use anyhow::Result;
use chronos_core::{
    blast_radius::coverage::CoverageReport,
    coverage::CoverageFormat,
    session::WorkspaceSession,
    verify::{ProvenanceMeta, VerifyMeta},
};
use clap::Args;
use serde::Serialize;
use std::path::PathBuf;

const DEFAULT_MAX_FILES: usize = 50_000;

/// CLI arguments for `chronos coverage` (`--workspace` is inherited from global `Cli`).
#[derive(Debug, Clone, Args)]
pub struct CoverageArgs {
    /// Path to coverage report (lcov.info, llvm-cov JSON, cobertura XML, or istanbul JSON)
    pub file: PathBuf,
    /// Coverage report format: auto | lcov | llvm-cov | cobertura | istanbul
    #[arg(long, default_value = "auto")]
    pub format: String,
    /// Optional CI build prefix stripped from reported file paths before matching
    #[arg(long)]
    pub strip_prefix: Option<String>,
    /// Output structured JSON including `_meta.provenance`, `coverage`, and `residual_unknowns`
    #[arg(long)]
    pub json: bool,
    /// Maximum supported source files to index before hydration
    #[arg(long, default_value_t = DEFAULT_MAX_FILES)]
    pub max_files: usize,
}

/// JSON envelope returned by `chronos coverage --json`.
#[derive(Debug, Serialize)]
pub struct CoverageJsonReport {
    #[serde(rename = "_meta")]
    pub meta: VerifyMeta,
    pub format: String,
    pub files_in_report: usize,
    pub files_matched: usize,
    pub files_unmatched: usize,
    pub files_ambiguous: usize,
    pub nodes_updated: usize,
    pub persisted_to_store: bool,
    pub coverage_completeness: String,
    pub coverage: CoverageReport,
    pub residual_unknowns: Vec<String>,
}

fn parse_format_arg(raw: &str) -> Result<Option<CoverageFormat>> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Ok(None),
        other => Ok(Some(CoverageFormat::parse(other)?)),
    }
}

/// Execute `chronos coverage <file>` and persist freshness-stamped hits into SQLite `v4`.
pub fn run(workspace: PathBuf, args: CoverageArgs) -> Result<i32> {
    let explicit_format = parse_format_arg(&args.format)?;
    let abs_file = if args.file.is_absolute() {
        args.file.clone()
    } else {
        workspace.join(&args.file)
    };

    let mut session = WorkspaceSession::open(workspace, false)?;
    session.ensure_indexed(None, args.max_files)?;
    let hydration = session.hydrate_coverage(
        &abs_file,
        explicit_format,
        args.strip_prefix.as_deref(),
    )?;

    let (coverage, cov_unknowns, _uncertainty) = CoverageReport::from_graph(&session.graph);
    let mut residual_unknowns = hydration.residual_unknowns;
    for u in cov_unknowns {
        if !residual_unknowns.contains(&u) {
            residual_unknowns.push(u);
        }
    }

    if args.json {
        let out = CoverageJsonReport {
            meta: VerifyMeta {
                provenance: ProvenanceMeta {
                    untrusted_content: true,
                    source: "chronos-coverage".to_string(),
                },
            },
            format: hydration.format.as_str().to_string(),
            files_in_report: hydration.files_in_report,
            files_matched: hydration.files_matched,
            files_unmatched: hydration.files_unmatched,
            files_ambiguous: hydration.files_ambiguous,
            nodes_updated: hydration.nodes_updated,
            persisted_to_store: hydration.persisted_to_store,
            coverage_completeness: hydration.coverage_completeness,
            coverage,
            residual_unknowns,
        };
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "CHRONOS COVERAGE — format={} matched={}/{} unmatched={} ambiguous={} nodes_updated={} persisted={} completeness={}",
            hydration.format.as_str(),
            hydration.files_matched,
            hydration.files_in_report,
            hydration.files_unmatched,
            hydration.files_ambiguous,
            hydration.nodes_updated,
            hydration.persisted_to_store,
            hydration.coverage_completeness,
        );
        if !residual_unknowns.is_empty() {
            println!("Residual unknowns:");
            for u in residual_unknowns.iter().take(8) {
                println!("  - {u}");
            }
        }
    }

    Ok(0)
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
        coverage: CoverageArgs,
    }

    #[test]
    fn test_coverage_args_and_format_parse() {
        let cli = TestCli::try_parse_from([
            "coverage",
            "lcov.info",
            "--format",
            "lcov",
            "--strip-prefix",
            "/github/workspace/",
            "--json",
        ])
        .unwrap();
        assert_eq!(cli.coverage.file, PathBuf::from("lcov.info"));
        assert_eq!(cli.coverage.strip_prefix.as_deref(), Some("/github/workspace/"));
        assert!(cli.coverage.json);
        assert_eq!(parse_format_arg("auto").unwrap(), None);
        assert_eq!(
            parse_format_arg("cobertura").unwrap(),
            Some(CoverageFormat::Cobertura)
        );
        assert!(parse_format_arg("clover").is_err());
    }
}

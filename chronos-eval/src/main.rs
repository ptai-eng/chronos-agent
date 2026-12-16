use anyhow::{Context, Result};
use chronos_eval::{
    chronos_side::extract_chronos_calls,
    metrics::evaluate,
    scip_oracle::load_oracle_from_scip_file,
};
use clap::Parser;
use std::fs;
use std::path::PathBuf;

/// Evaluate CHRONOS-AGENT static call-graph precision & internal recall against a SCIP oracle.
#[derive(Debug, Parser)]
#[command(name = "chronos-eval", version, about)]
struct Cli {
    /// Workspace root directory to index with CHRONOS-AGENT
    #[arg(long, default_value = ".")]
    workspace: PathBuf,

    /// Path to the SCIP protobuf index file (e.g., index.scip from `rust-analyzer scip .`)
    #[arg(long, default_value = "index.scip")]
    scip: PathBuf,

    /// Optional output path to write the JSON evaluation report
    #[arg(long)]
    json: Option<PathBuf>,

    /// Maximum number of source files to index with CHRONOS
    #[arg(long, default_value_t = 50_000)]
    max_files: usize,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let workspace = cli
        .workspace
        .canonicalize()
        .unwrap_or_else(|_| cli.workspace.clone());

    let oracle = load_oracle_from_scip_file(&cli.scip, &workspace)?;
    let chronos = extract_chronos_calls(&workspace, cli.max_files)?;

    let workspace_label = workspace
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(".")
        .to_string();
    let scip_label = cli
        .scip
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("index.scip")
        .to_string();

    let report = evaluate(&workspace_label, &scip_label, &oracle, &chronos);

    if let Some(out_path) = &cli.json {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create output directory {}", parent.display())
                })?;
            }
        }
        let payload = serde_json::to_string_pretty(&report)?;
        fs::write(out_path, format!("{payload}\n"))
            .with_context(|| format!("Failed to write report to {}", out_path.display()))?;
    }

    eprintln!(
        "chronos-eval [{}] Precision: {:.2}% ({}/{}) | Internal Recall: {:.2}% ({}/{}) | Unverifiable: {} | Homonym False: {} ({:.1}%)",
        report.workspace,
        report.metrics.precision * 100.0,
        report.metrics.matched_chronos_edges,
        report.metrics.verifiable_chronos_edges,
        report.metrics.internal_recall * 100.0,
        report.metrics.matched_oracle_calls,
        report.metrics.total_oracle_calls,
        report.metrics.unverifiable_chronos_edges,
        report.metrics.homonym_false_edges,
        report.metrics.homonym_false_edge_share * 100.0,
    );
    if !report.top_20_false_edge_callees.is_empty() {
        eprintln!("Top false-edge callees:");
        for item in report.top_20_false_edge_callees.iter().take(10) {
            eprintln!(
                "  - {:<24} false={} homonym={} targets={}",
                item.callee_name,
                item.false_edges,
                item.homonym_false_edges,
                item.chronos_target_files.join(", ")
            );
        }
    }

    if cli.json.is_none() {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }

    Ok(())
}

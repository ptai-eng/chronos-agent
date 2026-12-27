//! `chronos index` — Streaming parallel 5D workspace indexer & SCIP overlay entrypoint.

use anyhow::Result;
use chronos_core::{
    indexer::IndexOptions,
    session::WorkspaceSession,
};
use serde_json::json;
use std::path::PathBuf;

#[allow(clippy::too_many_arguments)]
pub fn run(
    workspace: PathBuf,
    scip: Vec<PathBuf>,
    force: bool,
    max_files: usize,
    max_file_bytes: u64,
    threads: Option<usize>,
    no_git: bool,
    json_out: bool,
) -> Result<()> {
    let mut session = WorkspaceSession::open(workspace, false)?;
    let opts = IndexOptions {
        scope: None,
        explicit_files: Vec::new(),
        force,
        max_files,
        max_file_bytes,
        threads,
        no_git,
    };

    let report = session.index_workspace(&opts)?;

    if !scip.is_empty() {
        apply_scip_overlay_hook(&scip)?;
    }

    if json_out {
        let payload = json!({
            "status": "ok",
            "workspace": session.workspace_root.display().to_string(),
            "files_scanned": report.files_scanned,
            "files_reparsed": report.files_reparsed,
            "unchanged_files": report.unchanged_files,
            "files_deleted": report.files_deleted,
            "files_skipped_oversized": report.files_skipped_oversized,
            "total_nodes": report.total_nodes,
            "total_edges": report.total_edges,
            "git_co_change_edges": report.git_co_change_edges,
            "git_cochange_skipped_cached": report.git_cochange_skipped_cached,
            "peak_rss_bytes": report.peak_rss_bytes,
            "timings": report.timings,
            "residual_unknowns": report.residual_unknowns,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        let peak_mb = report.peak_rss_bytes as f64 / (1024.0 * 1024.0);
        println!(
            "CHRONOS Index complete ({} ms) — {} files ({} reparsed, {} cached, {} deleted, {} oversized skipped)",
            report.timings.total_ms,
            report.files_scanned,
            report.files_reparsed,
            report.unchanged_files,
            report.files_deleted,
            report.files_skipped_oversized,
        );
        println!(
            "  Graph: {} nodes, {} edges, {} git co-change edges (git cache hit: {})",
            report.total_nodes,
            report.total_edges,
            report.git_co_change_edges,
            report.git_cochange_skipped_cached,
        );
        println!(
            "  Stages: discovery={}ms stat={}ms parse={}ms resolve={}ms git={}ms persist={}ms | Peak RSS: {:.1} MiB ({} bytes)",
            report.timings.discovery_ms,
            report.timings.stat_filter_ms,
            report.timings.parse_ms,
            report.timings.resolve_ms,
            report.timings.git_cochange_ms,
            report.timings.persist_ms,
            peak_mb,
            report.peak_rss_bytes,
        );
        if !report.residual_unknowns.is_empty() {
            println!("  Residual unknowns ({}):", report.residual_unknowns.len());
            for item in &report.residual_unknowns {
                println!("    - {item}");
            }
        }
    }

    Ok(())
}

/// Placeholder hook wired to `chronos_core::scip::ingest::ingest_scip_files` once T8 merges
/// and declares the `scip` Cargo feature on `chronos-cli`.
fn apply_scip_overlay_hook(scip_files: &[PathBuf]) -> Result<()> {
    anyhow::bail!(
        "SCIP overlay ingest (`--scip`, {} file(s)) requires the `scip` feature \
         (T8 `chronos_core::scip::ingest::ingest_scip_files` integration; rebuild with `--features scip`).",
        scip_files.len()
    )
}

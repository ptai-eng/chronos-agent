//! # `chronos export` — Single-File Offline HTML Architecture Exporter
//!
//! Exports a zero-CDN, strict-CSP, `< 2 MB` interactive HTML5/SVG architecture
//! map of the workspace without creating or locking persistent `.chronos/` state.

use anyhow::{Context, Result};
use chronos_core::{
    blast_radius::html_report::generate_architecture_html,
    session::WorkspaceSession,
};
use std::path::{Path, PathBuf};

/// Run `chronos export --html [-o <PATH>] [--path <SUBDIR>] [--max-files <N>]`.
pub fn run(
    workspace: &Path,
    html: bool,
    output: Option<PathBuf>,
    path: Option<PathBuf>,
    max_files: usize,
) -> Result<()> {
    if !html {
        anyhow::bail!("Specify an export format flag (currently supported: --html)");
    }

    let target_root = match path {
        Some(ref sub) if sub.is_absolute() => sub.clone(),
        Some(ref sub) => workspace.join(sub),
        None => workspace.to_path_buf(),
    };

    let mut session = WorkspaceSession::open_in_memory(target_root.clone(), true);
    session.ensure_indexed(None, max_files)?;

    let title = target_root
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("CHRONOS Workspace");

    let rendered = generate_architecture_html(&session.graph, &target_root, title);

    if let Some(out_path) = output {
        if let Some(parent) = out_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("Failed to create output directory {}", parent.display())
                })?;
            }
        }
        std::fs::write(&out_path, &rendered)
            .with_context(|| format!("Failed to write HTML export {}", out_path.display()))?;
        eprintln!(
            "✅ Exported offline HTML architecture report ({} bytes, {} nodes, {} edges) -> {}",
            rendered.len(),
            session.graph.node_count(),
            session.graph.edge_count(),
            out_path.display()
        );
    } else {
        print!("{rendered}");
    }

    Ok(())
}

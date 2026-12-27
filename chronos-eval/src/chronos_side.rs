use crate::paths::{normalize_rel_path, short_symbol_name};
use anyhow::{Context, Result};
use chronos_core::graph::schema::{EdgeKind, NodeKind};
use chronos_core::scip::ingest::{ingest_scip_files, ScipIngestOptions, ScipIngestReport};
use chronos_core::session::WorkspaceSession;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// A statically resolved CHRONOS `Calls` edge targeting a callable node (1-based lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChronosCall {
    pub file: String,
    pub line: usize,
    pub caller_name: String,
    pub callee_name: String,
    pub callee_short_name: String,
    pub callee_file: String,
    pub callee_start_line: usize,
    pub callee_end_line: usize,
}

/// Summary of all CHRONOS call-graph edges and file coverage extracted from an in-memory index.
#[derive(Debug, Clone, Default)]
pub struct ChronosSideReport {
    pub calls: Vec<ChronosCall>,
    pub chronos_files: BTreeSet<String>,
    pub total_nodes: usize,
    pub total_edges: usize,
    pub resolved_call_sites: usize,
    pub unresolved_call_sites: usize,
    pub ast_call_edges: usize,
    pub scip_call_edges: usize,
    pub lsp_call_edges: usize,
    pub scip_ingest: Option<ScipIngestReport>,
}

/// Index `workspace_root` in pure in-memory AST-only mode and collect `Calls` edges
/// targeting callable nodes (`Function`, `ApiRoute`, `TestCase`).
pub fn extract_chronos_calls(workspace_root: &Path, max_files: usize) -> Result<ChronosSideReport> {
    extract_chronos_calls_with_scip(workspace_root, max_files, &[], None)
}

/// Index `workspace_root` in pure in-memory mode and optionally overlay one or more `.scip`
/// files before collecting `Calls` edges (`AST-only` when `scip_files` is empty, `AST+SCIP` otherwise).
pub fn extract_chronos_calls_with_scip(
    workspace_root: &Path,
    max_files: usize,
    scip_files: &[PathBuf],
    project_root_prefix: Option<&str>,
) -> Result<ChronosSideReport> {
    let mut session = WorkspaceSession::open_in_memory(workspace_root.to_path_buf(), true);
    let _stats = session.ensure_indexed(None, max_files)?;

    let scip_ingest = if !scip_files.is_empty() {
        let root = session.workspace_root.clone();
        let opts = ScipIngestOptions {
            project_root_prefix: project_root_prefix.map(str::to_string),
            ..Default::default()
        };
        let report = ingest_scip_files(&mut session.graph, None, &root, scip_files, &opts)
            .context("Failed to ingest SCIP overlay into CHRONOS graph")?;
        Some(report)
    } else {
        None
    };

    let graph = session.graph();
    let root = &session.workspace_root;

    let mut chronos_files: BTreeSet<String> = BTreeSet::new();
    for node in graph.all_nodes() {
        let rel = normalize_rel_path(root, &node.location.file);
        if !rel.is_empty() {
            chronos_files.insert(rel);
        }
    }

    let mut calls: Vec<ChronosCall> = Vec::new();
    for (src_id, dst_id, edge) in graph.all_edges() {
        if edge.kind != EdgeKind::Calls {
            continue;
        }
        let call_lines = edge.all_call_site_lines();
        if call_lines.is_empty() {
            continue;
        }
        let Some(src) = graph.get_node(&src_id) else {
            continue;
        };
        let Some(dst) = graph.get_node(&dst_id) else {
            continue;
        };
        if !matches!(
            dst.kind,
            NodeKind::Function | NodeKind::ApiRoute | NodeKind::TestCase
        ) {
            continue;
        }

        let caller_file = normalize_rel_path(root, &src.location.file);
        let callee_file = normalize_rel_path(root, &dst.location.file);
        let start_line = dst.location.start_line;
        let end_line = dst.location.end_line.max(start_line);
        let callee_short_name = short_symbol_name(&dst.name);

        for call_line in call_lines {
            calls.push(ChronosCall {
                file: caller_file.clone(),
                line: call_line,
                caller_name: src.name.clone(),
                callee_name: dst.name.clone(),
                callee_short_name: callee_short_name.clone(),
                callee_file: callee_file.clone(),
                callee_start_line: start_line,
                callee_end_line: end_line,
            });
        }
    }

    let (ast_call_edges, scip_call_edges, lsp_call_edges) = graph.edge_provenance_counts();

    Ok(ChronosSideReport {
        calls,
        chronos_files,
        total_nodes: graph.node_count(),
        total_edges: graph.edge_count(),
        resolved_call_sites: graph.resolved_call_sites,
        unresolved_call_sites: graph.unresolved_call_sites,
        ast_call_edges,
        scip_call_edges,
        lsp_call_edges,
        scip_ingest,
    })
}

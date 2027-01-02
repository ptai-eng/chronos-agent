//! Policy & freshness-verified coverage hooks for `chronos diff` (`diff_audit.rs`).
//!
//! Extracted to keep `diff_audit.rs` under the ADR-005 `< 800` LOC ceiling.

use anyhow::Result;
use chronos_core::{
    coverage::fresh_file_coverage_record,
    graph::schema::{ChronosGraph, NodeId},
    policy::{evaluate_policy_for_files, LoadedPolicy, PolicyMode, PolicyViolation},
    session::WorkspaceSession,
};
use std::collections::HashSet;
use std::path::Path;

/// Hydrate optional `--coverage <path>` read-only (in-memory) onto the diff session.
pub(super) fn hydrate_diff_coverage(
    session: &mut WorkspaceSession,
    workspace: &Path,
    coverage_path: Option<&Path>,
    strip_prefix: Option<&str>,
) -> Result<Vec<String>> {
    let Some(raw_path) = coverage_path else {
        return Ok(Vec::new());
    };
    let abs = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        workspace.join(raw_path)
    };
    let report = session.hydrate_coverage(&abs, None, strip_prefix)?;
    Ok(report.residual_unknowns)
}

/// Look up a changed symbol's `line_coverage_pct` strictly when the owning file's coverage
/// record passes `content_hash == live_xxhash64`. Never treats stale/unhydrated files as `0%`;
/// records a deduplicated `residual_unknown` when persisted coverage is stale.
pub(super) fn resolve_symbol_fresh_coverage(
    graph: &ChronosGraph,
    workspace: &Path,
    rel_file: &str,
    node_id: &NodeId,
    stale_files_reported: &mut HashSet<String>,
    residual_unknowns: &mut Vec<String>,
) -> Option<f32> {
    let rec = graph.file_coverage_record(rel_file)?;
    if fresh_file_coverage_record(graph, workspace, rel_file).is_none() {
        if stale_files_reported.insert(rel_file.to_string()) {
            let reason = if rec.content_hash.trim().is_empty() {
                "empty content_hash"
            } else {
                "content hash mismatch"
            };
            let msg = format!(
                "Stale coverage for '{rel_file}' ignored ({reason}); re-run chronos coverage"
            );
            if !residual_unknowns.contains(&msg) {
                residual_unknowns.push(msg);
            }
        }
        return None;
    }
    graph
        .get_node(node_id)
        .and_then(|n| n.coverage.as_ref())
        .and_then(|c| c.line_coverage_pct)
}

/// Evaluate loaded `chronos.toml` rules over the changed file set of a PR diff.
/// Returns `(violations, residual_unknowns, policy_blocked)`.
pub(super) fn evaluate_diff_policy(
    graph: &ChronosGraph,
    policy: &LoadedPolicy,
    changed_files: &HashSet<String>,
) -> Result<(Vec<PolicyViolation>, Vec<String>, bool)> {
    if !policy.policy_loaded {
        return Ok((Vec::new(), Vec::new(), false));
    }
    let report = evaluate_policy_for_files(graph, policy, changed_files)?;
    let blocked = policy.mode() != PolicyMode::Advisory && report.has_errors();
    Ok((report.violations, report.residual_unknowns, blocked))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chronos_core::graph::schema::{
        ChronosNode, FileCoverageRecord, NodeCoverageSnapshot, NodeKind, SourceLocation,
    };
    use chronos_core::graph::store::compute_file_xxhash64;
    use tempfile::TempDir;

    #[test]
    fn test_resolve_symbol_fresh_coverage_ignores_stale_and_unhydrated() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("src/a.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "pub fn foo() -> i32 { 1 }\n").unwrap();
        let live_hash = compute_file_xxhash64(&file).unwrap();

        let mut graph = ChronosGraph::with_workspace_root(dir.path().to_path_buf());
        let id = NodeId::new("src/a.rs", "foo", &NodeKind::Function);
        let mut node = ChronosNode::new(
            id.clone(),
            NodeKind::Function,
            "foo",
            "foo",
            SourceLocation::lines("src/a.rs", 1, 1),
        );
        node.coverage = Some(NodeCoverageSnapshot {
            line_coverage_pct: Some(0.0),
            covered_lines: 0,
            coverable_lines: 1,
            branch_coverage_pct: None,
        });
        graph.add_node(node);

        // 1. Unhydrated => None, 0 residual unknowns
        let mut stale = HashSet::new();
        let mut unknowns = Vec::new();
        assert_eq!(
            resolve_symbol_fresh_coverage(&graph, dir.path(), "src/a.rs", &id, &mut stale, &mut unknowns),
            None
        );
        assert!(unknowns.is_empty());

        // 2. Stale hash => None + deduplicated residual_unknown
        graph.set_file_coverage(FileCoverageRecord {
            file: "src/a.rs".into(),
            format: "lcov".into(),
            content_hash: "deadbeef".into(),
            lines_found: 1,
            lines_hit: 0,
            branches_found: 0,
            branches_hit: 0,
            covered_lines: vec![],
            uncovered_lines: vec![1],
            hydrated_at: "2027-01-02T00:00:00Z".into(),
        });
        assert_eq!(
            resolve_symbol_fresh_coverage(&graph, dir.path(), "src/a.rs", &id, &mut stale, &mut unknowns),
            None
        );
        assert_eq!(unknowns.len(), 1);
        assert!(unknowns[0].contains("Stale coverage"));

        // 3. Fresh matching hash => Some(0.0)
        graph.set_file_coverage(FileCoverageRecord {
            file: "src/a.rs".into(),
            format: "lcov".into(),
            content_hash: live_hash,
            lines_found: 1,
            lines_hit: 0,
            branches_found: 0,
            branches_hit: 0,
            covered_lines: vec![],
            uncovered_lines: vec![1],
            hydrated_at: "2027-01-02T00:00:00Z".into(),
        });
        assert_eq!(
            resolve_symbol_fresh_coverage(&graph, dir.path(), "src/a.rs", &id, &mut stale, &mut unknowns),
            Some(0.0)
        );
    }
}

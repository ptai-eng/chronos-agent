//! Freshness-checked line-to-symbol coverage mapper and `xxHash64` validators.
//!
//! Maps parsed per-file `line_hits` over each non-file node's `[start_line..=end_line]`
//! to produce `NodeCoverageSnapshot` values matching SQLite `v4` `nodes` columns 1:1.

use chrono::Utc;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use crate::ast::atomic_writer::meta_is_symlink_or_reparse;
use crate::graph::schema::{
    ChronosGraph, FileCoverageRecord, NodeCoverageSnapshot, NodeId, NodeKind,
};
use crate::graph::store::compute_file_xxhash64;

use super::path_match::{MatchOutcome, PathMatcher};
use super::{CoverageFormat, CoverageHydrationReport, ParsedCoverageFile};

/// Compute the live disk `xxHash64` hex digest for a workspace-relative POSIX path `rel`.
/// Returns `None` if `rel` escapes `workspace_root`, is a symlink/reparse point, or cannot be read.
pub fn compute_live_file_hash(workspace_root: &Path, rel: &str) -> Option<String> {
    let trimmed = rel.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\0') {
        return None;
    }
    if Path::new(trimmed).components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir | std::path::Component::Prefix(_)
        )
    }) {
        return None;
    }
    let abs = workspace_root.join(trimmed);
    let meta = std::fs::symlink_metadata(&abs).ok()?;
    if meta_is_symlink_or_reparse(&meta) || !meta.is_file() {
        return None;
    }
    compute_file_xxhash64(&abs).ok()
}

/// Return `true` strictly when `record.content_hash` is non-empty and matches `live_hash`.
pub fn is_file_coverage_fresh(record: &FileCoverageRecord, live_hash: &str) -> bool {
    !record.content_hash.is_empty() && !live_hash.is_empty() && record.content_hash == live_hash
}

/// Look up `file_rel`'s coverage record only when its `content_hash` matches live disk `xxHash64`.
pub fn fresh_file_coverage_record<'a>(
    graph: &'a ChronosGraph,
    workspace_root: &Path,
    file_rel: &str,
) -> Option<&'a FileCoverageRecord> {
    let rec = graph.file_coverage_record(file_rel)?;
    let live = compute_live_file_hash(workspace_root, file_rel)?;
    if is_file_coverage_fresh(rec, &live) {
        Some(rec)
    } else {
        None
    }
}

/// Build a lossless `NodeCoverageSnapshot` over `[start_line..=end_line]`.
///
/// - `line_coverage_pct` is `None` when `coverable_lines == 0`.
/// - `branch_coverage_pct` is `None` when `coverable_lines == 0` or `file_branches` is `None` / `found == 0`.
///   Note: `ParsedCoverageFile` carries file-scoped aggregate branch counts, so non-empty nodes
///   in a file with branch data reflect that file's branch coverage ratio (never conflating
///   zero reported branches with `0%`).
pub fn build_node_coverage_snapshot(
    line_hits: &BTreeMap<usize, u64>,
    start_line: usize,
    end_line: usize,
    file_branches: Option<(u32, u32)>,
) -> NodeCoverageSnapshot {
    if start_line == 0 || end_line < start_line {
        return NodeCoverageSnapshot::default();
    }

    let mut coverable_lines = 0u32;
    let mut covered_lines = 0u32;
    for (_, &hits) in line_hits.range(start_line..=end_line) {
        coverable_lines = coverable_lines.saturating_add(1);
        if hits > 0 {
            covered_lines = covered_lines.saturating_add(1);
        }
    }

    if coverable_lines == 0 {
        return NodeCoverageSnapshot::default();
    }

    let line_coverage_pct = Some((covered_lines as f32 / coverable_lines as f32) * 100.0);
    let branch_coverage_pct = file_branches.and_then(|(found, hit)| {
        if found == 0 {
            None
        } else {
            Some((hit.min(found) as f32 / found as f32) * 100.0)
        }
    });

    NodeCoverageSnapshot {
        line_coverage_pct,
        covered_lines,
        coverable_lines,
        branch_coverage_pct,
    }
}

struct MergedFileCoverage {
    line_hits: BTreeMap<usize, u64>,
    branches_found: u32,
    branches_hit: u32,
}

/// Match parsed coverage entries against indexed workspace files, update `graph` in place,
/// and return the hydration report plus SQLite `v4` upsert payloads.
pub fn hydrate_graph_coverage(
    graph: &mut ChronosGraph,
    workspace_root: &Path,
    format: CoverageFormat,
    parsed_files: &[ParsedCoverageFile],
    indexed_hashes: &HashMap<String, String>,
    strip_prefix: Option<&str>,
) -> (
    CoverageHydrationReport,
    Vec<FileCoverageRecord>,
    Vec<(NodeId, NodeCoverageSnapshot)>,
) {
    let mut indexed_files_set: HashSet<String> = HashSet::new();
    for node in graph.all_nodes() {
        let rel = graph.normalize_file_path(&node.location.file);
        if !rel.is_empty() {
            indexed_files_set.insert(rel);
        }
    }

    let matcher = PathMatcher::new(
        indexed_files_set.iter().cloned(),
        Some(workspace_root),
        strip_prefix,
    );

    let mut residual_unknowns = Vec::new();
    let mut files_unmatched = 0usize;
    let mut files_ambiguous = 0usize;
    let mut merged: BTreeMap<String, MergedFileCoverage> = BTreeMap::new();

    for entry in parsed_files {
        match matcher.match_path(&entry.raw_path, &entry.source_hints) {
            MatchOutcome::Matched { rel_path, .. } => {
                let slot = merged.entry(rel_path).or_insert_with(|| MergedFileCoverage {
                    line_hits: BTreeMap::new(),
                    branches_found: 0,
                    branches_hit: 0,
                });
                for (&line, &hits) in &entry.line_hits {
                    let cur = slot.line_hits.entry(line).or_insert(0);
                    if hits > *cur {
                        *cur = hits;
                    }
                }
                slot.branches_found = slot.branches_found.max(entry.branches_found);
                slot.branches_hit = slot
                    .branches_hit
                    .max(entry.branches_hit)
                    .min(slot.branches_found);
            }
            MatchOutcome::Ambiguous {
                raw_path,
                candidates,
            } => {
                files_ambiguous += 1;
                residual_unknowns.push(format!(
                    "Ambiguous coverage path '{raw_path}' matched multiple workspace files [{}]; skipped (pass --strip-prefix to disambiguate)",
                    candidates.join(", ")
                ));
            }
            MatchOutcome::Unmatched { raw_path } => {
                files_unmatched += 1;
                residual_unknowns.push(format!(
                    "Unmatched coverage path '{raw_path}' did not resolve to any indexed workspace file"
                ));
            }
        }
    }

    let hydrated_at = Utc::now().to_rfc3339();
    let mut file_records = Vec::with_capacity(merged.len());
    let mut missing_hash = false;

    for (rel, data) in &merged {
        let content_hash = indexed_hashes
            .get(rel)
            .filter(|h| !h.is_empty())
            .cloned()
            .or_else(|| compute_live_file_hash(workspace_root, rel))
            .unwrap_or_default();
        if content_hash.is_empty() {
            missing_hash = true;
            residual_unknowns.push(format!(
                "Could not compute content_hash for '{rel}'; coverage stored unverified and consumers will treat it as stale"
            ));
        }

        let mut covered_lines = Vec::new();
        let mut uncovered_lines = Vec::new();
        for (&line, &hits) in &data.line_hits {
            if hits > 0 {
                covered_lines.push(line);
            } else {
                uncovered_lines.push(line);
            }
        }

        let lines_found = data.line_hits.len().min(u32::MAX as usize) as u32;
        let lines_hit = covered_lines.len().min(u32::MAX as usize) as u32;

        let rec = FileCoverageRecord {
            file: rel.clone(),
            format: format.as_str().to_string(),
            content_hash,
            lines_found,
            lines_hit,
            branches_found: data.branches_found,
            branches_hit: data.branches_hit,
            covered_lines,
            uncovered_lines,
            hydrated_at: hydrated_at.clone(),
        };
        graph.set_file_coverage(rec.clone());
        file_records.push(rec);
    }

    // Collect target non-file node IDs and line ranges belonging to matched files.
    let targets: Vec<(NodeId, String, usize, usize)> = graph
        .all_nodes()
        .into_iter()
        .filter(|n| n.kind != NodeKind::File)
        .filter_map(|n| {
            let rel = graph.normalize_file_path(&n.location.file);
            if merged.contains_key(&rel) {
                Some((n.id.clone(), rel, n.location.start_line, n.location.end_line))
            } else {
                None
            }
        })
        .collect();

    let mut node_snapshots = Vec::with_capacity(targets.len());
    for (node_id, rel, start_line, end_line) in targets {
        let data = &merged[&rel];
        let branches = (data.branches_found > 0).then_some((data.branches_found, data.branches_hit));
        let snap = build_node_coverage_snapshot(&data.line_hits, start_line, end_line, branches);
        if let Some(node) = graph.get_node_mut(&node_id) {
            node.coverage = Some(snap.clone());
        }
        node_snapshots.push((node_id, snap));
    }

    let files_matched = file_records.len();
    let nodes_updated = node_snapshots.len();
    let coverage_completeness = if files_matched > 0
        && files_unmatched == 0
        && files_ambiguous == 0
        && !missing_hash
    {
        "complete"
    } else if files_matched > 0 {
        "partial"
    } else {
        "none"
    }
    .to_string();

    let report = CoverageHydrationReport {
        format,
        files_in_report: parsed_files.len(),
        files_matched,
        files_unmatched,
        files_ambiguous,
        nodes_updated,
        persisted_to_store: false,
        coverage_completeness,
        residual_unknowns,
    };

    (report, file_records, node_snapshots)
}

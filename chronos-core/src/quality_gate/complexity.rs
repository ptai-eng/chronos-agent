//! # Gate 3 — Complexity, Loop-Depth, Scan & SCC Recursion Delta
//!
//! Reuses `crate::ast::complexity::analyze_ast_complexity_metrics` (with Python comprehensions
//! and unambiguous vs `ambiguous_contains_in_loop`) plus Tarjan SCC metrics from
//! `ShadowGraphOverlay` (never bare short-name recursion matching).
//! Never blocks inside `NodeKind::TestCase` or test files.

use std::collections::{HashMap, HashSet};

use tree_sitter::{Node, Tree};

use crate::ast::complexity::{analyze_ast_complexity_metrics, ComplexityBreakdown};
use crate::graph::schema::{ChronosNode, NodeId, NodeKind};

use super::overlay::{ShadowGraphOverlay, SubgraphMetrics};
use super::{is_test_file, mode_severity, FindingSeverity, GateKind, QualityFinding, QualityGateReport};

/// Execute Gate 3 across touched callables in `After(T)` and impacted upstream callers in `G_sub`.
pub(crate) fn run_complexity_gate(overlay: &ShadowGraphOverlay<'_>, report: &mut QualityGateReport) {
    let mode = report.mode;
    let struct_fields = overlay.merged_struct_fields();
    let mut checked_upstream: HashSet<NodeId> = HashSet::new();

    for file in &overlay.files {
        if !file.is_supported || is_test_file(&file.file_rel) {
            continue;
        }
        let Some(ref tree_after) = file.tree_after else { continue };

        for node_after in &file.after_nodes {
            if !matches!(node_after.kind, NodeKind::Function) {
                continue;
            }
            let local_types = overlay.local_types_for_caller(&file.file_rel, &node_after.id);
            let after_b = find_decl_node(tree_after, node_after, file.after_source.as_bytes())
                .map(|decl| {
                    analyze_ast_complexity_metrics(
                        decl,
                        file.after_source.as_bytes(),
                        &node_after.name,
                        Some(&local_types),
                        Some(&struct_fields),
                    )
                })
                .unwrap_or(ComplexityBreakdown {
                    branch_count: node_after.heuristics.cyclomatic_complexity,
                    loop_count: node_after.heuristics.loop_count,
                    max_loop_depth: node_after.heuristics.loop_depth,
                    linear_scan_in_loop: node_after.heuristics.linear_scan_in_loop,
                    ambiguous_contains_in_loop: 0,
                    alloc_in_loop: node_after.heuristics.alloc_in_loop,
                    is_recursive: node_after.heuristics.is_recursive,
                });

            let before_node = overlay.get_node_before(&node_after.id);
            let before_b = match (&file.tree_before, &file.before_source, before_node) {
                (Some(tb), Some(bsrc), Some(bn)) => {
                    let b_local = before_local_types(overlay, &file.file_rel, &bn.id);
                    find_decl_node(tb, bn, bsrc.as_bytes())
                        .map(|decl| {
                            analyze_ast_complexity_metrics(
                                decl,
                                bsrc.as_bytes(),
                                &bn.name,
                                Some(&b_local),
                                Some(&struct_fields),
                            )
                        })
                        .unwrap_or_else(|| breakdown_from_node(bn))
                }
                (_, _, Some(bn)) => breakdown_from_node(bn),
                _ => ComplexityBreakdown::default(),
            };

            let after_sub = overlay
                .after_sub_metrics
                .get(&node_after.id)
                .copied()
                .unwrap_or(SubgraphMetrics {
                    transitive_loop_depth: after_b.max_loop_depth,
                    is_recursive: after_b.is_recursive,
                    scc_size: 1,
                    has_intra_scc_loop_call: false,
                    scc_id: 0,
                });
            let before_sub = overlay
                .before_sub_metrics
                .get(&node_after.id)
                .copied()
                .unwrap_or(SubgraphMetrics {
                    transitive_loop_depth: before_node.map_or(0, |n| n.heuristics.transitive_loop_depth),
                    is_recursive: before_node.is_some_and(|n| n.heuristics.is_recursive),
                    scc_size: 1,
                    has_intra_scc_loop_call: false,
                    scc_id: 0,
                });

            checked_upstream.insert(node_after.id.clone());

            // 1. New nested loop (after.loop_depth >= 2 && delta > 0)
            if after_b.max_loop_depth >= 2 && after_b.max_loop_depth > before_b.max_loop_depth {
                let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "nested_loop_added",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    format!(
                        "Nested loop depth increased in '{}' ({} -> {}, O(N^{}))",
                        node_after.name, before_b.max_loop_depth, after_b.max_loop_depth, after_b.max_loop_depth
                    ),
                    Some("Index lookup tables outside the outer loop or flatten nested iterations".to_string()),
                ));
            } else if before_b.max_loop_depth == 0 && after_b.max_loop_depth == 1 {
                // 8a. Flat loop 0 -> 1
                let sev = mode_severity(mode, FindingSeverity::Info, FindingSeverity::Warn, FindingSeverity::Info);
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "flat_loop_added",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    format!("Flat loop introduced in '{}' (depth 0 -> 1)", node_after.name),
                    None,
                ));
            }

            // 2. Interprocedural transitive loop amplification (delta > 0)
            if after_sub.transitive_loop_depth > before_sub.transitive_loop_depth {
                emit_transitive_loop_finding(
                    &file.file_rel,
                    node_after,
                    before_sub.transitive_loop_depth,
                    after_sub.transitive_loop_depth,
                    report,
                );
            }

            // 3. Unambiguous linear scan inside loop (delta > 0)
            if after_b.linear_scan_in_loop > before_b.linear_scan_in_loop {
                let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "linear_scan_in_loop",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    format!(
                        "Unambiguous linear scan inside loop increased in '{}' ({} -> {})",
                        node_after.name, before_b.linear_scan_in_loop, after_b.linear_scan_in_loop
                    ),
                    Some("Pre-index sequence into a HashSet/HashMap/dict before the loop".to_string()),
                ));
            }

            // 4. Ambiguous `.contains` / Python `in` inside loop (delta > 0)
            if after_b.ambiguous_contains_in_loop > before_b.ambiguous_contains_in_loop {
                let sev = mode_severity(mode, FindingSeverity::Warn, FindingSeverity::Block, FindingSeverity::Warn);
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "ambiguous_contains_in_loop",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    format!(
                        "Type-ambiguous membership check (`.contains`/`in`) inside loop increased in '{}' ({} -> {})",
                        node_after.name, before_b.ambiguous_contains_in_loop, after_b.ambiguous_contains_in_loop
                    ),
                    Some("Annotate container type as HashSet/HashMap or verify O(1) lookup".to_string()),
                ));
            }

            // 5. New mutual-recursion SCC (scc_size >= 2) or intra-SCC loop call
            let new_mutual_scc = after_sub.scc_size >= 2 && before_sub.scc_size < 2;
            let new_intra_loop_call = after_sub.has_intra_scc_loop_call && !before_sub.has_intra_scc_loop_call;
            if new_mutual_scc || new_intra_loop_call {
                let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
                let reason = if new_mutual_scc {
                    format!(
                        "New mutual-recursion SCC (size={}) introduced involving '{}'",
                        after_sub.scc_size, node_after.name
                    )
                } else {
                    format!(
                        "New intra-SCC recursive call inside a loop introduced in '{}'",
                        node_after.name
                    )
                };
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "mutual_recursion_scc",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    reason,
                    Some("Break the cycle with an explicit worklist/stack or bound recursion depth".to_string()),
                ));
            } else if after_sub.is_recursive && !before_sub.is_recursive {
                // 6. New direct self-recursion (no loop call)
                let sev = mode_severity(mode, FindingSeverity::Warn, FindingSeverity::Block, FindingSeverity::Warn);
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "self_recursion_added",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    format!("New direct self-recursion introduced in '{}'", node_after.name),
                    Some("Ensure base-case termination and bounded stack depth".to_string()),
                ));
            }

            // 7. Allocation inside loop delta
            let alloc_delta = after_b.alloc_in_loop.saturating_sub(before_b.alloc_in_loop);
            if alloc_delta > 0 {
                let std_sev = if after_b.max_loop_depth >= 2 && alloc_delta >= 3 {
                    FindingSeverity::Block
                } else {
                    FindingSeverity::Warn
                };
                let strict_sev = if after_b.max_loop_depth >= 2 {
                    FindingSeverity::Block
                } else {
                    FindingSeverity::Warn
                };
                let sev = mode_severity(mode, std_sev, strict_sev, FindingSeverity::Info);
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "alloc_in_loop",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    format!(
                        "Loop allocations increased in '{}' ({} -> {}, Δ+{alloc_delta}, loop_depth={})",
                        node_after.name, before_b.alloc_in_loop, after_b.alloc_in_loop, after_b.max_loop_depth
                    ),
                    Some("Hoist buffer allocation outside the loop or pre-allocate with capacity".to_string()),
                ));
            }

            // 8b. Cyclomatic jump (Δ >= 5 && after >= 10)
            let cyc_delta = after_b.branch_count.saturating_sub(before_b.branch_count);
            if cyc_delta >= 5 && after_b.branch_count >= 10 {
                let sev = mode_severity(mode, FindingSeverity::Warn, FindingSeverity::Warn, FindingSeverity::Info);
                report.push(QualityFinding::new(
                    GateKind::Complexity,
                    "cyclomatic_spike",
                    sev,
                    &file.file_rel,
                    Some(node_after.name.clone()),
                    Some(node_after.id.clone()),
                    Some(node_after.location.start_line),
                    Some(node_after.location.end_line),
                    format!(
                        "Cyclomatic complexity spiked in '{}' ({} -> {}, Δ+{cyc_delta})",
                        node_after.name, before_b.branch_count, after_b.branch_count
                    ),
                    Some("Decompose complex branching into cohesive helper functions".to_string()),
                ));
            }
        }
    }

    // Check untouched upstream callers in Inbound(T) \ T whose transitive_loop_depth grew!
    let mut upstream_ids: Vec<&NodeId> = overlay.after_sub_metrics.keys().collect();
    upstream_ids.sort_by(|a, b| a.0.cmp(&b.0));
    for id in upstream_ids {
        if checked_upstream.contains(id) || overlay.touched_node_ids_before.contains(id) {
            continue;
        }
        let Some(node) = overlay.before.get_node(id) else { continue };
        let rel = overlay.before.normalize_file_path(&node.location.file);
        if node.kind == NodeKind::TestCase || is_test_file(&rel) {
            continue;
        }
        let after_d = overlay.after_sub_metrics[id].transitive_loop_depth;
        let before_d = overlay.before_sub_metrics.get(id).map_or(node.heuristics.transitive_loop_depth, |m| m.transitive_loop_depth);
        if after_d > before_d {
            emit_transitive_loop_finding(&rel, node, before_d, after_d, report);
        }
    }
}

fn emit_transitive_loop_finding(
    file_rel: &str,
    node: &ChronosNode,
    before_d: u32,
    after_d: u32,
    report: &mut QualityGateReport,
) {
    let std_sev = if after_d >= 3 {
        FindingSeverity::Block
    } else if after_d == 2 {
        FindingSeverity::Warn
    } else {
        FindingSeverity::Info
    };
    let strict_sev = if after_d >= 2 { FindingSeverity::Block } else { FindingSeverity::Warn };
    let sev = mode_severity(report.mode, std_sev, strict_sev, FindingSeverity::Warn);
    report.push(QualityFinding::new(
        GateKind::Complexity,
        "transitive_loop_amplification",
        sev,
        file_rel,
        Some(node.name.clone()),
        Some(node.id.clone()),
        Some(node.location.start_line),
        Some(node.location.end_line),
        format!(
            "Interprocedural transitive loop depth amplified in '{}' ({before_d} -> {after_d})",
            node.name
        ),
        Some("Batch callee work outside caller loops or cache repeated lookups".to_string()),
    ));
}

fn before_local_types(overlay: &ShadowGraphOverlay<'_>, file_rel: &str, caller_id: &NodeId) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if let Some(entries) = overlay.before.file_local_types.get(file_rel) {
        for (cid, var, ty) in entries {
            if cid == caller_id {
                out.insert(var.clone(), ty.clone());
            }
        }
    }
    out
}

fn breakdown_from_node(node: &ChronosNode) -> ComplexityBreakdown {
    ComplexityBreakdown {
        branch_count: node.heuristics.cyclomatic_complexity,
        loop_count: node.heuristics.loop_count,
        max_loop_depth: node.heuristics.loop_depth,
        linear_scan_in_loop: node.heuristics.linear_scan_in_loop,
        ambiguous_contains_in_loop: 0,
        alloc_in_loop: node.heuristics.alloc_in_loop,
        is_recursive: node.heuristics.is_recursive,
    }
}

fn find_decl_node<'a>(tree: &'a Tree, target: &ChronosNode, bytes: &[u8]) -> Option<Node<'a>> {
    let has_bytes = target.location.end_byte > target.location.start_byte && target.location.end_byte <= bytes.len();
    let leaf = target.name.rsplit(['.', '/', ':']).next().unwrap_or(&target.name);
    let mut stack = vec![tree.root_node()];
    let mut best: Option<(u8, Node<'a>)> = None;
    while let Some(n) = stack.pop() {
        let score = if has_bytes && n.start_byte() == target.location.start_byte && n.end_byte() == target.location.end_byte {
            if n.child_by_field_name("body").is_some() { 3 } else { 1 }
        } else if !has_bytes
            && n.start_position().row + 1 == target.location.start_line
            && n.child_by_field_name("name").and_then(|nm| nm.utf8_text(bytes).ok()).is_some_and(|nm| nm == target.name || nm == leaf)
        {
            2
        } else {
            0
        };
        if score > 0 && best.is_none_or(|(b, _)| score > b) {
            best = Some((score, n));
            if score == 3 { break; }
        }
        let mut cursor = n.walk();
        for ch in n.children(&mut cursor) {
            if !has_bytes || (ch.start_byte() <= target.location.start_byte && ch.end_byte() >= target.location.end_byte) {
                stack.push(ch);
            }
        }
    }
    best.map(|(_, n)| n)
}

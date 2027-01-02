//! # Line-Free Write-Time Policy Delta Evaluator (`ShadowGraphOverlay`)
//!
//! Compares `Before(T)` vs `After(T)` over `ShadowGraphOverlay<'g>` with **zero graph clone**
//! and **zero re-parse**:
//! - Edge key (NO line number): `(rule_id, from_file, target_key, edge_kind)` — reported ONLY
//!   when `after_count > before_count`, preventing line-shift edits from blocking existing debt.
//! - Threshold key: `(rule_id, symbol_id_or_file_rel)` — reported ONLY when newly breaching
//!   (`before <= limit && after > limit`) OR strictly worsening (`before > limit && after > before`).
//! - Cross-boundary `fan_in`: inspects symbols in `T` AND 1-hop untouched callees `v not in T`
//!   gaining a new caller edge from `T` in `overlay.resolved_after_calls`. Indirect `fan_in`
//!   changes outside `T U Callees(T)` are out of scope at write time and caught by `chronos check`.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::ast::ts_parser::ImportRef;
use crate::graph::schema::{ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, NodeId, NodeKind};
use crate::quality_gate::overlay::ShadowGraphOverlay;
use crate::quality_gate::{is_test_file, StagedFileChange};

use super::config::{CompiledLayer, CompiledPolicy, LoadedPolicy};
use super::evaluator::{
    build_forbidden_import_violation, build_layer_violation, build_threshold_violation,
    match_raw_import_rule, raw_import_covered_by_resolved,
};
use super::overlay_imports::resolve_overlay_import_target;
use super::{count_source_loc, PolicySeverity, PolicyViolation};

const MAX_TRANSITIVE_DEPTH: usize = 6;

/// Line-free policy delta result for Gate 5 (`chronos_apply_plan`) and Stage 2.5 (`chronos_edit_symbol`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyDeltaReport {
    pub violations: Vec<PolicyViolation>,
    pub residual_unknowns: Vec<String>,
}

impl PolicyDeltaReport {
    fn add_unknown(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        if !self.residual_unknowns.contains(&text) {
            self.residual_unknowns.push(text);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct EdgeDeltaKey {
    rule_id: String,
    from_file: String,
    target_key: String,
    edge_kind: String,
}

#[derive(Debug, Clone)]
struct DeltaEdgeSample {
    violation: PolicyViolation,
    count: usize,
}

/// Convenience helper constructing a `ShadowGraphOverlay` for staged `changes` and evaluating delta.
pub fn evaluate_policy_delta(
    graph: &ChronosGraph,
    changes: &[StagedFileChange],
    policy: &LoadedPolicy,
) -> Result<PolicyDeltaReport> {
    if changes.is_empty() || !policy.policy_loaded {
        return Ok(PolicyDeltaReport::default());
    }
    let overlay = ShadowGraphOverlay::build(graph, changes);
    evaluate_policy_delta_for_overlay(&overlay, policy)
}

/// Evaluate line-free policy delta directly over an existing `ShadowGraphOverlay`.
pub fn evaluate_policy_delta_for_overlay(
    overlay: &ShadowGraphOverlay<'_>,
    policy: &LoadedPolicy,
) -> Result<PolicyDeltaReport> {
    let mut report = PolicyDeltaReport::default();
    let Some(compiled) = policy.compiled.as_ref() else {
        return Ok(report);
    };

    let mut all_files: HashSet<String> = overlay.touched_files.clone();
    for node in overlay.before.all_nodes() {
        let rel = overlay.before.normalize_file_path(&node.location.file);
        if !rel.is_empty() {
            all_files.insert(rel);
        }
    }
    for f in overlay.before.all_file_imports().keys() {
        if !f.is_empty() {
            all_files.insert(f.clone());
        }
    }
    let mut all_files_sorted: Vec<String> = all_files.iter().cloned().collect();
    all_files_sorted.sort_unstable();
    compiled.validate_files(&all_files_sorted)?;

    let mut layer_of: HashMap<String, Option<&CompiledLayer>> = HashMap::with_capacity(all_files.len());
    for f in &all_files_sorted {
        layer_of.insert(f.clone(), compiled.resolve_layer(f)?);
    }

    let mut touched_sorted: Vec<String> = overlay.touched_files.iter().cloned().collect();
    touched_sorted.sort_unstable();

    // 1. Line-free edge violations (CHRONOS007 direct + transitive, CHRONOS008 raw + resolved).
    let before_edges = collect_before_edge_violations(overlay, compiled, &touched_sorted, &layer_of);
    let (after_edges, hit_cap) =
        collect_after_edge_violations(overlay, compiled, &touched_sorted, &all_files, &layer_of);
    if hit_cap {
        report.add_unknown(format!(
            "Transitive layer BFS hit depth cap ({MAX_TRANSITIVE_DEPTH} hops) during delta policy check"
        ));
    }

    for (key, sample) in after_edges {
        let before_count = before_edges.get(&key).map_or(0, |s| s.count);
        if sample.count > before_count {
            report.violations.push(sample.violation);
        }
    }

    // 2. Threshold delta (CHRONOS009) for touched files, touched symbols, and 1-hop untouched callees.
    evaluate_threshold_deltas(overlay, compiled, &touched_sorted, &mut report);

    report.violations.sort_by(|a, b| {
        a.sarif_rule_id
            .cmp(&b.sarif_rule_id)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.message.cmp(&b.message))
    });
    Ok(report)
}

fn collect_before_edge_violations(
    overlay: &ShadowGraphOverlay<'_>,
    compiled: &CompiledPolicy,
    touched_sorted: &[String],
    layer_of: &HashMap<String, Option<&CompiledLayer>>,
) -> HashMap<EdgeDeltaKey, DeltaEdgeSample> {
    let mut map: HashMap<EdgeDeltaKey, DeltaEdgeSample> = HashMap::new();
    let touched_set: HashSet<&str> = touched_sorted.iter().map(String::as_str).collect();
    let mut file_adj_before: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut before_imports_by_file: HashMap<String, Vec<(String, Option<usize>, EdgeProvenance)>> =
        HashMap::new();
    let mut direct_before: HashSet<(String, String)> = HashSet::new();

    for (src_id, dst_id, edge) in overlay.before.all_edges() {
        if !matches!(edge.kind, EdgeKind::Imports | EdgeKind::Calls) {
            continue;
        }
        let (Some(src), Some(dst)) = (overlay.before.get_node(&src_id), overlay.before.get_node(&dst_id)) else {
            continue;
        };
        let from_file = overlay.before.normalize_file_path(&src.location.file);
        let to_file = overlay.before.normalize_file_path(&dst.location.file);
        if from_file.is_empty() || to_file.is_empty() || from_file == to_file {
            continue;
        }
        file_adj_before.entry(from_file.clone()).or_default().push(to_file.clone());
        if !touched_set.contains(from_file.as_str()) || compiled.is_excluded(&from_file) {
            continue;
        }
        let line = edge.call_site_line.or_else(|| edge.all_call_site_lines().into_iter().next());
        if edge.kind == EdgeKind::Imports {
            before_imports_by_file
                .entry(from_file.clone())
                .or_default()
                .push((to_file.clone(), line, edge.provenance));
        }
        let edge_kind = if edge.kind == EdgeKind::Imports { "IMPORTS" } else { "CALLS" };
        if let Some(fl) = layer_of.get(&from_file).copied().flatten() {
            let tl = layer_of.get(&to_file).copied().flatten().map(|l| l.name.as_str());
            if !fl.allows_dependency(tl) {
                direct_before.insert((from_file.clone(), to_file.clone()));
                let (from_sym, to_sym, target_key) = if edge.kind == EdgeKind::Calls {
                    (Some(src.name.clone()), Some(dst.name.clone()), dst.name.clone())
                } else {
                    (None, None, to_file.clone())
                };
                let viol = build_layer_violation(
                    fl, &from_file, from_sym, Some(&src_id), &to_file, tl, to_sym,
                    edge_kind, Some(edge.provenance.as_str()), line, vec![from_file.clone(), to_file.clone()],
                );
                let key = EdgeDeltaKey {
                    rule_id: viol.rule_id.clone(),
                    from_file: from_file.clone(),
                    target_key,
                    edge_kind: edge_kind.to_string(),
                };
                bump_edge(&mut map, key, viol);
            }
        }
    }

    for from_file in touched_sorted {
        if compiled.is_excluded(from_file) {
            continue;
        }
        if let Some(fl) = layer_of.get(from_file).copied().flatten().filter(|l| l.transitive) {
            let (tv, _) = collect_transitive_delta_keys(from_file, fl, layer_of, &file_adj_before, &direct_before);
            for (k, v) in tv {
                bump_edge(&mut map, k, v);
            }
        }
        let resolved = before_imports_by_file
            .get(from_file)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        record_forbidden_edges(compiled, from_file, overlay.before.file_imports(from_file), resolved, &mut map);
    }

    map
}

fn collect_after_edge_violations(
    overlay: &ShadowGraphOverlay<'_>,
    compiled: &CompiledPolicy,
    touched_sorted: &[String],
    all_files: &HashSet<String>,
    layer_of: &HashMap<String, Option<&CompiledLayer>>,
) -> (HashMap<EdgeDeltaKey, DeltaEdgeSample>, bool) {
    let mut map: HashMap<EdgeDeltaKey, DeltaEdgeSample> = HashMap::new();
    let mut file_adj_after: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut direct_after: HashSet<(String, String)> = HashSet::new();

    // Seed untouched files' existing file-level adjacency.
    for (src_id, dst_id, edge) in overlay.before.all_edges() {
        if !matches!(edge.kind, EdgeKind::Imports | EdgeKind::Calls) {
            continue;
        }
        let (Some(src), Some(dst)) = (overlay.before.get_node(&src_id), overlay.before.get_node(&dst_id)) else {
            continue;
        };
        let from_file = overlay.before.normalize_file_path(&src.location.file);
        if overlay.touched_files.contains(&from_file) {
            continue;
        }
        let to_file = overlay.before.normalize_file_path(&dst.location.file);
        if !from_file.is_empty() && !to_file.is_empty() && from_file != to_file {
            file_adj_after.entry(from_file).or_default().push(to_file);
        }
    }

    // Add staged resolved calls from After(T).
    for edge in &overlay.resolved_after_calls {
        let Some(src) = overlay.get_node_after(&edge.from_id) else {
            continue;
        };
        let dst = overlay
            .get_node_after(&edge.to_id)
            .or_else(|| overlay.get_node_before(&edge.to_id));
        let Some(dst) = dst else { continue };
        let from_file = overlay.before.normalize_file_path(&src.location.file);
        let to_file = overlay.before.normalize_file_path(&dst.location.file);
        if from_file.is_empty() || to_file.is_empty() || from_file == to_file {
            continue;
        }
        file_adj_after.entry(from_file.clone()).or_default().push(to_file.clone());
        if compiled.is_excluded(&from_file) {
            continue;
        }
        if let Some(fl) = layer_of.get(&from_file).copied().flatten() {
            let tl = layer_of.get(&to_file).copied().flatten().map(|l| l.name.as_str());
            if !fl.allows_dependency(tl) {
                direct_after.insert((from_file.clone(), to_file.clone()));
                let line = (edge.call_site_line > 0).then_some(edge.call_site_line);
                let viol = build_layer_violation(
                    fl, &from_file, Some(src.name.clone()), Some(&edge.from_id), &to_file, tl,
                    Some(dst.name.clone()), "CALLS", Some(EdgeProvenance::Ast.as_str()), line,
                    vec![from_file.clone(), to_file.clone()],
                );
                let key = EdgeDeltaKey {
                    rule_id: viol.rule_id.clone(),
                    from_file: from_file.clone(),
                    target_key: dst.name.clone(),
                    edge_kind: "CALLS".to_string(),
                };
                bump_edge(&mut map, key, viol);
            }
        }
    }

    // Add staged imports from overlay.overlay_imports (resolved against After(T) U (Before \ T)).
    let ws_root = overlay.before.workspace_root.as_deref();
    let mut resolved_by_file: HashMap<String, Vec<(String, Option<usize>, EdgeProvenance)>> =
        HashMap::new();
    for from_file in touched_sorted {
        let imps = overlay
            .overlay_imports
            .get(from_file)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut resolved = Vec::new();
        for imp in imps {
            if let Some(to_file) = resolve_overlay_import_target(from_file, imp, all_files, ws_root) {
                if to_file == *from_file {
                    continue;
                }
                let line = (imp.line > 0).then_some(imp.line);
                file_adj_after.entry(from_file.clone()).or_default().push(to_file.clone());
                resolved.push((to_file.clone(), line, EdgeProvenance::Ast));
                if compiled.is_excluded(from_file) {
                    continue;
                }
                if let Some(fl) = layer_of.get(from_file).copied().flatten() {
                    let tl = layer_of.get(&to_file).copied().flatten().map(|l| l.name.as_str());
                    if !fl.allows_dependency(tl) {
                        direct_after.insert((from_file.clone(), to_file.clone()));
                        let viol = build_layer_violation(
                            fl, from_file, None, None, &to_file, tl, None,
                            "IMPORTS", Some(EdgeProvenance::Ast.as_str()), line,
                            vec![from_file.clone(), to_file.clone()],
                        );
                        let key = EdgeDeltaKey {
                            rule_id: viol.rule_id.clone(),
                            from_file: from_file.clone(),
                            target_key: to_file,
                            edge_kind: "IMPORTS".to_string(),
                        };
                        bump_edge(&mut map, key, viol);
                    }
                }
            }
        }
        resolved_by_file.insert(from_file.clone(), resolved);
    }

    let mut hit_cap = false;
    for from_file in touched_sorted {
        if compiled.is_excluded(from_file) {
            continue;
        }
        if let Some(fl) = layer_of.get(from_file).copied().flatten().filter(|l| l.transitive) {
            let (tv, trunc) = collect_transitive_delta_keys(from_file, fl, layer_of, &file_adj_after, &direct_after);
            hit_cap |= trunc;
            for (k, v) in tv {
                bump_edge(&mut map, k, v);
            }
        }
        let raw_imps = overlay.overlay_imports.get(from_file).map(Vec::as_slice).unwrap_or(&[]);
        let resolved = resolved_by_file.get(from_file).map(Vec::as_slice).unwrap_or(&[]);
        record_forbidden_edges(compiled, from_file, raw_imps, resolved, &mut map);
    }

    (map, hit_cap)
}

fn record_forbidden_edges(
    compiled: &CompiledPolicy,
    from_file: &str,
    raw_imports: &[ImportRef],
    resolved: &[(String, Option<usize>, EdgeProvenance)],
    map: &mut HashMap<EdgeDeltaKey, DeltaEdgeSample>,
) {
    for rule in &compiled.forbidden_imports {
        if !rule.from.is_match(from_file) {
            continue;
        }
        let mut resolved_by_line: HashMap<usize, Vec<String>> = HashMap::new();
        for (to_file, line, prov) in resolved {
            if rule.deny.is_match(to_file) && !rule.allow.is_match(to_file) {
                if let Some(ln) = *line {
                    resolved_by_line
                        .entry(ln)
                        .or_default()
                        .push(to_file.clone());
                }
                let viol = build_forbidden_import_violation(
                    rule, from_file, Some(to_file), to_file, "IMPORTS", Some(prov.as_str()), *line,
                );
                let key = EdgeDeltaKey {
                    rule_id: viol.rule_id.clone(),
                    from_file: from_file.to_string(),
                    target_key: to_file.clone(),
                    edge_kind: "IMPORTS".to_string(),
                };
                bump_edge(map, key, viol);
            }
        }
        for imp in raw_imports {
            if imp.line > 0
                && resolved_by_line
                    .get(&imp.line)
                    .is_some_and(|targets| raw_import_covered_by_resolved(imp, targets))
            {
                continue;
            }
            if let Some(matched) = match_raw_import_rule(rule, imp) {
                let line = (imp.line > 0).then_some(imp.line);
                let viol = build_forbidden_import_violation(
                    rule, from_file, None, &matched, "RAW_IMPORT", Some(EdgeProvenance::Ast.as_str()), line,
                );
                let key = EdgeDeltaKey {
                    rule_id: viol.rule_id.clone(),
                    from_file: from_file.to_string(),
                    target_key: matched,
                    edge_kind: "RAW_IMPORT".to_string(),
                };
                bump_edge(map, key, viol);
            }
        }
    }
}

fn collect_transitive_delta_keys(
    start_file: &str,
    from_layer: &CompiledLayer,
    layer_of: &HashMap<String, Option<&CompiledLayer>>,
    file_adj: &BTreeMap<String, Vec<String>>,
    direct_pairs: &HashSet<(String, String)>,
) -> (Vec<(EdgeDeltaKey, PolicyViolation)>, bool) {
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(start_file.to_string());
    let mut queue: VecDeque<(String, Vec<String>)> = VecDeque::new();
    let mut out = Vec::new();
    let mut reported: HashSet<String> = HashSet::new();
    let mut hit_cap = false;

    if let Some(nbrs) = file_adj.get(start_file) {
        let mut sorted = nbrs.clone();
        sorted.sort_unstable();
        sorted.dedup();
        for dst in sorted {
            if visited.insert(dst.clone()) {
                queue.push_back((dst.clone(), vec![start_file.to_string(), dst]));
            }
        }
    }
    while let Some((curr, path)) = queue.pop_front() {
        let hops = path.len().saturating_sub(1);
        if hops >= 2 {
            let tl = layer_of.get(&curr).copied().flatten().map(|l| l.name.as_str());
            if !from_layer.allows_dependency(tl)
                && !direct_pairs.contains(&(start_file.to_string(), curr.clone()))
                && reported.insert(curr.clone())
            {
                let viol = build_layer_violation(
                    from_layer, start_file, None, None, &curr, tl, None,
                    "TRANSITIVE_DEP", None, None, path,
                );
                let key = EdgeDeltaKey {
                    rule_id: viol.rule_id.clone(),
                    from_file: start_file.to_string(),
                    target_key: curr,
                    edge_kind: "TRANSITIVE_DEP".to_string(),
                };
                out.push((key, viol));
                continue;
            }
        }
        if hops >= MAX_TRANSITIVE_DEPTH {
            if file_adj.get(&curr).is_some_and(|n| !n.is_empty()) {
                hit_cap = true;
            }
            continue;
        }
        if let Some(nbrs) = file_adj.get(&curr) {
            let mut sorted = nbrs.clone();
            sorted.sort_unstable();
            sorted.dedup();
            for dst in sorted {
                if visited.insert(dst.clone()) {
                    let mut next = path.clone();
                    next.push(dst.clone());
                    queue.push_back((dst, next));
                }
            }
        }
    }
    (out, hit_cap)
}

fn evaluate_threshold_deltas(
    overlay: &ShadowGraphOverlay<'_>,
    compiled: &CompiledPolicy,
    touched_sorted: &[String],
    report: &mut PolicyDeltaReport,
) {
    // Track distinct call edges from T to each target (before vs after) for fan_in delta.
    let mut after_callers_from_t: HashMap<NodeId, HashSet<NodeId>> = HashMap::new();
    let mut after_callees_by_t: HashMap<NodeId, HashSet<NodeId>> = HashMap::new();
    for e in &overlay.resolved_after_calls {
        after_callers_from_t.entry(e.to_id.clone()).or_default().insert(e.from_id.clone());
        after_callees_by_t.entry(e.from_id.clone()).or_default().insert(e.to_id.clone());
    }
    let mut before_callers_from_t: HashMap<NodeId, HashSet<NodeId>> = HashMap::new();
    for (src, dst, edge) in overlay.before.all_edges() {
        if edge.kind == EdgeKind::Calls && overlay.touched_node_ids_before.contains(&src) {
            before_callers_from_t.entry(dst).or_default().insert(src);
        }
    }
    let mut boundary_callers_to_t: HashMap<NodeId, HashSet<NodeId>> = HashMap::new();
    for b in &overlay.boundary_inbound {
        if overlay
            .before
            .get_edge(&b.from_id, &b.to_id, &EdgeKind::Calls)
            .is_some()
        {
            boundary_callers_to_t.entry(b.to_id.clone()).or_default().insert(b.from_id.clone());
        }
    }

    for file_rel in touched_sorted {
        if compiled.is_excluded(file_rel) {
            continue;
        }
        let thresholds = compiled.effective_thresholds(file_rel);
        if thresholds.is_empty() || (thresholds.skip_tests && is_test_file(file_rel)) {
            continue;
        }
        if thresholds.min_line_coverage_pct.is_some() {
            report.add_unknown(format!(
                "Coverage threshold deferred for staged edit to '{file_rel}': re-run tests and chronos coverage after editing"
            ));
        }
        let Some(fo) = overlay.file_overlay(file_rel) else { continue };
        if let Some((limit, sev)) = thresholds.max_file_loc {
            let before_loc = fo.before_source.as_deref().map(count_source_loc);
            let after_loc = count_source_loc(&fo.after_source);
            if threshold_worsened(before_loc.map(|v| v as f64), after_loc as f64, limit as f64) {
                report.violations.push(build_threshold_violation(
                    "threshold:file_loc", sev, file_rel, None, None, None,
                    "file_loc", after_loc as f64, limit as f64,
                    format!("File '{file_rel}' LOC grew to {after_loc} (limit: {limit})"),
                ));
            }
        }
        for node in &fo.after_nodes {
            if node.kind != NodeKind::Function {
                continue;
            }
            let before_node = overlay.get_node_before(&node.id);
            let fan_out_after = after_callees_by_t.get(&node.id).map_or(0, HashSet::len) as u32;
            let mut fan_in_set = boundary_callers_to_t.get(&node.id).cloned().unwrap_or_default();
            if let Some(in_t) = after_callers_from_t.get(&node.id) {
                fan_in_set.extend(in_t.iter().cloned());
            }
            let fan_in_after = fan_in_set.len() as u32;
            let trans_before = overlay
                .before_sub_metrics
                .get(&node.id)
                .map(|m| m.transitive_loop_depth)
                .or_else(|| before_node.map(|n| n.heuristics.transitive_loop_depth));
            let trans_after = overlay
                .after_sub_metrics
                .get(&node.id)
                .map_or(node.heuristics.transitive_loop_depth, |m| m.transitive_loop_depth);
            check_delta_node_thresholds(
                node, before_node, file_rel, &thresholds, fan_in_after, fan_out_after,
                trans_before, trans_after, report,
            );
        }
    }

    // 1-hop untouched callees `v not in T` gaining new caller edge(s) from `T`.
    let mut untouched_callees: Vec<NodeId> = after_callers_from_t
        .keys()
        .filter(|id| !overlay.touched_node_ids_after.contains(*id) && !overlay.touched_node_ids_before.contains(*id))
        .cloned()
        .collect();
    untouched_callees.sort_by(|a, b| a.0.cmp(&b.0));
    for callee_id in untouched_callees {
        let Some(callee) = overlay.get_node_before(&callee_id) else { continue };
        let callee_file = overlay.before.normalize_file_path(&callee.location.file);
        if compiled.is_excluded(&callee_file) {
            continue;
        }
        let thresholds = compiled.effective_thresholds(&callee_file);
        if thresholds.skip_tests && is_test_file(&callee_file) {
            continue;
        }
        let Some((limit, sev)) = thresholds.max_fan_in else { continue };
        let before_from_t = before_callers_from_t.get(&callee_id).map_or(0, HashSet::len) as isize;
        let after_from_t = after_callers_from_t.get(&callee_id).map_or(0, HashSet::len) as isize;
        let delta = after_from_t - before_from_t;
        if delta <= 0 {
            continue;
        }
        let before_fan_in = callee.heuristics.fan_in;
        let after_fan_in = (before_fan_in as isize + delta).max(0) as u32;
        if threshold_worsened(Some(before_fan_in as f64), after_fan_in as f64, limit as f64) {
            report.violations.push(build_threshold_violation(
                "threshold:max_fan_in", sev, &callee_file, Some(callee.name.clone()),
                Some(callee_id), Some(callee.location.start_line), "fan_in",
                after_fan_in as f64, limit as f64,
                format!(
                    "1-hop callee '{}' fan_in increased from {before_fan_in} to {after_fan_in} (limit: {limit})",
                    callee.name
                ),
            ));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn check_delta_node_thresholds(
    after: &ChronosNode,
    before: Option<&ChronosNode>,
    file_rel: &str,
    thresholds: &super::config::EffectiveThresholds,
    fan_in_after: u32,
    fan_out_after: u32,
    trans_before: Option<u32>,
    trans_after: u32,
    report: &mut PolicyDeltaReport,
) {
    let h = &after.heuristics;
    let bh = before.map(|n| &n.heuristics);
    type DeltaCheck<'a> = (&'a str, Option<(f64, PolicySeverity)>, Option<f64>, f64);
    let checks: [DeltaCheck<'_>; 6] = [
        ("cyclomatic", thresholds.max_cyclomatic.map(|(v, s)| (v as f64, s)), bh.map(|x| x.cyclomatic_complexity as f64), h.cyclomatic_complexity as f64),
        ("fan_in", thresholds.max_fan_in.map(|(v, s)| (v as f64, s)), bh.map(|x| x.fan_in as f64), fan_in_after as f64),
        ("fan_out", thresholds.max_fan_out.map(|(v, s)| (v as f64, s)), bh.map(|x| x.fan_out as f64), fan_out_after as f64),
        ("loop_depth", thresholds.max_loop_depth.map(|(v, s)| (v as f64, s)), bh.map(|x| x.loop_depth as f64), h.loop_depth as f64),
        ("transitive_loop_depth", thresholds.max_transitive_loop_depth.map(|(v, s)| (v as f64, s)), trans_before.map(|v| v as f64), trans_after as f64),
        ("cognitive_load", thresholds.max_cognitive_load, bh.map(|x| x.cognitive_load_score as f64), h.cognitive_load_score as f64),
    ];
    for (metric, limit_opt, before_val, after_val) in checks {
        if let Some((limit, sev)) = limit_opt {
            if threshold_worsened(before_val, after_val, limit) {
                report.violations.push(build_threshold_violation(
                    &format!("threshold:max_{metric}"), sev, file_rel, Some(after.name.clone()),
                    Some(after.id.clone()), Some(after.location.start_line), metric, after_val, limit,
                    format!("Symbol '{}' {metric}={after_val} breached/worsened (limit: {limit})", after.name),
                ));
            }
        }
    }
}

/// True iff newly breaching (`before <= limit && after > limit` or new symbol `after > limit`)
/// OR strictly worsening (`before > limit && after > before`).
#[inline]
fn threshold_worsened(before: Option<f64>, after: f64, limit: f64) -> bool {
    if after <= limit {
        return false;
    }
    match before {
        None => true,
        Some(prev) => prev <= limit || after > prev,
    }
}

fn bump_edge(map: &mut HashMap<EdgeDeltaKey, DeltaEdgeSample>, key: EdgeDeltaKey, viol: PolicyViolation) {
    match map.get_mut(&key) {
        Some(entry) => entry.count += 1,
        None => {
            map.insert(key, DeltaEdgeSample { violation: viol, count: 1 });
        }
    }
}

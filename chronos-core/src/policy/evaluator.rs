//! # Full-Repo & Scoped `chronos.toml` Policy Evaluator
//!
//! Evaluates:
//! - `CHRONOS007` Layer Boundaries (`EdgeKind::Imports` + `EdgeKind::Calls` + bounded transitive BFS)
//! - `CHRONOS008` Forbidden Imports (raw `ImportRef` variants + resolved `EdgeKind::Imports` targets)
//! - `CHRONOS009` Thresholds (cyclomatic, fan_in, fan_out, loop_depth, transitive_loop_depth,
//!   cognitive_load, file_loc, and freshness-checked `min_line_coverage_pct`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;

use anyhow::Result;

use crate::ast::ts_parser::ImportRef;
use crate::graph::schema::{ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, NodeId, NodeKind};
use crate::quality_gate::is_test_file;

use super::config::{CompiledForbiddenImport, CompiledLayer, CompiledPolicy, LoadedPolicy};
use super::{
    check_file_coverage_freshness, file_loc_from_disk_or_node, CoverageFreshness, PolicyEdgePath,
    PolicyReport, PolicyRuleKind, PolicySeverity, PolicyViolation,
};

const MAX_TRANSITIVE_DEPTH: usize = 6;

#[derive(Debug, Clone)]
struct FileDepEdge {
    to_file: String,
    edge_kind: &'static str,
    provenance: EdgeProvenance,
    line: Option<usize>,
}

/// Evaluate all enabled policy rules across the entire graph.
pub fn evaluate_policy(graph: &ChronosGraph, policy: &LoadedPolicy) -> Result<PolicyReport> {
    evaluate_policy_inner(graph, policy, None)
}

/// Evaluate policy rules scoped to a subset of workspace-relative file paths.
pub fn evaluate_policy_for_files(
    graph: &ChronosGraph,
    policy: &LoadedPolicy,
    files: &HashSet<String>,
) -> Result<PolicyReport> {
    evaluate_policy_inner(graph, policy, Some(files))
}

/// Evaluate policy rules scoped to a single workspace-relative file path.
pub fn evaluate_policy_for_file(
    graph: &ChronosGraph,
    policy: &LoadedPolicy,
    file_rel: &str,
) -> Result<PolicyReport> {
    let mut set = HashSet::with_capacity(1);
    set.insert(file_rel.replace('\\', "/"));
    evaluate_policy_inner(graph, policy, Some(&set))
}

fn evaluate_policy_inner(
    graph: &ChronosGraph,
    policy: &LoadedPolicy,
    file_filter: Option<&HashSet<String>>,
) -> Result<PolicyReport> {
    let mut report = PolicyReport::empty(policy);
    let Some(compiled) = policy.compiled.as_ref() else {
        return Ok(report);
    };

    let ws_root = graph
        .workspace_root
        .as_deref()
        .or_else(|| policy.path.as_deref().and_then(Path::parent));

    // Collect all workspace-relative file paths referenced by nodes or imports.
    let mut all_files_set: HashSet<String> = HashSet::new();
    let mut file_nodes: BTreeMap<String, &ChronosNode> = BTreeMap::new();
    for node in graph.all_nodes() {
        let rel = graph.normalize_file_path(&node.location.file);
        if rel.is_empty() {
            continue;
        }
        all_files_set.insert(rel.clone());
        if node.kind == NodeKind::File {
            file_nodes.insert(rel, node);
        }
    }
    for f in graph.all_file_imports().keys() {
        if !f.is_empty() {
            all_files_set.insert(f.clone());
        }
    }
    let mut all_files: Vec<String> = all_files_set.into_iter().collect();
    all_files.sort_unstable();

    // Enforce deterministic priority disambiguation across all concrete repository files.
    compiled.validate_files(&all_files)?;

    let mut layer_of: HashMap<String, Option<&CompiledLayer>> = HashMap::with_capacity(all_files.len());
    for f in &all_files {
        layer_of.insert(f.clone(), compiled.resolve_layer(f)?);
    }

    let in_scope = |file_rel: &str| -> bool {
        !compiled.is_excluded(file_rel)
            && file_filter.is_none_or(|filter| filter.contains(file_rel))
    };
    report.evaluated_files = all_files.iter().filter(|f| in_scope(f)).count();

    // Pre-build file-level outgoing dependency map for transitive BFS + resolved forbidden imports.
    let mut file_adj: BTreeMap<String, Vec<FileDepEdge>> = BTreeMap::new();
    let mut resolved_import_edges: BTreeMap<String, Vec<FileDepEdge>> = BTreeMap::new();
    let mut direct_layer_viol_pairs: HashSet<(String, String)> = HashSet::new();

    for (src_id, dst_id, edge) in graph.all_edges() {
        if !matches!(edge.kind, EdgeKind::Imports | EdgeKind::Calls) {
            continue;
        }
        let (Some(src_node), Some(dst_node)) = (graph.get_node(&src_id), graph.get_node(&dst_id)) else {
            continue;
        };
        let from_file = graph.normalize_file_path(&src_node.location.file);
        let to_file = graph.normalize_file_path(&dst_node.location.file);
        if from_file.is_empty() || to_file.is_empty() || from_file == to_file {
            continue;
        }
        let line = edge
            .call_site_line
            .or_else(|| edge.all_call_site_lines().into_iter().next());
        let edge_kind = match edge.kind {
            EdgeKind::Imports => "IMPORTS",
            EdgeKind::Calls => "CALLS",
            _ => continue,
        };
        let dep = FileDepEdge {
            to_file: to_file.clone(),
            edge_kind,
            provenance: edge.provenance,
            line,
        };
        file_adj.entry(from_file.clone()).or_default().push(dep.clone());
        if edge.kind == EdgeKind::Imports {
            resolved_import_edges.entry(from_file.clone()).or_default().push(dep);
        }

        if !in_scope(&from_file) {
            continue;
        }
        let from_layer = layer_of.get(&from_file).copied().flatten();
        let to_layer = layer_of.get(&to_file).copied().flatten();
        if let Some(fl) = from_layer {
            let tl_name = to_layer.map(|l| l.name.as_str());
            if !fl.allows_dependency(tl_name) {
                direct_layer_viol_pairs.insert((from_file.clone(), to_file.clone()));
                let (from_symbol, to_symbol) = if edge.kind == EdgeKind::Calls {
                    (Some(src_node.name.clone()), Some(dst_node.name.clone()))
                } else {
                    (None, None)
                };
                report.push_violation(build_layer_violation(
                    fl,
                    &from_file,
                    from_symbol,
                    Some(&src_id),
                    &to_file,
                    tl_name,
                    to_symbol,
                    edge_kind,
                    Some(edge.provenance.as_str()),
                    line,
                    vec![from_file.clone(), to_file.clone()],
                ));
            }
        }
    }

    // Sort adjacency lists for deterministic transitive BFS output.
    for edges in file_adj.values_mut() {
        edges.sort_by(|a, b| {
            a.to_file
                .cmp(&b.to_file)
                .then_with(|| a.edge_kind.cmp(b.edge_kind))
                .then_with(|| a.line.cmp(&b.line))
        });
    }

    // Transitive layer boundary checks (bounded BFS max depth 6).
    let mut hit_depth_cap = false;
    for from_file in &all_files {
        if !in_scope(from_file) {
            continue;
        }
        let Some(fl) = layer_of.get(from_file).copied().flatten() else {
            continue;
        };
        if !fl.transitive {
            continue;
        }
        let (violations, truncated) =
            find_transitive_layer_violations(from_file, fl, &layer_of, &file_adj, &direct_layer_viol_pairs);
        if truncated {
            hit_depth_cap = true;
        }
        for v in violations {
            report.push_violation(v);
        }
    }
    if hit_depth_cap {
        report.add_unknown(format!(
            "Transitive layer BFS hit depth cap ({MAX_TRANSITIVE_DEPTH} hops); deeper paths were not expanded"
        ));
    }

    // CHRONOS008: Forbidden imports (raw ImportRef + resolved EdgeKind::Imports target).
    for from_file in &all_files {
        if !in_scope(from_file) {
            continue;
        }
        let raw_imports = graph.file_imports(from_file);
        let resolved_edges = resolved_import_edges
            .get(from_file)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        evaluate_forbidden_imports_for_file(
            compiled,
            from_file,
            raw_imports,
            resolved_edges,
            &mut report,
        );
    }

    // CHRONOS009: File LOC and symbol complexity/fan/coverage thresholds.
    let mut sorted_nodes: Vec<&ChronosNode> = graph.all_nodes();
    sorted_nodes.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    for from_file in &all_files {
        if !in_scope(from_file) {
            continue;
        }
        let thresholds = compiled.effective_thresholds(from_file);
        if thresholds.is_empty() {
            continue;
        }
        if thresholds.skip_tests && is_test_file(from_file) {
            continue;
        }
        if let Some((limit, sev)) = thresholds.max_file_loc {
            let fallback = file_nodes.get(from_file).map_or(0, |n| n.location.end_line);
            let actual = file_loc_from_disk_or_node(graph, from_file, ws_root, fallback);
            if actual > limit {
                report.push_violation(build_threshold_violation(
                    "threshold:file_loc",
                    sev,
                    from_file,
                    None,
                    file_nodes.get(from_file).map(|n| n.id.clone()),
                    None,
                    "file_loc",
                    actual as f64,
                    limit as f64,
                    format!("File '{from_file}' has {actual} LOC (limit: {limit})"),
                ));
            }
        }
    }

    for node in sorted_nodes {
        if node.kind != NodeKind::Function {
            continue;
        }
        let file_rel = graph.normalize_file_path(&node.location.file);
        if !in_scope(&file_rel) {
            continue;
        }
        let thresholds = compiled.effective_thresholds(&file_rel);
        if thresholds.is_empty() || (thresholds.skip_tests && is_test_file(&file_rel)) {
            continue;
        }
        check_node_numeric_thresholds(node, &file_rel, &thresholds, &mut report);
        if let Some((min_pct, sev)) = thresholds.min_line_coverage_pct {
            match check_file_coverage_freshness(graph, &file_rel, ws_root) {
                CoverageFreshness::Unhydrated => {
                    report.add_unknown(format!(
                        "Coverage threshold skipped for '{file_rel}': coverage not hydrated; run chronos coverage"
                    ));
                }
                CoverageFreshness::Stale(reason) => {
                    report.add_unknown(reason);
                }
                CoverageFreshness::Fresh => match node.coverage.as_ref().and_then(|c| c.line_coverage_pct) {
                    None => {
                        report.add_unknown(format!(
                            "Coverage threshold skipped for '{}' in '{file_rel}': symbol has no coverable line data",
                            node.name
                        ));
                    }
                    Some(pct) if (pct as f64) < min_pct => {
                        report.push_violation(build_threshold_violation(
                            "threshold:min_line_coverage_pct",
                            sev,
                            &file_rel,
                            Some(node.name.clone()),
                            Some(node.id.clone()),
                            Some(node.location.start_line),
                            "line_coverage_pct",
                            pct as f64,
                            min_pct,
                            format!(
                                "Symbol '{}' has {pct:.1}% line coverage (minimum: {min_pct:.1}%)",
                                node.name
                            ),
                        ));
                    }
                    Some(_) => {}
                },
            }
        }
    }

    report.violations.sort_by(|a, b| {
        a.sarif_rule_id
            .cmp(&b.sarif_rule_id)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.message.cmp(&b.message))
    });
    Ok(report)
}

fn find_transitive_layer_violations(
    start_file: &str,
    from_layer: &CompiledLayer,
    layer_of: &HashMap<String, Option<&CompiledLayer>>,
    file_adj: &BTreeMap<String, Vec<FileDepEdge>>,
    direct_pairs: &HashSet<(String, String)>,
) -> (Vec<PolicyViolation>, bool) {
    struct TransitiveStep {
        file: String,
        path: Vec<String>,
        first_line: Option<usize>,
        first_kind: &'static str,
        first_prov: EdgeProvenance,
    }
    let mut visited: HashSet<String> = HashSet::new();
    visited.insert(start_file.to_string());
    let mut queue: VecDeque<TransitiveStep> = VecDeque::new();
    let mut truncated = false;
    let mut out = Vec::new();
    let mut reported_targets: HashSet<String> = HashSet::new();

    if let Some(first_edges) = file_adj.get(start_file) {
        for e in first_edges {
            if visited.insert(e.to_file.clone()) {
                queue.push_back(TransitiveStep {
                    file: e.to_file.clone(),
                    path: vec![start_file.to_string(), e.to_file.clone()],
                    first_line: e.line,
                    first_kind: e.edge_kind,
                    first_prov: e.provenance,
                });
            }
        }
    }

    while let Some(step) = queue.pop_front() {
        let hops = step.path.len().saturating_sub(1);
        if hops >= 2 {
            let to_layer = layer_of.get(&step.file).copied().flatten();
            let tl_name = to_layer.map(|l| l.name.as_str());
            if !from_layer.allows_dependency(tl_name)
                && !direct_pairs.contains(&(start_file.to_string(), step.file.clone()))
                && reported_targets.insert(step.file.clone())
            {
                out.push(build_layer_violation(
                    from_layer,
                    start_file,
                    None,
                    None,
                    &step.file,
                    tl_name,
                    None,
                    step.first_kind,
                    Some(step.first_prov.as_str()),
                    step.first_line,
                    step.path,
                ));
                continue;
            }
        }
        if hops >= MAX_TRANSITIVE_DEPTH {
            if file_adj.get(&step.file).is_some_and(|nbrs| !nbrs.is_empty()) {
                truncated = true;
            }
            continue;
        }
        if let Some(nbrs) = file_adj.get(&step.file) {
            for e in nbrs {
                if visited.insert(e.to_file.clone()) {
                    let mut next_path = step.path.clone();
                    next_path.push(e.to_file.clone());
                    queue.push_back(TransitiveStep {
                        file: e.to_file.clone(),
                        path: next_path,
                        first_line: step.first_line,
                        first_kind: step.first_kind,
                        first_prov: step.first_prov,
                    });
                }
            }
        }
    }

    (out, truncated)
}

fn evaluate_forbidden_imports_for_file(
    compiled: &CompiledPolicy,
    from_file: &str,
    raw_imports: &[ImportRef],
    resolved_edges: &[FileDepEdge],
    report: &mut PolicyReport,
) {
    for rule in &compiled.forbidden_imports {
        if !rule.from.is_match(from_file) {
            continue;
        }
        let mut resolved_by_line: HashMap<usize, Vec<String>> = HashMap::new();
        for edge in resolved_edges {
            if rule.deny.is_match(&edge.to_file) && !rule.allow.is_match(&edge.to_file) {
                if let Some(ln) = edge.line {
                    resolved_by_line
                        .entry(ln)
                        .or_default()
                        .push(edge.to_file.clone());
                }
                report.push_violation(build_forbidden_import_violation(
                    rule,
                    from_file,
                    Some(&edge.to_file),
                    &edge.to_file,
                    "IMPORTS",
                    Some(edge.provenance.as_str()),
                    edge.line,
                ));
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
                report.push_violation(build_forbidden_import_violation(
                    rule,
                    from_file,
                    None,
                    &matched,
                    "RAW_IMPORT",
                    Some(EdgeProvenance::Ast.as_str()),
                    line,
                ));
            }
        }
    }
}

/// Return true if a raw `ImportRef` plausibly corresponds to one of the resolved forbidden targets
/// already emitted on the same source line (avoids duplicate spam while preserving distinct same-line imports).
pub(crate) fn raw_import_covered_by_resolved(imp: &ImportRef, resolved_targets: &[String]) -> bool {
    let spec_norm = imp.source_module.trim().replace('\\', "/").replace("::", "/");
    let spec_tail = spec_norm
        .rsplit('/')
        .next()
        .unwrap_or(&spec_norm)
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or_else(|| spec_norm.rsplit('/').next().unwrap_or(&spec_norm));
    if spec_tail.is_empty() {
        return false;
    }
    resolved_targets.iter().any(|to_file| {
        let target_stem = Path::new(to_file)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("");
        target_stem == spec_tail
            || (target_stem == "index"
                && to_file
                    .rsplit_once('/')
                    .and_then(|(d, _)| d.rsplit('/').next())
                    == Some(spec_tail))
            || (target_stem == "mod"
                && to_file
                    .rsplit_once('/')
                    .and_then(|(d, _)| d.rsplit('/').next())
                    == Some(spec_tail))
            || (target_stem == "__init__"
                && to_file
                    .rsplit_once('/')
                    .and_then(|(d, _)| d.rsplit('/').next())
                    == Some(spec_tail))
    })
}

/// Match a raw `ImportRef` against `rule.deny` while honoring `rule.allow` carve-outs.
pub(crate) fn match_raw_import_rule(rule: &CompiledForbiddenImport, imp: &ImportRef) -> Option<String> {
    let mod_name = imp.source_module.trim();
    if mod_name.is_empty() {
        return None;
    }
    if rule.allow.is_match(mod_name) {
        return None;
    }
    // Check item-level forms (`mod::Item` / `mod.Item`) so narrow `allow` carve-outs work.
    if !imp.imported_names.is_empty() {
        let mut first_denied: Option<String> = None;
        let mut all_allowed = true;
        for name in &imp.imported_names {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                continue;
            }
            let colon_form = format!("{mod_name}::{trimmed}");
            let dot_form = format!("{mod_name}.{trimmed}");
            let item_allowed = rule.allow.is_match(&colon_form) || rule.allow.is_match(&dot_form);
            if !item_allowed {
                all_allowed = false;
                if first_denied.is_none() {
                    if rule.deny.is_match(&colon_form) {
                        first_denied = Some(colon_form);
                    } else if rule.deny.is_match(&dot_form) {
                        first_denied = Some(dot_form);
                    }
                }
            }
        }
        if all_allowed {
            return None;
        }
        if let Some(hit) = first_denied {
            return Some(hit);
        }
    }
    rule.deny.is_match(mod_name).then(|| mod_name.to_string())
}

fn check_node_numeric_thresholds(
    node: &ChronosNode,
    file_rel: &str,
    thresholds: &super::config::EffectiveThresholds,
    report: &mut PolicyReport,
) {
    let h = &node.heuristics;
    let line = Some(node.location.start_line);
    type MetricCheck<'a> = (&'a str, Option<(f64, PolicySeverity)>, f64);
    let checks: [MetricCheck<'_>; 6] = [
        ("cyclomatic", thresholds.max_cyclomatic.map(|(v, s)| (v as f64, s)), h.cyclomatic_complexity as f64),
        ("fan_in", thresholds.max_fan_in.map(|(v, s)| (v as f64, s)), h.fan_in as f64),
        ("fan_out", thresholds.max_fan_out.map(|(v, s)| (v as f64, s)), h.fan_out as f64),
        ("loop_depth", thresholds.max_loop_depth.map(|(v, s)| (v as f64, s)), h.loop_depth as f64),
        ("transitive_loop_depth", thresholds.max_transitive_loop_depth.map(|(v, s)| (v as f64, s)), h.transitive_loop_depth as f64),
        ("cognitive_load", thresholds.max_cognitive_load, h.cognitive_load_score as f64),
    ];
    for (metric, limit_opt, actual) in checks {
        if let Some((limit, sev)) = limit_opt {
            if actual > limit {
                report.push_violation(build_threshold_violation(
                    &format!("threshold:max_{metric}"),
                    sev,
                    file_rel,
                    Some(node.name.clone()),
                    Some(node.id.clone()),
                    line,
                    metric,
                    actual,
                    limit,
                    format!("Symbol '{}' has {metric}={actual} (limit: {limit})", node.name),
                ));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_layer_violation(
    from_layer: &CompiledLayer,
    from_file: &str,
    from_symbol: Option<String>,
    node_id: Option<&NodeId>,
    to_file: &str,
    to_layer: Option<&str>,
    to_symbol: Option<String>,
    edge_kind: &str,
    provenance: Option<&str>,
    line: Option<usize>,
    path_hops: Vec<String>,
) -> PolicyViolation {
    let target_desc = to_layer.unwrap_or("<unlayered>");
    let default_msg = if path_hops.len() > 2 {
        format!(
            "Transitive layer violation: '{}' (layer '{}') reaches '{}' (layer '{}') via {}",
            from_file,
            from_layer.name,
            to_file,
            target_desc,
            path_hops.join(" -> ")
        )
    } else {
        format!(
            "Layer violation: '{}' (layer '{}') must not depend on '{}' (layer '{}') via {edge_kind}",
            from_file, from_layer.name, to_file, target_desc
        )
    };
    let message = from_layer
        .message
        .as_deref()
        .map(|m| format!("{m} ({default_msg})"))
        .unwrap_or(default_msg);
    PolicyViolation {
        rule_id: format!("layer:{}", from_layer.name),
        sarif_rule_id: PolicyRuleKind::LayerBoundary.sarif_rule_id().to_string(),
        kind: PolicyRuleKind::LayerBoundary,
        severity: from_layer.severity,
        file: from_file.to_string(),
        symbol: from_symbol.clone(),
        node_id: node_id.cloned(),
        line,
        message,
        remediation: Some(format!(
            "Route dependency through an allowed layer for '{}' or update chronos.toml",
            from_layer.name
        )),
        edge_path: Some(PolicyEdgePath {
            from_file: from_file.to_string(),
            from_layer: Some(from_layer.name.clone()),
            from_symbol,
            to_file: Some(to_file.to_string()),
            to_layer: to_layer.map(str::to_string),
            to_symbol,
            edge_kind: edge_kind.to_string(),
            provenance: provenance.map(str::to_string),
            line,
            path_hops,
        }),
        metric: None,
        actual: None,
        limit: None,
    }
}

pub(crate) fn build_forbidden_import_violation(
    rule: &CompiledForbiddenImport,
    from_file: &str,
    to_file: Option<&str>,
    target_display: &str,
    edge_kind: &str,
    provenance: Option<&str>,
    line: Option<usize>,
) -> PolicyViolation {
    let default_msg = format!(
        "Forbidden import '{}' matched rule '{}' in '{}'",
        target_display, rule.id, from_file
    );
    let message = rule
        .message
        .as_deref()
        .map(|m| format!("{m} ({default_msg})"))
        .unwrap_or(default_msg);
    PolicyViolation {
        rule_id: format!("forbidden:{}", rule.id),
        sarif_rule_id: PolicyRuleKind::ForbiddenImport.sarif_rule_id().to_string(),
        kind: PolicyRuleKind::ForbiddenImport,
        severity: rule.severity,
        file: from_file.to_string(),
        symbol: None,
        node_id: None,
        line,
        message,
        remediation: Some(format!(
            "Remove forbidden import '{}' or add an explicit allow carve-out in rule '{}'",
            target_display, rule.id
        )),
        edge_path: Some(PolicyEdgePath {
            from_file: from_file.to_string(),
            from_layer: None,
            from_symbol: None,
            to_file: to_file.map(str::to_string),
            to_layer: None,
            to_symbol: to_file.is_none().then(|| target_display.to_string()),
            edge_kind: edge_kind.to_string(),
            provenance: provenance.map(str::to_string),
            line,
            path_hops: vec![from_file.to_string(), target_display.to_string()],
        }),
        metric: None,
        actual: None,
        limit: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_threshold_violation(
    rule_id: &str,
    severity: PolicySeverity,
    file: &str,
    symbol: Option<String>,
    node_id: Option<NodeId>,
    line: Option<usize>,
    metric: &str,
    actual: f64,
    limit: f64,
    message: String,
) -> PolicyViolation {
    PolicyViolation {
        rule_id: rule_id.to_string(),
        sarif_rule_id: PolicyRuleKind::Threshold.sarif_rule_id().to_string(),
        kind: PolicyRuleKind::Threshold,
        severity,
        file: file.to_string(),
        symbol,
        node_id,
        line,
        message,
        remediation: Some(format!(
            "Refactor to keep {metric} within configured threshold ({limit}) or adjust chronos.toml"
        )),
        edge_path: None,
        metric: Some(metric.to_string()),
        actual: Some(actual),
        limit: Some(limit),
    }
}

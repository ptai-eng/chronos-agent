//! # Single-Pass PR-Ready Git Diff Blast-Radius
//!
//! Indexes the entire workspace read-only via `WorkspaceSession::open_in_memory`,
//! runs real `ModuleSignature` contract diffing, checks missing `CO_CHANGES_WITH`
//! partners (including non-AST files), and emits JSON, Markdown, Text, SARIF 2.1.0,
//! and static HTML in a single indexing pass.

use crate::commands::diff_audit_policy::{
    evaluate_diff_policy, hydrate_diff_coverage, resolve_symbol_fresh_coverage,
};
use crate::commands::git_diff::{
    fetch_git_diff, git_show_file, parse_unified_diff_files, read_head_source, resolve_diff_mode,
};
use anyhow::{Context, Result};
use chronos_core::{
    ast::dispatcher::LanguageDispatcher,
    blast_radius::{
        diff_report::{
            build_diff_findings, normalize_rel_path, ChangedFileRecord, ChangedSymbolRecord,
            ContractBreakFinding, DiffChangeType, DiffExportPayload, DiffRiskSummary,
            FailThreshold, MissingCoChangePartner,
        },
        diff_report_policy::diff_findings_from_policy,
        impact_matrix::{AffectedNode, CoverageReport, ImpactAnalyzer, RiskZone, StructuredFinding},
    },
    contract::signature::ModuleSignature,
    graph::{
        git_coupling::mine_git_co_changes,
        query::VerificationSurface,
        schema::{ChronosGraph, NodeId, NodeKind},
    },
    policy::load_policy,
    session::WorkspaceSession,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Primary output format for `chronos diff`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffFormat {
    Text,
    Json,
    Markdown,
    Sarif,
    Html,
}

impl DiffFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "text" | "txt" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "markdown" | "md" => Ok(Self::Markdown),
            "sarif" => Ok(Self::Sarif),
            "html" => Ok(Self::Html),
            other => anyhow::bail!(
                "Invalid --format '{}'. Expected one of: text, json, markdown, sarif, html",
                other
            ),
        }
    }
}

/// Complete CLI invocation options for `chronos diff`.
#[derive(Debug, Clone)]
pub struct DiffOptions {
    pub workspace: PathBuf,
    pub staged: bool,
    pub commit: Option<String>,
    pub range: Option<String>,
    pub base: Option<String>,
    pub head: Option<String>,
    pub format: DiffFormat,
    pub output: Option<PathBuf>,
    pub json_out: Option<PathBuf>,
    pub markdown_out: Option<PathBuf>,
    pub sarif_out: Option<PathBuf>,
    pub html_out: Option<PathBuf>,
    pub ci: bool,
    pub fail_on: FailThreshold,
    pub min_cochange: usize,
    pub max_files: usize,
    pub coverage: Option<PathBuf>,
    pub strip_prefix: Option<String>,
    pub policy_config: Option<PathBuf>,
}

/// Core single-pass workspace PR diff analyzer returning both `DiffExportPayload` and `ChronosGraph`.
pub fn analyze_diff_workspace(opts: &DiffOptions) -> Result<(DiffExportPayload, ChronosGraph)> {
    // Fail closed immediately (exit 2) on malformed chronos.toml or missing explicit --policy-config.
    let loaded_policy = load_policy(&opts.workspace, opts.policy_config.as_deref())?;
    let mode = resolve_diff_mode(
        opts.staged,
        opts.commit.clone(),
        opts.range.clone(),
        opts.base.clone(),
        opts.head.clone(),
    )?;
    let git_diff = fetch_git_diff(&opts.workspace, &mode)?;
    let parsed_files = parse_unified_diff_files(&git_diff.diff_text);

    // Read-only workspace open loads persisted SQLite v4 imports/coverage with :memory: fallback.
    let mut session = WorkspaceSession::open(opts.workspace.clone(), true)?;
    session.ensure_indexed(None, opts.max_files)?;
    let cov_hydration_unknowns = hydrate_diff_coverage(
        &mut session,
        &opts.workspace,
        opts.coverage.as_deref(),
        opts.strip_prefix.as_deref(),
    )?;
    let graph = session.graph;
    let mut stale_cov_files: HashSet<String> = HashSet::new();
    let mut cov_freshness_unknowns: Vec<String> = cov_hydration_unknowns;

    let mut dispatcher = LanguageDispatcher::new()?;
    let mut changed_files: Vec<ChangedFileRecord> = Vec::new();
    let mut changed_file_set: HashSet<String> = HashSet::new();
    let mut discovered_symbols: HashMap<(String, String), (usize, usize, DiffChangeType)> =
        HashMap::new();
    let mut contract_breaks: Vec<ContractBreakFinding> = Vec::new();
    let mut breaking_symbol_keys: HashSet<(String, String)> = HashSet::new();

    for pf in &parsed_files {
        let Some(rel_path) = pf.primary_rel_path() else {
            continue;
        };
        let rel_norm = rel_path.trim_start_matches("./").replace('\\', "/");
        let is_ast = LanguageDispatcher::is_supported(Path::new(&rel_norm));
        changed_file_set.insert(rel_norm.clone());
        if let Some(ref old_p) = pf.old_path {
            changed_file_set.insert(old_p.trim_start_matches("./").replace('\\', "/"));
        }

        changed_files.push(ChangedFileRecord {
            path: rel_norm.clone(),
            change_type: pf.change_type,
            is_ast_supported: is_ast,
            added_lines: pf.added_lines.clone(),
            deleted_lines: pf.deleted_lines.clone(),
        });

        if !is_ast {
            continue;
        }

        let old_src = pf
            .old_path
            .as_deref()
            .and_then(|op| git_show_file(&opts.workspace, &git_diff.base_ref, op));
        let new_src = pf
            .new_path
            .as_deref()
            .and_then(|np| read_head_source(&opts.workspace, git_diff.head_ref.as_deref(), np));

        let old_parsed = old_src
            .as_deref()
            .and_then(|src| dispatcher.parse_source(Path::new(&rel_norm), src).ok());
        let new_parsed = new_src
            .as_deref()
            .and_then(|src| dispatcher.parse_source(Path::new(&rel_norm), src).ok());

        // Real contract diff using `ModuleSignature::from_parsed_module`
        if let Some(ref op) = old_parsed {
            let old_sig = ModuleSignature::from_parsed_module(op, old_src.as_deref().unwrap_or(""));
            let new_sig = match (&new_parsed, &new_src) {
                (Some(np), Some(ns)) => ModuleSignature::from_parsed_module(np, ns),
                _ => ModuleSignature {
                    file_path: rel_norm.clone(),
                    interface_hash: 0,
                    exports: HashMap::new(),
                    api_routes: Vec::new(),
                },
            };
            if let Some(sig_diff) = old_sig.diff(&new_sig) {
                for ch in sig_diff.changed_exports {
                    let line = new_parsed
                        .as_ref()
                        .and_then(|np| {
                            np.functions
                                .iter()
                                .chain(np.classes.iter())
                                .find(|f| f.id == ch.node_id)
                                .or_else(|| np.functions.iter().find(|f| f.name == ch.name))
                                .map(|f| f.location.start_line)
                        })
                        .unwrap_or(1);
                    breaking_symbol_keys.insert((rel_norm.clone(), ch.name.clone()));
                    contract_breaks.push(ContractBreakFinding {
                        file: rel_norm.clone(),
                        line,
                        symbol: ch.name,
                        kind: "signature_changed".to_string(),
                        old_signature: Some(ch.old_signature),
                        new_signature: Some(ch.new_signature),
                        direct_callers: 0,
                    });
                }
                for (idx, rem) in sig_diff.removed_exports.into_iter().enumerate() {
                    let rem_id = sig_diff.removed_export_ids.get(idx);
                    let old_node = rem_id
                        .and_then(|id| {
                            op.functions
                                .iter()
                                .chain(op.classes.iter())
                                .find(|f| &f.id == id)
                        })
                        .or_else(|| op.functions.iter().find(|f| f.name == rem));
                    let line = old_node.map(|n| n.location.start_line).unwrap_or(1);
                    let end_line = old_node.map(|n| n.location.end_line).unwrap_or(line);
                    let old_sig_txt = rem_id
                        .and_then(|id| old_sig.export_by_id(id))
                        .or_else(|| old_sig.find_exports_by_name(&rem).into_iter().next())
                        .map(|f| f.signature_text.clone());
                    breaking_symbol_keys.insert((rel_norm.clone(), rem.clone()));
                    discovered_symbols
                        .entry((rel_norm.clone(), rem.clone()))
                        .or_insert((line, end_line, DiffChangeType::Deleted));
                    contract_breaks.push(ContractBreakFinding {
                        file: rel_norm.clone(),
                        line,
                        symbol: rem,
                        kind: "function_removed".to_string(),
                        old_signature: old_sig_txt,
                        new_signature: None,
                        direct_callers: 0,
                    });
                }
                for rem_route in sig_diff.removed_routes {
                    let line = op
                        .api_routes
                        .iter()
                        .find(|r| r.name == rem_route)
                        .map(|r| r.location.start_line)
                        .unwrap_or(1);
                    contract_breaks.push(ContractBreakFinding {
                        file: rel_norm.clone(),
                        line,
                        symbol: rem_route.clone(),
                        kind: "route_removed".to_string(),
                        old_signature: Some(rem_route),
                        new_signature: None,
                        direct_callers: 0,
                    });
                }
            }
        }

        // Map added lines & deletion anchors against new AST
        if let Some(ref np) = new_parsed {
            let new_probe_lines: Vec<usize> = pf
                .added_lines
                .iter()
                .chain(pf.deletion_anchors.iter())
                .copied()
                .collect();
            for node in np
                .functions
                .iter()
                .chain(np.classes.iter())
                .chain(np.api_routes.iter())
            {
                let overlaps = new_probe_lines
                    .iter()
                    .any(|&ln| ln >= node.location.start_line && ln <= node.location.end_line);
                if overlaps {
                    let ct = if pf.change_type == DiffChangeType::Added {
                        DiffChangeType::Added
                    } else {
                        DiffChangeType::Modified
                    };
                    discovered_symbols.insert(
                        (rel_norm.clone(), node.name.clone()),
                        (node.location.start_line, node.location.end_line, ct),
                    );
                }
            }
        }

        // Map deleted lines against old AST (deleted files & deleted functions)
        if let Some(ref op) = old_parsed {
            if !pf.deleted_lines.is_empty() {
                for node in op
                    .functions
                    .iter()
                    .chain(op.classes.iter())
                    .chain(op.api_routes.iter())
                {
                    let overlaps = pf
                        .deleted_lines
                        .iter()
                        .any(|&ln| ln >= node.location.start_line && ln <= node.location.end_line);
                    if overlaps {
                        let key = (rel_norm.clone(), node.name.clone());
                        let still_exists = new_parsed.as_ref().is_some_and(|np| {
                            np.functions
                                .iter()
                                .chain(np.classes.iter())
                                .chain(np.api_routes.iter())
                                .any(|n| n.name == node.name)
                        });
                        let ct = if !still_exists {
                            DiffChangeType::Deleted
                        } else {
                            DiffChangeType::Modified
                        };
                        discovered_symbols.entry(key).or_insert((
                            node.location.start_line,
                            node.location.end_line,
                            ct,
                        ));
                    }
                }
            }
        }
    }

    let all_nodes = graph.all_nodes();
    let mut node_lookup: HashMap<(String, String), NodeId> = HashMap::new();
    let mut fallback_by_name: HashMap<String, NodeId> = HashMap::new();
    for n in &all_nodes {
        if matches!(n.kind, NodeKind::Function | NodeKind::Class | NodeKind::ApiRoute) {
            let rel = normalize_rel_path(&opts.workspace, &n.location.file);
            node_lookup.insert((rel, n.name.clone()), n.id.clone());
            fallback_by_name
                .entry(n.name.clone())
                .or_insert_with(|| n.id.clone());
        }
    }

    let analyzer = ImpactAnalyzer::new(&graph);
    let mut changed_symbols: Vec<ChangedSymbolRecord> = Vec::new();
    let mut individual_scores: Vec<f32> = Vec::new();
    let mut max_pagerank = 0.0_f64;
    let mut any_hot_path = false;
    let mut any_contract_breaking = !contract_breaks.is_empty();
    let mut all_routes: HashSet<String> = HashSet::new();
    let mut all_direct_callers: HashSet<String> = HashSet::new();
    let mut all_transitive_callers: HashSet<String> = HashSet::new();
    let mut dedup_affected: HashMap<(String, usize, String), AffectedNode> = HashMap::new();
    let mut seen_surfaces: HashSet<String> = HashSet::new();
    let mut all_surfaces: Vec<VerificationSurface> = Vec::new();
    let mut seen_findings: HashSet<String> = HashSet::new();
    let mut all_structured: Vec<StructuredFinding> = Vec::new();

    let mut sorted_keys: Vec<_> = discovered_symbols.into_iter().collect();
    sorted_keys.sort_by(|a, b| a.0.cmp(&b.0));

    for ((rel_file, sym_name), (start_line, end_line, change_type)) in sorted_keys {
        let is_cb = breaking_symbol_keys.contains(&(rel_file.clone(), sym_name.clone()));
        if is_cb {
            any_contract_breaking = true;
        }
        let matched_id = node_lookup
            .get(&(rel_file.clone(), sym_name.clone()))
            .or_else(|| {
                if change_type != DiffChangeType::Deleted {
                    fallback_by_name.get(&sym_name)
                } else {
                    None
                }
            });

        if let Some(node_id) = matched_id {
            let node = graph.get_node(node_id);
            let impact = analyzer.analyze(node_id, is_cb);
            let tests: Vec<String> = graph
                .find_covering_tests(node_id)
                .into_iter()
                .map(|t| t.name.clone())
                .collect();

            individual_scores.push(impact.impact_score);
            max_pagerank = max_pagerank.max(impact.pagerank_score);
            any_hot_path |= impact.hot_path_affected;
            let mut sym_routes = impact.affected_routes.clone();
            if let Some(n) = node {
                if n.kind == NodeKind::ApiRoute && !sym_routes.contains(&n.name) {
                    sym_routes.push(n.name.clone());
                }
            }
            for r in &sym_routes {
                all_routes.insert(r.clone());
            }
            for caller in graph.callers_of(node_id) {
                all_direct_callers.insert(caller.id.to_string());
            }
            for an in impact.affected_nodes {
                let norm_f = normalize_rel_path(&opts.workspace, Path::new(&an.file));
                if an.reason.starts_with("Transitive caller") {
                    all_transitive_callers
                        .insert(format!("{}:{}:{}", norm_f, an.line, an.node_name));
                }
                let key = (norm_f.clone(), an.line, an.node_name.clone());
                let normalized_an = AffectedNode { file: norm_f, ..an };
                dedup_affected
                    .entry(key)
                    .and_modify(|e| {
                        if normalized_an.impact_score > e.impact_score {
                            e.impact_score = normalized_an.impact_score;
                            e.reason = normalized_an.reason.clone();
                        }
                        if normalized_an.risk_zone > e.risk_zone {
                            e.risk_zone = normalized_an.risk_zone.clone();
                        }
                    })
                    .or_insert(normalized_an);
            }
            for mut surf in impact.verification_surfaces {
                surf.file = normalize_rel_path(&opts.workspace, Path::new(&surf.file));
                let key = format!("{}:{}:{}", surf.surface_kind, surf.file, surf.name);
                if seen_surfaces.insert(key) {
                    all_surfaces.push(surf);
                }
            }
            for mut sf in impact.structured_findings {
                sf.file = normalize_rel_path(&opts.workspace, Path::new(&sf.file));
                let key = format!("{}:{}:{}", sf.file, sf.line, sf.short_summary);
                if seen_findings.insert(key) {
                    all_structured.push(sf);
                }
            }
            for cb in &mut contract_breaks {
                if cb.file == rel_file && cb.symbol == sym_name {
                    cb.direct_callers = impact.direct_callers_count;
                }
            }

            let h = node.map(|n| &n.heuristics);
            let line_coverage_pct = resolve_symbol_fresh_coverage(
                &graph, &opts.workspace, &rel_file, node_id,
                &mut stale_cov_files, &mut cov_freshness_unknowns,
            );
            changed_symbols.push(ChangedSymbolRecord {
                symbol: sym_name,
                file: rel_file,
                start_line: start_line.max(1),
                end_line: end_line.max(start_line.max(1)),
                change_type,
                risk_level: impact.overall_risk.label().to_string(),
                impact_score: impact.impact_score,
                pagerank_score: impact.pagerank_score,
                direct_callers: impact.direct_callers_count,
                transitive_callers: impact.transitive_callers_count,
                contract_breaking: is_cb,
                hot_path_affected: impact.hot_path_affected,
                affected_routes: sym_routes,
                recommended_tests: tests,
                cyclomatic_complexity: h.map(|x| x.cyclomatic_complexity).unwrap_or(0),
                transitive_loop_depth: h.map(|x| x.transitive_loop_depth).unwrap_or(0),
                linear_scan_in_loop: h.map(|x| x.linear_scan_in_loop).unwrap_or(0),
                alloc_in_loop: h.map(|x| x.alloc_in_loop).unwrap_or(0),
                line_coverage_pct,
            });
        } else {
            let score = if is_cb { 0.60 } else { 0.05 };
            let risk = RiskZone::from_score(score);
            individual_scores.push(score);
            changed_symbols.push(ChangedSymbolRecord {
                symbol: sym_name,
                file: rel_file,
                start_line: start_line.max(1),
                end_line: end_line.max(start_line.max(1)),
                change_type,
                risk_level: risk.label().to_string(),
                impact_score: score,
                pagerank_score: 0.0,
                direct_callers: 0,
                transitive_callers: 0,
                contract_breaking: is_cb,
                hot_path_affected: false,
                affected_routes: vec![],
                recommended_tests: vec![],
                cyclomatic_complexity: 0,
                transitive_loop_depth: 0,
                linear_scan_in_loop: 0,
                alloc_in_loop: 0,
                line_coverage_pct: None,
            });
        }
    }

    for cb in &contract_breaks {
        if cb.kind == "route_removed" {
            all_routes.insert(cb.symbol.clone());
            individual_scores.push(0.75);
        }
    }

    // 5th-Dimension missing CO_CHANGES_WITH across ALL changed files (AST & non-AST)
    let raw_co_changes = mine_git_co_changes(&opts.workspace, 200);
    let mut seen_cc: HashSet<(String, String)> = HashSet::new();
    let mut missing_co_changes: Vec<MissingCoChangePartner> = Vec::new();
    for pair in raw_co_changes {
        if pair.confidence_pct < opts.min_cochange {
            continue;
        }
        let a = pair.file_a.trim_start_matches("./").replace('\\', "/");
        let b = pair.file_b.trim_start_matches("./").replace('\\', "/");
        if changed_file_set.contains(&a)
            && !changed_file_set.contains(&b)
            && opts.workspace.join(&b).exists()
            && seen_cc.insert((a.clone(), b.clone()))
        {
            missing_co_changes.push(MissingCoChangePartner {
                changed_file: a,
                partner_file: b,
                confidence_pct: pair.confidence_pct,
                shared_commits: pair.shared_commits,
            });
        }
    }
    missing_co_changes.sort_by(|a, b| {
        b.confidence_pct
            .cmp(&a.confidence_pct)
            .then_with(|| b.shared_commits.cmp(&a.shared_commits))
            .then_with(|| a.changed_file.cmp(&b.changed_file))
            .then_with(|| a.partner_file.cmp(&b.partner_file))
    });

    individual_scores.sort_by(|a, b| a.total_cmp(b));
    let max_score = individual_scores.pop().unwrap_or(0.0);
    let compound_bonus: f32 = individual_scores
        .iter()
        .map(|&s| s * 0.15)
        .sum::<f32>()
        .min(0.40);
    let cochange_floor: f32 = if missing_co_changes.iter().any(|c| c.confidence_pct >= 80) {
        0.30
    } else {
        0.0
    };
    let compound_score = (max_score + compound_bonus).max(cochange_floor).min(1.0);

    let (policy_violations, policy_unknowns, policy_blocked) =
        evaluate_diff_policy(&graph, &loaded_policy, &changed_file_set)?;
    let (coverage, mut residual_unknowns, uncertainty) = CoverageReport::from_graph(&graph);
    residual_unknowns.extend(git_diff.warnings);
    for u in cov_freshness_unknowns.into_iter().chain(policy_unknowns) {
        if !residual_unknowns.contains(&u) { residual_unknowns.push(u); }
    }

    let overall_risk = RiskZone::from_score(compound_score);
    let gate_blocked = opts.ci && (opts.fail_on.exceeds(&overall_risk) || policy_blocked);

    let mut affected_nodes: Vec<AffectedNode> = dedup_affected.into_values().collect();
    affected_nodes.sort_by(|a, b| {
        b.impact_score
            .partial_cmp(&a.impact_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.node_name.cmp(&b.node_name))
    });
    changed_symbols.sort_by(|a, b| {
        b.impact_score
            .partial_cmp(&a.impact_score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    let mut affected_routes: Vec<String> = all_routes.into_iter().collect();
    affected_routes.sort();

    let mut findings = build_diff_findings(
        &changed_symbols,
        &contract_breaks,
        &missing_co_changes,
        &all_surfaces,
    );
    findings.extend(diff_findings_from_policy(&policy_violations));

    let payload = DiffExportPayload {
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        workspace_root: opts.workspace.to_string_lossy().replace('\\', "/"),
        diff_spec: git_diff.diff_spec,
        merge_base: git_diff.merge_base,
        min_cochange_pct: opts.min_cochange,
        changed_files,
        changed_symbols,
        affected_nodes,
        affected_routes,
        contract_breaks,
        missing_co_changes,
        verification_surfaces: all_surfaces,
        structured_findings: all_structured,
        findings,
        policy_violations,
        coverage,
        residual_unknowns,
        summary: DiffRiskSummary {
            overall_risk: overall_risk.clone(),
            overall_risk_label: overall_risk.label().to_string(),
            impact_score: compound_score,
            confidence_interval: (
                (compound_score - uncertainty).max(0.0),
                (compound_score + uncertainty).min(1.0),
            ),
            pagerank_score: max_pagerank,
            direct_callers_count: all_direct_callers.len(),
            transitive_callers_count: all_transitive_callers.len(),
            hot_path_affected: any_hot_path,
            contract_breaking: any_contract_breaking,
            fail_on: opts.fail_on.as_str().to_string(),
            gate_blocked,
            exit_code: if gate_blocked { 1 } else { 0 },
        },
    };

    Ok((payload, graph))
}

fn write_output_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("Failed to create directory {}", parent.display()))?;
        }
    }
    std::fs::write(path, content)
        .with_context(|| format!("Failed to write output file {}", path.display()))
}

fn render_format(
    fmt: DiffFormat,
    payload: &DiffExportPayload,
    graph: &ChronosGraph,
) -> Result<String> {
    match fmt {
        DiffFormat::Text => Ok(payload.format_text()),
        DiffFormat::Json => Ok(payload.format_json()),
        DiffFormat::Markdown => Ok(payload.format_markdown()),
        DiffFormat::Sarif => Ok(chronos_core::blast_radius::sarif::export_sarif(payload)),
        DiffFormat::Html => Ok(chronos_core::blast_radius::html_report::generate_diff_html(
            payload, graph,
        )),
    }
}

/// Execute single-pass `chronos diff`, emit primary + sidecar outputs, and return exit code (`0` or `1`).
pub fn execute_diff(opts: &DiffOptions) -> Result<i32> {
    let (payload, graph) = analyze_diff_workspace(opts)?;

    let primary = render_format(opts.format, &payload, &graph)?;
    if let Some(ref out_path) = opts.output {
        write_output_file(out_path, &primary)?;
    } else {
        println!("{primary}");
    }

    if let Some(ref p) = opts.json_out {
        write_output_file(p, &payload.format_json())?;
    }
    if let Some(ref p) = opts.markdown_out {
        write_output_file(p, &payload.format_markdown())?;
    }
    if let Some(ref p) = opts.sarif_out {
        let sarif = render_format(DiffFormat::Sarif, &payload, &graph)?;
        write_output_file(p, &sarif)?;
    }
    if let Some(ref p) = opts.html_out {
        let html = render_format(DiffFormat::Html, &payload, &graph)?;
        write_output_file(p, &html)?;
    }

    Ok(payload.summary.exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git command should run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo() -> TempDir {
        let dir = TempDir::new().unwrap();
        git_ok(dir.path(), &["init", "-b", "main"]);
        git_ok(dir.path(), &["config", "user.name", "Test Bot"]);
        git_ok(dir.path(), &["config", "user.email", "test@example.com"]);
        dir
    }

    #[test]
    fn test_pr_diff_cross_file_callers_contract_break_cochange_and_single_pass() {
        let dir = init_repo();
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src).unwrap();

        std::fs::write(
            src.join("core.ts"),
            "export function computeTotal(price: number): number {\n  return price * 2;\n}\n",
        )
        .unwrap();
        std::fs::write(
            src.join("caller.ts"),
            "import { computeTotal } from './core';\nexport function checkout(p: number): number {\n  return computeTotal(p);\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("config.json"), "{\"v\": 1}\n").unwrap();
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "c1"]);

        for i in 2..=3 {
            std::fs::write(
                src.join("core.ts"),
                format!(
                    "export function computeTotal(price: number): number {{\n  return price * {};\n}}\n",
                    i
                ),
            )
            .unwrap();
            std::fs::write(
                dir.path().join("config.json"),
                format!("{{\"v\": {}}}\n", i),
            )
            .unwrap();
            git_ok(dir.path(), &["add", "."]);
            git_ok(dir.path(), &["commit", "-m", &format!("c{i}")]);
        }

        git_ok(dir.path(), &["checkout", "-b", "feature/break"]);
        std::fs::write(
            src.join("core.ts"),
            "export function computeTotal(price: number, currency: string): number {\n  return price * 3;\n}\n",
        )
        .unwrap();
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", "break signature"]);

        let json_out = dir.path().join("out/diff.json");
        let md_out = dir.path().join("out/diff.md");
        let opts = DiffOptions {
            workspace: dir.path().to_path_buf(),
            staged: false,
            commit: None,
            range: None,
            base: Some("main".to_string()),
            head: Some("HEAD".to_string()),
            format: DiffFormat::Json,
            output: None,
            json_out: Some(json_out.clone()),
            markdown_out: Some(md_out.clone()),
            sarif_out: None,
            html_out: None,
            ci: true,
            fail_on: FailThreshold::High,
            min_cochange: 60,
            max_files: 500,
            coverage: None,
            strip_prefix: None,
            policy_config: None,
        };

        let (payload, _graph) = analyze_diff_workspace(&opts).unwrap();
        assert!(payload.merge_base.is_some());
        assert_eq!(payload.changed_symbols.len(), 1);
        let sym = &payload.changed_symbols[0];
        assert_eq!(sym.symbol, "computeTotal");
        assert!(sym.contract_breaking);
        assert!(sym.direct_callers >= 1);
        assert!(!payload.contract_breaks.is_empty());
        assert!(payload
            .missing_co_changes
            .iter()
            .any(|c| c.changed_file == "src/core.ts" && c.partner_file == "config.json"));
        assert!(payload.summary.gate_blocked);
        assert_eq!(payload.summary.exit_code, 1);

        let exit_code = execute_diff(&opts).unwrap();
        assert_eq!(exit_code, 1);
        assert!(json_out.exists() && md_out.exists());
    }
}

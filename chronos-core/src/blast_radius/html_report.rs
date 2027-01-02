//! # Single-File Static Offline HTML Report Generator (`< 2 MB`)
//!
//! Renders self-contained, zero-CDN HTML5 + interactive SVG reports for:
//! 1. `chronos export --html` (`generate_architecture_html`)
//! 2. `chronos diff --format html` / `--html-out` (`generate_diff_html`)
//! 3. `visualizer::generate_html_dashboard` (`generate_blast_radius_html`)
//!
//! Enforces strict CSP, XSS-safe `<script type="application/json">` escaping,
//! BiDi control-character sanitization, zero `innerHTML`, and automatic compaction
//! below `1.9 MB` (hard `< 2 MB` gate).

use crate::blast_radius::diff_report::{normalize_rel_path, DiffExportPayload};
use crate::blast_radius::html_template::{REPORT_CSS, REPORT_JS, STRICT_CSP};
use crate::blast_radius::impact_matrix::{BlastRadiusReport, RiskZone};
use crate::graph::query::GraphQueryEngine;
use crate::graph::schema::{ChronosGraph, EdgeKind, NodeId, NodeKind};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Soft compaction ceiling leaving headroom below the hard `2 MB` Exit Gate.
pub const MAX_HTML_BYTES: usize = 1_900_000;
const DEFAULT_MAX_NODES: usize = 2_500;
const DEFAULT_MAX_EDGES: usize = 6_000;

#[derive(Debug, Clone, Serialize)]
struct CompactNode {
    n: String,
    f: String,
    l: usize,
    k: u8,
    c: u16,
    pr: f32,
    fi: u32,
    fo: u32,
    cc: u32,
    ld: u32,
    r: u8,
}

#[derive(Debug, Clone, Serialize)]
struct BannerItem {
    level: &'static str,
    text: String,
}

#[derive(Debug, Clone, Serialize)]
struct KpiItem {
    label: String,
    value: String,
}

#[derive(Debug, Clone, Serialize)]
struct TableRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    badge_cls: Option<String>,
    cells: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
struct ReportTable {
    title: String,
    columns: Vec<String>,
    rows: Vec<TableRow>,
    empty: String,
}

#[derive(Debug, Clone, Serialize)]
struct ReportDocument {
    mode: &'static str,
    mode_label: &'static str,
    title: String,
    subtitle: String,
    risk: String,
    compacted: bool,
    banners: Vec<BannerItem>,
    kpis: Vec<KpiItem>,
    filters: Vec<String>,
    nodes: Vec<CompactNode>,
    edges: Vec<[usize; 3]>,
    tables: Vec<ReportTable>,
    chips_title: String,
    chips: Vec<String>,
}

/// Strip Unicode BiDi override/isolate control characters and NUL bytes.
pub fn strip_bidi_controls(input: &str) -> String {
    input
        .chars()
        .filter(|&c| {
            !matches!(
                c,
                '\u{0000}'
                    | '\u{061C}'
                    | '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
        })
        .collect()
}

/// HTML-escape text for safe insertion into `<title>` or text nodes.
pub fn html_escape(s: &str) -> String {
    strip_bidi_controls(s)
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// Escape serialized JSON so it can NEVER break out of `<script type="application/json">`.
pub fn escape_json_for_html_script(raw_json: &str) -> String {
    let cleaned = strip_bidi_controls(raw_json);
    let mut out = String::with_capacity(cleaned.len() + 32);
    for ch in cleaned.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            other => out.push(other),
        }
    }
    out
}

fn kind_code(kind: &NodeKind) -> u8 {
    match kind {
        NodeKind::File => 0,
        NodeKind::Class => 1,
        NodeKind::Function => 2,
        NodeKind::ApiRoute => 3,
        NodeKind::TypeDefinition => 4,
        NodeKind::TestCase => 5,
    }
}

fn risk_code(label: &str) -> u8 {
    match label {
        "CRITICAL" => 3,
        "HIGH" => 2,
        "MEDIUM" => 1,
        _ => 0,
    }
}

fn edge_code(kind: &EdgeKind) -> Option<usize> {
    match kind {
        EdgeKind::Calls => Some(0),
        EdgeKind::Tests => Some(1),
        EdgeKind::CoChangesWith => Some(2),
        EdgeKind::Exposes | EdgeKind::Implements => Some(0),
        _ => None,
    }
}

fn render_html_shell(doc: &ReportDocument) -> String {
    let safe_title = html_escape(&doc.title);
    let raw_json = serde_json::to_string(doc).unwrap_or_else(|_| "{}".to_string());
    let safe_json = escape_json_for_html_script(&raw_json);

    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"UTF-8\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"{csp}\">\n\
<title>{title}</title>\n\
<style>{css}</style>\n\
</head>\n\
<body>\n\
<div id=\"app\"></div>\n\
<script id=\"chronos-data\" type=\"application/json\">{json}</script>\n\
<script>{js}</script>\n\
</body>\n\
</html>\n",
        csp = STRICT_CSP,
        title = safe_title,
        css = REPORT_CSS,
        json = safe_json,
        js = REPORT_JS,
    )
}

fn render_with_budget(mut doc: ReportDocument, max_bytes: usize) -> String {
    let html = render_html_shell(&doc);
    if html.len() <= max_bytes {
        return html;
    }

    let caps: &[(usize, usize, usize)] = &[
        (1_200, 3_000, 400),
        (600, 1_500, 200),
        (250, 500, 100),
        (100, 200, 50),
    ];
    for &(n_cap, e_cap, row_cap) in caps {
        doc.compacted = true;
        if doc.nodes.len() > n_cap {
            doc.nodes.truncate(n_cap);
        }
        doc.edges.retain(|e| e[0] < doc.nodes.len() && e[1] < doc.nodes.len());
        if doc.edges.len() > e_cap {
            doc.edges.truncate(e_cap);
        }
        for t in &mut doc.tables {
            if t.rows.len() > row_cap {
                t.rows.truncate(row_cap);
            }
        }
        if !doc.banners.iter().any(|b| b.text.contains("Compacted")) {
            doc.banners.push(BannerItem {
                level: "warn",
                text: format!(
                    "Compacted offline payload to {} nodes / {} edges to remain under the 2 MB single-file budget.",
                    doc.nodes.len(),
                    doc.edges.len()
                ),
            });
        }
        let candidate = render_html_shell(&doc);
        if candidate.len() <= max_bytes {
            return candidate;
        }
    }
    render_html_shell(&doc)
}

fn extract_compact_graph(
    graph: &ChronosGraph,
    workspace_root: &Path,
    priority_symbols: &HashSet<String>,
    risk_by_symbol: &HashMap<String, u8>,
    file_to_cluster: &HashMap<String, u16>,
    max_nodes: usize,
    max_edges: usize,
) -> (Vec<CompactNode>, Vec<[usize; 3]>, bool) {
    let ranks = graph.compute_pagerank(20, 0.85);
    let mut ranked_nodes: Vec<(&crate::graph::schema::ChronosNode, f64, bool)> = graph
        .all_nodes()
        .into_iter()
        .filter(|n| n.kind != NodeKind::File)
        .map(|n| {
            let pr = ranks.get(&n.id).copied().unwrap_or(0.0);
            let prio = priority_symbols.contains(&n.name)
                || n.kind == NodeKind::ApiRoute
                || n.heuristics.is_efficiency_hotspot();
            (n, pr, prio)
        })
        .collect();

    ranked_nodes.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.name.cmp(&b.0.name))
    });

    let mut compacted = false;
    if ranked_nodes.len() > max_nodes {
        ranked_nodes.truncate(max_nodes);
        compacted = true;
    }

    let mut id_to_idx: HashMap<NodeId, usize> = HashMap::with_capacity(ranked_nodes.len());
    let mut nodes: Vec<CompactNode> = Vec::with_capacity(ranked_nodes.len());

    for (idx, (n, pr, _)) in ranked_nodes.into_iter().enumerate() {
        let rel = normalize_rel_path(workspace_root, &n.location.file);
        let cluster = file_to_cluster.get(&rel).copied().unwrap_or(0);
        let default_r = if n.heuristics.linear_scan_in_loop > 0
            || n.heuristics.transitive_loop_depth >= 4
        {
            2
        } else if n.heuristics.cyclomatic_complexity >= 8 {
            1
        } else {
            0
        };
        let r = risk_by_symbol.get(&n.name).copied().unwrap_or(default_r);
        id_to_idx.insert(n.id.clone(), idx);
        nodes.push(CompactNode {
            n: strip_bidi_controls(&n.name),
            f: strip_bidi_controls(&rel),
            l: n.location.start_line.max(1),
            k: kind_code(&n.kind),
            c: cluster,
            pr: (pr as f32 * 10_000.0).round() / 10_000.0,
            fi: n.heuristics.fan_in,
            fo: n.heuristics.fan_out,
            cc: n.heuristics.cyclomatic_complexity,
            ld: n.heuristics.transitive_loop_depth,
            r,
        });
    }

    let mut edges: Vec<[usize; 3]> = Vec::new();
    for (src, dst, edge) in graph.all_edges() {
        let Some(ec) = edge_code(&edge.kind) else {
            continue;
        };
        if let (Some(&u), Some(&v)) = (id_to_idx.get(&src), id_to_idx.get(&dst)) {
            if u != v {
                edges.push([u, v, ec]);
            }
        }
    }
    edges.sort_unstable();
    edges.dedup();
    if edges.len() > max_edges {
        edges.truncate(max_edges);
        compacted = true;
    }

    (nodes, edges, compacted)
}

/// Generate a standalone `< 2 MB` offline HTML5 architecture report (`chronos export --html`).
pub fn generate_architecture_html(
    graph: &ChronosGraph,
    workspace_root: &Path,
    title: &str,
) -> String {
    generate_architecture_html_with_budget(graph, workspace_root, title, MAX_HTML_BYTES)
}

/// Generate architecture HTML with an explicit byte budget (used in tests).
pub fn generate_architecture_html_with_budget(
    graph: &ChronosGraph,
    workspace_root: &Path,
    title: &str,
    max_bytes: usize,
) -> String {
    let qe = GraphQueryEngine::new(graph);
    let arch = qe.get_architecture(None);
    let status = graph.status_report();

    let mut file_to_cluster: HashMap<String, u16> = HashMap::new();
    for (ci, cluster) in arch.clusters.iter().enumerate() {
        for f in &cluster.files {
            let rel = normalize_rel_path(workspace_root, Path::new(f));
            file_to_cluster.insert(rel, ci as u16);
        }
    }

    let (nodes, edges, compacted) = extract_compact_graph(
        graph,
        workspace_root,
        &HashSet::new(),
        &HashMap::new(),
        &file_to_cluster,
        DEFAULT_MAX_NODES,
        DEFAULT_MAX_EDGES,
    );

    let hub_rows: Vec<TableRow> = arch
        .top_pagerank_hubs
        .iter()
        .take(40)
        .map(|h| TableRow {
            tag: Some("HUB".to_string()),
            badge_cls: Some("info".to_string()),
            cells: vec![
                strip_bidi_controls(&h.node.name),
                strip_bidi_controls(&normalize_rel_path(workspace_root, Path::new(&h.node.file))),
                h.node.line.max(1).to_string(),
                format!("{:.4}", h.score),
                format!("{} / {}", h.node.fan_in, h.node.fan_out),
                h.node.transitive_loop_depth.to_string(),
            ],
        })
        .collect();

    let hotspot_rows: Vec<TableRow> = arch
        .algorithmic_hotspots
        .iter()
        .take(40)
        .map(|h| {
            let cls = if h.linear_scan_in_loop > 0 {
                "warn"
            } else {
                "note"
            };
            TableRow {
                tag: Some("HOTSPOT".to_string()),
                badge_cls: Some(cls.to_string()),
                cells: vec![
                    strip_bidi_controls(&h.name),
                    strip_bidi_controls(&normalize_rel_path(workspace_root, Path::new(&h.file))),
                    h.line.max(1).to_string(),
                    h.transitive_loop_depth.to_string(),
                    h.linear_scan_in_loop.to_string(),
                    h.alloc_in_loop.to_string(),
                ],
            }
        })
        .collect();

    let cluster_rows: Vec<TableRow> = arch
        .clusters
        .iter()
        .take(30)
        .map(|c| TableRow {
            tag: Some("CLUSTER".to_string()),
            badge_cls: Some("info".to_string()),
            cells: vec![
                strip_bidi_controls(&c.label),
                c.member_count.to_string(),
                format!("{:.0}%", c.cohesion_score * 100.0),
                strip_bidi_controls(&c.top_nodes.join(", ")),
            ],
        })
        .collect();

    let routes: Vec<String> = graph
        .nodes_by_kind(&NodeKind::ApiRoute)
        .into_iter()
        .map(|r| {
            format!(
                "{} ({}:{})",
                strip_bidi_controls(&r.name),
                strip_bidi_controls(&normalize_rel_path(workspace_root, &r.location.file)),
                r.location.start_line.max(1)
            )
        })
        .collect();

    let mut banners = Vec::new();
    if compacted {
        banners.push(BannerItem {
            level: "warn",
            text: format!(
                "Compacted graph view to {} top PageRank nodes and {} edges to stay under 2 MB.",
                nodes.len(),
                edges.len()
            ),
        });
    }

    let doc = ReportDocument {
        mode: "architecture",
        mode_label: "ARCHITECTURE",
        title: format!("{} — Architecture Map", strip_bidi_controls(title)),
        subtitle: format!(
            "Indexed {} symbols ({} functions, {} tests), {} directed edges ({} resolved / {} unresolved calls)",
            status.total_nodes,
            status.function_nodes,
            status.test_nodes,
            status.total_edges,
            status.resolved_calls,
            status.unresolved_calls
        ),
        risk: if !arch.algorithmic_hotspots.is_empty() {
            "MEDIUM".to_string()
        } else {
            "SAFE".to_string()
        },
        compacted,
        banners,
        kpis: vec![
            KpiItem { label: "Indexed Nodes".into(), value: status.total_nodes.to_string() },
            KpiItem { label: "Directed Edges".into(), value: status.total_edges.to_string() },
            KpiItem { label: "Clusters".into(), value: arch.clusters.len().to_string() },
            KpiItem { label: "Functions".into(), value: status.function_nodes.to_string() },
            KpiItem { label: "Tests".into(), value: status.test_nodes.to_string() },
            KpiItem { label: "Loop Hotspots".into(), value: arch.algorithmic_hotspots.len().to_string() },
        ],
        filters: vec!["ALL".into(), "HUB".into(), "HOTSPOT".into(), "CLUSTER".into()],
        nodes,
        edges,
        tables: vec![
            ReportTable {
                title: "High-Centrality Hubs (PageRank)".into(),
                columns: vec!["Symbol".into(), "File".into(), "Line".into(), "PageRank".into(), "Fan-In/Out".into(), "Loop Depth".into()],
                rows: hub_rows,
                empty: "No hubs indexed.".into(),
            },
            ReportTable {
                title: "Algorithmic & Loop Hotspots".into(),
                columns: vec!["Symbol".into(), "File".into(), "Line".into(), "Loop Depth".into(), "Linear Scans".into(), "Loop Allocs".into()],
                rows: hotspot_rows,
                empty: "No loop hotspots detected.".into(),
            },
            ReportTable {
                title: "Community Clusters (Label Propagation)".into(),
                columns: vec!["Cluster".into(), "Symbols".into(), "Cohesion".into(), "Top Symbols".into()],
                rows: cluster_rows,
                empty: "No community clusters detected.".into(),
            },
        ],
        chips_title: "Detected API Routes".into(),
        chips: routes,
    };

    render_with_budget(doc, max_bytes)
}

/// Generate a standalone `< 2 MB` offline HTML5 PR diff blast-radius report (`chronos diff --format html`).
pub fn generate_diff_html(payload: &DiffExportPayload, graph: &ChronosGraph) -> String {
    generate_diff_html_with_budget(payload, graph, MAX_HTML_BYTES)
}

/// Generate PR diff HTML with an explicit byte budget (used in tests).
pub fn generate_diff_html_with_budget(
    payload: &DiffExportPayload,
    graph: &ChronosGraph,
    max_bytes: usize,
) -> String {
    let ws_root = Path::new(&payload.workspace_root);
    let mut priority: HashSet<String> = HashSet::new();
    let mut risk_map: HashMap<String, u8> = HashMap::new();

    for s in &payload.changed_symbols {
        priority.insert(s.symbol.clone());
        risk_map.insert(s.symbol.clone(), risk_code(&s.risk_level));
    }
    for a in &payload.affected_nodes {
        priority.insert(a.node_name.clone());
        risk_map
            .entry(a.node_name.clone())
            .or_insert_with(|| risk_code(a.risk_zone.label()));
    }

    let (nodes, edges, compacted) = extract_compact_graph(
        graph,
        ws_root,
        &priority,
        &risk_map,
        &HashMap::new(),
        DEFAULT_MAX_NODES,
        DEFAULT_MAX_EDGES,
    );

    let mut banners = Vec::new();
    if payload.summary.contract_breaking {
        banners.push(BannerItem {
            level: "err",
            text: format!(
                "CONTRACT BREAKING — {} breaking signature/route change(s) detected.",
                payload.contract_breaks.len().max(1)
            ),
        });
    }
    if payload.summary.hot_path_affected {
        banners.push(BannerItem {
            level: "warn",
            text: "HOT PATH AFFECTED — Runtime telemetry indicates elevated regression risk.".into(),
        });
    }
    if !payload.residual_unknowns.is_empty() {
        banners.push(BannerItem {
            level: "warn",
            text: format!(
                "Coverage {} | Residual unknowns: {}",
                payload.coverage.completeness,
                strip_bidi_controls(&payload.residual_unknowns.join(" ; "))
            ),
        });
    }

    let finding_rows: Vec<TableRow> = payload
        .findings
        .iter()
        .map(|f| {
            let sev_upper = f.severity.to_ascii_uppercase();
            let cls = match f.severity.as_str() {
                "error" => "err",
                "warning" => "warn",
                _ => "note",
            };
            TableRow {
                tag: Some(sev_upper),
                badge_cls: Some(cls.to_string()),
                cells: vec![
                    f.rule_id.clone(),
                    strip_bidi_controls(&f.symbol),
                    format!("{}:{}", strip_bidi_controls(&f.file), f.line.max(1)),
                    strip_bidi_controls(&f.message),
                    strip_bidi_controls(&f.failure_scenario),
                ],
            }
        })
        .collect();

    let changed_rows: Vec<TableRow> = payload
        .changed_symbols
        .iter()
        .map(|s| TableRow {
            tag: Some(s.risk_level.clone()),
            badge_cls: Some(s.risk_level.clone()),
            cells: vec![
                s.risk_level.clone(),
                strip_bidi_controls(&s.symbol),
                format!("{}:{}", strip_bidi_controls(&s.file), s.start_line.max(1)),
                format!("{} / {}", s.direct_callers, s.transitive_callers),
                match s.line_coverage_pct {
                    Some(cov) => format!("{:.0}% (cov {:.0}%)", s.impact_score * 100.0, cov),
                    None => format!("{:.0}%", s.impact_score * 100.0),
                },
                if s.contract_breaking { "YES".into() } else { "no".into() },
            ],
        })
        .collect();

    let cochange_rows: Vec<TableRow> = payload
        .missing_co_changes
        .iter()
        .map(|c| TableRow {
            tag: Some("WARNING".into()),
            badge_cls: Some("warn".into()),
            cells: vec![
                format!("{}%", c.confidence_pct),
                strip_bidi_controls(&c.changed_file),
                strip_bidi_controls(&c.partner_file),
                c.shared_commits.to_string(),
            ],
        })
        .collect();

    let mut chips: Vec<String> = payload
        .affected_routes
        .iter()
        .map(|r| format!("ROUTE: {}", strip_bidi_controls(r)))
        .collect();
    for vs in payload.verification_surfaces.iter().take(20) {
        chips.push(format!(
            "{}: {} ({}:{}, {} hop)",
            vs.surface_kind,
            strip_bidi_controls(&vs.name),
            strip_bidi_controls(&vs.file),
            vs.line.max(1),
            vs.hop_distance
        ));
    }

    let doc = ReportDocument {
        mode: "diff",
        mode_label: "PR DIFF BLAST-RADIUS",
        title: format!(
            "CHRONOS PR Blast-Radius — {}",
            payload.summary.overall_risk_label
        ),
        subtitle: format!(
            "Diff: {} | Impact: {:.0}% (95% CI: {:.0}%–{:.0}%) | Gate: {} (fail-on={})",
            strip_bidi_controls(&payload.diff_spec),
            payload.summary.impact_score * 100.0,
            payload.summary.confidence_interval.0 * 100.0,
            payload.summary.confidence_interval.1 * 100.0,
            if payload.summary.gate_blocked { "BLOCKED" } else { "PASS" },
            payload.summary.fail_on
        ),
        risk: payload.summary.overall_risk_label.clone(),
        compacted,
        banners,
        kpis: vec![
            KpiItem { label: "Changed Files".into(), value: payload.changed_files.len().to_string() },
            KpiItem { label: "Changed Symbols".into(), value: payload.changed_symbols.len().to_string() },
            KpiItem { label: "Direct Callers".into(), value: payload.summary.direct_callers_count.to_string() },
            KpiItem { label: "Transitive Impact".into(), value: payload.summary.transitive_callers_count.to_string() },
            KpiItem { label: "Contract Breaks".into(), value: payload.contract_breaks.len().to_string() },
            KpiItem { label: "Missing Co-Changes".into(), value: payload.missing_co_changes.len().to_string() },
        ],
        filters: vec!["ALL".into(), "ERROR".into(), "WARNING".into(), "NOTE".into(), "CRITICAL".into(), "HIGH".into(), "MEDIUM".into(), "SAFE".into()],
        nodes,
        edges,
        tables: vec![
            ReportTable {
                title: "5D Findings (CHRONOS001–009)".into(),
                columns: vec!["Rule".into(), "Symbol".into(), "Location".into(), "Message".into(), "Failure Scenario".into()],
                rows: finding_rows,
                empty: "No findings triggered in this diff.".into(),
            },
            ReportTable {
                title: "Changed Symbols & Impact".into(),
                columns: vec!["Risk".into(), "Symbol".into(), "Location".into(), "Direct/Transitive".into(), "Impact".into(), "Contract Break".into()],
                rows: changed_rows,
                empty: "No AST symbols changed in this diff.".into(),
            },
            ReportTable {
                title: "Missing Historical Co-Change Partners".into(),
                columns: vec!["Confidence".into(), "Changed File".into(), "Missing Partner".into(), "Shared Commits".into()],
                rows: cochange_rows,
                empty: "No missing co-change partners above threshold.".into(),
            },
        ],
        chips_title: "Affected API Routes & Verification Surfaces".into(),
        chips,
    };

    render_with_budget(doc, max_bytes)
}

/// Hardened compatibility generator for single-symbol `BlastRadiusReport` (`visualizer.rs`).
pub fn generate_blast_radius_html(report: &BlastRadiusReport) -> String {
    let risk_label = report.overall_risk.label().to_string();
    let mut banners = Vec::new();
    if report.hot_path_affected {
        banners.push(BannerItem {
            level: "warn",
            text: "HOT PATH AFFECTED — Performance regression risk".into(),
        });
    }
    if report.contract_breaking {
        banners.push(BannerItem {
            level: "err",
            text: "CONTRACT BREAKING — Update all callers".into(),
        });
    }

    let mut nodes: Vec<CompactNode> = Vec::new();
    let mut edges: Vec<[usize; 3]> = Vec::new();
    for ch in &report.changed_nodes {
        nodes.push(CompactNode {
            n: strip_bidi_controls(ch),
            f: "changed".into(),
            l: 1,
            k: 2,
            c: 0,
            pr: report.pagerank_score as f32,
            fi: report.direct_callers_count as u32,
            fo: 0,
            cc: 1,
            ld: 0,
            r: risk_code(&risk_label),
        });
    }
    for aff in report.affected_nodes.iter().take(200) {
        let idx = nodes.len();
        nodes.push(CompactNode {
            n: strip_bidi_controls(&aff.node_name),
            f: strip_bidi_controls(&aff.file),
            l: aff.line.max(1),
            k: 2,
            c: 1,
            pr: aff.impact_score,
            fi: 0,
            fo: 1,
            cc: 1,
            ld: 0,
            r: risk_code(aff.risk_zone.label()),
        });
        if !report.changed_nodes.is_empty() {
            edges.push([idx, 0, 0]);
        }
    }

    let affected_rows: Vec<TableRow> = report
        .affected_nodes
        .iter()
        .take(100)
        .map(|n| {
            let zl = n.risk_zone.label().to_string();
            TableRow {
                tag: Some(zl.clone()),
                badge_cls: Some(zl),
                cells: vec![
                    n.risk_zone.label().to_string(),
                    strip_bidi_controls(&n.node_name),
                    strip_bidi_controls(&n.file),
                    n.line.max(1).to_string(),
                    strip_bidi_controls(&n.reason),
                    format!("{:.0}%", n.impact_score * 100.0),
                ],
            }
        })
        .collect();

    let doc = ReportDocument {
        mode: "blast_radius",
        mode_label: "BLAST-RADIUS",
        title: format!("CHRONOS Blast-Radius Report — {risk_label}"),
        subtitle: format!(
            "Changed: {} | Impact Score: {:.0}% | Coverage: {}",
            strip_bidi_controls(&report.changed_nodes.join(", ")),
            report.impact_score * 100.0,
            report.coverage.completeness
        ),
        risk: risk_label,
        compacted: false,
        banners,
        kpis: vec![
            KpiItem { label: "Direct Callers".into(), value: report.direct_callers_count.to_string() },
            KpiItem { label: "Transitive Impact".into(), value: report.transitive_callers_count.to_string() },
            KpiItem { label: "Affected Nodes".into(), value: report.affected_nodes.len().to_string() },
            KpiItem { label: "Impact Score".into(), value: format!("{:.0}%", report.impact_score * 100.0) },
        ],
        filters: vec!["ALL".into(), "CRITICAL".into(), "HIGH".into(), "MEDIUM".into(), "SAFE".into()],
        nodes,
        edges,
        tables: vec![ReportTable {
            title: "Affected Nodes — Sorted by Risk".into(),
            columns: vec!["Risk".into(), "Node".into(), "File".into(), "Line".into(), "Reason".into(), "Impact".into()],
            rows: affected_rows,
            empty: "No affected callers found.".into(),
        }],
        chips_title: "Affected API Endpoints".into(),
        chips: report.affected_routes.iter().map(|r| strip_bidi_controls(r)).collect(),
    };

    render_with_budget(doc, MAX_HTML_BYTES)
}

/// Risk zone helper for external callers.
pub fn risk_zone_label(zone: &RiskZone) -> &'static str {
    zone.label()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blast_radius::impact_matrix::{AffectedNode, CoverageReport};
    use crate::graph::schema::{ChronosNode, SourceLocation, StaticHeuristics};
    use std::path::PathBuf;

    #[test]
    fn test_xss_fuzz_bidi_and_zero_external_urls() {
        let evil = "</script><img src=x onerror=alert(1)> \"'& \u{202E}rtl\u{2066}\u{2028}\u{2029}";
        let report = BlastRadiusReport {
            changed_nodes: vec![evil.to_string()],
            overall_risk: RiskZone::Critical,
            impact_score: 0.92,
            confidence_interval: (0.8, 1.0),
            pagerank_score: 0.4,
            coverage: CoverageReport::default(),
            residual_unknowns: vec![],
            affected_nodes: vec![AffectedNode {
                node_name: evil.to_string(),
                file: format!("src/{evil}.ts"),
                line: 7,
                risk_zone: RiskZone::High,
                reason: evil.to_string(),
                impact_score: 0.88,
            }],
            affected_routes: vec![format!("POST /api/{evil}")],
            direct_callers_count: 1,
            transitive_callers_count: 2,
            hot_path_affected: true,
            contract_breaking: true,
            verification_surfaces: vec![],
            structured_findings: vec![],
        };

        let html = generate_blast_radius_html(&report);
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains(STRICT_CSP));
        assert!(!html.contains("</script><img"), "Raw </script> breakout must never appear");
        assert!(!html.contains("onerror=alert(1)>"), "Unescaped HTML tag must never appear");
        assert!(!html.contains('\u{202E}'), "BiDi RLO must be stripped");
        assert!(!html.contains('\u{2066}'), "BiDi LRI must be stripped");
        assert!(!html.contains('\u{2028}'), "U+2028 line separator must be escaped");
        assert!(!html.contains("innerHTML"), "Template JS must use zero innerHTML");
        assert!(!html.contains("<script src"), "Offline HTML must not load external scripts");
        assert!(!html.contains("<link "), "Offline HTML must not load external stylesheets");
        let without_svg_ns = html.replace("http://www.w3.org/2000/svg", "");
        assert!(!without_svg_ns.contains("http://"), "Offline HTML must not embed external http:// URLs");
        assert!(!without_svg_ns.contains("https://"), "Offline HTML must not embed external https:// URLs");
    }

    #[test]
    fn test_architecture_html_compaction_under_budget() {
        let mut graph = ChronosGraph::new();
        for i in 0..3_000 {
            let file = PathBuf::from(format!("src/mod_{}/file_{}.rs", i % 20, i));
            let mut node = ChronosNode::new(
                NodeId::new(&file.to_string_lossy(), &format!("fn_{i}"), &NodeKind::Function),
                NodeKind::Function,
                format!("fn_{i}"),
                format!("fn_{i}"),
                SourceLocation::lines(file, 1, 10),
            );
            node.heuristics = StaticHeuristics {
                cyclomatic_complexity: (i % 7) as u32 + 1,
                fan_in: (i % 11) as u32,
                ..Default::default()
            };
            graph.add_node(node);
        }

        let html = generate_architecture_html(&graph, Path::new("."), "LargeRepo");
        assert!(html.len() < 2 * 1024 * 1024, "HTML must stay < 2 MB, got {}", html.len());
        assert!(html.contains("\"compacted\":true"), "Should compact graphs > 2500 nodes");
    }
}

//! # Architecture Policy Integration Helpers for `chronos diff`, `chronos check` & SARIF
//!
//! Kept separate from `diff_report.rs` to preserve ADR-005 `< 800` LOC ceilings.

use crate::blast_radius::diff_report::{
    ChangedSymbolRecord, DiffExportPayload, DiffFinding, DiffRiskSummary,
};
use crate::blast_radius::impact_matrix::{CoverageReport, RiskZone};
use crate::policy::{PolicyEdgePath, PolicyReport, PolicySeverity, PolicyViolation};

/// Map a `PolicySeverity` into SARIF / `DiffFinding` severity strings.
pub fn policy_severity_label(severity: PolicySeverity) -> &'static str {
    match severity {
        PolicySeverity::Error => "error",
        PolicySeverity::Warning => "warning",
        PolicySeverity::Info => "note",
    }
}

/// Format an exact `PolicyEdgePath` into a concise human-readable dependency chain.
pub fn format_edge_path(ep: &PolicyEdgePath) -> String {
    let from = match (&ep.from_layer, &ep.from_symbol) {
        (Some(layer), Some(sym)) => format!("{}::{} [{}]", ep.from_file, sym, layer),
        (Some(layer), None) => format!("{} [{}]", ep.from_file, layer),
        (None, Some(sym)) => format!("{}::{}", ep.from_file, sym),
        (None, None) => ep.from_file.clone(),
    };
    let to = match (&ep.to_file, &ep.to_layer, &ep.to_symbol) {
        (Some(f), Some(layer), Some(sym)) => format!("{f}::{sym} [{layer}]"),
        (Some(f), Some(layer), None) => format!("{f} [{layer}]"),
        (Some(f), None, Some(sym)) => format!("{f}::{sym}"),
        (Some(f), None, None) => f.clone(),
        (None, _, Some(sym)) => sym.clone(),
        (None, _, None) => "<unknown>".to_string(),
    };
    let mut detail = format!("{from} -> {to} ({}", ep.edge_kind);
    if let Some(ref prov) = ep.provenance {
        detail.push_str(&format!(", {prov}"));
    }
    if let Some(line) = ep.line {
        detail.push_str(&format!(", line {line}"));
    }
    detail.push(')');
    if ep.path_hops.len() > 2 {
        detail.push_str(&format!(" hops=[{}]", ep.path_hops.join(" -> ")));
    }
    detail
}

/// Convert a single `PolicyViolation` (`CHRONOS007`–`009`) into a normalized `DiffFinding`
/// with line-shift-invariant `target` for stable SARIF `partialFingerprints["chronos/v1"]`.
pub fn policy_violation_to_diff_finding(v: &PolicyViolation) -> DiffFinding {
    let severity = policy_severity_label(v.severity).to_string();
    let score = match v.severity {
        PolicySeverity::Error => 0.90,
        PolicySeverity::Warning => 0.60,
        PolicySeverity::Info => 0.30,
    };
    let symbol = v
        .symbol
        .clone()
        .or_else(|| v.edge_path.as_ref().and_then(|e| e.from_symbol.clone()))
        .unwrap_or_else(|| v.file.clone());
    let target = match &v.edge_path {
        Some(ep) => format!(
            "{}:{}:{}",
            v.rule_id,
            ep.to_file
                .as_deref()
                .or(ep.to_symbol.as_deref())
                .unwrap_or(""),
            ep.edge_kind
        ),
        None => format!(
            "{}:{}",
            v.rule_id,
            v.metric.as_deref().unwrap_or("threshold")
        ),
    };
    let (related_file, related_line, related_message) = match &v.edge_path {
        Some(ep) if ep.to_file.is_some() => (
            ep.to_file.clone(),
            Some(1),
            Some(format!("Policy target: {}", format_edge_path(ep))),
        ),
        _ => (None, None, None),
    };
    let message = match &v.edge_path {
        Some(ep) => format!("{} Path: {}", v.message, format_edge_path(ep)),
        None => v.message.clone(),
    };
    let failure_scenario = v
        .remediation
        .clone()
        .unwrap_or_else(|| format!("Violates chronos.toml policy rule `{}`.", v.rule_id));
    let line_coverage_pct = match (v.metric.as_deref(), v.actual) {
        (Some("min_line_coverage_pct" | "line_coverage_pct"), Some(pct)) => Some(pct as f32),
        _ => None,
    };

    DiffFinding {
        rule_id: v.sarif_rule_id.clone(),
        severity,
        file: v.file.clone(),
        line: v.line.unwrap_or(1).max(1),
        symbol,
        target,
        short_summary: format!("{} ({})", v.rule_id, v.sarif_rule_id),
        message,
        failure_scenario,
        related_file,
        related_line,
        related_message,
        score,
        line_coverage_pct,
    }
}

/// Convert all `PolicyViolation` items into normalized `DiffFinding`s (`CHRONOS007`–`009`).
pub fn diff_findings_from_policy(violations: &[PolicyViolation]) -> Vec<DiffFinding> {
    violations.iter().map(policy_violation_to_diff_finding).collect()
}

/// Render a compact plain-text section for `chronos.toml` policy violations.
pub fn format_policy_text(violations: &[PolicyViolation]) -> String {
    if violations.is_empty() {
        return String::new();
    }
    let mut out = format!("Policy Violations ({}):\n", violations.len());
    for v in violations.iter().take(20) {
        let loc = match v.line {
            Some(ln) => format!("{}:{}", v.file, ln),
            None => v.file.clone(),
        };
        let suffix = v
            .edge_path
            .as_ref()
            .map(|ep| format!(" [{}]", format_edge_path(ep)))
            .unwrap_or_default();
        out.push_str(&format!(
            "  - [{}|{}] {} {} — {}{}\n",
            v.severity.as_str().to_uppercase(),
            v.sarif_rule_id,
            loc,
            v.rule_id,
            v.message,
            suffix
        ));
    }
    out
}

/// Render a Markdown section for `chronos.toml` policy violations.
pub fn format_policy_markdown(violations: &[PolicyViolation]) -> String {
    if violations.is_empty() {
        return String::new();
    }
    let mut out = String::from("### Architecture Policy Violations (`CHRONOS007`–`009`)\n\n");
    out.push_str("| Severity | Rule | File | Policy ID | Edge / Detail |\n");
    out.push_str("|----------|------|------|-----------|---------------|\n");
    for v in violations.iter().take(20) {
        let loc = match v.line {
            Some(ln) => format!("`{}:{}`", v.file, ln),
            None => format!("`{}`", v.file),
        };
        let detail = match &v.edge_path {
            Some(ep) => format_edge_path(ep),
            None => v.message.clone(),
        };
        out.push_str(&format!(
            "| {} | `{}` | {} | `{}` | {} |\n",
            v.severity.as_str().to_uppercase(),
            v.sarif_rule_id,
            loc,
            v.rule_id,
            detail.replace('|', "\\|")
        ));
    }
    out.push('\n');
    out
}

/// Format optional freshness-verified coverage for Markdown/Text changed symbol tables.
pub fn format_line_coverage_cell(sym: &ChangedSymbolRecord) -> String {
    sym.line_coverage_pct
        .map(|pct| format!("{pct:.0}%"))
        .unwrap_or_else(|| "—".to_string())
}

/// Wrap a `PolicyReport` from `chronos check --format sarif` into a `DiffExportPayload`
/// so `sarif::export_sarif` is reused as the single OASIS SARIF 2.1.0 serializer.
#[allow(clippy::too_many_arguments)]
pub fn build_policy_sarif_payload(
    workspace_root: &str,
    diff_spec: &str,
    merge_base: Option<String>,
    policy_report: &PolicyReport,
    coverage: CoverageReport,
    residual_unknowns: Vec<String>,
    gate_blocked: bool,
    exit_code: i32,
) -> DiffExportPayload {
    let overall_risk = if policy_report.error_count > 0 {
        RiskZone::High
    } else if policy_report.warning_count > 0 {
        RiskZone::Medium
    } else {
        RiskZone::Safe
    };
    let score = match overall_risk {
        RiskZone::Critical => 0.95,
        RiskZone::High => 0.75,
        RiskZone::Medium => 0.45,
        RiskZone::Safe => 0.0,
    };
    DiffExportPayload {
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        workspace_root: workspace_root.replace('\\', "/"),
        diff_spec: diff_spec.to_string(),
        merge_base,
        min_cochange_pct: 0,
        changed_files: Vec::new(),
        changed_symbols: Vec::new(),
        affected_nodes: Vec::new(),
        affected_routes: Vec::new(),
        contract_breaks: Vec::new(),
        missing_co_changes: Vec::new(),
        verification_surfaces: Vec::new(),
        structured_findings: Vec::new(),
        findings: diff_findings_from_policy(&policy_report.violations),
        policy_violations: policy_report.violations.clone(),
        coverage,
        residual_unknowns,
        summary: DiffRiskSummary {
            overall_risk: overall_risk.clone(),
            overall_risk_label: overall_risk.label().to_string(),
            impact_score: score,
            confidence_interval: (score, score),
            pagerank_score: 0.0,
            direct_callers_count: 0,
            transitive_callers_count: 0,
            hot_path_affected: false,
            contract_breaking: false,
            fail_on: policy_report.mode.as_str().to_string(),
            gate_blocked,
            exit_code,
        },
    }
}

#[cfg(test)]
mod tests {
    use crate::blast_radius::diff_report::{build_diff_findings, ChangedSymbolRecord, DiffChangeType};

    #[test]
    fn test_chronos005_respects_fresh_coverage_vs_unhydrated() {
        let mk = |line_cov: Option<f32>| ChangedSymbolRecord {
            symbol: "calc".into(),
            file: "src/a.rs".into(),
            start_line: 1,
            end_line: 10,
            change_type: DiffChangeType::Modified,
            risk_level: "HIGH".into(),
            impact_score: 0.7,
            pagerank_score: 0.05,
            direct_callers: 2,
            transitive_callers: 3,
            contract_breaking: false,
            hot_path_affected: false,
            affected_routes: vec![],
            recommended_tests: vec![],
            cyclomatic_complexity: 4,
            transitive_loop_depth: 0,
            linear_scan_in_loop: 0,
            alloc_in_loop: 0,
            line_coverage_pct: line_cov,
        };

        // Fresh > 0% suppresses CHRONOS005 even with 0 static TestCase edges.
        let covered = build_diff_findings(&[mk(Some(50.0))], &[], &[], &[]);
        assert!(!covered.iter().any(|f| f.rule_id == "CHRONOS005"));

        // Fresh 0% emits CHRONOS005 noting verified 0% line coverage.
        let zero = build_diff_findings(&[mk(Some(0.0))], &[], &[], &[]);
        let f0 = zero.iter().find(|f| f.rule_id == "CHRONOS005").unwrap();
        assert!(f0.message.contains("0% freshness-verified line coverage"));

        // Unhydrated / stale (None) never claims "0%".
        let none = build_diff_findings(&[mk(None)], &[], &[], &[]);
        let fn_ = none.iter().find(|f| f.rule_id == "CHRONOS005").unwrap();
        assert!(!fn_.message.contains("0%"));
        assert!(fn_.message.contains("0 traced TestCase edges"));
    }
}

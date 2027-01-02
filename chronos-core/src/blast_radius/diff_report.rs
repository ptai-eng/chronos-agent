//! # PR Diff Blast-Radius Export Payload
//!
//! Shared canonical data model for single-pass multi-output `chronos diff`
//! (Markdown, JSON, Text, SARIF 2.1.0, and single-file static HTML).

use crate::blast_radius::diff_report_policy::{
    format_line_coverage_cell, format_policy_markdown, format_policy_text,
};
use crate::blast_radius::impact_matrix::{
    AffectedNode, CoverageReport, RiskZone, StructuredFinding,
};
use crate::graph::query::VerificationSurface;
use crate::policy::PolicyViolation;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;

/// Classification of a file or symbol change within a git diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiffChangeType {
    Added,
    Modified,
    Deleted,
}

impl DiffChangeType {
    pub fn as_str(&self) -> &'static str {
        match self {
            DiffChangeType::Added => "added",
            DiffChangeType::Modified => "modified",
            DiffChangeType::Deleted => "deleted",
        }
    }
}

/// CI gate failure threshold (`--fail-on`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FailThreshold {
    None,
    Medium,
    High,
    Critical,
}

impl FailThreshold {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "advisory" => Ok(Self::None),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "critical" => Ok(Self::Critical),
            other => anyhow::bail!(
                "Invalid --fail-on value '{}'. Expected one of: none, medium, high, critical",
                other
            ),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    pub fn exceeds(&self, risk: &RiskZone) -> bool {
        match self {
            Self::None => false,
            Self::Medium => *risk >= RiskZone::Medium,
            Self::High => *risk >= RiskZone::High,
            Self::Critical => *risk >= RiskZone::Critical,
        }
    }
}

/// A file modified, added, or deleted in the analyzed git diff (AST and non-AST alike).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedFileRecord {
    pub path: String,
    pub change_type: DiffChangeType,
    pub is_ast_supported: bool,
    pub added_lines: Vec<usize>,
    pub deleted_lines: Vec<usize>,
}

/// Per-symbol 5D blast-radius record for a changed symbol.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedSymbolRecord {
    pub symbol: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub change_type: DiffChangeType,
    pub risk_level: String,
    pub impact_score: f32,
    pub pagerank_score: f64,
    pub direct_callers: usize,
    pub transitive_callers: usize,
    pub contract_breaking: bool,
    pub hot_path_affected: bool,
    pub affected_routes: Vec<String>,
    pub recommended_tests: Vec<String>,
    pub cyclomatic_complexity: u32,
    pub transitive_loop_depth: u32,
    pub linear_scan_in_loop: u32,
    pub alloc_in_loop: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_coverage_pct: Option<f32>,
}

/// Concrete public signature or API route breaking change detected via `ModuleSignature`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContractBreakFinding {
    pub file: String,
    pub line: usize,
    pub symbol: String,
    /// `"signature_changed"` | `"function_removed"` | `"route_removed"`
    pub kind: String,
    pub old_signature: Option<String>,
    pub new_signature: Option<String>,
    pub direct_callers: usize,
}

/// Historical `CO_CHANGES_WITH` partner missing from the current diff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MissingCoChangePartner {
    pub changed_file: String,
    pub partner_file: String,
    pub confidence_pct: usize,
    pub shared_commits: usize,
}

/// Normalized rule finding (`CHRONOS001`–`CHRONOS009`) shared by Markdown, SARIF, and HTML.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffFinding {
    pub rule_id: String,
    /// `"error"` | `"warning"` | `"note"`
    pub severity: String,
    pub file: String,
    pub line: usize,
    pub symbol: String,
    pub target: String,
    pub short_summary: String,
    pub message: String,
    pub failure_scenario: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_line: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub related_message: Option<String>,
    pub score: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line_coverage_pct: Option<f32>,
}

/// Top-level risk summary and CI gate verdict for a PR diff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffRiskSummary {
    pub overall_risk: RiskZone,
    pub overall_risk_label: String,
    pub impact_score: f32,
    pub confidence_interval: (f32, f32),
    pub pagerank_score: f64,
    pub direct_callers_count: usize,
    pub transitive_callers_count: usize,
    pub hot_path_affected: bool,
    pub contract_breaking: bool,
    pub fail_on: String,
    pub gate_blocked: bool,
    pub exit_code: i32,
}

/// Complete single-pass PR diff payload exported to JSON, Markdown, SARIF, and HTML.
#[derive(Debug, Serialize, Deserialize)]
pub struct DiffExportPayload {
    pub tool_version: String,
    pub workspace_root: String,
    pub diff_spec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    pub min_cochange_pct: usize,
    pub changed_files: Vec<ChangedFileRecord>,
    pub changed_symbols: Vec<ChangedSymbolRecord>,
    pub affected_nodes: Vec<AffectedNode>,
    pub affected_routes: Vec<String>,
    pub contract_breaks: Vec<ContractBreakFinding>,
    pub missing_co_changes: Vec<MissingCoChangePartner>,
    pub verification_surfaces: Vec<VerificationSurface>,
    pub structured_findings: Vec<StructuredFinding>,
    pub findings: Vec<DiffFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_violations: Vec<PolicyViolation>,
    pub coverage: CoverageReport,
    pub residual_unknowns: Vec<String>,
    pub summary: DiffRiskSummary,
}

/// Normalize a workspace-local or absolute file path into a deterministic POSIX relative path.
pub fn normalize_rel_path(workspace_root: &Path, path: &Path) -> String {
    let clean_ws = workspace_root
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    let clean_ws = clean_ws.trim_end_matches('/');

    let clean_p = path
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");

    if !clean_ws.is_empty() {
        let prefix = format!("{clean_ws}/");
        if let Some(stripped) = clean_p.strip_prefix(&prefix) {
            return stripped.trim_start_matches("./").to_string();
        }
        #[cfg(windows)]
        {
            if clean_p.len() > prefix.len()
                && clean_p[..prefix.len()].eq_ignore_ascii_case(&prefix)
            {
                return clean_p[prefix.len()..].trim_start_matches("./").to_string();
            }
        }
    }
    clean_p.trim_start_matches("./").to_string()
}

/// Build deterministic, deduplicated `CHRONOS001`–`CHRONOS006` findings from PR diff components.
pub fn build_diff_findings(
    changed_symbols: &[ChangedSymbolRecord],
    contract_breaks: &[ContractBreakFinding],
    missing_co_changes: &[MissingCoChangePartner],
    verification_surfaces: &[VerificationSurface],
) -> Vec<DiffFinding> {
    let mut findings: Vec<DiffFinding> = Vec::new();
    let mut seen: HashSet<(String, String, String, String)> = HashSet::new();

    // CHRONOS001: ContractBreak
    for cb in contract_breaks {
        let key = (
            "CHRONOS001".to_string(),
            cb.file.clone(),
            cb.symbol.clone(),
            cb.kind.clone(),
        );
        if !seen.insert(key) {
            continue;
        }
        let detail = match (&cb.old_signature, &cb.new_signature) {
            (Some(old_s), Some(new_s)) => format!("Before: `{old_s}` -> After: `{new_s}`"),
            (Some(old_s), None) => format!("Removed interface: `{old_s}`"),
            _ => format!("Kind: {}", cb.kind),
        };
        findings.push(DiffFinding {
            rule_id: "CHRONOS001".to_string(),
            severity: "error".to_string(),
            file: cb.file.clone(),
            line: cb.line.max(1),
            symbol: cb.symbol.clone(),
            target: cb.kind.clone(),
            short_summary: format!("Contract break in '{}'", cb.symbol),
            message: format!(
                "Breaking contract change ({}) in `{}` affecting {} direct caller(s). {}",
                cb.kind, cb.symbol, cb.direct_callers, detail
            ),
            failure_scenario: format!(
                "Downstream callers of `{}` ({} direct) rely on the previous signature/route contract and may fail compilation or runtime deserialization.",
                cb.symbol, cb.direct_callers
            ),
            related_file: None,
            related_line: None,
            related_message: None,
            score: 0.95,
            line_coverage_pct: None,
        });
    }

    let test_surface_names: HashSet<&str> = verification_surfaces
        .iter()
        .filter(|s| s.surface_kind == "TestCase")
        .map(|s| s.name.as_str())
        .collect();

    for sym in changed_symbols {
        let line = sym.start_line.max(1);

        // CHRONOS002: HighBlastRadius
        if matches!(sym.risk_level.as_str(), "CRITICAL" | "HIGH") {
            let sev = if sym.risk_level == "CRITICAL" {
                "error"
            } else {
                "warning"
            };
            let key = (
                "CHRONOS002".to_string(),
                sym.file.clone(),
                sym.symbol.clone(),
                sym.risk_level.clone(),
            );
            if seen.insert(key) {
                findings.push(DiffFinding {
                    rule_id: "CHRONOS002".to_string(),
                    severity: sev.to_string(),
                    file: sym.file.clone(),
                    line,
                    symbol: sym.symbol.clone(),
                    target: format!("callers:{}:{}", sym.direct_callers, sym.transitive_callers),
                    short_summary: format!("{} blast radius on '{}'", sym.risk_level, sym.symbol),
                    message: format!(
                        "`{}` has {} blast radius ({:.0}% score, {} direct / {} transitive callers, PageRank {:.4}).",
                        sym.symbol,
                        sym.risk_level,
                        sym.impact_score * 100.0,
                        sym.direct_callers,
                        sym.transitive_callers,
                        sym.pagerank_score
                    ),
                    failure_scenario: format!(
                        "Regressions inside `{}` propagate across {} direct and {} transitive callers.",
                        sym.symbol, sym.direct_callers, sym.transitive_callers
                    ),
                    related_file: None,
                    related_line: None,
                    related_message: None,
                    score: sym.impact_score,
                    line_coverage_pct: sym.line_coverage_pct,
                });
            }
        }

        // CHRONOS004: LoopAmplification
        if sym.linear_scan_in_loop > 0 || sym.alloc_in_loop > 0 || sym.transitive_loop_depth >= 3 {
            let key = (
                "CHRONOS004".to_string(),
                sym.file.clone(),
                sym.symbol.clone(),
                "loop".to_string(),
            );
            if seen.insert(key) {
                findings.push(DiffFinding {
                    rule_id: "CHRONOS004".to_string(),
                    severity: "warning".to_string(),
                    file: sym.file.clone(),
                    line,
                    symbol: sym.symbol.clone(),
                    target: format!("depth:{}", sym.transitive_loop_depth),
                    short_summary: format!("Loop amplification in '{}'", sym.symbol),
                    message: format!(
                        "`{}` exhibits loop amplification (transitive_loop_depth={}, linear_scan_in_loop={}, alloc_in_loop={}).",
                        sym.symbol, sym.transitive_loop_depth, sym.linear_scan_in_loop, sym.alloc_in_loop
                    ),
                    failure_scenario: format!(
                        "Under large inputs, nested loops or linear scans in `{}` can cause quadratic CPU spikes across {} upstream callers.",
                        sym.symbol, sym.direct_callers + sym.transitive_callers
                    ),
                    related_file: None,
                    related_line: None,
                    related_message: None,
                    score: 0.65,
                    line_coverage_pct: sym.line_coverage_pct,
                });
            }
        }

        // CHRONOS005: UntestedHighImpact (honors freshness-verified coverage; None is never 0%)
        let has_static_tests = !sym.recommended_tests.is_empty() || !test_surface_names.is_empty();
        let (is_untested, cov_target, cov_msg) = match sym.line_coverage_pct {
            Some(pct) if pct > 0.0 => (false, "", String::new()),
            Some(_) => (true, "zero_line_coverage", format!(
                "`{}` has 0% freshness-verified line coverage ({} direct caller(s), cyclomatic complexity {}).",
                sym.symbol, sym.direct_callers, sym.cyclomatic_complexity
            )),
            None => (!has_static_tests, "no_covering_tests", format!(
                "`{}` has {} direct caller(s) and cyclomatic complexity {} with 0 traced TestCase edges.",
                sym.symbol, sym.direct_callers, sym.cyclomatic_complexity
            )),
        };
        if is_untested && sym.change_type != DiffChangeType::Deleted
            && (sym.direct_callers > 0 || matches!(sym.risk_level.as_str(), "HIGH" | "CRITICAL") || sym.cyclomatic_complexity >= 3)
        {
            let sev = if matches!(sym.risk_level.as_str(), "HIGH" | "CRITICAL") { "warning" } else { "note" };
            let key = ("CHRONOS005".to_string(), sym.file.clone(), sym.symbol.clone(), "untested".to_string());
            if seen.insert(key) {
                findings.push(DiffFinding {
                    rule_id: "CHRONOS005".to_string(), severity: sev.to_string(), file: sym.file.clone(), line,
                    symbol: sym.symbol.clone(), target: cov_target.to_string(),
                    short_summary: format!("No covering tests traced for '{}'", sym.symbol),
                    message: cov_msg,
                    failure_scenario: format!("Behavioral changes in `{}` will not be caught by existing traced unit tests before reaching callers.", sym.symbol),
                    related_file: None, related_line: None, related_message: None,
                    score: sym.impact_score.max(0.35), line_coverage_pct: sym.line_coverage_pct,
                });
            }
        }

        // CHRONOS006: HighComplexity
        if sym.cyclomatic_complexity >= 5 && sym.change_type != DiffChangeType::Deleted {
            let key = (
                "CHRONOS006".to_string(),
                sym.file.clone(),
                sym.symbol.clone(),
                "complexity".to_string(),
            );
            if seen.insert(key) {
                findings.push(DiffFinding {
                    rule_id: "CHRONOS006".to_string(),
                    severity: "note".to_string(),
                    file: sym.file.clone(),
                    line,
                    symbol: sym.symbol.clone(),
                    target: format!("cc:{}", sym.cyclomatic_complexity),
                    short_summary: format!("High complexity in '{}'", sym.symbol),
                    message: format!(
                        "`{}` has elevated cyclomatic complexity ({}); consider extracting guard clauses or helper functions.",
                        sym.symbol, sym.cyclomatic_complexity
                    ),
                    failure_scenario: format!(
                        "Editing high-branch logic in `{}` increases risk of unhandled edge cases.",
                        sym.symbol
                    ),
                    related_file: None,
                    related_line: None,
                    related_message: None,
                    score: 0.30,
                    line_coverage_pct: sym.line_coverage_pct,
                });
            }
        }
    }

    // CHRONOS003: MissingCoChangePartner
    for cc in missing_co_changes {
        let key = (
            "CHRONOS003".to_string(),
            cc.changed_file.clone(),
            cc.changed_file.clone(),
            cc.partner_file.clone(),
        );
        if !seen.insert(key) {
            continue;
        }
        findings.push(DiffFinding {
            rule_id: "CHRONOS003".to_string(),
            severity: "warning".to_string(),
            file: cc.changed_file.clone(),
            line: 1,
            symbol: cc.changed_file.clone(),
            target: cc.partner_file.clone(),
            short_summary: format!("Missing co-change partner '{}'", cc.partner_file),
            message: format!(
                "`{}` historically changes together with `{}` in {}% of commits ({} shared commits), but `{}` was not updated in this diff.",
                cc.changed_file, cc.partner_file, cc.confidence_pct, cc.shared_commits, cc.partner_file
            ),
            failure_scenario: format!(
                "Updating `{}` without its historical co-change partner `{}` ({}% coupling) risks schema, config, or contract drift.",
                cc.changed_file, cc.partner_file, cc.confidence_pct
            ),
            related_file: Some(cc.partner_file.clone()),
            related_line: Some(1),
            related_message: Some(format!(
                "Historically co-changed partner ({}% confidence, {} shared commits)",
                cc.confidence_pct, cc.shared_commits
            )),
            score: (cc.confidence_pct as f32 / 100.0).clamp(0.40, 0.85),
            line_coverage_pct: None,
        });
    }

    findings.sort_by(|a, b| {
        severity_rank(&a.severity)
            .cmp(&severity_rank(&b.severity))
            .then_with(|| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.target.cmp(&b.target))
    });

    findings
}

fn severity_rank(sev: &str) -> u8 {
    match sev {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    }
}

fn risk_icon(level: &str) -> &'static str {
    match level {
        "CRITICAL" => "🔴",
        "HIGH" => "🟠",
        "MEDIUM" => "🟡",
        _ => "🟢",
    }
}

impl DiffExportPayload {
    pub fn format_json(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn format_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "CHRONOS Diff Blast-Radius [{}] — {} ({:.0}% score, CI: {:.0}%-{:.0}%)\n",
            self.diff_spec,
            self.summary.overall_risk_label,
            self.summary.impact_score * 100.0,
            self.summary.confidence_interval.0 * 100.0,
            self.summary.confidence_interval.1 * 100.0,
        ));
        out.push_str(&format!(
            "Files: {} | Symbols: {} | Direct callers: {} | Transitive: {} | Routes: {} | Contract breaks: {} | Missing co-changes: {}\n",
            self.changed_files.len(),
            self.changed_symbols.len(),
            self.summary.direct_callers_count,
            self.summary.transitive_callers_count,
            self.affected_routes.len(),
            self.contract_breaks.len(),
            self.missing_co_changes.len(),
        ));
        out.push_str(&format!(
            "Coverage: {} (resolved={}, external={}, unresolved={}, telemetry={})\n",
            self.coverage.completeness,
            self.coverage.resolved_calls,
            self.coverage.external_calls,
            self.coverage.unresolved_calls,
            if self.coverage.telemetry_hydrated {
                "hydrated"
            } else {
                "cold"
            },
        ));
        for sym in self.changed_symbols.iter().take(15) {
            out.push_str(&format!(
                "  - [{}] {}:{} `{}` (direct={}, transitive={}, cov={}, break={})\n",
                sym.risk_level, sym.file, sym.start_line, sym.symbol,
                sym.direct_callers, sym.transitive_callers,
                format_line_coverage_cell(sym), sym.contract_breaking,
            ));
        }
        let policy_txt = format_policy_text(&self.policy_violations);
        if !policy_txt.is_empty() { out.push_str(&policy_txt); }
        if self.summary.gate_blocked {
            out.push_str(&format!(
                "CI GATE: BLOCKED (threshold: --fail-on {})\n",
                self.summary.fail_on
            ));
        } else {
            out.push_str(&format!(
                "CI GATE: PASSED (threshold: --fail-on {})\n",
                self.summary.fail_on
            ));
        }
        out
    }

    pub fn format_markdown(&self) -> String {
        let mut out = String::new();
        let icon = risk_icon(&self.summary.overall_risk_label);
        out.push_str(&format!(
            "## {} CHRONOS PR Blast-Radius: **{}** ({:.0}% risk, CI: {:.0}%–{:.0}%)\n\n",
            icon,
            self.summary.overall_risk_label,
            self.summary.impact_score * 100.0,
            self.summary.confidence_interval.0 * 100.0,
            self.summary.confidence_interval.1 * 100.0,
        ));

        let gate_badge = if self.summary.gate_blocked {
            format!("⚠️ **BLOCKED** (`--fail-on {}`)", self.summary.fail_on)
        } else if self.summary.fail_on == "none" {
            "ℹ️ **ADVISORY** (`--fail-on none`)".to_string()
        } else {
            format!("✅ **PASSED** (`--fail-on {}`)", self.summary.fail_on)
        };

        out.push_str(&format!(
            "**Diff:** `{}` | **Gate:** {} | **Callers:** {} direct / {} transitive | **Coverage:** `{}` ({} resolved, {} unresolved)\n\n",
            self.diff_spec,
            gate_badge,
            self.summary.direct_callers_count,
            self.summary.transitive_callers_count,
            self.coverage.completeness,
            self.coverage.resolved_calls,
            self.coverage.unresolved_calls,
        ));

        if self.changed_symbols.is_empty() && self.contract_breaks.is_empty() && self.missing_co_changes.is_empty() && self.policy_violations.is_empty() {
            out.push_str("✅ No trackable symbol, contract, policy, or co-change risks detected in this diff.\n");
        }
        if !self.changed_symbols.is_empty() {
            out.push_str("### Changed Symbols\n\n| Symbol | File | Risk | Callers (Direct/Transitive) | Cov | Contract |\n|--------|------|------|-----------------------------|-----|----------|\n");
            let write_row = |buf: &mut String, s: &ChangedSymbolRecord| {
                let cb = if s.contract_breaking { "⚠️ BREAKING" } else { "ok" };
                buf.push_str(&format!("| `{}` | `{}:{}` | {} {} | {}/{} | {} | {} |\n", s.symbol, s.file, s.start_line, risk_icon(&s.risk_level), s.risk_level, s.direct_callers, s.transitive_callers, format_line_coverage_cell(s), cb));
            };
            for s in self.changed_symbols.iter().take(10) { write_row(&mut out, s); }
            if self.changed_symbols.len() > 10 {
                out.push_str(&format!("\n<details>\n<summary>Show {} additional changed symbol(s)</summary>\n\n| Symbol | File | Risk | Callers (Direct/Transitive) | Cov | Contract |\n|--------|------|------|-----------------------------|-----|----------|\n", self.changed_symbols.len() - 10));
                for s in self.changed_symbols.iter().skip(10) { write_row(&mut out, s); }
                out.push_str("\n</details>\n");
            }
            out.push('\n');
        }
        let policy_md = format_policy_markdown(&self.policy_violations);
        if !policy_md.is_empty() { out.push_str(&policy_md); }

        if !self.contract_breaks.is_empty() {
            out.push_str("### Contract Breaks (`CHRONOS001`)\n\n");
            for cb in self.contract_breaks.iter().take(10) {
                out.push_str(&format!(
                    "- **`{}`** (`{}:{}` — `{}`): {} direct caller(s)\n",
                    cb.symbol, cb.file, cb.line, cb.kind, cb.direct_callers
                ));
            }
            out.push('\n');
        }

        if !self.affected_routes.is_empty() {
            out.push_str("### Affected API Routes\n\n");
            let routes = self
                .affected_routes
                .iter()
                .take(15)
                .map(|r| format!("`{r}`"))
                .collect::<Vec<_>>()
                .join(", ");
            out.push_str(&format!("{routes}\n\n"));
        }

        if !self.missing_co_changes.is_empty() {
            out.push_str(&format!(
                "### Missing Co-Change Partners (`>= {}%` confidence)\n\n",
                self.min_cochange_pct
            ));
            out.push_str("| Changed File | Expected Partner | Confidence | Shared Commits |\n");
            out.push_str("|--------------|------------------|------------|----------------|\n");
            for cc in self.missing_co_changes.iter().take(10) {
                out.push_str(&format!(
                    "| `{}` | `{}` | {}% | {} |\n",
                    cc.changed_file, cc.partner_file, cc.confidence_pct, cc.shared_commits
                ));
            }
            out.push('\n');
        }

        if !self.verification_surfaces.is_empty() {
            out.push_str("### Minimal Verification Surfaces\n\n");
            for s in self.verification_surfaces.iter().take(10) {
                out.push_str(&format!(
                    "- `[{}]` **`{}`** (`{}:{}` — {} hop) — {}\n",
                    s.surface_kind, s.name, s.file, s.line, s.hop_distance, s.suggested_verification
                ));
            }
            out.push('\n');
        }

        if !self.residual_unknowns.is_empty() {
            out.push_str("### Coverage Notes\n\n");
            for u in self.residual_unknowns.iter().take(6) {
                out.push_str(&format!("- {u}\n"));
            }
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fail_threshold_exceeds() {
        assert!(!FailThreshold::None.exceeds(&RiskZone::Critical));
        assert!(FailThreshold::Medium.exceeds(&RiskZone::Medium));
        assert!(!FailThreshold::Medium.exceeds(&RiskZone::Safe));
        assert!(FailThreshold::High.exceeds(&RiskZone::High));
        assert!(FailThreshold::High.exceeds(&RiskZone::Critical));
        assert!(!FailThreshold::High.exceeds(&RiskZone::Medium));
        assert!(FailThreshold::Critical.exceeds(&RiskZone::Critical));
        assert!(!FailThreshold::Critical.exceeds(&RiskZone::High));
    }

    #[test]
    fn test_normalize_rel_path_strips_windows_verbatim() {
        let ws = Path::new(r"\\?\C:\Project\demo");
        let p = Path::new(r"\\?\C:\Project\demo\src\api\orders.ts");
        assert_eq!(normalize_rel_path(ws, p), "src/api/orders.ts");
    }

    #[test]
    fn test_medium_badge_not_amber_in_markdown() {
        let payload = DiffExportPayload {
            tool_version: "1.10.0".to_string(),
            workspace_root: ".".to_string(),
            diff_spec: "main...HEAD".to_string(),
            merge_base: None,
            min_cochange_pct: 60,
            changed_files: vec![],
            changed_symbols: vec![ChangedSymbolRecord {
                symbol: "calcDiscount".to_string(),
                file: "src/order.ts".to_string(),
                start_line: 12,
                end_line: 30,
                change_type: DiffChangeType::Modified,
                risk_level: "MEDIUM".to_string(),
                impact_score: 0.35,
                pagerank_score: 0.05,
                direct_callers: 1,
                transitive_callers: 2,
                contract_breaking: false,
                hot_path_affected: false,
                affected_routes: vec![],
                recommended_tests: vec![],
                cyclomatic_complexity: 3,
                transitive_loop_depth: 1,
                linear_scan_in_loop: 0,
                alloc_in_loop: 0,
                line_coverage_pct: None,
            }],
            affected_nodes: vec![],
            affected_routes: vec![],
            contract_breaks: vec![],
            missing_co_changes: vec![],
            verification_surfaces: vec![],
            structured_findings: vec![],
            findings: vec![],
            policy_violations: vec![],
            coverage: CoverageReport::default(),
            residual_unknowns: vec![],
            summary: DiffRiskSummary {
                overall_risk: RiskZone::Medium,
                overall_risk_label: "MEDIUM".to_string(),
                impact_score: 0.35,
                confidence_interval: (0.20, 0.50),
                pagerank_score: 0.05,
                direct_callers_count: 1,
                transitive_callers_count: 2,
                hot_path_affected: false,
                contract_breaking: false,
                fail_on: "high".to_string(),
                gate_blocked: false,
                exit_code: 0,
            },
        };
        let md = payload.format_markdown();
        assert!(md.contains("🟡 MEDIUM"));
        assert!(!md.contains("AMBER"));
    }
}

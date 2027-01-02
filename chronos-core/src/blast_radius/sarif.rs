//! # OASIS SARIF 2.1.0 Exporter for `chronos diff`
//!
//! Produces deterministic, GitHub Code Scanning-compatible SARIF 2.1.0 reports
//! covering rules `CHRONOS001`–`CHRONOS009` with:
//! - POSIX `%SRCROOT%`-relative, RFC3986 percent-encoded artifact URIs
//! - Line-shift-invariant dual-seed `xxh64` `partialFingerprints["chronos/v1"]`
//! - Hard safety caps (`<= 5,000` results AND `< 9.5 MB` serialized payload)

use crate::blast_radius::diff_report::{DiffExportPayload, DiffFinding};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::Path;
use xxhash_rust::xxh64::xxh64;

/// Official OASIS SARIF 2.1.0 JSON Schema URI.
pub const SARIF_SCHEMA_URI: &str = "https://json.schemastore.org/sarif-2.1.0.json";
/// SARIF specification version.
pub const SARIF_VERSION: &str = "2.1.0";
/// GitHub Code Scanning hard result cap per run.
pub const MAX_SARIF_RESULTS: usize = 5_000;
/// Safety byte ceiling (< 10 MB GitHub Code Scanning upload cap).
pub const MAX_SARIF_BYTES: usize = 9_500_000;

const XXH_SEED_A: u64 = 0;
const XXH_SEED_B: u64 = 0x9E37_79B9_7F4A_7C15;

#[derive(Debug, Clone, Copy)]
struct RuleMeta {
    index: usize,
    id: &'static str,
    name: &'static str,
    default_level: &'static str,
    precision: &'static str,
    problem_severity: &'static str,
    short_description: &'static str,
    full_description: &'static str,
    help_text: &'static str,
    tags: &'static [&'static str],
}

const RULES: &[RuleMeta] = &[
    RuleMeta {
        index: 0,
        id: "CHRONOS001",
        name: "ContractBreak",
        default_level: "error",
        precision: "high",
        problem_severity: "error",
        short_description: "Breaking public signature or API route contract change",
        full_description: "A public function signature or exposed HTTP API route changed or was removed while downstream callers exist in the 5D knowledge graph.",
        help_text: "Update all downstream callers and API consumers, or keep a backward-compatible overload/route alias.",
        tags: &["correctness", "api-contract", "blast-radius", "chronos"],
    },
    RuleMeta {
        index: 1,
        id: "CHRONOS002",
        name: "HighBlastRadius",
        default_level: "warning",
        precision: "high",
        problem_severity: "warning",
        short_description: "Modified symbol has HIGH or CRITICAL transitive blast radius",
        full_description: "Modifying a high-centrality hub propagates across a large direct and transitive caller tree or affects critical API routes.",
        help_text: "Review transitive callers, run covering verification surfaces, and consider narrowing the change scope.",
        tags: &["maintainability", "architecture", "blast-radius", "chronos"],
    },
    RuleMeta {
        index: 2,
        id: "CHRONOS003",
        name: "MissingCoChangePartner",
        default_level: "warning",
        precision: "medium",
        problem_severity: "warning",
        short_description: "Historical Git co-change partner missing from this diff",
        full_description: "Git commit history shows strong temporal coupling (CO_CHANGES_WITH) between this changed file and a partner file that was not updated in the current diff.",
        help_text: "Inspect the related co-change partner file to verify whether config, schema, tests, or documentation also require synchronized updates.",
        tags: &["maintainability", "co-change", "chronos"],
    },
    RuleMeta {
        index: 3,
        id: "CHRONOS004",
        name: "LoopAmplification",
        default_level: "warning",
        precision: "high",
        problem_severity: "warning",
        short_description: "Nested loops, linear scan in loop, or allocation in loop detected",
        full_description: "Interprocedural loop-depth or allocation analysis detected nested loops (depth >= 3), linear scans inside loops (hidden O(N^2)), or loop allocations in a changed function.",
        help_text: "Replace inner linear scans with indexed maps/sets, hoist invariant allocations outside loops, or flatten nested iterations.",
        tags: &["performance", "efficiency", "chronos"],
    },
    RuleMeta {
        index: 4,
        id: "CHRONOS005",
        name: "UntestedHighImpact",
        default_level: "warning",
        precision: "medium",
        problem_severity: "recommendation",
        short_description: "Changed symbol with active callers has zero traced test coverage",
        full_description: "No TestCase nodes in the 5D graph reach this changed symbol despite active callers or elevated complexity.",
        help_text: "Add a focused unit or integration test exercising the modified behavior and boundary conditions.",
        tags: &["testing", "reliability", "chronos"],
    },
    RuleMeta {
        index: 5,
        id: "CHRONOS006",
        name: "HighComplexity",
        default_level: "note",
        precision: "medium",
        problem_severity: "recommendation",
        short_description: "Elevated cyclomatic complexity in modified symbol",
        full_description: "The modified symbol has elevated branching complexity (cyclomatic complexity >= 5), increasing regression risk.",
        help_text: "Extract cohesive helper functions or early guard clauses to reduce branching depth.",
        tags: &["maintainability", "complexity", "chronos"],
    },
    RuleMeta {
        index: 6,
        id: "CHRONOS007",
        name: "LayerBoundary",
        default_level: "error",
        precision: "high",
        problem_severity: "error",
        short_description: "Architecture layer boundary violation in chronos.toml",
        full_description: "A direct or transitive Imports/Calls edge crosses a disallowed architecture layer boundary configured in chronos.toml.",
        help_text: "Route dependencies through allowed abstraction layers or update layer rules in chronos.toml if the boundary intentionally changed.",
        tags: &["architecture", "layer-boundary", "policy", "chronos"],
    },
    RuleMeta {
        index: 7,
        id: "CHRONOS008",
        name: "ForbiddenImport",
        default_level: "error",
        precision: "high",
        problem_severity: "error",
        short_description: "Forbidden import or dependency configured in chronos.toml",
        full_description: "A module imports a package, symbol, or workspace path explicitly denied by [[forbidden_imports]] in chronos.toml.",
        help_text: "Remove the disallowed import, replace it with an approved adapter, or add a scoped carve-out in chronos.toml.",
        tags: &["architecture", "security", "forbidden-import", "policy", "chronos"],
    },
    RuleMeta {
        index: 8,
        id: "CHRONOS009",
        name: "PolicyThreshold",
        default_level: "warning",
        precision: "high",
        problem_severity: "warning",
        short_description: "Architecture metric or coverage threshold breached in chronos.toml",
        full_description: "A file or symbol exceeded a configured complexity, coupling, loop depth, LOC, or freshness-verified coverage threshold in chronos.toml.",
        help_text: "Refactor to lower coupling/complexity, split oversized files, or add runtime tests to raise freshness-verified line coverage.",
        tags: &["maintainability", "quality", "policy", "chronos"],
    },
];

fn lookup_rule(rule_id: &str) -> &'static RuleMeta {
    RULES
        .iter()
        .find(|r| r.id == rule_id)
        .unwrap_or(&RULES[1])
}

/// Normalize any workspace or Windows verbatim path (`\\?\C:\...`) into a deterministic
/// POSIX `%SRCROOT%`-relative URI with RFC3986 percent-encoding (preserving `/`).
pub fn normalize_sarif_uri(workspace_root: &Path, raw_path: &str) -> String {
    let clean_ws = workspace_root
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    let clean_ws = clean_ws.trim_end_matches('/');

    let mut clean_p = raw_path
        .trim()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");

    if !clean_ws.is_empty() {
        let prefix = format!("{clean_ws}/");
        let starts_with_ws = clean_p.starts_with(&prefix)
            || (clean_p.len() > prefix.len()
                && clean_p[..prefix.len()].eq_ignore_ascii_case(&prefix));
        if starts_with_ws {
            clean_p = clean_p[prefix.len()..].to_string();
        }
    }

    // Strip any remaining Windows drive letter (e.g., "C:/...") or leading slashes.
    let bytes = clean_p.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        clean_p = clean_p[3..].to_string();
    }

    let mut parts: Vec<&str> = Vec::new();
    for seg in clean_p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                let _ = parts.pop();
            }
            other => parts.push(other),
        }
    }

    if parts.is_empty() {
        return "unknown".to_string();
    }

    parts
        .into_iter()
        .map(percent_encode_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn percent_encode_segment(seg: &str) -> String {
    let mut out = String::with_capacity(seg.len());
    for b in seg.as_bytes() {
        let is_unreserved =
            b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'.' | b'_' | b'~');
        if is_unreserved {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// Compute a line-shift-invariant 128-bit hex fingerprint using dual-seed `xxh64`.
///
/// Deliberately excludes line numbers so moving lines up/down in a PR preserves
/// GitHub Code Scanning alert identity across pushes.
pub fn compute_chronos_fingerprint(
    rule_id: &str,
    normalized_uri: &str,
    symbol: &str,
    target: &str,
) -> String {
    let canonical = format!("{rule_id}\0{normalized_uri}\0{symbol}\0{target}");
    let h1 = xxh64(canonical.as_bytes(), XXH_SEED_A);
    let h2 = xxh64(canonical.as_bytes(), XXH_SEED_B);
    format!("{h1:016x}{h2:016x}")
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifMessage {
    text: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifArtifactLocation {
    uri: String,
    uri_base_id: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifRegion {
    start_line: usize,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifPhysicalLocation {
    artifact_location: SarifArtifactLocation,
    region: SarifRegion,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifLocation {
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<usize>,
    physical_location: SarifPhysicalLocation,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<SarifMessage>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SarifResult {
    rule_id: String,
    rule_index: usize,
    level: String,
    message: SarifMessage,
    locations: Vec<SarifLocation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    related_locations: Vec<SarifLocation>,
    partial_fingerprints: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    properties: Option<Value>,
}

fn level_rank(level: &str) -> u8 {
    match level {
        "error" => 0,
        "warning" => 1,
        _ => 2,
    }
}

fn normalize_level(raw: &str) -> &'static str {
    match raw {
        "error" => "error",
        "warning" => "warning",
        _ => "note",
    }
}

fn build_rules_json() -> Vec<Value> {
    RULES
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "shortDescription": { "text": r.short_description },
                "fullDescription": { "text": r.full_description },
                "helpUri": "https://github.com/ptai-eng/chronos-agent#sarif-rules",
                "help": {
                    "text": r.help_text,
                    "markdown": format!("**{} ({})**\n\n{}", r.id, r.name, r.help_text)
                },
                "defaultConfiguration": { "level": r.default_level },
                "properties": {
                    "tags": r.tags,
                    "precision": r.precision,
                    "problem.severity": r.problem_severity
                }
            })
        })
        .collect()
}

fn build_result(ws_root: &Path, finding: &DiffFinding) -> SarifResult {
    let rule = lookup_rule(&finding.rule_id);
    let uri = normalize_sarif_uri(ws_root, &finding.file);
    let start_line = finding.line.max(1);
    let level = normalize_level(&finding.severity).to_string();

    let mut related_locations = Vec::new();
    if let Some(ref rel_file) = finding.related_file {
        let rel_uri = normalize_sarif_uri(ws_root, rel_file);
        related_locations.push(SarifLocation {
            id: Some(1),
            physical_location: SarifPhysicalLocation {
                artifact_location: SarifArtifactLocation {
                    uri: rel_uri,
                    uri_base_id: "%SRCROOT%",
                },
                region: SarifRegion {
                    start_line: finding.related_line.unwrap_or(1).max(1),
                },
            },
            message: Some(SarifMessage {
                text: finding
                    .related_message
                    .clone()
                    .unwrap_or_else(|| format!("Related file `{rel_file}`")),
            }),
        });
    }

    let mut partial_fingerprints = BTreeMap::new();
    partial_fingerprints.insert(
        "chronos/v1".to_string(),
        compute_chronos_fingerprint(&finding.rule_id, &uri, &finding.symbol, &finding.target),
    );

    let mut props = json!({
        "symbol": finding.symbol,
        "score": (finding.score * 1000.0).round() / 1000.0,
        "failureScenario": finding.failure_scenario,
    });
    if let (Some(cov), Some(obj)) = (finding.line_coverage_pct, props.as_object_mut()) {
        obj.insert("lineCoveragePct".to_string(), json!((cov * 10.0).round() / 10.0));
    }

    SarifResult {
        rule_id: rule.id.to_string(),
        rule_index: rule.index,
        level,
        message: SarifMessage {
            text: finding.message.clone(),
        },
        locations: vec![SarifLocation {
            id: None,
            physical_location: SarifPhysicalLocation {
                artifact_location: SarifArtifactLocation {
                    uri,
                    uri_base_id: "%SRCROOT%",
                },
                region: SarifRegion { start_line },
            },
            message: None,
        }],
        related_locations,
        partial_fingerprints,
        properties: Some(props),
    }
}

fn render_sarif_doc(
    payload: &DiffExportPayload,
    results: &[SarifResult],
    original_total: usize,
    truncated: bool,
    pretty: bool,
) -> String {
    let mut run_props = Map::new();
    run_props.insert("diffSpec".to_string(), json!(payload.diff_spec));
    run_props.insert(
        "overallRisk".to_string(),
        json!(payload.summary.overall_risk_label),
    );
    run_props.insert(
        "impactScore".to_string(),
        json!((payload.summary.impact_score * 1000.0).round() / 1000.0),
    );
    run_props.insert(
        "coverageCompleteness".to_string(),
        json!(payload.coverage.completeness),
    );
    run_props.insert("truncated".to_string(), json!(truncated));
    run_props.insert("totalFindingsBeforeCap".to_string(), json!(original_total));
    run_props.insert(
        "omittedResults".to_string(),
        json!(original_total.saturating_sub(results.len())),
    );
    if !payload.residual_unknowns.is_empty() {
        run_props.insert(
            "residualUnknowns".to_string(),
            json!(payload.residual_unknowns),
        );
    }

    let doc = json!({
        "$schema": SARIF_SCHEMA_URI,
        "version": SARIF_VERSION,
        "runs": [{
            "tool": {
                "driver": {
                    "name": "CHRONOS-AGENT",
                    "version": payload.tool_version,
                    "semanticVersion": payload.tool_version,
                    "informationUri": "https://github.com/ptai-eng/chronos-agent",
                    "rules": build_rules_json()
                }
            },
            "originalUriBaseIds": {
                "%SRCROOT%": {
                    "description": {
                        "text": "Workspace root directory."
                    }
                }
            },
            "invocations": [{
                "executionSuccessful": true
            }],
            "results": results,
            "properties": Value::Object(run_props)
        }]
    });

    if pretty {
        serde_json::to_string_pretty(&doc).unwrap_or_else(|_| "{}".to_string())
    } else {
        serde_json::to_string(&doc).unwrap_or_else(|_| "{}".to_string())
    }
}

/// Export a `DiffExportPayload` as an OASIS SARIF 2.1.0 JSON string using default limits
/// (`5,000` results max, `9.5 MB` max).
pub fn export_sarif(payload: &DiffExportPayload) -> String {
    export_sarif_with_limits(payload, MAX_SARIF_RESULTS, MAX_SARIF_BYTES)
}

/// Export a `DiffExportPayload` as SARIF 2.1.0 enforcing explicit result and byte limits.
pub fn export_sarif_with_limits(
    payload: &DiffExportPayload,
    max_results: usize,
    max_bytes: usize,
) -> String {
    let ws_root = Path::new(&payload.workspace_root);
    let mut sorted: Vec<&DiffFinding> = payload.findings.iter().collect();
    sorted.sort_by(|a, b| {
        let ua = normalize_sarif_uri(ws_root, &a.file);
        let ub = normalize_sarif_uri(ws_root, &b.file);
        level_rank(normalize_level(&a.severity))
            .cmp(&level_rank(normalize_level(&b.severity)))
            .then_with(|| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| ua.cmp(&ub))
            .then_with(|| a.line.max(1).cmp(&b.line.max(1)))
            .then_with(|| a.rule_id.cmp(&b.rule_id))
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.target.cmp(&b.target))
    });

    let original_total = sorted.len();
    let mut truncated = false;
    if sorted.len() > max_results {
        sorted.truncate(max_results);
        truncated = true;
    }

    let mut results: Vec<SarifResult> = sorted.iter().map(|f| build_result(ws_root, f)).collect();

    // Pretty print small reports for readability; fall back to compact JSON if needed.
    let pretty = results.len() <= 250;
    let rendered = render_sarif_doc(payload, &results, original_total, truncated, pretty);
    if rendered.len() <= max_bytes {
        return rendered;
    }

    if pretty {
        let compact = render_sarif_doc(payload, &results, original_total, truncated, false);
        if compact.len() <= max_bytes {
            return compact;
        }
    }

    // Step 1: Trim secondary metadata (relatedLocations & extra properties) while keeping findings.
    for r in &mut results {
        r.related_locations.clear();
        r.properties = None;
    }
    let rendered = render_sarif_doc(payload, &results, original_total, true, false);
    if rendered.len() <= max_bytes {
        return rendered;
    }

    // Step 2: Drop lowest-severity `note` findings first.
    let prev_len = results.len();
    results.retain(|r| r.level != "note");
    if results.len() != prev_len {
        let rendered = render_sarif_doc(payload, &results, original_total, true, false);
        if rendered.len() <= max_bytes {
            return rendered;
        }
    }

    // Step 3: Binary-search the largest prefix of highest-priority results fitting `max_bytes`.
    let mut lo = 0usize;
    let mut hi = results.len();
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let candidate = render_sarif_doc(payload, &results[..mid], original_total, true, false);
        if candidate.len() <= max_bytes {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    results.truncate(lo);
    render_sarif_doc(payload, &results, original_total, true, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_windows_verbatim_and_space_uri_normalization() {
        let ws = Path::new(r"\\?\C:\Project\My Repo");
        let uri = normalize_sarif_uri(ws, r"\\?\C:\Project\My Repo\src\my file#1.ts");
        assert_eq!(uri, "src/my%20file%231.ts");
        assert!(!uri.contains('\\'));
        assert!(!uri.starts_with('/'));
    }

    #[test]
    fn test_fingerprint_invariant_to_line_shift() {
        let f1 = compute_chronos_fingerprint("CHRONOS001", "src/order.ts", "applyDiscount", "signature_changed");
        let f2 = compute_chronos_fingerprint("CHRONOS001", "src/order.ts", "applyDiscount", "signature_changed");
        let f3 = compute_chronos_fingerprint("CHRONOS001", "src/order.ts", "applyDiscount", "function_removed");
        assert_eq!(f1.len(), 32);
        assert_eq!(f1, f2);
        assert_ne!(f1, f3);
    }
}

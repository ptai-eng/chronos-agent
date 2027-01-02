//! # OASIS SARIF 2.1.0 Conformance & Hardening Integration Tests (`T3` / Exit Gate `G2`)

use chronos_core::blast_radius::diff_report::{
    build_diff_findings, ChangedFileRecord, ChangedSymbolRecord, ContractBreakFinding,
    DiffChangeType, DiffExportPayload, DiffFinding, DiffRiskSummary, MissingCoChangePartner,
};
use chronos_core::blast_radius::impact_matrix::{CoverageReport, RiskZone};
use chronos_core::blast_radius::sarif::{
    compute_chronos_fingerprint, export_sarif, export_sarif_with_limits, normalize_sarif_uri,
    MAX_SARIF_BYTES, MAX_SARIF_RESULTS, SARIF_SCHEMA_URI, SARIF_VERSION,
};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

fn sample_payload_with_all_rules() -> DiffExportPayload {
    let changed_symbols = vec![ChangedSymbolRecord {
        symbol: "applyDiscount".to_string(),
        file: r"\\?\C:\Workspace\App\src\order service.ts".to_string(),
        start_line: 42,
        end_line: 98,
        change_type: DiffChangeType::Modified,
        risk_level: "CRITICAL".to_string(),
        impact_score: 0.91,
        pagerank_score: 0.085,
        direct_callers: 4,
        transitive_callers: 12,
        contract_breaking: true,
        hot_path_affected: false,
        affected_routes: vec!["POST /orders/:id/discount".to_string()],
        recommended_tests: vec![],
        cyclomatic_complexity: 9,
        transitive_loop_depth: 3,
        linear_scan_in_loop: 1,
        alloc_in_loop: 2,
        line_coverage_pct: None,
    }];
    let contract_breaks = vec![ContractBreakFinding {
        file: r"\\?\C:\Workspace\App\src\order service.ts".to_string(),
        line: 42,
        symbol: "applyDiscount".to_string(),
        kind: "signature_changed".to_string(),
        old_signature: Some("fn applyDiscount(orderId: string, pct: number)".to_string()),
        new_signature: Some("fn applyDiscount(orderId: string, pct: number, currency: string)".to_string()),
        direct_callers: 4,
    }];
    let missing_co_changes = vec![MissingCoChangePartner {
        changed_file: r"\\?\C:\Workspace\App\src\order service.ts".to_string(),
        partner_file: r"\\?\C:\Workspace\App\config\pricing.json".to_string(),
        confidence_pct: 80,
        shared_commits: 8,
    }];
    let findings = build_diff_findings(&changed_symbols, &contract_breaks, &missing_co_changes, &[]);

    DiffExportPayload {
        tool_version: env!("CARGO_PKG_VERSION").to_string(),
        workspace_root: r"\\?\C:\Workspace\App".to_string(),
        diff_spec: "main...HEAD".to_string(),
        merge_base: Some("deadbeef".to_string()),
        min_cochange_pct: 60,
        changed_files: vec![ChangedFileRecord {
            path: "src/order service.ts".to_string(),
            change_type: DiffChangeType::Modified,
            is_ast_supported: true,
            added_lines: vec![42],
            deleted_lines: vec![42],
        }],
        changed_symbols,
        affected_nodes: vec![],
        affected_routes: vec!["POST /orders/:id/discount".to_string()],
        contract_breaks,
        missing_co_changes,
        verification_surfaces: vec![],
        structured_findings: vec![],
        findings,
        policy_violations: vec![],
        coverage: CoverageReport::default(),
        residual_unknowns: vec![],
        summary: DiffRiskSummary {
            overall_risk: RiskZone::Critical,
            overall_risk_label: "CRITICAL".to_string(),
            impact_score: 0.91,
            confidence_interval: (0.78, 1.0),
            pagerank_score: 0.085,
            direct_callers_count: 4,
            transitive_callers_count: 12,
            hot_path_affected: false,
            contract_breaking: true,
            fail_on: "high".to_string(),
            gate_blocked: true,
            exit_code: 1,
        },
    }
}

/// Validate exported SARIF keys recursively against the vendored OASIS SARIF 2.1.0 schema definitions.
fn assert_matches_oasis_schema_structure(doc: &Value) {
    let schema_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/sarif-schema-2.1.0.json");
    let schema_raw = std::fs::read_to_string(&schema_path)
        .expect("OASIS sarif-schema-2.1.0.json fixture must exist");
    let schema: Value = serde_json::from_str(&schema_raw).expect("valid schema JSON");

    // Verify top-level required properties and allowed keys from OASIS schema.
    let top_props = schema["properties"].as_object().unwrap();
    for key in doc.as_object().unwrap().keys() {
        assert!(top_props.contains_key(key), "Unexpected top-level SARIF key: {key}");
    }
    assert_eq!(doc["version"].as_str(), Some(SARIF_VERSION));
    assert_eq!(doc["$schema"].as_str(), Some(SARIF_SCHEMA_URI));

    let defs = schema["definitions"].as_object().unwrap();
    let run_props = defs["run"]["properties"].as_object().unwrap();
    let driver_props = defs["toolComponent"]["properties"].as_object().unwrap();
    let rule_props = defs["reportingDescriptor"]["properties"].as_object().unwrap();
    let result_props = defs["result"]["properties"].as_object().unwrap();
    let loc_props = defs["location"]["properties"].as_object().unwrap();
    let phys_props = defs["physicalLocation"]["properties"].as_object().unwrap();
    let art_props = defs["artifactLocation"]["properties"].as_object().unwrap();
    let reg_props = defs["region"]["properties"].as_object().unwrap();

    let runs = doc["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    for key in run.as_object().unwrap().keys() {
        assert!(run_props.contains_key(key), "Unexpected run key: {key}");
    }
    let driver = &run["tool"]["driver"];
    for key in driver.as_object().unwrap().keys() {
        assert!(driver_props.contains_key(key), "Unexpected driver key: {key}");
    }
    for rule in driver["rules"].as_array().unwrap() {
        for key in rule.as_object().unwrap().keys() {
            assert!(rule_props.contains_key(key), "Unexpected rule key: {key}");
        }
    }
    for res in run["results"].as_array().unwrap() {
        for key in res.as_object().unwrap().keys() {
            assert!(result_props.contains_key(key), "Unexpected result key: {key}");
        }
        assert!(matches!(
            res["level"].as_str(),
            Some("error" | "warning" | "note")
        ));
        for loc in res["locations"].as_array().unwrap() {
            for key in loc.as_object().unwrap().keys() {
                assert!(loc_props.contains_key(key), "Unexpected location key: {key}");
            }
            let phys = &loc["physicalLocation"];
            for key in phys.as_object().unwrap().keys() {
                assert!(phys_props.contains_key(key), "Unexpected physicalLocation key: {key}");
            }
            let art = &phys["artifactLocation"];
            for key in art.as_object().unwrap().keys() {
                assert!(art_props.contains_key(key), "Unexpected artifactLocation key: {key}");
            }
            let reg = &phys["region"];
            for key in reg.as_object().unwrap().keys() {
                assert!(reg_props.contains_key(key), "Unexpected region key: {key}");
            }
            assert!(reg["startLine"].as_u64().unwrap() >= 1);
        }
    }
}

#[test]
fn test_sarif_all_six_rules_uris_and_oasis_conformance() {
    let payload = sample_payload_with_all_rules();
    let sarif_str = export_sarif(&payload);
    let doc: Value = serde_json::from_str(&sarif_str).expect("valid SARIF JSON");
    assert_matches_oasis_schema_structure(&doc);

    let results = doc["runs"][0]["results"].as_array().unwrap();
    let rule_ids: HashSet<&str> = results
        .iter()
        .filter_map(|r| r["ruleId"].as_str())
        .collect();
    for expected in [
        "CHRONOS001",
        "CHRONOS002",
        "CHRONOS003",
        "CHRONOS004",
        "CHRONOS005",
        "CHRONOS006",
    ] {
        assert!(
            rule_ids.contains(expected),
            "Missing rule {expected} in SARIF output: {rule_ids:?}"
        );
    }

    // Verify Windows verbatim prefix stripped and spaces percent-encoded
    for res in results {
        let art = &res["locations"][0]["physicalLocation"]["artifactLocation"];
        assert_eq!(art["uriBaseId"].as_str(), Some("%SRCROOT%"));
        let uri = art["uri"].as_str().unwrap();
        assert_eq!(uri, "src/order%20service.ts");
        assert!(!uri.contains('\\'));
        assert!(!uri.contains("C:"));
        assert!(res["partialFingerprints"]["chronos/v1"]
            .as_str()
            .is_some_and(|fp| fp.len() == 32));
    }

    // Verify CHRONOS003 carries partner in relatedLocations
    let cochange = results
        .iter()
        .find(|r| r["ruleId"].as_str() == Some("CHRONOS003"))
        .unwrap();
    let rel_uri = cochange["relatedLocations"][0]["physicalLocation"]["artifactLocation"]["uri"]
        .as_str()
        .unwrap();
    assert_eq!(rel_uri, "config/pricing.json");
}

#[test]
fn test_sarif_fingerprint_stable_across_line_shifts() {
    let p1 = sample_payload_with_all_rules();
    let mut p2 = sample_payload_with_all_rules();
    for f in &mut p2.findings {
        f.line += 137;
    }

    let d1: Value = serde_json::from_str(&export_sarif(&p1)).unwrap();
    let d2: Value = serde_json::from_str(&export_sarif(&p2)).unwrap();

    let fps1: Vec<&str> = d1["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["partialFingerprints"]["chronos/v1"].as_str().unwrap())
        .collect();
    let fps2: Vec<&str> = d2["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["partialFingerprints"]["chronos/v1"].as_str().unwrap())
        .collect();

    assert_eq!(fps1, fps2, "Line-number shifts must not change chronos/v1 fingerprints");
    assert_eq!(
        normalize_sarif_uri(Path::new(r"\\?\C:\repo"), r"\\?\C:\repo\a\b c.rs"),
        "a/b%20c.rs"
    );
    assert_eq!(
        compute_chronos_fingerprint("CHRONOS001", "a/b.rs", "foo", "sig").len(),
        32
    );
}

#[test]
fn test_sarif_caps_at_5000_results_and_under_9_5_mb() {
    let mut payload = sample_payload_with_all_rules();
    payload.findings = (0..5_005)
        .map(|i| DiffFinding {
            rule_id: if i == 0 {
                "CHRONOS001".to_string()
            } else {
                "CHRONOS006".to_string()
            },
            severity: if i == 0 {
                "error".to_string()
            } else {
                "note".to_string()
            },
            file: format!("src/mod_{}/file_{i}.rs", i % 50),
            line: (i % 400) + 1,
            symbol: format!("fn_{i}"),
            target: format!("cc:{i}"),
            short_summary: format!("Finding {i}"),
            message: format!("Finding {i} description"),
            failure_scenario: "Scenario".to_string(),
            related_file: None,
            related_line: None,
            related_message: None,
            score: if i == 0 { 0.99 } else { 0.25 },
            line_coverage_pct: None,
        })
        .collect();

    let sarif_str = export_sarif(&payload);
    assert!(
        sarif_str.len() <= MAX_SARIF_BYTES,
        "SARIF exceeded 9.5 MB cap: {}",
        sarif_str.len()
    );
    let doc: Value = serde_json::from_str(&sarif_str).unwrap();
    let results = doc["runs"][0]["results"].as_array().unwrap();
    assert_eq!(results.len(), MAX_SARIF_RESULTS);
    assert_eq!(results[0]["ruleId"].as_str(), Some("CHRONOS001"));
    assert_eq!(doc["runs"][0]["properties"]["truncated"].as_bool(), Some(true));
    assert_eq!(
        doc["runs"][0]["properties"]["totalFindingsBeforeCap"].as_u64(),
        Some(5_005)
    );

    // Byte-cap trimming test (> 10 MB synthetic findings trimmed strictly under MAX_SARIF_BYTES)
    let huge_msg = "X".repeat(8_000);
    payload.findings = (0..1_500)
        .map(|i| DiffFinding {
            rule_id: if i < 5 {
                "CHRONOS001".to_string()
            } else {
                "CHRONOS006".to_string()
            },
            severity: if i < 5 {
                "error".to_string()
            } else {
                "note".to_string()
            },
            file: format!("src/huge_{i}.rs"),
            line: 10,
            symbol: format!("huge_{i}"),
            target: "t".to_string(),
            short_summary: "Huge".to_string(),
            message: huge_msg.clone(),
            failure_scenario: huge_msg.clone(),
            related_file: Some("src/partner.rs".to_string()),
            related_line: Some(1),
            related_message: Some("Partner".to_string()),
            score: if i < 5 { 0.95 } else { 0.20 },
            line_coverage_pct: None,
        })
        .collect();

    let trimmed = export_sarif_with_limits(&payload, MAX_SARIF_RESULTS, MAX_SARIF_BYTES);
    assert!(
        trimmed.len() <= MAX_SARIF_BYTES,
        "Byte-trimmed SARIF exceeded cap: {}",
        trimmed.len()
    );
    let tdoc: Value = serde_json::from_str(&trimmed).unwrap();
    assert_eq!(tdoc["runs"][0]["properties"]["truncated"].as_bool(), Some(true));
    let t_results = tdoc["runs"][0]["results"].as_array().unwrap();
    assert!(t_results.len() >= 5, "Must preserve high-priority CHRONOS001 errors");
    assert_eq!(t_results[0]["ruleId"].as_str(), Some("CHRONOS001"));
}

#[test]
fn test_sarif_policy_rules_chronos007_008_009_schema_and_fingerprint() {
    use chronos_core::blast_radius::diff_report_policy::diff_findings_from_policy;
    use chronos_core::policy::{PolicyEdgePath, PolicyRuleKind, PolicySeverity, PolicyViolation};

    let make_violations = |line: usize| {
        vec![
            PolicyViolation {
                rule_id: "layer:domain".to_string(),
                sarif_rule_id: "CHRONOS007".to_string(),
                kind: PolicyRuleKind::LayerBoundary,
                severity: PolicySeverity::Error,
                file: "src/domain/order.rs".to_string(),
                symbol: Some("apply".to_string()),
                node_id: None,
                line: Some(line),
                message: "Layer domain must not depend on infra".to_string(),
                remediation: Some("Use a port trait".to_string()),
                edge_path: Some(PolicyEdgePath {
                    from_file: "src/domain/order.rs".to_string(),
                    from_layer: Some("domain".to_string()),
                    from_symbol: Some("apply".to_string()),
                    to_file: Some("src/infra/db.rs".to_string()),
                    to_layer: Some("infra".to_string()),
                    to_symbol: Some("query".to_string()),
                    edge_kind: "CALLS".to_string(),
                    provenance: Some("Ast".to_string()),
                    line: Some(line),
                    path_hops: vec!["src/domain/order.rs".into(), "src/infra/db.rs".into()],
                }),
                metric: None,
                actual: None,
                limit: None,
            },
            PolicyViolation {
                rule_id: "no-eval".to_string(),
                sarif_rule_id: "CHRONOS008".to_string(),
                kind: PolicyRuleKind::ForbiddenImport,
                severity: PolicySeverity::Error,
                file: "src/ui/widget.ts".to_string(),
                symbol: None,
                node_id: None,
                line: Some(line),
                message: "Forbidden import 'eval-lib'".to_string(),
                remediation: None,
                edge_path: Some(PolicyEdgePath {
                    from_file: "src/ui/widget.ts".to_string(),
                    from_layer: None,
                    from_symbol: None,
                    to_file: None,
                    to_layer: None,
                    to_symbol: Some("eval-lib".to_string()),
                    edge_kind: "RAW_IMPORT".to_string(),
                    provenance: Some("Ast".to_string()),
                    line: Some(line),
                    path_hops: vec![],
                }),
                metric: None,
                actual: None,
                limit: None,
            },
            PolicyViolation {
                rule_id: "threshold:min_line_coverage_pct".to_string(),
                sarif_rule_id: "CHRONOS009".to_string(),
                kind: PolicyRuleKind::Threshold,
                severity: PolicySeverity::Warning,
                file: "src/core/calc.rs".to_string(),
                symbol: Some("tax".to_string()),
                node_id: None,
                line: Some(line),
                message: "Line coverage 40.0% < 80.0%".to_string(),
                remediation: None,
                edge_path: None,
                metric: Some("min_line_coverage_pct".to_string()),
                actual: Some(40.0),
                limit: Some(80.0),
            },
        ]
    };

    let mut p1 = sample_payload_with_all_rules();
    p1.policy_violations = make_violations(10);
    p1.findings = diff_findings_from_policy(&p1.policy_violations);
    let doc1: Value = serde_json::from_str(&export_sarif(&p1)).unwrap();
    assert_matches_oasis_schema_structure(&doc1);

    let rule_ids: HashSet<&str> = doc1["runs"][0]["tool"]["driver"]["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    for expected in ["CHRONOS007", "CHRONOS008", "CHRONOS009"] {
        assert!(rule_ids.contains(expected), "Missing {expected} in SARIF rules");
    }

    let mut p2 = sample_payload_with_all_rules();
    p2.policy_violations = make_violations(99);
    p2.findings = diff_findings_from_policy(&p2.policy_violations);
    let doc2: Value = serde_json::from_str(&export_sarif(&p2)).unwrap();
    for i in 0..3 {
        assert_eq!(
            doc1["runs"][0]["results"][i]["partialFingerprints"]["chronos/v1"],
            doc2["runs"][0]["results"][i]["partialFingerprints"]["chronos/v1"],
            "SARIF fingerprint must be line-shift invariant"
        );
    }
    let cov_prop = doc1["runs"][0]["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["ruleId"] == "CHRONOS009")
        .and_then(|r| r["properties"]["lineCoveragePct"].as_f64());
    assert_eq!(cov_prop, Some(40.0));
}

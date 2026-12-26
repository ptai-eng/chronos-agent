//! # Standalone HTML/SVG Dashboard Compatibility Wrapper
//!
//! Delegates `generate_html_dashboard` to the hardened, zero-CDN, strict-CSP
//! offline template in `html_report::generate_blast_radius_html`.

use crate::blast_radius::html_report::generate_blast_radius_html;
use crate::blast_radius::impact_matrix::BlastRadiusReport;

/// Generate a standalone offline HTML dashboard for single-symbol blast-radius visualization.
pub fn generate_html_dashboard(report: &BlastRadiusReport) -> String {
    generate_blast_radius_html(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::blast_radius::html_report::html_escape;
    use crate::blast_radius::impact_matrix::{
        AffectedNode, BlastRadiusReport, CoverageReport, RiskZone,
    };

    #[test]
    fn test_html_generation_valid() {
        let report = BlastRadiusReport {
            changed_nodes: vec!["getUser".to_string()],
            overall_risk: RiskZone::Critical,
            impact_score: 0.85,
            confidence_interval: (0.70, 1.0),
            pagerank_score: 0.35,
            coverage: CoverageReport::default(),
            residual_unknowns: vec![],
            affected_nodes: vec![AffectedNode {
                node_name: "handleRequest".to_string(),
                file: "src/api.ts".to_string(),
                line: 25,
                risk_zone: RiskZone::Critical,
                reason: "Direct caller".to_string(),
                impact_score: 0.9,
            }],
            affected_routes: vec!["GET /users/:id".to_string()],
            direct_callers_count: 3,
            transitive_callers_count: 7,
            hot_path_affected: true,
            contract_breaking: true,
            verification_surfaces: vec![],
            structured_findings: vec![],
        };

        let html = generate_html_dashboard(&report);
        assert!(html.starts_with("<!DOCTYPE html>"), "Should be valid HTML");
        assert!(html.contains("CRITICAL"), "Should show risk level");
        assert!(html.contains("getUser"), "Should show changed node");
        assert!(html.contains("HOT PATH AFFECTED"), "Should show hot path warning");
        assert!(html.contains("CONTRACT BREAKING"), "Should show contract warning");
        assert!(html.len() > 5000, "Dashboard should be substantial HTML");
    }

    #[test]
    fn test_html_escape() {
        assert_eq!(
            html_escape("<script>alert('xss')</script>"),
            "&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt;"
        );
    }
}

//! # Gate 5 — `chronos.toml` Architecture Policy Delta Gate
//!
//! Runs line-free policy delta evaluation (`crate::policy::delta`) directly over
//! `ShadowGraphOverlay<'g>`:
//! - Missing default `chronos.toml` is a zero-cost no-op.
//! - Malformed `chronos.toml`, symlink escapes, or ambiguous layer overlaps fail closed
//!   with a `policy_config_error` finding.
//! - `PolicySeverity::Error` maps to `FindingSeverity::Block` in `Standard`/`Strict`
//!   (bypassable via `force: true`) and `FindingSeverity::Warn` in `Advisory`.

use crate::policy::{
    evaluate_policy_delta_for_overlay, load_policy, map_policy_severity, LoadedPolicy,
};
use crate::quality_gate::overlay::ShadowGraphOverlay;
use crate::quality_gate::{mode_severity, FindingSeverity, GateKind, QualityFinding, QualityGateReport};

/// Execute Gate 5 by discovering `<workspace_root>/chronos.toml` from `overlay.before`.
pub(crate) fn run_policy_gate(overlay: &ShadowGraphOverlay<'_>, report: &mut QualityGateReport) {
    let Some(root) = overlay.before.workspace_root.as_deref() else {
        return;
    };
    let loaded = match load_policy(root, None) {
        Ok(p) => p,
        Err(err) => {
            let sev = mode_severity(
                report.mode,
                FindingSeverity::Block,
                FindingSeverity::Block,
                FindingSeverity::Warn,
            );
            report.add_unknown(format!("Policy config error: {err:#}"));
            report.push(QualityFinding::new(
                GateKind::Policy,
                "policy_config_error",
                sev,
                "chronos.toml",
                None,
                None,
                None,
                None,
                format!("Failed to load chronos.toml: {err:#}"),
                Some("Fix syntax, schema, symlink, or overlap errors in chronos.toml".to_string()),
            ));
            return;
        }
    };
    if !loaded.policy_loaded {
        return;
    }
    run_policy_gate_with_policy(overlay, &loaded, report);
}

/// Execute Gate 5 against an already-loaded `LoadedPolicy`.
pub(crate) fn run_policy_gate_with_policy(
    overlay: &ShadowGraphOverlay<'_>,
    policy: &LoadedPolicy,
    report: &mut QualityGateReport,
) {
    if !policy.policy_loaded {
        return;
    }
    let delta = match evaluate_policy_delta_for_overlay(overlay, policy) {
        Ok(d) => d,
        Err(err) => {
            let sev = mode_severity(
                report.mode,
                FindingSeverity::Block,
                FindingSeverity::Block,
                FindingSeverity::Warn,
            );
            report.add_unknown(format!("Policy evaluation error: {err:#}"));
            report.push(QualityFinding::new(
                GateKind::Policy,
                "policy_config_error",
                sev,
                policy.path_display().unwrap_or_else(|| "chronos.toml".to_string()),
                None,
                None,
                None,
                None,
                format!("Policy evaluation failed: {err:#}"),
                Some("Resolve ambiguous layer overlap or policy configuration errors".to_string()),
            ));
            return;
        }
    };

    for unknown in delta.residual_unknowns {
        report.add_unknown(unknown);
    }
    for v in delta.violations {
        let sev = map_policy_severity(v.severity, report.mode);
        report.push(QualityFinding::new(
            GateKind::Policy,
            v.sarif_rule_id,
            sev,
            v.file,
            v.symbol,
            v.node_id,
            v.line,
            None,
            v.message,
            v.remediation,
        ));
    }
}

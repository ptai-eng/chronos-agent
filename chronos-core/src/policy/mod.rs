//! # `chronos.toml` Architecture Governance Engine (`chronos-core/src/policy`)
//!
//! Enforces declarative repository policies across full-repo checks (`chronos check`),
//! PR blast-radius audits (`chronos diff` / SARIF `CHRONOS007`–`CHRONOS009`),
//! `chronos_analyze_file`, and write-time gates (`chronos_apply_plan` Gate 5 &
//! `chronos_edit_symbol` Stage 2.5 via line-free delta evaluation).

pub mod config;
mod config_fs;
pub mod delta;
pub mod evaluator;
mod overlap;
mod overlay_imports;

#[cfg(test)]
mod tests;

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::graph::schema::{ChronosGraph, NodeId};
use crate::graph::store::compute_file_xxhash64;
use crate::quality_gate::{mode_severity, FindingSeverity, QualityGateMode};

pub use config::{
    parse_and_compile_toml, CompiledForbiddenImport, CompiledLayer, CompiledPolicy,
    CompiledThresholdOverride, EffectiveThresholds, ForbiddenImportRule, LayerDepMode, LayerRule,
    LoadedPolicy, PolicyConfig, PolicyMode, PolicySettings, PolicySeverity, ThresholdOverride,
    ThresholdRule, ThresholdsConfig, DEFAULT_POLICY_FILENAME, MAX_FORBIDDEN_IMPORTS, MAX_LAYERS,
    MAX_POLICY_BYTES, MAX_THRESHOLD_OVERRIDES, SUPPORTED_SCHEMA_VERSION,
};
pub use config_fs::{load_policy, load_policy_from_path};
pub use delta::{evaluate_policy_delta, evaluate_policy_delta_for_overlay, PolicyDeltaReport};
pub use evaluator::{evaluate_policy, evaluate_policy_for_file, evaluate_policy_for_files};

/// Rule category corresponding 1:1 with SARIF rule IDs `CHRONOS007`–`CHRONOS009`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyRuleKind {
    LayerBoundary,
    ForbiddenImport,
    Threshold,
}

impl PolicyRuleKind {
    pub fn sarif_rule_id(self) -> &'static str {
        match self {
            Self::LayerBoundary => "CHRONOS007",
            Self::ForbiddenImport => "CHRONOS008",
            Self::Threshold => "CHRONOS009",
        }
    }
}

/// Exact edge path explaining why a layer boundary or forbidden import rule fired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyEdgePath {
    pub from_file: String,
    pub from_layer: Option<String>,
    pub from_symbol: Option<String>,
    pub to_file: Option<String>,
    pub to_layer: Option<String>,
    pub to_symbol: Option<String>,
    /// `"IMPORTS"` | `"CALLS"` | `"RAW_IMPORT"` | `"TRANSITIVE_DEP"`
    pub edge_kind: String,
    pub provenance: Option<String>,
    pub line: Option<usize>,
    #[serde(default)]
    pub path_hops: Vec<String>,
}

/// Structured violation emitted by `chronos.toml` evaluation or delta mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PolicyViolation {
    pub rule_id: String,
    pub sarif_rule_id: String,
    pub kind: PolicyRuleKind,
    pub severity: PolicySeverity,
    pub file: String,
    pub symbol: Option<String>,
    pub node_id: Option<NodeId>,
    pub line: Option<usize>,
    pub message: String,
    pub remediation: Option<String>,
    pub edge_path: Option<PolicyEdgePath>,
    #[serde(default)]
    pub metric: Option<String>,
    #[serde(default)]
    pub actual: Option<f64>,
    #[serde(default)]
    pub limit: Option<f64>,
}

/// Aggregate result returned by full-repo or scoped `chronos.toml` evaluation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PolicyReport {
    pub policy_loaded: bool,
    pub policy_path: Option<String>,
    pub mode: PolicyMode,
    pub violations: Vec<PolicyViolation>,
    pub error_count: usize,
    pub warning_count: usize,
    pub info_count: usize,
    pub residual_unknowns: Vec<String>,
    pub evaluated_files: usize,
}

impl PolicyReport {
    pub(crate) fn empty(loaded: &LoadedPolicy) -> Self {
        Self {
            policy_loaded: loaded.policy_loaded,
            policy_path: loaded.path_display(),
            mode: loaded.mode(),
            ..Self::default()
        }
    }

    pub(crate) fn push_violation(&mut self, violation: PolicyViolation) {
        match violation.severity {
            PolicySeverity::Error => self.error_count += 1,
            PolicySeverity::Warning => self.warning_count += 1,
            PolicySeverity::Info => self.info_count += 1,
        }
        self.violations.push(violation);
    }

    pub(crate) fn add_unknown(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        if !self.residual_unknowns.contains(&text) {
            self.residual_unknowns.push(text);
        }
    }

    /// True when any `PolicySeverity::Error` violation was reported.
    pub fn has_errors(&self) -> bool {
        self.error_count > 0
    }
}

/// Map a `PolicySeverity` under `QualityGateMode` (overridable via `force: true`).
#[inline]
pub fn map_policy_severity(severity: PolicySeverity, mode: QualityGateMode) -> FindingSeverity {
    match severity {
        PolicySeverity::Error => mode_severity(
            mode,
            FindingSeverity::Block,
            FindingSeverity::Block,
            FindingSeverity::Warn,
        ),
        PolicySeverity::Warning => mode_severity(
            mode,
            FindingSeverity::Warn,
            FindingSeverity::Block,
            FindingSeverity::Warn,
        ),
        PolicySeverity::Info => FindingSeverity::Info,
    }
}

/// Freshness state of persisted file coverage checked against live disk `xxHash64`.
pub(crate) enum CoverageFreshness {
    Fresh,
    Unhydrated,
    Stale(String),
}

/// Verify `file_coverage_record(file_rel).content_hash` is non-empty and matches live disk `xxHash64`.
pub(crate) fn check_file_coverage_freshness(
    graph: &ChronosGraph,
    file_rel: &str,
    workspace_root: Option<&Path>,
) -> CoverageFreshness {
    let Some(record) = graph.file_coverage_record(file_rel) else {
        return CoverageFreshness::Unhydrated;
    };
    if record.content_hash.trim().is_empty() {
        return CoverageFreshness::Stale(format!(
            "Stale coverage for '{file_rel}' ignored (empty content_hash); re-run chronos coverage"
        ));
    }
    let disk_path = match workspace_root {
        Some(root) => root.join(file_rel),
        None => graph.resolve_disk_path(Path::new(file_rel)),
    };
    match compute_file_xxhash64(&disk_path) {
        Ok(live_hash) if live_hash.eq_ignore_ascii_case(&record.content_hash) => {
            CoverageFreshness::Fresh
        }
        Ok(_) => CoverageFreshness::Stale(format!(
            "Stale coverage for '{file_rel}' ignored (content hash mismatch); re-run chronos coverage"
        )),
        Err(_) => CoverageFreshness::Stale(format!(
            "Stale coverage for '{file_rel}' ignored (live file unreadable for hash check); re-run chronos coverage"
        )),
    }
}

/// Count lines in source text consistently across evaluator and delta mode.
#[inline]
pub(crate) fn count_source_loc(source: &str) -> usize {
    source.lines().count()
}

/// Read line count from disk when available, falling back to `File` node `end_line`.
pub(crate) fn file_loc_from_disk_or_node(
    graph: &ChronosGraph,
    file_rel: &str,
    workspace_root: Option<&Path>,
    fallback_end_line: usize,
) -> usize {
    let disk_path = match workspace_root {
        Some(root) => root.join(file_rel),
        None => graph.resolve_disk_path(Path::new(file_rel)),
    };
    if let Ok(content) = std::fs::read_to_string(&disk_path) {
        count_source_loc(&content)
    } else {
        fallback_end_line
    }
}

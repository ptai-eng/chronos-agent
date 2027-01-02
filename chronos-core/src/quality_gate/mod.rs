//! # Post-Edit 4-Gate Quality Delta Evaluator (`ShadowGraphOverlay`)
//!
//! Evaluates staged file modifications and newly created files against a baseline
//! `ChronosGraph` without cloning the graph:
//! 1. **Syntax Gate** (`syntax.rs`) — unbypassable CST error & giant-ERROR guard.
//! 2. **Contract Gate** (`contract.rs`) — co-edit-aware signature/arity/route break delta.
//! 3. **Complexity Gate** (`complexity.rs`) — loop-depth, SCC recursion & scan delta.
//! 4. **Orphan Gate** (`orphans.rs`) — dangling calls & 5-point-filtered dead symbols.
//! 5. **Policy Gate** (`policy.rs`) — line-free `chronos.toml` governance delta.

pub mod complexity;
pub mod contract;
pub mod orphans;
pub mod overlay;
mod overlay_resolve;
pub mod policy;
pub mod syntax;

#[cfg(test)]
mod tests;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::ast::edit::TextEdit;
use crate::graph::schema::{normalize_graph_path, ChronosGraph, NodeId};

pub use overlay::{BoundaryEdge, OverlayCallEdge, ShadowGraphOverlay, StagedFileOverlay, SubgraphMetrics};

/// Enforcement policy controlling whether delta findings block or warn.
/// Note: Gate 1 (`GateKind::Syntax`) is **never** bypassable even in `Advisory`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QualityGateMode {
    #[default]
    Standard,
    Strict,
    Advisory,
}

/// Which of the 5 post-edit quality delta gates emitted a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateKind {
    Syntax,
    Contract,
    Complexity,
    Orphan,
    Policy,
}

/// Severity bucket inside `QualityGateReport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity {
    Info,
    Warn,
    Block,
}

/// Whether a staged file entry edits an existing file or introduces a new file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Edit,
    CreateFile,
}

/// Local representation of a staged file edit/creation (avoids circular deps on `ast/plan`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedFileChange {
    pub file_path: PathBuf,
    pub file_rel: String,
    pub kind: ChangeKind,
    pub before_source: Option<String>,
    pub after_source: String,
    pub edits: Vec<TextEdit>,
}

impl StagedFileChange {
    /// Construct a staged edit against an existing workspace file.
    pub fn modified(
        file_path: impl Into<PathBuf>,
        before_source: impl Into<String>,
        after_source: impl Into<String>,
        edits: Vec<TextEdit>,
    ) -> Self {
        let path = file_path.into();
        let file_rel = normalize_graph_path(&path, None);
        Self {
            file_path: path,
            file_rel,
            kind: ChangeKind::Edit,
            before_source: Some(before_source.into()),
            after_source: after_source.into(),
            edits,
        }
    }

    /// Construct a staged newly created file (`create_file` target).
    pub fn created(file_path: impl Into<PathBuf>, after_source: impl Into<String>) -> Self {
        let path = file_path.into();
        let file_rel = normalize_graph_path(&path, None);
        Self {
            file_path: path,
            file_rel,
            kind: ChangeKind::CreateFile,
            before_source: None,
            after_source: after_source.into(),
            edits: Vec::new(),
        }
    }

    /// Return the canonical workspace-relative POSIX path when `workspace_root` is known.
    pub fn normalized_rel(&self, graph: &ChronosGraph) -> String {
        if !self.file_rel.is_empty() && !PathBuf::from(&self.file_rel).is_absolute() {
            normalize_graph_path(std::path::Path::new(&self.file_rel), graph.workspace_root.as_deref())
        } else {
            graph.normalize_file_path(&self.file_path)
        }
    }
}

/// A structured diagnostic emitted by one of the 4 quality delta gates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QualityFinding {
    pub gate: GateKind,
    pub code: String,
    pub severity: FindingSeverity,
    /// `true` solely for Gate 1 syntax errors; cannot be overridden via `force: true`.
    pub unbypassable: bool,
    pub file: String,
    pub symbol: Option<String>,
    pub node_id: Option<NodeId>,
    pub line: Option<usize>,
    pub end_line: Option<usize>,
    pub message: String,
    pub remediation: Option<String>,
}

impl QualityFinding {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        gate: GateKind,
        code: impl Into<String>,
        severity: FindingSeverity,
        file: impl Into<String>,
        symbol: Option<String>,
        node_id: Option<NodeId>,
        line: Option<usize>,
        end_line: Option<usize>,
        message: impl Into<String>,
        remediation: Option<String>,
    ) -> Self {
        let unbypassable = gate == GateKind::Syntax && severity == FindingSeverity::Block;
        Self {
            gate,
            code: code.into(),
            severity,
            unbypassable,
            file: file.into(),
            symbol,
            node_id,
            line,
            end_line,
            message: message.into(),
            remediation,
        }
    }
}

/// Combined blast radius and verification surface summary across all staged changes `T`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CombinedBlastRadius {
    pub touched_symbols: Vec<NodeId>,
    pub impacted_callers: Vec<NodeId>,
    pub verification_surfaces: Vec<NodeId>,
}

/// Aggregated result of running all 4 quality delta gates over `ShadowGraphOverlay`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct QualityGateReport {
    pub mode: QualityGateMode,
    pub is_syntax_blocked: bool,
    pub blocked: Vec<QualityFinding>,
    pub warnings: Vec<QualityFinding>,
    pub infos: Vec<QualityFinding>,
    pub residual_unknowns: Vec<String>,
    pub combined_blast_radius: CombinedBlastRadius,
}

impl QualityGateReport {
    pub fn new(mode: QualityGateMode) -> Self {
        Self { mode, ..Self::default() }
    }

    /// Route a finding to `blocked`, `warnings`, or `infos`, enforcing syntax unbypassability.
    pub fn push(&mut self, mut finding: QualityFinding) {
        if finding.gate == GateKind::Syntax && finding.severity == FindingSeverity::Block {
            finding.unbypassable = true;
            self.is_syntax_blocked = true;
        }
        match finding.severity {
            FindingSeverity::Block => self.blocked.push(finding),
            FindingSeverity::Warn => self.warnings.push(finding),
            FindingSeverity::Info => self.infos.push(finding),
        }
    }

    pub fn add_unknown(&mut self, msg: impl Into<String>) {
        let text = msg.into();
        if !self.residual_unknowns.contains(&text) {
            self.residual_unknowns.push(text);
        }
    }

    pub fn is_blocked(&self) -> bool {
        !self.blocked.is_empty()
    }

    /// True when the report has no blocking findings, or only bypassable non-syntax blocks.
    pub fn can_force_override(&self) -> bool {
        !self.is_syntax_blocked && self.blocked.iter().all(|f| !f.unbypassable)
    }
}

/// Map a severity policy across `(Standard, Strict, Advisory)` cleanly.
#[inline]
pub(crate) fn mode_severity(
    mode: QualityGateMode,
    standard: FindingSeverity,
    strict: FindingSeverity,
    advisory: FindingSeverity,
) -> FindingSeverity {
    match mode {
        QualityGateMode::Standard => standard,
        QualityGateMode::Strict => strict,
        QualityGateMode::Advisory => advisory,
    }
}

/// Evaluate all 5 post-edit quality delta gates over a zero-clone `ShadowGraphOverlay`.
///
/// Discovers `<workspace_root>/chronos.toml` automatically when `graph.workspace_root` is set.
pub fn evaluate_quality_delta(
    graph: &ChronosGraph,
    changes: &[StagedFileChange],
    mode: QualityGateMode,
) -> QualityGateReport {
    evaluate_quality_delta_inner(graph, changes, mode, None)
}

/// Evaluate all 5 post-edit quality delta gates using an optional pre-loaded `chronos.toml` policy.
pub fn evaluate_quality_delta_with_policy(
    graph: &ChronosGraph,
    changes: &[StagedFileChange],
    mode: QualityGateMode,
    loaded_policy: Option<&crate::policy::LoadedPolicy>,
) -> QualityGateReport {
    evaluate_quality_delta_inner(graph, changes, mode, loaded_policy)
}

fn evaluate_quality_delta_inner(
    graph: &ChronosGraph,
    changes: &[StagedFileChange],
    mode: QualityGateMode,
    loaded_policy: Option<&crate::policy::LoadedPolicy>,
) -> QualityGateReport {
    let mut report = QualityGateReport::new(mode);
    if changes.is_empty() {
        return report;
    }

    let overlay = ShadowGraphOverlay::build(graph, changes);
    report.combined_blast_radius = overlay.combined_blast_radius.clone();
    for unknown in &overlay.subgraph_unknowns {
        report.add_unknown(unknown.clone());
    }

    // Gate 1: Syntax (HARD BLOCK — unbypassable even in Advisory or force: true)
    syntax::run_syntax_gate(&overlay, &mut report);

    // Gate 2: Co-Edit-Aware Contract Break Delta
    contract::run_contract_gate(&overlay, &mut report);

    // Gate 3: Complexity & Loop-Depth Delta
    complexity::run_complexity_gate(&overlay, &mut report);

    // Gate 4: Dangling Calls & Orphan Private Symbols
    orphans::run_orphans_gate(&overlay, &mut report);

    // Gate 5: Line-Free `chronos.toml` Architecture Policy Delta (bypassable via force: true)
    match loaded_policy {
        Some(policy) => policy::run_policy_gate_with_policy(&overlay, policy, &mut report),
        None => policy::run_policy_gate(&overlay, &mut report),
    }

    report
}

/// Return true if `file_rel` follows conventional test-file naming across the 7 supported languages.
pub(crate) fn is_test_file(file_rel: &str) -> bool {
    let norm = file_rel.replace('\\', "/").to_ascii_lowercase();
    let file_name = norm.rsplit('/').next().unwrap_or(&norm);
    norm.contains("/tests/")
        || norm.starts_with("tests/")
        || norm.contains("/__tests__/")
        || norm.contains("/test/")
        || file_name.ends_with("_test.rs")
        || file_name.ends_with("_tests.rs")
        || file_name == "tests.rs"
        || file_name.ends_with(".test.ts")
        || file_name.ends_with(".spec.ts")
        || file_name.ends_with(".test.tsx")
        || file_name.ends_with(".spec.tsx")
        || file_name.ends_with(".test.js")
        || file_name.ends_with(".spec.js")
        || file_name.ends_with(".test.jsx")
        || file_name.ends_with(".spec.jsx")
        || file_name.ends_with("_test.py")
        || file_name.starts_with("test_")
        || file_name.ends_with("_test.go")
        || file_name.ends_with("_test.cpp")
        || file_name.ends_with("_test.cc")
        || file_name.ends_with("_test.c")
        || file_name.ends_with("test.java")
        || file_name.ends_with("tests.java")
}

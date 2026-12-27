use crate::chronos_side::{ChronosCall, ChronosSideReport};
use crate::scip_oracle::{OracleCall, ScipOracleReport};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvenanceMeta {
    pub untrusted_content: bool,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReportMeta {
    pub provenance: ProvenanceMeta,
}

/// Explicit coverage contract (`rea-tool-design`): never conflate unobserved edges with zero.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalCoverage {
    pub call_edges_available: bool,
    pub completeness: String,
    pub unresolved_call_sites: usize,
    pub oracle_files: usize,
    pub chronos_files: usize,
    pub shared_files: usize,
    pub oracle_only_files: usize,
    pub chronos_only_files: usize,
    pub out_of_scope_chronos_edges: usize,
    pub verifiable_edge_ratio: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FalseCalleeStat {
    pub callee_name: String,
    pub false_edges: usize,
    pub homonym_false_edges: usize,
    pub chronos_target_files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalMetrics {
    /// Precision = matched_chronos_edges / verifiable_chronos_edges.
    pub precision: f64,
    /// Internal recall = matched_oracle_calls / total_oracle_calls.
    pub internal_recall: f64,
    pub matched_chronos_edges: usize,
    pub false_chronos_edges: usize,
    pub verifiable_chronos_edges: usize,
    /// CHRONOS edges on lines where SCIP emitted 0 internal call occurrences (excluded from precision denominator).
    pub unverifiable_chronos_edges: usize,
    pub in_scope_chronos_edges: usize,
    pub total_chronos_edges: usize,
    pub matched_oracle_calls: usize,
    pub total_oracle_calls: usize,
    pub internal_fn_defs: usize,
    /// Subset of false edges where CHRONOS picked a different definition sharing the same short name.
    pub homonym_false_edges: usize,
    pub homonym_false_edge_share: f64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct EdgeProvenanceBreakdown {
    pub ast: usize,
    pub scip: usize,
    pub lsp: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalReport {
    pub schema_version: String,
    pub workspace: String,
    pub scip_index: String,
    pub mode: String,
    pub dialect: String,
    pub edge_provenance: EdgeProvenanceBreakdown,
    pub metrics: EvalMetrics,
    pub top_20_false_edge_callees: Vec<FalseCalleeStat>,
    pub coverage: EvalCoverage,
    pub residual_unknowns: Vec<String>,
    #[serde(rename = "_meta")]
    pub meta: ReportMeta,
}

/// Compare CHRONOS call edges against SCIP ground-truth calls and compute precision/recall metrics.
pub fn evaluate(
    workspace_label: &str,
    scip_label: &str,
    oracle: &ScipOracleReport,
    chronos: &ChronosSideReport,
) -> EvalReport {
    let mut oracle_by_site: HashMap<(&str, usize), Vec<usize>> = HashMap::new();
    for (idx, call) in oracle.calls.iter().enumerate() {
        oracle_by_site
            .entry((call.file.as_str(), call.line))
            .or_default()
            .push(idx);
    }

    let shared_files = oracle
        .oracle_files
        .intersection(&chronos.chronos_files)
        .count();
    let oracle_only_files = oracle
        .oracle_files
        .difference(&chronos.chronos_files)
        .count();
    let chronos_only_files = chronos
        .chronos_files
        .difference(&oracle.oracle_files)
        .count();

    let mut matched_chronos_edges = 0usize;
    let mut false_chronos_edges = 0usize;
    let mut verifiable_chronos_edges = 0usize;
    let mut unverifiable_chronos_edges = 0usize;
    let mut out_of_scope_chronos_edges = 0usize;
    let mut homonym_false_edges = 0usize;

    let mut matched_oracle_indices: HashSet<usize> = HashSet::new();
    let mut false_by_callee: BTreeMap<String, (usize, usize, BTreeSet<String>)> = BTreeMap::new();

    for edge in &chronos.calls {
        if !oracle.oracle_files.contains(&edge.file) {
            out_of_scope_chronos_edges += 1;
            continue;
        }

        let Some(site_oracle_indices) = oracle_by_site.get(&(edge.file.as_str(), edge.line)) else {
            unverifiable_chronos_edges += 1;
            continue;
        };

        verifiable_chronos_edges += 1;

        let mut matched_any = false;
        let mut has_same_short_name = false;

        for &oracle_idx in site_oracle_indices {
            let o = &oracle.calls[oracle_idx];
            if edge_matches_oracle(edge, o) {
                matched_any = true;
                matched_oracle_indices.insert(oracle_idx);
            } else if edge.callee_short_name == o.short_name {
                has_same_short_name = true;
            }
        }

        if matched_any {
            matched_chronos_edges += 1;
        } else {
            false_chronos_edges += 1;
            if has_same_short_name {
                homonym_false_edges += 1;
            }
            let entry = false_by_callee
                .entry(edge.callee_short_name.clone())
                .or_insert_with(|| (0, 0, BTreeSet::new()));
            entry.0 += 1;
            if has_same_short_name {
                entry.1 += 1;
            }
            entry.2.insert(edge.callee_file.clone());
        }
    }

    let in_scope_chronos_edges = verifiable_chronos_edges + unverifiable_chronos_edges;
    let precision = if verifiable_chronos_edges > 0 {
        matched_chronos_edges as f64 / verifiable_chronos_edges as f64
    } else {
        0.0
    };
    let matched_oracle_calls = matched_oracle_indices.len();
    let total_oracle_calls = oracle.calls.len();
    let internal_recall = if total_oracle_calls > 0 {
        matched_oracle_calls as f64 / total_oracle_calls as f64
    } else {
        0.0
    };
    let homonym_false_edge_share = if false_chronos_edges > 0 {
        homonym_false_edges as f64 / false_chronos_edges as f64
    } else {
        0.0
    };
    let verifiable_edge_ratio = if in_scope_chronos_edges > 0 {
        verifiable_chronos_edges as f64 / in_scope_chronos_edges as f64
    } else {
        0.0
    };

    let mut top_false: Vec<FalseCalleeStat> = false_by_callee
        .into_iter()
        .map(
            |(callee_name, (false_edges, homonym_cnt, target_files))| FalseCalleeStat {
                callee_name,
                false_edges,
                homonym_false_edges: homonym_cnt,
                chronos_target_files: target_files.into_iter().collect(),
            },
        )
        .collect();
    top_false.sort_by(|a, b| {
        b.false_edges
            .cmp(&a.false_edges)
            .then_with(|| b.homonym_false_edges.cmp(&a.homonym_false_edges))
            .then_with(|| a.callee_name.cmp(&b.callee_name))
    });
    top_false.truncate(20);

    let completeness = if total_oracle_calls == 0 {
        "unknown"
    } else if unverifiable_chronos_edges == 0
        && out_of_scope_chronos_edges == 0
        && oracle_only_files == 0
        && chronos.unresolved_call_sites == 0
    {
        "complete"
    } else {
        "partial"
    }
    .to_string();

    let mut residual_unknowns = vec![
        "SCIP static oracle omits or partially maps calls expanded inside declarative/procedural macros, dynamic dispatch (dyn Trait / prototype / duck typing), closures/function pointers, and build-script generated code.".to_string(),
        "ChronosGraph::add_edge records all distinct 1-based call_site_lines per (caller, callee) pair; multiple calls to the same callee on the exact same source line are deduplicated per line.".to_string(),
    ];
    residual_unknowns.extend(oracle.residual_unknowns.iter().cloned());
    if let Some(ref ingest) = chronos.scip_ingest {
        residual_unknowns.extend(ingest.residual_unknowns.iter().cloned());
    }
    if unverifiable_chronos_edges > 0 {
        residual_unknowns.push(format!(
            "{unverifiable_chronos_edges} in-scope CHRONOS edges fell on lines with 0 SCIP internal function-call occurrences and were excluded from the precision denominator as unverifiable."
        ));
    }
    if out_of_scope_chronos_edges > 0 {
        residual_unknowns.push(format!(
            "{out_of_scope_chronos_edges} CHRONOS edges originated in {chronos_only_files} files absent from the SCIP index (e.g., non-Rust languages or uncompiled fixtures) and were excluded from in-scope scoring."
        ));
    }
    if oracle_only_files > 0 {
        residual_unknowns.push(format!(
            "{oracle_only_files} files indexed by SCIP had no corresponding nodes in the CHRONOS workspace graph."
        ));
    }
    if oracle.unreadable_source_files > 0 {
        residual_unknowns.push(format!(
            "{} SCIP documents could not be read from disk for call-syntax filtering.",
            oracle.unreadable_source_files
        ));
    }

    let mode = if chronos.scip_ingest.is_some() {
        "ast+scip"
    } else {
        "ast-only"
    }
    .to_string();

    EvalReport {
        schema_version: "2.0".to_string(),
        workspace: workspace_label.to_string(),
        scip_index: scip_label.to_string(),
        mode,
        dialect: oracle.dialect.as_str().to_string(),
        edge_provenance: EdgeProvenanceBreakdown {
            ast: chronos.ast_call_edges,
            scip: chronos.scip_call_edges,
            lsp: chronos.lsp_call_edges,
        },
        metrics: EvalMetrics {
            precision,
            internal_recall,
            matched_chronos_edges,
            false_chronos_edges,
            verifiable_chronos_edges,
            unverifiable_chronos_edges,
            in_scope_chronos_edges,
            total_chronos_edges: chronos.calls.len(),
            matched_oracle_calls,
            total_oracle_calls,
            internal_fn_defs: oracle.internal_fn_defs,
            homonym_false_edges,
            homonym_false_edge_share,
        },
        top_20_false_edge_callees: top_false,
        coverage: EvalCoverage {
            call_edges_available: !chronos.calls.is_empty(),
            completeness,
            unresolved_call_sites: chronos.unresolved_call_sites,
            oracle_files: oracle.oracle_files.len(),
            chronos_files: chronos.chronos_files.len(),
            shared_files,
            oracle_only_files,
            chronos_only_files,
            out_of_scope_chronos_edges,
            verifiable_edge_ratio,
        },
        residual_unknowns,
        meta: ReportMeta {
            provenance: ProvenanceMeta {
                untrusted_content: true,
                source: "analysis_target".to_string(),
            },
        },
    }
}

fn edge_matches_oracle(edge: &ChronosCall, oracle: &OracleCall) -> bool {
    edge.callee_file == oracle.def_file
        && edge.callee_start_line <= oracle.def_line
        && oracle.def_line <= edge.callee_end_line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_oracle_call(file: &str, line: usize, def_file: &str, def_line: usize, name: &str) -> OracleCall {
        OracleCall {
            file: file.to_string(),
            line,
            def_file: def_file.to_string(),
            def_line,
            symbol: format!("rust-analyzer cargo demo 0.1.0 {def_file}#{name}()."),
            short_name: name.to_string(),
        }
    }

    fn mk_chronos_call(
        file: &str,
        line: usize,
        callee_name: &str,
        callee_file: &str,
        start: usize,
        end: usize,
    ) -> ChronosCall {
        ChronosCall {
            file: file.to_string(),
            line,
            caller_name: "run".to_string(),
            callee_name: callee_name.to_string(),
            callee_short_name: callee_name.rsplit("::").next().unwrap_or(callee_name).to_string(),
            callee_file: callee_file.to_string(),
            callee_start_line: start,
            callee_end_line: end,
        }
    }

    #[test]
    fn mutant_killing_homonym_multi_call_and_unverifiable_precision_recall() {
        // Synthetic ground truth:
        // - src/main.rs:10 calls A::new (defined at src/a.rs:5)
        // - src/main.rs:20 has TWO calls on one line: foo (src/foo.rs:12) and bar (src/bar.rs:30)
        // - src/main.rs:30 calls baz (src/baz.rs:4) -- missed by CHRONOS
        // Total oracle calls = 4.
        let mut oracle_files = BTreeSet::new();
        oracle_files.insert("src/main.rs".to_string());
        oracle_files.insert("src/a.rs".to_string());
        oracle_files.insert("src/b.rs".to_string());
        oracle_files.insert("src/foo.rs".to_string());
        oracle_files.insert("src/bar.rs".to_string());
        oracle_files.insert("src/baz.rs".to_string());

        let oracle = ScipOracleReport {
            calls: vec![
                mk_oracle_call("src/main.rs", 10, "src/a.rs", 5, "new"),
                mk_oracle_call("src/main.rs", 20, "src/foo.rs", 12, "foo"),
                mk_oracle_call("src/main.rs", 20, "src/bar.rs", 30, "bar"),
                mk_oracle_call("src/main.rs", 30, "src/baz.rs", 4, "baz"),
            ],
            internal_fn_defs: 5,
            oracle_files: oracle_files.clone(),
            dialect: chronos_core::scip::ScipDialect::RustAnalyzer,
            rejected_paths: 0,
            skipped_import_or_non_call_refs: 0,
            skipped_external_refs: 0,
            unreadable_source_files: 0,
            residual_unknowns: Vec::new(),
        };

        // CHRONOS predictions:
        // 1) src/main.rs:10 -> B::new (src/b.rs:1..8)  => FALSE + HOMONYM (wanted A::new at src/a.rs:5)
        // 2) src/main.rs:20 -> foo    (src/foo.rs:10..15) => MATCH
        // 3) src/main.rs:20 -> bar    (src/bar.rs:30..35) => MATCH
        // 4) src/main.rs:99 -> macro_helper (src/a.rs:20..25) => UNVERIFIABLE (no oracle call on line 99)
        // 5) web/app.ts:5   -> fetchOrder (web/api.ts:1..10) => OUT OF SCOPE (file not in SCIP)
        let mut chronos_files = oracle_files;
        chronos_files.insert("web/app.ts".to_string());
        let chronos = ChronosSideReport {
            calls: vec![
                mk_chronos_call("src/main.rs", 10, "B::new", "src/b.rs", 1, 8),
                mk_chronos_call("src/main.rs", 20, "foo", "src/foo.rs", 10, 15),
                mk_chronos_call("src/main.rs", 20, "bar", "src/bar.rs", 30, 35),
                mk_chronos_call("src/main.rs", 99, "macro_helper", "src/a.rs", 20, 25),
                mk_chronos_call("web/app.ts", 5, "fetchOrder", "web/api.ts", 1, 10),
            ],
            chronos_files,
            total_nodes: 10,
            total_edges: 5,
            resolved_call_sites: 5,
            unresolved_call_sites: 2,
            ast_call_edges: 5,
            scip_call_edges: 0,
            lsp_call_edges: 0,
            scip_ingest: None,
        };

        let report = evaluate("demo", "index.scip", &oracle, &chronos);

        // Exact fractional assertions:
        // verifiable = 3 (line 10 false + line 20 foo + line 20 bar)
        // matched_chronos = 2 -> precision = 2/3
        assert_eq!(report.metrics.verifiable_chronos_edges, 3);
        assert_eq!(report.metrics.matched_chronos_edges, 2);
        assert_eq!(report.metrics.false_chronos_edges, 1);
        assert_eq!(report.metrics.unverifiable_chronos_edges, 1);
        assert_eq!(report.metrics.in_scope_chronos_edges, 4);
        assert_eq!(report.metrics.total_chronos_edges, 5);
        assert!((report.metrics.precision - (2.0 / 3.0)).abs() < 1e-12);

        // matched_oracle = 2 out of 4 -> internal_recall = 2/4 = 0.5
        assert_eq!(report.metrics.matched_oracle_calls, 2);
        assert_eq!(report.metrics.total_oracle_calls, 4);
        assert!((report.metrics.internal_recall - 0.5).abs() < 1e-12);

        // Homonym detection & top-20 breakdown
        assert_eq!(report.metrics.homonym_false_edges, 1);
        assert!((report.metrics.homonym_false_edge_share - 1.0).abs() < 1e-12);
        assert_eq!(report.top_20_false_edge_callees.len(), 1);
        assert_eq!(report.top_20_false_edge_callees[0].callee_name, "new");
        assert_eq!(report.top_20_false_edge_callees[0].false_edges, 1);
        assert_eq!(report.top_20_false_edge_callees[0].homonym_false_edges, 1);

        // rea-tool-design coverage & provenance checks
        assert_eq!(report.coverage.completeness, "partial");
        assert_eq!(report.coverage.out_of_scope_chronos_edges, 1);
        assert_eq!(report.coverage.unresolved_call_sites, 2);
        assert!(report.meta.provenance.untrusted_content);
        assert!(!report.residual_unknowns.is_empty());
    }

    #[test]
    fn empty_oracle_avoids_nan_and_reports_unknown_completeness() {
        let oracle = ScipOracleReport::default();
        let chronos = ChronosSideReport::default();
        let report = evaluate("empty", "empty.scip", &oracle, &chronos);
        assert_eq!(report.metrics.precision, 0.0);
        assert_eq!(report.metrics.internal_recall, 0.0);
        assert!(!report.metrics.precision.is_nan());
        assert!(!report.metrics.internal_recall.is_nan());
        assert_eq!(report.coverage.completeness, "unknown");
    }
}

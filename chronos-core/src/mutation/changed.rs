//! # Diff-Scoped `OnceLock` Super-Mutant Engine (`chronos mutate --changed`)
//!
//! Reuses `verify::{git_scope, selector, runner}` to mutate strictly changed non-test
//! hunks (Rust, TS/JS, Python), skip `0`-hit lines ONLY when `file_coverage.content_hash`
//! matches live disk `xxHash64`, compile Rust Super-Mutants ONCE with `CARGO_TARGET_DIR`
//! and `O(log M)` compile-error bisection, and report exact dual scores + timing ratios.

use crate::ast::atomic_writer::is_symlink_or_reparse_point;
use crate::ast::dispatcher::LanguageDispatcher;
use crate::blast_radius::coverage::CoverageReport;
use crate::graph::schema::ChronosGraph;
use crate::graph::store::compute_file_xxhash64;
use crate::indexer::DEFAULT_MAX_FILE_BYTES;
use crate::mutation::arena::MUTATION_SCORE_THRESHOLD;
use crate::mutation::operators::{
    build_super_mutant_waves, generate_mutants_for_ranges, supported_mutation_ext,
};
use crate::mutation::sandbox::{DEP_DIRS, SKIP_DIRS};
use crate::mutation::verdict::{
    ChangedMutationStatus, MutantVerdict, MutationScores, MutationTiming,
};
use crate::verify::git_scope::{collect_git_scope, ChangedFile, GitScope};
use crate::verify::runner::{plan_commands, PlannedCommand};
use crate::verify::selector::{is_test_file_path, select_tests_for_diff};
use crate::verify::{ProvenanceMeta, VerifyMeta};
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use super::changed_exec::{run_rust_group, run_script_group, TargetFile};
use std::path::Path;
use std::time::Instant;


/// Maximum source file size (bytes) eligible for diff-scoped mutation generation (`2 MiB`).
pub const MAX_MUTATION_FILE_BYTES: u64 = DEFAULT_MAX_FILE_BYTES;

/// Configuration for `run_changed_mutation`.
#[derive(Debug, Clone)]
pub struct ChangedMutationConfig {
    pub scope: GitScope,
    pub threshold: f32,
    pub dry_run: bool,
    pub fail_on_unverified: bool,
    pub max_concurrency: usize,
    pub max_tests: Option<usize>,
    pub readonly: bool,
}

impl Default for ChangedMutationConfig {
    fn default() -> Self {
        Self {
            scope: GitScope::Unstaged,
            threshold: MUTATION_SCORE_THRESHOLD,
            dry_run: false,
            fail_on_unverified: false,
            max_concurrency: 4,
            max_tests: None,
            readonly: false,
        }
    }
}

/// Per-mutant execution outcome reported by `chronos mutate --changed`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutantOutcome {
    pub id: u64,
    pub file: String,
    pub line: usize,
    pub description: String,
    pub verdict: MutantVerdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Complete epistemic JSON report emitted by `chronos mutate --changed`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedMutationReport {
    #[serde(rename = "_meta")]
    pub meta: VerifyMeta,
    pub status: ChangedMutationStatus,
    pub exit_code: i32,
    pub dry_run: bool,
    pub diff_spec: String,
    pub threshold_used: f32,
    pub changed_files: Vec<String>,
    pub candidate_mutants: usize,
    pub scores: MutationScores,
    pub executed_mutation_score: f32,
    pub effective_mutation_score: f32,
    pub timing: MutationTiming,
    pub planned_commands: Vec<PlannedCommand>,
    pub outcomes: Vec<MutantOutcome>,
    pub coverage: CoverageReport,
    pub residual_unknowns: Vec<String>,
}

impl ChangedMutationReport {
    pub fn format_human_summary(&self) -> String {
        let mut lines = vec![
            format!(
                "CHRONOS MUTATE — {} [{}]{}",
                self.status.as_str().to_uppercase(),
                self.diff_spec,
                if self.dry_run { " (dry-run)" } else { "" }
            ),
            format!(
                "Files: {} | Candidates: {} | Detected: {} (killed={}, timed_out={}) | Survived: {} | Uncovered: {} | CompileErr: {} | RunnerErr: {}",
                self.changed_files.len(),
                self.candidate_mutants,
                self.scores.detected,
                self.scores.killed,
                self.scores.timed_out,
                self.scores.survived,
                self.scores.uncovered,
                self.scores.compile_error,
                self.scores.runner_error,
            ),
            format!(
                "Scores: executed={:.1}% | effective={:.1}% (threshold={:.0}%)",
                self.executed_mutation_score * 100.0,
                self.effective_mutation_score * 100.0,
                self.threshold_used * 100.0,
            ),
            format!(
                "Timing: baseline={}ms | sandbox={}ms | compile={}ms | exec={}ms | total={}ms | overhead={:.2}x (cold_cache={})",
                self.timing.baseline_total_ms,
                self.timing.sandbox_ms,
                self.timing.compile_ms,
                self.timing.mutant_exec_ms,
                self.timing.total_ms,
                self.timing.overhead_ratio_vs_baseline,
                self.timing.cold_cache_warmup,
            ),
        ];
        if !self.residual_unknowns.is_empty() {
            lines.push("Residual unknowns:".to_string());
            for u in self.residual_unknowns.iter().take(8) {
                lines.push(format!("  - {u}"));
            }
        }
        lines.push(format!("Exit code: {}", self.exit_code));
        lines.join("\n")
    }
}

/// Run diff-scoped `OnceLock` Super-Mutant testing over changed non-test hunks.
pub async fn run_changed_mutation(
    workspace_root: &Path,
    graph: &ChronosGraph,
    config: &ChangedMutationConfig,
) -> Result<ChangedMutationReport> {
    let total_start = Instant::now();
    let mut unknowns = Vec::new();
    let (coverage, cov_unknowns, _) = CoverageReport::from_graph(graph);
    unknowns.extend(cov_unknowns);

    let diff = collect_git_scope(workspace_root, &config.scope)?;
    unknowns.extend(diff.residual_unknowns.iter().cloned());

    if diff.files.is_empty() {
        return Ok(finalize_report(
            ChangedMutationStatus::NoChanges,
            config,
            &diff.diff_spec,
            vec![],
            vec![],
            vec![],
            MutationTiming::from_parts(0, 0, 0, 0, total_start.elapsed().as_millis() as u64, false),
            coverage,
            unknowns,
        ));
    }

    let canon_ws = std::fs::canonicalize(workspace_root)
        .unwrap_or_else(|_| workspace_root.to_path_buf());
    let mut dispatcher = LanguageDispatcher::new().ok();
    let mut targets: Vec<TargetFile> = Vec::new();
    let mut changed_rel_files: Vec<String> = Vec::new();
    let mut outcomes: Vec<MutantOutcome> = Vec::new();

    for cf in &diff.files {
        let Some(rel) = cf.new_path.as_deref() else {
            continue;
        };
        let rel_posix = rel.replace('\\', "/");
        changed_rel_files.push(rel_posix.clone());
        if is_test_file_path(Path::new(&rel_posix)) {
            continue;
        }
        let Some(ext) = supported_mutation_ext(Path::new(&rel_posix)) else {
            unknowns.push(format!("Skipped unsupported mutation file '{rel_posix}'"));
            continue;
        };
        if is_generated_or_minified_path(&rel_posix) {
            unknowns.push(format!(
                "Skipped generated/bundled file '{rel_posix}' (excluded build/dep dir or minified bundle)"
            ));
            continue;
        }
        let abs = workspace_root.join(&rel_posix);
        if !abs.is_file() || is_symlink_or_reparse_point(&abs).unwrap_or(true) {
            unknowns.push(format!("Skipped missing or symlinked file '{rel_posix}'"));
            continue;
        }
        if std::fs::canonicalize(&abs).map(|c| !c.starts_with(&canon_ws)).unwrap_or(true) {
            unknowns.push(format!("Skipped out-of-workspace file '{rel_posix}'"));
            continue;
        }
        if let Some(size) = file_size_exceeds_mutation_cap(&abs) {
            unknowns.push(format!(
                "Skipped oversized file '{rel_posix}' ({size} bytes > {MAX_MUTATION_FILE_BYTES} byte cap)"
            ));
            continue;
        }
        let Ok(source) = std::fs::read_to_string(&abs) else {
            unknowns.push(format!("Skipped unreadable file '{rel_posix}'"));
            continue;
        };

        let ranges = changed_hunk_ranges(cf, &source);
        if ranges.is_empty() {
            continue;
        }

        let parsed = dispatcher
            .as_mut()
            .and_then(|d| d.parse_source(&abs, &source).ok());
        let generated = generate_mutants_for_ranges(
            &source,
            &rel_posix,
            Some(&ranges),
            parsed.as_ref(),
        );
        if generated.is_empty() {
            continue;
        }

        // Freshness-checked `0`-hit `Uncovered` skip (ONLY when `content_hash == live_xxhash64`).
        let fresh_uncovered = load_fresh_uncovered_lines(graph, &rel_posix, &abs, &mut unknowns);
        let mut viable = Vec::new();
        for m in generated {
            if fresh_uncovered.contains(&m.target_line) {
                outcomes.push(MutantOutcome {
                    id: m.id,
                    file: m.target_file,
                    line: m.target_line,
                    description: m.kind.description(),
                    verdict: MutantVerdict::Uncovered,
                    detail: Some("Skipped 0-hit line with verified matching content_hash".into()),
                });
            } else {
                viable.push(m);
            }
        }
        if !viable.is_empty() {
            targets.push(TargetFile {
                rel_posix,
                abs_path: abs,
                ext,
                original_source: source,
                mutants: viable,
            });
        }
    }

    let selection = select_tests_for_diff(graph, &diff, config.max_tests);
    let (planned_commands, _fallbacks, plan_unknowns) =
        plan_commands(workspace_root, &selection.selected_tests);
    unknowns.extend(plan_unknowns);

    // Dry-run: exit 0 with ZERO sandbox copies, ZERO builds, ZERO test runs.
    if config.dry_run {
        for tf in &targets {
            for m in &tf.mutants {
                outcomes.push(MutantOutcome {
                    id: m.id,
                    file: m.target_file.clone(),
                    line: m.target_line,
                    description: m.kind.description(),
                    verdict: MutantVerdict::Survived,
                    detail: Some("dry_run: not executed".into()),
                });
            }
        }
        return Ok(finalize_report(
            ChangedMutationStatus::DryRun,
            config,
            &diff.diff_spec,
            changed_rel_files,
            planned_commands,
            outcomes,
            MutationTiming::from_parts(0, 0, 0, 0, total_start.elapsed().as_millis() as u64, false),
            coverage,
            unknowns,
        ));
    }

    if targets.is_empty() || selection.selected_tests.is_empty() || planned_commands.is_empty() {
        unknowns.push("Unverified: no viable mutants or no covering test commands selected".into());
        return Ok(finalize_report(
            ChangedMutationStatus::Unverified,
            config,
            &diff.diff_spec,
            changed_rel_files,
            planned_commands,
            outcomes,
            MutationTiming::from_parts(0, 0, 0, 0, total_start.elapsed().as_millis() as u64, false),
            coverage,
            unknowns,
        ));
    }

    // Group targets by language family (Rust compiled once vs. JS/TS & Python interpreted).
    let mut rust_targets = Vec::new();
    let mut js_targets = Vec::new();
    let mut py_targets = Vec::new();
    for tf in targets {
        match tf.ext {
            "rs" => rust_targets.push(tf),
            "py" => py_targets.push(tf),
            _ => js_targets.push(tf),
        }
    }

    let mut baseline_total_ms = 0u64;
    let mut sandbox_ms = 0u64;
    let mut compile_ms = 0u64;
    let mut mutant_exec_ms = 0u64;
    let mut cold_cache_warmup = false;
    let mut baseline_failed = false;

    for cmd in &planned_commands {
        let group = match cmd.language.as_str() {
            "rust" => &mut rust_targets,
            "python" => &mut py_targets,
            "vitest" | "jest" => &mut js_targets,
            _ => continue,
        };
        if group.is_empty() {
            continue;
        }
        let stats = if cmd.language == "rust" {
            run_rust_group(workspace_root, cmd, group, config, &mut outcomes, &mut unknowns).await
        } else {
            run_script_group(workspace_root, cmd, group, config, &mut outcomes, &mut unknowns).await
        };
        baseline_total_ms = baseline_total_ms.saturating_add(stats.baseline_total_ms);
        sandbox_ms = sandbox_ms.saturating_add(stats.sandbox_ms);
        compile_ms = compile_ms.saturating_add(stats.compile_ms);
        mutant_exec_ms = mutant_exec_ms.saturating_add(stats.mutant_exec_ms);
        cold_cache_warmup |= stats.cold_cache_warmup;
        baseline_failed |= stats.baseline_failed;
    }

    if cold_cache_warmup {
        unknowns.push(
            "Cold .chronos/mutant-target warmup run; re-run for steady-state warm-cache overhead ratio."
                .to_string(),
        );
    }

    let scores = MutationScores::compute(outcomes.iter().map(|o| o.verdict));
    let status = if baseline_failed {
        ChangedMutationStatus::BaselineFailed
    } else if scores.runner_error > 0 {
        ChangedMutationStatus::RunnerError
    } else if scores.detected + scores.survived + scores.uncovered == 0 {
        ChangedMutationStatus::Unverified
    } else if scores.effective_mutation_score >= config.threshold {
        ChangedMutationStatus::Passed
    } else {
        ChangedMutationStatus::Failed
    };

    let timing = MutationTiming::from_parts(
        baseline_total_ms,
        sandbox_ms,
        compile_ms,
        mutant_exec_ms,
        total_start.elapsed().as_millis() as u64,
        cold_cache_warmup,
    );

    Ok(finalize_report(
        status,
        config,
        &diff.diff_spec,
        changed_rel_files,
        planned_commands,
        outcomes,
        timing,
        coverage,
        unknowns,
    ))
}

#[allow(clippy::too_many_arguments)]
fn finalize_report(
    status: ChangedMutationStatus,
    config: &ChangedMutationConfig,
    diff_spec: &str,
    changed_files: Vec<String>,
    planned_commands: Vec<PlannedCommand>,
    outcomes: Vec<MutantOutcome>,
    timing: MutationTiming,
    coverage: CoverageReport,
    residual_unknowns: Vec<String>,
) -> ChangedMutationReport {
    let mut scores = MutationScores::compute(outcomes.iter().map(|o| o.verdict));
    if matches!(
        status,
        ChangedMutationStatus::BaselineFailed | ChangedMutationStatus::RunnerError
    ) {
        scores.executed_mutation_score = 0.0;
        scores.effective_mutation_score = 0.0;
    }
    let exit_code = status.exit_code(config.fail_on_unverified);
    ChangedMutationReport {
        meta: VerifyMeta {
            provenance: ProvenanceMeta {
                untrusted_content: true,
                source: "chronos-mutate".to_string(),
            },
        },
        status,
        exit_code,
        dry_run: config.dry_run,
        diff_spec: diff_spec.to_string(),
        threshold_used: config.threshold,
        changed_files,
        candidate_mutants: outcomes.len(),
        executed_mutation_score: scores.executed_mutation_score,
        effective_mutation_score: scores.effective_mutation_score,
        scores,
        timing,
        planned_commands,
        outcomes,
        coverage,
        residual_unknowns,
    }
}

fn is_generated_or_minified_path(rel_posix: &str) -> bool {
    let p = Path::new(rel_posix);
    for comp in p.components() {
        if let std::path::Component::Normal(seg) = comp {
            let s = seg.to_string_lossy();
            if SKIP_DIRS
                .iter()
                .chain(DEP_DIRS.iter())
                .any(|d| s.eq_ignore_ascii_case(d))
            {
                return true;
            }
        }
    }
    let lower_name = p
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    [".min.js", ".min.mjs", ".min.cjs", ".bundle.js"]
        .iter()
        .any(|suffix| lower_name.ends_with(suffix))
}

fn file_size_exceeds_mutation_cap(abs: &Path) -> Option<u64> {
    let len = std::fs::symlink_metadata(abs).ok()?.len();
    (len > MAX_MUTATION_FILE_BYTES).then_some(len)
}

fn changed_hunk_ranges(cf: &ChangedFile, source: &str) -> Vec<(usize, usize)> {
    let mut lines: Vec<usize> = if !cf.added_lines.is_empty() {
        cf.added_lines.clone()
    } else if cf.is_untracked {
        (1..=source.lines().count()).collect()
    } else {
        cf.deletion_anchors.clone()
    };
    if lines.is_empty() {
        return Vec::new();
    }
    lines.sort_unstable();
    lines.dedup();
    let mut ranges = Vec::new();
    let mut start = lines[0];
    let mut end = lines[0];
    for ln in lines.into_iter().skip(1) {
        if ln <= end + 1 {
            end = ln;
        } else {
            ranges.push((start, end));
            start = ln;
            end = ln;
        }
    }
    ranges.push((start, end));
    ranges
}

fn load_fresh_uncovered_lines(
    graph: &ChronosGraph,
    rel_posix: &str,
    abs_path: &Path,
    unknowns: &mut Vec<String>,
) -> HashSet<usize> {
    let Some(rec) = graph.file_coverage_record(rel_posix) else {
        return HashSet::new();
    };
    let live_hash = compute_file_xxhash64(abs_path).unwrap_or_default();
    if rec.content_hash.is_empty() || rec.content_hash != live_hash {
        unknowns.push(format!(
            "Stale coverage for '{rel_posix}' ignored (content hash mismatch); re-run chronos coverage"
        ));
        return HashSet::new();
    }
    let covered: HashSet<usize> = rec.covered_lines.iter().copied().collect();
    rec.uncovered_lines
        .iter()
        .copied()
        .filter(|ln| !covered.contains(ln))
        .collect()
}

type PackedWave = (Vec<(usize, String)>, Vec<(usize, usize)>);

/// Pack per-file Super-Mutant waves into synchronized multi-file waves.
pub(crate) fn pack_group_waves(targets: &[TargetFile]) -> Vec<PackedWave> {
    let per_file: Vec<Vec<(String, Vec<usize>)>> = targets
        .iter()
        .map(|tf| build_super_mutant_waves(&tf.original_source, &tf.mutants, tf.ext))
        .collect();
    let max_waves = per_file.iter().map(|w| w.len()).max().unwrap_or(0);
    let mut combined = Vec::with_capacity(max_waves);
    for w in 0..max_waves {
        let mut overlays = Vec::new();
        let mut refs = Vec::new();
        for (file_idx, file_waves) in per_file.iter().enumerate() {
            if let Some((src, idxs)) = file_waves.get(w) {
                overlays.push((file_idx, src.clone()));
                for &mi in idxs {
                    refs.push((file_idx, mi));
                }
            }
        }
        if !refs.is_empty() {
            combined.push((overlays, refs));
        }
    }
    combined
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::schema::FileCoverageRecord;

    #[test]
    fn test_freshness_checked_uncovered_lines() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("src/a.rs");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "pub fn a(x: i32) -> bool { x > 0 }\n").unwrap();
        let live_hash = compute_file_xxhash64(&file).unwrap();

        let mut graph = ChronosGraph::with_workspace_root(tmp.path().to_path_buf());
        graph.set_file_coverage(FileCoverageRecord {
            file: "src/a.rs".into(),
            format: "lcov".into(),
            content_hash: live_hash,
            lines_found: 2,
            lines_hit: 1,
            branches_found: 0,
            branches_hit: 0,
            covered_lines: vec![1],
            uncovered_lines: vec![2],
            hydrated_at: "2027-01-01T00:00:00Z".into(),
        });

        let mut unknowns = Vec::new();
        let fresh = load_fresh_uncovered_lines(&graph, "src/a.rs", &file, &mut unknowns);
        assert!(fresh.contains(&2));
        assert!(unknowns.is_empty());

        // Modify file -> stale hash MUST be ignored and emit residual_unknown.
        std::fs::write(&file, "pub fn a(x: i32) -> bool { x >= 0 }\n").unwrap();
        let stale = load_fresh_uncovered_lines(&graph, "src/a.rs", &file, &mut unknowns);
        assert!(stale.is_empty());
        assert!(unknowns.iter().any(|u| u.contains("content hash mismatch")));
    }

    #[test]
    fn test_build_cargo_no_run_and_filter_args() {
        use crate::mutation::changed_exec::{build_cargo_no_run_args, extract_cargo_filter_args};
        let args = vec![
            "test".into(),
            "-p".into(),
            "demo".into(),
            "--lib".into(),
            "--".into(),
            "test_a".into(),
        ];
        assert_eq!(
            build_cargo_no_run_args(&args),
            vec!["test", "-p", "demo", "--lib", "--no-run", "--message-format=json"]
        );
        assert_eq!(extract_cargo_filter_args(&args), vec!["test_a"]);
    }

    #[test]
    fn test_finalize_report_zeroes_scores_on_error_statuses() {
        let cfg = ChangedMutationConfig::default();
        let outcomes = vec![
            MutantOutcome {
                id: 1,
                file: "src/a.rs".into(),
                line: 1,
                description: "killed".into(),
                verdict: MutantVerdict::Killed,
                detail: None,
            },
            MutantOutcome {
                id: 2,
                file: "src/b.py".into(),
                line: 1,
                description: "spawn err".into(),
                verdict: MutantVerdict::RunnerError,
                detail: Some("spawn failed".into()),
            },
        ];
        for status in [
            ChangedMutationStatus::BaselineFailed,
            ChangedMutationStatus::RunnerError,
        ] {
            let report = finalize_report(
                status,
                &cfg,
                "HEAD",
                vec!["src/a.rs".into(), "src/b.py".into()],
                vec![],
                outcomes.clone(),
                MutationTiming::default(),
                CoverageReport::default(),
                vec![],
            );
            assert_eq!(report.executed_mutation_score, 0.0);
            assert_eq!(report.effective_mutation_score, 0.0);
            assert_eq!(report.scores.executed_mutation_score, 0.0);
            assert_eq!(report.scores.effective_mutation_score, 0.0);
            assert_eq!(report.scores.killed, 1);
            assert_eq!(report.scores.runner_error, 1);
            assert_eq!(report.exit_code, 1);
        }
    }

    #[test]
    fn test_skips_generated_bundles_and_oversized_files_with_residual_unknowns() {
        assert!(is_generated_or_minified_path("action/dist/index.js"));
        assert!(is_generated_or_minified_path("packages/web/BUILD/out.js"));
        assert!(is_generated_or_minified_path("node_modules/pkg/index.js"));
        assert!(is_generated_or_minified_path("src/vendor.min.js"));
        assert!(is_generated_or_minified_path("src/app.bundle.js"));
        assert!(!is_generated_or_minified_path("action/src/index.js"));
        assert!(!is_generated_or_minified_path("src/distribute.rs"));

        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(ws)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        git(&["config", "user.name", "Test"]);
        git(&["config", "user.email", "test@example.com"]);

        std::fs::create_dir_all(ws.join("action/dist")).unwrap();
        std::fs::create_dir_all(ws.join("src")).unwrap();
        std::fs::write(ws.join("action/dist/index.js"), "export const x = 1;\n").unwrap();
        let big_bytes = MAX_MUTATION_FILE_BYTES as usize + 64;
        std::fs::write(ws.join("src/big.js"), format!("const s = '{}';\n", "a".repeat(big_bytes))).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "init"]);

        std::fs::write(ws.join("action/dist/index.js"), "export const x = 2;\n").unwrap();
        std::fs::write(ws.join("src/big.js"), format!("const s = '{}';\n", "b".repeat(big_bytes))).unwrap();
        git(&["add", "."]);
        git(&["commit", "-qm", "update bundle and big file"]);

        let graph = ChronosGraph::with_workspace_root(ws.to_path_buf());
        let cfg = ChangedMutationConfig {
            scope: GitScope::Range {
                base: "HEAD~1".into(),
                head: "HEAD".into(),
                two_dot: false,
            },
            dry_run: true,
            ..ChangedMutationConfig::default()
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let report = rt.block_on(run_changed_mutation(ws, &graph, &cfg)).unwrap();
        assert_eq!(report.exit_code, 0);
        assert!(report.outcomes.is_empty());
        assert!(
            report
                .residual_unknowns
                .iter()
                .any(|u| u.contains("action/dist/index.js") && u.contains("generated/bundled")),
            "expected residual_unknown for action/dist/index.js, got {:?}",
            report.residual_unknowns
        );
        assert!(
            report
                .residual_unknowns
                .iter()
                .any(|u| u.contains("src/big.js") && u.contains("oversized")),
            "expected residual_unknown for src/big.js, got {:?}",
            report.residual_unknowns
        );
    }
}

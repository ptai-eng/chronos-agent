//! # Mutation Arena — Deep Orchestrator
//!
//! Pillar 2 Quality Gatekeeper:
//! - Default dev gate: 80% (`MUTATION_SCORE_THRESHOLD`)
//! - Strict release gate (`--strict`): 90% (`MUTATION_SCORE_THRESHOLD_STRICT`)
//! - Supports multi-wave `OnceLock` Super-Mutant execution with hardened `MutantSandbox`
//!   and `MutantVerdict::RunnerError` semantics (never counts spawn failures as `Killed`).

use crate::graph::schema::{ChronosGraph, NodeId};
use crate::mutation::operators::{build_super_mutant_waves, generate_mutants, Mutant, MutantKind};
use crate::mutation::sandbox::MutantSandbox;
use crate::mutation::selector::{select_covering_tests, SelectionStrategy};
use crate::mutation::verdict::MutantVerdict;
use crate::mutation::watchdog::{run_mutant_test, run_super_mutant_id, TestExecutor, WatchdogConfig};
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::Semaphore;
use tracing::{info, warn};

/// Default mutation score threshold — development mode (80%).
pub const MUTATION_SCORE_THRESHOLD: f32 = 0.80;

/// Strict mode threshold — use for release gates (`--strict` flag, 90%).
pub const MUTATION_SCORE_THRESHOLD_STRICT: f32 = 0.90;

fn default_threshold() -> f32 {
    MUTATION_SCORE_THRESHOLD
}

/// Summary report from a single-file mutation testing session.
#[derive(Debug, Serialize, Deserialize)]
pub struct MutationReport {
    pub target_file: String,
    pub total_mutants: usize,
    pub killed_mutants: usize,
    pub survived_mutants: usize,
    pub timed_out_mutants: usize,
    #[serde(default)]
    pub compile_errors: usize,
    #[serde(default)]
    pub runner_errors: usize,
    pub mutation_score: f32,
    #[serde(default = "default_threshold")]
    pub threshold_used: f32,
    pub passed_quality_gate: bool,
    pub surviving_mutant_details: Vec<SurvivingMutantInfo>,
    pub ai_feedback: Option<String>,
    pub ran_at: DateTime<Utc>,
}

/// Details about a surviving mutant for AI feedback.
#[derive(Debug, Serialize, Deserialize)]
pub struct SurvivingMutantInfo {
    pub file: String,
    pub line: usize,
    pub mutation_description: String,
    pub suggested_test_assertion: String,
}

impl MutationReport {
    /// Format for MCP tool response / AI agent context injection.
    pub fn format_for_agent(&self) -> String {
        let status = if self.passed_quality_gate { "✅ PASSED" } else { "❌ FAILED" };
        let threshold_pct = self.threshold_used * 100.0;
        let mut lines = vec![
            format!("🧬 MUTATION TESTING REPORT — {}", self.target_file),
            format!("Quality Gate: {} (threshold: {:.0}%)", status, threshold_pct),
            format!(
                "Score: {:.1}% ({}/{} mutants killed; timed_out={}, compile_errors={}, runner_errors={})",
                self.mutation_score * 100.0,
                self.killed_mutants,
                self.total_mutants,
                self.timed_out_mutants,
                self.compile_errors,
                self.runner_errors,
            ),
        ];

        if !self.passed_quality_gate && !self.surviving_mutant_details.is_empty() {
            lines.push("\n⚠️ SURVIVING MUTANTS (tests that failed to catch these bugs):".to_string());
            for (i, s) in self.surviving_mutant_details.iter().enumerate() {
                lines.push(format!("  {}. Line {}: {}", i + 1, s.line, s.mutation_description));
                lines.push(format!("     💡 Suggested fix: {}", s.suggested_test_assertion));
            }
            lines.push("\n🎯 Action required: Add assertions to kill the above mutants, then re-run.".to_string());
        }

        lines.join("\n")
    }

    /// Generate the AI feedback prompt for rewriting tests.
    pub fn generate_ai_feedback_prompt(&self) -> Option<String> {
        if self.passed_quality_gate {
            return None;
        }

        let surviving_descriptions: Vec<String> = self
            .surviving_mutant_details
            .iter()
            .map(|s| {
                format!(
                    "- Line {}: {} → Your test did NOT detect this bug. Suggested assertion: {}",
                    s.line, s.mutation_description, s.suggested_test_assertion
                )
            })
            .collect();

        Some(format!(
            "Your test suite achieved only {:.1}% mutation score (threshold: {:.0}%).\n\
            The following mutations went UNDETECTED (bugs your tests missed):\n\
            {}\n\n\
            Please add specific assertions to your test cases to detect these bugs.\n\
            Focus on edge cases, boundary conditions, and error handling paths.",
            self.mutation_score * 100.0,
            self.threshold_used * 100.0,
            surviving_descriptions.join("\n")
        ))
    }
}

/// Deep Mutation Arena orchestrator with `strict` threshold enforcement, multi-wave
/// `OnceLock` Super-Mutant dispatch, and an injectable `TestExecutor` seam.
pub struct MutationArena<'g> {
    graph: &'g ChronosGraph,
    watchdog_config: WatchdogConfig,
    threshold: f32,
    use_super_mutant: bool,
    selected_tests_override: Option<Vec<String>>,
    custom_executor: Option<Arc<dyn TestExecutor>>,
}

impl<'g> MutationArena<'g> {
    pub fn new(graph: &'g ChronosGraph) -> Self {
        Self {
            graph,
            watchdog_config: WatchdogConfig::default(),
            threshold: MUTATION_SCORE_THRESHOLD,
            use_super_mutant: true,
            selected_tests_override: None,
            custom_executor: None,
        }
    }

    pub fn with_config(mut self, config: WatchdogConfig) -> Self {
        self.watchdog_config = config;
        self
    }

    /// Configure strict release threshold (90% when `strict == true`, 80% otherwise).
    pub fn with_strict(mut self, strict: bool) -> Self {
        self.threshold = if strict {
            MUTATION_SCORE_THRESHOLD_STRICT
        } else {
            MUTATION_SCORE_THRESHOLD
        };
        self
    }

    /// Override the numeric mutation threshold directly.
    pub fn with_threshold(mut self, threshold: f32) -> Self {
        self.threshold = threshold.clamp(0.0, 1.0);
        self
    }

    /// Override test files selected externally (e.g., via `verify::selector`).
    pub fn with_selected_tests(mut self, test_files: Vec<String>) -> Self {
        self.selected_tests_override = Some(test_files);
        self
    }

    /// Inject a custom `TestExecutor` adapter (e.g. an in-memory double for unit tests).
    pub fn with_executor(mut self, executor: Arc<dyn TestExecutor>) -> Self {
        self.custom_executor = Some(executor);
        self
    }

    /// Enable or disable single-compile `CHRONOS_MUTANT_ID` Super-Mutant dispatch.
    pub fn with_super_mutant(mut self, enabled: bool) -> Self {
        self.use_super_mutant = enabled;
        self
    }

    /// Run the full mutation testing cycle for a source file.
    pub async fn run(
        &self,
        source_file: &Path,
        target_node_id: Option<&NodeId>,
        working_dir: &Path,
    ) -> Result<MutationReport> {
        let source = std::fs::read_to_string(source_file)
            .map_err(|e| anyhow::anyhow!("Cannot read source file: {}", e))?;

        let file_str = source_file.to_string_lossy().to_string();
        let mut mutants = generate_mutants(&source, &file_str);
        info!("Generated {} mutants for {}", mutants.len(), file_str);

        if mutants.is_empty() {
            return Ok(MutationReport {
                target_file: file_str,
                total_mutants: 0,
                killed_mutants: 0,
                survived_mutants: 0,
                timed_out_mutants: 0,
                compile_errors: 0,
                runner_errors: 0,
                mutation_score: 1.0,
                threshold_used: self.threshold,
                passed_quality_gate: true,
                surviving_mutant_details: vec![],
                ai_feedback: None,
                ran_at: Utc::now(),
            });
        }

        let (test_files, strategy) = if let Some(ref overridden) = self.selected_tests_override {
            (overridden.clone(), SelectionStrategy::GraphTraced)
        } else if let Some(node_id) = target_node_id {
            let selection = select_covering_tests(self.graph, node_id, 10);
            let files: Vec<String> = selection
                .selected_tests
                .into_iter()
                .map(|t| t.test_file)
                .collect();
            (files, selection.selection_strategy)
        } else {
            (vec![], SelectionStrategy::RunAll)
        };

        let test_file_refs: Vec<&str> = test_files.iter().map(|s| s.as_str()).collect();
        info!(
            "Test selection strategy: {:?}, {} test files, gate={:.0}%",
            strategy,
            test_file_refs.len(),
            self.threshold * 100.0
        );

        if let Some(ref executor) = self.custom_executor {
            for mutant in &mut mutants {
                let res = executor
                    .execute_mutant(
                        mutant.id,
                        Some(&mutant.mutated_source),
                        source_file,
                        &test_file_refs,
                        &self.watchdog_config,
                        working_dir,
                    )
                    .await?;
                apply_result_to_mutant(mutant, res.verdict, res.exit_code, &res.output);
            }
        } else if self.watchdog_config.test_runner.trim().is_empty() {
            for m in &mut mutants {
                m.set_verdict(
                    MutantVerdict::RunnerError,
                    Some("No test runner configured".to_string()),
                );
            }
        } else if self.use_super_mutant && mutants.len() > 1 {
            self.run_super_waves(&source, &mut mutants, source_file, &test_file_refs, working_dir)
                .await?;
        } else {
            self.run_individual_parallel(&mut mutants, source_file, &test_file_refs, working_dir)
                .await?;
        }

        let total = mutants.len();
        let killed = mutants.iter().filter(|m| m.verdict.is_detected()).count();
        let timed_out = mutants.iter().filter(|m| m.verdict == MutantVerdict::TimedOut).count();
        let survived = mutants.iter().filter(|m| m.verdict == MutantVerdict::Survived).count();
        let compile_errors = mutants.iter().filter(|m| m.verdict == MutantVerdict::CompileError).count();
        let runner_errors = mutants.iter().filter(|m| m.verdict == MutantVerdict::RunnerError).count();
        let denom = killed + survived;
        let score = if denom > 0 {
            killed as f32 / denom as f32
        } else if runner_errors > 0 {
            0.0
        } else {
            1.0
        };
        let passed = runner_errors == 0 && score >= self.threshold;

        let surviving_details: Vec<SurvivingMutantInfo> = mutants
            .iter()
            .filter(|m| m.verdict == MutantVerdict::Survived)
            .map(|m| SurvivingMutantInfo {
                file: m.target_file.clone(),
                line: m.target_line,
                mutation_description: m.kind.description(),
                suggested_test_assertion: suggest_assertion_for_mutant(&m.kind),
            })
            .collect();

        let ai_feedback = if runner_errors > 0 {
            Some(format!("Runner errors occurred ({runner_errors}/{total}); never counted as killed."))
        } else if !passed {
            Some(format!(
                "Mutation score {:.1}% below threshold {:.0}%",
                score * 100.0,
                self.threshold * 100.0
            ))
        } else {
            None
        };

        Ok(MutationReport {
            target_file: file_str,
            total_mutants: total,
            killed_mutants: killed,
            survived_mutants: survived,
            timed_out_mutants: timed_out,
            compile_errors,
            runner_errors,
            mutation_score: score,
            threshold_used: self.threshold,
            passed_quality_gate: passed,
            surviving_mutant_details: surviving_details,
            ai_feedback,
            ran_at: Utc::now(),
        })
    }

    async fn run_super_waves(
        &self,
        original_source: &str,
        mutants: &mut [Mutant],
        source_file: &Path,
        test_files: &[&str],
        working_dir: &Path,
    ) -> Result<()> {
        let ext = source_file.extension().and_then(|e| e.to_str()).unwrap_or("ts");
        let waves = build_super_mutant_waves(original_source, mutants, ext);
        if waves.is_empty() {
            return self
                .run_individual_parallel(mutants, source_file, test_files, working_dir)
                .await;
        }
        let sem = Arc::new(Semaphore::new(self.watchdog_config.max_concurrency.max(1)));
        let cfg = Arc::new(self.watchdog_config.clone());

        for (super_source, indices) in waves {
            let sandbox = match MutantSandbox::create(&super_source, source_file, working_dir, test_files) {
                Ok(sb) => Arc::new(sb),
                Err(e) => {
                    for idx in indices {
                        mutants[idx].set_verdict(
                            MutantVerdict::RunnerError,
                            Some(format!("Sandbox error: {e}")),
                        );
                    }
                    continue;
                }
            };
            let handles: Vec<_> = indices
                .iter()
                .map(|&idx| {
                    let id = mutants[idx].id;
                    let sem = sem.clone();
                    let cfg = cfg.clone();
                    let sb = sandbox.clone();
                    tokio::spawn(async move {
                        let _permit = sem.acquire().await.expect("semaphore closed");
                        let refs: Vec<&str> = sb.test_files.iter().map(|s| s.as_str()).collect();
                        let res = run_super_mutant_id(id, &refs, &cfg, &sb.working_dir).await;
                        (idx, res)
                    })
                })
                .collect();

            for (idx, handle) in indices.into_iter().zip(handles) {
                match handle.await {
                    Ok((_, Ok(res))) => {
                        apply_result_to_mutant(&mut mutants[idx], res.verdict, res.exit_code, &res.output);
                    }
                    Ok((_, Err(e))) => {
                        warn!("Super-mutant runner error: {e}");
                        mutants[idx].set_verdict(MutantVerdict::RunnerError, Some(e.to_string()));
                    }
                    Err(e) => {
                        warn!("Super-mutant join error: {e}");
                        mutants[idx].set_verdict(MutantVerdict::RunnerError, Some(e.to_string()));
                    }
                }
            }
        }
        Ok(())
    }

    async fn run_individual_parallel(
        &self,
        mutants: &mut [Mutant],
        source_file: &Path,
        test_files: &[&str],
        working_dir: &Path,
    ) -> Result<()> {
        let sem = Arc::new(Semaphore::new(self.watchdog_config.max_concurrency.max(1)));
        let cfg = Arc::new(self.watchdog_config.clone());
        let owned_tests: Vec<String> = test_files.iter().map(|s| s.to_string()).collect();

        let handles: Vec<_> = mutants
            .iter()
            .map(|m| {
                let src = m.mutated_source.clone();
                let sem = sem.clone();
                let cfg = cfg.clone();
                let sf = source_file.to_path_buf();
                let wd = working_dir.to_path_buf();
                let tests = owned_tests.clone();
                tokio::spawn(async move {
                    let _permit = sem.acquire().await.expect("semaphore closed");
                    let trefs: Vec<&str> = tests.iter().map(|s| s.as_str()).collect();
                    let sb = MutantSandbox::create(&src, &sf, &wd, &trefs)?;
                    let sb_tests: Vec<&str> = sb.test_files.iter().map(|s| s.as_str()).collect();
                    run_mutant_test(&src, &sb.source_file, &sb_tests, &cfg, &sb.working_dir).await
                })
            })
            .collect();

        for (mutant, handle) in mutants.iter_mut().zip(handles) {
            match handle.await {
                Ok(Ok(res)) => apply_result_to_mutant(mutant, res.verdict, res.exit_code, &res.output),
                Ok(Err(e)) => mutant.set_verdict(MutantVerdict::RunnerError, Some(e.to_string())),
                Err(e) => mutant.set_verdict(MutantVerdict::RunnerError, Some(e.to_string())),
            }
        }
        Ok(())
    }
}

fn apply_result_to_mutant(
    mutant: &mut Mutant,
    verdict: MutantVerdict,
    exit_code: Option<i32>,
    output: &str,
) {
    match verdict {
        MutantVerdict::Killed => mutant.kill(format!("exit_code={}", exit_code.unwrap_or(-1))),
        MutantVerdict::TimedOut => mutant.timeout(),
        MutantVerdict::Survived => mutant.set_verdict(MutantVerdict::Survived, None),
        MutantVerdict::Uncovered => mutant.set_verdict(MutantVerdict::Uncovered, None),
        MutantVerdict::CompileError => {
            mutant.set_verdict(MutantVerdict::CompileError, Some(output.to_string()))
        }
        MutantVerdict::RunnerError => {
            mutant.set_verdict(MutantVerdict::RunnerError, Some(output.to_string()))
        }
    }
}

fn suggest_assertion_for_mutant(kind: &MutantKind) -> String {
    match kind {
        MutantKind::ConditionFlip { original, .. } => format!(
            "Add a boundary test verifying both sides of `{original}`"
        ),
        MutantKind::LogicalFlip { original, mutated } => format!(
            "Add a test distinguishing `{original}` from `{mutated}`"
        ),
        MutantKind::BoundaryShift { original, mutated } => format!(
            "Add off-by-one tests distinguishing `{original}` and `{mutated}`"
        ),
        MutantKind::ReturnNull { function_name } => format!(
            "Assert `{function_name}(...)` returns a non-null/Some value"
        ),
        MutantKind::ReturnFalsy { function_name } => format!(
            "Assert the exact boolean return value of `{function_name}(...)`"
        ),
        MutantKind::ErrorSwallow { original_throw } => format!(
            "Add an error test verifying `{original_throw}` propagates"
        ),
        MutantKind::HttpStatusSwap { original_status, mutated_status } => format!(
            "Assert response status is {original_status} (not {mutated_status})"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutation::watchdog::MutantTestResult;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FixedRatioExecutor {
        counter: AtomicUsize,
        survive_first_n: usize,
    }

    #[async_trait::async_trait]
    impl TestExecutor for FixedRatioExecutor {
        async fn execute_mutant(
            &self,
            mutant_id: u64,
            _mutant_source: Option<&str>,
            _original_file: &Path,
            _test_files: &[&str],
            _config: &WatchdogConfig,
            _working_dir: &Path,
        ) -> Result<MutantTestResult> {
            let idx = self.counter.fetch_add(1, Ordering::SeqCst);
            let survive = idx < self.survive_first_n;
            Ok(MutantTestResult {
                mutant_id,
                verdict: if survive {
                    MutantVerdict::Survived
                } else {
                    MutantVerdict::Killed
                },
                killed: !survive,
                timed_out: false,
                exit_code: Some(if survive { 0 } else { 1 }),
                duration_ms: 1,
                output_truncated: false,
                output: String::new(),
            })
        }
    }

    #[tokio::test]
    async fn test_strict_90_percent_gate_rejects_scores_between_80_and_90() {
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("math.ts");
        let src = r#"
export function a(x: number) { if (x > 0) return x + 1; return 0; }
export function b(x: number) { if (x > 0) return x + 1; return 0; }
export function c(x: number) { if (x > 0) return x + 1; return 0; }
export function d(x: number) { if (x > 0) return x + 1; return 0; }
export function e(x: number) { if (x > 0) return x + 1; return 0; }
export function f(x: number) { if (x > 0) return x + 1; return 0; }
"#;
        std::fs::write(&src_path, src).unwrap();

        let total = generate_mutants(src, &src_path.to_string_lossy()).len();
        assert!(total >= 7, "expected >= 7 mutants, got {total}");
        let survive_n = (1..total)
            .find(|&s| {
                let score = (total - s) as f32 / total as f32;
                (0.80..0.90).contains(&score)
            })
            .expect("should find surviving count producing 80%-90% score");

        let graph = ChronosGraph::new();
        let dev_report = MutationArena::new(&graph)
            .with_strict(false)
            .with_executor(Arc::new(FixedRatioExecutor {
                counter: AtomicUsize::new(0),
                survive_first_n: survive_n,
            }))
            .run(&src_path, None, dir.path())
            .await
            .unwrap();
        assert!(dev_report.passed_quality_gate);

        let strict_report = MutationArena::new(&graph)
            .with_strict(true)
            .with_executor(Arc::new(FixedRatioExecutor {
                counter: AtomicUsize::new(0),
                survive_first_n: survive_n,
            }))
            .run(&src_path, None, dir.path())
            .await
            .unwrap();
        assert!(!strict_report.passed_quality_gate);
        assert!(strict_report.format_for_agent().contains("threshold: 90%"));
    }

    #[test]
    fn test_mutation_report_format_and_passing() {
        let report = MutationReport {
            target_file: "src/user.ts".to_string(),
            total_mutants: 10,
            killed_mutants: 7,
            survived_mutants: 3,
            timed_out_mutants: 0,
            compile_errors: 0,
            runner_errors: 0,
            mutation_score: 0.70,
            threshold_used: MUTATION_SCORE_THRESHOLD,
            passed_quality_gate: false,
            surviving_mutant_details: vec![SurvivingMutantInfo {
                file: "src/user.ts".to_string(),
                line: 15,
                mutation_description: "Condition operator flipped: >= → <".to_string(),
                suggested_test_assertion: "Add boundary test".to_string(),
            }],
            ai_feedback: Some("Score too low".to_string()),
            ran_at: Utc::now(),
        };
        assert!(report.format_for_agent().contains("FAILED"));
        assert!(report.generate_ai_feedback_prompt().unwrap().contains("80%"));

        let passing = MutationReport {
            passed_quality_gate: true,
            killed_mutants: 10,
            survived_mutants: 0,
            mutation_score: 1.0,
            surviving_mutant_details: vec![],
            ai_feedback: None,
            ..report
        };
        assert!(passing.generate_ai_feedback_prompt().is_none());
        assert!(passing.format_for_agent().contains("PASSED"));
    }
}

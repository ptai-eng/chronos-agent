//! # Mutation Verdict, Scoring & Timing Model
//!
//! Epistemic classification for every mutant in `chronos mutate --changed` and
//! `MutationArena`:
//! - `Killed` and `TimedOut` both count as **detected** (matching Stryker and `Mutant::timeout`).
//! - `Uncovered` (skipped `0`-hit line ONLY when `file_coverage.content_hash` matches live disk
//!   `xxHash64`) is excluded from `executed_mutation_score` and included in
//!   `effective_mutation_score`.
//! - `CompileError` is excluded from both score denominators.
//! - `RunnerError` (spawn/missing-binary/sandbox failure) is NEVER counted as `Killed`.

use serde::{Deserialize, Serialize};

/// Outcome verdict for a single mutant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum MutantVerdict {
    Killed,
    TimedOut,
    #[default]
    Survived,
    Uncovered,
    CompileError,
    RunnerError,
}

impl MutantVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Killed => "killed",
            Self::TimedOut => "timed_out",
            Self::Survived => "survived",
            Self::Uncovered => "uncovered",
            Self::CompileError => "compile_error",
            Self::RunnerError => "runner_error",
        }
    }

    /// True if the test suite caught the mutant (`Killed` or `TimedOut`).
    pub fn is_detected(self) -> bool {
        matches!(self, Self::Killed | Self::TimedOut)
    }

    /// True if the mutant was executed against tests and yielded a clean kill/timeout/survive verdict.
    pub fn is_executed(self) -> bool {
        matches!(self, Self::Killed | Self::TimedOut | Self::Survived)
    }
}

/// Aggregated mutation counts and dual scores (`executed` vs. `effective`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MutationScores {
    pub total: usize,
    pub detected: usize,
    pub killed: usize,
    pub timed_out: usize,
    pub survived: usize,
    pub uncovered: usize,
    pub compile_error: usize,
    pub runner_error: usize,
    /// `detected / (detected + survived)` (`0.0` when denominator is `0` and `runner_error > 0`, else `1.0`).
    pub executed_mutation_score: f32,
    /// `detected / (detected + survived + uncovered)` — primary gate vs `--threshold`
    /// (`0.0` when denominator is `0` and `runner_error > 0`, else `1.0`).
    pub effective_mutation_score: f32,
}

impl MutationScores {
    pub fn compute(verdicts: impl IntoIterator<Item = MutantVerdict>) -> Self {
        let mut total = 0usize;
        let mut killed = 0usize;
        let mut timed_out = 0usize;
        let mut survived = 0usize;
        let mut uncovered = 0usize;
        let mut compile_error = 0usize;
        let mut runner_error = 0usize;

        for v in verdicts {
            total += 1;
            match v {
                MutantVerdict::Killed => killed += 1,
                MutantVerdict::TimedOut => timed_out += 1,
                MutantVerdict::Survived => survived += 1,
                MutantVerdict::Uncovered => uncovered += 1,
                MutantVerdict::CompileError => compile_error += 1,
                MutantVerdict::RunnerError => runner_error += 1,
            }
        }

        let detected = killed + timed_out;
        let exec_denom = detected + survived;
        let eff_denom = exec_denom + uncovered;

        let executed_mutation_score = if exec_denom == 0 {
            if runner_error > 0 { 0.0 } else { 1.0 }
        } else {
            detected as f32 / exec_denom as f32
        };
        let effective_mutation_score = if eff_denom == 0 {
            if runner_error > 0 { 0.0 } else { 1.0 }
        } else {
            detected as f32 / eff_denom as f32
        };

        Self {
            total,
            detected,
            killed,
            timed_out,
            survived,
            uncovered,
            compile_error,
            runner_error,
            executed_mutation_score,
            effective_mutation_score,
        }
    }
}

/// Top-level status of `chronos mutate --changed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangedMutationStatus {
    NoChanges,
    DryRun,
    Passed,
    Failed,
    BaselineFailed,
    RunnerError,
    Unverified,
}

impl ChangedMutationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NoChanges => "no_changes",
            Self::DryRun => "dry_run",
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::BaselineFailed => "baseline_failed",
            Self::RunnerError => "runner_error",
            Self::Unverified => "unverified",
        }
    }

    /// Exit code contract:
    /// - `0`: `no_changes`, `dry_run`, `passed`, or advisory `unverified`
    /// - `1`: `failed`, `baseline_failed`, or `runner_error`
    /// - `2`: `unverified` when `--fail-on-unverified` is set
    pub fn exit_code(self, fail_on_unverified: bool) -> i32 {
        match self {
            Self::NoChanges | Self::DryRun | Self::Passed => 0,
            Self::Unverified => {
                if fail_on_unverified {
                    2
                } else {
                    0
                }
            }
            Self::Failed | Self::BaselineFailed | Self::RunnerError => 1,
        }
    }
}

/// Exact wall-clock timing breakdown and warm-cache overhead ratio for `chronos mutate --changed`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MutationTiming {
    pub baseline_total_ms: u64,
    pub sandbox_ms: u64,
    pub compile_ms: u64,
    pub mutant_exec_ms: u64,
    pub total_ms: u64,
    /// `(sandbox_ms + compile_ms + mutant_exec_ms) / baseline_total_ms` (`0.0` if baseline is `0`).
    pub overhead_ratio_vs_baseline: f64,
    /// True when `<workspace_root>/.chronos/mutant-target` started empty before this run.
    pub cold_cache_warmup: bool,
}

impl MutationTiming {
    pub fn from_parts(
        baseline_total_ms: u64,
        sandbox_ms: u64,
        compile_ms: u64,
        mutant_exec_ms: u64,
        total_ms: u64,
        cold_cache_warmup: bool,
    ) -> Self {
        let mutant_phase_ms = sandbox_ms
            .saturating_add(compile_ms)
            .saturating_add(mutant_exec_ms);
        let overhead_ratio_vs_baseline = if baseline_total_ms == 0 {
            0.0
        } else {
            mutant_phase_ms as f64 / baseline_total_ms as f64
        };
        Self {
            baseline_total_ms,
            sandbox_ms,
            compile_ms,
            mutant_exec_ms,
            total_ms,
            overhead_ratio_vs_baseline,
            cold_cache_warmup,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_scores_and_denominators() {
        let scores = MutationScores::compute([
            MutantVerdict::Killed,
            MutantVerdict::TimedOut,
            MutantVerdict::Survived,
            MutantVerdict::Uncovered,
            MutantVerdict::CompileError,
            MutantVerdict::RunnerError,
        ]);
        assert_eq!(scores.total, 6);
        assert_eq!(scores.detected, 2);
        assert_eq!(scores.killed, 1);
        assert_eq!(scores.timed_out, 1);
        assert_eq!(scores.survived, 1);
        assert_eq!(scores.uncovered, 1);
        assert_eq!(scores.compile_error, 1);
        assert_eq!(scores.runner_error, 1);
        // executed = 2 / (2 + 1)
        assert!((scores.executed_mutation_score - (2.0 / 3.0)).abs() < 1e-6);
        // effective = 2 / (2 + 1 + 1)
        assert!((scores.effective_mutation_score - 0.5).abs() < 1e-6);
    }

    #[test]
    fn test_scores_zero_executed_denominator_defaults_to_one() {
        let scores = MutationScores::compute([
            MutantVerdict::CompileError,
            MutantVerdict::Uncovered,
        ]);
        assert_eq!(scores.executed_mutation_score, 1.0);
        assert_eq!(scores.effective_mutation_score, 0.0);

        let empty = MutationScores::compute([]);
        assert_eq!(empty.executed_mutation_score, 1.0);
        assert_eq!(empty.effective_mutation_score, 1.0);
    }

    #[test]
    fn test_scores_zero_denom_with_runner_error_is_zero() {
        let only_errors =
            MutationScores::compute([MutantVerdict::RunnerError, MutantVerdict::RunnerError]);
        assert_eq!(only_errors.runner_error, 2);
        assert_eq!(only_errors.executed_mutation_score, 0.0);
        assert_eq!(only_errors.effective_mutation_score, 0.0);

        let mixed_no_exec =
            MutationScores::compute([MutantVerdict::Uncovered, MutantVerdict::RunnerError]);
        assert_eq!(mixed_no_exec.runner_error, 1);
        assert_eq!(mixed_no_exec.executed_mutation_score, 0.0);
        assert_eq!(mixed_no_exec.effective_mutation_score, 0.0);
    }

    #[test]
    fn test_runner_error_is_never_detected() {
        assert!(!MutantVerdict::RunnerError.is_detected());
        assert!(!MutantVerdict::CompileError.is_detected());
        assert!(!MutantVerdict::Uncovered.is_detected());
        assert!(!MutantVerdict::Survived.is_detected());
        assert!(MutantVerdict::Killed.is_detected());
        assert!(MutantVerdict::TimedOut.is_detected());
    }

    #[test]
    fn test_exit_code_matrix() {
        assert_eq!(ChangedMutationStatus::NoChanges.exit_code(false), 0);
        assert_eq!(ChangedMutationStatus::NoChanges.exit_code(true), 0);
        assert_eq!(ChangedMutationStatus::DryRun.exit_code(true), 0);
        assert_eq!(ChangedMutationStatus::Passed.exit_code(true), 0);
        assert_eq!(ChangedMutationStatus::Unverified.exit_code(false), 0);
        assert_eq!(ChangedMutationStatus::Unverified.exit_code(true), 2);
        assert_eq!(ChangedMutationStatus::Failed.exit_code(false), 1);
        assert_eq!(ChangedMutationStatus::BaselineFailed.exit_code(false), 1);
        assert_eq!(ChangedMutationStatus::RunnerError.exit_code(false), 1);
    }

    #[test]
    fn test_timing_overhead_formula() {
        let t = MutationTiming::from_parts(1000, 150, 500, 850, 2500, false);
        assert!((t.overhead_ratio_vs_baseline - 1.5).abs() < 1e-9);
        assert!(!t.cold_cache_warmup);

        let zero = MutationTiming::from_parts(0, 10, 20, 30, 60, true);
        assert_eq!(zero.overhead_ratio_vs_baseline, 0.0);
        assert!(zero.cold_cache_warmup);
    }
}

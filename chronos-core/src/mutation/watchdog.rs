//! # Hardened Mutation Watchdog — Timeout Isolation & Epistemic Verdicts
//!
//! Enforces:
//! - `kill_on_drop(true)` and explicit `child.kill().await` on timeout
//! - UTF-8-safe `64 KiB` streaming output cap (reusing `verify::runner`)
//! - Adaptive timeout `max(4 * baseline_ms, 5000)`
//! - Spawn/runner errors produce `MutantVerdict::RunnerError` (`killed = false`), NEVER `Killed`
//! - Zero hardcoded `npx --yes jest` default runner

use crate::mutation::verdict::MutantVerdict;
use crate::verify::runner::{utf8_safe_truncate_bytes, MAX_OUTPUT_BYTES};
use anyhow::Result;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::time::timeout;
use tracing::warn;

/// Default minimum timeout floor (`5000 ms`).
pub const MIN_MUTANT_TIMEOUT_MS: u64 = 5_000;

/// Compute adaptive mutant timeout: `max(4 * baseline_ms, 5000)`.
pub fn adaptive_timeout_ms(baseline_ms: u64) -> u64 {
    baseline_ms.saturating_mul(4).max(MIN_MUTANT_TIMEOUT_MS)
}

/// Result of running a test command against a single mutant or unmodified baseline.
#[derive(Debug, Clone)]
pub struct MutantTestResult {
    pub mutant_id: u64,
    pub verdict: MutantVerdict,
    pub killed: bool,
    pub timed_out: bool,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub output_truncated: bool,
    pub output: String,
}

/// Ports & Adapters seam for executing a mutant under test (`ProcessTestExecutor` in prod,
/// `MockTestExecutor` in fast unit tests).
#[async_trait::async_trait]
pub trait TestExecutor: Send + Sync {
    async fn execute_mutant(
        &self,
        mutant_id: u64,
        mutant_source: Option<&str>,
        original_file: &Path,
        test_files: &[&str],
        config: &WatchdogConfig,
        working_dir: &Path,
    ) -> Result<MutantTestResult>;
}

/// Default production OS process executor backed by `tokio::process::Command` + RAII restore.
pub struct ProcessTestExecutor;

#[async_trait::async_trait]
impl TestExecutor for ProcessTestExecutor {
    async fn execute_mutant(
        &self,
        mutant_id: u64,
        mutant_source: Option<&str>,
        original_file: &Path,
        test_files: &[&str],
        config: &WatchdogConfig,
        working_dir: &Path,
    ) -> Result<MutantTestResult> {
        match mutant_source {
            Some(src) if mutant_id == 0 => {
                run_mutant_test(src, original_file, test_files, config, working_dir).await
            }
            _ => run_super_mutant_id(mutant_id, test_files, config, working_dir).await,
        }
    }
}

/// Configuration for the mutation watchdog.
#[derive(Debug, Clone)]
pub struct WatchdogConfig {
    /// Maximum time allowed per mutant test run (milliseconds).
    pub timeout_ms: u64,
    /// Maximum number of concurrent mutant test runners.
    pub max_concurrency: usize,
    /// Explicit test runner executable (never defaults to `npx --yes jest`).
    pub test_runner: String,
    /// Explicit argv arguments passed to `test_runner`.
    pub test_args: Vec<String>,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            timeout_ms: MIN_MUTANT_TIMEOUT_MS,
            max_concurrency: 4,
            test_runner: String::new(),
            test_args: Vec::new(),
        }
    }
}

/// Run a single mutant test with timeout protection and RAII file restoration.
pub async fn run_mutant_test(
    mutant_source: &str,
    original_file: &Path,
    test_files: &[&str],
    config: &WatchdogConfig,
    working_dir: &Path,
) -> Result<MutantTestResult> {
    let backup = std::fs::read_to_string(original_file)?;

    struct FileRestoreGuard<'a> {
        file_path: &'a Path,
        content: String,
    }
    impl<'a> Drop for FileRestoreGuard<'a> {
        fn drop(&mut self) {
            let _ = std::fs::write(self.file_path, &self.content);
        }
    }

    let _guard = FileRestoreGuard {
        file_path: original_file,
        content: backup,
    };

    std::fs::write(original_file, mutant_source)?;
    let env: Vec<(String, String)> = Vec::new();
    Ok(execute_argv(
        &config.test_runner,
        &config.test_args,
        test_files,
        working_dir,
        &env,
        config.timeout_ms,
        0,
    )
    .await)
}

/// Run a test command in an already-prepared Super-Mutant workspace setting `CHRONOS_MUTANT_ID`.
pub async fn run_super_mutant_id(
    mutant_id: u64,
    test_files: &[&str],
    config: &WatchdogConfig,
    working_dir: &Path,
) -> Result<MutantTestResult> {
    let env = vec![("CHRONOS_MUTANT_ID".to_string(), mutant_id.to_string())];
    Ok(execute_argv(
        &config.test_runner,
        &config.test_args,
        test_files,
        working_dir,
        &env,
        config.timeout_ms,
        mutant_id,
    )
    .await)
}

/// Execute an argv-only command with `kill_on_drop(true)`, timeout, and `64 KiB` output cap.
///
/// Spawn/wait failures ALWAYS return `MutantVerdict::RunnerError` (`killed = false`).
pub async fn execute_argv(
    runner: &str,
    args: &[String],
    extra_args: &[&str],
    working_dir: &Path,
    extra_env: &[(String, String)],
    timeout_ms: u64,
    mutant_id: u64,
) -> MutantTestResult {
    let start = Instant::now();
    if runner.trim().is_empty() {
        return MutantTestResult {
            mutant_id,
            verdict: MutantVerdict::RunnerError,
            killed: false,
            timed_out: false,
            exit_code: None,
            duration_ms: 0,
            output_truncated: false,
            output: "RunnerError: no test runner configured".to_string(),
        };
    }

    let mut cmd = Command::new(runner);
    cmd.args(args)
        .args(extra_args)
        .current_dir(working_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            warn!("Mutant runner spawn error for '{}': {}", runner, e);
            return MutantTestResult {
                mutant_id,
                verdict: MutantVerdict::RunnerError,
                killed: false,
                timed_out: false,
                exit_code: None,
                duration_ms: start.elapsed().as_millis() as u64,
                output_truncated: false,
                output: format!("RunnerError: failed to spawn '{runner}': {e}"),
            };
        }
    };

    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let half_cap = MAX_OUTPUT_BYTES / 2;

    let run_fut = async {
        let out_f = async {
            match out_pipe {
                Some(p) => drain_capped(p, half_cap).await,
                None => (String::new(), false),
            }
        };
        let err_f = async {
            match err_pipe {
                Some(p) => drain_capped(p, half_cap).await,
                None => (String::new(), false),
            }
        };
        tokio::join!(out_f, err_f, child.wait())
    };

    let eff_timeout = timeout_ms.max(1);
    match timeout(Duration::from_millis(eff_timeout), run_fut).await {
        Ok(((stdout, ot), (stderr, et), Ok(status))) => {
            let exit_code = status.code().unwrap_or(-1);
            let killed = exit_code != 0;
            let combined = combine_capped(&stdout, &stderr, MAX_OUTPUT_BYTES);
            MutantTestResult {
                mutant_id,
                verdict: if killed {
                    MutantVerdict::Killed
                } else {
                    MutantVerdict::Survived
                },
                killed,
                timed_out: false,
                exit_code: Some(exit_code),
                duration_ms: start.elapsed().as_millis() as u64,
                output_truncated: ot || et,
                output: combined,
            }
        }
        Ok((_, _, Err(e))) => {
            warn!("Mutant runner wait error for '{}': {}", runner, e);
            MutantTestResult {
                mutant_id,
                verdict: MutantVerdict::RunnerError,
                killed: false,
                timed_out: false,
                exit_code: None,
                duration_ms: start.elapsed().as_millis() as u64,
                output_truncated: false,
                output: format!("RunnerError: wait failed: {e}"),
            }
        }
        Err(_) => {
            let _ = child.kill().await;
            warn!("Mutant test timed out after {}ms", eff_timeout);
            MutantTestResult {
                mutant_id,
                verdict: MutantVerdict::TimedOut,
                killed: true,
                timed_out: true,
                exit_code: None,
                duration_ms: start.elapsed().as_millis() as u64,
                output_truncated: false,
                output: format!("TIMEOUT after {eff_timeout}ms"),
            }
        }
    }
}

async fn drain_capped<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> (String, bool) {
    let mut kept = Vec::new();
    let mut buf = [0u8; 4096];
    let mut truncated = false;
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 {
            break;
        }
        if kept.len() < cap {
            let take = n.min(cap - kept.len());
            kept.extend_from_slice(&buf[..take]);
            truncated |= take < n;
        } else {
            truncated = true;
        }
    }
    let (text, cut) = utf8_safe_truncate_bytes(&kept, cap);
    (text, truncated || cut)
}

fn combine_capped(stdout: &str, stderr: &str, max_bytes: usize) -> String {
    if stderr.is_empty() {
        return stdout.to_string();
    }
    if stdout.is_empty() {
        return stderr.to_string();
    }
    let mut combined = String::with_capacity((stdout.len() + stderr.len() + 1).min(max_bytes));
    combined.push_str(stdout);
    combined.push('\n');
    combined.push_str(stderr);
    let (safe, _) = utf8_safe_truncate_bytes(combined.as_bytes(), max_bytes);
    safe
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_watchdog_config_has_no_hardcoded_npx_jest() {
        let config = WatchdogConfig::default();
        assert_eq!(config.timeout_ms, MIN_MUTANT_TIMEOUT_MS);
        assert_eq!(config.max_concurrency, 4);
        assert!(config.test_runner.is_empty());
        assert!(config.test_args.is_empty());
    }

    #[test]
    fn test_adaptive_timeout_formula() {
        assert_eq!(adaptive_timeout_ms(0), 5_000);
        assert_eq!(adaptive_timeout_ms(500), 5_000);
        assert_eq!(adaptive_timeout_ms(2_000), 8_000);
        assert_eq!(adaptive_timeout_ms(u64::MAX), u64::MAX);
    }

    #[tokio::test]
    async fn test_spawn_error_is_runner_error_never_killed() {
        let tmp = tempfile::tempdir().unwrap();
        let res = execute_argv(
            "chronos_nonexistent_binary_zz9911",
            &[],
            &[],
            tmp.path(),
            &[],
            2_000,
            7,
        )
        .await;
        assert_eq!(res.verdict, MutantVerdict::RunnerError);
        assert!(!res.killed, "spawn failure must NEVER be marked killed!");
        assert!(!res.timed_out);
        assert!(res.exit_code.is_none());
    }

    #[tokio::test]
    async fn test_empty_runner_is_runner_error_never_killed() {
        let tmp = tempfile::tempdir().unwrap();
        let res = execute_argv("", &[], &[], tmp.path(), &[], 2_000, 3).await;
        assert_eq!(res.verdict, MutantVerdict::RunnerError);
        assert!(!res.killed);
    }
}

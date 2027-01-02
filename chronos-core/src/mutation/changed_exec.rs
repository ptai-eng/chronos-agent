//! Execution helpers for `chronos mutate --changed` (split from `changed.rs` per ADR-005).

use super::changed::{pack_group_waves, ChangedMutationConfig, MutantOutcome};
use crate::mutation::operators::{build_super_mutant_waves, Mutant};
use crate::mutation::sandbox::{resolve_shared_cargo_target_dir, MutantSandbox};
use crate::mutation::verdict::MutantVerdict;
use crate::mutation::watchdog::{adaptive_timeout_ms, execute_argv, MutantTestResult};
use crate::verify::runner::{parse_test_counts, PlannedCommand};
use anyhow::Result;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Semaphore;

const MAX_BISECT_PROBES: usize = 6;

pub(crate) struct TargetFile {
    pub(crate) rel_posix: String,
    pub(crate) abs_path: PathBuf,
    pub(crate) ext: &'static str,
    pub(crate) original_source: String,
    pub(crate) mutants: Vec<Mutant>,
}


#[derive(Default)]
pub(crate) struct GroupTiming {
    pub(crate) baseline_total_ms: u64,
    pub(crate) sandbox_ms: u64,
    pub(crate) compile_ms: u64,
    pub(crate) mutant_exec_ms: u64,
    pub(crate) cold_cache_warmup: bool,
    pub(crate) baseline_failed: bool,
}

pub(crate) async fn run_rust_group(
    workspace_root: &Path,
    cmd: &PlannedCommand,
    targets: &mut [TargetFile],
    config: &ChangedMutationConfig,
    outcomes: &mut Vec<MutantOutcome>,
    unknowns: &mut Vec<String>,
) -> GroupTiming {
    let mut timing = GroupTiming::default();
    let (shared_target, cold) = resolve_shared_cargo_target_dir(workspace_root, config.readonly);
    timing.cold_cache_warmup = cold;

    let mut base_env = Vec::new();
    if let Some(ref td) = shared_target {
        base_env.push(("CARGO_TARGET_DIR".to_string(), td.to_string_lossy().to_string()));
    }

    // 1. Run unmodified baseline in workspace_root under shared CARGO_TARGET_DIR.
    let base_res = execute_argv(
        &cmd.program,
        &cmd.args,
        &[],
        Path::new(&cmd.cwd),
        &base_env,
        180_000,
        0,
    )
    .await;
    timing.baseline_total_ms = base_res.duration_ms;
    let base_counts = parse_test_counts("rust", &base_res.output, "");
    if base_res.verdict != MutantVerdict::Survived || base_counts.executed == 0 {
        timing.baseline_failed = true;
        unknowns.push(format!(
            "Rust baseline failed or ran 0 tests (exit={:?}, executed={})",
            base_res.exit_code, base_counts.executed
        ));
        push_all_verdict(targets, outcomes, MutantVerdict::RunnerError, Some("baseline_failed"));
        return timing;
    }

    // 2. Build Super-Mutant sandbox waves once.
    let waves = pack_group_waves(targets);
    let crate_rel = Path::new(&cmd.cwd)
        .strip_prefix(workspace_root)
        .unwrap_or_else(|_| Path::new(""));
    let filter_args = extract_cargo_filter_args(&cmd.args);

    for (overlays_idx, wave_refs) in waves {
        let sb_start = Instant::now();
        let overlays: Vec<(PathBuf, String)> = overlays_idx
            .iter()
            .map(|(fi, s)| (targets[*fi].abs_path.clone(), s.clone()))
            .collect();
        let sandbox = match MutantSandbox::create_multi(&overlays, workspace_root, &[]) {
            Ok(sb) => Arc::new(sb),
            Err(e) => {
                unknowns.push(format!("Rust sandbox error: {e}"));
                push_refs_verdict(targets, &wave_refs, outcomes, MutantVerdict::RunnerError, Some(&e.to_string()));
                continue;
            }
        };
        timing.sandbox_ms = timing.sandbox_ms.saturating_add(sb_start.elapsed().as_millis() as u64);

        let sb_crate_dir = sandbox.working_dir.join(crate_rel);
        let mut compile_env = base_env.clone();
        if shared_target.is_none() {
            compile_env.push((
                "CARGO_TARGET_DIR".to_string(),
                sandbox.working_dir.join("target").to_string_lossy().to_string(),
            ));
        }

        let no_run_args = build_cargo_no_run_args(&cmd.args);
        let (compile_res, active_refs) = compile_or_bisect_rust(
            &sandbox,
            &sb_crate_dir,
            &no_run_args,
            &compile_env,
            targets,
            wave_refs,
            outcomes,
            &mut timing.compile_ms,
        )
        .await;

        let Some(binaries) = compile_res else {
            unknowns.push("Rust Super-Mutant compile failed for all mutants in wave".into());
            continue;
        };

        // 3. Baseline check on compiled binary (`CHRONOS_MUTANT_ID=0`) + adaptive timeout.
        let mut bin_base_ms = 0u64;
        for bin in &binaries {
            let b_env = vec![("CHRONOS_MUTANT_ID".to_string(), "0".to_string())];
            let res = execute_argv(
                &bin.to_string_lossy(),
                &filter_args,
                &[],
                &sb_crate_dir,
                &b_env,
                60_000,
                0,
            )
            .await;
            bin_base_ms = bin_base_ms.saturating_add(res.duration_ms);
            if res.verdict != MutantVerdict::Survived {
                timing.baseline_failed = true;
                unknowns.push("Rust Super-Mutant baseline (CHRONOS_MUTANT_ID=0) failed".into());
                push_refs_verdict(targets, &active_refs, outcomes, MutantVerdict::RunnerError, Some("super_baseline_failed"));
                return timing;
            }
        }

        let timeout_ms = adaptive_timeout_ms(bin_base_ms);
        let exec_start = Instant::now();
        let sem = Arc::new(Semaphore::new(config.max_concurrency.max(1)));
        let bins = Arc::new(binaries);
        let filters = Arc::new(filter_args.clone());
        let handles: Vec<_> = active_refs
            .iter()
            .map(|&(fi, mi)| {
                let id = targets[fi].mutants[mi].id;
                let sem = sem.clone();
                let bins = bins.clone();
                let filters = filters.clone();
                let cwd = sb_crate_dir.clone();
                tokio::spawn(async move {
                    let _permit = sem.acquire().await.expect("semaphore closed");
                    let env = vec![("CHRONOS_MUTANT_ID".to_string(), id.to_string())];
                    let mut final_res = MutantTestResult {
                        mutant_id: id,
                        verdict: MutantVerdict::Survived,
                        killed: false,
                        timed_out: false,
                        exit_code: Some(0),
                        duration_ms: 0,
                        output_truncated: false,
                        output: String::new(),
                    };
                    for bin in bins.iter() {
                        let r = execute_argv(&bin.to_string_lossy(), &filters, &[], &cwd, &env, timeout_ms, id).await;
                        final_res = r;
                        if final_res.verdict != MutantVerdict::Survived {
                            break;
                        }
                    }
                    (fi, mi, final_res)
                })
            })
            .collect();

        for h in handles {
            if let Ok((fi, mi, res)) = h.await {
                let m = &targets[fi].mutants[mi];
                outcomes.push(MutantOutcome {
                    id: m.id,
                    file: m.target_file.clone(),
                    line: m.target_line,
                    description: m.kind.description(),
                    verdict: res.verdict,
                    detail: (res.verdict == MutantVerdict::RunnerError).then_some(res.output),
                });
            }
        }
        timing.mutant_exec_ms = timing.mutant_exec_ms.saturating_add(exec_start.elapsed().as_millis() as u64);
    }

    timing
}

#[allow(clippy::too_many_arguments)]
async fn compile_or_bisect_rust(
    sandbox: &MutantSandbox,
    sb_crate_dir: &Path,
    no_run_args: &[String],
    compile_env: &[(String, String)],
    targets: &[TargetFile],
    wave_refs: Vec<(usize, usize)>,
    outcomes: &mut Vec<MutantOutcome>,
    compile_ms: &mut u64,
) -> (Option<Vec<PathBuf>>, Vec<(usize, usize)>) {
    let first = run_cargo_no_run(sb_crate_dir, no_run_args, compile_env).await;
    *compile_ms = compile_ms.saturating_add(first.0);
    if let Some(bins) = first.1 {
        return (Some(bins), wave_refs);
    }

    // Binary-search (`O(log M)`, max `MAX_BISECT_PROBES` probes) to isolate `CompileError` mutants.
    let mut viable: Vec<(usize, usize)> = Vec::new();
    let mut queue: Vec<Vec<(usize, usize)>> = vec![wave_refs];
    let mut probes = 0usize;

    while let Some(chunk) = queue.pop() {
        if chunk.is_empty() {
            continue;
        }
        if probes >= MAX_BISECT_PROBES || chunk.len() == 1 {
            if chunk.len() == 1 && probes < MAX_BISECT_PROBES {
                probes += 1;
                if write_subset_to_sandbox(sandbox, targets, &chunk).is_ok() {
                    let (dt, bins) = run_cargo_no_run(sb_crate_dir, no_run_args, compile_env).await;
                    *compile_ms = compile_ms.saturating_add(dt);
                    if bins.is_some() {
                        viable.extend(chunk);
                        continue;
                    }
                }
            }
            push_refs_verdict(targets, &chunk, outcomes, MutantVerdict::CompileError, Some("isolated_compile_error"));
            continue;
        }
        let mid = chunk.len() / 2;
        let (left, right) = chunk.split_at(mid);
        probes += 1;
        if write_subset_to_sandbox(sandbox, targets, left).is_ok() {
            let (dt, bins) = run_cargo_no_run(sb_crate_dir, no_run_args, compile_env).await;
            *compile_ms = compile_ms.saturating_add(dt);
            if bins.is_some() {
                viable.extend_from_slice(left);
            } else {
                queue.push(left.to_vec());
            }
        }
        queue.push(right.to_vec());
    }

    if viable.is_empty() {
        return (None, Vec::new());
    }
    if write_subset_to_sandbox(sandbox, targets, &viable).is_err() {
        push_refs_verdict(targets, &viable, outcomes, MutantVerdict::RunnerError, Some("overlay_write_failed"));
        return (None, Vec::new());
    }
    let (dt, bins) = run_cargo_no_run(sb_crate_dir, no_run_args, compile_env).await;
    *compile_ms = compile_ms.saturating_add(dt);
    if let Some(b) = bins {
        (Some(b), viable)
    } else {
        push_refs_verdict(targets, &viable, outcomes, MutantVerdict::CompileError, Some("combined_wave_compile_error"));
        (None, Vec::new())
    }
}

fn write_subset_to_sandbox(
    sandbox: &MutantSandbox,
    targets: &[TargetFile],
    subset: &[(usize, usize)],
) -> Result<()> {
    let mut by_file: HashMap<usize, Vec<Mutant>> = HashMap::new();
    for &(fi, mi) in subset {
        by_file.entry(fi).or_default().push(targets[fi].mutants[mi].clone());
    }
    for (fi, tf) in targets.iter().enumerate() {
        let src = if let Some(ms) = by_file.get(&fi) {
            build_super_mutant_waves(&tf.original_source, ms, tf.ext)
                .into_iter()
                .next()
                .map(|(s, _)| s)
                .unwrap_or_else(|| tf.original_source.clone())
        } else {
            tf.original_source.clone()
        };
        sandbox.write_overlay(Path::new(&tf.rel_posix), &src)?;
    }
    Ok(())
}

async fn run_cargo_no_run(
    cwd: &Path,
    no_run_args: &[String],
    env: &[(String, String)],
) -> (u64, Option<Vec<PathBuf>>) {
    let start = Instant::now();
    let mut c = tokio::process::Command::new("cargo");
    c.args(no_run_args)
        .current_dir(cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    for (k, v) in env {
        c.env(k, v);
    }
    let Ok(output) = c.output().await else {
        return (start.elapsed().as_millis() as u64, None);
    };
    let ms = start.elapsed().as_millis() as u64;
    if !output.status.success() {
        return (ms, None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut bins = Vec::new();
    for line in stdout.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("reason").and_then(|r| r.as_str()) == Some("compiler-artifact")
            && v.get("profile")
                .and_then(|p| p.get("test"))
                .and_then(|b| b.as_bool())
                == Some(true)
        {
            if let Some(exe) = v.get("executable").and_then(|e| e.as_str()) {
                let p = PathBuf::from(exe);
                if p.is_file() && !bins.contains(&p) {
                    bins.push(p);
                }
            }
        }
    }
    if bins.is_empty() { (ms, None) } else { (ms, Some(bins)) }
}

type ScriptWaveBatchItem = (Arc<MutantSandbox>, Arc<Vec<String>>, Vec<(usize, usize)>);

pub(crate) async fn run_script_group(
    workspace_root: &Path,
    cmd: &PlannedCommand,
    targets: &mut [TargetFile],
    config: &ChangedMutationConfig,
    outcomes: &mut Vec<MutantOutcome>,
    unknowns: &mut Vec<String>,
) -> GroupTiming {
    let mut timing = GroupTiming::default();
    let (program, args) = resolve_script_program(workspace_root, cmd);
    let base_env = vec![("CHRONOS_MUTANT_ID".to_string(), "0".to_string())];

    // 1. Run unmodified baseline in workspace_root.
    let base_res = execute_argv(&program, &args, &[], Path::new(&cmd.cwd), &base_env, 120_000, 0).await;
    timing.baseline_total_ms = base_res.duration_ms;
    let base_counts = parse_test_counts(&cmd.language, &base_res.output, "");
    if base_res.verdict != MutantVerdict::Survived || base_counts.executed == 0 {
        timing.baseline_failed = true;
        unknowns.push(format!(
            "{} baseline failed or ran 0 tests (exit={:?}, executed={})",
            cmd.language, base_res.exit_code, base_counts.executed
        ));
        push_all_verdict(targets, outcomes, MutantVerdict::RunnerError, Some("baseline_failed"));
        return timing;
    }

    let timeout_ms = adaptive_timeout_ms(timing.baseline_total_ms);
    let waves = pack_group_waves(targets);
    let max_conc = config.max_concurrency.max(1);
    let sem = Arc::new(Semaphore::new(max_conc));
    let mut wave_iter = waves.into_iter().peekable();

    while wave_iter.peek().is_some() {
        // Batch up to `max_conc` waves so overlapping single-mutant waves run concurrently
        // while keeping live sandbox tempdirs bounded by `max_concurrency`.
        let sb_start = Instant::now();
        let mut batch: Vec<ScriptWaveBatchItem> = Vec::new();
        for _ in 0..max_conc {
            let Some((overlays_idx, wave_refs)) = wave_iter.next() else {
                break;
            };
            let overlays: Vec<(PathBuf, String)> = overlays_idx
                .iter()
                .map(|(fi, s)| (targets[*fi].abs_path.clone(), s.clone()))
                .collect();
            let sandbox = match MutantSandbox::create_multi(&overlays, workspace_root, &[]) {
                Ok(sb) => Arc::new(sb),
                Err(e) => {
                    unknowns.push(format!("{} sandbox error: {e}", cmd.language));
                    push_refs_verdict(targets, &wave_refs, outcomes, MutantVerdict::RunnerError, Some(&e.to_string()));
                    continue;
                }
            };
            let sb_args = Arc::new(build_sandbox_script_args(
                &cmd.language,
                &args,
                workspace_root,
                &sandbox.working_dir,
            ));
            batch.push((sandbox, sb_args, wave_refs));
        }
        timing.sandbox_ms = timing.sandbox_ms.saturating_add(sb_start.elapsed().as_millis() as u64);
        if batch.is_empty() {
            continue;
        }

        let exec_start = Instant::now();
        let mut handles = Vec::new();
        for (sandbox, sb_args, wave_refs) in &batch {
            for &(fi, mi) in wave_refs {
                let id = targets[fi].mutants[mi].id;
                let sem = sem.clone();
                let prog = program.clone();
                let sb_args = sb_args.clone();
                let cwd = sandbox.working_dir.clone();
                let is_python = cmd.language == "python";
                handles.push(tokio::spawn(async move {
                    let _permit = sem.acquire().await.expect("semaphore closed");
                    let mut env = vec![("CHRONOS_MUTANT_ID".to_string(), id.to_string())];
                    if is_python {
                        env.push(("PYTHONDONTWRITEBYTECODE".to_string(), "1".to_string()));
                    }
                    let res = execute_argv(&prog, &sb_args, &[], &cwd, &env, timeout_ms, id).await;
                    (fi, mi, res)
                }));
            }
        }
        for h in handles {
            if let Ok((fi, mi, res)) = h.await {
                let m = &targets[fi].mutants[mi];
                outcomes.push(MutantOutcome {
                    id: m.id,
                    file: m.target_file.clone(),
                    line: m.target_line,
                    description: m.kind.description(),
                    verdict: res.verdict,
                    detail: (res.verdict == MutantVerdict::RunnerError).then_some(res.output),
                });
            }
        }
        drop(batch);
        timing.mutant_exec_ms = timing.mutant_exec_ms.saturating_add(exec_start.elapsed().as_millis() as u64);
    }

    timing
}

fn build_sandbox_script_args(language: &str, args: &[String], ws: &Path, sb: &Path) -> Vec<String> {
    let mut sb_args = remap_args_for_sandbox(args, ws, sb);
    if language == "python" {
        let pos = sb_args
            .iter()
            .position(|a| a == "--")
            .unwrap_or(sb_args.len());
        sb_args.insert(pos, "no:cacheprovider".to_string());
        sb_args.insert(pos, "-p".to_string());
    }
    sb_args
}

fn resolve_script_program(workspace_root: &Path, cmd: &PlannedCommand) -> (String, Vec<String>) {
    if cmd.language == "python" {
        let canon_ws = std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
        for rel in [".venv/Scripts/pytest.exe", ".venv/bin/pytest", "venv/Scripts/pytest.exe", "venv/bin/pytest"] {
            let p = workspace_root.join(rel);
            if p.is_file() && std::fs::canonicalize(&p).is_ok_and(|c| c.starts_with(&canon_ws)) {
                let tail: Vec<String> = cmd.args.iter().skip_while(|a| *a != "--").cloned().collect();
                return (p.to_string_lossy().to_string(), tail);
            }
        }
    }
    (cmd.program.clone(), cmd.args.clone())
}

fn remap_args_for_sandbox(args: &[String], ws: &Path, sb: &Path) -> Vec<String> {
    let canon_ws = std::fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
    args.iter()
        .map(|a| {
            let p = Path::new(a);
            if p.is_absolute() {
                if let Ok(rel) = p.strip_prefix(ws) {
                    let cand = sb.join(rel);
                    if cand.exists() {
                        return cand.to_string_lossy().to_string();
                    }
                }
                if let Ok(cp) = std::fs::canonicalize(p) {
                    if let Ok(rel) = cp.strip_prefix(&canon_ws) {
                        let cand = sb.join(rel);
                        if cand.exists() {
                            return cand.to_string_lossy().to_string();
                        }
                    }
                }
            }
            a.clone()
        })
        .collect()
}

pub(crate) fn build_cargo_no_run_args(args: &[String]) -> Vec<String> {
    let head = args.split(|a| a == "--").next().unwrap_or(args);
    let mut out = head.to_vec();
    out.push("--no-run".to_string());
    out.push("--message-format=json".to_string());
    out
}

pub(crate) fn extract_cargo_filter_args(args: &[String]) -> Vec<String> {
    let mut it = args.iter();
    if it.any(|a| a == "--") {
        it.cloned().collect()
    } else {
        Vec::new()
    }
}

fn push_all_verdict(
    targets: &[TargetFile],
    outcomes: &mut Vec<MutantOutcome>,
    verdict: MutantVerdict,
    detail: Option<&str>,
) {
    for tf in targets {
        for m in &tf.mutants {
            outcomes.push(MutantOutcome {
                id: m.id,
                file: m.target_file.clone(),
                line: m.target_line,
                description: m.kind.description(),
                verdict,
                detail: detail.map(str::to_string),
            });
        }
    }
}

fn push_refs_verdict(
    targets: &[TargetFile],
    refs: &[(usize, usize)],
    outcomes: &mut Vec<MutantOutcome>,
    verdict: MutantVerdict,
    detail: Option<&str>,
) {
    for &(fi, mi) in refs {
        let m = &targets[fi].mutants[mi];
        outcomes.push(MutantOutcome {
            id: m.id,
            file: m.target_file.clone(),
            line: m.target_line,
            description: m.kind.description(),
            verdict,
            detail: detail.map(str::to_string),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_sandbox_script_args_python_disables_cacheprovider() {
        let ws = Path::new("/ws");
        let sb = Path::new("/sb");
        let args = vec!["run".into(), "pytest".into(), "--".into(), "test_calc.py".into()];
        assert_eq!(
            build_sandbox_script_args("python", &args, ws, sb),
            vec!["run", "pytest", "-p", "no:cacheprovider", "--", "test_calc.py"]
        );
        let js_args = vec!["jest.js".into(), "--runInBand".into(), "--".into(), "a.test.js".into()];
        assert_eq!(build_sandbox_script_args("jest", &js_args, ws, sb), js_args);
    }
}


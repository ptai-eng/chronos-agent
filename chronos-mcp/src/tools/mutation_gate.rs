//! # Tool: chronos_mutation_gate
//!
//! Hardened targeted mutation gate (#8):
//! - Enforces workspace containment and symlink rejection on `file_path`
//! - Rejects `split_whitespace()` parsing, `--passWithNoTests`, shells (`sh -c`, `cmd /C`),
//!   and shell metacharacters
//! - Uses graph-guided `verify::selector` + `verify::runner::plan_commands` when
//!   `test_command` is omitted
//! - Enforces `kill_on_drop(true)`, `64 KiB` output cap, and `RunnerError` semantics
//!   (spawn failures are NEVER counted as `Killed`)

use crate::protocol::CallToolResult;
use crate::state::SharedState;
use chronos_core::{
    ast::atomic_writer::is_symlink_or_reparse_point,
    graph::schema::ChronosGraph,
    mutation::{
        arena::{MutationArena, MUTATION_SCORE_THRESHOLD, MUTATION_SCORE_THRESHOLD_STRICT},
        watchdog::WatchdogConfig,
    },
    verify::{
        runner::plan_commands,
        selector::{select_tests_for_symbols, ChangedSymbolRef},
    },
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use tracing::info;

const DISALLOWED_SHELLS: &[&str] = &[
    "sh",
    "bash",
    "dash",
    "zsh",
    "ksh",
    "cmd",
    "cmd.exe",
    "powershell",
    "powershell.exe",
    "pwsh",
    "pwsh.exe",
];

fn validate_contained_file(workspace_root: &Path, raw: &str) -> Result<PathBuf, String> {
    if raw.trim().is_empty() {
        return Err("Parameter `file_path` must not be empty.".to_string());
    }
    if raw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err("Parameter `file_path` contains disallowed control characters.".to_string());
    }
    let canon_ws = std::fs::canonicalize(workspace_root)
        .map_err(|e| format!("Failed to canonicalize workspace root: {e}"))?;
    let candidate = {
        let p = PathBuf::from(raw);
        if p.is_absolute() {
            p
        } else {
            workspace_root.join(p)
        }
    };
    if !candidate.exists() {
        return Err(format!("File not found: {}", raw));
    }
    if is_symlink_or_reparse_point(&candidate).unwrap_or(true) {
        return Err(format!("Refusing symlink/reparse target: {}", raw));
    }
    let canon_file = std::fs::canonicalize(&candidate)
        .map_err(|e| format!("Failed to canonicalize target file: {e}"))?;
    if !canon_file.starts_with(&canon_ws) {
        return Err(format!(
            "Security error: `file_path` '{}' escapes workspace root.",
            raw
        ));
    }
    if !canon_file.is_file() {
        return Err(format!("Target path is not a regular file: {}", raw));
    }
    Ok(canon_file)
}

/// Tokenize and strictly validate an argv test command without shell interpolation.
fn parse_and_validate_test_command(raw: &str) -> Result<(String, Vec<String>), String> {
    if raw.trim().is_empty() {
        return Err("`test_command` must not be empty.".to_string());
    }
    if raw.chars().any(|c| {
        c.is_control() || matches!(c, ';' | '|' | '&' | '<' | '>' | '`' | '$' | '(' | ')')
    }) {
        return Err(
            "Security error: `test_command` contains disallowed shell metacharacters or control characters."
                .to_string(),
        );
    }

    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;

    for ch in raw.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => cur.push(c),
            (None, q @ ('"' | '\'')) => quote = Some(q),
            (None, c) if c.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            (None, c) => cur.push(c),
        }
    }
    if quote.is_some() {
        return Err("Invalid `test_command`: unclosed quote.".to_string());
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        return Err("`test_command` produced zero argv tokens.".to_string());
    }

    let program = tokens[0].clone();
    let prog_base = Path::new(&program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(&program)
        .to_ascii_lowercase();
    if DISALLOWED_SHELLS.contains(&prog_base.as_str()) {
        return Err(format!(
            "Security error: shell wrapper '{}' is forbidden in `test_command`; pass the test runner executable directly.",
            program
        ));
    }

    let args = tokens[1..].to_vec();
    if args.iter().any(|a| a == "--passWithNoTests") {
        return Err("Refusing `--passWithNoTests` in `test_command` (violates zero-test epistemic guard).".to_string());
    }
    if args.iter().any(|a| a == "-c" || a.eq_ignore_ascii_case("/c"))
        && (prog_base.contains("sh") || prog_base.contains("cmd") || prog_base.contains("pwsh"))
    {
        return Err("Security error: shell `-c`/`/c` invocation is forbidden.".to_string());
    }

    Ok((program, args))
}

fn select_command_via_graph(
    graph: &ChronosGraph,
    workspace_root: &Path,
    abs_file: &Path,
) -> Result<(String, Vec<String>, Vec<String>), String> {
    let rel = abs_file
        .strip_prefix(workspace_root)
        .or_else(|_| {
            std::fs::canonicalize(workspace_root)
                .ok()
                .and_then(|cw| abs_file.strip_prefix(cw).ok())
                .ok_or(())
        })
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| abs_file.to_string_lossy().replace('\\', "/"));

    let file_syms: Vec<ChangedSymbolRef> = graph
        .all_nodes()
        .into_iter()
        .filter(|n| n.location.file.to_string_lossy().replace('\\', "/") == rel)
        .map(|n| ChangedSymbolRef {
            node_id: n.id.clone(),
            name: n.name.clone(),
            qualified_name: n.qualified_name.clone(),
            file: rel.clone(),
            start_line: n.location.start_line,
            end_line: n.location.end_line,
            kind: n.kind.clone(),
        })
        .collect();

    if file_syms.is_empty() {
        return Err(format!(
            "No indexed symbols found for '{}' to select covering tests; pass an explicit `test_command`.",
            rel
        ));
    }

    let selection = select_tests_for_symbols(graph, &file_syms, None);
    if selection.selected_tests.is_empty() {
        return Err(format!(
            "Graph-guided selector found 0 covering tests for '{}'; pass an explicit `test_command` or add tests.",
            rel
        ));
    }

    let (planned, _fallbacks, unknowns) = plan_commands(workspace_root, &selection.selected_tests);
    let Some(first) = planned.into_iter().next() else {
        let reason = if unknowns.is_empty() {
            "No runnable test command could be derived.".to_string()
        } else {
            unknowns.join("; ")
        };
        return Err(format!(
            "Graph selector found {} tests for '{}', but planning failed: {reason}",
            selection.selected_tests.len(),
            rel
        ));
    };

    let selected_files: Vec<String> = selection
        .selected_tests
        .into_iter()
        .map(|t| t.test_file)
        .collect();
    Ok((first.program, first.args, selected_files))
}

pub async fn handle_mutation_gate(state: SharedState, params: Option<Value>) -> CallToolResult {
    let file_path_str = match params
        .as_ref()
        .and_then(|p| p.get("file_path"))
        .and_then(|v| v.as_str())
    {
        Some(s) => s.to_string(),
        None => return CallToolResult::error("Missing required parameter: file_path"),
    };

    let explicit_test_cmd = params
        .as_ref()
        .and_then(|p| p.get("test_command"))
        .and_then(|v| v.as_str())
        .map(str::to_string);

    let strict_mode = params
        .as_ref()
        .and_then(|p| p.get("strict"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let threshold = if strict_mode {
        MUTATION_SCORE_THRESHOLD_STRICT
    } else {
        MUTATION_SCORE_THRESHOLD
    };

    let workspace_root = {
        let st = state.read().await;
        st.workspace_root.clone()
    };

    let abs_path = match validate_contained_file(&workspace_root, &file_path_str) {
        Ok(p) => p,
        Err(e) => return CallToolResult::error(e),
    };

    let (test_runner, test_args, selected_tests) = match explicit_test_cmd {
        Some(raw) => match parse_and_validate_test_command(&raw) {
            Ok((prog, args)) => (prog, args, Vec::new()),
            Err(e) => return CallToolResult::error(e),
        },
        None => {
            let st = state.read().await;
            match select_command_via_graph(&st.graph, &workspace_root, &abs_path) {
                Ok(res) => res,
                Err(e) => return CallToolResult::error(e),
            }
        }
    };

    info!(
        "🧬 Mutation gate: {} ({} mode, {:.0}% threshold, runner={})",
        abs_path.display(),
        if strict_mode { "STRICT" } else { "dev" },
        threshold * 100.0,
        test_runner
    );

    let watchdog_config = WatchdogConfig {
        timeout_ms: 5_000,
        max_concurrency: 4,
        test_runner,
        test_args,
    };

    let report = {
        let st = state.read().await;
        let mut arena = MutationArena::new(&st.graph)
            .with_config(watchdog_config)
            .with_strict(strict_mode);
        if !selected_tests.is_empty() {
            arena = arena.with_selected_tests(selected_tests);
        }
        arena.run(&abs_path, None, &workspace_root).await
    };

    let report = match report {
        Ok(r) => r,
        Err(e) => return CallToolResult::error(format!("Mutation arena error: {}", e)),
    };

    let gate_icon = if report.passed_quality_gate { "✅" } else { "❌" };
    let mode_label = if strict_mode {
        "STRICT (Release Gate — 90%)"
    } else {
        "Dev Gate (80%)"
    };

    let mut output = format!(
        r#"{gate_icon} **CHRONOS Mutation Gate — {}**

**File:** `{}`
**Mode:** {}
**Threshold:** {:.0}%
**Provenance:** `_meta.provenance.untrusted_content = true` (source: `chronos-mutation-gate`)

## Results
| Metric | Value |
|:-------|:------|
| Total mutants | {} |
| Killed (caught) | {} |
| Survived (missed) | {} |
| Timed out (detected) | {} |
| Compile errors (excluded) | {} |
| Runner errors (never killed) | {} |
| **Mutation score** | **{:.1}%** |
| **Gate status** | **{}** |

{}"#,
        if report.passed_quality_gate { "PASS" } else { "FAIL" },
        file_path_str,
        mode_label,
        threshold * 100.0,
        report.total_mutants,
        report.killed_mutants,
        report.survived_mutants,
        report.timed_out_mutants,
        report.compile_errors,
        report.runner_errors,
        report.mutation_score * 100.0,
        if report.passed_quality_gate {
            "✅ PASSED — Test suite quality is sufficient"
        } else {
            "❌ FAILED — Add more specific assertions"
        },
        report.format_for_agent(),
    );

    if !report.passed_quality_gate {
        if let Some(prompt) = report.generate_ai_feedback_prompt() {
            output.push_str(&format!("\n## 🤖 AI Feedback\n\n```\n{}\n```\n", prompt));
        }
    }

    CallToolResult::text(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_contained_file_rejects_escape() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let pid = std::process::id();
        let ws = std::env::temp_dir().join(format!("chronos_mg_ws_{pid}_{nanos}"));
        let outside = std::env::temp_dir().join(format!("chronos_mg_ext_{pid}_{nanos}"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let ext_file = outside.join("evil.ts");
        std::fs::write(&ext_file, "export const x = 1;").unwrap();

        assert!(validate_contained_file(&ws, &ext_file.to_string_lossy()).is_err());
        assert!(validate_contained_file(&ws, "../evil.ts").is_err());

        let inside = ws.join("src/ok.ts");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, "export const ok = 1;").unwrap();
        assert!(validate_contained_file(&ws, "src/ok.ts").is_ok());

        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn test_parse_and_validate_test_command_hardened() {
        assert!(parse_and_validate_test_command("sh -c 'pytest'").is_err());
        assert!(parse_and_validate_test_command("cmd /C pytest").is_err());
        assert!(parse_and_validate_test_command("npx jest --passWithNoTests").is_err());
        assert!(parse_and_validate_test_command("pytest; rm -rf /").is_err());
        assert!(parse_and_validate_test_command("pytest | cat").is_err());
        assert!(parse_and_validate_test_command("pytest 'unclosed").is_err());

        let (prog, args) = parse_and_validate_test_command("pytest -k \"test add\" tests/").unwrap();
        assert_eq!(prog, "pytest");
        assert_eq!(args, vec!["-k", "test add", "tests/"]);
    }
}

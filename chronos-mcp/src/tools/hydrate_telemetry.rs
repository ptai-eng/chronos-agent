//! # `chronos_hydrate_telemetry` Tool Handler
//!
//! Hydrates the 4th Dimension (runtime telemetry) OR freshness-checked line/branch coverage
//! of the `ChronosGraph` from an artifact on disk or inline content:
//! - Telemetry: V8 `.cpuprofile`, Speedscope / `py-spy`, Folded Stacks, OTLP Trace JSON
//! - Coverage (auto-detected): LCOV, `llvm-cov` JSON, Cobertura XML, Istanbul JSON

use crate::protocol::CallToolResult;
use crate::state::SharedState;
use chronos_core::blast_radius::coverage::CoverageReport;
use chronos_core::coverage::{detect_coverage_format, detect_coverage_format_file, CoverageFormat};
use chronos_core::telemetry::profile_loader::{load_profile_from_file, parse_profile_str};
use serde_json::{json, Value};
use std::path::PathBuf;

fn coverage_json_response(
    report: chronos_core::coverage::CoverageHydrationReport,
    coverage: CoverageReport,
    cov_unknowns: Vec<String>,
) -> CallToolResult {
    let mut residual_unknowns = report.residual_unknowns;
    for u in cov_unknowns {
        if !residual_unknowns.contains(&u) {
            residual_unknowns.push(u);
        }
    }
    let output = json!({
        "_meta": {
            "provenance": {
                "untrusted_content": true,
                "source": "chronos_hydrate_telemetry"
            }
        },
        "status": "ok",
        "kind": "coverage",
        "format": report.format.as_str(),
        "files_in_report": report.files_in_report,
        "files_matched": report.files_matched,
        "files_unmatched": report.files_unmatched,
        "files_ambiguous": report.files_ambiguous,
        "nodes_updated": report.nodes_updated,
        "persisted_to_store": report.persisted_to_store,
        "coverage_completeness": report.coverage_completeness,
        "coverage": coverage,
        "residual_unknowns": residual_unknowns,
    });
    CallToolResult::text(serde_json::to_string_pretty(&output).unwrap_or_default())
}

async fn handle_coverage_input(
    state: SharedState,
    detected: CoverageFormat,
    inline: Option<String>,
    abs_path: Option<PathBuf>,
) -> CallToolResult {
    let mut st = state.write().await;
    let res = match (inline, abs_path) {
        (Some(raw), _) => st.session.hydrate_coverage_str(&raw, Some(detected), None),
        (None, Some(path)) => st.session.hydrate_coverage(&path, Some(detected), None),
        (None, None) => unreachable!("checked by caller"),
    };
    let report = match res {
        Ok(r) => r,
        Err(e) => return CallToolResult::error(format!("Failed to hydrate coverage report: {e}")),
    };
    let (coverage, cov_unknowns, _) = CoverageReport::from_graph(&st.session.graph);
    coverage_json_response(report, coverage, cov_unknowns)
}

pub async fn handle_hydrate_telemetry(state: SharedState, params: Option<Value>) -> CallToolResult {
    let profile_path = params
        .as_ref()
        .and_then(|p| p.get("profile_path"))
        .and_then(|v| v.as_str())
        .map(String::from);

    let profile_content = params
        .as_ref()
        .and_then(|p| p.get("profile_content"))
        .and_then(|v| v.as_str())
        .map(String::from);

    let session = if let Some(raw) = profile_content {
        if let Some(cov_fmt) = detect_coverage_format(&raw) {
            return handle_coverage_input(state, cov_fmt, Some(raw), None).await;
        }
        match parse_profile_str(&raw) {
            Ok(s) => s,
            Err(e) => return CallToolResult::error(format!("Failed to parse profile_content: {}", e)),
        }
    } else if let Some(path_str) = profile_path {
        let abs_path = {
            let st = state.read().await;
            let p = PathBuf::from(&path_str);
            if p.is_absolute() {
                p
            } else {
                st.workspace_root.join(&p)
            }
        };
        match detect_coverage_format_file(&abs_path) {
            Ok(Some(cov_fmt)) => {
                return handle_coverage_input(state, cov_fmt, None, Some(abs_path)).await;
            }
            Ok(None) => {}
            Err(e) => {
                return CallToolResult::error(format!("Failed to inspect profile file: {}", e));
            }
        }
        match load_profile_from_file(&abs_path) {
            Ok(s) => s,
            Err(e) => return CallToolResult::error(format!("Failed to load profile file: {}", e)),
        }
    } else {
        return CallToolResult::error(
            "Missing required parameter: provide either `profile_path` or `profile_content`",
        );
    };

    let mut st = state.write().await;
    let report = st.session.hydrate_telemetry(&session);

    let bottlenecks: Vec<Value> = session
        .bottlenecks()
        .into_iter()
        .take(15)
        .map(|b| {
            json!({
                "function_name": b.function_name,
                "cpu_percent_self": b.cpu_percent_self(),
                "p50_ms": b.p50_ms(),
                "p99_ms": b.p99_ms(),
                "invocation_count": b.invocation_count,
                "reason": b.bottleneck_reason(),
            })
        })
        .collect();

    let output = json!({
        "status": "ok",
        "backend": session.backend,
        "total_duration_ms": session.total_duration_ms,
        "total_profiled_functions": report.total_profiled,
        "hydrated_graph_nodes": report.hydrated_count,
        "cold_graph_nodes": report.cold_count,
        "bottlenecks_found": report.bottlenecks_found,
        "top_bottlenecks": bottlenecks,
    });

    CallToolResult::text(serde_json::to_string_pretty(&output).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::new_shared_state_with_options;

    struct TempWorkspace(PathBuf);
    impl TempWorkspace {
        fn new(suffix: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("chronos_mcp_cov_{suffix}_{nanos}"));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempWorkspace {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn test_hydrate_telemetry_autodetects_coverage_and_preserves_profiler() {
        let dir = TempWorkspace::new("autodetect");
        let src = dir.0.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(
            src.join("math.ts"),
            "export function add(a: number, b: number): number {\n  return a + b;\n}\n",
        )
        .unwrap();
        let lcov = "TN:\nSF:src/math.ts\nDA:1,3\nDA:2,3\nLF:2\nLH:2\nend_of_record\n";
        let lcov_path = dir.0.join("lcov.info");
        std::fs::write(&lcov_path, lcov).unwrap();

        let state = new_shared_state_with_options(dir.0.clone(), false);
        {
            let mut st = state.write().await;
            st.session.ensure_indexed(None, 50).unwrap();
        }

        // Inline coverage auto-detect
        let res_inline = handle_hydrate_telemetry(
            state.clone(),
            Some(json!({ "profile_content": lcov })),
        )
        .await;
        assert_ne!(res_inline.is_error, Some(true), "{}", res_inline.content[0].text);
        let v_inline: Value = serde_json::from_str(&res_inline.content[0].text).unwrap();
        assert_eq!(v_inline["kind"], "coverage");
        assert_eq!(v_inline["format"], "lcov");
        assert_eq!(v_inline["_meta"]["provenance"]["untrusted_content"], true);
        assert!(v_inline["coverage"].is_object());
        assert!(v_inline["residual_unknowns"].is_array());
        assert!(v_inline["nodes_updated"].as_u64().unwrap_or(0) >= 1);

        // File coverage auto-detect
        let res_file = handle_hydrate_telemetry(
            state.clone(),
            Some(json!({ "profile_path": "lcov.info" })),
        )
        .await;
        assert_ne!(res_file.is_error, Some(true), "{}", res_file.content[0].text);
        let v_file: Value = serde_json::from_str(&res_file.content[0].text).unwrap();
        assert_eq!(v_file["kind"], "coverage");
        assert_eq!(v_file["format"], "lcov");

        // Existing telemetry profile (folded stack) remains unchanged
        let folded = "main;add 42\n";
        let res_prof = handle_hydrate_telemetry(
            state,
            Some(json!({ "profile_content": folded })),
        )
        .await;
        assert_ne!(res_prof.is_error, Some(true), "{}", res_prof.content[0].text);
        let v_prof: Value = serde_json::from_str(&res_prof.content[0].text).unwrap();
        assert!(v_prof.get("kind").is_none());
        assert!(v_prof.get("backend").is_some());
        assert!(v_prof.get("hydrated_graph_nodes").is_some());
    }
}

//! # Tool: chronos_analyze_file
//!
//! Parse a TypeScript file and bulk-insert all symbols into the 4D graph.
//! The parser returns `ChronosNode` objects directly — no remapping needed.

use crate::protocol::CallToolResult;
use crate::state::SharedState;
use chronos_core::blast_radius::diff_report_policy::format_edge_path;
use chronos_core::graph::query::GraphQueryEngine;
use chronos_core::policy::{evaluate_policy_for_file, load_policy};
use serde_json::Value;
use std::path::{Path, PathBuf};

fn render_policy_section(
    workspace_root: &Path,
    graph: &chronos_core::ChronosGraph,
    file_path: &str,
) -> String {
    let loaded = match load_policy(workspace_root, None) {
        Ok(p) if p.policy_loaded => p,
        Ok(_) => return String::new(),
        Err(e) => {
            return format!(
                "\n\n## Architecture Policy Violations\n  - **[CONFIG_ERROR]** Failed to load `chronos.toml`: {e}"
            );
        }
    };
    let rel_path = graph.normalize_file_path(Path::new(file_path));
    let policy_report = match evaluate_policy_for_file(graph, &loaded, &rel_path) {
        Ok(r) => r,
        Err(e) => {
            return format!(
                "\n\n## Architecture Policy Violations\n  - **[POLICY_ERROR]** {e}"
            );
        }
    };
    if policy_report.violations.is_empty() && policy_report.residual_unknowns.is_empty() {
        return String::new();
    }
    let mut lines: Vec<String> = Vec::new();
    for v in policy_report.violations.iter().take(12) {
        let loc = match v.line {
            Some(ln) => format!("{}:{ln}", v.file),
            None => v.file.clone(),
        };
        let path_suffix = v
            .edge_path
            .as_ref()
            .map(|ep| format!(" — `{}`", format_edge_path(ep)))
            .unwrap_or_default();
        lines.push(format!(
            "  - **[{}|{}]** `{}` (`{loc}`) — {}{path_suffix}",
            v.severity.as_str().to_uppercase(),
            v.sarif_rule_id,
            v.rule_id,
            v.message,
        ));
    }
    for u in policy_report.residual_unknowns.iter().take(6) {
        lines.push(format!("  - **[RESIDUAL_UNKNOWN]** {u}"));
    }
    format!("\n\n## Architecture Policy Violations\n{}", lines.join("\n"))
}

pub async fn handle_analyze_file(state: SharedState, params: Option<Value>) -> CallToolResult {
    let file_path = match params.as_ref()
        .and_then(|p| p.get("file_path"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
    {
        Some(p) => p,
        None => return CallToolResult::error("Missing required parameter: file_path"),
    };

    let (idx_report, report, four_angles, policy_section) = {
        let mut st = state.write().await;
        let idx_report = match st.session.index_file(&PathBuf::from(&file_path)).await {
            Ok(r) => r,
            Err(e) => return CallToolResult::error(e.to_string()),
        };
        let report = st.graph.status_report();
        let four_angles = GraphQueryEngine::new(&st.graph).audit_file_four_angles(&file_path);
        let policy_section = render_policy_section(&st.workspace_root, &st.graph, &file_path);
        (idx_report, report, four_angles, policy_section)
    };

    let fn_count = idx_report.functions;
    let class_count = idx_report.classes;
    let route_count = idx_report.api_routes;
    let test_count = idx_report.test_cases;
    let call_ref_count = idx_report.call_refs;
    let import_count = idx_report.import_refs;
    let unresolved_count = idx_report.unresolved_call_sites;
    let inserted = idx_report.nodes_inserted;
    let edges_added = idx_report.edges_added;

    let four_angle_section = if four_angles.is_empty() {
        "  - No Reuse/Efficiency/Simplification/Altitude warnings detected.".to_string()
    } else {
        four_angles
            .iter()
            .take(8)
            .map(|d| {
                format!(
                    "  - **[{}]** `{}` (`{}:{}`) — {} → *{}*",
                    d.angle, d.symbol, d.file, d.line, d.summary, d.recommendation
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    CallToolResult::text(format!(
        r#"✅ **CHRONOS: File Analyzed**

**File:** `{file_path}`
**Symbols extracted:**
  - Functions: {fn_count}
  - Classes: {class_count}
  - API routes: {route_count}
  - Test cases: {test_count}
  - Call references: {call_ref_count} (unresolved dynamic sites: {unresolved_count})
  - Import references: {import_count}

**Graph state:**
  - Total nodes: {} (functions: {}, tests: {})
  - Total edges: {} (resolved calls: {}, external: {}, unresolved: {})
  - New nodes inserted: {inserted}
  - New edges linked: {edges_added}
  - Hydrated: {}/{} nodes

**4-Angle Code Review Audit (`Reuse | Efficiency | Simplification | Altitude`):**
{four_angle_section}{policy_section}

**Provenance & Coverage (`_meta`):**
  - `_meta.provenance.untrusted_content`: `true` (parsed from external source AST)
  - `coverage.call_edges_available`: `{}`

Next steps:
- `chronos_explore` {{ query: "functionName" }} → 1-call verbatim snippet + verification surfaces + 4-angle audit
- `chronos_query_hotspots` → performance & PageRank bottlenecks
- `chronos_blast_radius` {{ symbol_name: "functionName", detail: "summary" }} → change impact + structured findings
- `chronos_contract_status` → check for breaking change alerts"#,
        report.total_nodes,
        report.function_nodes,
        report.test_nodes,
        report.total_edges,
        report.resolved_calls,
        report.external_calls,
        report.unresolved_calls,
        report.hydrated_nodes,
        report.total_nodes,
        report.total_edges > 0,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::new_shared_state_with_options;
    use serde_json::json;

    struct TempWorkspace(PathBuf);
    impl TempWorkspace {
        fn new(suffix: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let dir = std::env::temp_dir().join(format!("chronos_mcp_pol_{suffix}_{nanos}"));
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
    async fn test_analyze_file_appends_policy_violations_when_configured() {
        let dir = TempWorkspace::new("analyze");
        let src = dir.0.join("src/ui");
        std::fs::create_dir_all(&src).unwrap();
        let target = src.join("bad.ts");
        std::fs::write(
            &target,
            "import { query } from 'forbidden-db';\nexport function render() { return query(); }\n",
        )
        .unwrap();

        let state = new_shared_state_with_options(dir.0.clone(), false);
        let res_clean = handle_analyze_file(
            state.clone(),
            Some(json!({ "file_path": "src/ui/bad.ts" })),
        )
        .await;
        assert_ne!(res_clean.is_error, Some(true));
        assert!(
            !res_clean.content[0].text.contains("## Architecture Policy Violations"),
            "No section should appear without chronos.toml"
        );

        std::fs::write(
            dir.0.join("chronos.toml"),
            "schema_version = 1\n\n[[forbidden_imports]]\nid = \"no-db\"\nfrom = [\"src/ui/**\"]\ndeny = [\"forbidden-db\"]\n",
        )
        .unwrap();
        let res_pol = handle_analyze_file(
            state,
            Some(json!({ "file_path": "src/ui/bad.ts" })),
        )
        .await;
        assert_ne!(res_pol.is_error, Some(true));
        let txt = &res_pol.content[0].text;
        assert!(txt.contains("## Architecture Policy Violations"), "{txt}");
        assert!(txt.contains("CHRONOS008"), "{txt}");
        assert!(txt.contains("no-db"), "{txt}");
    }
}

//! Unit tests for `McpToolRegistry`, middleware safety, and Tool #15 (`chronos_apply_plan`).

use super::*;
use crate::state::new_shared_state_with_options;
use std::collections::BTreeSet;
use std::path::PathBuf;

struct TempWorkspace(PathBuf);
impl TempWorkspace {
    fn new(suffix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("chronos_mcp_reg_{suffix}_{nanos}"));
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
async fn test_readonly_blocks_disk_write_and_allows_preview() {
    let ws = TempWorkspace::new("ro");
    std::fs::write(
        ws.0.join("sample.ts"),
        "export function greet(name: string): string { return name; }\n",
    )
    .unwrap();

    let state = new_shared_state_with_options(ws.0.clone(), true);
    let denied = McpToolRegistry::dispatch(
        state.clone(),
        "chronos_generate_agents_md",
        Some(json!({ "target": "codex", "write_to_disk": true, "auto_index": true })),
    )
    .await
    .unwrap();
    assert_eq!(denied.is_error, Some(true));
    assert!(denied.content[0].text.contains("--readonly"));

    let preview = McpToolRegistry::dispatch(
        state,
        "chronos_generate_agents_md",
        Some(json!({ "target": "codex", "write_to_disk": false, "auto_index": true })),
    )
    .await
    .unwrap();
    assert_ne!(preview.is_error, Some(true));
}

#[tokio::test]
async fn test_max_answer_chars_budget_truncates_large_output() {
    let ws = TempWorkspace::new("budget");
    std::fs::write(
        ws.0.join("app.ts"),
        "export function alpha(x: number) { return x + 1; }\nexport function beta(y: number) { return alpha(y); }\n",
    )
    .unwrap();

    let state = new_shared_state_with_options(ws.0.clone(), true);
    let res = McpToolRegistry::dispatch(
        state,
        "chronos_explore",
        Some(json!({ "query": "alpha", "max_answer_chars": 360 })),
    )
    .await
    .unwrap();
    assert!(res.content[0].text.chars().count() <= 360);
    assert!(res.content[0].text.contains("TRUNCATED by CHRONOS ToolRegistry"));
}

#[tokio::test]
async fn test_contract_alert_middleware_attaches_to_meta() {
    let ws = TempWorkspace::new("alerts");
    let file = ws.0.join("api.ts");
    std::fs::write(
        &file,
        "export function calcPrice(a: number): number { return a; }\n",
    )
    .unwrap();

    let state = new_shared_state_with_options(ws.0.clone(), true);
    McpToolRegistry::dispatch(
        state.clone(),
        "chronos_analyze_file",
        Some(json!({ "file_path": "api.ts" })),
    )
    .await
    .unwrap();

    // Breaking parameter addition triggers ContractEngine alert on second index
    std::fs::write(
        &file,
        "export function calcPrice(a: number, taxRate: number): number { return a * taxRate; }\n",
    )
    .unwrap();
    let after_break = McpToolRegistry::dispatch(
        state.clone(),
        "chronos_analyze_file",
        Some(json!({ "file_path": "api.ts" })),
    )
    .await
    .unwrap();
    let meta = after_break
        .meta
        .expect("breaking change must populate _meta");
    assert!(!meta["contract_alerts"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_v18_15_tools_readonly_guards_and_explore_script() {
    assert_eq!(McpToolRegistry::list_tools(false).len(), 15);
    assert_eq!(McpToolRegistry::list_tools(true).len(), 12);
    assert!(McpToolRegistry::list_tools(false)
        .iter()
        .all(|t| t.annotations.is_some()));

    let ws = TempWorkspace::new("v18_guards");
    let file = ws.0.join("svc.rs");
    std::fs::write(&file, "pub fn greet(x: i32) -> i32 {\n    x + 1\n}\n").unwrap();

    let state_ro = new_shared_state_with_options(ws.0.clone(), true);

    // 1. --readonly blocks chronos_edit_symbol & aliases and mutating refactor actions
    let edit_blocked = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_edit_symbol",
        Some(json!({
            "symbol": "greet",
            "file": "svc.rs",
            "operation": "replace_body",
            "new_code": "pub fn greet(x: i32) -> i32 { x + 2 }"
        })),
    )
    .await
    .unwrap();
    assert_eq!(edit_blocked.is_error, Some(true));
    assert!(edit_blocked.content[0].text.contains("--readonly"));

    let alias_blocked = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_replace_symbol_body",
        Some(json!({
            "symbol": "greet",
            "file": "svc.rs",
            "new_code": "pub fn greet(x: i32) -> i32 { x + 2 }"
        })),
    )
    .await
    .unwrap();
    assert_eq!(alias_blocked.is_error, Some(true));

    let rename_blocked = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_rename_symbol",
        Some(json!({ "symbol": "greet", "new_name": "welcome", "file": "svc.rs" })),
    )
    .await
    .unwrap();
    assert_eq!(rename_blocked.is_error, Some(true));

    // 2. --readonly allows chronos_refactor_symbol(preview_usages)
    let preview_ok = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_refactor_symbol",
        Some(json!({ "symbol": "greet", "action": "preview_usages", "file": "svc.rs" })),
    )
    .await
    .unwrap();
    assert_ne!(preview_ok.is_error, Some(true));
    assert!(preview_ok.content[0].text.contains("\"status\": \"preview\""));

    // 3. ReadWrite MCP allows chronos_explore.script read queries, but STILL blocks write functions
    let state_rw = new_shared_state_with_options(ws.0.clone(), false);
    let script_ok = McpToolRegistry::dispatch(
        state_rw.clone(),
        "chronos_explore",
        Some(json!({
            "script": "explore(\"greet\").symbols_returned"
        })),
    )
    .await
    .unwrap();
    assert_ne!(script_ok.is_error, Some(true));
    let script_json: Value = serde_json::from_str(&script_ok.content[0].text).unwrap();
    assert_eq!(script_json["script_result"], 1);

    let script_inject_blocked = McpToolRegistry::dispatch(
        state_rw,
        "chronos_explore",
        Some(json!({
            "script": "edit_symbol(\"greet\", \"replace_body\", \"pub fn greet(x: i32) -> i32 { 0 }\", \"svc.rs\")"
        })),
    )
    .await
    .unwrap();
    assert_eq!(script_inject_blocked.is_error, Some(true));
}

#[tokio::test]
async fn test_apply_plan_readonly_preview_and_dry_run_validation() {
    let ro_tools = McpToolRegistry::list_tools(true);
    assert_eq!(ro_tools.len(), 12);
    assert!(
        !ro_tools.iter().any(|t| t.name == "chronos_apply_plan"),
        "--readonly tools/list must hide chronos_apply_plan"
    );

    let ws = TempWorkspace::new("apply_plan_ro");
    let file = ws.0.join("math.rs");
    std::fs::write(&file, "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n").unwrap();

    let state_ro = new_shared_state_with_options(ws.0.clone(), true);

    // 1. Default dry_run is true -> allowed in --readonly
    let default_preview = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_apply_plan",
        Some(json!({
            "plan_id": "ro-default",
            "operations": [{
                "file": "math.rs",
                "operation": "replace_body",
                "symbol": "add",
                "new_code": "pub fn add(a: i32, b: i32) -> i32 {\n    a + b + 0\n}"
            }]
        })),
    )
    .await
    .unwrap();
    assert_ne!(
        default_preview.is_error,
        Some(true),
        "default dry_run preview failed: {}",
        default_preview.content[0].text
    );
    let preview_json: Value = serde_json::from_str(&default_preview.content[0].text).unwrap();
    assert_eq!(preview_json["status"], "preview");
    assert_eq!(preview_json["dry_run"], true);
    assert_eq!(preview_json["plan_id"], "ro-default");
    assert_eq!(preview_json["_meta"]["provenance"]["untrusted_content"], true);

    // 2. Explicit dry_run: true -> allowed in --readonly
    let explicit_preview = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_apply_plan",
        Some(json!({
            "dry_run": true,
            "operations": [{
                "file": "math.rs",
                "operation": "replace_body",
                "symbol": "add",
                "new_code": "pub fn add(a: i32, b: i32) -> i32 { a + b }"
            }]
        })),
    )
    .await
    .unwrap();
    assert_ne!(explicit_preview.is_error, Some(true));

    // 3. Explicit dry_run: false -> rejected in --readonly as valid JSON
    let write_blocked = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_apply_plan",
        Some(json!({
            "dry_run": false,
            "operations": [{
                "file": "math.rs",
                "operation": "replace_body",
                "symbol": "add",
                "new_code": "pub fn add(a: i32, b: i32) -> i32 { 0 }"
            }]
        })),
    )
    .await
    .unwrap();
    assert_eq!(write_blocked.is_error, Some(true));
    let blocked_json: Value = serde_json::from_str(&write_blocked.content[0].text).unwrap();
    assert_eq!(blocked_json["status"], "rejected");
    assert!(blocked_json["summary"].as_str().unwrap().contains("--readonly"));

    // 4. Non-boolean dry_run explicitly rejected
    for bad in [json!("true"), json!(1), json!(null)] {
        let bad_res = McpToolRegistry::dispatch(
            state_ro.clone(),
            "chronos_apply_plan",
            Some(json!({
                "dry_run": bad,
                "operations": [{
                    "file": "math.rs",
                    "operation": "replace_body",
                    "symbol": "add",
                    "new_code": "pub fn add(a: i32, b: i32) -> i32 { 0 }"
                }]
            })),
        )
        .await
        .unwrap();
        assert_eq!(bad_res.is_error, Some(true));
        let bad_json: Value = serde_json::from_str(&bad_res.content[0].text).unwrap();
        assert_eq!(bad_json["status"], "rejected");
        assert!(bad_json["summary"].as_str().unwrap().contains("boolean"));
    }
}

#[tokio::test]
async fn test_apply_plan_json_safe_alerts_and_tiny_budget() {
    let ws = TempWorkspace::new("apply_plan_json");
    let api_file = ws.0.join("api.ts");
    std::fs::write(
        &api_file,
        "export function calc(a: number): number {\n  return a + 1;\n}\n",
    )
    .unwrap();

    let state = new_shared_state_with_options(ws.0.clone(), false);

    // Seed a pending breaking-change contract alert WITHOUT draining it beforehand.
    {
        let st = state.read().await;
        st.contracts.index_file(&api_file).await.unwrap();
    }
    std::fs::write(
        &api_file,
        "export function calc(a: number, factor: number): number {\n  return a * factor;\n}\n",
    )
    .unwrap();
    {
        let st = state.read().await;
        assert!(st.contracts.on_file_changed(&api_file).await.is_some());
    }

    // 1. JSON-safe `_meta.contract_alerts` merge preserves `_meta.provenance`
    let res = McpToolRegistry::dispatch(
        state.clone(),
        "chronos_apply_plan",
        Some(json!({
            "plan_id": "alert-check",
            "dry_run": true,
            "operations": [{
                "file": "api.ts",
                "operation": "replace_body",
                "symbol": "calc",
                "new_code": "export function calc(a: number, factor: number): number {\n  return a * factor + 1;\n}"
            }]
        })),
    )
    .await
    .unwrap();
    let parsed: Value = serde_json::from_str(&res.content[0].text)
        .expect("chronos_apply_plan output must remain valid JSON with contract_alerts");
    assert_eq!(parsed["_meta"]["provenance"]["untrusted_content"], true);
    assert_eq!(parsed["_meta"]["provenance"]["source"], "chronos-apply-plan");
    assert!(!parsed["_meta"]["contract_alerts"].as_array().unwrap().is_empty());
    assert_eq!(parsed["plan_id"], "alert-check");

    // 2. Tiny max_answer_chars budget emits valid truncated JSON strictly within budget
    let big_body = (0..40)
        .map(|i| format!("  const v{i} = a + {i};"))
        .collect::<Vec<_>>()
        .join("\n");
    let tiny_res = McpToolRegistry::dispatch(
        state,
        "chronos_apply_plan",
        Some(json!({
            "plan_id": "tiny-budget",
            "dry_run": true,
            "max_answer_chars": 220,
            "operations": [{
                "file": "api.ts",
                "operation": "replace_body",
                "symbol": "calc",
                "new_code": format!("export function calc(a: number, factor: number): number {{\n{big_body}\n  return a * factor;\n}}")
            }]
        })),
    )
    .await
    .unwrap();
    assert!(
        tiny_res.content[0].text.chars().count() <= 220,
        "Tiny budget exceeded: {} chars: {}",
        tiny_res.content[0].text.chars().count(),
        tiny_res.content[0].text
    );
    let tiny_json: Value = serde_json::from_str(&tiny_res.content[0].text)
        .expect("truncated chronos_apply_plan output must stay valid JSON");
    assert_eq!(tiny_json["diff_budget"]["truncated"], true);
}

#[test]
fn test_mcp_tool_descriptions_and_schemas_lint() {
    let tools = McpToolRegistry::list_tools(false);
    assert_eq!(
        tools.len(),
        15,
        "Canonical MCP tool registry must stay capped at 15 tools (ADR-004)"
    );
    assert_eq!(McpToolRegistry::list_tools(true).len(), 12);

    let expected_names: BTreeSet<&str> = [
        "chronos_analyze_file",
        "chronos_query_hotspots",
        "chronos_blast_radius",
        "chronos_mutation_gate",
        "chronos_contract_status",
        "chronos_query_graph",
        "chronos_search_graph",
        "chronos_get_snippet",
        "chronos_get_architecture",
        "chronos_hydrate_telemetry",
        "chronos_generate_agents_md",
        "chronos_explore",
        "chronos_edit_symbol",
        "chronos_refactor_symbol",
        "chronos_apply_plan",
    ]
    .into_iter()
    .collect();

    let actual_names: BTreeSet<&str> = tools.iter().map(|t| t.name).collect();
    assert_eq!(
        actual_names, expected_names,
        "Canonical MCP tool set drifted from the 15 approved tool names"
    );

    for tool in &tools {
        let desc_len = tool.description.chars().count();
        assert!(
            (80..=700).contains(&desc_len),
            "Tool '{}' description length {} must be within 80..=700 chars",
            tool.name,
            desc_len
        );

        let lower = tool.description.to_ascii_lowercase();
        assert!(
            lower.contains("use when")
                || lower.contains("call before")
                || lower.contains("call after"),
            "Tool '{}' description must include explicit usage guidance ('Use when', 'Call before', or 'Call after')",
            tool.name
        );

        let annotations = tool
            .annotations
            .as_ref()
            .unwrap_or_else(|| panic!("Tool '{}' missing ToolAnnotations", tool.name));
        assert!(
            !annotations.title.trim().is_empty(),
            "Tool '{}' annotations.title must be non-empty",
            tool.name
        );

        assert_eq!(
            tool.input_schema.get("type").and_then(Value::as_str),
            Some("object"),
            "Tool '{}' input_schema.type must be 'object'",
            tool.name
        );
        let props = tool
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
            .unwrap_or_else(|| {
                panic!(
                    "Tool '{}' input_schema.properties must be an object",
                    tool.name
                )
            });
        for (prop_name, prop_schema) in props {
            let prop_desc = prop_schema
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("");
            assert!(
                !prop_desc.trim().is_empty(),
                "Tool '{}' parameter '{}' must have a non-empty description",
                tool.name,
                prop_name
            );
            if let Some(nested) = prop_schema
                .get("items")
                .and_then(|i| i.get("properties"))
                .and_then(Value::as_object)
            {
                for (nested_name, nested_schema) in nested {
                    let nested_desc = nested_schema
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    assert!(
                        !nested_desc.trim().is_empty(),
                        "Tool '{}' nested parameter '{}.{}' must have a non-empty description",
                        tool.name,
                        prop_name,
                        nested_name
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn test_query_graph_sql_readonly_fallback_cypher_hint_and_telemetry_upsert() {
    let ws = TempWorkspace::new("sqlite_cutover");
    let file = ws.0.join("svc.rs");
    std::fs::write(
        &file,
        "pub fn compute(x: i32) -> i32 { x + 1 }\npub fn entry(n: i32) -> i32 { compute(n) }\n",
    )
    .unwrap();

    // 1. --readonly without `.chronos/graph.db` uses on-demand :memory: snapshot with 0 disk writes
    let state_ro = new_shared_state_with_options(ws.0.clone(), true);
    let ro_res = McpToolRegistry::dispatch(
        state_ro.clone(),
        "chronos_query_graph",
        Some(json!({
            "query": "SELECT name FROM nodes WHERE kind = 'Function' ORDER BY name ASC"
        })),
    )
    .await
    .unwrap();
    assert_ne!(
        ro_res.is_error,
        Some(true),
        "RO query failed: {}",
        ro_res.content[0].text
    );
    assert!(
        !ws.0.join(".chronos").exists(),
        "--readonly must not create .chronos/"
    );
    let ro_json: Value = serde_json::from_str(&ro_res.content[0].text).unwrap();
    assert_eq!(ro_json["dialect"], "sql");
    assert_eq!(ro_json["backend"], "sqlite");
    assert_eq!(ro_json["in_memory_fallback"], true);
    assert_eq!(ro_json["rows"], json!([["compute"], ["entry"]]));
    assert!(ro_json["coverage"].is_object());
    assert!(ro_json["residual_unknowns"].is_array());
    assert_eq!(ro_json["_meta"]["provenance"]["untrusted_content"], true);
    assert_eq!(
        ro_json["_meta"]["provenance"]["source"],
        "chronos-sqlite-sql"
    );

    // 2. Legacy Cypher returns actionable SQL migration error
    let cypher_err = McpToolRegistry::dispatch(
        state_ro,
        "chronos_query_graph",
        Some(json!({ "query": "MATCH (n:ChronosNode) RETURN n.name" })),
    )
    .await
    .unwrap();
    assert_eq!(cypher_err.is_error, Some(true));
    assert!(cypher_err.content[0].text.contains("SELECT"));

    // 3. Writable mode persists `.chronos/graph.db` and `chronos_hydrate_telemetry` updates SQLite via batch upsert
    let state_rw = new_shared_state_with_options(ws.0.clone(), false);
    let rw_q = McpToolRegistry::dispatch(
        state_rw.clone(),
        "chronos_query_graph",
        Some(json!({ "query": "SELECT COUNT(*) FROM nodes WHERE kind = 'Function'" })),
    )
    .await
    .unwrap();
    assert_ne!(rw_q.is_error, Some(true));
    let rw_json: Value = serde_json::from_str(&rw_q.content[0].text).unwrap();
    assert_eq!(rw_json["in_memory_fallback"], false);
    assert_eq!(rw_json["rows"], json!([[2]]));
    assert!(ws.0.join(".chronos").join("graph.db").exists());

    let hyd = McpToolRegistry::dispatch(
        state_rw.clone(),
        "chronos_hydrate_telemetry",
        Some(json!({ "profile_content": "entry;compute 80\ncompute 20\n" })),
    )
    .await
    .unwrap();
    assert_ne!(
        hyd.is_error,
        Some(true),
        "Hydrate failed: {}",
        hyd.content[0].text
    );

    let after_hyd = McpToolRegistry::dispatch(
        state_rw,
        "chronos_query_graph",
        Some(json!({
            "query": "SELECT name, is_hydrated FROM nodes WHERE name = 'compute'"
        })),
    )
    .await
    .unwrap();
    assert_ne!(after_hyd.is_error, Some(true));
    let hyd_json: Value = serde_json::from_str(&after_hyd.content[0].text).unwrap();
    assert_eq!(hyd_json["rows"], json!([["compute", 1]]));
}

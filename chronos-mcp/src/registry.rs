//! # MCP ToolRegistry & Middleware
//!
//! Bridges `chronos_core::registry::ToolRegistry` into `chronos-mcp`:
//! - Generates `tools/list` from the canonical core specification
//! - Enforces `--readonly` mode guards
//! - Dispatches `tools/call` across all 15 tools (plus Serena compatibility aliases)
//! - Automatically drains pending `ContractEngine` alerts into `_meta.contract_alerts`
//! - Applies universal `max_answer_chars` (default 24,000) UTF-8 safe response budgeting

use crate::{
    protocol::{CallToolResult, JsonRpcError, McpTool, ToolAnnotations},
    state::SharedState,
    tools,
};
use chronos_core::registry::{
    resolve_max_answer_chars, truncate_to_budget, ToolRegistry,
};
use serde_json::{json, Value};
use tracing::warn;

/// MCP server-side tool registry & execution middleware.
pub struct McpToolRegistry;

impl McpToolRegistry {
    /// Return canonical MCP tool list (hiding mutating write tools when `readonly == true`).
    pub fn list_tools(readonly: bool) -> Vec<McpTool> {
        ToolRegistry::specs(!readonly)
            .into_iter()
            .map(|spec| McpTool {
                name: spec.name,
                description: spec.description,
                input_schema: spec.to_mcp_schema(),
                annotations: Some(ToolAnnotations {
                    title: spec.annotations.title,
                    read_only_hint: spec.annotations.read_only_hint,
                    destructive_hint: spec.annotations.destructive_hint,
                    idempotent_hint: spec.annotations.idempotent_hint,
                    open_world_hint: spec.annotations.open_world_hint,
                }),
            })
            .collect()
    }

    /// Dispatch an MCP `tools/call` request through read-only, alert, and budget middleware.
    pub async fn dispatch(
        state: SharedState,
        tool_name: &str,
        arguments: Option<Value>,
    ) -> std::result::Result<CallToolResult, JsonRpcError> {
        let canonical_name = match tool_name {
            "chronos_replace_symbol_body" => "chronos_edit_symbol",
            "chronos_rename_symbol" | "chronos_safe_delete" => "chronos_refactor_symbol",
            other => other,
        };

        let Some(spec) = ToolRegistry::find(canonical_name) else {
            warn!("Unknown tool called: {}", tool_name);
            return Err(JsonRpcError {
                code: -32601,
                message: format!("Tool not found: {}", tool_name),
                data: None,
            });
        };

        // Inject default operation/action when invoked via Serena compatibility aliases
        let normalized_args = match tool_name {
            "chronos_replace_symbol_body" => Some(inject_default_arg(arguments, "operation", "replace_body")),
            "chronos_rename_symbol" => Some(inject_default_arg(arguments, "action", "rename")),
            "chronos_safe_delete" => Some(inject_default_arg(arguments, "action", "safe_delete")),
            _ => arguments,
        };

        let readonly = {
            let st = state.read().await;
            st.readonly
        };

        let max_chars = resolve_max_answer_chars(normalized_args.as_ref());

        let dry_run = match normalized_args.as_ref().and_then(|a| a.get("dry_run")) {
            None => canonical_name == "chronos_apply_plan",
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                let msg = "Invalid parameter 'dry_run': expected boolean.".to_string();
                let err = if canonical_name == "chronos_apply_plan" {
                    let plan_id = normalized_args
                        .as_ref()
                        .and_then(|a| a.get("plan_id"))
                        .and_then(Value::as_str);
                    tools::apply_plan::rejected_call_result(
                        plan_id, true, "standard", msg, max_chars,
                    )
                } else {
                    CallToolResult::error(msg)
                };
                return Ok(err);
            }
        };
        let refactor_action = normalized_args
            .as_ref()
            .and_then(|a| a.get("action"))
            .and_then(|v| v.as_str())
            .unwrap_or("preview_usages");

        let readonly_allowed = spec.readonly
            || (canonical_name == "chronos_apply_plan" && dry_run)
            || (canonical_name == "chronos_refactor_symbol"
                && (refactor_action == "preview_usages" || dry_run));

        if readonly && !readonly_allowed {
            let msg = format!(
                "Security: tool '{}' is disabled in --readonly mode.",
                tool_name
            );
            let err = if canonical_name == "chronos_apply_plan" {
                let plan_id = normalized_args
                    .as_ref()
                    .and_then(|a| a.get("plan_id"))
                    .and_then(Value::as_str);
                let qg = normalized_args
                    .as_ref()
                    .and_then(|a| a.get("quality_gate"))
                    .and_then(Value::as_str)
                    .unwrap_or("standard");
                tools::apply_plan::rejected_call_result(plan_id, dry_run, qg, msg, max_chars)
            } else {
                CallToolResult::error(msg)
            };
            return Ok(err);
        }

        let mut result = match canonical_name {
            "chronos_analyze_file" => tools::handle_analyze_file(state.clone(), normalized_args).await,
            "chronos_query_hotspots" => tools::handle_query_hotspots(state.clone(), normalized_args).await,
            "chronos_blast_radius" => tools::handle_blast_radius(state.clone(), normalized_args).await,
            "chronos_mutation_gate" => tools::handle_mutation_gate(state.clone(), normalized_args).await,
            "chronos_contract_status" => tools::handle_contract_status(state.clone(), normalized_args).await,
            "chronos_query_graph" => tools::handle_query_graph(state.clone(), normalized_args).await,
            "chronos_search_graph" => tools::handle_search_graph(state.clone(), normalized_args).await,
            "chronos_get_snippet" => tools::handle_get_snippet(state.clone(), normalized_args).await,
            "chronos_get_architecture" => tools::handle_get_architecture(state.clone(), normalized_args).await,
            "chronos_hydrate_telemetry" => tools::handle_hydrate_telemetry(state.clone(), normalized_args).await,
            "chronos_generate_agents_md" => tools::handle_generate_agents_md(state.clone(), normalized_args).await,
            "chronos_explore" => tools::handle_explore(state.clone(), normalized_args).await,
            "chronos_edit_symbol" => tools::handle_edit_symbol(state.clone(), normalized_args).await,
            "chronos_refactor_symbol" => tools::handle_refactor_symbol(state.clone(), normalized_args).await,
            "chronos_apply_plan" => tools::handle_apply_plan(state.clone(), normalized_args, max_chars).await,
            _ => {
                return Err(JsonRpcError {
                    code: -32601,
                    message: format!("Tool not found: {}", tool_name),
                    data: None,
                });
            }
        };

        // Pre-Tool / Post-Call Contract Alert Gate: attach any pending breaking-change alerts
        // detected by background watcher / previous edits onto `_meta.contract_alerts`.
        if tool_name != "chronos_contract_status" {
            let alerts = {
                let st = state.read().await;
                st.contracts.drain_pending_alerts().await
            };
            if !alerts.is_empty() {
                let alert_summaries: Vec<String> = alerts
                    .iter()
                    .map(|a| a.notification_message.clone())
                    .collect();
                let mut meta_obj = match result.meta.take() {
                    Some(Value::Object(m)) => m,
                    _ => serde_json::Map::new(),
                };
                meta_obj.insert("contract_alerts".to_string(), json!(alert_summaries));
                result.meta = Some(Value::Object(meta_obj));

                if let Some(first_item) = result.content.first_mut() {
                    merge_contract_alerts_into_text(&mut first_item.text, &alert_summaries);
                }
            }
        }

        // Apply universal `max_answer_chars` character budget (JSON-safe for `chronos_apply_plan`)
        if let Some(limit) = max_chars {
            for item in &mut result.content {
                if item.text.chars().count() > limit {
                    item.text = if canonical_name == "chronos_apply_plan" {
                        tools::apply_plan::compact_truncated_json(&item.text, limit)
                    } else {
                        truncate_to_budget(&item.text, limit)
                    };
                }
            }
        }

        Ok(result)
    }
}

fn inject_default_arg(args: Option<Value>, key: &str, value: &str) -> Value {
    let mut map = match args {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    if !map.contains_key(key) {
        map.insert(key.to_string(), Value::String(value.to_string()));
    }
    Value::Object(map)
}

fn merge_contract_alerts_into_text(text: &mut String, alert_summaries: &[String]) {
    if let Ok(mut parsed) = serde_json::from_str::<Value>(text) {
        if let Some(obj) = parsed.as_object_mut() {
            let meta_entry = obj.entry("_meta".to_string()).or_insert_with(|| json!({}));
            if let Some(inner_meta) = meta_entry.as_object_mut() {
                inner_meta.insert("contract_alerts".to_string(), json!(alert_summaries));
            } else {
                *meta_entry = json!({ "contract_alerts": alert_summaries });
            }
            if let Ok(reencoded) = serde_json::to_string_pretty(&parsed) {
                *text = reencoded;
                return;
            }
        }
    }
    let banner = format!(
        "\n\n⚠️ **CONTRACT ALERTS ({}):**\n{}",
        alert_summaries.len(),
        alert_summaries.join("\n")
    );
    text.push_str(&banner);
}

#[cfg(test)]
#[path = "registry_tests.rs"]
mod tests;

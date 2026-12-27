//! # `chronos_apply_plan` MCP Tool Handler (15th MCP Tool)
//!
//! Dispatches transactional multi-file symbolic edit plans through `WorkspaceSession::apply_plan`
//! with strict schema/enum validation, `DEFAULT_MAX_FILES` cold-start indexing, `rea-tool-design`
//! provenance/coverage metadata, and headroom-reserved JSON-safe `max_answer_chars` budgeting.

use crate::protocol::CallToolResult;
use crate::state::SharedState;
use chronos_core::ast::plan::{
    ApplyPlanOutcome, FileDiffSummary, PatchOperation, PatchPlanRequest, PlanOperationKind,
    MAX_OP_BYTES, MAX_PLAN_OPS, MAX_TOTAL_BYTES,
};
use chronos_core::blast_radius::CoverageReport;
use chronos_core::indexer::DEFAULT_MAX_FILES;
use chronos_core::quality_gate::QualityGateMode;
use serde_json::{json, Map, Value};
use std::path::PathBuf;

const PROVENANCE_SOURCE: &str = "chronos-apply-plan";

pub async fn handle_apply_plan(
    state: SharedState,
    params: Option<Value>,
    max_chars: Option<usize>,
) -> CallToolResult {
    let parsed = match parse_plan_request(params.as_ref()) {
        Ok(p) => p,
        Err((plan_id, dry_run, quality_gate, msg)) => {
            return rejected_call_result(plan_id.as_deref(), dry_run, quality_gate, msg, max_chars);
        }
    };

    // Ensure workspace graph is indexed on cold start with full DEFAULT_MAX_FILES ceiling.
    {
        let needs_index = {
            let st = state.read().await;
            st.session.graph.node_count() == 0
        };
        if needs_index {
            let mut st = state.write().await;
            if st.session.graph.node_count() == 0 {
                if let Err(e) = st.session.ensure_indexed(None, DEFAULT_MAX_FILES) {
                    return rejected_call_result(
                        parsed.plan_id.as_deref(),
                        parsed.request.dry_run,
                        parsed.quality_gate_label,
                        format!("Workspace indexing failed: {e}"),
                        max_chars,
                    );
                }
            }
        }
    }

    let (outcome_res, coverage, graph_unknowns) = {
        let mut st = state.write().await;
        let res = st.session.apply_plan(&parsed.request);
        let (cov, unknowns, _uncertainty) = CoverageReport::from_graph(&st.session.graph);
        (res, cov, unknowns)
    };

    match outcome_res {
        Ok(outcome) => {
            let is_error = outcome.is_error;
            let text = render_outcome_envelope(
                outcome,
                parsed.plan_id,
                parsed.quality_gate_label,
                parsed.detail_complete,
                coverage,
                graph_unknowns,
                max_chars,
            );
            if is_error {
                CallToolResult::error(text)
            } else {
                CallToolResult::text(text)
            }
        }
        Err(e) => rejected_call_result(
            parsed.plan_id.as_deref(),
            parsed.request.dry_run,
            parsed.quality_gate_label,
            format!("chronos_apply_plan failed: {e}"),
            max_chars,
        ),
    }
}

struct ParsedPlanInput {
    request: PatchPlanRequest,
    plan_id: Option<String>,
    quality_gate_label: &'static str,
    detail_complete: bool,
}

type ParseErr = (Option<String>, bool, &'static str, String);

fn parse_plan_request(params: Option<&Value>) -> std::result::Result<ParsedPlanInput, ParseErr> {
    let map = match params.and_then(Value::as_object) {
        Some(m) => m,
        None => {
            return Err((
                None,
                true,
                "standard",
                "Missing required object arguments containing 'operations'.".to_string(),
            ));
        }
    };

    let plan_id = match map.get("plan_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err((
                None,
                true,
                "standard",
                "Invalid parameter 'plan_id': expected string or null.".to_string(),
            ));
        }
    };

    let dry_run = match map.get("dry_run") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err((
                plan_id,
                true,
                "standard",
                "Invalid parameter 'dry_run': expected boolean.".to_string(),
            ));
        }
    };

    let (quality_gate, quality_gate_label) = match map.get("quality_gate") {
        None => (QualityGateMode::Standard, "standard"),
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "standard" => (QualityGateMode::Standard, "standard"),
            "strict" => (QualityGateMode::Strict, "strict"),
            "advisory" => (QualityGateMode::Advisory, "advisory"),
            other => {
                return Err((
                    plan_id,
                    dry_run,
                    "standard",
                    format!(
                        "Invalid parameter 'quality_gate' ('{other}'): expected standard, strict, or advisory."
                    ),
                ));
            }
        },
        Some(_) => {
            return Err((
                plan_id,
                dry_run,
                "standard",
                "Invalid parameter 'quality_gate': expected string.".to_string(),
            ));
        }
    };

    let force = match map.get("force") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => {
            return Err((
                plan_id,
                dry_run,
                quality_gate_label,
                "Invalid parameter 'force': expected boolean.".to_string(),
            ));
        }
    };

    let detail_complete = match map.get("detail") {
        None => false,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "summary" => false,
            "complete" => true,
            other => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!("Invalid parameter 'detail' ('{other}'): expected summary or complete."),
                ));
            }
        },
        Some(_) => {
            return Err((
                plan_id,
                dry_run,
                quality_gate_label,
                "Invalid parameter 'detail': expected string.".to_string(),
            ));
        }
    };

    let ops_arr = match map.get("operations").and_then(Value::as_array) {
        Some(arr) if !arr.is_empty() => arr,
        Some(_) => {
            return Err((
                plan_id,
                dry_run,
                quality_gate_label,
                "Invalid parameter 'operations': must contain at least 1 edit operation.".to_string(),
            ));
        }
        None => {
            return Err((
                plan_id,
                dry_run,
                quality_gate_label,
                "Missing or invalid required parameter 'operations': expected non-empty array.".to_string(),
            ));
        }
    };

    if ops_arr.len() > MAX_PLAN_OPS {
        return Err((
            plan_id,
            dry_run,
            quality_gate_label,
            format!(
                "Plan exceeds MAX_PLAN_OPS ({} > {}). Split into smaller atomic plans.",
                ops_arr.len(),
                MAX_PLAN_OPS
            ),
        ));
    }

    let mut operations = Vec::with_capacity(ops_arr.len());
    let mut total_bytes: usize = 0;

    for (idx, item) in ops_arr.iter().enumerate() {
        let obj = match item.as_object() {
            Some(o) => o,
            None => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!("operations[{idx}] must be an object."),
                ));
            }
        };

        let file = match obj.get("file").and_then(Value::as_str) {
            Some(f) if !f.trim().is_empty() => PathBuf::from(f.trim()),
            _ => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!("operations[{idx}].file must be a non-empty string."),
                ));
            }
        };

        let op_raw = match obj.get("operation").and_then(Value::as_str) {
            Some(s) => s.trim(),
            None => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!("operations[{idx}].operation must be a string."),
                ));
            }
        };
        let operation = match op_raw {
            "replace_body" => PlanOperationKind::ReplaceBody,
            "insert_before" => PlanOperationKind::InsertBefore,
            "insert_after" => PlanOperationKind::InsertAfter,
            "delete_symbol" => PlanOperationKind::DeleteSymbol,
            "create_file" => PlanOperationKind::CreateFile,
            other => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!(
                        "operations[{idx}].operation ('{other}') is invalid: expected replace_body, insert_before, insert_after, delete_symbol, or create_file."
                    ),
                ));
            }
        };

        let symbol = match obj.get("symbol") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(_) => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!("operations[{idx}].symbol must be a non-empty string or null."),
                ));
            }
        };

        let new_code = match obj.get("new_code") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                if s.len() > MAX_OP_BYTES {
                    return Err((
                        plan_id,
                        dry_run,
                        quality_gate_label,
                        format!(
                            "operations[{idx}].new_code exceeds MAX_OP_BYTES ({} > {}).",
                            s.len(),
                            MAX_OP_BYTES
                        ),
                    ));
                }
                total_bytes = total_bytes.saturating_add(s.len());
                if total_bytes > MAX_TOTAL_BYTES {
                    return Err((
                        plan_id,
                        dry_run,
                        quality_gate_label,
                        format!(
                            "Total plan new_code size exceeds MAX_TOTAL_BYTES ({total_bytes} > {MAX_TOTAL_BYTES})."
                        ),
                    ));
                }
                Some(s.clone())
            }
            Some(_) => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!("operations[{idx}].new_code must be a string or null."),
                ));
            }
        };

        let verify_hash = match obj.get("verify_hash") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
            Some(_) => {
                return Err((
                    plan_id,
                    dry_run,
                    quality_gate_label,
                    format!("operations[{idx}].verify_hash must be a non-empty string or null."),
                ));
            }
        };

        operations.push(PatchOperation {
            file,
            operation,
            symbol,
            new_code,
            verify_hash,
        });
    }

    Ok(ParsedPlanInput {
        request: PatchPlanRequest {
            operations,
            dry_run,
            force,
            quality_gate,
        },
        plan_id,
        quality_gate_label,
        detail_complete,
    })
}

pub(crate) fn rejected_call_result(
    plan_id: Option<&str>,
    dry_run: bool,
    quality_gate: &str,
    message: String,
    max_chars: Option<usize>,
) -> CallToolResult {
    let envelope = json!({
        "status": "rejected",
        "is_error": true,
        "plan_id": plan_id,
        "dry_run": dry_run,
        "quality_gate": quality_gate,
        "summary": message,
        "diffs": [],
        "diff_budget": {
            "max_answer_chars": max_chars,
            "target_budget_chars": max_chars.map(target_budget_for_limit),
            "headroom_chars": max_chars.map(headroom_for_limit),
            "total_diff_chars": 0,
            "included_diff_chars": 0,
            "diffs_total": 0,
            "diffs_included": 0,
            "truncated": false
        },
        "combined_blast_radius": {
            "touched_symbols": [],
            "impacted_callers": [],
            "verification_surfaces": []
        },
        "quality_delta": {
            "mode": quality_gate,
            "is_syntax_blocked": false,
            "blocked": [],
            "warnings": [],
            "infos": []
        },
        "verification_surfaces": [],
        "rollback_report": Value::Null,
        "coverage": Value::Null,
        "residual_unknowns": [],
        "_meta": base_meta(),
    });
    CallToolResult::error(budget_serialized_envelope(envelope, Vec::new(), max_chars, false))
}

fn base_meta() -> Value {
    json!({
        "provenance": {
            "untrusted_content": true,
            "source": PROVENANCE_SOURCE
        },
        "contract_alerts": []
    })
}

fn headroom_for_limit(limit: usize) -> usize {
    if limit >= 8_000 {
        4_000
    } else {
        limit / 4
    }
}

fn target_budget_for_limit(limit: usize) -> usize {
    limit.saturating_sub(headroom_for_limit(limit)).max(limit.min(128))
}

fn render_outcome_envelope(
    outcome: ApplyPlanOutcome,
    plan_id: Option<String>,
    quality_gate: &'static str,
    detail_complete: bool,
    coverage: CoverageReport,
    mut residual_unknowns: Vec<String>,
    max_chars: Option<usize>,
) -> String {
    for u in outcome.quality_report.residual_unknowns {
        if !residual_unknowns.contains(&u) {
            residual_unknowns.push(u);
        }
    }

    let verification_surfaces = outcome
        .quality_report
        .combined_blast_radius
        .verification_surfaces
        .clone();
    let mut env = Map::new();
    env.insert("status".into(), json!(outcome.status));
    env.insert("is_error".into(), json!(outcome.is_error));
    env.insert("plan_id".into(), json!(plan_id));
    env.insert("dry_run".into(), json!(outcome.dry_run));
    env.insert("quality_gate".into(), json!(quality_gate));
    env.insert("summary".into(), json!(outcome.summary));
    env.insert("diffs".into(), json!([]));
    env.insert("diff_budget".into(), json!({}));
    env.insert(
        "combined_blast_radius".into(),
        json!(outcome.quality_report.combined_blast_radius),
    );
    env.insert(
        "quality_delta".into(),
        json!({
            "mode": outcome.quality_report.mode,
            "is_syntax_blocked": outcome.quality_report.is_syntax_blocked,
            "blocked": outcome.quality_report.blocked,
            "warnings": outcome.quality_report.warnings,
            "infos": outcome.quality_report.infos,
        }),
    );
    env.insert("verification_surfaces".into(), json!(verification_surfaces));
    env.insert("rollback_report".into(), json!(outcome.rollback));
    env.insert("coverage".into(), json!(coverage));
    env.insert("residual_unknowns".into(), json!(residual_unknowns));
    if !outcome.hash_mismatches.is_empty() {
        env.insert("hash_mismatches".into(), json!(outcome.hash_mismatches));
    }
    if !outcome.rejection_reasons.is_empty() {
        env.insert("rejection_reasons".into(), json!(outcome.rejection_reasons));
    }
    env.insert("_meta".into(), base_meta());

    budget_serialized_envelope(
        Value::Object(env),
        outcome.unified_diffs,
        max_chars,
        detail_complete,
    )
}

fn serialize_json(v: &Value, pretty: bool) -> String {
    if pretty {
        serde_json::to_string_pretty(v).unwrap_or_else(|_| "{}".to_string())
    } else {
        serde_json::to_string(v).unwrap_or_else(|_| "{}".to_string())
    }
}

fn diff_budget_obj(
    max_chars: Option<usize>,
    total_diff_chars: usize,
    included_diff_chars: usize,
    diffs_total: usize,
    diffs_included: usize,
    truncated: bool,
) -> Value {
    json!({
        "max_answer_chars": max_chars,
        "target_budget_chars": max_chars.map(target_budget_for_limit),
        "headroom_chars": max_chars.map(headroom_for_limit),
        "total_diff_chars": total_diff_chars,
        "included_diff_chars": included_diff_chars,
        "diffs_total": diffs_total,
        "diffs_included": diffs_included,
        "truncated": truncated
    })
}

fn slice_utf8_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((byte_idx, _)) => &s[..byte_idx],
        None => s,
    }
}

fn budget_serialized_envelope(
    mut env: Value,
    diffs: Vec<FileDiffSummary>,
    max_chars: Option<usize>,
    _detail_complete: bool,
) -> String {
    let diffs_total = diffs.len();
    let total_diff_chars: usize = diffs.iter().map(|d| d.unified_diff.chars().count()).sum();
    let full_diffs: Vec<Value> = diffs
        .iter()
        .map(|d| {
            json!({
                "file": d.file,
                "created": d.created,
                "new_file_hash": d.new_file_hash,
                "unified_diff": d.unified_diff,
            })
        })
        .collect();

    if let Some(obj) = env.as_object_mut() {
        obj.insert("diffs".into(), Value::Array(full_diffs));
        obj.insert(
            "diff_budget".into(),
            diff_budget_obj(max_chars, total_diff_chars, total_diff_chars, diffs_total, diffs_total, false),
        );
    }

    let Some(limit) = max_chars else {
        return serialize_json(&env, true);
    };
    let target = target_budget_for_limit(limit);

    let full_pretty = serialize_json(&env, true);
    if full_pretty.chars().count() < target {
        return full_pretty;
    }

    // Step 1: progressively trim unified_diff bodies while preserving per-file metadata.
    let marker = "\n... [diff truncated]";
    for &pretty in &[true, false] {
        let mut kept = Vec::new();
        let mut included_chars = 0usize;
        if let Some(obj) = env.as_object_mut() {
            obj.insert("diffs".into(), json!([]));
            obj.insert(
                "diff_budget".into(),
                diff_budget_obj(max_chars, total_diff_chars, 0, diffs_total, 0, true),
            );
        }
        let base_len = serialize_json(&env, pretty).chars().count();
        let mut remaining = target.saturating_sub(base_len + 64);

        for d in &diffs {
            let meta_only = json!({
                "file": d.file,
                "created": d.created,
                "new_file_hash": d.new_file_hash,
                "unified_diff": "",
            });
            let meta_cost = serialize_json(&meta_only, pretty).chars().count() + 16;
            if remaining < meta_cost {
                break;
            }
            let avail_for_diff = remaining.saturating_sub(meta_cost);
            let raw_chars = d.unified_diff.chars().count();
            let text = if raw_chars <= avail_for_diff {
                included_chars += raw_chars;
                d.unified_diff.clone()
            } else if avail_for_diff > marker.len() + 24 {
                let keep_n = avail_for_diff - marker.len() - 4;
                included_chars += keep_n;
                format!("{}{}", slice_utf8_chars(&d.unified_diff, keep_n), marker)
            } else {
                String::new()
            };
            let entry = json!({
                "file": d.file,
                "created": d.created,
                "new_file_hash": d.new_file_hash,
                "unified_diff": text,
            });
            let entry_cost = serialize_json(&entry, pretty).chars().count() + 8;
            remaining = remaining.saturating_sub(entry_cost);
            kept.push(entry);
        }

        let included_count = kept.len();
        if let Some(obj) = env.as_object_mut() {
            obj.insert("diffs".into(), Value::Array(kept));
            obj.insert(
                "diff_budget".into(),
                diff_budget_obj(max_chars, total_diff_chars, included_chars, diffs_total, included_count, true),
            );
        }
        let out = serialize_json(&env, pretty);
        if out.chars().count() < target {
            return out;
        }
    }

    // Step 2: drop diffs & trim optional verbose sections in compact JSON.
    if let Some(obj) = env.as_object_mut() {
        obj.insert("diffs".into(), json!([]));
        obj.insert(
            "diff_budget".into(),
            diff_budget_obj(max_chars, total_diff_chars, 0, diffs_total, 0, true),
        );
    }
    for key in ["residual_unknowns", "verification_surfaces", "coverage", "hash_mismatches"] {
        let out = serialize_json(&env, false);
        if out.chars().count() < target {
            return out;
        }
        if let Some(obj) = env.as_object_mut() {
            if key == "coverage" {
                obj.insert(key.into(), Value::Null);
            } else {
                obj.insert(key.into(), json!([]));
            }
        }
    }
    for bucket in ["infos", "warnings", "blocked"] {
        let out = serialize_json(&env, false);
        if out.chars().count() < target {
            return out;
        }
        if let Some(qd) = env.get_mut("quality_delta").and_then(Value::as_object_mut) {
            qd.insert(bucket.into(), json!([]));
        }
    }
    let compact = serialize_json(&env, false);
    if compact.chars().count() < target {
        return compact;
    }

    // Step 3: ultra-compact valid JSON fallback for tiny budgets.
    compact_truncated_json(&compact, target.max(limit.min(18)))
}

/// Produce a guaranteed-valid compact truncated JSON envelope fitting within `limit` chars.
pub(crate) fn compact_truncated_json(text: &str, limit: usize) -> String {
    let parsed: Option<Value> = serde_json::from_str(text).ok();
    let status = parsed
        .as_ref()
        .and_then(|v| v.get("status"))
        .cloned()
        .unwrap_or_else(|| json!("rejected"));
    let is_error = parsed
        .as_ref()
        .and_then(|v| v.get("is_error"))
        .cloned()
        .unwrap_or(Value::Bool(false));
    let plan_id = parsed
        .as_ref()
        .and_then(|v| v.get("plan_id"))
        .cloned()
        .unwrap_or(Value::Null);
    let summary_full = parsed
        .as_ref()
        .and_then(|v| v.get("summary"))
        .and_then(Value::as_str)
        .unwrap_or("Truncated to max_answer_chars budget");
    let meta_full = parsed
        .as_ref()
        .and_then(|v| v.get("_meta"))
        .cloned()
        .unwrap_or_else(base_meta);

    let meta_no_alerts = json!({
        "provenance": meta_full.get("provenance").cloned().unwrap_or_else(|| base_meta()["provenance"].clone())
    });
    for meta in [meta_full, meta_no_alerts, json!({})] {
        for sum in [
            slice_utf8_chars(summary_full, 80).to_string(),
            slice_utf8_chars(summary_full, 24).to_string(),
            "Truncated".to_string(),
            String::new(),
        ] {
            let candidate = serde_json::to_string(&json!({
                "status": status,
                "is_error": is_error,
                "plan_id": plan_id,
                "summary": sum,
                "diff_budget": { "truncated": true },
                "_meta": meta,
            }))
            .unwrap_or_default();
            if candidate.chars().count() <= limit {
                return candidate;
            }
        }
    }

    let minimal = serde_json::to_string(&json!({
        "status": status,
        "diff_budget": { "truncated": true },
    }))
    .unwrap_or_default();
    if minimal.chars().count() <= limit {
        minimal
    } else {
        r#"{"truncated":true}"#.to_string()
    }
}

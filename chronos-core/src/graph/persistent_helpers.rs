//! # Persistence Row Mappers, Hasher & Read-Only Cypher Validator
//!
//! Extracted from `persistent.rs` to keep the KuzuDB repository cohesive and `< 850` LOC (ADR-005).

use anyhow::{Context, Result};
use std::path::Path;
use tracing::warn;

use crate::graph::schema::{
    ChronosNode, NodeId, NodeKind, SourceLocation, StaticHeuristics, TelemetrySnapshot,
};

/// Compute the 64-bit `xxHash64` hex digest of a file's raw bytes.
pub fn compute_file_xxhash64(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)
        .with_context(|| format!("Failed to read file for xxHash64: {}", path.display()))?;
    let digest = xxhash_rust::xxh64::xxh64(&bytes, 0);
    Ok(format!("{digest:016x}"))
}

/// Validate that a Cypher query is strictly read-only (`MATCH ... RETURN ...`).
///
/// Strips string literals before scanning word tokens so string filters like
/// `WHERE n.name = 'deleteUser'` are allowed while `DELETE n` or `COPY` are rejected.
pub fn validate_readonly_cypher(query: &str) -> Result<()> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Err(anyhow::anyhow!("Cypher query cannot be empty"));
    }

    // Strip single-quoted and double-quoted string contents so literals like 'delete_user' don't false-positive
    let mut stripped = String::with_capacity(trimmed.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut prev_backslash = false;

    for ch in trimmed.chars() {
        if prev_backslash {
            prev_backslash = false;
            continue;
        }
        if ch == '\\' && (in_single || in_double) {
            prev_backslash = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            stripped.push(' ');
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            stripped.push(' ');
            continue;
        }
        if !in_single && !in_double {
            stripped.push(ch);
        }
    }

    if in_single || in_double {
        return Err(anyhow::anyhow!("Unterminated string literal in Cypher query"));
    }

    // Disallow multiple statements separated by `;` (except trailing semicolon)
    let without_trailing_semi = stripped.trim().trim_end_matches(';');
    if without_trailing_semi.contains(';') {
        return Err(anyhow::anyhow!(
            "Multiple Cypher statements separated by ';' are not allowed in read-only mode"
        ));
    }

    let forbidden = [
        "CREATE",
        "MERGE",
        "SET",
        "DELETE",
        "DETACH",
        "REMOVE",
        "DROP",
        "ALTER",
        "COPY",
        "LOAD",
        "INSTALL",
        "EXPORT",
        "IMPORT",
        "ATTACH",
        "CALL",
        "BEGIN",
        "COMMIT",
        "ROLLBACK",
    ];

    let mut has_read_clause = false;
    for token in without_trailing_semi.split(|c: char| !c.is_alphanumeric() && c != '_') {
        if token.is_empty() {
            continue;
        }
        let upper = token.to_ascii_uppercase();
        if forbidden.contains(&upper.as_str()) {
            return Err(anyhow::anyhow!(
                "Forbidden Cypher keyword '{}' in read-only query mode",
                upper
            ));
        }
        if matches!(upper.as_str(), "MATCH" | "RETURN" | "UNWIND") {
            has_read_clause = true;
        }
    }

    if !has_read_clause {
        return Err(anyhow::anyhow!(
            "Read-only Cypher query must contain a MATCH or RETURN clause"
        ));
    }

    Ok(())
}

pub(super) fn row_to_chronos_node(row: &[kuzu::Value]) -> Option<ChronosNode> {
    let id_str = get_string(row, 0).unwrap_or_default();
    let name = get_string(row, 1).unwrap_or_default();
    if id_str.is_empty() || name.is_empty() {
        warn!("KuzuDB: skipping row with empty id/name");
        return None;
    }

    let kind_str = get_string(row, 2).unwrap_or_default();
    let file_str = get_string(row, 3).unwrap_or_default();
    let start_ln = get_i64(row, 4).unwrap_or(0) as usize;
    let cog_load = get_f64(row, 5).unwrap_or(0.0) as f32;
    let cyclo = get_i64(row, 6).unwrap_or(0) as u32;
    let fan_in = get_i64(row, 7).unwrap_or(0) as u32;
    let fan_out = get_i64(row, 8).unwrap_or(0) as u32;
    let params = get_i64(row, 9).unwrap_or(0) as u32;
    let sloc = get_i64(row, 10).unwrap_or(0) as u32;
    let hydrated = get_bool(row, 11).unwrap_or(false);
    let p50 = get_f64(row, 12).unwrap_or(0.0);
    let p99 = get_f64(row, 13).unwrap_or(0.0);
    let inv_cnt = get_i64(row, 14).unwrap_or(0) as u64;
    let cpu_pct = get_f64(row, 15).unwrap_or(0.0) as f32;
    let is_hot = get_bool(row, 16).unwrap_or(false);
    let is_bott = get_bool(row, 17).unwrap_or(false);
    let end_ln = get_i64(row, 18)
        .unwrap_or(start_ln as i64)
        .max(start_ln as i64) as usize;
    let loop_cnt = get_i64(row, 19).unwrap_or(0) as u32;
    let loop_dep = get_i64(row, 20).unwrap_or(0) as u32;
    let trans_dep = get_i64(row, 21).unwrap_or(0) as u32;
    let lin_scan = get_i64(row, 22).unwrap_or(0) as u32;
    let alloc_lp = get_i64(row, 23).unwrap_or(0) as u32;
    let is_rec = get_bool(row, 24).unwrap_or(false);
    let qname = get_string(row, 25).unwrap_or_default();
    let csig_raw = get_string(row, 26).unwrap_or_default();
    let start_b = get_i64(row, 27).unwrap_or(0).max(0) as usize;
    let end_b = get_i64(row, 28).unwrap_or(0).max(0) as usize;

    let telemetry = if hydrated {
        Some(TelemetrySnapshot {
            captured_at: chrono::Utc::now(),
            exec_time_ms_p50: p50,
            exec_time_ms_p95: p99,
            exec_time_ms_p99: p99,
            alloc_delta_kb: 0.0,
            invocation_count: inv_cnt,
            is_hot_path: is_hot,
            cpu_percent_self: cpu_pct,
            is_bottleneck: is_bott,
            bottleneck_reason: None,
        })
    } else {
        None
    };

    Some(ChronosNode {
        id: NodeId(id_str),
        kind: parse_node_kind(&kind_str),
        name,
        qualified_name: qname,
        location: SourceLocation {
            file: std::path::PathBuf::from(&file_str),
            start_line: start_ln,
            start_col: 0,
            end_line: end_ln,
            end_col: 0,
            start_byte: start_b,
            end_byte: end_b,
        },
        heuristics: StaticHeuristics {
            cyclomatic_complexity: cyclo,
            fan_in,
            fan_out,
            param_count: params,
            sloc,
            cognitive_load_score: cog_load,
            loop_count: loop_cnt,
            loop_depth: loop_dep,
            transitive_loop_depth: trans_dep,
            linear_scan_in_loop: lin_scan,
            alloc_in_loop: alloc_lp,
            is_recursive: is_rec,
        },
        telemetry,
        contract_signature: if csig_raw.is_empty() {
            None
        } else {
            Some(csig_raw)
        },
        contract_mutated: false,
        scip_symbol: None,
    })
}

pub(super) fn kuzu_value_to_json(val: &kuzu::Value) -> serde_json::Value {
    match val {
        kuzu::Value::Null(_) => serde_json::Value::Null,
        kuzu::Value::Bool(b) => serde_json::Value::Bool(*b),
        kuzu::Value::Int64(n) => serde_json::json!(*n),
        kuzu::Value::Int32(n) => serde_json::json!(*n),
        kuzu::Value::Int16(n) => serde_json::json!(*n),
        kuzu::Value::Int8(n) => serde_json::json!(*n),
        kuzu::Value::UInt64(n) => serde_json::json!(*n),
        kuzu::Value::UInt32(n) => serde_json::json!(*n),
        kuzu::Value::UInt16(n) => serde_json::json!(*n),
        kuzu::Value::UInt8(n) => serde_json::json!(*n),
        kuzu::Value::Double(d) => serde_json::json!(*d),
        kuzu::Value::Float(f) => serde_json::json!(*f),
        kuzu::Value::String(s) => serde_json::Value::String(s.clone()),
        other => serde_json::Value::String(other.to_string()),
    }
}

pub(super) fn get_string(row: &[kuzu::Value], idx: usize) -> Option<String> {
    row.get(idx).and_then(|v| {
        if let kuzu::Value::String(s) = v {
            Some(s.clone())
        } else {
            None
        }
    })
}

pub(super) fn get_i64(row: &[kuzu::Value], idx: usize) -> Option<i64> {
    row.get(idx).and_then(|v| match v {
        kuzu::Value::Int64(n) => Some(*n),
        kuzu::Value::Int32(n) => Some(*n as i64),
        _ => None,
    })
}

pub(super) fn get_f64(row: &[kuzu::Value], idx: usize) -> Option<f64> {
    row.get(idx).and_then(|v| match v {
        kuzu::Value::Double(n) => Some(*n),
        kuzu::Value::Float(n) => Some(*n as f64),
        _ => None,
    })
}

pub(super) fn get_bool(row: &[kuzu::Value], idx: usize) -> Option<bool> {
    row.get(idx).and_then(|v| {
        if let kuzu::Value::Bool(b) = v {
            Some(*b)
        } else {
            None
        }
    })
}

fn parse_node_kind(s: &str) -> NodeKind {
    match s {
        "Function" => NodeKind::Function,
        "Class" => NodeKind::Class,
        "ApiRoute" => NodeKind::ApiRoute,
        "TestCase" => NodeKind::TestCase,
        "TypeDefinition" => NodeKind::TypeDefinition,
        _ => NodeKind::File,
    }
}

//! # `chronos_query_graph` Tool Handler
//!
//! Executes a 7-layer sandboxed read-only SQLite SQL query against the embedded
//! 5D Knowledge Graph (`GraphStore`), offloading execution via `spawn_blocking`
//! after releasing the `RwLock` guard, and returning `rea-tool-design` `coverage`,
//! `residual_unknowns`, and `_meta.provenance`.

use crate::protocol::CallToolResult;
use crate::state::SharedState;
use chronos_core::{
    blast_radius::CoverageReport,
    graph::store::{validate_readonly_sql, QueryRequest},
};
use serde_json::{json, Value};

pub async fn handle_query_graph(state: SharedState, params: Option<Value>) -> CallToolResult {
    let query = match params
        .as_ref()
        .and_then(|p| p.get("query"))
        .and_then(|v| v.as_str())
    {
        Some(q) => q.to_string(),
        None => {
            return CallToolResult::error(
                "Missing required parameter 'query' (read-only SQLite SQL string)",
            );
        }
    };

    let max_rows = params
        .as_ref()
        .and_then(|p| p.get("max_rows"))
        .and_then(|v| v.as_u64())
        .map(|n| n as usize);

    // Layer 1 fast-fail validation before acquiring any workspace lock
    if let Err(e) = validate_readonly_sql(&query) {
        return CallToolResult::error(format!("SQL query rejected: {e}"));
    }

    // Prepare store handle (syncs ONLY when !readonly && dirty_gen != persisted_gen;
    // builds on-demand :memory: snapshot in --readonly when graph.db is absent) and
    // capture rea-tool-design coverage metadata, then release the RwLock before querying.
    let (store, coverage, residual_unknowns) = {
        let mut st = state.write().await;
        if st.session.graph.node_count() == 0 {
            let _ = st.session.ensure_indexed(None, 400);
        }
        let store = match st.session.prepare_query_store() {
            Ok(s) => s,
            Err(e) => {
                return CallToolResult::error(format!("SQLite graph store unavailable: {e}"));
            }
        };
        let (cov, unknowns, _uncertainty) = CoverageReport::from_graph(&st.session.graph);
        (store, cov, unknowns)
    };

    let req = QueryRequest::mcp(query.clone(), max_rows);
    let query_outcome = tokio::task::spawn_blocking(move || store.query_readonly(&req)).await;

    match query_outcome {
        Ok(Ok(res)) => {
            let mut unknowns = residual_unknowns;
            if res.in_memory_fallback {
                unknowns.push(
                    "Executed against an on-demand :memory: SQLite snapshot because no persisted .chronos/graph.db was active"
                        .to_string(),
                );
            }
            if res.truncated {
                unknowns.push(format!(
                    "Result set truncated at {} rows (narrow WHERE/LIMIT or raise max_rows up to 2000)",
                    res.rows.len()
                ));
            }
            let output = json!({
                "status": "ok",
                "dialect": "sql",
                "backend": res.backend,
                "in_memory_fallback": res.in_memory_fallback,
                "query": query,
                "columns": res.columns,
                "total_rows": res.total_rows,
                "returned_rows": res.rows.len(),
                "truncated": res.truncated,
                "elapsed_ms": res.elapsed_ms,
                "rows": res.rows,
                "coverage": coverage,
                "residual_unknowns": unknowns,
                "_meta": {
                    "provenance": {
                        "untrusted_content": true,
                        "source": "chronos-sqlite-sql"
                    }
                }
            });
            CallToolResult::text(serde_json::to_string_pretty(&output).unwrap_or_default())
        }
        Ok(Err(e)) => CallToolResult::error(format!("SQL execution error: {e}")),
        Err(join_err) => {
            CallToolResult::error(format!("SQL query worker failed: {join_err}"))
        }
    }
}

//! SQL statement templates, row/parameter codecs, and FTS5 query builders
//! extracted from `sqlite.rs` to keep both modules well below the ADR-005 LOC cap.

use super::{
    schema_ddl::{
        build_search_tokens, edge_kind_to_str, node_kind_to_str, str_to_edge_kind,
        str_to_node_kind, GRAPH_SCHEMA_VERSION,
    },
    FileDelta, FileHashRecord, FtsHit, TelemetryUpsertRow,
};
use crate::graph::{
    git_coupling::CoChangePair,
    schema::{
        ChronosEdge, ChronosNode, EdgeKind, EdgeProvenance, NodeCoverageSnapshot, NodeId,
        SourceLocation, StaticHeuristics, TelemetrySnapshot,
    },
};
use chrono::{DateTime, Utc};
use petgraph::algo::tarjan_scc;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;
use rusqlite::{params, CachedStatement, Row, Transaction};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub(super) const SELECT_NODES_SQL: &str = "\
SELECT id, name, qualified_name, kind, file, \
       start_line, start_col, end_line, end_col, start_byte, end_byte, \
       contract_signature, contract_mutated, scip_symbol, \
       cognitive_load, cyclomatic, fan_in, fan_out, param_count, sloc, \
       loop_count, loop_depth, transitive_loop_depth, linear_scan_in_loop, \
       alloc_in_loop, is_recursive, \
       is_hydrated, captured_at, exec_time_p50, exec_time_p95, exec_time_p99, \
       alloc_delta_kb, invocation_count, cpu_percent, is_hot_path, \
       is_bottleneck, bottleneck_reason, \
       line_coverage_pct, covered_lines, coverable_lines, branch_coverage_pct, coverage_hydrated \
FROM nodes ORDER BY seq ASC";

pub(super) const SELECT_EDGES_SQL: &str = "\
SELECT from_id, to_id, kind, provenance, call_site_line, \
       call_site_lines, call_loop_depth, coverage_traced \
FROM edges ORDER BY from_id, to_id, kind";

pub(super) const INSERT_NODE_SQL: &str = "\
INSERT INTO nodes ( \
    id, name, qualified_name, kind, file, \
    start_line, start_col, end_line, end_col, start_byte, end_byte, \
    contract_signature, contract_mutated, scip_symbol, search_tokens, \
    cognitive_load, cyclomatic, fan_in, fan_out, param_count, sloc, \
    loop_count, loop_depth, transitive_loop_depth, linear_scan_in_loop, \
    alloc_in_loop, is_recursive, \
    is_hydrated, captured_at, exec_time_p50, exec_time_p95, exec_time_p99, \
    alloc_delta_kb, invocation_count, cpu_percent, is_hot_path, \
    is_bottleneck, bottleneck_reason, \
    line_coverage_pct, covered_lines, coverable_lines, branch_coverage_pct, coverage_hydrated \
) VALUES ( \
    ?1, ?2, ?3, ?4, ?5, \
    ?6, ?7, ?8, ?9, ?10, ?11, \
    ?12, ?13, ?14, ?15, \
    ?16, ?17, ?18, ?19, ?20, ?21, \
    ?22, ?23, ?24, ?25, \
    ?26, ?27, \
    ?28, ?29, ?30, ?31, ?32, \
    ?33, ?34, ?35, ?36, \
    ?37, ?38, \
    ?39, ?40, ?41, ?42, ?43 \
) ON CONFLICT(id) DO UPDATE SET \
    name = excluded.name, qualified_name = excluded.qualified_name, \
    kind = excluded.kind, file = excluded.file, \
    start_line = excluded.start_line, start_col = excluded.start_col, \
    end_line = excluded.end_line, end_col = excluded.end_col, \
    start_byte = excluded.start_byte, end_byte = excluded.end_byte, \
    contract_signature = excluded.contract_signature, \
    contract_mutated = excluded.contract_mutated, \
    scip_symbol = COALESCE(excluded.scip_symbol, nodes.scip_symbol), \
    search_tokens = excluded.search_tokens, \
    cognitive_load = excluded.cognitive_load, cyclomatic = excluded.cyclomatic, \
    fan_in = excluded.fan_in, fan_out = excluded.fan_out, \
    param_count = excluded.param_count, sloc = excluded.sloc, \
    loop_count = excluded.loop_count, loop_depth = excluded.loop_depth, \
    transitive_loop_depth = excluded.transitive_loop_depth, \
    linear_scan_in_loop = excluded.linear_scan_in_loop, \
    alloc_in_loop = excluded.alloc_in_loop, is_recursive = excluded.is_recursive, \
    is_hydrated = excluded.is_hydrated, captured_at = excluded.captured_at, \
    exec_time_p50 = excluded.exec_time_p50, exec_time_p95 = excluded.exec_time_p95, \
    exec_time_p99 = excluded.exec_time_p99, alloc_delta_kb = excluded.alloc_delta_kb, \
    invocation_count = excluded.invocation_count, cpu_percent = excluded.cpu_percent, \
    is_hot_path = excluded.is_hot_path, is_bottleneck = excluded.is_bottleneck, \
    bottleneck_reason = excluded.bottleneck_reason, \
    line_coverage_pct = excluded.line_coverage_pct, \
    covered_lines = excluded.covered_lines, \
    coverable_lines = excluded.coverable_lines, \
    branch_coverage_pct = excluded.branch_coverage_pct, \
    coverage_hydrated = excluded.coverage_hydrated";

pub(super) const UPSERT_EDGE_GUARDED_SQL: &str = "\
INSERT INTO edges ( \
    from_id, to_id, kind, provenance, call_site_line, \
    call_site_lines, call_loop_depth, coverage_traced \
) \
SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8 \
WHERE EXISTS (SELECT 1 FROM nodes WHERE id = ?1) \
  AND EXISTS (SELECT 1 FROM nodes WHERE id = ?2) \
ON CONFLICT(from_id, to_id, kind) DO UPDATE SET \
    provenance = CASE \
        WHEN excluded.provenance = 'lsp' OR edges.provenance = 'lsp' THEN 'lsp' \
        WHEN excluded.provenance = 'scip' OR edges.provenance = 'scip' THEN 'scip' \
        ELSE 'ast' \
    END, \
    call_site_line = COALESCE(MIN(edges.call_site_line, excluded.call_site_line), excluded.call_site_line, edges.call_site_line), \
    call_site_lines = excluded.call_site_lines, \
    call_loop_depth = MAX(edges.call_loop_depth, excluded.call_loop_depth), \
    coverage_traced = MAX(edges.coverage_traced, excluded.coverage_traced)";

pub(super) const UPSERT_FILE_HASH_SQL: &str = "\
INSERT OR REPLACE INTO file_hashes (file, xxhash64, byte_len, mtime_ns, indexed_at) \
VALUES (?1, ?2, ?3, ?4, ?5)";

pub(super) const UPSERT_CO_CHANGE_SQL: &str = "\
INSERT OR REPLACE INTO co_changes (file_a, file_b, shared_commits, confidence_pct) \
VALUES (?1, ?2, ?3, ?4)";

pub(super) const UPSERT_TELEMETRY_SQL: &str = "\
UPDATE nodes SET \
    is_hydrated = 1, captured_at = ?2, exec_time_p50 = ?3, \
    exec_time_p95 = ?4, exec_time_p99 = ?5, alloc_delta_kb = ?6, \
    invocation_count = ?7, cpu_percent = ?8, is_hot_path = ?9, \
    is_bottleneck = ?10, bottleneck_reason = ?11 \
WHERE id = ?1";

pub(super) const SEARCH_FTS_SQL: &str = "\
SELECT n.id, n.name, n.qualified_name, n.kind, n.file, bm25(fts_nodes) AS rank \
FROM fts_nodes \
JOIN nodes n ON n.seq = fts_nodes.rowid \
WHERE fts_nodes MATCH ?1 \
ORDER BY rank ASC, n.id ASC \
LIMIT ?2";

pub(super) fn bind_and_exec_node(
    stmt: &mut CachedStatement<'_>,
    node: &ChronosNode,
    file_norm: &str,
) -> Result<(), rusqlite::Error> {
    let search_tokens = build_search_tokens(node);
    let t = node.telemetry.as_ref();
    let captured_at = t.map(|x| x.captured_at.to_rfc3339());
    let cov = node.coverage.as_ref();
    stmt.execute(params![
        node.id.0,
        node.name,
        node.qualified_name,
        node_kind_to_str(&node.kind),
        file_norm,
        node.location.start_line as i64,
        node.location.start_col as i64,
        node.location.end_line as i64,
        node.location.end_col as i64,
        node.location.start_byte as i64,
        node.location.end_byte as i64,
        node.contract_signature,
        i64::from(node.contract_mutated),
        node.scip_symbol,
        search_tokens,
        node.heuristics.cognitive_load_score as f64,
        node.heuristics.cyclomatic_complexity as i64,
        node.heuristics.fan_in as i64,
        node.heuristics.fan_out as i64,
        node.heuristics.param_count as i64,
        node.heuristics.sloc as i64,
        node.heuristics.loop_count as i64,
        node.heuristics.loop_depth as i64,
        node.heuristics.transitive_loop_depth as i64,
        node.heuristics.linear_scan_in_loop as i64,
        node.heuristics.alloc_in_loop as i64,
        i64::from(node.heuristics.is_recursive),
        i64::from(t.is_some()),
        captured_at,
        t.map(|x| x.exec_time_ms_p50).unwrap_or(0.0),
        t.map(|x| x.exec_time_ms_p95).unwrap_or(0.0),
        t.map(|x| x.exec_time_ms_p99).unwrap_or(0.0),
        t.map(|x| x.alloc_delta_kb).unwrap_or(0.0),
        t.map(|x| x.invocation_count as i64).unwrap_or(0),
        t.map(|x| x.cpu_percent_self as f64).unwrap_or(0.0),
        i64::from(t.is_some_and(|x| x.is_hot_path)),
        i64::from(t.is_some_and(|x| x.is_bottleneck)),
        t.and_then(|x| x.bottleneck_reason.as_deref()),
        cov.and_then(|c| c.line_coverage_pct.map(f64::from)),
        cov.map(|c| c.covered_lines as i64).unwrap_or(0),
        cov.map(|c| c.coverable_lines as i64).unwrap_or(0),
        cov.and_then(|c| c.branch_coverage_pct.map(f64::from)),
        i64::from(cov.is_some()),
    ])?;
    Ok(())
}

pub(super) fn exec_edge_upsert(
    stmt: &mut CachedStatement<'_>,
    src: &NodeId,
    dst: &NodeId,
    edge: &ChronosEdge,
) -> Result<usize, rusqlite::Error> {
    let lines = edge.all_call_site_lines();
    let lines_json = serde_json::to_string(&lines).unwrap_or_else(|_| "[]".to_string());
    let first_line = lines.first().copied().or(edge.call_site_line).map(|l| l as i64);
    stmt.execute(params![
        src.0,
        dst.0,
        edge_kind_to_str(&edge.kind),
        edge.provenance.as_str(),
        first_line,
        lines_json,
        edge.call_loop_depth as i64,
        i64::from(edge.coverage_traced),
    ])
}

pub(super) fn exec_telemetry_upsert(
    stmt: &mut CachedStatement<'_>,
    row: &TelemetryUpsertRow,
) -> Result<usize, rusqlite::Error> {
    stmt.execute(params![
        row.node_id,
        row.captured_at,
        row.exec_time_p50,
        row.exec_time_p95,
        row.exec_time_p99,
        row.alloc_delta_kb,
        row.invocation_count as i64,
        row.cpu_percent as f64,
        i64::from(row.is_hot_path),
        i64::from(row.is_bottleneck),
        row.bottleneck_reason,
    ])
}

#[allow(clippy::too_many_arguments)]
pub(super) fn write_graph_meta_tx(
    tx: &Transaction<'_>,
    resolved_call_sites: usize,
    external_calls: usize,
    unresolved_call_sites: usize,
    last_parsed: Option<DateTime<Utc>>,
    last_hydrated: Option<DateTime<Utc>>,
    cochange_head_sha: Option<&str>,
    scip_ingest_meta: Option<&str>,
) -> Result<(), rusqlite::Error> {
    let mut stmt =
        tx.prepare_cached("INSERT OR REPLACE INTO schema_meta (key, value) VALUES (?1, ?2)")?;
    stmt.execute(params!["schema_version", GRAPH_SCHEMA_VERSION.to_string()])?;
    stmt.execute(params!["chronos_version", env!("CARGO_PKG_VERSION")])?;
    stmt.execute(params!["resolved_call_sites", resolved_call_sites.to_string()])?;
    stmt.execute(params!["external_calls", external_calls.to_string()])?;
    stmt.execute(params![
        "unresolved_call_sites",
        unresolved_call_sites.to_string()
    ])?;
    if let Some(ts) = last_parsed {
        stmt.execute(params!["last_parsed", ts.to_rfc3339()])?;
    }
    if let Some(ts) = last_hydrated {
        stmt.execute(params!["last_hydrated", ts.to_rfc3339()])?;
    }
    if let Some(sha) = cochange_head_sha {
        stmt.execute(params!["cochange_head_sha", sha])?;
    }
    if let Some(meta) = scip_ingest_meta {
        stmt.execute(params!["scip_ingest_meta", meta])?;
    }
    Ok(())
}

pub(super) fn row_to_chronos_node(r: &Row<'_>) -> Result<ChronosNode, rusqlite::Error> {
    let id: String = r.get(0)?;
    let name: String = r.get(1)?;
    let qualified_name: String = r.get(2)?;
    let kind_str = r.get_ref(3)?.as_str()?;
    let file: String = r.get(4)?;
    let is_hydrated: i64 = r.get(26)?;

    let telemetry = if is_hydrated != 0 {
        let captured_raw: Option<String> = r.get(27)?;
        let captured_at = captured_raw
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(Utc::now);
        Some(TelemetrySnapshot {
            captured_at,
            exec_time_ms_p50: r.get(28)?,
            exec_time_ms_p95: r.get(29)?,
            exec_time_ms_p99: r.get(30)?,
            alloc_delta_kb: r.get(31)?,
            invocation_count: r.get::<_, i64>(32)?.max(0) as u64,
            cpu_percent_self: r.get::<_, f64>(33)? as f32,
            is_hot_path: r.get::<_, i64>(34)? != 0,
            is_bottleneck: r.get::<_, i64>(35)? != 0,
            bottleneck_reason: r.get(36)?,
        })
    } else {
        None
    };

    let coverage = if r.get::<_, i64>(41)? != 0 {
        Some(NodeCoverageSnapshot {
            line_coverage_pct: r.get::<_, Option<f64>>(37)?.map(|v| v as f32),
            covered_lines: r.get::<_, i64>(38)?.max(0) as u32,
            coverable_lines: r.get::<_, i64>(39)?.max(0) as u32,
            branch_coverage_pct: r.get::<_, Option<f64>>(40)?.map(|v| v as f32),
        })
    } else {
        None
    };

    Ok(ChronosNode {
        id: NodeId(id),
        kind: str_to_node_kind(kind_str),
        name,
        qualified_name,
        location: SourceLocation {
            file: PathBuf::from(file),
            start_line: r.get::<_, i64>(5)?.max(0) as usize,
            start_col: r.get::<_, i64>(6)?.max(0) as usize,
            end_line: r.get::<_, i64>(7)?.max(0) as usize,
            end_col: r.get::<_, i64>(8)?.max(0) as usize,
            start_byte: r.get::<_, i64>(9)?.max(0) as usize,
            end_byte: r.get::<_, i64>(10)?.max(0) as usize,
        },
        heuristics: StaticHeuristics {
            cognitive_load_score: r.get::<_, f64>(14)? as f32,
            cyclomatic_complexity: r.get::<_, i64>(15)?.max(0) as u32,
            fan_in: r.get::<_, i64>(16)?.max(0) as u32,
            fan_out: r.get::<_, i64>(17)?.max(0) as u32,
            param_count: r.get::<_, i64>(18)?.max(0) as u32,
            sloc: r.get::<_, i64>(19)?.max(0) as u32,
            loop_count: r.get::<_, i64>(20)?.max(0) as u32,
            loop_depth: r.get::<_, i64>(21)?.max(0) as u32,
            transitive_loop_depth: r.get::<_, i64>(22)?.max(0) as u32,
            linear_scan_in_loop: r.get::<_, i64>(23)?.max(0) as u32,
            alloc_in_loop: r.get::<_, i64>(24)?.max(0) as u32,
            is_recursive: r.get::<_, i64>(25)? != 0,
        },
        telemetry,
        contract_signature: r.get(11)?,
        contract_mutated: r.get::<_, i64>(12)? != 0,
        scip_symbol: r.get(13)?,
        coverage,
    })
}

pub(super) fn load_edge_row_into_graph(
    r: &Row<'_>,
    graph: &mut crate::graph::schema::ChronosGraph,
) -> Result<bool, rusqlite::Error> {
    let from_id = r.get_ref(0)?.as_str()?;
    let to_id = r.get_ref(1)?.as_str()?;
    let kind_str = r.get_ref(2)?.as_str()?;
    let prov_str = r.get_ref(3)?.as_str()?;
    let line: Option<i64> = r.get(4)?;
    let lines_json = r.get_ref(5)?.as_str()?;
    let loop_depth: i64 = r.get(6)?;
    let cov: i64 = r.get(7)?;

    let Some(kind) = str_to_edge_kind(kind_str) else {
        return Ok(false);
    };
    let mut lines = parse_line_list(lines_json);
    let call_site_line = line.and_then(|v| usize::try_from(v).ok());
    if let Some(l) = call_site_line {
        if !lines.contains(&l) {
            lines.push(l);
        }
    }
    if lines.len() > 1 {
        lines.sort_unstable();
        lines.dedup();
    }
    let edge = ChronosEdge {
        kind,
        call_site_line: lines.first().copied().or(call_site_line),
        call_site_lines: lines,
        call_loop_depth: loop_depth.max(0) as u32,
        coverage_traced: cov != 0,
        provenance: EdgeProvenance::parse(prov_str),
    };
    Ok(graph.insert_loaded_edge_str(from_id, to_id, edge))
}

#[inline]
fn parse_line_list(raw: &str) -> Vec<usize> {
    let trimmed = raw.trim().trim_start_matches('[').trim_end_matches(']');
    if trimmed.is_empty() {
        return Vec::new();
    }
    trimmed
        .split(',')
        .filter_map(|tok| tok.trim().parse::<usize>().ok())
        .collect()
}

pub(super) fn row_to_file_hash(r: &Row<'_>) -> Result<FileHashRecord, rusqlite::Error> {
    Ok(FileHashRecord {
        file: r.get(0)?,
        xxhash64: r.get(1)?,
        byte_len: r.get::<_, i64>(2)?.max(0) as u64,
        mtime_ns: r.get(3)?,
        indexed_at: r.get(4)?,
    })
}

pub(super) fn row_to_co_change(r: &Row<'_>) -> Result<CoChangePair, rusqlite::Error> {
    Ok(CoChangePair {
        file_a: r.get(0)?,
        file_b: r.get(1)?,
        shared_commits: r.get::<_, i64>(2)?.max(0) as usize,
        confidence_pct: r.get::<_, i64>(3)?.clamp(0, 100) as usize,
    })
}

pub(super) fn row_to_fts_hit(r: &Row<'_>) -> Result<FtsHit, rusqlite::Error> {
    Ok(FtsHit {
        id: r.get(0)?,
        name: r.get(1)?,
        qualified_name: r.get(2)?,
        kind: r.get(3)?,
        file: r.get(4)?,
        rank: r.get(5)?,
    })
}

pub(super) const UPDATE_NEIGHBOR_METRICS_SQL: &str = "\
UPDATE nodes SET \
    fan_in = ?2, fan_out = ?3, transitive_loop_depth = ?4, is_recursive = ?5 \
WHERE id = ?1";

const SELECT_CALL_NEIGHBORS_FOR_FILE_SQL: &str = "\
SELECT e.to_id FROM nodes n JOIN edges e ON e.from_id = n.id WHERE n.file = ?1 AND e.kind = 'CALLS' \
UNION \
SELECT e.from_id FROM nodes n JOIN edges e ON e.to_id = n.id WHERE n.file = ?1 AND e.kind = 'CALLS'";

struct SccNodeRow {
    id: String,
    file: String,
    own_loop_depth: u32,
    old_fan_in: u32,
    old_fan_out: u32,
    old_trans: u32,
    old_rec: bool,
}

/// Update one untouched neighbor node's graph-derived call metrics in SQLite.
pub(super) fn exec_neighbor_metrics_update(
    stmt: &mut CachedStatement<'_>,
    node_id: &str,
    fan_in: u32,
    fan_out: u32,
    transitive_loop_depth: u32,
    is_recursive: bool,
) -> Result<usize, rusqlite::Error> {
    stmt.execute(params![
        node_id,
        fan_in as i64,
        fan_out as i64,
        transitive_loop_depth as i64,
        i64::from(is_recursive),
    ])
}

/// Collect node IDs connected by `CALLS` edges to files in `deltas` before Pass 1 deletes them
/// (so `ON DELETE CASCADE` drops never hide neighbors whose `fan_in`/`fan_out`/SCC changed).
pub(super) fn collect_pre_delete_call_neighbors_tx(
    tx: &Transaction<'_>,
    deltas: &[FileDelta<'_>],
) -> Result<HashSet<String>, rusqlite::Error> {
    let mut neighbors = HashSet::new();
    let mut stmt = tx.prepare_cached(SELECT_CALL_NEIGHBORS_FOR_FILE_SQL)?;
    for delta in deltas {
        let rows = stmt.query_map([&delta.file_rel], |r| r.get::<_, String>(0))?;
        for row in rows {
            neighbors.insert(row?);
        }
    }
    Ok(neighbors)
}

/// Recompute and persist exact `fan_in`, `fan_out`, `transitive_loop_depth`, and `is_recursive`
/// for affected untouched neighbor nodes inside `apply_multi_file_delta`'s WAL transaction.
/// Mirrors `ChronosGraph::recompute_transitive_loop_depths_scc` (`algorithms.rs:621-720`).
pub(super) fn sync_affected_neighbor_metrics_tx(
    tx: &Transaction<'_>,
    deltas: &[FileDelta<'_>],
    mut candidate_ids: HashSet<String>,
) -> Result<usize, rusqlite::Error> {
    for delta in deltas {
        for (src, dst, edge) in &delta.incident_edges {
            if edge.kind == EdgeKind::Calls {
                candidate_ids.insert(src.0.clone());
                candidate_ids.insert(dst.0.clone());
            }
        }
    }
    if candidate_ids.is_empty() {
        return Ok(0);
    }

    let touched_files: HashSet<&str> = deltas.iter().map(|d| d.file_rel.as_str()).collect();
    let mut nodes: Vec<SccNodeRow> = Vec::new();
    let mut id_to_cidx: HashMap<String, NodeIndex> = HashMap::new();
    let mut call_graph: DiGraph<usize, u32> = DiGraph::new();

    {
        let mut stmt = tx.prepare_cached(
            "SELECT id, file, loop_depth, fan_in, fan_out, transitive_loop_depth, is_recursive \
             FROM nodes ORDER BY id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SccNodeRow {
                id: r.get(0)?,
                file: r.get(1)?,
                own_loop_depth: r.get::<_, i64>(2)?.max(0) as u32,
                old_fan_in: r.get::<_, i64>(3)?.max(0) as u32,
                old_fan_out: r.get::<_, i64>(4)?.max(0) as u32,
                old_trans: r.get::<_, i64>(5)?.max(0) as u32,
                old_rec: r.get::<_, i64>(6)? != 0,
            })
        })?;
        for row in rows {
            let row = row?;
            let row_idx = nodes.len();
            let c_idx = call_graph.add_node(row_idx);
            id_to_cidx.insert(row.id.clone(), c_idx);
            nodes.push(row);
        }
    }

    let has_untouched_candidate = candidate_ids.iter().any(|id| {
        id_to_cidx
            .get(id)
            .is_some_and(|&ci| !touched_files.contains(nodes[ci.index()].file.as_str()))
    });
    if !has_untouched_candidate {
        return Ok(0);
    }

    {
        let mut stmt = tx.prepare_cached(
            "SELECT from_id, to_id, call_loop_depth FROM edges WHERE kind = 'CALLS'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let from_id = row.get_ref(0)?.as_str()?;
            let to_id = row.get_ref(1)?.as_str()?;
            let loop_d = row.get::<_, i64>(2)?.max(0) as u32;
            if let (Some(&u), Some(&v)) = (id_to_cidx.get(from_id), id_to_cidx.get(to_id)) {
                call_graph.add_edge(u, v, loop_d);
            }
        }
    }

    let n = nodes.len();
    let sccs = tarjan_scc(&call_graph);
    let mut scc_id = vec![usize::MAX; n];
    for (cid, comp) in sccs.iter().enumerate() {
        for &u in comp {
            scc_id[u.index()] = cid;
        }
    }

    let mut trans: Vec<u32> = nodes.iter().map(|r| r.own_loop_depth).collect();
    let mut is_recursive = vec![false; n];
    for (cid, comp) in sccs.iter().enumerate() {
        if comp.len() == 1 {
            let u = comp[0];
            let mut base = nodes[u.index()].own_loop_depth;
            let mut has_self_edge = false;
            let mut self_in_loop = false;
            for edge in call_graph.edges_directed(u, petgraph::Direction::Outgoing) {
                let v = edge.target();
                let d = *edge.weight();
                if v == u {
                    has_self_edge = true;
                    if d > 0 {
                        self_in_loop = true;
                    }
                } else {
                    base = base.max(d.saturating_add(trans[v.index()]));
                }
            }
            if has_self_edge {
                is_recursive[u.index()] = true;
            }
            trans[u.index()] = base.saturating_add(u32::from(self_in_loop)).min(10);
        } else {
            let mut base = 0u32;
            let mut has_intra_loop_call = false;
            for &u in comp {
                is_recursive[u.index()] = true;
                base = base.max(nodes[u.index()].own_loop_depth);
                for edge in call_graph.edges_directed(u, petgraph::Direction::Outgoing) {
                    let v = edge.target();
                    let d = *edge.weight();
                    if scc_id[v.index()] == cid {
                        if d > 0 {
                            has_intra_loop_call = true;
                        }
                    } else {
                        base = base.max(d.saturating_add(trans[v.index()]));
                    }
                }
            }
            let scc_trans = base.saturating_add(u32::from(has_intra_loop_call)).min(10);
            for &u in comp {
                trans[u.index()] = scc_trans;
            }
        }
    }

    let mut updated = 0usize;
    let mut upd_stmt = tx.prepare_cached(UPDATE_NEIGHBOR_METRICS_SQL)?;
    for (idx, row) in nodes.iter().enumerate() {
        if touched_files.contains(row.file.as_str()) {
            continue;
        }
        let c_idx = NodeIndex::new(idx);
        let new_trans = trans[idx];
        let new_rec = is_recursive[idx];
        let is_direct = candidate_ids.contains(&row.id);
        if !is_direct && new_trans == row.old_trans && new_rec == row.old_rec {
            continue;
        }
        let fin = call_graph
            .edges_directed(c_idx, petgraph::Direction::Incoming)
            .count() as u32;
        let fout = call_graph
            .edges_directed(c_idx, petgraph::Direction::Outgoing)
            .count() as u32;
        if fin != row.old_fan_in
            || fout != row.old_fan_out
            || new_trans != row.old_trans
            || new_rec != row.old_rec
        {
            updated += exec_neighbor_metrics_update(&mut upd_stmt, &row.id, fin, fout, new_trans, new_rec)?;
        }
    }
    Ok(updated)
}

pub(super) fn build_safe_fts_query(raw: &str) -> String {
    let terms: Vec<String> = raw
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .map(|tok| format!("\"{}\"*", tok.replace('"', "")))
        .collect();
    terms.join(" AND ")
}

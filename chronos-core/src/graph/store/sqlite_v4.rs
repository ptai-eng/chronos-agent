//! SQLite `v4` persistence helpers for `file_imports`, `file_coverage`, and the
//! 5 `nodes` coverage columns. Kept separate from `sqlite.rs` per ADR-005.

use std::collections::HashMap;
use std::path::PathBuf;

use rusqlite::{params, Connection, Transaction};

use super::FileDelta;
use crate::ast::ts_parser::ImportRef;
use crate::graph::import_resolver::reconstruct_pending_imports;
use crate::graph::schema::{ChronosGraph, FileCoverageRecord, NodeCoverageSnapshot, NodeId};

const INSERT_FILE_IMPORT_SQL: &str = "\
INSERT INTO file_imports (file, ord, source_module, imported_names_json, line) \
VALUES (?1, ?2, ?3, ?4, ?5)";

const UPSERT_FILE_COVERAGE_SQL: &str = "\
INSERT OR REPLACE INTO file_coverage ( \
    file, format, content_hash, lines_found, lines_hit, \
    branches_found, branches_hit, covered_lines_json, uncovered_lines_json, hydrated_at \
) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)";

const UPSERT_NODE_COVERAGE_SQL: &str = "\
UPDATE nodes SET \
    line_coverage_pct = ?2, \
    covered_lines = ?3, \
    coverable_lines = ?4, \
    branch_coverage_pct = ?5, \
    coverage_hydrated = 1 \
WHERE id = ?1";

/// Write all `file_imports` and `file_coverage` rows inside `replace_all`'s WAL transaction.
pub(super) fn replace_all_v4_tx(
    tx: &Transaction<'_>,
    graph: &ChronosGraph,
) -> Result<(), rusqlite::Error> {
    tx.execute("DELETE FROM file_imports", [])?;
    tx.execute("DELETE FROM file_coverage", [])?;

    let mut import_files: Vec<&String> = graph.all_file_imports().keys().collect();
    import_files.sort_unstable();
    {
        let mut stmt = tx.prepare_cached(INSERT_FILE_IMPORT_SQL)?;
        for file in import_files {
            if let Some(imps) = graph.all_file_imports().get(file) {
                for (ord, imp) in imps.iter().enumerate() {
                    let names_json = serde_json::to_string(&imp.imported_names)
                        .unwrap_or_else(|_| "[]".to_string());
                    stmt.execute(params![
                        file,
                        ord as i64,
                        imp.source_module,
                        names_json,
                        imp.line as i64,
                    ])?;
                }
            }
        }
    }

    let mut cov_files: Vec<&String> = graph.all_file_coverage().keys().collect();
    cov_files.sort_unstable();
    {
        let mut stmt = tx.prepare_cached(UPSERT_FILE_COVERAGE_SQL)?;
        for file in cov_files {
            if let Some(rec) = graph.all_file_coverage().get(file) {
                exec_file_coverage_upsert(&mut stmt, rec)?;
            }
        }
    }
    Ok(())
}

/// Sync `file_imports` and evict stale `file_coverage` rows for every file in `deltas`.
pub(super) fn sync_delta_v4_tx(
    tx: &Transaction<'_>,
    deltas: &[FileDelta<'_>],
) -> Result<(), rusqlite::Error> {
    let mut del_imports = tx.prepare_cached("DELETE FROM file_imports WHERE file = ?1")?;
    let mut ins_import = tx.prepare_cached(INSERT_FILE_IMPORT_SQL)?;
    let mut del_cov = tx.prepare_cached("DELETE FROM file_coverage WHERE file = ?1")?;

    for delta in deltas {
        del_imports.execute([&delta.file_rel])?;
        for (ord, imp) in delta.file_imports.iter().enumerate() {
            let names_json = serde_json::to_string(&imp.imported_names)
                .unwrap_or_else(|_| "[]".to_string());
            ins_import.execute(params![
                delta.file_rel,
                ord as i64,
                imp.source_module,
                names_json,
                imp.line as i64,
            ])?;
        }
        del_cov.execute([&delta.file_rel])?;
    }
    Ok(())
}

/// Restore `file_imports`, `file_coverage`, and reconstructed `pending_import_refs` into `graph`.
pub(super) fn load_v4_into_graph(
    conn: &Connection,
    graph: &mut ChronosGraph,
) -> Result<(), rusqlite::Error> {
    let mut imports_map: HashMap<String, Vec<ImportRef>> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT file, source_module, imported_names_json, line \
             FROM file_imports ORDER BY file ASC, ord ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let file: String = r.get(0)?;
            let source_module: String = r.get(1)?;
            let names_json: String = r.get(2)?;
            let line: i64 = r.get(3)?;
            Ok((file, source_module, names_json, line))
        })?;
        for row in rows {
            let (file, source_module, names_json, line) = row?;
            let imported_names: Vec<String> =
                serde_json::from_str(&names_json).unwrap_or_default();
            imports_map.entry(file.clone()).or_default().push(ImportRef {
                from_file: PathBuf::from(file),
                imported_names,
                source_module,
                line: line.max(0) as usize,
            });
        }
    }
    graph.file_imports = imports_map;

    let mut cov_map: HashMap<String, FileCoverageRecord> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT file, format, content_hash, lines_found, lines_hit, \
                    branches_found, branches_hit, covered_lines_json, \
                    uncovered_lines_json, hydrated_at \
             FROM file_coverage ORDER BY file ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            let covered_json: String = r.get(7)?;
            let uncovered_json: String = r.get(8)?;
            Ok(FileCoverageRecord {
                file: r.get(0)?,
                format: r.get(1)?,
                content_hash: r.get(2)?,
                lines_found: r.get::<_, i64>(3)?.max(0) as u32,
                lines_hit: r.get::<_, i64>(4)?.max(0) as u32,
                branches_found: r.get::<_, i64>(5)?.max(0) as u32,
                branches_hit: r.get::<_, i64>(6)?.max(0) as u32,
                covered_lines: serde_json::from_str(&covered_json).unwrap_or_default(),
                uncovered_lines: serde_json::from_str(&uncovered_json).unwrap_or_default(),
                hydrated_at: r.get(9)?,
            })
        })?;
        for row in rows {
            let rec = row?;
            cov_map.insert(rec.file.clone(), rec);
        }
    }
    graph.file_coverage = cov_map;

    reconstruct_pending_imports(graph);
    Ok(())
}

/// Upsert `file_coverage` rows and per-node coverage columns inside a single WAL transaction.
pub(super) fn upsert_coverage_batch_tx(
    tx: &Transaction<'_>,
    files: &[FileCoverageRecord],
    nodes: &[(NodeId, NodeCoverageSnapshot)],
) -> Result<usize, rusqlite::Error> {
    let mut updated = 0usize;
    {
        let mut stmt = tx.prepare_cached(UPSERT_FILE_COVERAGE_SQL)?;
        for rec in files {
            updated += exec_file_coverage_upsert(&mut stmt, rec)?;
        }
    }
    {
        let mut stmt = tx.prepare_cached(UPSERT_NODE_COVERAGE_SQL)?;
        for (node_id, cov) in nodes {
            updated += stmt.execute(params![
                node_id.0,
                cov.line_coverage_pct.map(f64::from),
                cov.covered_lines as i64,
                cov.coverable_lines as i64,
                cov.branch_coverage_pct.map(f64::from),
            ])?;
        }
    }
    Ok(updated)
}

fn exec_file_coverage_upsert(
    stmt: &mut rusqlite::CachedStatement<'_>,
    rec: &FileCoverageRecord,
) -> Result<usize, rusqlite::Error> {
    let covered_json =
        serde_json::to_string(&rec.covered_lines).unwrap_or_else(|_| "[]".to_string());
    let uncovered_json =
        serde_json::to_string(&rec.uncovered_lines).unwrap_or_else(|_| "[]".to_string());
    stmt.execute(params![
        rec.file,
        rec.format,
        rec.content_hash,
        rec.lines_found as i64,
        rec.lines_hit as i64,
        rec.branches_found as i64,
        rec.branches_hit as i64,
        covered_json,
        uncovered_json,
        rec.hydrated_at,
    ])
}

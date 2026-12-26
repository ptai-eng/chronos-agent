//! `SqliteGraphStore` — Transactional WAL + FTS5 implementation of `GraphStore` (ADR-001).

use super::{
    migration::{prepare_sqlite_storage, MigrationReport},
    schema_ddl::{
        build_search_tokens, edge_kind_to_str, init_writer_schema, node_kind_to_str,
        str_to_edge_kind, str_to_node_kind, GRAPH_SCHEMA_VERSION,
    },
    sqlite_query::{execute_sandboxed_sql_file, execute_sandboxed_sql_on_conn},
    FileDelta, FileHashRecord, FtsHit, GraphPersistBatch, GraphStore, LoadReport, PersistStats,
    QueryRequest, QueryResult, ScipOverlayBatch, StoreError, TelemetryUpsertRow,
};
use crate::graph::{
    git_coupling::CoChangePair,
    schema::{
        ChronosEdge, ChronosGraph, ChronosNode, EdgeProvenance, NodeId, SourceLocation,
        StaticHeuristics, TelemetrySnapshot,
    },
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

/// Maximum node count allowed when building an on-demand `:memory:` SQLite snapshot
/// in `--readonly` mode when `.chronos/graph.db` does not exist on disk.
pub const DEFAULT_IN_MEMORY_SNAPSHOT_MAX_NODES: usize = 100_000;

/// Persistent (or on-demand `:memory:`) SQLite WAL + FTS5 graph store.
pub struct SqliteGraphStore {
    db_path: Option<PathBuf>,
    readonly: bool,
    in_memory_fallback: bool,
    writer: Option<Mutex<Connection>>,
    memory_ro: Option<Mutex<Connection>>,
}

impl SqliteGraphStore {
    /// Open or migrate `<workspace_root>/.chronos/graph.db`.
    /// In `readonly` mode, performs strictly ZERO disk writes or directory creations.
    pub fn open(
        workspace_root: &Path,
        readonly: bool,
    ) -> Result<(Self, MigrationReport), StoreError> {
        let (db_path, report) = prepare_sqlite_storage(workspace_root, readonly)?;
        if readonly {
            if !db_path.exists() {
                return Err(StoreError::CorruptDatabase(format!(
                    "No persisted SQLite graph at '{}' in --readonly mode",
                    db_path.display()
                )));
            }
            let store = Self {
                db_path: Some(db_path),
                readonly: true,
                in_memory_fallback: false,
                writer: None,
                memory_ro: None,
            };
            return Ok((store, report));
        }

        let conn = open_writer_connection(&db_path)?;
        Ok((
            Self {
                db_path: Some(db_path),
                readonly: false,
                in_memory_fallback: false,
                writer: Some(Mutex::new(conn)),
                memory_ro: None,
            },
            report,
        ))
    }

    /// Open a SQLite graph store directly at an explicit file path (for tests/CLI).
    pub fn open_at_path(db_path: &Path, readonly: bool) -> Result<Self, StoreError> {
        if readonly {
            if !db_path.exists() {
                return Err(StoreError::CorruptDatabase(format!(
                    "Database not found: {}",
                    db_path.display()
                )));
            }
            return Ok(Self {
                db_path: Some(db_path.to_path_buf()),
                readonly: true,
                in_memory_fallback: false,
                writer: None,
                memory_ro: None,
            });
        }
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = open_writer_connection(db_path)?;
        Ok(Self {
            db_path: Some(db_path.to_path_buf()),
            readonly: false,
            in_memory_fallback: false,
            writer: Some(Mutex::new(conn)),
            memory_ro: None,
        })
    }

    /// Create an ephemeral writable `:memory:` SQLite store (tests and benchmarks).
    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        init_writer_schema(&conn)?;
        Ok(Self {
            db_path: None,
            readonly: false,
            in_memory_fallback: true,
            writer: Some(Mutex::new(conn)),
            memory_ro: None,
        })
    }

    /// Build a read-only on-demand `:memory:` SQLite snapshot from an in-memory `ChronosGraph`
    /// (used when `--readonly` runs in CI / `:ro` containers without `.chronos/graph.db`).
    pub fn from_graph_in_memory_snapshot(
        graph: &ChronosGraph,
        max_nodes: usize,
    ) -> Result<Self, StoreError> {
        let count = graph.node_count();
        if count > max_nodes {
            return Err(StoreError::Other(format!(
                "In-memory SQLite snapshot cap exceeded ({count} nodes > {max_nodes} max); pre-index with `chronos index` to generate .chronos/graph.db"
            )));
        }
        let temp = Self::open_in_memory()?;
        let batch = GraphPersistBatch {
            graph,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        };
        temp.replace_all(&batch)?;
        let conn = temp
            .writer
            .expect("in-memory writer exists")
            .into_inner()
            .map_err(|_| StoreError::Other("SQLite writer mutex poisoned".to_string()))?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        Ok(Self {
            db_path: None,
            readonly: true,
            in_memory_fallback: true,
            writer: None,
            memory_ro: Some(Mutex::new(conn)),
        })
    }

    /// Return the underlying on-disk `.chronos/graph.db` path, if file-backed.
    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    /// Run SQLite FTS5 `'integrity-check'` to prove external-content `fts_nodes` matches `nodes`.
    pub fn run_fts_integrity_check(&self) -> Result<(), StoreError> {
        let conn = self.lock_writer()?;
        conn.execute("INSERT INTO fts_nodes(fts_nodes) VALUES('integrity-check')", [])?;
        Ok(())
    }

    /// Run `PRAGMA integrity_check` and return the first diagnostic string (`"ok"` if healthy).
    pub fn run_integrity_check(&self) -> Result<String, StoreError> {
        self.with_read_conn(|conn| {
            let res: String = conn.pragma_query_value(None, "integrity_check", |r| r.get(0))?;
            Ok(res)
        })
    }

    fn lock_writer(&self) -> Result<std::sync::MutexGuard<'_, Connection>, StoreError> {
        if self.readonly {
            return Err(StoreError::ReadonlyViolation(
                "SQLite store was opened in --readonly mode".to_string(),
            ));
        }
        let mtx = self.writer.as_ref().ok_or_else(|| {
            StoreError::ReadonlyViolation("No writer connection available".to_string())
        })?;
        mtx.lock()
            .map_err(|_| StoreError::Other("SQLite writer mutex poisoned".to_string()))
    }

    fn with_read_conn<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        F: FnOnce(&Connection) -> Result<T, StoreError>,
    {
        if let Some(ref path) = self.db_path {
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            let _ = conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA query_only = ON;");
            return f(&conn);
        }
        if let Some(ref ro) = self.memory_ro {
            let guard = ro
                .lock()
                .map_err(|_| StoreError::Other("SQLite read mutex poisoned".to_string()))?;
            return f(&guard);
        }
        if let Some(ref wr) = self.writer {
            let guard = wr
                .lock()
                .map_err(|_| StoreError::Other("SQLite writer mutex poisoned".to_string()))?;
            return f(&guard);
        }
        Err(StoreError::Other(
            "SQLite store has neither a file path nor an in-memory connection".to_string(),
        ))
    }
}

fn open_writer_connection(db_path: &Path) -> Result<Connection, StoreError> {
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_CREATE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    init_writer_schema(&conn)?;
    Ok(conn)
}

impl GraphStore for SqliteGraphStore {
    fn backend_name(&self) -> &'static str {
        "sqlite"
    }

    fn is_readonly(&self) -> bool {
        self.readonly
    }

    fn schema_version(&self) -> Result<u32, StoreError> {
        self.with_read_conn(|conn| {
            let ver: u32 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
            Ok(ver)
        })
    }

    fn load_into_graph(&self, graph: &mut ChronosGraph) -> Result<LoadReport, StoreError> {
        self.with_read_conn(|conn| {
            let mut meta_map: HashMap<String, String> = HashMap::new();
            {
                let mut stmt = conn.prepare("SELECT key, value FROM schema_meta")?;
                let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for row in rows {
                    let (k, v) = row?;
                    meta_map.insert(k, v);
                }
            }

            let mut nodes_loaded = 0usize;
            {
                let mut stmt = conn.prepare(
                    "SELECT id, name, qualified_name, kind, file, \
                            start_line, start_col, end_line, end_col, start_byte, end_byte, \
                            contract_signature, contract_mutated, scip_symbol, \
                            cognitive_load, cyclomatic, fan_in, fan_out, param_count, sloc, \
                            loop_count, loop_depth, transitive_loop_depth, linear_scan_in_loop, \
                            alloc_in_loop, is_recursive, \
                            is_hydrated, captured_at, exec_time_p50, exec_time_p95, exec_time_p99, \
                            alloc_delta_kb, invocation_count, cpu_percent, is_hot_path, \
                            is_bottleneck, bottleneck_reason \
                     FROM nodes ORDER BY seq ASC",
                )?;
                let rows = stmt.query_map([], row_to_chronos_node)?;
                for row in rows {
                    graph.add_node(row?);
                    nodes_loaded += 1;
                }
            }

            let mut edges_loaded = 0usize;
            {
                let mut stmt = conn.prepare(
                    "SELECT from_id, to_id, kind, provenance, call_site_line, \
                            call_site_lines, call_loop_depth, coverage_traced \
                     FROM edges ORDER BY from_id, to_id, kind",
                )?;
                let rows = stmt.query_map([], |r| {
                    let from_id: String = r.get(0)?;
                    let to_id: String = r.get(1)?;
                    let kind_str: String = r.get(2)?;
                    let prov_str: String = r.get(3)?;
                    let line: Option<i64> = r.get(4)?;
                    let lines_json: String = r.get(5)?;
                    let loop_depth: i64 = r.get(6)?;
                    let cov: i64 = r.get(7)?;
                    Ok((from_id, to_id, kind_str, prov_str, line, lines_json, loop_depth, cov))
                })?;
                for row in rows {
                    let (from_id, to_id, kind_str, prov_str, line, lines_json, loop_depth, cov) =
                        row?;
                    let Some(kind) = str_to_edge_kind(&kind_str) else {
                        continue;
                    };
                    let mut lines: Vec<usize> =
                        serde_json::from_str(&lines_json).unwrap_or_default();
                    let call_site_line = line.and_then(|v| usize::try_from(v).ok());
                    if let Some(l) = call_site_line {
                        if !lines.contains(&l) {
                            lines.push(l);
                        }
                    }
                    lines.sort_unstable();
                    lines.dedup();
                    let edge = ChronosEdge {
                        kind,
                        call_site_line: lines.first().copied().or(call_site_line),
                        call_site_lines: lines,
                        call_loop_depth: loop_depth.max(0) as u32,
                        coverage_traced: cov != 0,
                        provenance: EdgeProvenance::parse(&prov_str),
                    };
                    if graph
                        .add_edge(&NodeId(from_id), &NodeId(to_id), edge)
                        .is_ok()
                    {
                        edges_loaded += 1;
                    }
                }
            }

            let co_changes_loaded: usize = conn
                .query_row("SELECT COUNT(*) FROM co_changes", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize;

            if let Some(v) = meta_map.get("resolved_call_sites").and_then(|s| s.parse().ok()) {
                graph.resolved_call_sites = v;
            }
            if let Some(v) = meta_map.get("external_calls").and_then(|s| s.parse().ok()) {
                graph.external_calls = v;
            }
            if let Some(v) = meta_map
                .get("unresolved_call_sites")
                .and_then(|s| s.parse().ok())
            {
                graph.unresolved_call_sites = v;
            }
            if let Some(ts) = meta_map
                .get("last_parsed")
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            {
                graph.last_parsed = Some(ts.with_timezone(&Utc));
            }
            if let Some(ts) = meta_map
                .get("last_hydrated")
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            {
                graph.last_hydrated = Some(ts.with_timezone(&Utc));
            }

            Ok(LoadReport {
                nodes_loaded,
                edges_loaded,
                co_changes_loaded,
                schema_meta: meta_map,
            })
        })
    }

    fn replace_all(&self, snapshot: &GraphPersistBatch<'_>) -> Result<PersistStats, StoreError> {
        let started = Instant::now();
        let mut conn = self.lock_writer()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        tx.execute("DELETE FROM edges", [])?;
        tx.execute("DELETE FROM nodes", [])?;
        tx.execute("DELETE FROM file_hashes", [])?;

        let mut nodes = snapshot.graph.all_nodes();
        nodes.sort_by(|a, b| a.id.0.cmp(&b.id.0));

        let mut nodes_written = 0usize;
        {
            let mut stmt = tx.prepare_cached(INSERT_NODE_SQL)?;
            for node in &nodes {
                let file_norm = snapshot.graph.normalize_file_path(&node.location.file);
                bind_and_exec_node(&mut stmt, node, &file_norm)?;
                nodes_written += 1;
            }
        }

        let mut edges = snapshot.graph.all_edges();
        edges.sort_by(|a, b| {
            a.0 .0
                .cmp(&b.0 .0)
                .then_with(|| a.1 .0.cmp(&b.1 .0))
                .then_with(|| edge_kind_to_str(&a.2.kind).cmp(edge_kind_to_str(&b.2.kind)))
        });

        let mut edges_written = 0usize;
        {
            let mut stmt = tx.prepare_cached(UPSERT_EDGE_GUARDED_SQL)?;
            for (src, dst, edge) in &edges {
                edges_written += exec_edge_upsert(&mut stmt, src, dst, edge)?;
            }
        }

        let mut sorted_hashes: Vec<&FileHashRecord> = snapshot.file_hashes.iter().collect();
        sorted_hashes.sort_by(|a, b| a.file.cmp(&b.file));
        {
            let mut stmt = tx.prepare_cached(UPSERT_FILE_HASH_SQL)?;
            for rec in &sorted_hashes {
                stmt.execute(params![
                    rec.file,
                    rec.xxhash64,
                    rec.byte_len as i64,
                    rec.mtime_ns,
                    rec.indexed_at,
                ])?;
            }
        }

        if let Some(pairs) = snapshot.co_changes {
            tx.execute("DELETE FROM co_changes", [])?;
            let mut sorted_pairs: Vec<&CoChangePair> = pairs.iter().collect();
            sorted_pairs.sort_by(|a, b| {
                a.file_a
                    .cmp(&b.file_a)
                    .then_with(|| a.file_b.cmp(&b.file_b))
            });
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO co_changes (file_a, file_b, shared_commits, confidence_pct) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for p in sorted_pairs {
                stmt.execute(params![
                    p.file_a,
                    p.file_b,
                    p.shared_commits as i64,
                    p.confidence_pct.min(100) as i64,
                ])?;
            }
        }

        write_graph_meta_tx(
            &tx,
            snapshot.graph.resolved_call_sites,
            snapshot.graph.external_calls,
            snapshot.graph.unresolved_call_sites,
            snapshot.graph.last_parsed,
            snapshot.graph.last_hydrated,
            snapshot.cochange_head_sha,
            snapshot.scip_ingest_meta,
        )?;

        tx.execute("INSERT INTO fts_nodes(fts_nodes) VALUES('rebuild')", [])?;
        tx.commit()?;

        Ok(PersistStats {
            nodes_written,
            edges_written,
            files_updated: sorted_hashes.len(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn apply_file_delta(&self, delta: &FileDelta<'_>) -> Result<PersistStats, StoreError> {
        self.apply_multi_file_delta(std::slice::from_ref(delta))
    }

    fn apply_multi_file_delta(&self, deltas: &[FileDelta<'_>]) -> Result<PersistStats, StoreError> {
        let started = Instant::now();
        if deltas.is_empty() {
            return Ok(PersistStats::default());
        }
        let mut conn = self.lock_writer()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut nodes_written = 0usize;
        let mut edges_written = 0usize;

        {
            let mut del_nodes = tx.prepare_cached("DELETE FROM nodes WHERE file = ?1")?;
            let mut ins_node = tx.prepare_cached(INSERT_NODE_SQL)?;
            let mut upsert_hash = tx.prepare_cached(UPSERT_FILE_HASH_SQL)?;
            let mut del_hash = tx.prepare_cached("DELETE FROM file_hashes WHERE file = ?1")?;

            // Pass 1: Evict old nodes and insert new nodes for every touched file first,
            // so cross-file edges between simultaneously edited files satisfy FK constraints.
            for delta in deltas {
                del_nodes.execute([&delta.file_rel])?;
                let mut sorted_nodes = delta.nodes.clone();
                sorted_nodes.sort_by(|a, b| a.id.0.cmp(&b.id.0));
                for node in sorted_nodes {
                    bind_and_exec_node(&mut ins_node, node, &delta.file_rel)?;
                    nodes_written += 1;
                }
                if let Some(rec) = delta.file_hash {
                    upsert_hash.execute(params![
                        rec.file,
                        rec.xxhash64,
                        rec.byte_len as i64,
                        rec.mtime_ns,
                        rec.indexed_at,
                    ])?;
                } else {
                    del_hash.execute([&delta.file_rel])?;
                }
            }
        }

        // Pass 2: Re-insert ALL surviving incident edges (both outgoing AND incoming, preserving provenance).
        {
            let mut upsert_edge = tx.prepare_cached(UPSERT_EDGE_GUARDED_SQL)?;
            for delta in deltas {
                for (src, dst, edge) in &delta.incident_edges {
                    edges_written += exec_edge_upsert(&mut upsert_edge, src, dst, edge)?;
                }
            }
        }

        if let Some(last) = deltas.last() {
            write_graph_meta_tx(
                &tx,
                last.resolved_call_sites,
                last.external_calls,
                last.unresolved_call_sites,
                Some(Utc::now()),
                None,
                None,
                None,
            )?;
        }

        tx.execute("INSERT INTO fts_nodes(fts_nodes) VALUES('rebuild')", [])?;
        tx.commit()?;

        Ok(PersistStats {
            nodes_written,
            edges_written,
            files_updated: deltas.len(),
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn apply_scip_overlay(&self, overlay: &ScipOverlayBatch<'_>) -> Result<PersistStats, StoreError> {
        let started = Instant::now();
        let mut conn = self.lock_writer()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let mut nodes_written = 0usize;
        {
            let mut upd_node = tx.prepare_cached(
                "UPDATE nodes SET scip_symbol = ?1 WHERE id = ?2",
            )?;
            for item in overlay.node_symbols {
                nodes_written += upd_node.execute(params![item.scip_symbol, item.node_id])?;
            }
        }

        // Prune homonym AST edges ONLY (strictly preserving `lsp` and `scip` provenance edges).
        {
            let mut del_ast = tx.prepare_cached(
                "DELETE FROM edges WHERE from_id = ?1 AND to_id = ?2 AND kind = ?3 AND provenance = 'ast'",
            )?;
            for prune in overlay.prune_ast_edges {
                del_ast.execute(params![
                    prune.from_id,
                    prune.to_id,
                    edge_kind_to_str(&prune.kind),
                ])?;
            }
        }

        let mut edges_written = 0usize;
        {
            let mut upsert_edge = tx.prepare_cached(UPSERT_EDGE_GUARDED_SQL)?;
            for (src, dst, edge) in overlay.upsert_edges {
                edges_written += exec_edge_upsert(&mut upsert_edge, src, dst, edge)?;
            }
        }

        tx.execute(
            "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('scip_ingest_meta', ?1)",
            [overlay.scip_ingest_meta_json],
        )?;
        tx.commit()?;

        Ok(PersistStats {
            nodes_written,
            edges_written,
            files_updated: 0,
            elapsed_ms: started.elapsed().as_millis() as u64,
        })
    }

    fn load_file_hashes(&self) -> Result<HashMap<String, FileHashRecord>, StoreError> {
        self.with_read_conn(|conn| {
            let mut map = HashMap::new();
            let mut stmt = conn.prepare(
                "SELECT file, xxhash64, byte_len, mtime_ns, indexed_at FROM file_hashes",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(FileHashRecord {
                    file: r.get(0)?,
                    xxhash64: r.get(1)?,
                    byte_len: r.get::<_, i64>(2)?.max(0) as u64,
                    mtime_ns: r.get(3)?,
                    indexed_at: r.get(4)?,
                })
            })?;
            for row in rows {
                let rec = row?;
                map.insert(rec.file.clone(), rec);
            }
            Ok(map)
        })
    }

    fn upsert_telemetry_batch(
        &self,
        rows: &[TelemetryUpsertRow],
        last_hydrated: &str,
    ) -> Result<usize, StoreError> {
        let mut conn = self.lock_writer()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut updated = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "UPDATE nodes SET \
                    is_hydrated = 1, captured_at = ?2, exec_time_p50 = ?3, \
                    exec_time_p95 = ?4, exec_time_p99 = ?5, alloc_delta_kb = ?6, \
                    invocation_count = ?7, cpu_percent = ?8, is_hot_path = ?9, \
                    is_bottleneck = ?10, bottleneck_reason = ?11 \
                 WHERE id = ?1",
            )?;
            for row in rows {
                updated += stmt.execute(params![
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
                ])?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('last_hydrated', ?1)",
            [last_hydrated],
        )?;
        tx.commit()?;
        Ok(updated)
    }

    fn load_co_changes(&self) -> Result<(Vec<CoChangePair>, Option<String>), StoreError> {
        self.with_read_conn(|conn| {
            let mut pairs = Vec::new();
            let mut stmt = conn.prepare(
                "SELECT file_a, file_b, shared_commits, confidence_pct \
                 FROM co_changes ORDER BY confidence_pct DESC, file_a ASC, file_b ASC",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok(CoChangePair {
                    file_a: r.get(0)?,
                    file_b: r.get(1)?,
                    shared_commits: r.get::<_, i64>(2)?.max(0) as usize,
                    confidence_pct: r.get::<_, i64>(3)?.clamp(0, 100) as usize,
                })
            })?;
            for row in rows {
                pairs.push(row?);
            }
            let head_sha: Option<String> = conn
                .query_row(
                    "SELECT value FROM schema_meta WHERE key = 'cochange_head_sha'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            Ok((pairs, head_sha))
        })
    }

    fn replace_co_changes(
        &self,
        pairs: &[CoChangePair],
        head_sha: Option<&str>,
    ) -> Result<usize, StoreError> {
        let mut conn = self.lock_writer()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM co_changes", [])?;

        let mut sorted: Vec<&CoChangePair> = pairs.iter().collect();
        sorted.sort_by(|a, b| {
            a.file_a
                .cmp(&b.file_a)
                .then_with(|| a.file_b.cmp(&b.file_b))
        });

        let mut count = 0usize;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT OR REPLACE INTO co_changes (file_a, file_b, shared_commits, confidence_pct) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for p in sorted {
                stmt.execute(params![
                    p.file_a,
                    p.file_b,
                    p.shared_commits as i64,
                    p.confidence_pct.min(100) as i64,
                ])?;
                count += 1;
            }
        }

        if let Some(sha) = head_sha {
            tx.execute(
                "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('cochange_head_sha', ?1)",
                [sha],
            )?;
        }
        tx.commit()?;
        Ok(count)
    }

    fn search_fts(&self, query: &str, limit: usize) -> Result<Vec<FtsHit>, StoreError> {
        let fts_expr = build_safe_fts_query(query);
        if fts_expr.is_empty() {
            return Ok(Vec::new());
        }
        let lim = limit.clamp(1, 500) as i64;
        self.with_read_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT n.id, n.name, n.qualified_name, n.kind, n.file, bm25(fts_nodes) AS rank \
                 FROM fts_nodes \
                 JOIN nodes n ON n.seq = fts_nodes.rowid \
                 WHERE fts_nodes MATCH ?1 \
                 ORDER BY rank ASC, n.id ASC \
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![fts_expr, lim], |r| {
                Ok(FtsHit {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    qualified_name: r.get(2)?,
                    kind: r.get(3)?,
                    file: r.get(4)?,
                    rank: r.get(5)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    fn query_readonly(&self, req: &QueryRequest) -> Result<QueryResult, StoreError> {
        if let Some(ref path) = self.db_path {
            return execute_sandboxed_sql_file(path, req);
        }
        if let Some(ref ro) = self.memory_ro {
            let guard = ro
                .lock()
                .map_err(|_| StoreError::Other("SQLite read mutex poisoned".to_string()))?;
            return execute_sandboxed_sql_on_conn(&guard, req, self.in_memory_fallback);
        }
        if let Some(ref wr) = self.writer {
            let guard = wr
                .lock()
                .map_err(|_| StoreError::Other("SQLite writer mutex poisoned".to_string()))?;
            return execute_sandboxed_sql_on_conn(&guard, req, self.in_memory_fallback);
        }
        Err(StoreError::Other(
            "SQLite store unavailable for read-only query".to_string(),
        ))
    }

    fn checkpoint(&self) -> Result<(), StoreError> {
        if self.readonly {
            return Ok(());
        }
        let conn = self.lock_writer()?;
        let _ = conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
        Ok(())
    }
}

const INSERT_NODE_SQL: &str = "\
INSERT INTO nodes ( \
    id, name, qualified_name, kind, file, \
    start_line, start_col, end_line, end_col, start_byte, end_byte, \
    contract_signature, contract_mutated, scip_symbol, search_tokens, \
    cognitive_load, cyclomatic, fan_in, fan_out, param_count, sloc, \
    loop_count, loop_depth, transitive_loop_depth, linear_scan_in_loop, \
    alloc_in_loop, is_recursive, \
    is_hydrated, captured_at, exec_time_p50, exec_time_p95, exec_time_p99, \
    alloc_delta_kb, invocation_count, cpu_percent, is_hot_path, \
    is_bottleneck, bottleneck_reason \
) VALUES ( \
    ?1, ?2, ?3, ?4, ?5, \
    ?6, ?7, ?8, ?9, ?10, ?11, \
    ?12, ?13, ?14, ?15, \
    ?16, ?17, ?18, ?19, ?20, ?21, \
    ?22, ?23, ?24, ?25, \
    ?26, ?27, \
    ?28, ?29, ?30, ?31, ?32, \
    ?33, ?34, ?35, ?36, \
    ?37, ?38 \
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
    bottleneck_reason = excluded.bottleneck_reason";

const UPSERT_EDGE_GUARDED_SQL: &str = "\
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

const UPSERT_FILE_HASH_SQL: &str = "\
INSERT OR REPLACE INTO file_hashes (file, xxhash64, byte_len, mtime_ns, indexed_at) \
VALUES (?1, ?2, ?3, ?4, ?5)";

fn bind_and_exec_node(
    stmt: &mut rusqlite::CachedStatement<'_>,
    node: &ChronosNode,
    file_norm: &str,
) -> Result<(), rusqlite::Error> {
    let search_tokens = build_search_tokens(node);
    let t = node.telemetry.as_ref();
    let captured_at = t.map(|x| x.captured_at.to_rfc3339());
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
    ])?;
    Ok(())
}

fn exec_edge_upsert(
    stmt: &mut rusqlite::CachedStatement<'_>,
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

#[allow(clippy::too_many_arguments)]
fn write_graph_meta_tx(
    tx: &rusqlite::Transaction<'_>,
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

fn row_to_chronos_node(r: &rusqlite::Row<'_>) -> Result<ChronosNode, rusqlite::Error> {
    let id: String = r.get(0)?;
    let name: String = r.get(1)?;
    let qualified_name: String = r.get(2)?;
    let kind_str: String = r.get(3)?;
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

    Ok(ChronosNode {
        id: NodeId(id),
        kind: str_to_node_kind(&kind_str),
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
    })
}

fn build_safe_fts_query(raw: &str) -> String {
    let terms: Vec<String> = raw
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .map(|tok| format!("\"{}\"*", tok.replace('"', "")))
        .collect();
    terms.join(" AND ")
}

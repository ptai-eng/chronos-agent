//! `SqliteGraphStore` — Transactional WAL + FTS5 implementation of `GraphStore` (ADR-001).

use super::{
    migration::{prepare_sqlite_storage, MigrationReport},
    schema_ddl::{edge_kind_to_str, init_writer_schema},
    sqlite_codec::{
        bind_and_exec_node, build_safe_fts_query, collect_pre_delete_call_neighbors_tx,
        exec_edge_upsert, exec_telemetry_upsert, load_edge_row_into_graph, row_to_chronos_node,
        row_to_co_change, row_to_file_hash, row_to_fts_hit, sync_affected_neighbor_metrics_tx,
        write_graph_meta_tx, INSERT_NODE_SQL, SEARCH_FTS_SQL, SELECT_EDGES_SQL, SELECT_NODES_SQL,
        UPSERT_CO_CHANGE_SQL, UPSERT_EDGE_GUARDED_SQL, UPSERT_FILE_HASH_SQL, UPSERT_TELEMETRY_SQL,
    },
    sqlite_query::{execute_sandboxed_sql_file, execute_sandboxed_sql_on_conn},
    sqlite_v4::{load_v4_into_graph, replace_all_v4_tx, sync_delta_v4_tx, upsert_coverage_batch_tx},
    FileDelta, FileHashRecord, FtsHit, GraphPersistBatch, GraphStore, LoadReport, PersistStats,
    QueryRequest, QueryResult, ScipOverlayBatch, StoreError, TelemetryUpsertRow,
};
use crate::graph::{
    git_coupling::CoChangePair,
    schema::{ChronosGraph, FileCoverageRecord, NodeCoverageSnapshot, NodeId},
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
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
                for row in rows {
                    let (k, v) = row?;
                    meta_map.insert(k, v);
                }
            }

            let node_est: usize = conn
                .query_row("SELECT COUNT(*) FROM nodes", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize;
            let edge_est: usize = conn
                .query_row("SELECT COUNT(*) FROM edges", [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize;
            graph.reserve_capacity(node_est, edge_est);

            let mut nodes_loaded = 0usize;
            {
                let mut stmt = conn.prepare(SELECT_NODES_SQL)?;
                let rows = stmt.query_map([], row_to_chronos_node)?;
                for row in rows {
                    graph.insert_loaded_node(row?);
                    nodes_loaded += 1;
                }
            }

            let mut edges_loaded = 0usize;
            {
                let mut stmt = conn.prepare(SELECT_EDGES_SQL)?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    if load_edge_row_into_graph(row, graph)? {
                        edges_loaded += 1;
                    }
                }
            }
            graph.finish_bulk_load();
            load_v4_into_graph(conn, graph)?;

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
            let mut stmt = tx.prepare_cached(UPSERT_CO_CHANGE_SQL)?;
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
        replace_all_v4_tx(&tx, snapshot.graph)?;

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

        let incremental_fts = deltas.len() <= 64;
        let mut nodes_written = 0usize;
        let mut edges_written = 0usize;
        let pre_neighbors = collect_pre_delete_call_neighbors_tx(&tx, deltas)?;

        {
            let mut sel_fts = tx.prepare_cached(
                "SELECT seq, name, qualified_name, search_tokens, file, contract_signature \
                 FROM nodes WHERE file = ?1",
            )?;
            let mut del_fts = tx.prepare_cached(
                "INSERT INTO fts_nodes(fts_nodes, rowid, name, qualified_name, search_tokens, file, contract_signature) \
                 VALUES('delete', ?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut ins_fts = tx.prepare_cached(
                "INSERT INTO fts_nodes(rowid, name, qualified_name, search_tokens, file, contract_signature) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut del_nodes = tx.prepare_cached("DELETE FROM nodes WHERE file = ?1")?;
            let mut ins_node = tx.prepare_cached(INSERT_NODE_SQL)?;
            let mut upsert_hash = tx.prepare_cached(UPSERT_FILE_HASH_SQL)?;
            let mut del_hash = tx.prepare_cached("DELETE FROM file_hashes WHERE file = ?1")?;

            // Pass 1: Evict old nodes (maintaining external-content FTS5 incrementally for small deltas)
            // and insert new nodes for every touched file first so cross-file edges satisfy FK constraints.
            for delta in deltas {
                if incremental_fts {
                    let old_rows: Vec<(i64, String, String, String, String, Option<String>)> = sel_fts
                        .query_map([&delta.file_rel], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                        })?
                        .collect::<Result<_, _>>()?;
                    for (seq, name, qn, tok, file, sig) in old_rows {
                        del_fts.execute(params![seq, name, qn, tok, file, sig])?;
                    }
                }
                del_nodes.execute([&delta.file_rel])?;
                let mut sorted_nodes = delta.nodes.clone();
                sorted_nodes.sort_by(|a, b| a.id.0.cmp(&b.id.0));
                for node in sorted_nodes {
                    bind_and_exec_node(&mut ins_node, node, &delta.file_rel)?;
                    nodes_written += 1;
                }
                if incremental_fts {
                    let new_rows: Vec<(i64, String, String, String, String, Option<String>)> = sel_fts
                        .query_map([&delta.file_rel], |r| {
                            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))
                        })?
                        .collect::<Result<_, _>>()?;
                    for (seq, name, qn, tok, file, sig) in new_rows {
                        ins_fts.execute(params![seq, name, qn, tok, file, sig])?;
                    }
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

        sync_affected_neighbor_metrics_tx(&tx, deltas, pre_neighbors)?;
        sync_delta_v4_tx(&tx, deltas)?;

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

        if !incremental_fts {
            tx.execute("INSERT INTO fts_nodes(fts_nodes) VALUES('rebuild')", [])?;
        }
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
        if !overlay.upsert_nodes.is_empty() {
            let mut ins_node = tx.prepare_cached(INSERT_NODE_SQL)?;
            let mut sel_seq = tx.prepare_cached(
                "SELECT seq, name, qualified_name, search_tokens, file, contract_signature \
                 FROM nodes WHERE id = ?1",
            )?;
            let mut del_fts = tx.prepare_cached(
                "INSERT INTO fts_nodes(fts_nodes, rowid, name, qualified_name, search_tokens, file, contract_signature) \
                 VALUES('delete', ?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut ins_fts = tx.prepare_cached(
                "INSERT INTO fts_nodes(rowid, name, qualified_name, search_tokens, file, contract_signature) \
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (file_rel, node) in overlay.upsert_nodes {
                if let Ok((seq, name, qn, tok, file, sig)) = sel_seq.query_row([&node.id.0], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                }) {
                    del_fts.execute(params![seq, name, qn, tok, file, sig])?;
                }
                bind_and_exec_node(&mut ins_node, node, file_rel)?;
                if let Ok((seq, name, qn, tok, file, sig)) = sel_seq.query_row([&node.id.0], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                }) {
                    ins_fts.execute(params![seq, name, qn, tok, file, sig])?;
                }
                nodes_written += 1;
            }
        }
        {
            let mut upd_node =
                tx.prepare_cached("UPDATE nodes SET scip_symbol = ?1 WHERE id = ?2")?;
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
            let rows = stmt.query_map([], row_to_file_hash)?;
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
            let mut stmt = tx.prepare_cached(UPSERT_TELEMETRY_SQL)?;
            for row in rows {
                updated += exec_telemetry_upsert(&mut stmt, row)?;
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('last_hydrated', ?1)",
            [last_hydrated],
        )?;
        tx.commit()?;
        Ok(updated)
    }

    fn upsert_coverage_batch(
        &self,
        files: &[FileCoverageRecord],
        nodes: &[(NodeId, NodeCoverageSnapshot)],
    ) -> Result<usize, StoreError> {
        let mut conn = self.lock_writer()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let updated = upsert_coverage_batch_tx(&tx, files, nodes)?;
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
            let rows = stmt.query_map([], row_to_co_change)?;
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
            let mut stmt = tx.prepare_cached(UPSERT_CO_CHANGE_SQL)?;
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
            let mut stmt = conn.prepare(SEARCH_FTS_SQL)?;
            let rows = stmt.query_map(params![fts_expr, lim], row_to_fts_hit)?;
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

//! # ADR-001 `GraphStore` Trait & SQLite WAL/FTS5 Storage Foundation
//!
//! Defines the storage abstraction (`GraphStore`) behind CHRONOS's persistent graph
//! cache (`.chronos/graph.db`), incremental file-delta sync, SCIP overlay writes,
//! FTS5 lexical search, and 7-layer read-only SQL sandbox.

pub mod migration;
pub mod schema_ddl;
pub mod sqlite;
mod sqlite_codec;
pub mod sqlite_query;
mod sqlite_v4;

pub use migration::{
    is_symlink_or_reparse_point, prepare_sqlite_storage, validate_chronos_dir, MigrationReport,
};
pub use schema_ddl::GRAPH_SCHEMA_VERSION;
pub use sqlite::{SqliteGraphStore, DEFAULT_IN_MEMORY_SNAPSHOT_MAX_NODES};
pub use sqlite_query::{validate_readonly_sql, MAX_SQL_LENGTH};

use crate::ast::ts_parser::ImportRef;
use crate::graph::{
    git_coupling::CoChangePair,
    schema::{
        ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, FileCoverageRecord,
        NodeCoverageSnapshot, NodeId,
    },
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Structured errors returned by `GraphStore` implementations and the read-only SQL sandbox.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("OpenCypher syntax is removed in CHRONOS v2.0.0; use read-only SQLite SQL instead. {hint}")]
    CypherDeprecated { hint: String },

    #[error("Read-only SQL sandbox rejected query: {0}")]
    SandboxViolation(String),

    #[error("SQL query exceeds maximum allowed size ({len} bytes > {max} bytes)")]
    QueryTooLarge { len: usize, max: usize },

    #[error("SQL query exceeded execution budget ({elapsed_ms} ms / budget {budget_ms} ms)")]
    Timeout { elapsed_ms: u64, budget_ms: u64 },

    #[error("Unsafe storage path rejected: {0}")]
    UnsafePath(String),

    #[error("Write operation refused in --readonly mode: {0}")]
    ReadonlyViolation(String),

    #[error("Corrupt or unreadable SQLite graph database: {0}")]
    CorruptDatabase(String),

    #[error("Graph database schema version mismatch (found v{found}, expected v{expected})")]
    SchemaVersionMismatch { found: u32, expected: u32 },

    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("{0}")]
    Other(String),
}

/// Supported read-only query dialects (extensible via ADR-001).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum QueryDialect {
    #[default]
    Sql,
}

/// Bounded request for executing a read-only graph query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryRequest {
    pub dialect: QueryDialect,
    pub query: String,
    pub max_rows: usize,
    pub timeout_ms: u64,
    pub max_output_bytes: usize,
}

impl QueryRequest {
    /// Default MCP bounds: 200 rows (clamped <= 2,000), 2s deadline, 512 KiB output cap.
    pub fn mcp(query: impl Into<String>, max_rows: Option<usize>) -> Self {
        Self {
            dialect: QueryDialect::Sql,
            query: query.into(),
            max_rows: max_rows.unwrap_or(200).clamp(1, 2_000),
            timeout_ms: 2_000,
            max_output_bytes: 512 * 1024,
        }
    }

    /// Default CLI bounds: up to 5,000 rows, 5s deadline, 2 MiB output cap.
    pub fn cli(query: impl Into<String>, max_rows: Option<usize>) -> Self {
        Self {
            dialect: QueryDialect::Sql,
            query: query.into(),
            max_rows: max_rows.unwrap_or(200).clamp(1, 5_000),
            timeout_ms: 5_000,
            max_output_bytes: 2 * 1024 * 1024,
        }
    }
}

/// Structured result of a read-only graph query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<serde_json::Value>>,
    pub total_rows: usize,
    pub truncated: bool,
    pub elapsed_ms: u64,
    pub backend: &'static str,
    pub in_memory_fallback: bool,
}

/// Persisted incremental file-hash record (workspace-relative POSIX path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHashRecord {
    pub file: String,
    pub xxhash64: String,
    pub byte_len: u64,
    pub mtime_ns: i64,
    pub indexed_at: String,
}

/// Row payload for batch runtime telemetry hydration updates.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TelemetryUpsertRow {
    pub node_id: String,
    pub captured_at: String,
    pub exec_time_p50: f64,
    pub exec_time_p95: f64,
    pub exec_time_p99: f64,
    pub alloc_delta_kb: f64,
    pub invocation_count: u64,
    pub cpu_percent: f32,
    pub is_hot_path: bool,
    pub is_bottleneck: bool,
    pub bottleneck_reason: Option<String>,
}

/// Summary returned by `GraphStore::load_into_graph`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LoadReport {
    pub nodes_loaded: usize,
    pub edges_loaded: usize,
    pub co_changes_loaded: usize,
    pub schema_meta: HashMap<String, String>,
}

/// Summary returned by transactional write operations.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PersistStats {
    pub nodes_written: usize,
    pub edges_written: usize,
    pub files_updated: usize,
    pub elapsed_ms: u64,
}

/// Full-graph replacement payload committed in one `BEGIN IMMEDIATE` WAL transaction.
pub struct GraphPersistBatch<'a> {
    pub graph: &'a ChronosGraph,
    pub file_hashes: &'a [FileHashRecord],
    pub co_changes: Option<&'a [CoChangePair]>,
    pub cochange_head_sha: Option<&'a str>,
    pub scip_ingest_meta: Option<&'a str>,
}

/// File-scoped delta carrying both updated nodes and ALL surviving incident edges
/// (outgoing AND incoming) so `ON DELETE CASCADE` never drops inbound `scip`/`lsp`/`ast` edges.
pub struct FileDelta<'a> {
    pub file_rel: String,
    pub nodes: Vec<&'a ChronosNode>,
    pub incident_edges: Vec<(NodeId, NodeId, ChronosEdge)>,
    pub file_imports: &'a [ImportRef],
    pub file_hash: Option<&'a FileHashRecord>,
    pub resolved_call_sites: usize,
    pub external_calls: usize,
    pub unresolved_call_sites: usize,
}

impl<'a> FileDelta<'a> {
    /// Collect all live nodes belonging to `file_rel` and all live edges incident to them
    /// (both outgoing and incoming) from `graph`.
    pub fn from_graph(
        graph: &'a ChronosGraph,
        file_rel: impl Into<String>,
        file_hash: Option<&'a FileHashRecord>,
    ) -> Self {
        let file_rel = file_rel.into();
        let mut nodes = Vec::new();
        let mut file_node_ids: HashSet<NodeId> = HashSet::new();

        for node in graph.all_nodes() {
            if graph.normalize_file_path(&node.location.file) == file_rel {
                file_node_ids.insert(node.id.clone());
                nodes.push(node);
            }
        }

        let incident_edges = if file_node_ids.is_empty() {
            Vec::new()
        } else {
            graph.incident_edges_for_ids(&file_node_ids)
        };
        let file_imports = graph.file_imports(&file_rel);

        Self {
            file_rel,
            nodes,
            incident_edges,
            file_imports,
            file_hash,
            resolved_call_sites: graph.resolved_call_sites,
            external_calls: graph.external_calls,
            unresolved_call_sites: graph.unresolved_call_sites,
        }
    }
}

/// Node `scip_symbol` update applied by `apply_scip_overlay`.
#[derive(Debug, Clone)]
pub struct ScipNodeSymbolUpdate {
    pub node_id: String,
    pub scip_symbol: String,
}

/// Homonym AST edge to prune during SCIP overlay (never deletes `scip`/`lsp` edges).
#[derive(Debug, Clone)]
pub struct ScipEdgePrune {
    pub from_id: String,
    pub to_id: String,
    pub kind: EdgeKind,
}

/// Atomic SCIP overlay batch applied inside a single WAL transaction.
pub struct ScipOverlayBatch<'a> {
    pub upsert_nodes: &'a [(String, ChronosNode)],
    pub node_symbols: &'a [ScipNodeSymbolUpdate],
    pub prune_ast_edges: &'a [ScipEdgePrune],
    pub upsert_edges: &'a [(NodeId, NodeId, ChronosEdge)],
    pub scip_ingest_meta_json: &'a str,
}

/// Lexical search hit returned by FTS5 `fts_nodes`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FtsHit {
    pub id: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub file: String,
    pub rank: f64,
}

/// Compute the 64-bit `xxHash64` hex digest of raw bytes.
pub fn compute_bytes_xxhash64(bytes: &[u8]) -> String {
    let digest = xxhash_rust::xxh64::xxh64(bytes, 0);
    format!("{digest:016x}")
}

/// Compute the 64-bit `xxHash64` hex digest of a file's raw bytes.
pub fn compute_file_xxhash64(path: &std::path::Path) -> anyhow::Result<String> {
    let bytes = std::fs::read(path).map_err(|e| {
        anyhow::anyhow!("Failed to read file for xxHash64: {}: {e}", path.display())
    })?;
    Ok(compute_bytes_xxhash64(&bytes))
}

/// Build a `FileHashRecord` from an already-computed `xxhash64` digest and on-disk metadata.
pub fn build_file_hash_record(
    file_rel: impl Into<String>,
    abs_path: &std::path::Path,
    xxhash64: String,
) -> FileHashRecord {
    let (byte_len, mtime_ns) = std::fs::metadata(abs_path)
        .map(|m| {
            let len = m.len();
            let ns = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
                .unwrap_or(0);
            (len, ns)
        })
        .unwrap_or((0, 0));
    FileHashRecord {
        file: file_rel.into(),
        xxhash64,
        byte_len,
        mtime_ns,
        indexed_at: chrono::Utc::now().to_rfc3339(),
    }
}

/// Storage backend trait for CHRONOS's persistent 5D code graph (ADR-001).
pub trait GraphStore: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn is_readonly(&self) -> bool;
    fn schema_version(&self) -> Result<u32, StoreError>;

    fn load_into_graph(&self, graph: &mut ChronosGraph) -> Result<LoadReport, StoreError>;
    fn replace_all(&self, snapshot: &GraphPersistBatch<'_>) -> Result<PersistStats, StoreError>;
    fn apply_file_delta(&self, delta: &FileDelta<'_>) -> Result<PersistStats, StoreError>;
    fn apply_multi_file_delta(&self, deltas: &[FileDelta<'_>]) -> Result<PersistStats, StoreError>;
    fn apply_scip_overlay(&self, overlay: &ScipOverlayBatch<'_>) -> Result<PersistStats, StoreError>;

    fn load_file_hashes(&self) -> Result<HashMap<String, FileHashRecord>, StoreError>;
    fn upsert_telemetry_batch(
        &self,
        rows: &[TelemetryUpsertRow],
        last_hydrated: &str,
    ) -> Result<usize, StoreError>;
    fn upsert_coverage_batch(
        &self,
        files: &[FileCoverageRecord],
        nodes: &[(NodeId, NodeCoverageSnapshot)],
    ) -> Result<usize, StoreError>;

    fn load_co_changes(&self) -> Result<(Vec<CoChangePair>, Option<String>), StoreError>;
    fn replace_co_changes(
        &self,
        pairs: &[CoChangePair],
        head_sha: Option<&str>,
    ) -> Result<usize, StoreError>;

    fn search_fts(&self, query: &str, limit: usize) -> Result<Vec<FtsHit>, StoreError>;
    fn query_readonly(&self, req: &QueryRequest) -> Result<QueryResult, StoreError>;
    fn checkpoint(&self) -> Result<(), StoreError>;
}

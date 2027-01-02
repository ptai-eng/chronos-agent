//! SQLite WAL + FTS5 schema DDL (`PRAGMA user_version = 4`) and canonical enum encoders.

use crate::graph::schema::{ChronosNode, EdgeKind, NodeKind};
use rusqlite::Connection;

/// Current SQLite graph storage schema version (`PRAGMA user_version = 4`).
pub const GRAPH_SCHEMA_VERSION: u32 = 4;

/// Writer connection pragmas tuned for Windows + Unix WAL concurrency & safety.
pub const WRITER_PRAGMAS_SQL: &str = "
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;
PRAGMA foreign_keys = ON;
PRAGMA temp_store = MEMORY;
PRAGMA cache_size = -16000;
PRAGMA wal_autocheckpoint = 1000;
PRAGMA trusted_schema = OFF;
";

/// Normalized SQLite schema (v4) with lossless edges, `file_imports`, `file_coverage`,
/// 5 node coverage columns, non-FK `co_changes`, and external-content FTS5.
pub const SCHEMA_DDL_SQL: &str = "
CREATE TABLE IF NOT EXISTS schema_meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS nodes (
    seq INTEGER PRIMARY KEY,
    id TEXT NOT NULL UNIQUE,
    name TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('File','Class','Function','ApiRoute','TypeDefinition','TestCase')),
    file TEXT NOT NULL,
    start_line INTEGER NOT NULL,
    start_col INTEGER NOT NULL DEFAULT 0,
    end_line INTEGER NOT NULL,
    end_col INTEGER NOT NULL DEFAULT 0,
    start_byte INTEGER NOT NULL DEFAULT 0,
    end_byte INTEGER NOT NULL DEFAULT 0,
    contract_signature TEXT,
    contract_mutated INTEGER NOT NULL DEFAULT 0,
    scip_symbol TEXT,
    search_tokens TEXT NOT NULL DEFAULT '',
    cognitive_load REAL NOT NULL DEFAULT 0.0,
    cyclomatic INTEGER NOT NULL DEFAULT 0,
    fan_in INTEGER NOT NULL DEFAULT 0,
    fan_out INTEGER NOT NULL DEFAULT 0,
    param_count INTEGER NOT NULL DEFAULT 0,
    sloc INTEGER NOT NULL DEFAULT 0,
    loop_count INTEGER NOT NULL DEFAULT 0,
    loop_depth INTEGER NOT NULL DEFAULT 0,
    transitive_loop_depth INTEGER NOT NULL DEFAULT 0,
    linear_scan_in_loop INTEGER NOT NULL DEFAULT 0,
    alloc_in_loop INTEGER NOT NULL DEFAULT 0,
    is_recursive INTEGER NOT NULL DEFAULT 0,
    is_hydrated INTEGER NOT NULL DEFAULT 0,
    captured_at TEXT,
    exec_time_p50 REAL NOT NULL DEFAULT 0.0,
    exec_time_p95 REAL NOT NULL DEFAULT 0.0,
    exec_time_p99 REAL NOT NULL DEFAULT 0.0,
    alloc_delta_kb REAL NOT NULL DEFAULT 0.0,
    invocation_count INTEGER NOT NULL DEFAULT 0,
    cpu_percent REAL NOT NULL DEFAULT 0.0,
    is_hot_path INTEGER NOT NULL DEFAULT 0,
    is_bottleneck INTEGER NOT NULL DEFAULT 0,
    bottleneck_reason TEXT,
    line_coverage_pct REAL,
    covered_lines INTEGER NOT NULL DEFAULT 0,
    coverable_lines INTEGER NOT NULL DEFAULT 0,
    branch_coverage_pct REAL,
    coverage_hydrated INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS edges (
    from_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    to_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('CALLS','CONTAINS','EXPOSES','IMPORTS','IMPLEMENTS','TESTS','CO_CHANGES_WITH')),
    provenance TEXT NOT NULL DEFAULT 'ast' CHECK (provenance IN ('ast','scip','lsp')),
    call_site_line INTEGER,
    call_site_lines TEXT NOT NULL DEFAULT '[]',
    call_loop_depth INTEGER NOT NULL DEFAULT 0,
    coverage_traced INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (from_id, to_id, kind)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS file_hashes (
    file TEXT PRIMARY KEY,
    xxhash64 TEXT NOT NULL,
    byte_len INTEGER NOT NULL DEFAULT 0,
    mtime_ns INTEGER NOT NULL DEFAULT 0,
    indexed_at TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS file_imports (
    file TEXT NOT NULL,
    ord INTEGER NOT NULL,
    source_module TEXT NOT NULL,
    imported_names_json TEXT NOT NULL,
    line INTEGER NOT NULL,
    PRIMARY KEY (file, ord)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS file_coverage (
    file TEXT PRIMARY KEY,
    format TEXT NOT NULL,
    content_hash TEXT NOT NULL DEFAULT '',
    lines_found INTEGER NOT NULL,
    lines_hit INTEGER NOT NULL,
    branches_found INTEGER NOT NULL,
    branches_hit INTEGER NOT NULL,
    covered_lines_json TEXT NOT NULL DEFAULT '[]',
    uncovered_lines_json TEXT NOT NULL DEFAULT '[]',
    hydrated_at TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS co_changes (
    file_a TEXT NOT NULL,
    file_b TEXT NOT NULL,
    shared_commits INTEGER NOT NULL,
    confidence_pct INTEGER NOT NULL CHECK (confidence_pct BETWEEN 0 AND 100),
    PRIMARY KEY (file_a, file_b)
) WITHOUT ROWID;

CREATE VIRTUAL TABLE IF NOT EXISTS fts_nodes USING fts5(
    name,
    qualified_name,
    search_tokens,
    file,
    contract_signature,
    content='nodes',
    content_rowid='seq',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE INDEX IF NOT EXISTS idx_nodes_file ON nodes(file);
CREATE INDEX IF NOT EXISTS idx_nodes_name ON nodes(name);
CREATE INDEX IF NOT EXISTS idx_nodes_kind_loop ON nodes(kind, transitive_loop_depth DESC, linear_scan_in_loop DESC);
CREATE INDEX IF NOT EXISTS idx_nodes_p99_hot ON nodes(is_hydrated, exec_time_p99 DESC, is_hot_path);
CREATE INDEX IF NOT EXISTS idx_nodes_scip_symbol ON nodes(scip_symbol) WHERE scip_symbol IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_edges_to_kind ON edges(to_id, kind);
CREATE INDEX IF NOT EXISTS idx_co_changes_file_b ON co_changes(file_b);
CREATE INDEX IF NOT EXISTS idx_file_imports_source ON file_imports(source_module);
";

/// Apply writer pragmas and initialize schema v4 + `PRAGMA user_version = 4`.
pub fn init_writer_schema(conn: &Connection) -> Result<(), rusqlite::Error> {
    conn.execute_batch(WRITER_PRAGMAS_SQL)?;
    conn.execute_batch(SCHEMA_DDL_SQL)?;
    conn.pragma_update(None, "user_version", GRAPH_SCHEMA_VERSION)?;
    conn.execute(
        "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('schema_version', ?1)",
        [GRAPH_SCHEMA_VERSION.to_string()],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO schema_meta (key, value) VALUES ('chronos_version', ?1)",
        [env!("CARGO_PKG_VERSION")],
    )?;
    Ok(())
}

pub fn node_kind_to_str(kind: &NodeKind) -> &'static str {
    match kind {
        NodeKind::File => "File",
        NodeKind::Class => "Class",
        NodeKind::Function => "Function",
        NodeKind::ApiRoute => "ApiRoute",
        NodeKind::TypeDefinition => "TypeDefinition",
        NodeKind::TestCase => "TestCase",
    }
}

pub fn str_to_node_kind(raw: &str) -> NodeKind {
    match raw {
        "File" => NodeKind::File,
        "Class" => NodeKind::Class,
        "ApiRoute" => NodeKind::ApiRoute,
        "TypeDefinition" => NodeKind::TypeDefinition,
        "TestCase" => NodeKind::TestCase,
        _ => NodeKind::Function,
    }
}

pub fn edge_kind_to_str(kind: &EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Calls => "CALLS",
        EdgeKind::Contains => "CONTAINS",
        EdgeKind::Exposes => "EXPOSES",
        EdgeKind::Imports => "IMPORTS",
        EdgeKind::Implements => "IMPLEMENTS",
        EdgeKind::Tests => "TESTS",
        EdgeKind::CoChangesWith => "CO_CHANGES_WITH",
    }
}

pub fn str_to_edge_kind(raw: &str) -> Option<EdgeKind> {
    match raw {
        "CALLS" => Some(EdgeKind::Calls),
        "CONTAINS" => Some(EdgeKind::Contains),
        "EXPOSES" => Some(EdgeKind::Exposes),
        "IMPORTS" => Some(EdgeKind::Imports),
        "IMPLEMENTS" => Some(EdgeKind::Implements),
        "TESTS" => Some(EdgeKind::Tests),
        "CO_CHANGES_WITH" => Some(EdgeKind::CoChangesWith),
        _ => None,
    }
}

/// Split camelCase, PascalCase, snake_case, and path delimiters into whitespace-delimited
/// lowercase tokens for high-recall FTS5 matching.
pub fn build_search_tokens(node: &ChronosNode) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let file_str = node.location.file.to_string_lossy();
    let inputs = [
        node.name.as_str(),
        node.qualified_name.as_str(),
        file_str.as_ref(),
        node.contract_signature.as_deref().unwrap_or(""),
    ];

    for input in inputs {
        let mut current = String::new();
        let mut prev_lower = false;
        for ch in input.chars() {
            if ch.is_ascii_alphanumeric() {
                let is_upper = ch.is_ascii_uppercase();
                if is_upper && prev_lower && !current.is_empty() {
                    tokens.push(current.to_ascii_lowercase());
                    current.clear();
                }
                current.push(ch);
                prev_lower = ch.is_ascii_lowercase();
            } else {
                if !current.is_empty() {
                    tokens.push(current.to_ascii_lowercase());
                    current.clear();
                }
                prev_lower = false;
            }
        }
        if !current.is_empty() {
            tokens.push(current.to_ascii_lowercase());
        }
    }

    tokens.sort();
    tokens.dedup();
    tokens.join(" ")
}

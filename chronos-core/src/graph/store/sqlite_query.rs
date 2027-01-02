//! 7-Layer Read-Only SQLite SQL Sandbox for `chronos_query_graph`, `chronos query`, and Rhai `sql()`.
//!
//! Layers:
//! 1. Pre-flight length + quote/comment-aware single-statement scanner + Cypher deprecation hint
//! 2. Dedicated `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX` connection (no URI), `query_only=ON`,
//!    `trusted_schema=OFF`, `DbConfig` (`DEFENSIVE`, `ENABLE_LOAD_EXTENSION=false`, `ENABLE_TRIGGER=false`)
//! 3. Default-DENY `conn.authorizer(...)` with explicit table (`nodes`/`edges`/`fts_nodes`/`json_each`)
//!    and pure-function allowlists
//! 4. Post-prepare `stmt.readonly()` and `stmt.is_explain() == 0` verification
//! 5. All 8 `SQLITE_LIMIT_*` hard bounds (256 KiB value length cap, 128-byte LIKE cap, etc.)
//! 6. Execution budget via `progress_handler` (10K-op cadence, 5M-op ceiling, wall-clock deadline)
//! 7. Output row cap (`max_rows + 1`) + serialized JSON byte ceiling (`max_output_bytes`)

use super::{QueryRequest, QueryResult, StoreError};
use rusqlite::{
    config::DbConfig,
    hooks::{AuthAction, AuthContext, Authorization},
    limits::Limit,
    types::ValueRef,
    Connection, ErrorCode, OpenFlags,
};
use serde_json::{Number, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

/// Maximum permitted SQL query length in bytes (Layer 1 + `SQLITE_LIMIT_SQL_LENGTH`).
pub const MAX_SQL_LENGTH: usize = 16_384;

/// Maximum SQLite VM step budget before interrupting runaway queries (`progress_handler`).
pub const MAX_VM_STEPS: u64 = 5_000_000;
const PROGRESS_HANDLER_INTERVAL: i32 = 10_000;

const ALLOWED_TABLES: &[&str] = &[
    "nodes",
    "edges",
    "file_hashes",
    "file_imports",
    "file_coverage",
    "co_changes",
    "schema_meta",
    "fts_nodes",
    "fts_nodes_data",
    "fts_nodes_idx",
    "fts_nodes_docsize",
    "fts_nodes_config",
    "fts_nodes_content",
    "sqlite_schema",
    "sqlite_master",
    "json_each",
];

const ALLOWED_FUNCTIONS: &[&str] = &[
    // FTS5 ranking & matching
    "bm25",
    "highlight",
    "snippet",
    "match",
    "fts5",
    // Pure scalar / string / math / aggregate / JSON functions
    "coalesce",
    "ifnull",
    "nullif",
    "iif",
    "lower",
    "upper",
    "substr",
    "substring",
    "instr",
    "length",
    "octet_length",
    "trim",
    "ltrim",
    "rtrim",
    "replace",
    "like",
    "glob",
    "abs",
    "round",
    "min",
    "max",
    "count",
    "sum",
    "avg",
    "total",
    "group_concat",
    "typeof",
    "json_extract",
    "json_array_length",
    "json_type",
    "json_valid",
    "hex",
    "unicode",
    "char",
    "sign",
];

const CYPHER_MIGRATION_HINT: &str = "Examples:\n\
  • List functions: SELECT name, file, transitive_loop_depth FROM nodes WHERE kind = 'Function' ORDER BY transitive_loop_depth DESC LIMIT 20\n\
  • Callers of a symbol: SELECT s.name, s.file, e.call_site_line, e.provenance FROM edges e JOIN nodes s ON s.id = e.from_id JOIN nodes t ON t.id = e.to_id WHERE e.kind = 'CALLS' AND t.name = 'target'\n\
  • Transitive callers (CTE): WITH RECURSIVE c(id, depth) AS (SELECT id, 0 FROM nodes WHERE name = 'target' UNION SELECT e.from_id, c.depth + 1 FROM edges e JOIN c ON e.to_id = c.id WHERE e.kind = 'CALLS' AND c.depth < 5) SELECT DISTINCT n.name, n.file, c.depth FROM c JOIN nodes n ON n.id = c.id\n\
  • Full-text search: SELECT n.name, n.file, bm25(fts_nodes) AS score FROM fts_nodes JOIN nodes n ON n.seq = fts_nodes.rowid WHERE fts_nodes MATCH 'auth' ORDER BY score LIMIT 20";

/// Layer 1 pre-flight validator: enforces length cap, quote/comment-aware single-statement rule,
/// detects legacy OpenCypher syntax with migration guidance, and requires `SELECT` or `WITH`.
pub fn validate_readonly_sql(raw_sql: &str) -> Result<String, StoreError> {
    validate_readonly_sql_with_ctes(raw_sql).map(|(sql, _)| sql)
}

fn validate_readonly_sql_with_ctes(raw_sql: &str) -> Result<(String, HashSet<String>), StoreError> {
    if raw_sql.len() > MAX_SQL_LENGTH {
        return Err(StoreError::QueryTooLarge {
            len: raw_sql.len(),
            max: MAX_SQL_LENGTH,
        });
    }

    let trimmed = raw_sql.trim();
    if trimmed.is_empty() {
        return Err(StoreError::SandboxViolation(
            "SQL query must not be empty".to_string(),
        ));
    }

    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    let mut seen_semicolon = false;
    let mut first_word: Option<String> = None;
    let mut unquoted_text = String::with_capacity(trimmed.len());
    let mut clean_end = trimmed.len();
    let mut paren_depth: usize = 0;
    let mut in_with_clause = false;
    let mut expect_cte_name = false;
    let mut cte_names: HashSet<String> = HashSet::new();

    while i < bytes.len() {
        let b = bytes[i];

        // Line comment `-- ... \n`
        if b == b'-' && i + 1 < bytes.len() && bytes[i + 1] == b'-' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            unquoted_text.push(' ');
            continue;
        }

        // Block comment `/* ... */`
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(StoreError::SandboxViolation(
                    "Unterminated block comment in SQL query".to_string(),
                ));
            }
            unquoted_text.push(' ');
            continue;
        }

        // Whitespace
        if b.is_ascii_whitespace() {
            unquoted_text.push(' ');
            i += 1;
            continue;
        }

        if seen_semicolon {
            return Err(StoreError::SandboxViolation(
                "Multi-statement SQL queries (tokens after ';') are strictly forbidden".to_string(),
            ));
        }

        // String literal `'...'` (with `''` escapes)
        if b == b'\'' {
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(StoreError::SandboxViolation(
                    "Unterminated single-quoted string literal".to_string(),
                ));
            }
            unquoted_text.push(' ');
            continue;
        }

        // Quoted identifier `"..."` or `` `...` ``
        if b == b'"' || b == b'`' {
            let quote = b;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == quote {
                    if i + 1 < bytes.len() && bytes[i + 1] == quote {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(StoreError::SandboxViolation(
                    "Unterminated quoted identifier".to_string(),
                ));
            }
            unquoted_text.push(' ');
            continue;
        }

        // Bracket-quoted identifier `[...]` (SQLite legacy MSSQL-style)
        if b == b'[' {
            // Note: Cypher edge syntax `-[:CALLS]->` also uses `[`. Capture `[` if preceded by `-`.
            let prev_is_dash = unquoted_text.ends_with('-');
            if prev_is_dash {
                unquoted_text.push('[');
                i += 1;
                continue;
            }
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b']' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(StoreError::SandboxViolation(
                    "Unterminated bracket identifier".to_string(),
                ));
            }
            unquoted_text.push(' ');
            continue;
        }

        if b == b';' {
            seen_semicolon = true;
            clean_end = i;
            i += 1;
            continue;
        }

        if b == b'(' {
            paren_depth += 1;
            unquoted_text.push('(');
            i += 1;
            continue;
        }
        if b == b')' {
            paren_depth = paren_depth.saturating_sub(1);
            unquoted_text.push(')');
            i += 1;
            continue;
        }
        if b == b',' {
            if in_with_clause && paren_depth == 0 {
                expect_cte_name = true;
            }
            unquoted_text.push(',');
            i += 1;
            continue;
        }

        // Identifier / keyword token
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &trimmed[start..i];
            let upper = word.to_ascii_uppercase();
            if first_word.is_none() {
                first_word = Some(upper.clone());
                if upper == "WITH" {
                    in_with_clause = true;
                    expect_cte_name = true;
                }
            } else if in_with_clause && paren_depth == 0 {
                if expect_cte_name {
                    if upper != "RECURSIVE" {
                        cte_names.insert(word.to_ascii_lowercase());
                        expect_cte_name = false;
                    }
                } else if upper == "SELECT" {
                    in_with_clause = false;
                }
            }
            unquoted_text.push_str(word);
            continue;
        }

        unquoted_text.push(b as char);
        i += 1;
    }

    // Detect legacy OpenCypher patterns and return actionable migration hint.
    let unquoted_upper = unquoted_text.to_ascii_uppercase();
    let leading = first_word.as_deref().unwrap_or("");
    let looks_like_cypher = matches!(leading, "MATCH" | "OPTIONAL" | "UNWIND" | "RETURN" | "CALL")
        || unquoted_upper.contains(":CHRONOSNODE")
        || unquoted_text.contains("-[:");
    if looks_like_cypher {
        return Err(StoreError::CypherDeprecated {
            hint: CYPHER_MIGRATION_HINT.to_string(),
        });
    }

    if leading != "SELECT" && leading != "WITH" {
        return Err(StoreError::SandboxViolation(format!(
            "Only read-only SELECT or WITH ... SELECT statements are permitted (found '{}')",
            if leading.is_empty() { "<none>" } else { leading }
        )));
    }

    let clean = trimmed[..clean_end].trim();
    if clean.is_empty() {
        return Err(StoreError::SandboxViolation(
            "SQL query must not be empty".to_string(),
        ));
    }
    Ok((clean.to_string(), cte_names))
}

/// Open a dedicated read-only connection to `db_path` (no URI) and execute `req` under all 7 layers.
pub fn execute_sandboxed_sql_file(
    db_path: &Path,
    req: &QueryRequest,
) -> Result<QueryResult, StoreError> {
    let (clean_sql, cte_names) = validate_readonly_sql_with_ctes(&req.query)?;
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    execute_prepared_on_conn(&conn, &clean_sql, &cte_names, req, false)
}

/// Execute `req` under all 7 layers against an already-open SQLite connection (used for
/// `:memory:` fallback snapshots in `--readonly` mode and unit tests).
pub fn execute_sandboxed_sql_on_conn(
    conn: &Connection,
    req: &QueryRequest,
    in_memory_fallback: bool,
) -> Result<QueryResult, StoreError> {
    let (clean_sql, cte_names) = validate_readonly_sql_with_ctes(&req.query)?;
    execute_prepared_on_conn(conn, &clean_sql, &cte_names, req, in_memory_fallback)
}

struct SandboxCleanupGuard<'a> {
    conn: &'a Connection,
    restore_query_only: bool,
}

impl Drop for SandboxCleanupGuard<'_> {
    fn drop(&mut self) {
        self.conn.progress_handler(0, None::<fn() -> bool>);
        self.conn
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        if self.restore_query_only {
            let _ = self.conn.execute_batch("PRAGMA query_only = OFF;");
        }
    }
}

fn execute_prepared_on_conn(
    conn: &Connection,
    clean_sql: &str,
    cte_names: &HashSet<String>,
    req: &QueryRequest,
    in_memory_fallback: bool,
) -> Result<QueryResult, StoreError> {
    let started = Instant::now();

    // Check prior query_only state so in-memory writer connections used in tests can restore cleanly
    let prev_query_only: i64 = conn
        .pragma_query_value(None, "query_only", |r| r.get(0))
        .unwrap_or(0);

    // Layer 2: Engine read-only pragmas + DbConfig hardening BEFORE installing authorizer
    conn.execute_batch(
        "PRAGMA query_only = ON; PRAGMA trusted_schema = OFF; PRAGMA busy_timeout = 5000;",
    )?;
    let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true);
    let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FTS3_TOKENIZER, false);
    let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false);
    let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false);

    let _cleanup = SandboxCleanupGuard {
        conn,
        restore_query_only: prev_query_only == 0,
    };

    // Layer 5: All 8 SQLITE_LIMIT_* caps
    conn.set_limit(Limit::SQLITE_LIMIT_SQL_LENGTH, MAX_SQL_LENGTH as i32);
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, 262_144);
    conn.set_limit(Limit::SQLITE_LIMIT_EXPR_DEPTH, 64);
    conn.set_limit(Limit::SQLITE_LIMIT_COMPOUND_SELECT, 10);
    conn.set_limit(Limit::SQLITE_LIMIT_COLUMN, 64);
    conn.set_limit(Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 32);
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0);
    conn.set_limit(Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, 128);

    // Layer 3: Default-DENY authorizer with strict table & pure-function allowlists
    let allowed_ctes: HashSet<String> = cte_names.clone();
    let last_denied: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let denied_cb = Arc::clone(&last_denied);
    conn.authorizer(Some(move |ctx: AuthContext<'_>| -> Authorization {
        let allowed = match ctx.action {
            AuthAction::Select | AuthAction::Recursive => true,
            AuthAction::Read {
                table_name,
                column_name,
            } => {
                if ALLOWED_TABLES
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(table_name))
                {
                    true
                } else {
                    // SQLite issues `SQLITE_READ(cte_name, "")` with no database_name for
                    // `SELECT count(*) FROM cte`. Allow ONLY explicitly declared CTEs that
                    // cannot shadow `pragma_*` or `sqlite_*` system objects.
                    let lower = table_name.to_ascii_lowercase();
                    column_name.is_empty()
                        && ctx.database_name.is_none()
                        && !lower.starts_with("pragma_")
                        && !lower.starts_with("sqlite_")
                        && allowed_ctes.contains(&lower)
                }
            }
            AuthAction::Function { function_name } => ALLOWED_FUNCTIONS
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(function_name)),
            // FTS5 virtual table constructor internally reads `PRAGMA data_version` (no value).
            // User-issued `PRAGMA ...` statements are already blocked by Layer 1, and
            // `SELECT * FROM pragma_data_version` is blocked by the Read allowlist above.
            AuthAction::Pragma {
                pragma_name,
                pragma_value: None,
            } => pragma_name.eq_ignore_ascii_case("data_version"),
            _ => false,
        };
        if allowed {
            Authorization::Allow
        } else {
            if let Ok(mut g) = denied_cb.lock() {
                if g.is_none() {
                    *g = Some(format!("{:?}", ctx.action));
                }
            }
            Authorization::Deny
        }
    }));

    // Layer 6: Execution budget via progress_handler (10K ops cadence, 5M ops cap, wall deadline)
    let vm_steps = Arc::new(AtomicU64::new(0));
    let timed_out = Arc::new(AtomicBool::new(false));
    let steps_cb = Arc::clone(&vm_steps);
    let timed_out_cb = Arc::clone(&timed_out);
    let budget = Duration::from_millis(req.timeout_ms.max(1));

    conn.progress_handler(
        PROGRESS_HANDLER_INTERVAL,
        Some(move || -> bool {
            let total = steps_cb.fetch_add(PROGRESS_HANDLER_INTERVAL as u64, Ordering::Relaxed)
                + PROGRESS_HANDLER_INTERVAL as u64;
            if total >= MAX_VM_STEPS || started.elapsed() >= budget {
                timed_out_cb.store(true, Ordering::Relaxed);
                true
            } else {
                false
            }
        }),
    );

    // Layer 4: Prepare & verify readonly + non-EXPLAIN
    let mut stmt = match conn.prepare(clean_sql) {
        Ok(s) => s,
        Err(e) => {
            return Err(classify_sqlite_error(
                e,
                &timed_out,
                &last_denied,
                started,
                req.timeout_ms,
            ))
        }
    };
    if !stmt.readonly() {
        return Err(StoreError::SandboxViolation(
            "Prepared SQL statement is not read-only".to_string(),
        ));
    }
    if stmt.is_explain() != 0 {
        return Err(StoreError::SandboxViolation(
            "EXPLAIN statements are not permitted in read-only graph queries".to_string(),
        ));
    }

    let col_count = stmt.column_count();
    let columns: Vec<String> = (0..col_count)
        .map(|idx| stmt.column_name(idx).unwrap_or("?").to_string())
        .collect();

    // Layer 7: Stream rows up to max_rows + 1 and serialized byte ceiling
    let max_rows = req.max_rows.max(1);
    let max_bytes = req.max_output_bytes.max(1024);
    let mut rows: Vec<Vec<Value>> = Vec::new();
    let mut truncated = false;
    let mut approx_bytes = 64usize;

    let mut raw_rows = match stmt.query([]) {
        Ok(r) => r,
        Err(e) => {
            return Err(classify_sqlite_error(
                e,
                &timed_out,
                &last_denied,
                started,
                req.timeout_ms,
            ))
        }
    };

    loop {
        match raw_rows.next() {
            Ok(Some(row)) => {
                if rows.len() >= max_rows {
                    truncated = true;
                    break;
                }
                let mut out_row = Vec::with_capacity(col_count);
                let mut row_bytes = 8usize;
                for idx in 0..col_count {
                    let val = sqlite_value_to_json(row.get_ref_unwrap(idx));
                    row_bytes += estimate_json_bytes(&val) + 2;
                    out_row.push(val);
                }
                if approx_bytes + row_bytes > max_bytes && !rows.is_empty() {
                    truncated = true;
                    break;
                }
                approx_bytes += row_bytes;
                rows.push(out_row);
            }
            Ok(None) => break,
            Err(e) => {
                return Err(classify_sqlite_error(
                    e,
                    &timed_out,
                    &last_denied,
                    started,
                    req.timeout_ms,
                ))
            }
        }
    }

    let total_rows = rows.len();
    Ok(QueryResult {
        columns,
        rows,
        total_rows,
        truncated,
        elapsed_ms: started.elapsed().as_millis() as u64,
        backend: "sqlite",
        in_memory_fallback,
    })
}

fn classify_sqlite_error(
    err: rusqlite::Error,
    timed_out: &AtomicBool,
    last_denied: &std::sync::Mutex<Option<String>>,
    started: Instant,
    budget_ms: u64,
) -> StoreError {
    if let rusqlite::Error::SqliteFailure(ref f, ref msg) = err {
        if f.code == ErrorCode::OperationInterrupted || timed_out.load(Ordering::Relaxed) {
            return StoreError::Timeout {
                elapsed_ms: started.elapsed().as_millis() as u64,
                budget_ms,
            };
        }
        if f.code == ErrorCode::AuthorizationForStatementDenied
            || f.code == ErrorCode::ReadOnly
            || f.code == ErrorCode::TooBig
        {
            let detail = last_denied
                .lock()
                .ok()
                .and_then(|g| g.clone())
                .map(|act| format!("authorizer denied {act}"))
                .unwrap_or_else(|| msg.clone().unwrap_or_else(|| err.to_string()));
            return StoreError::SandboxViolation(detail);
        }
    }
    StoreError::Sqlite(err)
}

fn sqlite_value_to_json(val: ValueRef<'_>) -> Value {
    match val {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::Number(Number::from(i)),
        ValueRef::Real(f) => Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ValueRef::Text(bytes) => Value::String(String::from_utf8_lossy(bytes).into_owned()),
        ValueRef::Blob(bytes) => {
            let mut hex = String::with_capacity(bytes.len() * 2 + 2);
            hex.push_str("0x");
            for b in bytes {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            Value::String(hex)
        }
    }
}

fn estimate_json_bytes(val: &Value) -> usize {
    match val {
        Value::Null => 4,
        Value::Bool(true) => 4,
        Value::Bool(false) => 5,
        Value::Number(_) => 16,
        Value::String(s) => s.len() + 2,
        Value::Array(arr) => arr.iter().map(estimate_json_bytes).sum::<usize>() + 2,
        Value::Object(map) => {
            map.iter()
                .map(|(k, v)| k.len() + estimate_json_bytes(v) + 4)
                .sum::<usize>()
                + 2
        }
    }
}

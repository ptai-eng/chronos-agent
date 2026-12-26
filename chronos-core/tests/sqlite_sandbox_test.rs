//! Gate G2 — Adversarial 7-Layer Read-Only SQLite Sandbox Test Suite.
//!
//! Proves that `chronos_query_graph` / `SqliteGraphStore::query_readonly` blocks 100%
//! of mutation, attach, pragma, extension, OOM, multi-statement, and DoS attack vectors
//! while allowing legitimate `WITH RECURSIVE`, FTS5 `MATCH`/`bm25`, and `json_each` queries.

use chronos_core::graph::schema::{
    ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, NodeId, NodeKind,
    SourceLocation,
};
use chronos_core::graph::store::{
    GraphPersistBatch, GraphStore, QueryRequest, SqliteGraphStore, StoreError,
    DEFAULT_IN_MEMORY_SNAPSHOT_MAX_NODES, MAX_SQL_LENGTH,
};

fn build_seeded_store() -> (tempfile::TempDir, SqliteGraphStore) {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = SqliteGraphStore::open(dir.path(), false).unwrap();

    let mut g = ChronosGraph::new();
    let a = ChronosNode::new(
        NodeId::new("src/auth.rs", "verifyToken", &NodeKind::Function),
        NodeKind::Function,
        "verifyToken",
        "auth::verifyToken",
        SourceLocation::lines("src/auth.rs", 10, 40),
    );
    let b = ChronosNode::new(
        NodeId::new("src/api.rs", "handleLogin", &NodeKind::Function),
        NodeKind::Function,
        "handleLogin",
        "api::handleLogin",
        SourceLocation::lines("src/api.rs", 5, 30),
    );
    let c = ChronosNode::new(
        NodeId::new("src/main.rs", "dispatchRequest", &NodeKind::Function),
        NodeKind::Function,
        "dispatchRequest",
        "main::dispatchRequest",
        SourceLocation::lines("src/main.rs", 1, 20),
    );

    let a_id = a.id.clone();
    let b_id = b.id.clone();
    let c_id = c.id.clone();
    g.add_node(a);
    g.add_node(b);
    g.add_node(c);

    g.add_edge(
        &c_id,
        &b_id,
        ChronosEdge {
            kind: EdgeKind::Calls,
            call_site_line: Some(12),
            call_site_lines: vec![12, 18],
            call_loop_depth: 1,
            coverage_traced: false,
            provenance: EdgeProvenance::Scip,
        },
    )
    .unwrap();
    g.add_edge(
        &b_id,
        &a_id,
        ChronosEdge {
            kind: EdgeKind::Calls,
            call_site_line: Some(22),
            call_site_lines: vec![22],
            call_loop_depth: 0,
            coverage_traced: false,
            provenance: EdgeProvenance::Ast,
        },
    )
    .unwrap();

    store
        .replace_all(&GraphPersistBatch {
            graph: &g,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        })
        .unwrap();
    (dir, store)
}

#[test]
fn sandbox_blocks_all_mutation_ddl_pragma_attach_and_function_attacks() {
    let (_dir, store) = build_seeded_store();

    let forbidden_queries = [
        // ATTACH / DETACH
        "ATTACH DATABASE ':memory:' AS aux",
        "DETACH DATABASE main",
        // PRAGMA statements & table-valued PRAGMA functions
        "PRAGMA user_version",
        "PRAGMA table_info(nodes)",
        "PRAGMA journal_mode = DELETE",
        "SELECT * FROM pragma_table_info('nodes')",
        "SELECT * FROM pragma_database_list",
        "SELECT * FROM pragma_compile_options",
        // VACUUM INTO / EXPLAIN
        "VACUUM INTO 'exfil.db'",
        "EXPLAIN SELECT * FROM nodes",
        "EXPLAIN QUERY PLAN SELECT * FROM nodes",
        // DDL / DML / TEMP objects
        "CREATE TEMP TABLE evil (x INT)",
        "CREATE TABLE evil (x INT)",
        "DROP TABLE nodes",
        "ALTER TABLE nodes ADD COLUMN pwn TEXT",
        "INSERT INTO nodes (id, name, qualified_name, kind, file, start_line, end_line) VALUES ('x','x','x','Function','x',1,1)",
        "UPDATE nodes SET name = 'pwned'",
        "DELETE FROM nodes",
        "REPLACE INTO schema_meta VALUES ('k', 'v')",
        "BEGIN IMMEDIATE",
        "REINDEX",
        "ANALYZE",
        // Dangerous / non-allowlisted scalar functions
        "SELECT load_extension('evil')",
        "SELECT zeroblob(100000000)",
        "SELECT randomblob(1000000)",
        "SELECT printf('%.*c', 1000000, 'a')",
        "SELECT format('%.*c', 1000000, 'a')",
        "SELECT fts5_source_id()",
        "SELECT sqlite_version()",
        // Multi-statement injection smuggling
        "SELECT 1; DROP TABLE nodes",
        "SELECT name FROM nodes; ATTACH DATABASE ':memory:' AS x",
        "SELECT name FROM nodes /* ; */ ; DELETE FROM nodes",
        // Unterminated comment / string
        "SELECT * FROM nodes /* unterminated",
        "SELECT * FROM nodes WHERE name = 'unterminated",
    ];

    for sql in forbidden_queries {
        let res = store.query_readonly(&QueryRequest::mcp(sql, Some(20)));
        assert!(
            res.is_err(),
            "Sandbox MUST reject adversarial SQL: `{sql}`"
        );
    }

    // Verify DB state was completely untouched
    let count_res = store
        .query_readonly(&QueryRequest::mcp("SELECT COUNT(*) FROM nodes", Some(5)))
        .unwrap();
    assert_eq!(count_res.rows[0][0], serde_json::json!(3));
}

#[test]
fn sandbox_detects_legacy_opencypher_with_sql_migration_hint() {
    let (_dir, store) = build_seeded_store();

    let cypher_queries = [
        "MATCH (f:ChronosNode) RETURN f.name",
        "OPTIONAL MATCH (a)-[:CALLS]->(b) RETURN a.name, b.name",
        "UNWIND [1, 2, 3] AS x RETURN x",
        "WITH f MATCH (f)-[:CALLS]->(g) RETURN g.name",
    ];

    for q in cypher_queries {
        let err = store
            .query_readonly(&QueryRequest::mcp(q, Some(10)))
            .expect_err("Legacy Cypher must return CypherDeprecated");
        match err {
            StoreError::CypherDeprecated { hint } => {
                assert!(
                    hint.contains("WITH RECURSIVE") && hint.contains("SELECT"),
                    "Migration hint must include SQL / WITH RECURSIVE examples"
                );
            }
            other => panic!("Expected CypherDeprecated for `{q}`, got {other:?}"),
        }
    }
}

#[test]
fn sandbox_enforces_dos_budgets_query_size_string_blowup_like_and_output_caps() {
    let (_dir, store) = build_seeded_store();

    // 1. Oversized SQL query (> 16 KiB)
    let huge_sql = format!("SELECT '{}'", "a".repeat(MAX_SQL_LENGTH + 64));
    assert!(matches!(
        store.query_readonly(&QueryRequest::mcp(huge_sql, Some(10))),
        Err(StoreError::QueryTooLarge { .. })
    ));

    // 2. Infinite recursive CTE (progress_handler must interrupt cleanly!)
    let mut inf_req = QueryRequest::mcp(
        "WITH RECURSIVE inf(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM inf) SELECT count(*) FROM inf",
        Some(10),
    );
    inf_req.timeout_ms = 500;
    let inf_err = store
        .query_readonly(&inf_req)
        .expect_err("Infinite recursive CTE must be interrupted");
    assert!(
        matches!(inf_err, StoreError::Timeout { .. }),
        "Expected Timeout for infinite CTE, got {inf_err:?}"
    );

    // 3. Exponential string doubling `s || s` (SQLITE_LIMIT_LENGTH = 256 KiB)
    let blowup_err = store
        .query_readonly(&QueryRequest::mcp(
            "WITH RECURSIVE s(n, x) AS (SELECT 1, 'aaaaaaaa' UNION ALL SELECT n + 1, x || x FROM s WHERE n < 25) SELECT MAX(length(x)) FROM s",
            Some(10),
        ))
        .expect_err("Exponential string doubling must be stopped by SQLITE_LIMIT_LENGTH");
    assert!(
        matches!(blowup_err, StoreError::SandboxViolation(_) | StoreError::Sqlite(_)),
        "Unexpected error variant: {blowup_err:?}"
    );

    // 4. Cartesian blowup `count(*)`
    let mut cart_req = QueryRequest::mcp(
        "WITH RECURSIVE r(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM r WHERE n < 4000) \
         SELECT count(*) FROM r a CROSS JOIN r b",
        Some(10),
    );
    cart_req.timeout_ms = 500;
    assert!(
        matches!(store.query_readonly(&cart_req), Err(StoreError::Timeout { .. })),
        "Cartesian explosion must be interrupted by progress_handler"
    );

    // 5. Pathological LIKE pattern > 128 bytes
    let long_like = format!(
        "SELECT name FROM nodes WHERE name LIKE '{}'",
        "%a".repeat(80)
    );
    assert!(
        store
            .query_readonly(&QueryRequest::mcp(long_like, Some(10)))
            .is_err(),
        "LIKE pattern > 128 bytes must be rejected by SQLITE_LIMIT_LIKE_PATTERN_LENGTH"
    );

    // 6. Output row cap truncation (`max_rows = 2` on 3 nodes)
    let trunc = store
        .query_readonly(&QueryRequest::mcp(
            "SELECT name FROM nodes ORDER BY name",
            Some(2),
        ))
        .unwrap();
    assert_eq!(trunc.total_rows, 2);
    assert!(trunc.truncated);
}

#[test]
fn sandbox_allows_recursive_cte_fts5_bm25_json_each_and_semicolon_in_string() {
    let (_dir, store) = build_seeded_store();

    // 1. WITH RECURSIVE transitive callers of `verifyToken`
    let cte = store
        .query_readonly(&QueryRequest::mcp(
            "WITH RECURSIVE callers(id, depth) AS (\
                SELECT id, 0 FROM nodes WHERE name = 'verifyToken' \
                UNION \
                SELECT e.from_id, c.depth + 1 FROM edges e JOIN callers c ON e.to_id = c.id \
                WHERE e.kind = 'CALLS' AND c.depth < 5\
            ) \
            SELECT n.name, c.depth FROM callers c JOIN nodes n ON n.id = c.id ORDER BY c.depth ASC",
            Some(20),
        ))
        .unwrap();
    assert_eq!(cte.total_rows, 3);
    assert_eq!(cte.rows[0][0], serde_json::json!("verifyToken"));
    assert_eq!(cte.rows[1][0], serde_json::json!("handleLogin"));
    assert_eq!(cte.rows[2][0], serde_json::json!("dispatchRequest"));
    assert!(!cte.truncated);

    // 2. FTS5 MATCH + bm25() (must NOT falsely trigger CypherDeprecated!)
    let fts = store
        .query_readonly(&QueryRequest::mcp(
            "SELECT n.name, bm25(fts_nodes) AS score \
             FROM fts_nodes JOIN nodes n ON n.seq = fts_nodes.rowid \
             WHERE fts_nodes MATCH 'verify' ORDER BY score ASC",
            Some(10),
        ))
        .unwrap();
    assert_eq!(fts.total_rows, 1);
    assert_eq!(fts.rows[0][0], serde_json::json!("verifyToken"));

    // 3. json_each over edges.call_site_lines
    let je = store
        .query_readonly(&QueryRequest::mcp(
            "SELECT e.provenance, j.value AS line \
             FROM edges e, json_each(e.call_site_lines) j \
             WHERE e.kind = 'CALLS' ORDER BY j.value ASC",
            Some(20),
        ))
        .unwrap();
    assert_eq!(je.total_rows, 3);
    assert_eq!(je.rows[0][1], serde_json::json!(12));
    assert_eq!(je.rows[1][1], serde_json::json!(18));
    assert_eq!(je.rows[2][1], serde_json::json!(22));

    // 4. Semicolon inside quoted string literal + trailing semicolon is permitted
    let semi = store
        .query_readonly(&QueryRequest::mcp(
            "SELECT name FROM nodes WHERE name != 'foo; DROP TABLE nodes';",
            Some(10),
        ))
        .unwrap();
    assert_eq!(semi.total_rows, 3);
}

#[test]
fn sandbox_in_memory_readonly_snapshot_works_and_enforces_node_cap() {
    let mut g = ChronosGraph::new();
    g.add_node(ChronosNode::new(
        NodeId::new("src/a.rs", "alpha", &NodeKind::Function),
        NodeKind::Function,
        "alpha",
        "a::alpha",
        SourceLocation::lines("src/a.rs", 1, 5),
    ));
    g.add_node(ChronosNode::new(
        NodeId::new("src/b.rs", "beta", &NodeKind::Function),
        NodeKind::Function,
        "beta",
        "b::beta",
        SourceLocation::lines("src/b.rs", 1, 5),
    ));

    // Cap enforcement
    assert!(SqliteGraphStore::from_graph_in_memory_snapshot(&g, 1).is_err());

    // Valid snapshot runs full 7-layer sandbox
    let snap = SqliteGraphStore::from_graph_in_memory_snapshot(
        &g,
        DEFAULT_IN_MEMORY_SNAPSHOT_MAX_NODES,
    )
    .unwrap();
    assert!(snap.is_readonly());

    let res = snap
        .query_readonly(&QueryRequest::mcp(
            "SELECT name FROM nodes ORDER BY name",
            Some(10),
        ))
        .unwrap();
    assert!(res.in_memory_fallback);
    assert_eq!(res.total_rows, 2);
    assert!(snap
        .query_readonly(&QueryRequest::mcp("DELETE FROM nodes", Some(10)))
        .is_err());
    assert!(snap
        .query_readonly(&QueryRequest::mcp("SELECT * FROM pragma_table_info('nodes')", Some(10)))
        .is_err());
}

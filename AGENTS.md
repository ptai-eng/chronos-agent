# AGENTS.md — CHRONOS-AGENT

> Auto-synthesized by **CHRONOS-AGENT** (5D Living Code Intelligence Engine) for **OpenAI Codex CLI**, **ChatGPT Codex**, **Google Antigravity**, **OpenCode**, and MCP-compliant autonomous coding agents.

## 1. Build, Test & Verification Commands

- **Rust Build:** `cargo build --workspace -j 4`
- **Rust Test Suite:** `cargo test --workspace -j 4`
- **Streaming Parallel Index & Optional SCIP Ingest (`chronos index`):** `chronos index` (add `--scip <index.scip>` for compiler-exact call edges)
- **Read-Only SQLite WAL/FTS5 Graph Query (`chronos query`):** `chronos query "SELECT name, file, transitive_loop_depth FROM nodes WHERE transitive_loop_depth >= 2 ORDER BY transitive_loop_depth DESC LIMIT 20"`
- **1-Call Subagent Context (`chronos explore`):** `chronos explore "<query>" --workspace .`
- **5D Git Diff Blast-Radius Gate (CI / Pre-PR):** `chronos diff --staged --json --ci`
- **Refresh Multi-Agent Context Files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`):** `chronos init --client all --with-hooks`

## 2. OpenAI Codex & MCP Tool Protocol (Mandatory Before Committing)

When connected to `chronos-mcp` (`codex mcp add chronos-agent -- chronos-mcp --workspace .` or `claude mcp add chronos-agent -- chronos-mcp --workspace .`), follow this 4-step verification loop:

1. **Locate & Read Without Context Bloat:** Call `chronos_explore` (1-call BM25 + verbatim snippets + verification surfaces + 4-angle audit), `chronos_get_architecture`, `chronos_search_graph`, `chronos_get_snippet`, or `chronos_query_graph` (7-layer sandboxed read-only SQLite WAL/FTS5 SQL over `nodes`, `edges`, `fts_nodes`, `co_changes`, `file_hashes`, `schema_meta`) instead of dumping entire files.
2. **Pre-Edit Blast-Radius Check:** Before modifying any function listed in **High-Centrality Hubs** below, call `chronos_blast_radius` (`symbol_name`, `contract_breaking`) to inspect transitive callers, `verification_surfaces`, `structured_findings` (`failure_scenario`), 95% confidence bounds, and Git co-change partners.
3. **Contract Broker & 4-Angle Review Gate:** After editing public signatures or routes, call `chronos_contract_status` and `chronos_analyze_file` (`detail: "complete"`) to drain breaking-change alerts and 4-angle review diagnostics (`Reuse`, `Efficiency`, `Simplification`, `Altitude`).
4. **Super-Mutant Verification Gate:** Before finalizing a PR on critical logic, run `chronos_mutation_gate` (`file_path`) to verify unit tests kill synthetic code mutants.

## 3. 5D Knowledge Graph Snapshot

- **Indexed Symbols:** `1607` nodes (`987` functions, `249` tests) | **Directed Edges:** `3349` (`3403` resolved calls, `1163` unresolved dynamic calls)
- **Language Distribution:** Rust (1451), JavaScript (80), TypeScript (41), Python (31), C (4)
- **Runtime Telemetry Hydrated:** `Cold-Start Static + PageRank Mode` (`0` hot paths, `0` bottlenecks)

## 4. Architectural Modules (Label-Propagation Communities)

| Module Cluster | Symbols | Internal Cohesion | Primary Symbols |
| :--- | :---: | :---: | :--- |
| `graph/schema` | 131 | 49% | `normalize_graph_path`, `to_clean_posix`, `invalidate_caches`, `new` |
| `session` | 90 | 56% | `open_in_memory`, `run_streaming_index`, `ensure_indexed`, `open` |
| `tests/integration_test` | 73 | 54% | `new`, `new`, `all_nodes`, `with_workspace_root` |
| `ast/edit` | 39 | 74% | `new`, `apply_edits_in_memory`, `resolve_symbols`, `byte_to_line_col` |
| `ast/refactor` | 38 | 54% | `language_for_path`, `find_covering_tests`, `is_function_scope_kind`, `trace_verification_surfaces` |
| `ast/polyglot_parser` | 31 | 63% | `parse_with_walker`, `parse_source`, `node_text`, `new` |
| `ast/ts_parser` | 30 | 63% | `node_text`, `from_ts_node`, `get_child_text`, `parse_source` |
| `contract/signature` | 30 | 79% | `from_source`, `collapse_ws`, `extract_header_signature`, `is_contract_breaking` |
| `ast/rs_parser` | 26 | 82% | `extract_rust_type_ident`, `has_preceding_attribute`, `join_rust_path`, `parse_str` |
| `tests/store_equivalence_test` | 25 | 35% | `with_read_conn`, `lock_writer`, `load_file_hashes`, `replace_all` |
| `blast_radius/html_report` | 23 | 59% | `strip_bidi_controls`, `label`, `html_escape`, `render_html_shell` |
| `mutation/operators` | 23 | 77% | `generate_mutants`, `compute_line_text_edit`, `apply_inline_env_guard`, `new` |

## 5. High-Centrality Hub Symbols (Blast-Radius Sensitive)

Modifying these structural hubs affects the largest transitive caller trees. **Always run `chronos_blast_radius` before changing their signatures or invariants:**

| Symbol | Kind | File | PageRank | Fan-In | Fan-Out | Transitive Loop Depth |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: |
| `normalize_graph_path` | `Function` | `chronos-core/src/graph/schema.rs:28` | `0.0082` | 4 | 1 | 1 |
| `to_clean_posix` | `Function` | `chronos-core/src/graph/schema.rs:29` | `0.0073` | 1 | 0 | 0 |
| `new` | `Function` | `chronos-core/src/graph/schema.rs:511` | `0.0068` | 67 | 0 | 0 |
| `open_in_memory` | `Function` | `chronos-core/src/session.rs:134` | `0.0053` | 31 | 3 | 0 |
| `invalidate_caches` | `Function` | `chronos-core/src/graph/schema.rs:558` | `0.0053` | 7 | 0 | 0 |
| `node_text` | `Function` | `chronos-core/src/ast/ts_parser.rs:841` | `0.0051` | 16 | 0 | 0 |
| `strip_windows_verbatim` | `Function` | `chronos-core/src/session_paths.rs:68` | `0.0049` | 10 | 0 | 0 |
| `run_streaming_index` | `Function` | `chronos-core/src/indexer/pipeline.rs:46` | `0.0048` | 3 | 26 | 5 |
| `new` | `Function` | `chronos-core/src/graph/schema.rs:79` | `0.0045` | 41 | 1 | 1 |
| `new` | `Function` | `chronos-core/src/ast/ts_parser.rs:125` | `0.0039` | 22 | 0 | 0 |

## 6. Algorithmic Complexity & Loop Hotspots

Functions with interprocedural nested loops (`transitive_loop_depth >= 2`), linear scans inside loops ($O(N^2)$ risk), or recursion:

- **`main`** (`chronos-cli/src/main.rs:419`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`run_repl`** (`chronos-cli/src/commands/workspace_ops.rs:463`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`collect_usage_classification`** (`chronos-core/src/ast/refactor.rs:762`) — `transitive_loop_depth=9`, `linear_scan_in_loop=3`, `alloc_in_loop=12`, `recursive=false`
- **`execute_rename`** (`chronos-core/src/ast/refactor.rs:182`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=5`, `recursive=false`
- **`run`** (`chronos-cli/src/commands/graph.rs:10`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=1`, `recursive=false`
- **`handle_explore`** (`chronos-mcp/src/tools/explore.rs:16`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`run_rename`** (`chronos-cli/src/commands/workspace_ops.rs:362`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`execute_refactor_symbol`** (`chronos-core/src/ast/refactor.rs:126`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`handle_refactor_symbol`** (`chronos-mcp/src/tools/refactor_symbol.rs:13`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`run_refactor_from_script`** (`chronos-core/src/script/mod.rs:511`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`

## 7. Cross-Boundary API Routes (Frontend <-> Backend Stitched)

- **`GET /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`GET /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`POST /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers
- **`ROUTE /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`ROUTE /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`ROUTE /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers

## 8. Git Temporal Co-Change Coupling (`CO_CHANGES_WITH`)

Files that historically change together in Git commits. When modifying the left file, verify whether the right partner also requires updates:

- `algorithms_tests.rs` $\rightarrow$ `algorithms.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `algorithms.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `tests.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `search.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `explore.rs` (**100%** co-change confidence)
- `dispatcher.rs` $\rightarrow$ `py_parser.rs` (**100%** co-change confidence)
- `dispatcher.rs` $\rightarrow$ `mod.rs` (**100%** co-change confidence)
- `dispatcher.rs` $\rightarrow$ `rs_parser.rs` (**100%** co-change confidence)
- `edit.rs` $\rightarrow$ `refactor.rs` (**100%** co-change confidence)
- `explore.rs` $\rightarrow$ `algorithms.rs` (**100%** co-change confidence)
- `explore.rs` $\rightarrow$ `search.rs` (**100%** co-change confidence)
- `explore.rs` $\rightarrow$ `tests.rs` (**100%** co-change confidence)


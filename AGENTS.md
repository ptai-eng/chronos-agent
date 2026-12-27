# AGENTS.md — CHRONOS-AGENT

> Auto-synthesized by **CHRONOS-AGENT** (5D Living Code Intelligence Engine) for **OpenAI Codex CLI**, **ChatGPT Codex**, **Google Antigravity**, **OpenCode**, and MCP-compliant autonomous coding agents.

## 1. Build, Test & Verification Commands

- **Rust Build:** `cargo build --workspace -j 4`
- **Rust Test Suite:** `cargo test --workspace -j 4`
- **Streaming Parallel Index & Optional SCIP Ingest (`chronos index`):** `chronos index` (add `--scip <index.scip>` for compiler-exact call edges)
- **Read-Only SQLite WAL/FTS5 Graph Query (`chronos query`):** `chronos query "SELECT name, file, transitive_loop_depth FROM nodes WHERE transitive_loop_depth >= 2 ORDER BY transitive_loop_depth DESC LIMIT 20"`
- **1-Call Subagent Context (`chronos explore`):** `chronos explore "<query>" --workspace .`
- **Transactional Multi-File Patch Plan (`chronos apply-plan`):** `chronos apply-plan <plan.json> --json` (atomic staged edits + 4-gate post-edit quality delta)
- **Risk-Tiered Post-Edit Verification (`chronos verify`):** `chronos verify --changed --json` (graph-traced test selection + zero-shell runner + `residual_unknowns`)
- **5D Git Diff Blast-Radius Gate (CI / Pre-PR):** `chronos diff --staged --json --ci`
- **Refresh Multi-Agent Context Files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`):** `chronos init --client all --with-hooks`

## 2. OpenAI Codex & MCP Tool Protocol (Mandatory Before Committing)

When connected to `chronos-mcp` (`codex mcp add chronos-agent -- chronos-mcp --workspace .` or `claude mcp add chronos-agent -- chronos-mcp --workspace .`), follow this 4-step verification loop:

1. **Locate & Read Without Context Bloat:** Call `chronos_explore` (1-call BM25 + verbatim snippets + verification surfaces + 4-angle audit), `chronos_get_architecture`, `chronos_search_graph`, `chronos_get_snippet`, or `chronos_query_graph` (7-layer sandboxed read-only SQLite WAL/FTS5 SQL over `nodes`, `edges`, `fts_nodes`, `co_changes`, `file_hashes`, `schema_meta`) instead of dumping entire files.
2. **Pre-Edit Blast-Radius Check:** Before modifying any function listed in **High-Centrality Hubs** below, call `chronos_blast_radius` (`symbol_name`, `contract_breaking`) to inspect transitive callers, `verification_surfaces`, `structured_findings` (`failure_scenario`), 95% confidence bounds, and Git co-change partners.
3. **Atomic Patch Plans, Contract Broker & 4-Angle Review Gate:** For multi-file edits, prefer `chronos_apply_plan` (`dry_run: true` preview then atomic apply with the 4-gate post-edit quality delta: syntax, contract, orphans, complexity). After editing public signatures or routes, call `chronos_contract_status` and `chronos_analyze_file` (`detail: "complete"`) to drain breaking-change alerts and 4-angle review diagnostics (`Reuse`, `Efficiency`, `Simplification`, `Altitude`).
4. **Risk-Tiered Test & Super-Mutant Verification Gate:** Run `chronos verify --changed --json` for graph-traced test execution with explicit `residual_unknowns`, and before finalizing a PR on critical logic run `chronos_mutation_gate` (`file_path`) to verify unit tests kill synthetic code mutants.

## 3. 5D Knowledge Graph Snapshot

- **Indexed Symbols:** `2080` nodes (`1315` functions, `299` tests) | **Directed Edges:** `3613` (`3986` resolved calls, `851` unresolved dynamic calls)
- **Language Distribution:** Rust (1924), JavaScript (80), TypeScript (41), Python (31), C (4)
- **Runtime Telemetry Hydrated:** `Cold-Start Static + PageRank Mode` (`0` hot paths, `0` bottlenecks)

## 4. Architectural Modules (Label-Propagation Communities)

| Module Cluster | Symbols | Internal Cohesion | Primary Symbols |
| :--- | :---: | :---: | :--- |
| `session` | 105 | 55% | `open_in_memory`, `run_streaming_index`, `ensure_indexed`, `open` |
| `tests/store_equivalence_test` | 61 | 64% | `new`, `open`, `with_read_conn`, `with_workspace_root` |
| `blast_radius/impact_matrix` | 55 | 48% | `callers_of`, `find_covering_tests`, `compute_pagerank`, `analyze` |
| `contract/signature` | 44 | 81% | `collapse_ws`, `from_source`, `diff`, `is_declaration_cst_kind` |
| `graph/schema` | 43 | 28% | `normalize_graph_path`, `to_clean_posix`, `invalidate_caches`, `all_call_site_lines` |
| `ast/atomic_writer` | 37 | 64% | `meta_is_symlink_or_reparse`, `canonical_dedup_key`, `detect`, `is_retryable_windows_io_error` |
| `verify/runner` | 33 | 86% | `validate_safe_arg`, `validate_rust_package_name`, `find_up_marker`, `utf8_safe_truncate_bytes` |
| `ast/complexity` | 32 | 97% | `node_text`, `clean_type_base`, `parse_with`, `is_imperative_loop_kind` |
| `verify/git_scope` | 32 | 78% | `run_git`, `validate_git_ref`, `parse_unified_diff_files`, `validate_git_rel_path` |
| `ast/polyglot_parser` | 31 | 74% | `parse_with_walker`, `node_text`, `parse_source`, `new` |
| `ast/ts_parser` | 31 | 85% | `node_text`, `get_child_text`, `compute_function_heuristics`, `parse_source` |
| `edit/text_edit` | 29 | 52% | `apply_edits_in_memory`, `new`, `fallback_delete_insert`, `myers_diff_middle` |

## 5. High-Centrality Hub Symbols (Blast-Radius Sensitive)

Modifying these structural hubs affects the largest transitive caller trees. **Always run `chronos_blast_radius` before changing their signatures or invariants:**

| Symbol | Kind | File | PageRank | Fan-In | Fan-Out | Transitive Loop Depth |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: |
| `normalize_graph_path` | `Function` | `chronos-core/src/graph/schema.rs:28` | `0.0068` | 8 | 1 | 1 |
| `to_clean_posix` | `Function` | `chronos-core/src/graph/schema.rs:29` | `0.0061` | 1 | 0 | 0 |
| `node_text` | `Function` | `chronos-core/src/ast/ts_parser.rs:841` | `0.0051` | 16 | 0 | 0 |
| `open_in_memory` | `Function` | `chronos-core/src/session.rs:174` | `0.0044` | 34 | 3 | 0 |
| `new` | `Function` | `chronos-core/src/ast/ts_parser.rs:125` | `0.0040` | 22 | 0 | 0 |
| `run_streaming_index` | `Function` | `chronos-core/src/indexer/pipeline.rs:46` | `0.0038` | 3 | 26 | 5 |
| `new` | `Function` | `chronos-core/src/ast/dispatcher.rs:25` | `0.0033` | 21 | 6 | 0 |
| `language_for_path` | `Function` | `chronos-core/src/ast/dispatcher.rs:37` | `0.0031` | 8 | 0 | 0 |
| `ensure_indexed` | `Function` | `chronos-core/src/session.rs:469` | `0.0030` | 36 | 1 | 5 |
| `open` | `Function` | `chronos-core/src/session.rs:130` | `0.0030` | 20 | 7 | 1 |

## 6. Algorithmic Complexity & Loop Hotspots

Functions with interprocedural nested loops (`transitive_loop_depth >= 2`), linear scans inside loops ($O(N^2)$ risk), or recursion:

- **`dispatch_command`** (`chronos-cli/src/main.rs:453`) — `transitive_loop_depth=7`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`start`** (`chronos-mcp/src/watcher.rs:72`) — `transitive_loop_depth=7`, `linear_scan_in_loop=0`, `alloc_in_loop=4`, `recursive=false`
- **`five_file_plan_rolls_back_identically_across_all_five_hook_stages`** (`chronos-core/tests/apply_plan_test.rs:375`) — `transitive_loop_depth=7`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`run_repl`** (`chronos-cli/src/commands/workspace_ops.rs:463`) — `transitive_loop_depth=7`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`security_readonly_case_collision_and_inbound_cold_reload_parity`** (`chronos-core/tests/apply_plan_test.rs:562`) — `transitive_loop_depth=7`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`main`** (`chronos-mcp/src/main.rs:54`) — `transitive_loop_depth=7`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`real_main`** (`chronos-cli/src/main.rs:441`) — `transitive_loop_depth=7`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`apply_plan_with_hook`** (`chronos-core/src/ast/plan/commit.rs:49`) — `transitive_loop_depth=6`, `linear_scan_in_loop=0`, `alloc_in_loop=4`, `recursive=false`
- **`execute_rename`** (`chronos-core/src/ast/refactor/rename.rs:12`) — `transitive_loop_depth=6`, `linear_scan_in_loop=0`, `alloc_in_loop=6`, `recursive=false`
- **`collect_usage_classification`** (`chronos-core/src/ast/refactor/usage.rs:85`) — `transitive_loop_depth=6`, `linear_scan_in_loop=0`, `alloc_in_loop=14`, `recursive=false`

## 7. Cross-Boundary API Routes (Frontend <-> Backend Stitched)

- **`GET /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`GET /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`POST /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers
- **`ROUTE /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`ROUTE /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`ROUTE /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers
- **`ROUTE /orders`** (`chronos-core/src/quality_gate/tests.rs:249`) — no stitched callers

## 8. Git Temporal Co-Change Coupling (`CO_CHANGES_WITH`)

Files that historically change together in Git commits. When modifying the left file, verify whether the right partner also requires updates:

- `algorithms_tests.rs` $\rightarrow$ `algorithms.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `algorithms.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `tests.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `search.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `explore.rs` (**100%** co-change confidence)
- `dispatcher.rs` $\rightarrow$ `rs_parser.rs` (**100%** co-change confidence)
- `dispatcher.rs` $\rightarrow$ `py_parser.rs` (**100%** co-change confidence)
- `dispatcher.rs` $\rightarrow$ `mod.rs` (**100%** co-change confidence)
- `fetch_corpora.py` $\rightarrow$ `run_v2_bench.py` (**100%** co-change confidence)
- `git_diff.rs` $\rightarrow$ `main.rs` (**100%** co-change confidence)
- `git_diff.rs` $\rightarrow$ `mod.rs` (**100%** co-change confidence)
- `index.rs` $\rightarrow$ `main.rs` (**100%** co-change confidence)


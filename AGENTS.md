# AGENTS.md — CHRONOS-AGENT

> Auto-synthesized by **CHRONOS-AGENT** (5D Living Code Intelligence Engine) for **OpenAI Codex CLI**, **ChatGPT Codex**, **Google Antigravity**, **OpenCode**, and MCP-compliant autonomous coding agents.

## 1. Build, Test & Verification Commands

- **Rust Build:** `cargo build --workspace -j 4`
- **Rust Test Suite:** `cargo test --workspace -j 4`
- **1-Call Subagent Context (`chronos explore`):** `chronos explore "<query>" --workspace .`
- **5D Git Diff Blast-Radius Gate (CI / Pre-PR):** `chronos diff --staged --json --ci`
- **Refresh Multi-Agent Context Files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`):** `chronos init --client all --with-hooks`

## 2. OpenAI Codex & MCP Tool Protocol (Mandatory Before Committing)

When connected to `chronos-mcp` (`codex mcp add chronos-agent -- chronos-mcp --workspace .` or `claude mcp add chronos-agent -- chronos-mcp --workspace .`), follow this 4-step verification loop:

1. **Locate & Read Without Context Bloat:** Call `chronos_explore` (1-call BM25 + verbatim snippets + verification surfaces + 4-angle audit), `chronos_get_architecture`, `chronos_search_graph`, or `chronos_get_snippet` instead of dumping entire files.
2. **Pre-Edit Blast-Radius Check:** Before modifying any function listed in **High-Centrality Hubs** below, call `chronos_blast_radius` (`symbol_name`, `contract_breaking`) to inspect transitive callers, `verification_surfaces`, `structured_findings` (`failure_scenario`), 95% confidence bounds, and Git co-change partners.
3. **Contract Broker & 4-Angle Review Gate:** After editing public signatures or routes, call `chronos_contract_status` and `chronos_analyze_file` (`detail: "complete"`) to drain breaking-change alerts and 4-angle review diagnostics (`Reuse`, `Efficiency`, `Simplification`, `Altitude`).
4. **Super-Mutant Verification Gate:** Before finalizing a PR on critical logic, run `chronos_mutation_gate` (`file_path`) to verify unit tests kill synthetic code mutants.

## 3. 5D Knowledge Graph Snapshot

- **Indexed Symbols:** `947` nodes (`633` functions, `165` tests) | **Directed Edges:** `2263` (`2009` resolved calls, `353` unresolved dynamic calls)
- **Language Distribution:** Rust (878), TypeScript (36), JavaScript (20), Python (10), C (3)
- **Runtime Telemetry Hydrated:** `Cold-Start Static + PageRank Mode` (`0` hot paths, `0` bottlenecks)

## 4. Architectural Modules (Label-Propagation Communities)

| Module Cluster | Symbols | Internal Cohesion | Primary Symbols |
| :--- | :---: | :---: | :--- |
| `session` | 78 | 53% | `new`, `compute_line_text_edit`, `open_in_memory`, `strip_windows_verbatim` |
| `graph/schema` | 66 | 43% | `lines`, `new`, `default`, `invalidate_caches` |
| `graph/query` | 56 | 46% | `new`, `from_node`, `all_nodes`, `compute_pagerank` |
| `ast/ts_parser` | 43 | 52% | `as_str`, `parse_source`, `new`, `ContentItem` |
| `ast/edit` | 42 | 52% | `ok`, `from_ts_node`, `new`, `apply_edits_in_memory` |
| `ast/refactor` | 34 | 43% | `language_for_path`, `GET /orders/:id`, `as_str`, `parse` |
| `registry` | 34 | 65% | `new_with_options`, `new`, `new_shared_state_with_options`, `specs` |
| `ast/polyglot_parser` | 30 | 73% | `node_text`, `new`, `extract_routes_and_http_calls_from_source`, `parse_source` |
| `contract/signature` | 27 | 71% | `from_source`, `is_contract_breaking`, `diff`, `collapse_ws` |
| `tests/persistent_test` | 25 | 51% | `NodeId`, `open`, `load_into_graph`, `open_repository_if_allowed` |
| `mutation/arena` | 22 | 58% | `new`, `generate_ai_feedback_prompt`, `format_for_agent`, `suggest_assertion_for_mutant` |
| `blast_radius/impact_matrix` | 21 | 47% | `new`, `from_graph`, `analyze`, `build_coverage_and_unknowns` |

## 5. High-Centrality Hub Symbols (Blast-Radius Sensitive)

Modifying these structural hubs affects the largest transitive caller trees. **Always run `chronos_blast_radius` before changing their signatures or invariants:**

| Symbol | Kind | File | PageRank | Fan-In | Fan-Out | Transitive Loop Depth |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: |
| `new` | `Function` | `chronos-core/src/mutation/operators.rs:90` | `0.0237` | 30 | 1 | 10 |
| `lines` | `Function` | `chronos-core/src/graph/schema.rs:112` | `0.0225` | 36 | 0 | 0 |
| `compute_line_text_edit` | `Function` | `chronos-core/src/mutation/operators.rs:133` | `0.0207` | 1 | 2 | 10 |
| `new` | `Function` | `chronos-core/src/graph/schema.rs:347` | `0.0169` | 23 | 2 | 0 |
| `ok` | `Function` | `chronos-mcp/src/protocol.rs:40` | `0.0156` | 34 | 0 | 0 |
| `as_str` | `Function` | `chronos-core/src/ast/symbol_editor.rs:31` | `0.0144` | 56 | 0 | 0 |
| `NodeId` | `Class` | `chronos-core/src/graph/schema.rs:24` | `0.0097` | 6 | 0 | 0 |
| `default` | `Function` | `chronos-core/src/graph/schema.rs:1305` | `0.0092` | 3 | 1 | 0 |
| `new` | `Function` | `chronos-core/src/contract/signature.rs:124` | `0.0090` | 23 | 0 | 0 |
| `new` | `Function` | `chronos-core/src/telemetry/adapter.rs:116` | `0.0081` | 37 | 0 | 0 |

## 6. Algorithmic Complexity & Loop Hotspots

Functions with interprocedural nested loops (`transitive_loop_depth >= 2`), linear scans inside loops ($O(N^2)$ risk), or recursion:

- **`extract_decorated`** (`chronos-core/src/ast/py_parser.rs:234`) — `transitive_loop_depth=10`, `linear_scan_in_loop=11`, `alloc_in_loop=4`, `recursive=true`
- **`generate_mutants`** (`chronos-core/src/mutation/operators.rs:163`) — `transitive_loop_depth=10`, `linear_scan_in_loop=5`, `alloc_in_loop=5`, `recursive=false`
- **`collect_usage_classification`** (`chronos-core/src/ast/refactor.rs:762`) — `transitive_loop_depth=10`, `linear_scan_in_loop=3`, `alloc_in_loop=12`, `recursive=false`
- **`evaluate`** (`chronos-eval/src/metrics.rs:75`) — `transitive_loop_depth=10`, `linear_scan_in_loop=1`, `alloc_in_loop=4`, `recursive=false`
- **`sync_workspace_incremental`** (`chronos-core/src/graph/persistent.rs:619`) — `transitive_loop_depth=10`, `linear_scan_in_loop=1`, `alloc_in_loop=1`, `recursive=false`
- **`main`** (`chronos-cli/src/main.rs:341`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`execute_rename`** (`chronos-core/src/ast/refactor.rs:182`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=5`, `recursive=false`
- **`execute_safe_delete`** (`chronos-core/src/ast/refactor.rs:416`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=2`, `recursive=false`
- **`dispatch`** (`chronos-mcp/src/registry.rs:45`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`run`** (`chronos-core/src/mutation/arena.rs:170`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=3`, `recursive=false`

## 7. Cross-Boundary API Routes (Frontend <-> Backend Stitched)

- **`GET /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`GET /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — called by `run_lsp_session`, `is_test_module`, `is_call_callee_position`, `is_member_access_target`, `is_module_qualifier_in_scoped_path`, `is_other_symbol_declaration_name`, `locate_symbol_with_trivia`
- **`POST /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers
- **`ROUTE /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`ROUTE /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`ROUTE /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers

## 8. Git Temporal Co-Change Coupling (`CO_CHANGES_WITH`)

Files that historically change together in Git commits. When modifying the left file, verify whether the right partner also requires updates:

- `.github/workflows/ci.yml` $\rightarrow$ `Cargo.toml` (**100%** co-change confidence)
- `.github/workflows/ci.yml` $\rightarrow$ `Cargo.lock` (**100%** co-change confidence)
- `.github/workflows/ci.yml` $\rightarrow$ `README.md` (**100%** co-change confidence)
- `.github/workflows/ci.yml` $\rightarrow$ `.gitignore` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `Dockerfile` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `npm/chronos-mcp/package.json` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `server.json` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `Cargo.lock` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `README.md` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `.github/workflows/ci.yml` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `Cargo.toml` (**100%** co-change confidence)
- `Cargo.lock` $\rightarrow$ `Cargo.toml` (**100%** co-change confidence)


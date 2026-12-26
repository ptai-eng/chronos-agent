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

- **Indexed Symbols:** `1198` nodes (`799` functions, `223` tests) | **Directed Edges:** `2482` (`2052` resolved calls, `30` unresolved dynamic calls)
- **Language Distribution:** Rust (1078), JavaScript (71), TypeScript (36), Python (10), C (3)
- **Runtime Telemetry Hydrated:** `Cold-Start Static + PageRank Mode` (`0` hot paths, `0` bottlenecks)

## 4. Architectural Modules (Label-Propagation Communities)

| Module Cluster | Symbols | Internal Cohesion | Primary Symbols |
| :--- | :---: | :---: | :--- |
| `graph/schema` | 142 | 62% | `new`, `invalidate_caches`, `add_node`, `new` |
| `session` | 73 | 62% | `open_in_memory`, `strip_windows_verbatim`, `is_supported`, `ensure_indexed` |
| `ast/edit` | 40 | 84% | `apply_edits_in_memory`, `byte_to_line_col`, `resolve_symbols`, `count_go_parameter_list` |
| `registry` | 34 | 84% | `specs`, `list_tools`, `to_json`, `new_shared_state_with_options` |
| `ast/polyglot_parser` | 32 | 70% | `parse_with_walker`, `node_text`, `new`, `new` |
| `ast/refactor` | 32 | 52% | `language_for_path`, `is_function_scope_kind`, `check_syntax_errors`, `is_call_callee_position` |
| `ast/ts_parser` | 29 | 69% | `node_text`, `from_ts_node`, `get_child_text`, `extract_symbols` |
| `contract/signature` | 29 | 81% | `from_source`, `collapse_ws`, `extract_header_signature`, `from_parsed_module` |
| `tests/persistent_test` | 28 | 57% | `ensure_schema`, `open`, `upsert_node_with_conn`, `validate_readonly_cypher` |
| `ast/rs_parser` | 26 | 84% | `extract_rust_type_ident`, `has_preceding_attribute`, `join_rust_path`, `unwrap_rust_type` |
| `blast_radius/html_report` | 22 | 59% | `strip_bidi_controls`, `label`, `html_escape`, `render_html_shell` |
| `mutation/operators` | 22 | 80% | `generate_mutants`, `compute_line_text_edit`, `apply_inline_env_guard`, `new` |

## 5. High-Centrality Hub Symbols (Blast-Radius Sensitive)

Modifying these structural hubs affects the largest transitive caller trees. **Always run `chronos_blast_radius` before changing their signatures or invariants:**

| Symbol | Kind | File | PageRank | Fan-In | Fan-Out | Transitive Loop Depth |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: |
| `new` | `Function` | `chronos-core/src/graph/schema.rs:397` | `0.0090` | 67 | 0 | 0 |
| `invalidate_caches` | `Function` | `chronos-core/src/graph/schema.rs:416` | `0.0074` | 5 | 0 | 0 |
| `open_in_memory` | `Function` | `chronos-core/src/session.rs:113` | `0.0068` | 30 | 3 | 0 |
| `language_for_path` | `Function` | `chronos-core/src/ast/dispatcher.rs:37` | `0.0056` | 5 | 0 | 0 |
| `strip_windows_verbatim` | `Function` | `chronos-core/src/session.rs:492` | `0.0054` | 5 | 0 | 0 |
| `add_node` | `Function` | `chronos-core/src/graph/schema.rs:465` | `0.0048` | 32 | 1 | 0 |
| `is_supported` | `Function` | `chronos-core/src/ast/dispatcher.rs:95` | `0.0048` | 8 | 1 | 0 |
| `node_text` | `Function` | `chronos-core/src/ast/ts_parser.rs:723` | `0.0047` | 10 | 0 | 0 |
| `ensure_indexed` | `Function` | `chronos-core/src/session.rs:239` | `0.0044` | 33 | 4 | 3 |
| `new` | `Function` | `chronos-core/src/telemetry/adapter.rs:116` | `0.0044` | 7 | 0 | 0 |

## 6. Algorithmic Complexity & Loop Hotspots

Functions with interprocedural nested loops (`transitive_loop_depth >= 2`), linear scans inside loops ($O(N^2)$ risk), or recursion:

- **`analyze_diff_workspace`** (`chronos-cli/src/commands/diff_audit.rs:81`) — `transitive_loop_depth=4`, `linear_scan_in_loop=4`, `alloc_in_loop=65`, `recursive=false`
- **`extract_symbols`** (`chronos-core/src/ast/ts_parser.rs:172`) — `transitive_loop_depth=4`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=true`
- **`execute_diff`** (`chronos-cli/src/commands/diff_audit.rs:594`) — `transitive_loop_depth=4`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`recurse_children`** (`chronos-core/src/ast/ts_parser.rs:275`) — `transitive_loop_depth=4`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=true`
- **`test_pr_diff_cross_file_callers_contract_break_cochange_and_single_pass`** (`chronos-cli/src/commands/diff_audit.rs:651`) — `transitive_loop_depth=4`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`parse_source`** (`chronos-core/src/ast/ts_parser.rs:135`) — `transitive_loop_depth=4`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`parse_file`** (`chronos-core/src/ast/ts_parser.rs:129`) — `transitive_loop_depth=4`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`resolve_pending_calls_and_routes`** (`chronos-core/src/graph/resolver.rs:82`) — `transitive_loop_depth=3`, `linear_scan_in_loop=3`, `alloc_in_loop=3`, `recursive=false`
- **`detect_communities`** (`chronos-core/src/graph/algorithms.rs:383`) — `transitive_loop_depth=3`, `linear_scan_in_loop=2`, `alloc_in_loop=9`, `recursive=false`
- **`search_graph`** (`chronos-core/src/graph/query/search.rs:79`) — `transitive_loop_depth=3`, `linear_scan_in_loop=2`, `alloc_in_loop=2`, `recursive=false`

## 7. Cross-Boundary API Routes (Frontend <-> Backend Stitched)

- **`GET /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`GET /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`POST /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers
- **`ROUTE /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`ROUTE /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`ROUTE /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers

## 8. Git Temporal Co-Change Coupling (`CO_CHANGES_WITH`)

Files that historically change together in Git commits. When modifying the left file, verify whether the right partner also requires updates:

- `.github/workflows/codex-blast-radius.yml` $\rightarrow$ `.github/workflows/ci.yml` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `npm/chronos-mcp/package.json` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `Dockerfile` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `server.json` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `.github/workflows/ci.yml` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `Cargo.lock` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `Cargo.toml` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `README.md` (**100%** co-change confidence)
- `AGENTS.md` $\rightarrow$ `Cargo.toml` (**100%** co-change confidence)
- `AGENTS.md` $\rightarrow$ `Cargo.lock` (**100%** co-change confidence)
- `AGENTS.md` $\rightarrow$ `chronos-vscode/package.json` (**100%** co-change confidence)
- `SECURITY.md` $\rightarrow$ `integrations/INTEGRATIONS.md` (**100%** co-change confidence)


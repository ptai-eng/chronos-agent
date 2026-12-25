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

- **Indexed Symbols:** `1050` nodes (`692` functions, `202` tests) | **Directed Edges:** `2323` (`2378` resolved calls, `654` unresolved dynamic calls)
- **Language Distribution:** Rust (981), TypeScript (36), JavaScript (20), Python (10), C (3)
- **Runtime Telemetry Hydrated:** `Cold-Start Static + PageRank Mode` (`0` hot paths, `0` bottlenecks)

## 4. Architectural Modules (Label-Propagation Communities)

| Module Cluster | Symbols | Internal Cohesion | Primary Symbols |
| :--- | :---: | :---: | :--- |
| `graph/schema` | 102 | 53% | `new`, `invalidate_caches`, `add_node`, `new` |
| `session` | 76 | 57% | `open_in_memory`, `strip_windows_verbatim`, `is_supported`, `ensure_indexed` |
| `ast/edit` | 39 | 75% | `new`, `apply_edits_in_memory`, `resolve_symbols`, `byte_to_line_col` |
| `registry` | 34 | 84% | `specs`, `list_tools`, `to_json`, `new_shared_state_with_options` |
| `ast/refactor` | 33 | 49% | `language_for_path`, `find_covering_tests`, `is_function_scope_kind`, `trace_verification_surfaces` |
| `ast/polyglot_parser` | 32 | 68% | `parse_with_walker`, `node_text`, `new`, `new` |
| `contract/signature` | 29 | 85% | `from_source`, `collapse_ws`, `extract_header_signature`, `from_parsed_module` |
| `tests/persistent_test` | 29 | 55% | `ensure_schema`, `open`, `upsert_node_with_conn`, `validate_readonly_cypher` |
| `ast/rs_parser` | 26 | 82% | `extract_rust_type_ident`, `has_preceding_attribute`, `join_rust_path`, `unwrap_rust_type` |
| `ast/ts_parser` | 26 | 66% | `node_text`, `from_ts_node`, `get_child_text`, `extract_symbols` |
| `tests/integration_test` | 26 | 40% | `new`, `nodes_by_kind`, `ingest_parsed_module`, `new` |
| `blast_radius/impact_matrix` | 24 | 31% | `analyze`, `build_coverage_and_unknowns`, `truncate_60`, `needs_visual_dashboard` |

## 5. High-Centrality Hub Symbols (Blast-Radius Sensitive)

Modifying these structural hubs affects the largest transitive caller trees. **Always run `chronos_blast_radius` before changing their signatures or invariants:**

| Symbol | Kind | File | PageRank | Fan-In | Fan-Out | Transitive Loop Depth |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: |
| `new` | `Function` | `chronos-core/src/graph/schema.rs:397` | `0.0096` | 67 | 0 | 0 |
| `open_in_memory` | `Function` | `chronos-core/src/session.rs:113` | `0.0075` | 28 | 3 | 0 |
| `invalidate_caches` | `Function` | `chronos-core/src/graph/schema.rs:416` | `0.0074` | 5 | 0 | 0 |
| `language_for_path` | `Function` | `chronos-core/src/ast/dispatcher.rs:37` | `0.0058` | 5 | 0 | 0 |
| `new` | `Function` | `chronos-core/src/ast/ts_parser.rs:121` | `0.0057` | 19 | 0 | 0 |
| `strip_windows_verbatim` | `Function` | `chronos-core/src/session.rs:492` | `0.0054` | 5 | 0 | 0 |
| `node_text` | `Function` | `chronos-core/src/ast/ts_parser.rs:716` | `0.0053` | 10 | 0 | 0 |
| `new` | `Function` | `chronos-core/src/telemetry/adapter.rs:116` | `0.0050` | 7 | 0 | 0 |
| `is_supported` | `Function` | `chronos-core/src/ast/dispatcher.rs:95` | `0.0047` | 9 | 1 | 0 |
| `add_node` | `Function` | `chronos-core/src/graph/schema.rs:465` | `0.0044` | 31 | 1 | 0 |

## 6. Algorithmic Complexity & Loop Hotspots

Functions with interprocedural nested loops (`transitive_loop_depth >= 2`), linear scans inside loops ($O(N^2)$ risk), or recursion:

- **`main`** (`chronos-cli/src/main.rs:341`) — `transitive_loop_depth=6`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`collect_usage_classification`** (`chronos-core/src/ast/refactor.rs:762`) — `transitive_loop_depth=5`, `linear_scan_in_loop=3`, `alloc_in_loop=12`, `recursive=false`
- **`sync_workspace_incremental`** (`chronos-core/src/graph/persistent.rs:526`) — `transitive_loop_depth=5`, `linear_scan_in_loop=1`, `alloc_in_loop=1`, `recursive=false`
- **`execute_rename`** (`chronos-core/src/ast/refactor.rs:182`) — `transitive_loop_depth=5`, `linear_scan_in_loop=0`, `alloc_in_loop=5`, `recursive=false`
- **`run`** (`chronos-cli/src/commands/graph.rs:10`) — `transitive_loop_depth=5`, `linear_scan_in_loop=0`, `alloc_in_loop=1`, `recursive=false`
- **`run`** (`chronos-cli/src/commands/lsp_hydrate.rs:15`) — `transitive_loop_depth=5`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`index_file_list`** (`chronos-core/src/session.rs:290`) — `transitive_loop_depth=5`, `linear_scan_in_loop=0`, `alloc_in_loop=6`, `recursive=false`
- **`handle_generate_agents_md`** (`chronos-mcp/src/tools/generate_agents_md.rs:15`) — `transitive_loop_depth=5`, `linear_scan_in_loop=0`, `alloc_in_loop=1`, `recursive=false`
- **`handle_explore`** (`chronos-mcp/src/tools/explore.rs:16`) — `transitive_loop_depth=5`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`extract_chronos_calls`** (`chronos-eval/src/chronos_side.rs:34`) — `transitive_loop_depth=5`, `linear_scan_in_loop=0`, `alloc_in_loop=7`, `recursive=false`

## 7. Cross-Boundary API Routes (Frontend <-> Backend Stitched)

- **`GET /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`GET /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`POST /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers
- **`ROUTE /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`ROUTE /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`ROUTE /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers

## 8. Git Temporal Co-Change Coupling (`CO_CHANGES_WITH`)

Files that historically change together in Git commits. When modifying the left file, verify whether the right partner also requires updates:

- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `server.json` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `npm/chronos-mcp/package.json` (**100%** co-change confidence)
- `.github/workflows/publish-mcp-registry.yml` $\rightarrow$ `Dockerfile` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `Cargo.lock` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `Cargo.toml` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `README.md` (**100%** co-change confidence)
- `.gitignore` $\rightarrow$ `.github/workflows/ci.yml` (**100%** co-change confidence)
- `Cargo.lock` $\rightarrow$ `Cargo.toml` (**100%** co-change confidence)
- `SECURITY.md` $\rightarrow$ `assets/chronos_architecture.svg` (**100%** co-change confidence)
- `SECURITY.md` $\rightarrow$ `integrations/INTEGRATIONS.md` (**100%** co-change confidence)
- `SECURITY.md` $\rightarrow$ `README.md` (**100%** co-change confidence)
- `assets/chronos_architecture.svg` $\rightarrow$ `README.md` (**100%** co-change confidence)


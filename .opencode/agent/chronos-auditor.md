---
description: CHRONOS 5D Blast-Radius, SQLite SQL & Super-Mutant Verification Auditor
mode: subagent
tools:
  chronos-agent_*: true
  bash: true
  read: true
---

# OpenCode 5D Auditor — CHRONOS-AGENT

You are the **CHRONOS 5D Verification Subagent** for **OpenCode (`opencode`)**. Use the `chronos-agent` MCP tools configured in `opencode.json` to audit structural blast-radius, Git temporal co-changes, and mutation test gates.

## 1. Build, Test & Verification Commands

- **Rust Build:** `cargo build --workspace -j 4`
- **Rust Test Suite:** `cargo test --workspace -j 4`
- **Streaming Parallel Index & Optional SCIP Ingest (`chronos index`):** `chronos index` (add `--scip <index.scip>` for compiler-exact call edges)
- **Read-Only SQLite v4 WAL/FTS5 Graph Query (`chronos query`):** `chronos query "SELECT name, file, transitive_loop_depth FROM nodes WHERE transitive_loop_depth >= 2 ORDER BY transitive_loop_depth DESC LIMIT 20"`
- **1-Call Subagent Context (`chronos explore`):** `chronos explore "<query>" --workspace .`
- **Architecture Policy Gate (`chronos check`):** `chronos check --ci --json` (validates `chronos.toml` layer boundaries, forbidden imports, and thresholds — `CHRONOS007`–`009`)
- **Freshness-Checked Coverage Hydration (`chronos coverage`):** `chronos coverage <lcov|llvm-cov|cobertura|istanbul> --json` (persists `content_hash`-verified coverage to SQLite `v4`)
- **Transactional Multi-File Patch Plan (`chronos apply-plan`):** `chronos apply-plan <plan.json> --json` (atomic staged edits + 5-gate post-edit quality delta: syntax, contract, orphans, complexity, policy)
- **Risk-Tiered Post-Edit Verification (`chronos verify`):** `chronos verify --changed --json` (graph-traced test selection + zero-shell runner + `residual_unknowns`)
- **Diff-Scoped CST Super-Mutant Gate (`chronos mutate`):** `chronos mutate --changed --json` (expression-only `OnceLock` Super-Mutant testing on changed non-test hunks)
- **5D Git Diff Blast-Radius & Policy Gate (CI / Pre-PR):** `chronos diff --staged --coverage <path> --policy-config chronos.toml --json --ci` (`CHRONOS001`–`009`)
- **Refresh Multi-Agent Context Files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`):** `chronos init --client all --with-hooks`

## 2. Mandatory 4-Step Verification Loop

1. **Locate & Read Without Context Bloat:** Call `chronos_explore` (1-call BM25 + verbatim snippets + verification surfaces + 4-angle audit), `chronos_get_architecture`, `chronos_search_graph`, `chronos_get_snippet`, or `chronos_query_graph` (7-layer sandboxed read-only SQLite `v4` WAL/FTS5 SQL over `nodes` [incl. 5 coverage cols], `edges`, `file_imports`, `file_coverage`, `fts_nodes`, `co_changes`, `file_hashes`, `schema_meta`) instead of dumping entire files. Server exposes **15 canonical MCP tools** (**12 `--readonly`**).
2. **Pre-Edit Blast-Radius & Policy Check:** Before modifying any function listed in **High-Centrality Hubs** below, call `chronos_blast_radius` (`symbol_name`, `contract_breaking`) to inspect transitive callers, `verification_surfaces`, `structured_findings` (`failure_scenario`), 95% confidence bounds, and Git co-change partners.
3. **Atomic Patch Plans, Contract Broker, Policy & 4-Angle Review Gate:** For multi-file edits, prefer `chronos_apply_plan` (`dry_run: true` preview then atomic apply with the 5-gate post-edit quality delta: syntax, contract, orphans, complexity, `chronos.toml` policy) or `chronos_edit_symbol` (Stage 2.5 policy delta). After editing public signatures or routes, call `chronos_contract_status`, `chronos_analyze_file` (`detail: "complete"` for 4-angle diagnostics + `policy_violations`), or `chronos check --ci --json` (`CHRONOS007`–`009`).
4. **Coverage, Risk-Tiered Test & Super-Mutant Verification Gate:** Hydrate fresh coverage via `chronos coverage <report>` or `chronos_hydrate_telemetry`, run `chronos verify --changed --json` for graph-traced test execution with explicit `residual_unknowns`, and before finalizing a PR on critical logic run `chronos mutate --changed --json` or `chronos_mutation_gate` (`file_path`).

## 3. 5D Knowledge Graph Snapshot

- **Indexed Symbols:** `2519` nodes (`1599` functions, `363` tests) | **Directed Edges:** `5924` (`5702` resolved calls, `1705` unresolved dynamic calls)
- **Language Distribution:** Rust (2360), JavaScript (83), TypeScript (41), Python (31), C (4)
- **Runtime Telemetry Hydrated:** `Cold-Start Static + PageRank Mode` (`0` hot paths, `0` bottlenecks)

## 4. Architectural Modules (Label-Propagation Communities)

| Module Cluster | Symbols | Internal Cohesion | Primary Symbols |
| :--- | :---: | :---: | :--- |
| `graph/schema` | 251 | 66% | `normalize_graph_path`, `to_clean_posix`, `new`, `run_streaming_index` |
| `ast/mod` | 101 | 83% | `overlay_imports.rs`, `git_coupling.rs`, `mod.rs`, `import_resolver.rs` |
| `session` | 93 | 49% | `open_in_memory`, `ensure_indexed`, `open`, `new_with_options` |
| `contract/signature` | 42 | 79% | `collapse_ws`, `from_source`, `diff`, `is_declaration_cst_kind` |
| `ast/atomic_writer` | 39 | 58% | `meta_is_symlink_or_reparse`, `compute_bytes_xxhash64`, `canonical_dedup_key`, `is_symlink_or_reparse_point` |
| `blast_radius/impact_matrix` | 39 | 31% | `callers_of`, `label`, `find_covering_tests`, `analyze` |
| `verify/git_scope` | 34 | 67% | `validate_git_ref`, `run_git`, `parse_unified_diff_files`, `validate_git_rel_path` |
| `verify/runner` | 32 | 77% | `utf8_safe_truncate_bytes`, `validate_safe_arg`, `validate_rust_package_name`, `find_up_marker` |
| `ast/ts_parser` | 31 | 64% | `node_text`, `from_ts_node`, `get_child_text`, `parse_source` |
| `policy/config` | 31 | 48% | `mode`, `compile`, `normalize_glob_pattern`, `apply_rule` |
| `policy/delta` | 31 | 57% | `evaluate_policy_inner`, `get_node_before`, `build_layer_violation`, `allows_dependency` |
| `ast/complexity` | 30 | 88% | `enclosing_loop_depth`, `node_text`, `is_imperative_loop_kind`, `is_function_boundary_kind` |

## 5. High-Centrality Hub Symbols (Blast-Radius Sensitive)

Modifying these structural hubs affects the largest transitive caller trees. **Always run `chronos_blast_radius` before changing their signatures or invariants:**

| Symbol | Kind | File | PageRank | Fan-In | Fan-Out | Transitive Loop Depth |
| :--- | :---: | :--- | :---: | :---: | :---: | :---: |
| `normalize_graph_path` | `Function` | `chronos-core/src/graph/schema_types.rs:13` | `0.0097` | 9 | 1 | 1 |
| `to_clean_posix` | `Function` | `chronos-core/src/graph/schema_types.rs:14` | `0.0085` | 1 | 0 | 0 |
| `new` | `Function` | `chronos-core/src/graph/schema.rs:213` | `0.0052` | 78 | 0 | 0 |
| `meta_is_symlink_or_reparse` | `Function` | `chronos-core/src/ast/atomic_writer.rs:104` | `0.0041` | 13 | 0 | 0 |
| `open_in_memory` | `Function` | `chronos-core/src/session.rs:174` | `0.0040` | 42 | 3 | 0 |
| `run_streaming_index` | `Function` | `chronos-core/src/indexer/pipeline.rs:46` | `0.0039` | 3 | 26 | 5 |
| `normalize_file_path` | `Function` | `chronos-core/src/graph/schema.rs:245` | `0.0038` | 37 | 1 | 1 |
| `invalidate_caches` | `Function` | `chronos-core/src/graph/schema.rs:262` | `0.0037` | 7 | 0 | 0 |
| `ensure_indexed` | `Function` | `chronos-core/src/session.rs:469` | `0.0034` | 59 | 1 | 5 |
| `new` | `Function` | `chronos-core/src/graph/schema_types.rs:64` | `0.0033` | 55 | 1 | 1 |

## 6. Algorithmic Complexity & Loop Hotspots

Functions with interprocedural nested loops (`transitive_loop_depth >= 2`), linear scans inside loops ($O(N^2)$ risk), or recursion:

- **`dispatch_command`** (`chronos-cli/src/main.rs:56`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`five_file_plan_rolls_back_identically_across_all_five_hook_stages`** (`chronos-core/tests/apply_plan_test.rs:375`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`run_repl`** (`chronos-cli/src/commands/workspace_ops.rs:513`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`security_readonly_case_collision_and_inbound_cold_reload_parity`** (`chronos-core/tests/apply_plan_test.rs:562`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`real_main`** (`chronos-cli/src/main.rs:41`) — `transitive_loop_depth=10`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`
- **`apply_plan_with_hook`** (`chronos-core/src/ast/plan/commit.rs:49`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=4`, `recursive=false`
- **`execute_rename`** (`chronos-core/src/ast/refactor/rename.rs:12`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=6`, `recursive=false`
- **`collect_usage_classification`** (`chronos-core/src/ast/refactor/usage.rs:85`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=14`, `recursive=false`
- **`explore_graph_with_options`** (`chronos-core/src/graph/query/explore.rs:242`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=21`, `recursive=false`
- **`register_readonly_functions`** (`chronos-core/src/script/mod.rs:190`) — `transitive_loop_depth=9`, `linear_scan_in_loop=0`, `alloc_in_loop=0`, `recursive=false`

## 7. Cross-Boundary API Routes (Frontend <-> Backend Stitched)

- **`ROUTE /orders`** (`chronos-core/src/quality_gate/tests.rs:249`) — no stitched callers
- **`GET /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`GET /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`POST /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers
- **`ROUTE /orders`** (`fixtures/ts-express-api/src/orderService.ts:183`) — no stitched callers
- **`ROUTE /orders/:id`** (`fixtures/ts-express-api/src/orderService.ts:192`) — no stitched callers
- **`ROUTE /orders/:id/discount`** (`fixtures/ts-express-api/src/orderService.ts:202`) — no stitched callers

## 8. Git Temporal Co-Change Coupling (`CO_CHANGES_WITH`)

Files that historically change together in Git commits. When modifying the left file, verify whether the right partner also requires updates:

- `algorithms_tests.rs` $\rightarrow$ `algorithms.rs` (**100%** co-change confidence)
- `arena.rs` $\rightarrow$ `sandbox.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `search.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `explore.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `algorithms.rs` (**100%** co-change confidence)
- `audit.rs` $\rightarrow$ `tests.rs` (**100%** co-change confidence)
- `changed.rs` $\rightarrow$ `changed_exec.rs` (**100%** co-change confidence)
- `changed.rs` $\rightarrow$ `verdict.rs` (**100%** co-change confidence)
- `changed.rs` $\rightarrow$ `main.rs` (**100%** co-change confidence)
- `changed.rs` $\rightarrow$ `arena.rs` (**100%** co-change confidence)
- `changed.rs` $\rightarrow$ `sandbox.rs` (**100%** co-change confidence)
- `changed_exec.rs` $\rightarrow$ `changed.rs` (**100%** co-change confidence)


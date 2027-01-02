---
name: chronos-agent
description: >-
  Use this skill whenever analyzing code architecture, checking blast-radius impact before refactoring,
  finding O(N^2) nested-loop bottlenecks, querying the SQLite WAL/FTS5 5D Knowledge Graph via read-only SQL or BM25,
  running the streaming parallel indexer or repeatable SCIP ingest, hydrating runtime telemetry profiles,
  or running Super-Mutant verification gates in CHRONOS-AGENT.
---

# CHRONOS-AGENT 5D Code Intelligence Skill (CHRONOS-AGENT)

This skill connects **Google Antigravity (`agy`)**, **Claude Code**, **OpenAI Codex**, and **OpenCode** to the **CHRONOS 5D Living Code Graph** (`chronos-mcp`, backed by SQLite WAL/FTS5 `.chronos/graph.db`, streaming parallel `chronos index`, and repeatable `chronos index --scip` overlays).

## Primary High-Centrality Hubs in `CHRONOS-AGENT`

- **Top PageRank Hubs:** `normalize_graph_path` (`0.0097`), `to_clean_posix` (`0.0085`), `new` (`0.0052`), `meta_is_symlink_or_reparse` (`0.0041`), `open_in_memory` (`0.0040`)

## Mandatory 4-Step Verification Workflow (15 Canonical / 12 `--readonly` MCP Tools)

1. **1-Call Subagent Discovery (`chronos_explore` — Zero Context Bloat):**
   - Call `chronos_explore` (`query`, `file_filter`, `max_symbols`) to get top BM25 symbols, verbatim source code (`start_line..=end_line`), caller/callee topology, user-facing `verification_surfaces`, and `four_angle_diagnostics` (`Reuse`, `Efficiency`, `Simplification`, `Altitude`) in a single `<15ms` call.
   - Or call `chronos_get_architecture`, `chronos_search_graph`, `chronos_get_snippet`, and `chronos_query_graph` (7-layer sandboxed read-only SQLite `v4` SQL with `WITH RECURSIVE` and FTS5 `bm25()` over `nodes` [incl. 5 coverage cols: `line_coverage_pct`, `covered_lines`, `coverable_lines`, `branch_coverage_pct`, `coverage_hydrated`], `edges`, `file_imports`, `file_coverage`, `fts_nodes`, `co_changes`, `file_hashes`, `schema_meta`, or via CLI `chronos query`).
   - Run `chronos index` (or `chronos index --scip <index.scip>` for compiler-exact SCIP edges) to refresh `.chronos/graph.db`, and `chronos coverage <report>` (or `chronos_hydrate_telemetry`) to hydrate freshness-checked `lcov`/`llvm-cov`/`cobertura`/`istanbul` coverage.

2. **Pre-Edit 5D Blast-Radius & Structured Findings Gate:**
   - Before modifying any public function, struct, or HTTP route, call `chronos_blast_radius` (`symbol_name`, `contract_breaking: true/false`, `detail: "summary"`).
   - Inspect `verification_surfaces` (real API routes / CLI commands / root entrypoints to exercise), `structured_findings` (line-anchored `failure_scenario` + `CONFIRMED`/`PLAUSIBLE` verdicts), `confidence_interval`, and Git `CO_CHANGES_WITH` partners.

3. **Atomic Patch Plans, Policy Governance (`chronos.toml`), Contract Broker & 4-Angle Review Check:**
   - Apply multi-file edits via `chronos_apply_plan` (or `chronos apply-plan <plan.json>`) for fresh-parse staging, 5-gate post-edit quality delta evaluation (syntax, contract, orphans, complexity, line-free `chronos.toml` policy), and rollback-safe atomic commits (`chronos_edit_symbol` enforces Stage 2.5 policy delta too).
   - Run `chronos check --ci --json` (`CHRONOS007`–`009`) or call `chronos_analyze_file` (`file_path`, `detail: "complete"`) to inspect 4-Angle Code Review diagnostics (`Reuse`, `Efficiency`, `Simplification`, `Altitude`) plus `policy_violations`, and `chronos_contract_status` to drain breaking signature alerts.

4. **Risk-Tiered Test & Diff-Scoped Super-Mutant Verification Gate:**
   - Before completing a task on core business logic, run `chronos verify --changed --json`, `chronos mutate --changed --json` (CST-aware `OnceLock` Super-Mutants with freshness-checked `0`-hit skips), `chronos_mutation_gate` (`file_path`), or `chronos diff --staged --coverage <path> --policy-config chronos.toml --json --ci` (`CHRONOS001`–`009`) to verify graph-traced tests pass with explicit `residual_unknowns`.

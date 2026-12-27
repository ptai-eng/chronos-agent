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

- **Top PageRank Hubs:** `normalize_graph_path` (`0.0068`), `to_clean_posix` (`0.0061`), `node_text` (`0.0051`), `open_in_memory` (`0.0044`), `new` (`0.0040`)

## Mandatory 4-Step Verification Workflow (15 MCP Tools)

1. **1-Call Subagent Discovery (`chronos_explore` — Zero Context Bloat):**
   - Call `chronos_explore` (`query`, `file_filter`, `max_symbols`) to get top BM25 symbols, verbatim source code (`start_line..=end_line`), caller/callee topology, user-facing `verification_surfaces`, and `four_angle_diagnostics` (`Reuse`, `Efficiency`, `Simplification`, `Altitude`) in a single `<15ms` call.
   - Or call `chronos_get_architecture`, `chronos_search_graph`, `chronos_get_snippet`, and `chronos_query_graph` (7-layer sandboxed read-only SQLite SQL with `WITH RECURSIVE` and FTS5 `bm25()` over `nodes`, `edges`, `fts_nodes`, `co_changes`, `file_hashes`, `schema_meta`, or via CLI `chronos query`).
   - Run `chronos index` (or `chronos index --scip <index.scip>` for compiler-exact SCIP edges) to refresh `.chronos/graph.db`.

2. **Pre-Edit 5D Blast-Radius & Structured Findings Gate:**
   - Before modifying any public function, struct, or HTTP route, call `chronos_blast_radius` (`symbol_name`, `contract_breaking: true/false`, `detail: "summary"`).
   - Inspect `verification_surfaces` (real API routes / CLI commands / root entrypoints to exercise), `structured_findings` (line-anchored `failure_scenario` + `CONFIRMED`/`PLAUSIBLE` verdicts), `confidence_interval`, and Git `CO_CHANGES_WITH` partners.

3. **Atomic Patch Plans, Semantic Contract Broker & 4-Angle Review Check:**
   - Apply multi-file edits via `chronos_apply_plan` (or `chronos apply-plan <plan.json>`) for fresh-parse staging, 4-gate post-edit quality delta evaluation (syntax, contract, orphans, complexity), and rollback-safe atomic commits.
   - Call `chronos_analyze_file` (`file_path`, `detail: "complete"`) to inspect 4-Angle Code Review diagnostics (`Reuse` duplicate candidates, `Efficiency` loop scans, `Simplification` nesting depth, `Altitude` hub centrality) and `chronos_contract_status` to drain breaking signature alerts.

4. **Risk-Tiered Test & Super-Mutant Verification Gate:**
   - Before completing a task on core business logic, run `chronos verify --changed --json`, `chronos_mutation_gate` (`file_path`), or `chronos diff --staged --json --ci` to verify graph-traced tests pass with explicit `residual_unknowns` and kill synthetic code mutants.

# Changelog

All notable changes to **CHRONOS-AGENT** are documented in this file.

## [1.9.0] - 2026-12-25

### Precision Graph Engine v2 (Compiler-Verified SCIP Gains)
- **4-Tier Precision Call Resolver (`CandidateIndex`) & Deferred Batch Ingestion:** Replaced flat global `name_to_id` matching with a 4-tier scoped, receiver-typed, import-aware, and fluent-builder-chain resolver (`chronos-core/src/graph/{resolver,resolver_index,external_calls}.rs`). Bulk indexing loops in `WorkspaceSession` and `PersistentGraphStore` now use `ingest_parsed_module_deferred()` followed by a single resolution pass, eliminating $O(F^2)$ parse-order bias.
- **Rich `CallRef`, Multi-Site `ChronosEdge`, & 7-Language Parser Upgrades:** Added `CallKind`, exact `caller_id`, receiver/type `qualifier`, `enclosing_loop_depth`, `struct_fields`, and `local_types` across Rust, TypeScript/JavaScript, Python, Go, C/C++, and Java parsers. Fixed multiline `.method()` line stamping, Rust turbofish (`generic_function`) unwrapping, multi-`impl` caller disambiguation, nested `use` AST walking, `token_tree` macro filtering, and `#[cfg(test)]` helper vs `TestCase` tagging. `ChronosEdge` now preserves all deduplicated `call_site_lines` and max `call_loop_depth` per `(caller, callee)` pair.
- **Measured SCIP Ground-Truth Results (`benchmarks/eval/`):**
  - **`CHRONOS-AGENT` (self):** Precision **`87.61%` -> `99.91%`** (`2283/2285`), Internal Recall **`56.55%` -> `88.78%`** (`2286/2575`), Homonym False Edges **`148` -> `2`**, Unverifiable Edges **`352` -> `6`**.
  - **`ripgrep` (`496a9db`):** Precision **`47.96%` -> `96.96%`** (`6166/6359`), Internal Recall **`17.95%` -> `54.74%`** (`6209/11343`), Homonym False Edges **`1,260` -> `159`**, Unverifiable Edges **`1,361` -> `168`**.
- **Explicit `external_calls` Coverage Transparency:** Stdlib and external crate calls are classified separately from `unresolved_calls` in `ChronosGraph`, `GraphStatusReport`, `CoverageReport`, and MCP tool outputs (`chronos_explore`, `chronos_analyze_file`, `chronos_find_hotspots`).

### Graph Algorithms, Blast-Radius & Code Quality
- **$O(V + E)$ Tarjan SCC Loop-Depth Propagation:** Replaced legacy fixed-point propagation with exact reverse-topological Tarjan SCC propagation (`recompute_transitive_loop_depths_scc`), eliminating false saturation (`transitive_loop_depth == 10` nodes on `CHRONOS-AGENT` dropped from **`232` -> `0`**, max depth **`6`**) while accurately detecting direct and mutual recursion.
- **Flat-Vec PageRank, Personalized PageRank (PPR) & Multi-Hop Blast Radius:** Rewrote `compute_pagerank` on flat `Vec<f64>` buffers (ignoring self-loop sink traps while preserving self-edges in the graph), added `compute_personalized_pagerank` (`Bidirectional` & `Reverse`), fused PPR into `chronos_explore`, and upgraded `ImpactAnalyzer` to bounded 5-hop reverse BFS collecting `ApiRoute` nodes at every hop with deduplicated `analyze_diff`.
- **Modularization & Zero-Warning Clippy CI Gate:** Split monolithic AST, graph, and Kuzu persistence modules into cohesive submodules (all refactored core modules `< 900` LOC), resolved all 54 pre-existing workspace Clippy warnings, tightened `.github/workflows/ci.yml` to `cargo clippy --workspace --all-targets -- -D warnings`, and fixed Windows PowerShell 5.1 stderr handling in `scripts/eval_scip.ps1`.

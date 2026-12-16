# SCIP Call-Graph Evaluation Harness

`chronos-eval` measures CHRONOS-AGENT's static call-graph precision and internal recall against a compiler-backed ground truth produced by `rust-analyzer scip`.

## Why This Exists

Tree-sitter-only call resolvers can easily over-link homonym symbols (such as `new`, `as_str`, `default`, `ok`, `find`) or silently miss qualified calls. This harness establishes an objective, reproducible baseline (`baseline-v1.8.2.json`) before modifying the call resolver in `v1.9.0`.

## Running the Harness

Prerequisites:
- Rust toolchain (`cargo`)
- `rust-analyzer` on `PATH` (tested with `rust-analyzer 1.98.0`)

Windows (PowerShell):
```powershell
# Release build (default)
.\scripts\eval_scip.ps1 -Workspace . -Output benchmarks/eval/baseline-v1.8.2.json

# Fast local run reusing existing target/debug cache
.\scripts\eval_scip.ps1 -Workspace . -Output benchmarks/eval/baseline-v1.8.2.json -DebugBuild
```

Linux / macOS:
```bash
bash scripts/eval_scip.sh --workspace . --output benchmarks/eval/baseline-v1.8.2.json
# Or reuse debug cache:
bash scripts/eval_scip.sh --workspace . --output benchmarks/eval/baseline-v1.8.2.json --debug
```

## Methodology & Metric Definitions

1. **SCIP Oracle Extraction (`chronos-eval/src/scip_oracle.rs`)**:
   - Pass 1 indexes all internal function/method definitions (`SymbolRole::Definition` on SCIP method descriptors ending in `(<disambiguator>).`).
   - Pass 2 collects non-definition, non-import occurrences targeting those internal definitions, filtered by call-site syntax (`(` or `::<` immediately following the identifier span) to exclude `use` imports and function-pointer values.
   - All 0-based SCIP line numbers are converted to 1-based editor lines.
2. **CHRONOS Extraction (`chronos-eval/src/chronos_side.rs`)**:
   - Indexes the workspace in pure in-memory mode via `WorkspaceSession::open_in_memory(workspace, true)`.
   - Collects all `EdgeKind::Calls` edges that carry a `call_site_line` and target a `NodeKind::Function` node.
3. **Edge Matching (`chronos-eval/src/metrics.rs`)**:
   - Only CHRONOS edges originating in files indexed by SCIP (`in_scope_chronos_edges`) are scored; edges from non-SCIP languages (e.g., TypeScript/JavaScript/Python) are reported separately in `coverage.out_of_scope_chronos_edges`.
   - A CHRONOS edge at `(file, line)` is **verifiable** if the SCIP oracle contains at least one internal call on `(file, line)`. Otherwise it is reported separately under `unverifiable_chronos_edges` and excluded from the precision denominator.
   - A verifiable CHRONOS edge **matches** an oracle call on `(file, line)` when `chronos.callee_file == oracle.def_file` and `callee_start_line <= oracle.def_line <= callee_end_line`.
   - **Precision** = `matched_chronos_edges / verifiable_chronos_edges`.
   - **Internal Recall** = `matched_oracle_calls / total_oracle_calls`.
   - **Homonym False Edges** = subset of false verifiable edges where CHRONOS resolved a different definition sharing the same short function name as an oracle call on that line.

## Known Limitations (`residual_unknowns`)

Every JSON report carries explicit `coverage` and `residual_unknowns` fields:
- `rust-analyzer scip` does not emit complete call occurrences for calls expanded inside declarative/procedural macros, `dyn Trait` dynamic dispatch, closures/function pointers, or `build.rs` generated code.
- `ChronosGraph::add_edge` currently deduplicates `Calls` edges per `(caller, callee)` pair and keeps only the first `call_site_line`, which lowers line-level recall when a caller invokes the same callee multiple times.
- Consequently, metrics are designed for **relative regression comparison across releases** (`v1.8.2` -> `v1.9.0` -> `v2.0.0`), not as an absolute ceiling of static analysis.

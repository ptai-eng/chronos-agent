# SCIP Call-Graph Evaluation Harness

`chronos-eval` measures CHRONOS-AGENT's static call-graph precision and internal recall against a compiler-backed ground truth produced by `rust-analyzer scip`.

## Why This Exists

Tree-sitter-only call resolvers can easily over-link homonym symbols (such as `new`, `as_str`, `default`, `ok`, `find`) or silently miss qualified calls. This harness establishes objective, reproducible baselines (`baseline-v1.8.2.json`, `baseline-v1.9.0-chronos.json`, `baseline-v1.9.0-ripgrep.json`) across both self-evaluation and external Rust corpora.

## Verified Release Progression (`v1.8.2` -> `v1.9.0`)

| Corpus | Release | Precision | Internal Recall | Homonym FPs | Unverifiable Edges | Baseline Artifact |
| :--- | :---: | :---: | :---: | :---: | :---: | :--- |
| **`CHRONOS-AGENT`** (self) | `v1.8.2` | `87.61%` (`1216/1388`) | `56.55%` (`1218/2154`) | `148` | `352` | `baseline-v1.8.2.json` |
| **`CHRONOS-AGENT`** (self) | **`v1.9.0`** | **`99.91%`** (`2283/2285`) | **`88.78%`** (`2286/2575`) | **`2`** | **`6`** | `baseline-v1.9.0-chronos.json` |
| **`ripgrep`** (`496a9db8afade4e21334133af92fabff15f7cf4e`) | `v1.8.2` | `47.96%` (`2027/4226`) | `17.95%` (`2036/11343`) | `1,260` | `1,361` | *(pre-v1.9.0 audit)* |
| **`ripgrep`** (`496a9db8afade4e21334133af92fabff15f7cf4e`) | **`v1.9.0`** | **`96.96%`** (`6166/6359`) | **`54.74%`** (`6209/11343`) | **`159`** | **`168`** | `baseline-v1.9.0-ripgrep.json` |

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
- `rust-analyzer scip` does not emit complete call occurrences for calls expanded inside declarative/procedural macros (such as `ripgrep`'s `rgtest!` test macros), `dyn Trait` dynamic dispatch, closures/function pointers, or `build.rs` generated code.
- As of `v1.9.0`, `ChronosGraph::add_edge` merges all distinct call-site lines per `(caller, callee)` edge into `call_site_lines: Vec<usize>` and `chronos-eval` scores every call site via `edge.all_call_site_lines()`, eliminating the single-line deduplication recall loss present in `v1.8.2`.
- Consequently, metrics are designed for **relative regression comparison across releases** (`v1.8.2` -> `v1.9.0` -> `v2.0.0`), not as an absolute ceiling of static analysis.

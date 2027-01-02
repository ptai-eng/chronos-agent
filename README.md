<p align="center">
  <img src="assets/chronos_hero_banner.svg" alt="CHRONOS-AGENT — Single-Binary Rust MCP Engine for Gated Code Editing" width="100%"/>
</p>

<h1 align="center">CHRONOS-AGENT</h1>

<p align="center">
  <strong>Single-binary Rust MCP server (Tree-sitter + SQLite WAL/FTS5 + SCIP + Sandboxed Rhai) for fresh-parse AST symbol editing, edge-verified multi-file refactoring, and blast-radius gating. No LSP daemon, CMake, or C++ runtime required.</strong>
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/@ptai-eng/chronos-mcp"><img src="https://img.shields.io/npm/v/@ptai-eng/chronos-mcp?style=flat-square&color=CB3837&logo=npm&logoColor=white" alt="npm @ptai-eng/chronos-mcp"></a>
  <a href="https://registry.modelcontextprotocol.io/v0.1/servers?search=io.github.ptai-eng/chronos-agent"><img src="https://img.shields.io/badge/MCP%20Registry-io.github.ptai--eng%2Fchronos--agent-0F766E?style=flat-square" alt="Official MCP Registry"></a>
  <a href="https://marketplace.visualstudio.com/items?itemName=ptai-eng.chronos-agent"><img src="https://img.shields.io/badge/VS%20Code%20Marketplace-CHRONOS%20Agent-007ACC?style=flat-square&logo=visualstudiocode&logoColor=white" alt="VS Code Marketplace"></a>
  <a href="https://www.rust-lang.org"><img src="https://img.shields.io/badge/Rust-2021%20Edition-EB6C36?style=flat-square&logo=rust&logoColor=white" alt="Rust Edition"></a>
  <a href="https://spec.modelcontextprotocol.io"><img src="https://img.shields.io/badge/MCP-15%20Tools%20%282025--11--25%29-2E5AA8?style=flat-square" alt="MCP Protocol 15 Tools"></a>
  <a href="./SECURITY.md"><img src="https://img.shields.io/badge/Security-Local--First-B42318?style=flat-square" alt="Local-First Security"></a>
  <a href="https://glama.ai/mcp/servers/ptai-eng/chronos-agent"><img src="https://glama.ai/mcp/servers/ptai-eng/chronos-agent/badges/score.svg" alt="Glama MCP Score"></a>
</p>

<p align="center">
  <img src="assets/chronos_demo.gif" alt="CHRONOS-AGENT Terminal Demo: 1-Call Explore, Stage 2 Signature Gate &amp; Edge-Verified Rename" width="96%"/>
</p>

## 30-Second Quickstart

**Zero-install via `npx` (requires Node.js 18+; auto-fetches your OS release binary):**
```bash
npx -y @ptai-eng/chronos-mcp --workspace .
```

**Or install prebuilt binaries (`chronos` CLI + `chronos-mcp` server) without Node.js, C++, or Rust:**

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/ptai-eng/chronos-agent/main/scripts/install.ps1 | iex
```

**macOS (Apple Silicon) & Linux (x64):**
```bash
curl -fsSL https://raw.githubusercontent.com/ptai-eng/chronos-agent/main/scripts/install.sh | sh
```

*(Other options: **Homebrew** via `brew install ptai-eng/tap/chronos` / [`packaging/homebrew/chronos.rb`](./packaging/homebrew/chronos.rb), [`cargo-binstall`](https://github.com/cargo-bins/cargo-binstall) via `cargo binstall --git https://github.com/ptai-eng/chronos-agent chronos-cli chronos-mcp`, or OCI container `docker run -i --rm -v "${PWD}:/workspace" ghcr.io/ptai-eng/chronos-agent:latest` via the [Official MCP Registry](https://registry.modelcontextprotocol.io/v0.1/servers?search=io.github.ptai-eng/chronos-agent). All release downloads verify `SHA256SUMS.txt` before extraction.)*

Bootstrap configs for Codex, Antigravity, Claude Code, Cursor, OpenCode, Windsurf, Copilot, and Cline in any workspace:

```bash
cd your-project
chronos init --client all --with-hooks
```

Or drop `@ptai-eng/chronos-mcp` (or `chronos-mcp`) directly into any MCP client config:

```json
{
  "mcpServers": {
    "chronos-agent": {
      "command": "npx",
      "args": ["-y", "@ptai-eng/chronos-mcp", "--workspace", "."]
    }
  }
}
```

<p align="center">
  <a href="https://glama.ai/mcp/servers/ptai-eng/chronos-agent">
    <img width="380" height="200" src="https://glama.ai/mcp/servers/ptai-eng/chronos-agent/badges/card.svg" alt="CHRONOS-AGENT MCP server on Glama" />
  </a>
</p>

---

## Table of Contents

- [Why CHRONOS vs. Serena & Built-in Grep](#why-chronos-vs-serena--built-in-grep)
- [Pull Request Blast-Radius Gate (`chronos-action`)](#pull-request-blast-radius-gate-chronos-action)
- [Core Subsystems & Verification Guarantees](#core-subsystems--verification-guarantees)
- [Core Architecture](#core-architecture)
- [Benchmarks & Scale Verification](#benchmarks--scale-verification)
- [Capability Matrix](#capability-matrix)
- [15 Canonical MCP Tools](#15-canonical-mcp-tools)
- [VS Code Extension](#vs-code-extension)
- [CLI Command Suite & Build from Source](#cli-command-suite--build-from-source)
- [Security & Local-First Guarantees](#security--local-first-guarantees)

---

## Why CHRONOS vs. Serena & Built-in Grep

Coding agents normally inspect repositories with sequential `grep` + line-range reads and apply raw string diffs without knowing who calls a function or whether `foo` also appears as an unrelated local variable.

| Aspect | Built-in Agent Grep / Line Edits | Daemon LSP MCPs (e.g. Serena) | **CHRONOS-AGENT** |
| :--- | :--- | :--- | :--- |
| **Runtime Model** | Text regex per turn | Background language server daemon per language | **Single Rust binary (streaming parallel indexer, `<27 ms` warm SQL `p95` at 955K LOC, zero daemon)** |
| **Symbol Editing Safety** | Trusts stale line numbers / diff hunks | LSP offsets + text rewrite | **Fresh Tree-sitter re-parse on every write + 2-Stage Gate** (`syntax_error` & `blocked_requires_force` when signature changes on callers) |
| **Multi-File Rename** | Global text search/replace risks corrupting locals & comments | Compiler/LSP reference list | **AST identifier classification** separating `verified_edits` (`CALLS`/`TESTS`/imports) from `candidate_sites` (`obj.method()`, shadowed locals) + atomic rollback |
| **Impact & Test Awareness** | None | Caller references when server is warm | **SQLite WAL/FTS5 5D graph + repeatable SCIP overlays + Git co-change coupling + Reverse-BFS entrypoints (`verification_surfaces`) + Mutation testing** |
| **Hybrid Disambiguation** | Zero semantic guarantees | Full compiler type resolution when LSP compiles cleanly | **Zero-daemon AST by default, repeatable compiler-grade SCIP overlays (`chronos index --scip`), plus opt-in Hybrid `LspSemanticAdapter` (`use_lsp: true` / `chronos lsp-hydrate`)** |

---

## Pull Request Blast-Radius Gate (`chronos-action`)

Drop CHRONOS directly into any GitHub Pull Request workflow in 5 lines — no Rust toolchain, no LSP daemon, and advisory-only (`fail-on: none`) by default:

```yaml
- uses: actions/checkout@v5
  with: { fetch-depth: 0 }
- uses: ptai-eng/chronos-action@v2
```

In a single pass over the full repository graph (`chronos diff`), the action:
- **Posts one sticky PR summary comment** with risk tier (`LOW` / `MEDIUM` / `HIGH` / `CRITICAL`), contract-breaking signature diffs (`ModuleSignature`), transitive callers, affected HTTP/API routes, missing Git `CO_CHANGES_WITH` partners, and covering tests (degrading gracefully to `$GITHUB_STEP_SUMMARY` on fork PRs).
- **Uploads OASIS SARIF (`CHRONOS001`–`CHRONOS009`)** to GitHub Code Scanning with line-shift-invariant `partialFingerprints` covering contract breaks, blast-radius, missing co-changes, loop amplification, untested high-impact code, complexity, layer boundaries, forbidden imports, and policy thresholds.
- **Attaches a single-file offline HTML blast-radius report (`< 2 MB`)** with zero external CDN dependencies, strict CSP, and an interactive inline SVG graph explorer.

See [`action/README.md`](./action/README.md) for inputs (`fail-on`, `min-cochange`, `coverage-path`, `policy-config`, `upload-sarif`, `html-artifact`) and outputs.

---

## Core Subsystems & Verification Guarantees

`CHRONOS-AGENT` operates as a gated **index + read + edit + refactor + script + evaluate** workspace engine across 7 language families (`.ts`/`.tsx`/`.js`/`.jsx`, `.py`, `.rs`, `.go`, `.c`/`.cpp`, `.java`):

| Subsystem | Capabilities & Safety Guards |
| :--- | :--- |
| **1. Streaming Parallel Indexer & Repeatable SCIP Overlay (`chronos index`)** | 5-stage `ignore` + `rayon` pipeline (`DEFAULT_MAX_FILES = 100,000`, `2 MiB` file cap, `mtime`/size + `xxHash64` incremental deltas, `cochange_head_sha` Git cache) persists to single-file `.chronos/graph.db` (**SQLite `v4` WAL/FTS5**, including `file_imports`, `file_coverage`, and 5 `nodes` coverage cols). Repeatable `chronos index --scip <file>` overlays compiler-verified edges from `rust-analyzer`, `scip-typescript`, and `scip-python` with homonym pruning, staleness detection, and bounded protobuf decoding. |
| **2. Fresh-Parse AST Editing (`chronos_edit_symbol` #13 & `chronos edit`)** | Reads current bytes from disk and parses a fresh Tree-sitter CST before every edit (`declaration_span` vs. `full_symbol_span`). Deduplicates `#[attributes]`, `@decorators`, and doc-comments, matches target column indentation, preserves UTF-8 BOM & `CRLF`/`LF` via `AtomicFileWriter`, and enforces a **Stage 1 / 2 / 2.5 Gate** (syntax, signature contract & `fan_in > 0`, and line-free `chronos.toml` policy delta). |
| **3. Edge-Verified Refactoring (`chronos_refactor_symbol` #14, `chronos rename`, `chronos delete`)** | Classifies AST identifiers while skipping comments and string literals, protects module-path prefixes (`use crate::math::math;`), blocks `blocked_ambiguous_rename` on candidates/homonyms/unresolved calls without `--force`, validates syntax on 100% of touched files before transactional rollback-safe commit, and hardens `safe_delete` against callers, tests, `ApiRoute`s, entrypoints, `pub`/export coverage gaps, and polyglot interface/trait overrides (Rust, TypeScript, Java, Go). |
| **4. Transactional Patch Plans & 5-Gate Quality Delta (`chronos_apply_plan` #15, `chronos apply-plan`, `chronos verify`)** | Stages multi-file edits (`replace_symbol_body`, `insert_before_symbol`, `insert_after_symbol`, `rename_symbol`, `safe_delete`) against fresh-parsed SHA-256 `expected_hash` guards, scores every staged edit through a zero-clone `ShadowGraphOverlay` **5-gate quality delta** (syntax, contract, orphans, complexity, line-free `chronos.toml` policy), commits atomically with 5-stage rollback + `GraphFileBackup`, and runs risk-tiered post-edit verification (`chronos verify --changed`) via a zero-shell runner with explicit `residual_unknowns`. |
| **5. Progressive `chronos_explore` (#12) & Opt-In Hybrid LSP** | Supports `Class/*` wildcard outlines (with per-`impl` `NodeId` isolation in Rust), `include_body: false` signature outlines, `depth` child expansion, batch `queries[]`, inline `include_blast_radius`, and opt-in `LspSemanticAdapter` (`rust-analyzer`, `typescript-language-server`, `pyright`, `gopls`, `clangd`, `jdtls`). Delivers **-69% to -72% estimated tokens** and **3x–4x fewer round-trips** vs. grep+read in [`benchmarks/`](./benchmarks/README.md). |
| **6. 7-Layer Read-Only SQL Sandbox & Sandboxed Rhai Engine (`chronos query`, `chronos eval`, `chronos repl`)** | `chronos_query_graph` and `chronos query` execute read-only SQL (`SELECT` / `WITH`) through a 7-layer SQLite sandbox (default-DENY authorizer, `SQLITE_LIMIT_*` caps, VM op & wall-clock interrupt) over `nodes`, `edges`, `file_imports`, `file_coverage`, `file_hashes`, `co_changes`, and `fts_nodes`. Embedded `rhai` (`Engine::new_raw()`, bounded at `50_000` ops, zero disk/network/shell I/O) exposes `sql(q)` under strict `ScriptProfile::ReadOnly` (MCP / `--readonly`) vs. `ScriptProfile::FullCli` profiles. |
| **7. Architecture Governance, Coverage Hydration & Diff-Scoped Mutation (`chronos check`, `chronos coverage`, `chronos mutate --changed`)** | Strict `chronos.toml` policy enforcement (`globset` layer boundaries with exact `PolicyEdgePath`, `forbidden_imports`, thresholds) across CLI, `diff`/SARIF (`CHRONOS007`–`009`), Gate 5, and Stage 2.5. Freshness-checked coverage hydrator supports `lcov`, `llvm-cov` JSON, XXE-hardened `cobertura` XML, and `istanbul` JSON (`content_hash == live xxHash64` verified; stale data stays `None` + `residual_unknowns`). Single-build CST-aware `OnceLock` Super-Mutant (`chronos mutate --changed`) mutates expression-only changed non-test hunks with `RunnerError`/`CompileError`/`TimedOut` separation. |
| **8. PR Diff Gate, SARIF & Offline HTML (`chronos diff` & `chronos export --html`)** | Single-pass PR impact analysis emits JSON, Markdown, OASIS SARIF (`CHRONOS001`–`009`), and zero-CDN `< 2 MB` interactive HTML reports from one full-workspace index pass with optional `--coverage` and `--policy-config`, backed by the bundled Node 24 [`ptai-eng/chronos-action`](./action/README.md). |

*(Release history and versioned binaries live on [GitHub Releases](https://github.com/ptai-eng/chronos-agent/releases).)*

---

## Core Architecture

<p align="center">
  <img src="assets/chronos_architecture.svg" alt="CHRONOS-AGENT Architecture Schematic" width="100%"/>
</p>

| Component | Responsibility | Crate Path |
| :--- | :--- | :--- |
| **Knowledge Graph &amp; SQLite `v4` Store** | `Petgraph` call/import/test topology, `pending_import_refs` retry, single-file **SQLite `v4` WAL/FTS5** (`file_imports`, `file_coverage`, 5 `nodes` coverage cols), 7-layer read-only SQL sandbox, BM25 + `Class/*` exploration, Git co-change mining | `chronos-core/src/graph/` |
| **Streaming Indexer &amp; SCIP Overlay** | 5-stage `ignore` + `rayon` parallel indexer, `mtime`/`xxHash64` incremental deltas, repeatable SCIP protobuf ingest (`--scip`) with homonym pruning &amp; staleness checks | `chronos-core/src/{indexer,scip}/` |
| **Policy Governance &amp; Coverage Hydration** | Strict `chronos.toml` parser (`deny_unknown_fields`, `globset` layers, `forbidden_imports`, thresholds, line-free delta), 4-format coverage hydrator (`lcov`, `llvm-cov`, XXE-safe `cobertura`, `istanbul`) with `content_hash` freshness | `chronos-core/src/{policy,coverage}/` |
| **Fresh AST Editor, Patch Plans &amp; Refactor** | Tree-sitter 7-language parsers (with `ImportRef.line`, TSX/JSX, CommonJS, FastAPI routes), `FreshParsedFile` trivia spans, `AtomicFileWriter`, `chronos_edit_symbol`, `chronos_refactor_symbol`, transactional `ast/plan/` | `chronos-core/src/ast/` |
| **Quality Delta Gate &amp; Post-Edit Verify** | Zero-clone `ShadowGraphOverlay` 5-gate delta evaluator (syntax, contract, orphans, complexity, policy) and risk-tiered `chronos verify --changed` with zero-shell test execution &amp; explicit `residual_unknowns` | `chronos-core/src/{quality_gate,verify}/` |
| **Sandboxed Rhai Script Engine** | `Engine::new_raw()` with `50_000` ops ceiling and `sql(q)` binding separating `ScriptProfile::ReadOnly` (MCP) from `ScriptProfile::FullCli` | `chronos-core/src/script/` |
| **Contract Broker &amp; Blast Radius** | 300ms debounced watcher, signature fingerprinting, PageRank impact scoring, confidence intervals, 4-angle audit, surface tracer, SARIF `CHRONOS001`–`009` | `chronos-core/src/{contract,blast_radius}/` |
| **Super-Mutant &amp; Telemetry** | CST-aware expression-only `OnceLock` Super-Mutant (`chronos mutate --changed`, `CHRONOS_MUTANT_ID`), hardened sandbox/watchdog, offline `.cpuprofile`/OTLP hydrator, opt-in CDP V8 (`--features cdp`) &amp; Linux eBPF (`--features ebpf`) | `chronos-core/src/{mutation,telemetry}/` |

---

## Benchmarks & Scale Verification

Measured on Windows 11 x64 (16 vCPU) across 6 pinned real-world corpora in [`benchmarks/v2/`](./benchmarks/v2/README.md) ([raw JSON artifacts](./benchmarks/v2/results/)):

- **Build & Footprint:** Clean uncached release build completes in **`165.23s`** (**`3.64x` faster** than the legacy C++ graph engine at `600.95s`), with **`0`** CMake/C++ dependencies, **`120`** unique `chronos-core` crates (down from `202`), and a **`11.84 MiB`** release archive (**`34.6%` smaller**).

### Indexing Scale, Memory & Query Latency

| Corpus | Language | Files / LOC | Cold Index | Peak RSS | DB Size (`.chronos/graph.db`) | 1-File Incremental | Warm SQL `p95` |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| `express` | JavaScript (CJS) | 142 / 22K | `0.18s` | `28.2 MiB` | `2.31 MiB` | `53.3 ms` | `1.33 ms` |
| `ripgrep` | Rust | 105 / 59K | `0.35s` | `53.4 MiB` | `3.89 MiB` | `56.6 ms` | `2.72 ms` |
| `hono` | TypeScript | 391 / 98K | `0.55s` | `59.7 MiB` | `6.64 MiB` | `66.5 ms` | `2.51 ms` |
| `tokio` | Rust | 824 / 198K | `0.88s` | `68.6 MiB` | `10.59 MiB` | `92.2 ms` | `5.51 ms` |
| `fastapi` | Python | 1,250 / 138K | `1.63s` | `86.3 MiB` | `36.99 MiB` | `245.9 ms` | `5.69 ms` |
| **`ruff`** | **Rust + Python** | **3,989 / 956K** | **`5.15s`** | **`300.8 MiB`** | **`66.92 MiB`** | **`451.3 ms`** | **`26.81 ms`** |

### Polyglot Call-Graph Accuracy (`chronos-eval` vs. Compiler SCIP Oracles)

| Corpus | Language / SCIP Oracle | AST-Only Precision / Recall | AST + `--scip` Precision | AST + `--scip` Internal Recall | Homonym False Edges |
| :--- | :--- | :---: | :---: | :---: | :---: |
| `CHRONOS-AGENT` | Rust (`rust-analyzer`) | `99.40%` / `86.66%` | **`100.00%`** (`3600/3600`) | **`100.00%`** (`3612/3612`) | **`0`** |
| `ripgrep` | Rust (`rust-analyzer`) | `96.67%` / `54.84%` | **`99.69%`** (`10853/10887`) | **`100.00%`** (`11343/11343`) | **`0`** |
| `fastapi` | Python (`scip-python`) | `99.86%` / `92.70%` | **`100.00%`** (`813/813`) | **`100.00%`** (`781/781`) | **`0`** |
| `express` | JS CJS (`scip-typescript`) | `93.33%` / `19.97%` | **`98.77%`** (`1364/1381`) | **`100.00%`** (`1332/1332`) | **`0`** |
| `hono` | TS (`scip-typescript`) | `89.33%` / `46.79%` | **`98.55%`** (`9025/9158`) | **`100.00%`** (`8372/8372`) | **`0`** |

---

## Capability Matrix

<p align="center">
  <img src="assets/chronos_benchmark_radar.svg" alt="CHRONOS-AGENT Capability Radar Benchmark" width="100%"/>
</p>

---

## 15 Canonical MCP Tools

`chronos-mcp` speaks **MCP (2025-11-25 / 2024-11-05)** over stdio JSON-RPC 2.0, exposes **15 canonical tools** (**12 `--readonly`**, plus compatibility aliases `chronos_replace_symbol_body`, `chronos_rename_symbol`, `chronos_safe_delete`), enforces `--readonly` guards, injects `_meta.contract_alerts`, and caps oversized replies cleanly via `max_answer_chars`:

| # | Tool Name | Mode | Category | Description |
| :---: | :--- | :---: | :--- | :--- |
| 1 | `chronos_analyze_file` | Read | Ingestion &amp; Audit | Parse source file (7 language families), sync SQLite `v4` WAL/FTS5 delta, and run 4-Angle Review Audit + `policy_violations`. |
| 2 | `chronos_query_hotspots` | Read | Telemetry | Rank runtime bottlenecks, PageRank hubs, and nested loop hotspots. |
| 3 | `chronos_blast_radius` | Read | Impact &amp; Findings | Compute PageRank blast-radius, `verification_surfaces`, `structured_findings`, Git co-changes, and uncertainty intervals. |
| 4 | `chronos_mutation_gate` | Read | Verification | Hardened graph-selected Super-Mutant runner (workspace containment, zero `split_whitespace()`, `RunnerError` isolation). |
| 5 | `chronos_contract_status` | Read | Contracts | Drain queued Semantic Contract Broker alerts from the Pre-Tool Execution Gate. |
| 6 | `chronos_query_graph` | Read | SQL | Run 7-layer sandboxed read-only SQL (`SELECT`/`WITH`) over SQLite `v4` WAL/FTS5 (`nodes`, `edges`, `file_imports`, `file_coverage`, `file_hashes`, `co_changes`, `fts_nodes`). |
| 7 | `chronos_search_graph` | Read | Discovery | Search symbols with BM25 / FTS5 identifier tokenization (`camelCase`/`snake_case`), regex, degree, and loop filters. |
| 8 | `chronos_get_snippet` | Read | Context | Read verbatim `start_line..=end_line` code with callers, callees, covering tests, and AST metrics. |
| 9 | `chronos_get_architecture` | Read | Topology | Index workspace incrementally, mine Git co-changes, and extract Label Propagation clusters + hotspots. |
| 10 | `chronos_hydrate_telemetry` | Read | Telemetry &amp; Coverage | Auto-detect and hydrate `.cpuprofile`, Speedscope/`py-spy`, Folded Flamegraph, OTLP JSON, or `lcov`/`llvm-cov`/`cobertura`/`istanbul` coverage. |
| 11 | `chronos_generate_agents_md` | Read/Preview | Multi-Agent | Synthesize [`AGENTS.md`](./AGENTS.md), [`CLAUDE.md`](./CLAUDE.md), [`GEMINI.md`](./GEMINI.md), Antigravity `SKILL.md`, Cursor `.mdc`, and hooks (`write_to_disk: true` blocked under `--readonly`). |
| 12 | `chronos_explore` | Read | **1-Call Context** | 1-call context engine supporting `Class/*` wildcards, `include_body: false`, `depth`, batch `queries[]`, inline `include_blast_radius`, and `ScriptProfile::ReadOnly` Rhai `script` (with `sql()`). |
| 13 | `chronos_edit_symbol` | **Write** | **AST Editing** | Fresh-parse `replace_body`, `insert_before`, `insert_after` with trivia dedup, BOM/CRLF preservation, and Stage 1 / 2 / 2.5 policy delta gate (alias `chronos_replace_symbol_body`; disabled in `--readonly`). |
| 14 | `chronos_refactor_symbol` | **Write / Preview** | **Refactoring** | Edge-verified `rename`, hardened `safe_delete`, and `preview_usages` (`verified_edits` vs. `candidate_sites`) with multi-file atomic rollback (aliases `chronos_rename_symbol`, `chronos_safe_delete`; `--readonly` permits `preview_usages` and `dry_run: true`). |
| 15 | `chronos_apply_plan` | **Write / Preview** | **Patch Plans** | Transactional multi-file patch plan engine with fresh-parse `expected_hash` checks, 5-gate post-edit quality delta (`syntax`, `contract`, `orphans`, `complexity`, `policy`), and 5-stage rollback (`--readonly` permits `dry_run: true`). |

### Supported AI Clients (`chronos init --client all --with-hooks`)

| Client / IDE | Generated Files |
| :--- | :--- |
| **OpenAI Codex CLI** | [`AGENTS.md`](./AGENTS.md), [`.codex/config.toml`](./.codex/config.toml) |
| **Google Antigravity (`agy`)** | [`GEMINI.md`](./GEMINI.md), [`.agents/skills/chronos-agent/SKILL.md`](./.agents/skills/chronos-agent/SKILL.md), [`.agents/plugins/chronos-agent/`](./.agents/plugins/chronos-agent/plugin.json), [`.agents/hooks.json`](./.agents/hooks.json) |
| **Anthropic Claude Code** | [`CLAUDE.md`](./CLAUDE.md), [`.mcp.json`](./.mcp.json), [`.claude/commands/chronos-audit.md`](./.claude/commands/chronos-audit.md), [`.claude/settings.json`](./.claude/settings.json) |
| **OpenCode, Cursor, Windsurf, Copilot, Cline** | [`opencode.json`](./opencode.json), [`.opencode/agent/chronos-auditor.md`](./.opencode/agent/chronos-auditor.md), [`.cursor/rules/chronos-5d.mdc`](./.cursor/rules/chronos-5d.mdc), [`.cursor/mcp.json`](./.cursor/mcp.json), [`.windsurfrules`](./.windsurfrules), [`.windsurf/mcp.json`](./.windsurf/mcp.json), [`.github/copilot-instructions.md`](./.github/copilot-instructions.md), [`.vscode/mcp.json`](./.vscode/mcp.json), [`.clinerules`](./.clinerules) |

Export AI SDK schemas directly for custom agent harnesses:

```bash
chronos schema --format responses > openai.json  # OpenAI Responses API (15 tools, strict: true)
chronos schema --format anthropic > claude.json  # Anthropic Messages API (15 tools, input_schema)
chronos schema --format gemini > gemini.json     # Google Gemini / Vertex AI (15 tools, functionDeclarations)
```

---

## VS Code Extension

<p align="center">
  <img src="assets/chronos_radar_dashboard.svg" alt="CHRONOS-AGENT Developer HUD &amp; Telemetry View" width="100%"/>
</p>

Install **"CHRONOS Agent"** from the [Visual Studio Marketplace](https://marketplace.visualstudio.com/items?itemName=ptai-eng.chronos-agent) (`chronos-vscode/`):
- **Incremental Watcher:** Re-indexes modified source files on save across all 7 language families and syncs `.chronos/graph.db` (**SQLite WAL/FTS5**).
- **Blast-Radius &amp; Uncertainty HUD:** Surfaces composite impact scores, confidence intervals, PageRank hubs, Git co-change partners, and surviving mutants inside VS Code.

---

## CLI Command Suite & Build from Source

### Common CLI Commands

```powershell
# 1. Streaming Parallel Workspace Indexing & Repeatable SCIP Compiler Overlays
chronos index --json
chronos index --scip rust.scip --scip ts.scip --json

# 2. Surgical AST Symbol Edit (with 2-stage syntax & blast-radius gate)
chronos edit charge --file src/billing.rs --op replace_body --code "pub fn charge(a: i32) -> i32 { a * 2 }" --dry-run

# 3. Edge-Verified Multi-File Rename, Hardened Safe Delete & Transactional Patch Plans
chronos rename compute_tax calculate_vat --file src/billing.rs --dry-run
chronos delete legacy_helper --file src/cleanup.rs
chronos apply-plan plan.json --dry-run --json
chronos verify --changed --json

# 4. Embedded Rhai 5D Scripting (One-Shot Eval & Interactive REPL)
chronos eval "hotspots(5)" --readonly --json
chronos repl

# 5. 1-Call Context Explore (Wildcards, Signature Outline & Blast-Radius)
chronos explore "OrderService/*" --no-body --depth 2 --blast-radius

# 6. Policy Governance, Coverage Hydration & Diff-Scoped Super-Mutants
chronos check --ci --json
chronos coverage lcov.info --strip-prefix /build/ --json
chronos mutate --changed --dry-run --json
chronos mutate --changed --json

# 7. Full Audit, Architecture, Read-Only SQL & Single-Pass PR Diff / HTML Export
chronos audit src/services/orderService.ts
chronos hydrate profile.cpuprofile --json
chronos arch chronos-core/src
chronos query "SELECT name, file, line_coverage_pct FROM nodes WHERE coverage_hydrated = 1 ORDER BY line_coverage_pct ASC LIMIT 10"
chronos diff --base main --head HEAD --coverage lcov.info --policy-config chronos.toml --markdown-out pr.md --sarif-out chronos.sarif --html-out blast.html --json-out diff.json
chronos export --html -o chronos-architecture.html

# 8. Opt-In Hybrid LSP Reference Hydration & Polyglot SCIP Call-Graph Evaluation
chronos lsp-hydrate src/billing.rs --symbol compute_tax --json
.\scripts\eval_scip.ps1 -Workspace . -Output benchmarks/eval/baseline.json
```

### Build from Source

```bash
# Prerequisites: Rust stable toolchain (2021 edition). Zero CMake or C++ compiler required.
git clone https://github.com/ptai-eng/chronos-agent.git
cd chronos-agent

# Default lean profile (`default = ["scip"]`)
cargo build --release -j 4
cargo test --workspace -j 4

# Optional live-profiler features (disabled by default to keep binaries lean)
cargo build --release --features cdp          # Chrome DevTools V8 WebSocket profiler
cargo build --release --features ebpf         # Linux eBPF kernel/uprobe profiler
```

---

## Security & Local-First Guarantees

`CHRONOS-AGENT` runs locally inside your workspace with no outbound telemetry or cloud code uploads:

- **Workspace Path Jailing & Symlink/Junction Defense:** Every read, index, edit, and refactor call canonicalizes paths via `WorkspaceSession::validate_workspace_path` and rejects paths escaping `workspace_root`. Storage lifecycle checks (`validate_chronos_dir`) refuse to follow or delete `.chronos` symlinks or Windows NTFS junctions (`FILE_ATTRIBUTE_REPARSE_POINT`).
- **Strict `--readonly` Mode & `:memory:` SQLite Snapshot:** Passing `--readonly` to `chronos-mcp` (or mounting `/workspace:ro`) hides mutating tools (`chronos_edit_symbol`, `chronos_refactor_symbol`, `chronos_apply_plan`) from `tools/list`, suppresses all disk writes, and serves `chronos_query_graph` from an on-demand bounded `:memory:` SQLite snapshot when no `.chronos/graph.db` exists.
- **7-Layer Read-Only SQLite Sandbox:** Queries in `chronos_query_graph`, `chronos query`, and Rhai `sql()` pass a lexical single-statement gate, read-only connection & defensive `DbConfig` flags, a default-DENY SQLite authorizer, `stmt.readonly()` verification, hard `SQLITE_LIMIT_*` caps, a `5,000,000`-op / wall-clock `progress_handler` interrupt, and bounded async row/byte collection.
- **Bounded SCIP Ingest & Isolated Rhai Sandbox:** `chronos index --scip` enforces regular-file checks, `<= 256 MiB` bounded protobuf reads, nesting/symbol caps, and path-traversal/NTFS-ADS rejection; `ScriptEngine` initializes `Engine::new_raw()` with zero filesystem/network/process APIs and a `50_000`-op ceiling (`ScriptProfile::ReadOnly` in MCP).
- **Transactional Integrity & Provenance:** Disk writes use `AtomicFileWriter` (BOM/CRLF preservation + multi-file rollback), and extracted identifiers/snippets carry `_meta.provenance.untrusted_content`. Opt-in live profiling (`--features cdp`, `--features ebpf`) and sandboxed mutation tests only run when explicitly invoked. Full threat model details live in [`SECURITY.md`](./SECURITY.md).


---

## License

Distributed under the **MIT License**. See [LICENSE](./LICENSE) for details.

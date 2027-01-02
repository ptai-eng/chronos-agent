# Security Policy & Threat Model (`CHRONOS-AGENT`)

## Supported Versions

| Version | Supported | Security Audit Status |
| :--- | :---: | :--- |
| **`2.2.x`** | ✅ Yes | Active (SQLite `v4`, `chronos.toml` Governance, XXE-Safe Coverage, Hardened Mutation Sandbox & Watchdog, `kill_on_drop`, `64 KiB` Caps, Workspace Jailing, `--readonly`, 7-Layer SQL Sandbox, Bounded SCIP Ingest & Provenance) |
| **`2.1.x`** | ✅ Yes | Security fixes backported |
| **`2.0.x`** | ✅ Yes | Security fixes backported |
| `< 2.0.0` | ❌ No | Upgrade to `>= 2.2.0` recommended |

---

## Architecture & Threat Model

`CHRONOS-AGENT` operates as a local **Model Context Protocol (MCP)** server (`chronos-mcp`) and CLI (`chronos`) that indexes untrusted polyglot repositories via a **streaming parallel indexer** and repeatable **SCIP ingest** (`chronos index --scip`), persists the 5D Knowledge Graph in an embedded **SQLite WAL/FTS5** database (`.chronos/graph.db`), executes read-only SQL queries through a **7-layer SQLite sandbox**, spawns isolated test-runner subprocesses for **Super-Mutant testing**, and supports opt-in runtime telemetry sources (offline profiler artifacts, plus opt-in Chrome DevTools Protocol WebSockets behind `--features cdp` and Linux eBPF tracepoints behind `--features ebpf`).

To protect autonomous coding agents (such as **OpenAI Codex CLI**, **ChatGPT Codex Cloud**, **Cursor**, **Claude Code**, and **Google Antigravity**) against malicious repositories, `CHRONOS-AGENT` enforces a **5-Layer Defense-in-Depth Architecture**:

### 1. Canonical Workspace Path Containment, Symlink / NTFS Junction Defense & `--readonly` Isolation
- Every MCP tool that reads or writes files (`chronos_analyze_file`, `chronos_mutation_gate`, `chronos_get_snippet`, `chronos_hydrate_telemetry`, `chronos_generate_agents_md`, `chronos_apply_plan`) canonicalizes target paths and verifies containment inside `workspace_root` (`validate_path_within_workspace`).
- Any path containing parent-directory traversal (`..`), symlink escapes outside the workspace root, or unauthorized absolute paths is rejected before filesystem access occurs.
- Before creating, opening, or cleaning `.chronos/` storage artifacts (`graph.db`), CHRONOS verifies `symlink_metadata` and Windows `FILE_ATTRIBUTE_REPARSE_POINT` (`0x0400`) via `validate_chronos_dir` and `is_symlink_or_reparse_point` in [`chronos-core/src/graph/store/migration.rs`](./chronos-core/src/graph/store/migration.rs). If `.chronos` is a symlink or NTFS junction, CHRONOS refuses to follow or delete the target and falls back safely to in-memory operation.
- Under `--readonly` (or read-only `:ro` container mounts), `CHRONOS-AGENT` performs zero disk writes (disabling `FileWatcher` disk mutations, file eviction writes, and WAL writes), hides write tools (`chronos_edit_symbol`, `chronos_refactor_symbol`, `chronos_apply_plan`) from `tools/list` while allowing `dry_run: true` previews, and serves `chronos_query_graph` from an on-demand bounded `:memory:` SQLite snapshot when no `.chronos/graph.db` is present.

### 2. 7-Layer Read-Only SQLite Sandbox (`validate_readonly_sql` & `execute_sandboxed_sql_*`)
User- and agent-supplied SQL queries in `chronos_query_graph`, `chronos query`, and Rhai `sql()` pass through a 7-layer sandbox implemented in [`chronos-core/src/graph/store/sqlite_query.rs`](./chronos-core/src/graph/store/sqlite_query.rs):
1. **Pre-Flight Lexical & Single-Statement Gate:** Enforces `<= 16,384` bytes, rejects non-`SELECT`/`WITH` statements, and uses a quote- and comment-aware scanner to reject multi-statement `;` injection (returning actionable SQL migration hints if deprecated non-SQL syntax is supplied).
2. **Engine Read-Only & `DbConfig` Hardening:** Opens a dedicated read-only connection (`SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, never `SQLITE_OPEN_URI`), executes `PRAGMA query_only = ON` and `PRAGMA trusted_schema = OFF`, and locks `SQLITE_DBCONFIG_DEFENSIVE = true`, `SQLITE_DBCONFIG_ENABLE_LOAD_EXTENSION = false`, and `SQLITE_DBCONFIG_ENABLE_TRIGGER = false`.
3. **Default-DENY SQLite Authorizer:** Permits only `Select`, `Recursive`, `Read` on the fixed SQLite `v4` graph schema (`nodes`, `edges`, `file_imports`, `file_coverage`, `file_hashes`, `co_changes`, `schema_meta`, `fts_nodes*`, `sqlite_schema`, `json_each`), and a strict positive allowlist of pure scalar/FTS5/JSON functions. Blocks `ATTACH`, `DETACH`, `PRAGMA`, `VACUUM INTO`, DDL/DML, `load_extension`, `zeroblob`, `randomblob`, `printf`, and file I/O functions.
4. **Prepared Statement Verification:** Confirms `stmt.readonly()` and `!stmt.is_explain()` after SQLite compilation.
5. **Hard `SQLITE_LIMIT_*` Caps:** Bounds `SQL_LENGTH` (`16 KiB`), `LENGTH` (`256 KiB`, preventing exponential `s || s` CTE memory exhaustion), `EXPR_DEPTH` (`64`), `COMPOUND_SELECT` (`10`), `COLUMN` (`64`), `VARIABLE_NUMBER` (`32`), `ATTACHED` (`0`), and `LIKE_PATTERN_LENGTH` (`128`).
6. **VM Execution Budget (`progress_handler`):** Interrupts runaway recursive CTEs or Cartesian joins via `SQLITE_INTERRUPT` after `5,000,000` VM ops or wall-clock deadlines (`2s` MCP / `5s` CLI).
7. **Async Offload & Output Caps:** Runs queries on `tokio::task::spawn_blocking` after releasing workspace locks, halting at `max_rows + 1` (`200` default / `2,000` max MCP; `5,000` max CLI) or `512 KiB` serialized JSON.

### 3. Streaming Indexer & Bounded SCIP Ingest Guardrails (`chronos index --scip`)
- The streaming parallel indexer (`ignore` + `rayon`) disables symlink traversal (`follow_links(false)`), skips `.git`/`.chronos`, caps individual file reads (`2 MiB` default), and records skipped files in `residual_unknowns`.
- Repeatable SCIP ingest (`chronos index --scip <file>`) rejects non-regular files (FIFOs/devices), enforces bounded protobuf reads (`<= 256 MiB`), nesting depth (`<= 32`), document/occurrence caps, and symbol length limits (`<= 4,096` bytes).
- Every SCIP `relative_path` is validated to reject `..` traversal, NUL/control bytes, drive prefixes (`C:`), UNC/verbatim prefixes (`\\?\`, `\\.\`), NTFS Alternate Data Streams, and symlinks escaping `workspace_root`; rejected paths are counted in `residual_unknowns`.

### 4. `chronos.toml` Policy Loader & XXE-Hardened Coverage Hydration
- **`chronos.toml` Validation (`chronos-core/src/policy/`):** Enforces `schema_version = 1`, `#[serde(deny_unknown_fields)]`, linear-time `globset` globs (no arbitrary RegEx ReDoS), hard caps (`<= 64` layers, `<= 128` `forbidden_imports`, `<= 64` threshold overrides, `<= 256 KiB` file size), regular-file check, intermediate-component + final symlink/NTFS-reparse rejection, and canonical workspace containment. Invalid or missing explicit `--config` / `--policy-config` fails closed (exit `2`).
- **Coverage Hydration & Freshness (`chronos-core/src/coverage/`):** Caps coverage input reads at `<= 64 MiB`. The streaming Cobertura XML parser **hard-rejects `<!DOCTYPE` and `<!ENTITY` declarations** (zero XXE or entity-expansion attacks, zero external XML/C crates). Ambiguous CI suffix matches and stale records (`file_coverage.content_hash != live xxHash64`) are never silently treated as `0%` or `Uncovered`; they return `None` with explicit `residual_unknowns`.

### 5. Ephemeral Sandbox, Windows Junction Policy & Watchdog Isolation for Mutation Testing
- The **Super-Mutant Engine** ([`chronos-core/src/mutation/`](./chronos-core/src/mutation/)) never mutates working-tree source files in place.
- `MutantSandbox` skips `.git`, `.chronos`, `target`, and build caches, tracks nested `node_modules`/`.venv`/`venv` links for cleanup on `Drop`, and applies a deterministic linking policy: Unix `symlink`; Windows `symlink_dir`, then `validate_safe_junction_path` (canonical containment + rejects NUL/`\r`/`\n`/shell metacharacters) + `cmd /D /C mklink /J`, then `<= 32 MiB` copy, else explicit `MutantVerdict::RunnerError`.
- Watchdog execution enforces `kill_on_drop(true)`, adaptive timeouts (`max(4 * baseline_ms, 5s)`), **`64 KiB` stdout/stderr output caps**, baseline verification (`CHRONOS_MUTANT_ID=0`), and strict verdict isolation (`RunnerError` and `CompileError` are **never** counted as `Killed`; `MutationScores::compute` zeroes scores on error).
- `chronos_mutation_gate` (#8) enforces workspace containment on `file_path`, removes `split_whitespace()` shell-like splitting, and uses graph-guided test selection. Post-edit verification (`chronos verify --changed`, [`chronos-core/src/verify/runner.rs`](./chronos-core/src/verify/runner.rs)) invokes test binaries directly with a zero-shell runner, and `chronos apply-plan` enforces 5-stage rollback + `expected_hash` checks in [`chronos-core/src/ast/plan/`](./chronos-core/src/ast/plan/).

### 6. Indirect Prompt-Injection Provenance Tagging (`_meta.provenance.untrusted_content`)
- Identifier names, route literals, docstrings, SCIP labels, and code snippets extracted from external repositories are untrusted inputs that could contain adversarial prompt-injection payloads or BiDi control characters targeting LLM agents.
- Every MCP tool response attaches explicit provenance metadata:
  ```json
  "_meta": {
    "provenance": {
      "untrusted_content": true,
      "source": "chronos-5d-graph"
    }
  }
  ```
- Blast-radius, query, and architecture reports explicitly separate observed graph edges from unresolved dynamic calls (`coverage.completeness` and `residual_unknowns`), preventing silent false-negative safety claims.

---

## Why Static Heuristic Scanners Flag System-Level Harnesses

Static keyword scanners (such as NVIDIA SkillSpector) may flag files in `chronos-core/src/telemetry/` or `chronos-core/src/mutation/` because `CHRONOS-AGENT` intentionally implements:
1. **Opt-In eBPF Kernel/Uprobe Tracepoints (`ebpf_adapter.rs`, behind `--features ebpf`):** Low-overhead Linux function latency profiling (disabled in default builds).
2. **Opt-In Chrome DevTools Protocol WebSockets (`cdp_client.rs`, behind `--features cdp`):** Local V8 inspector sampling (`ws://127.0.0.1:9229`, disabled in default builds).
3. **Subprocess Test Execution (`runner.rs` / `watchdog.rs`):** Sandboxed unit-test execution for mutation kill-score verification.

`CHRONOS-AGENT` makes **zero outbound network requests** to external servers and transmits **zero telemetry** outside your local machine.

---

## Reporting a Vulnerability

If you discover a security vulnerability in `CHRONOS-AGENT`, please report it responsibly:
- **Primary Contact:** Hoang Kim Phat Tai (`phattai09052006@gmail.com` | `24207039@student.hcmus.edu.vn`)
- **GitHub Security Advisories:** Use the [Report a vulnerability](https://github.com/ptai-eng/chronos-agent/security/advisories/new) button on GitHub.

We acknowledge all vulnerability reports within **48 hours** and ship verified security patches with regression tests in the next point release.

# Contributing to CHRONOS-AGENT

Thanks for helping improve CHRONOS-AGENT.

## Prerequisites

- **Rust toolchain** (1.85+ via `rustup`) — persistent storage uses bundled **SQLite WAL/FTS5** (`rusqlite`) with zero CMake or C++ toolchain required
- **Node.js 24+** (only if modifying `action/`, `npm/chronos-mcp/`, or `chronos-vscode/`)
- **Python 3.12+ via `uv`** (optional, for version-parity checks and reproducible benchmark scripts)

## Local Setup & Testing

```bash
# Run the full workspace test suite (recommended -j 4 concurrency on 8-core machines)
cargo test --workspace -j 4

# Run SQLite v4 GraphStore, 7-layer read-only SQL sandbox, migration, policy & coverage E2E gates
cargo test -p chronos-core --test store_equivalence_test --test sqlite_sandbox_test --test store_migration_test --test policy_coverage_test
cargo test -p chronos-cli --test v22_policy_mutate_e2e -- --test-threads=1

# Verify all 3 Cargo feature configurations (default, --no-default-features, --all-features)
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --all-targets --no-default-features -- -D warnings
cargo clippy --workspace --all-targets --all-features -- -D warnings

# Build CLI & MCP binaries
cargo build -p chronos-cli -p chronos-mcp -j 4

# Index a workspace into .chronos/graph.db (optionally overlaying repeatable SCIP indexes)
cargo run --bin chronos -- index --workspace . --scip path/to/index.scip

# Smoke-check architecture policy, coverage hydration & dry-run changed-hunk mutation
cargo run --bin chronos -- check --ci --json
cargo run --bin chronos -- mutate --changed --base HEAD~1 --head HEAD --dry-run --json

# Verify cross-manifest & bundled action version parity
uv run --python 3.12 python scripts/check_version_sync.py
```

## Core Engineering Invariants

1. **Never mutate files from cached graph byte offsets.** All edits and refactors must read current disk bytes and re-parse with Tree-sitter immediately (`WorkspaceSession::parse_fresh_file`).
2. **Preserve BOM and line endings.** Write through `AtomicFileWriter` so `CRLF`/`LF`, UTF-8 BOM, and rollback guarantees hold across every file mutation.
3. **Keep `ScriptProfile::ReadOnly`, `--readonly`, and the 7-layer SQLite SQL sandbox strictly read-only.** Never register mutating functions in the MCP `chronos_explore.script` Rhai engine, never weaken the authorizer/limits in [`chronos-core/src/graph/store/sqlite_query.rs`](./chronos-core/src/graph/store/sqlite_query.rs), and ensure zero disk writes when `--readonly` is enabled.
4. **Canonical tool schemas live in one place.** Edit [`chronos-core/src/registry/mod.rs`](./chronos-core/src/registry/mod.rs) and [`chronos-core/src/registry/params.rs`](./chronos-core/src/registry/params.rs) first, preserve the 15 canonical MCP tools, and keep `test_zero_schema_drift_across_mcp_openai_responses_anthropic_and_gemini` green.
5. **Keep Rust modules cohesive and concise.** Target `< 800` LOC (hard cap `< 900` LOC) for all touched or newly created `.rs` files.

## Good Areas to Contribute

- **Polyglot SCIP & Streaming AST Precision:** Extending SCIP dialect normalization and AST call/import extraction across TypeScript/JS, Python, Go, Java, and C/C++.
- **Language-Specific Refactoring Guards:** Extending trait/interface implementation detection to Go, Java, and TypeScript in `chronos-core/src/ast/edit/interface_guards.rs`.
- **Reproducible Scale & Eval Benchmarks:** Expanding polyglot corpora and telemetry benchmarks under `benchmarks/v2/` and `chronos-eval/`.

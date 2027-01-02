//! # CHRONOS CLI Argument Definitions
//!
//! Clap `Cli` parser and `Commands` enum extracted from `main.rs` per ADR-005.

use crate::commands;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "chronos",
    version = env!("CARGO_PKG_VERSION"),
    about = "CHRONOS-AGENT CLI — 5D Code Graph for AI coding agents",
    long_about = r#"CHRONOS gives AI coding agents runtime sensation:

  chronos diff --base main — PR blast-radius & policy (JSON, MD, SARIF CHRONOS001-009, HTML)
  chronos check --ci       — chronos.toml layer, forbidden-import & threshold gate
  chronos coverage <file>  — Hydrate fresh lcov/llvm-cov/cobertura/istanbul to SQLite v4
  chronos apply-plan <f>   — Atomic multi-file patch plan + 5-gate quality delta
  chronos verify --changed — Risk-tiered test gate with coverage provenance
  chronos mutate --changed — Diff-scoped CST OnceLock Super-Mutant gate
  chronos audit / export   — Mutation + blast-radius audit / offline HTML (< 2 MB)
  chronos glance / graph   — 30s impact summary / 5D graph queries & hotspots
  chronos mcp              — Print MCP server startup command (15 canonical / 12 --readonly)

Designed for: Antigravity · Cursor · Codex · OpenCode · Claude · Cline · Windsurf · Continue · Zed"#
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Commands,

    /// Workspace root directory
    #[arg(short, long, global = true, default_value = ".")]
    pub(crate) workspace: PathBuf,

    /// Enable verbose output
    #[arg(short, long, global = true)]
    pub(crate) verbose: bool,
}

#[derive(Subcommand)]
pub(crate) enum Commands {
    /// Run full mutation gate + blast-radius analysis on a file
    Audit {
        /// TypeScript/Python/Rust file to audit
        file: PathBuf,
        /// Use strict 90% mutation gate (default: 80%)
        #[arg(long)]
        strict: bool,
        /// Test runner command
        #[arg(long, default_value = "npx jest --passWithNoTests")]
        test_cmd: String,
    },
    /// PR-ready single-pass git diff blast-radius (Markdown, JSON, SARIF 2.1.0, HTML)
    Diff(Box<DiffArgs>),
    /// Quick 30-second Markdown impact summary for a function
    Glance {
        /// File to analyze
        file: PathBuf,
        /// Function/symbol name to focus on
        #[arg(short, long)]
        symbol: Option<String>,
    },
    /// Query the 5D Code Graph for hotspots, callers, complexity
    Graph {
        /// File(s) to analyze and insert into graph
        files: Vec<PathBuf>,
        /// Query type: hotspots | callers | complexity | tests
        #[arg(short, long, default_value = "hotspots")]
        query: String,
        /// Target symbol name for callers/tests queries
        #[arg(short, long)]
        symbol: Option<String>,
    },
    /// Show MCP server startup commands for all supported AI clients
    Mcp {
        /// Show config for a specific client
        #[arg(short, long, default_value = "all")]
        client: String,
    },
    /// Check contract broker status — drain any pending breaking-change alerts
    Status {
        /// Directory to watch for contract changes
        #[arg(short, long)]
        watch: Option<PathBuf>,
    },
    /// Run the streaming parallel 5D workspace indexer (and optional repeatable SCIP overlay)
    Index {
        /// Repeatable SCIP index file(s) to overlay onto the graph (requires `--features scip`)
        #[arg(long = "scip")]
        scip: Vec<PathBuf>,
        /// Optional monorepo subpath prefix applied to SCIP relative paths (e.g., `packages/api`)
        #[arg(long)]
        project_root_prefix: Option<String>,
        /// Force full re-parse of all files, bypassing mtime/size and xxHash64 cache
        #[arg(long)]
        force: bool,
        /// Maximum supported source files to index (default: 100000)
        #[arg(long, default_value_t = chronos_core::indexer::DEFAULT_MAX_FILES)]
        max_files: usize,
        /// Maximum file size in bytes before skipping (default: 2097152 = 2 MiB)
        #[arg(long, default_value_t = chronos_core::indexer::DEFAULT_MAX_FILE_BYTES)]
        max_file_bytes: u64,
        /// Worker thread count for parallel AST parsing (defaults to Rayon / RAYON_NUM_THREADS)
        #[arg(long)]
        threads: Option<usize>,
        /// Skip Git temporal co-change mining
        #[arg(long)]
        no_git: bool,
        /// Output structured JSON report
        #[arg(long)]
        json: bool,
    },
    /// Execute a sandboxed Read-Only SQLite SQL query against the embedded 5D Code Graph
    Query {
        /// Read-Only SQLite SQL query string (SELECT or WITH RECURSIVE ... SELECT)
        sql: String,
        /// Optional files or directories to index before querying
        #[arg(short, long)]
        files: Vec<PathBuf>,
        /// Max rows to return (default: 200, ceiling: 5000)
        #[arg(long, default_value_t = 200)]
        max_rows: usize,
    },
    /// BM25 + Regex + Complexity search across the 5D Code Graph
    Search {
        /// Natural-language or keyword query (splits camelCase & snake_case)
        #[arg(short, long)]
        query: Option<String>,
        /// Regex pattern for symbol name
        #[arg(short, long)]
        pattern: Option<String>,
        /// Minimum nested loop depth (transitive_loop_depth)
        #[arg(long)]
        min_loop_depth: Option<u32>,
        /// Optional files or directories to index
        #[arg(short, long)]
        files: Vec<PathBuf>,
        /// Max results (default: 25)
        #[arg(short, long, default_value_t = 25)]
        limit: usize,
    },
    /// Retrieve verbatim source code snippet + callers, callees, tests, and AST complexity
    Snippet {
        /// Symbol name (function/method/class)
        symbol: String,
        /// Optional file path filter
        #[arg(short, long)]
        file: Option<PathBuf>,
    },
    /// Generate workspace architecture report with community clusters and O(N^2) hotspots
    Arch {
        /// Optional directory prefix to scope architecture analysis
        path: Option<PathBuf>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Export a zero-CDN, strict-CSP, single-file interactive HTML architecture report (< 2 MB)
    Export {
        /// Export self-contained offline HTML5 + SVG architecture map
        #[arg(long)]
        html: bool,
        /// Optional output file path (prints to stdout if omitted)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Optional subdirectory inside workspace to scope export
        #[arg(long)]
        path: Option<PathBuf>,
        /// Maximum source files to index (default: 2000)
        #[arg(long, default_value_t = 2000)]
        max_files: usize,
    },
    /// Hydrate the 5D Code Graph from an offline profiler artifact
    Hydrate {
        /// Path to the offline profile file
        profile: PathBuf,
        /// Optional files or directories to index before hydrating
        #[arg(short, long)]
        files: Vec<PathBuf>,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Synthesize a live AGENTS.md / CLAUDE.md / GEMINI.md / .mdc specification from the 5D Graph
    AgentsMd {
        /// Target AI CLI/IDE ecosystem
        #[arg(short, long, default_value = "codex")]
        target: String,
        /// Optional directory or files to index (defaults to workspace root)
        #[arg(short, long)]
        files: Vec<PathBuf>,
        /// Optional project title override
        #[arg(long)]
        name: Option<String>,
        /// Write directly to disk
        #[arg(long)]
        write: bool,
        /// Optional output file path override when --write is enabled
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// Auto-scaffold native 5D rules, skills, slash commands, and MCP configs for AI coding tools
    Init {
        /// Target client ecosystem
        #[arg(short, long, default_value = "all")]
        client: String,
        /// Optional files or directories to index before synthesizing
        #[arg(short, long)]
        files: Vec<PathBuf>,
        /// Optional project title override
        #[arg(long)]
        name: Option<String>,
        /// Custom MCP server binary command (default: "chronos-mcp")
        #[arg(long, default_value = "chronos-mcp")]
        binary: String,
        /// Also scaffold zero-latency (<20ms) lifecycle hook configs
        #[arg(long)]
        with_hooks: bool,
    },
    /// Export all 15 CHRONOS tool schemas for OpenAI, Anthropic Claude, Google Gemini, or Codex TOML
    Schema {
        /// Output format: openai | responses | anthropic | gemini | codex-toml | mcp
        #[arg(short, long, default_value = "openai")]
        format: String,
    },
    /// 1-Call Subagent Context Engine: BM25 search + Class/* outlines + blast-radius + 4-angle audit
    Explore {
        /// Natural-language question, symbol name, 'Class/*' wildcard, or regex pattern
        query: String,
        /// Optional additional batch queries
        #[arg(long)]
        queries: Vec<String>,
        /// Optional file path filter
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Maximum number of symbol bundles to return (default: 3, max: 20)
        #[arg(short, long, default_value_t = 3)]
        max_symbols: usize,
        /// Omit full source bodies and return signature outlines only (saves tokens)
        #[arg(long)]
        no_body: bool,
        /// Class/module outline expansion depth (default: 1)
        #[arg(long, default_value_t = 1)]
        depth: usize,
        /// Attach inline RiskZone + caller counts per explored symbol
        #[arg(long)]
        blast_radius: bool,
        /// Output as JSON
        #[arg(long)]
        json: bool,
    },
    /// Surgical AST-bounded symbol edit with fresh disk parse + 2-stage syntax & blast-radius gate
    Edit {
        /// Symbol name or 'Class/method' path to edit
        symbol: String,
        /// Target file inside workspace
        #[arg(short, long)]
        file: PathBuf,
        /// Edit operation: replace_body | insert_before | insert_after
        #[arg(long, default_value = "replace_body")]
        op: String,
        /// Inline replacement/inserted source code
        #[arg(long)]
        code: Option<String>,
        /// Path to a file containing replacement/inserted source code
        #[arg(long)]
        code_file: Option<PathBuf>,
        /// Preview diff and contract checks without writing disk
        #[arg(long)]
        dry_run: bool,
        /// Force edit even when signature changes on a symbol with active callers
        #[arg(long)]
        force: bool,
        /// Output structured JSON result
        #[arg(long)]
        json: bool,
    },
    /// Graph-edge-verified multi-file symbol rename with ambiguous/candidate guard and rollback
    Rename {
        /// Existing symbol name or 'Class/method' path
        symbol: String,
        /// New identifier name
        new_name: String,
        /// Optional defining source file hint
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Preview multi-file usages & diff without writing disk
        #[arg(long)]
        dry_run: bool,
        /// Opt-in hybrid compiler LSP disambiguation for ambiguous member accesses
        #[arg(long)]
        lsp: bool,
        /// Force applying verified edits even when homonyms/unresolved/candidate sites exist
        #[arg(long)]
        force: bool,
        /// Output structured JSON result
        #[arg(long)]
        json: bool,
    },
    /// Hardened AST safe-delete verifying CALLS, TESTS, ApiRoute, entrypoint, and visibility
    Delete {
        /// Target symbol name or 'Class/method' path to remove
        symbol: String,
        /// Optional defining source file hint
        #[arg(short, long)]
        file: Option<PathBuf>,
        /// Preview deletion diff & blockers without modifying disk
        #[arg(long)]
        dry_run: bool,
        /// Force deletion despite active dependents or visibility/entrypoint guards
        #[arg(long)]
        force: bool,
        /// Output structured JSON result
        #[arg(long)]
        json: bool,
    },
    /// Evaluate a bounded Rhai 5D graph query or chained refactor script
    Eval {
        /// Rhai script source string
        script: String,
        /// Restrict script execution to ReadOnly 5D graph profile
        #[arg(long)]
        readonly: bool,
        /// Output full structured JSON outcome
        #[arg(long)]
        json: bool,
    },
    /// Launch an interactive Rhai 5D Code Intelligence REPL
    Repl {
        /// Run interactive REPL in ReadOnly query mode
        #[arg(long)]
        readonly: bool,
    },
    /// Evaluate chronos.toml architecture policies across the workspace or changed files
    Check(Box<commands::check::CheckArgs>),
    /// Hydrate freshness-checked coverage (lcov, llvm-cov, cobertura, istanbul) into SQLite v4
    Coverage(Box<commands::coverage::CoverageArgs>),
    /// Run targeted epistemic verification on changed symbols via graph-traced tests
    Verify(Box<commands::verify::VerifyArgs>),
    /// Run diff-scoped CST-aware OnceLock Super-Mutant testing on changed hunks
    Mutate(Box<commands::mutate::MutateArgs>),
    /// Preview or apply a transactional multi-file patch plan atomically
    ApplyPlan(Box<commands::apply_plan::ApplyPlanArgs>),
    /// Zero-latency (<20ms), fail-open lifecycle hook handler
    Hook {
        /// Hook event name: session-start | post-edit
        event: String,
        /// Target client hook schema: antigravity | claude | codex
        #[arg(short, long, default_value = "antigravity")]
        client: String,
    },
    /// Hydrate cross-module references & diagnostics using opt-in compiler LSP
    LspHydrate {
        /// Target file inside workspace
        file: PathBuf,
        /// Target symbol name or 'Class/method' path to inspect references for
        #[arg(short, long)]
        symbol: Option<String>,
        /// Optional language override (rust | typescript | python | go | cpp | java)
        #[arg(short, long)]
        lang: Option<String>,
        /// Timeout in seconds for LSP startup + cold indexing (default: 60)
        #[arg(long, default_value_t = 60)]
        timeout: u64,
        /// Output structured JSON report
        #[arg(long)]
        json: bool,
    },
}

/// Boxed CLI arguments for `chronos diff` (keeps `Commands` enum compact per clippy).
#[derive(Debug, Clone, clap::Args)]
pub(crate) struct DiffArgs {
    /// Analyze staged changes instead of unstaged
    #[arg(long)]
    pub(crate) staged: bool,
    /// Analyze a specific commit SHA
    #[arg(long)]
    pub(crate) commit: Option<String>,
    /// Analyze a git range ("base...head" merge-base or "base..head")
    #[arg(long)]
    pub(crate) range: Option<String>,
    /// Base git ref for PR diff (uses merge-base base...head with shallow fallback)
    #[arg(long)]
    pub(crate) base: Option<String>,
    /// Head git ref for PR diff (defaults to HEAD when --base is provided)
    #[arg(long)]
    pub(crate) head: Option<String>,
    /// Primary output format: text | json | markdown | sarif | html
    #[arg(long, default_value = "markdown")]
    pub(crate) format: String,
    /// Backward-compatible alias for --format json
    #[arg(long)]
    pub(crate) json: bool,
    /// Write primary output to a file path instead of stdout
    #[arg(short, long)]
    pub(crate) output: Option<PathBuf>,
    /// Sidecar JSON export path (single pass)
    #[arg(long)]
    pub(crate) json_out: Option<PathBuf>,
    /// Sidecar Markdown export path (single pass)
    #[arg(long)]
    pub(crate) markdown_out: Option<PathBuf>,
    /// Sidecar SARIF 2.1.0 export path (single pass)
    #[arg(long)]
    pub(crate) sarif_out: Option<PathBuf>,
    /// Sidecar single-file HTML report export path (single pass)
    #[arg(long)]
    pub(crate) html_out: Option<PathBuf>,
    /// Enforce CI exit code 1 when overall risk meets/exceeds --fail-on
    #[arg(long)]
    pub(crate) ci: bool,
    /// Risk threshold for --ci gate: none | medium | high | critical
    #[arg(long, default_value = "high")]
    pub(crate) fail_on: String,
    /// Minimum CO_CHANGES_WITH confidence percentage to report missing partners
    #[arg(long, default_value_t = 60)]
    pub(crate) min_cochange: usize,
    /// Maximum number of source files to index across workspace
    #[arg(long, default_value_t = 2000)]
    pub(crate) max_files: usize,
    /// Optional coverage report (lcov, llvm-cov, cobertura, istanbul) for CHRONOS005
    #[arg(long)]
    pub(crate) coverage: Option<PathBuf>,
    /// Optional CI path prefix stripped when matching --coverage entries
    #[arg(long)]
    pub(crate) strip_prefix: Option<String>,
    /// Optional explicit chronos.toml policy file path inside workspace
    #[arg(long)]
    pub(crate) policy_config: Option<PathBuf>,
}

//! # CHRONOS CLI — Developer & Reviewer Command-Line Interface
//!
//! Slim command parser and dispatcher (< 900 LOC per ADR-005).

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use tracing::Level;
use tracing_subscriber::FmtSubscriber;

mod commands;

#[derive(Parser)]
#[command(
    name = "chronos",
    version = env!("CARGO_PKG_VERSION"),
    about = "CHRONOS-AGENT CLI — 5D Code Graph for AI coding agents",
    long_about = r#"CHRONOS gives AI coding agents runtime sensation:

  chronos diff --base main — PR blast-radius (Markdown, JSON, SARIF 2.1.0, HTML)
  chronos apply-plan <f>   — Atomic multi-file patch plan + 4-gate quality delta
  chronos verify --changed — Risk-tiered test gate with coverage provenance
  chronos audit / export   — Mutation + blast-radius audit / offline HTML (< 2 MB)
  chronos glance / graph   — 30s impact summary / 5D graph queries & hotspots
  chronos mcp              — Print MCP server startup command (15 tools)

Designed for: Antigravity · Cursor · Codex · OpenCode · Claude · Cline · Windsurf · Continue · Zed"#
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// Workspace root directory
    #[arg(short, long, global = true, default_value = ".")]
    workspace: PathBuf,

    /// Enable verbose output
    #[arg(short, long, global = true)]
    verbose: bool,
}

#[derive(Subcommand)]
enum Commands {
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
    Diff {
        /// Analyze staged changes instead of unstaged
        #[arg(long)]
        staged: bool,
        /// Analyze a specific commit SHA
        #[arg(long)]
        commit: Option<String>,
        /// Analyze a git range ("base...head" merge-base or "base..head")
        #[arg(long)]
        range: Option<String>,
        /// Base git ref for PR diff (uses merge-base base...head with shallow fallback)
        #[arg(long)]
        base: Option<String>,
        /// Head git ref for PR diff (defaults to HEAD when --base is provided)
        #[arg(long)]
        head: Option<String>,
        /// Primary output format: text | json | markdown | sarif | html
        #[arg(long, default_value = "markdown")]
        format: String,
        /// Backward-compatible alias for --format json
        #[arg(long)]
        json: bool,
        /// Write primary output to a file path instead of stdout
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Sidecar JSON export path (single pass)
        #[arg(long)]
        json_out: Option<PathBuf>,
        /// Sidecar Markdown export path (single pass)
        #[arg(long)]
        markdown_out: Option<PathBuf>,
        /// Sidecar SARIF 2.1.0 export path (single pass)
        #[arg(long)]
        sarif_out: Option<PathBuf>,
        /// Sidecar single-file HTML report export path (single pass)
        #[arg(long)]
        html_out: Option<PathBuf>,
        /// Enforce CI exit code 1 when overall risk meets/exceeds --fail-on
        #[arg(long)]
        ci: bool,
        /// Risk threshold for --ci gate: none | medium | high | critical
        #[arg(long, default_value = "high")]
        fail_on: String,
        /// Minimum CO_CHANGES_WITH confidence percentage to report missing partners
        #[arg(long, default_value_t = 60)]
        min_cochange: usize,
        /// Maximum number of source files to index across workspace
        #[arg(long, default_value_t = 2000)]
        max_files: usize,
    },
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
    /// Run targeted epistemic verification on changed symbols via graph-traced tests
    Verify(Box<commands::verify::VerifyArgs>),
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

#[inline(never)]
fn run_async<F: std::future::Future<Output = Result<()>>>(fut: F) -> Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(Box::pin(fut))
}

#[inline(never)]
fn run_async_i32<F: std::future::Future<Output = Result<i32>>>(fut: F) -> Result<i32> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(Box::pin(fut))
}

fn main() -> Result<()> {
    std::thread::Builder::new()
        .name("chronos-main".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(real_main)?
        .join()
        .map_err(|_| anyhow::anyhow!("chronos main thread panicked"))?
}

fn real_main() -> Result<()> {
    let cli = Cli::parse();

    let log_level = if cli.verbose { Level::DEBUG } else { Level::WARN };
    let subscriber = FmtSubscriber::builder().with_max_level(log_level).finish();
    tracing::subscriber::set_global_default(subscriber)?;

    let workspace = chronos_core::session::normalize_workspace_root(&cli.workspace);
    dispatch_command(cli.command, workspace)
}

#[inline(never)]
fn dispatch_command(command: Commands, workspace: PathBuf) -> Result<()> {
    match command {
        Commands::Audit { file, strict, test_cmd } => {
            run_async(commands::audit::run(workspace, file, strict, test_cmd))
        }
        Commands::Diff {
            staged,
            commit,
            range,
            base,
            head,
            format,
            json,
            output,
            json_out,
            markdown_out,
            sarif_out,
            html_out,
            ci,
            fail_on,
            min_cochange,
            max_files,
        } => {
            use chronos_core::blast_radius::diff_report::FailThreshold;
            use commands::diff_audit::{execute_diff, DiffFormat, DiffOptions};

            let parsed_format = if json {
                DiffFormat::Json
            } else {
                match DiffFormat::parse(&format) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("❌ {e}");
                        std::process::exit(2);
                    }
                }
            };
            let parsed_fail_on = match FailThreshold::parse(&fail_on) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("❌ {e}");
                    std::process::exit(2);
                }
            };
            let opts = DiffOptions {
                workspace,
                staged,
                commit,
                range,
                base,
                head,
                format: parsed_format,
                output,
                json_out,
                markdown_out,
                sarif_out,
                html_out,
                ci,
                fail_on: parsed_fail_on,
                min_cochange: min_cochange.min(100),
                max_files,
            };
            match execute_diff(&opts) {
                Ok(0) => Ok(()),
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    eprintln!("❌ {e}");
                    std::process::exit(2);
                }
            }
        }
        Commands::Glance { file, symbol } => run_async(commands::glance::run(workspace, file, symbol)),
        Commands::Graph { files, query, symbol } => {
            run_async(commands::graph::run(workspace, files, query, symbol))
        }
        Commands::Verify(args) => {
            match run_async_i32(Box::pin(commands::verify::run(workspace, *args))) {
                Ok(0) => Ok(()),
                Ok(code) => std::process::exit(code),
                Err(e) => {
                    eprintln!("❌ {e}");
                    std::process::exit(2);
                }
            }
        }
        Commands::ApplyPlan(args) => match commands::apply_plan::run(workspace, *args) {
            Ok(0) => Ok(()),
            Ok(c) => std::process::exit(c),
            Err(e) => { eprintln!("❌ {e}"); std::process::exit(1); }
        },
        Commands::Mcp { client } => commands::mcp_info::run(client),
        Commands::Status { watch } => run_async(commands::status::run(workspace, watch)),
        Commands::Index {
            scip,
            project_root_prefix,
            force,
            max_files,
            max_file_bytes,
            threads,
            no_git,
            json,
        } => commands::index::run(
            workspace,
            scip,
            project_root_prefix,
            force,
            max_files,
            max_file_bytes,
            threads,
            no_git,
            json,
        ),
        Commands::Query { sql, files, max_rows } => {
            commands::workspace_ops::run_query(workspace, sql, files, max_rows)
        }
        Commands::Search { query, pattern, min_loop_depth, files, limit } => {
            commands::workspace_ops::run_search(
                &workspace,
                query,
                pattern,
                min_loop_depth,
                files,
                limit,
            )
        }
        Commands::Snippet { symbol, file } => {
            commands::workspace_ops::run_snippet(&workspace, symbol, file)
        }
        Commands::Arch { path, json } => commands::workspace_ops::run_arch(&workspace, path, json),
        Commands::Export {
            html,
            output,
            path,
            max_files,
        } => commands::export::run(&workspace, html, output, path, max_files),
        Commands::Hydrate { profile, files, json } => {
            commands::workspace_ops::run_hydrate(workspace, profile, files, json)
        }
        Commands::AgentsMd { target, files, name, write, output } => {
            commands::workspace_ops::run_agents_md(&workspace, target, files, name, write, output)
        }
        Commands::Init { client, files, name, binary, with_hooks } => {
            commands::workspace_ops::run_init(&workspace, client, files, name, binary, with_hooks)
        }
        Commands::Schema { format } => {
            let out = commands::mcp_info::export_schema(&format)?;
            println!("{out}");
            Ok(())
        }
        Commands::Explore {
            query,
            queries,
            file,
            max_symbols,
            no_body,
            depth,
            blast_radius,
            json,
        } => commands::workspace_ops::run_explore(
            &workspace,
            query,
            queries,
            file,
            max_symbols,
            no_body,
            depth,
            blast_radius,
            json,
        ),
        Commands::Edit { symbol, file, op, code, code_file, dry_run, force, json } => {
            run_async(commands::workspace_ops::run_edit(
                workspace, symbol, file, op, code, code_file, dry_run, force, json,
            ))
        }
        Commands::Rename { symbol, new_name, file, dry_run, lsp, force, json } => {
            run_async(commands::workspace_ops::run_rename(
                workspace, symbol, new_name, file, dry_run, lsp, force, json,
            ))
        }
        Commands::Delete { symbol, file, dry_run, force, json } => {
            run_async(commands::workspace_ops::run_delete(workspace, symbol, file, dry_run, force, json))
        }
        Commands::Eval { script, readonly, json } => {
            commands::workspace_ops::run_eval(workspace, script, readonly, json)
        }
        Commands::Repl { readonly } => commands::workspace_ops::run_repl(workspace, readonly),
        Commands::Hook { event, client } => commands::workspace_ops::run_hook(event, client),
        Commands::LspHydrate { file, symbol, lang, timeout, json } => {
            run_async(commands::lsp_hydrate::run(workspace, file, symbol, lang, timeout, json))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_cli_parses_v18_and_v110_subcommands() {
        let edit = Cli::try_parse_from([
            "chronos",
            "edit",
            "compute",
            "--file",
            "src/lib.rs",
            "--op",
            "replace_body",
            "--code",
            "fn compute() {}",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(edit.command, Commands::Edit { dry_run: true, .. }));

        let rename = Cli::try_parse_from(["chronos", "rename", "old_fn", "new_fn", "--force", "--lsp"]).unwrap();
        assert!(matches!(rename.command, Commands::Rename { force: true, lsp: true, .. }));

        let hydrate_lsp = Cli::try_parse_from(["chronos", "lsp-hydrate", "src/lib.rs", "--symbol", "compute", "--json"]).unwrap();
        assert!(matches!(hydrate_lsp.command, Commands::LspHydrate { json: true, .. }));

        let delete = Cli::try_parse_from(["chronos", "delete", "dead_fn", "--dry-run"]).unwrap();
        assert!(matches!(delete.command, Commands::Delete { dry_run: true, .. }));

        let eval = Cli::try_parse_from(["chronos", "eval", "arch().total_nodes", "--readonly", "--json"]).unwrap();
        assert!(matches!(eval.command, Commands::Eval { readonly: true, json: true, .. }));

        let repl = Cli::try_parse_from(["chronos", "repl", "--readonly"]).unwrap();
        assert!(matches!(repl.command, Commands::Repl { readonly: true }));

        let explore = Cli::try_parse_from([
            "chronos",
            "explore",
            "Calc/*",
            "--no-body",
            "--depth",
            "2",
            "--blast-radius",
        ])
        .unwrap();
        assert!(matches!(
            explore.command,
            Commands::Explore {
                no_body: true,
                depth: 2,
                blast_radius: true,
                ..
            }
        ));

        let diff = Cli::try_parse_from([
            "chronos",
            "diff",
            "--base",
            "main",
            "--head",
            "HEAD",
            "--format",
            "markdown",
            "--json-out",
            "a.json",
            "--sarif-out",
            "a.sarif",
            "--html-out",
            "a.html",
            "--ci",
            "--fail-on",
            "critical",
            "--min-cochange",
            "70",
        ])
        .unwrap();
        assert!(matches!(
            diff.command,
            Commands::Diff {
                ci: true,
                min_cochange: 70,
                ..
            }
        ));

        let index_cmd = Cli::try_parse_from([
            "chronos",
            "index",
            "--scip",
            "rust.scip",
            "--scip",
            "ts.scip",
            "--project-root-prefix",
            "packages/api",
            "--force",
            "--max-files",
            "50000",
            "--max-file-bytes",
            "1048576",
            "--threads",
            "4",
            "--no-git",
            "--json",
        ])
        .unwrap();
        assert!(matches!(
            index_cmd.command,
            Commands::Index {
                force: true,
                max_files: 50_000,
                max_file_bytes: 1_048_576,
                threads: Some(4),
                no_git: true,
                json: true,
                ref scip,
                ref project_root_prefix,
            } if scip.len() == 2 && project_root_prefix.as_deref() == Some("packages/api")
        ));

        let query = Cli::try_parse_from([
            "chronos",
            "query",
            "SELECT name FROM nodes LIMIT 5",
            "--max-rows",
            "25",
        ])
        .unwrap();
        assert!(matches!(
            query.command,
            Commands::Query { max_rows: 25, .. }
        ));

        let export = Cli::try_parse_from([
            "chronos",
            "export",
            "--html",
            "-o",
            "arch.html",
            "--max-files",
            "1500",
        ])
        .unwrap();
        assert!(matches!(
            export.command,
            Commands::Export {
                html: true,
                max_files: 1500,
                ..
            }
        ));
    }
}

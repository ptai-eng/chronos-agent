//! # CHRONOS CLI — Developer & Reviewer Command-Line Interface
//!
//! Slim command parser and dispatcher (< 900 LOC per ADR-005).

use anyhow::Result;
use clap::Parser;
use std::path::PathBuf;
use tracing::Level;
use tracing_subscriber::FmtSubscriber;

mod cli_args;
mod commands;

use cli_args::{Cli, Commands};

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
    let subscriber = FmtSubscriber::builder()
        .with_max_level(log_level)
        .with_writer(std::io::stderr)
        .finish();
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
        Commands::Diff(args) => {
            use chronos_core::blast_radius::diff_report::FailThreshold;
            use commands::diff_audit::{execute_diff, DiffFormat, DiffOptions};
            let args = *args;

            let parsed_format = if args.json {
                DiffFormat::Json
            } else {
                match DiffFormat::parse(&args.format) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("❌ {e}");
                        std::process::exit(2);
                    }
                }
            };
            let parsed_fail_on = match FailThreshold::parse(&args.fail_on) {
                Ok(t) => t,
                Err(e) => {
                    eprintln!("❌ {e}");
                    std::process::exit(2);
                }
            };
            let opts = DiffOptions {
                workspace,
                staged: args.staged,
                commit: args.commit,
                range: args.range,
                base: args.base,
                head: args.head,
                format: parsed_format,
                output: args.output,
                json_out: args.json_out,
                markdown_out: args.markdown_out,
                sarif_out: args.sarif_out,
                html_out: args.html_out,
                ci: args.ci,
                fail_on: parsed_fail_on,
                min_cochange: args.min_cochange.min(100),
                max_files: args.max_files,
                coverage: args.coverage,
                strip_prefix: args.strip_prefix,
                policy_config: args.policy_config,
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
        Commands::Check(args) => match commands::check::run(workspace, *args) {
            Ok(0) => Ok(()),
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("❌ {e}");
                std::process::exit(2);
            }
        },
        Commands::Coverage(args) => match commands::coverage::run(workspace, *args) {
            Ok(0) => Ok(()),
            Ok(code) => std::process::exit(code),
            Err(e) => {
                eprintln!("❌ {e}");
                std::process::exit(2);
            }
        },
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
        Commands::Mutate(args) => {
            match run_async_i32(Box::pin(commands::mutate::run(workspace, *args))) {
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
            Commands::Diff(ref d) if d.ci && d.min_cochange == 70
        ));

        let check_cmd = Cli::try_parse_from([
            "chronos",
            "check",
            "--config",
            "chronos.toml",
            "--changed",
            "--base",
            "main",
            "--format",
            "sarif",
            "--ci",
        ])
        .unwrap();
        assert!(matches!(check_cmd.command, Commands::Check(_)));

        let cov_cmd = Cli::try_parse_from([
            "chronos",
            "coverage",
            "lcov.info",
            "--format",
            "lcov",
            "--strip-prefix",
            "/ci/",
            "--json",
        ])
        .unwrap();
        assert!(matches!(cov_cmd.command, Commands::Coverage(_)));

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

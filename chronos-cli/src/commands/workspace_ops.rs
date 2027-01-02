//! Workspace-level CLI command handlers extracted from `main.rs` (ADR-005 `< 900` LOC gate).

use anyhow::Result;
use chronos_core::{
    ast::{
        refactor::{RefactorAction, RefactorSymbolRequest},
        symbol_editor::{EditOperation, EditSymbolRequest},
    },
    graph::{
        agents_md::{scaffold_client_files_with_options, synthesize_target_context, AgentTarget},
        query::{ExploreOptions, GraphQueryEngine, GraphSearchRequest},
        schema::ChronosGraph,
        store::{GraphStore, QueryRequest, SqliteGraphStore},
    },
    script::ScriptProfile,
    session::WorkspaceSession,
    telemetry::profile_loader::load_profile_from_file,
};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

pub fn build_cli_graph(workspace: &Path, explicit_files: &[PathBuf]) -> Result<ChronosGraph> {
    let mut session = WorkspaceSession::open(workspace.to_path_buf(), false)?;
    session.ensure_indexed_files(explicit_files, 300)?;
    Ok(session.graph)
}

pub fn run_query(
    workspace: PathBuf,
    sql: String,
    files: Vec<PathBuf>,
    max_rows: usize,
) -> Result<()> {
    let req = QueryRequest::cli(sql, Some(max_rows));
    if files.is_empty() && workspace.join(".chronos").join("graph.db").is_file() {
        let root = chronos_core::session::normalize_workspace_root(&workspace);
        if let Ok((store, migration)) = SqliteGraphStore::open(&root, true) {
            if !migration.needs_full_reindex {
                let res = store.query_readonly(&req)?;
                println!("{}", serde_json::to_string_pretty(&res)?);
                return Ok(());
            }
        }
    }
    let mut session = WorkspaceSession::open(workspace, false)?;
    session.ensure_indexed_files(&files, chronos_core::indexer::DEFAULT_MAX_FILES)?;
    let res = session.query_readonly_sql(&req)?;
    println!("{}", serde_json::to_string_pretty(&res)?);
    Ok(())
}

pub fn run_search(
    workspace: &Path,
    query: Option<String>,
    pattern: Option<String>,
    min_loop_depth: Option<u32>,
    files: Vec<PathBuf>,
    limit: usize,
) -> Result<()> {
    let graph = build_cli_graph(workspace, &files)?;
    let qe = GraphQueryEngine::new(&graph);
    let resp = qe.search_graph(&GraphSearchRequest {
        query,
        name_pattern: pattern,
        min_loop_depth,
        limit,
        ..Default::default()
    });
    println!("{}", serde_json::to_string_pretty(&resp)?);
    Ok(())
}

pub fn run_snippet(workspace: &Path, symbol: String, file: Option<PathBuf>) -> Result<()> {
    let files = file.iter().cloned().collect::<Vec<_>>();
    let graph = build_cli_graph(workspace, &files)?;
    let qe = GraphQueryEngine::new(&graph);
    let file_filter = file.as_ref().map(|f| f.to_string_lossy().to_string());
    match qe.get_code_snippet(&symbol, file_filter.as_deref()) {
        Some(snip) => println!("{}", serde_json::to_string_pretty(&snip)?),
        None => {
            eprintln!("Symbol '{}' not found in workspace", symbol);
            std::process::exit(1);
        }
    }
    Ok(())
}

pub fn run_arch(workspace: &Path, path: Option<PathBuf>, json: bool) -> Result<()> {
    let files = path.iter().cloned().collect::<Vec<_>>();
    let graph = build_cli_graph(workspace, &files)?;
    let qe = GraphQueryEngine::new(&graph);
    let prefix = path.as_ref().map(|p| p.to_string_lossy().to_string());
    let arch = qe.get_architecture(prefix.as_deref());
    if json {
        println!("{}", serde_json::to_string_pretty(&arch)?);
    } else {
        println!(
            "CHRONOS Architecture Report ({} nodes, {} edges, {} clusters)",
            arch.total_nodes,
            arch.total_edges,
            arch.clusters.len()
        );
        println!("Languages: {:?}", arch.languages);
        println!("\nTop Community Clusters:");
        for c in arch.clusters.iter().take(10) {
            println!(
                "  - {} ({} symbols, cohesion: {:.0}%, top: {})",
                c.label,
                c.member_count,
                c.cohesion_score * 100.0,
                c.top_nodes.join(", ")
            );
        }
        if !arch.algorithmic_hotspots.is_empty() {
            println!(
                "\nAlgorithmic Hotspots (Nested Loops / Linear Scans in Loops / Recursion):"
            );
            for h in arch.algorithmic_hotspots.iter().take(10) {
                println!(
                    "  - {} ({}:{}) — transitive_loop_depth={}, linear_scan_in_loop={}, recursive={}",
                    h.name, h.file, h.line, h.transitive_loop_depth, h.linear_scan_in_loop, h.is_recursive
                );
            }
        }
    }
    Ok(())
}

pub fn run_hydrate(
    workspace: PathBuf,
    profile: PathBuf,
    files: Vec<PathBuf>,
    json: bool,
) -> Result<()> {
    let profile_abs = if profile.is_absolute() {
        profile
    } else {
        workspace.join(&profile)
    };
    if chronos_core::coverage::detect_coverage_format_file(&profile_abs)?.is_some() {
        let mut session = WorkspaceSession::open(workspace, false)?;
        if files.is_empty() {
            session.ensure_indexed(None, 50_000)?;
        } else {
            session.ensure_indexed_files(&files, 300)?;
        }
        let report = session.hydrate_coverage(&profile_abs, None, None)?;
        let (coverage, cov_unknowns, _) =
            chronos_core::blast_radius::coverage::CoverageReport::from_graph(&session.graph);
        let mut residual_unknowns = report.residual_unknowns;
        for u in cov_unknowns {
            if !residual_unknowns.contains(&u) {
                residual_unknowns.push(u);
            }
        }
        if json {
            let out = serde_json::json!({
                "_meta": { "provenance": { "untrusted_content": true, "source": "chronos-hydrate" } },
                "kind": "coverage",
                "format": report.format.as_str(),
                "files_in_report": report.files_in_report,
                "files_matched": report.files_matched,
                "files_unmatched": report.files_unmatched,
                "files_ambiguous": report.files_ambiguous,
                "nodes_updated": report.nodes_updated,
                "persisted_to_store": report.persisted_to_store,
                "coverage_completeness": report.coverage_completeness,
                "coverage": coverage,
                "residual_unknowns": residual_unknowns,
            });
            println!("{}", serde_json::to_string_pretty(&out)?);
        } else {
            println!(
                "CHRONOS HYDRATE (coverage:{}) matched={}/{} unmatched={} ambiguous={} nodes_updated={} persisted={}",
                report.format.as_str(),
                report.files_matched,
                report.files_in_report,
                report.files_unmatched,
                report.files_ambiguous,
                report.nodes_updated,
                report.persisted_to_store,
            );
            for u in residual_unknowns.iter().take(8) {
                println!("  - {u}");
            }
        }
        return Ok(());
    }

    let telemetry_session = load_profile_from_file(&profile_abs)?;
    let mut session = WorkspaceSession::open(workspace, false)?;
    session.ensure_indexed_files(&files, 300)?;
    let report = session.hydrate_telemetry(&telemetry_session);

    if json {
        let out = serde_json::json!({
            "backend": telemetry_session.backend,
            "total_duration_ms": telemetry_session.total_duration_ms,
            "total_profiled_functions": report.total_profiled,
            "hydrated_nodes": report.hydrated_count,
            "cold_nodes": report.cold_count,
            "bottlenecks_found": report.bottlenecks_found,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("{}", telemetry_session.summary());
        println!("{}", report);
    }
    Ok(())
}

pub fn run_agents_md(
    workspace: &Path,
    target: String,
    files: Vec<PathBuf>,
    name: Option<String>,
    write: bool,
    output: Option<PathBuf>,
) -> Result<()> {
    let agent_target = AgentTarget::from_str_loose(&target);
    let graph = build_cli_graph(workspace, &files)?;
    let md = synthesize_target_context(&graph, workspace, agent_target, name.as_deref());
    if write {
        let rel_or_abs =
            output.unwrap_or_else(|| PathBuf::from(agent_target.default_context_path()));
        let out_path = if rel_or_abs.is_absolute() {
            rel_or_abs
        } else {
            workspace.join(&rel_or_abs)
        };
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&out_path, &md)?;
        println!(
            "✅ Synthesized {} ({} bytes, {} graph nodes) -> {}",
            agent_target.display_name(),
            md.len(),
            graph.node_count(),
            out_path.display()
        );
    } else {
        print!("{md}");
    }
    Ok(())
}

pub fn run_init(
    workspace: &Path,
    client: String,
    files: Vec<PathBuf>,
    name: Option<String>,
    binary: String,
    with_hooks: bool,
) -> Result<()> {
    let agent_target = AgentTarget::from_str_loose(&client);
    let graph = build_cli_graph(workspace, &files)?;
    let bundle = scaffold_client_files_with_options(
        &graph,
        workspace,
        agent_target,
        &binary,
        name.as_deref(),
        with_hooks,
    );
    println!(
        "🚀 Scaffolding CHRONOS 5D Integration for {} ({} graph nodes indexed)...",
        agent_target.display_name(),
        graph.node_count()
    );
    for item in &bundle {
        let full_path = workspace.join(&item.relative_path);
        if let Some(parent) = full_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&full_path, &item.content)?;
        println!("  ✓ {:<45} ({})", item.relative_path, item.target_client);
    }
    println!(
        "\n✅ Generated {} native integration file(s) in {}",
        bundle.len(),
        workspace.display()
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn run_explore(
    workspace: &Path,
    query: String,
    queries: Vec<String>,
    file: Option<PathBuf>,
    max_symbols: usize,
    no_body: bool,
    depth: usize,
    blast_radius: bool,
    json: bool,
) -> Result<()> {
    let files = file.iter().cloned().collect::<Vec<_>>();
    let graph = build_cli_graph(workspace, &files)?;
    let qe = GraphQueryEngine::new(&graph);
    let file_filter = file.as_ref().map(|f| f.to_string_lossy().to_string());
    let resp = qe.explore_graph_with_options(
        &query,
        &ExploreOptions {
            queries,
            file_filter,
            max_symbols,
            include_body: !no_body,
            depth,
            include_blast_radius: blast_radius,
        },
    );
    if json {
        println!("{}", serde_json::to_string_pretty(&resp)?);
    } else {
        println!("🧭 CHRONOS 1-Call Explore: {}", resp.summary);
        for (i, b) in resp.bundles.iter().enumerate() {
            println!(
                "\n── [{}/{}] {} ({}:{}-{}, score: {:.1}, PageRank: {:.4}) ──",
                i + 1,
                resp.bundles.len(),
                b.snippet.name,
                b.snippet.file,
                b.snippet.start_line,
                b.snippet.end_line,
                b.score,
                b.snippet.pagerank_score
            );
            if let Some(ref br) = b.blast_radius {
                println!(
                    "Blast-Radius: {} (score {:.2}, direct={}, transitive={})",
                    br.risk_zone,
                    br.impact_score,
                    br.direct_callers_count,
                    br.transitive_callers_count
                );
            }
            println!(
                "Callers: {:?} | Callees: {:?} | Tests: {:?}",
                b.snippet.callers, b.snippet.callees, b.snippet.covering_tests
            );
            println!("{}\n", b.snippet.source_code);
        }
        if !resp.verification_surfaces.is_empty() {
            println!("🎯 Verification Surfaces (End-to-End Entrypoints):");
            for s in &resp.verification_surfaces {
                println!(
                    "  • [{}] {} ({}:{}) — {}",
                    s.surface_kind, s.name, s.file, s.line, s.suggested_verification
                );
            }
        }
        if !resp.four_angle_diagnostics.is_empty() {
            println!("\n🔍 4-Angle Code Review Diagnostics:");
            for d in &resp.four_angle_diagnostics {
                println!(
                    "  • [{}] {} ({}:{}) — {} -> {}",
                    d.angle, d.symbol, d.file, d.line, d.summary, d.recommendation
                );
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_edit(
    workspace: PathBuf,
    symbol: String,
    file: PathBuf,
    op: String,
    code: Option<String>,
    code_file: Option<PathBuf>,
    dry_run: bool,
    force: bool,
    json: bool,
) -> Result<()> {
    let new_code = match (code, code_file) {
        (Some(c), _) => c,
        (None, Some(path)) => std::fs::read_to_string(&path)?,
        (None, None) => anyhow::bail!("Provide either --code <str> or --code-file <path>"),
    };
    let operation = EditOperation::parse(&op)?;
    let mut session = WorkspaceSession::open(workspace, false)?;
    session.ensure_indexed(None, 400)?;
    let outcome = session
        .edit_symbol(EditSymbolRequest {
            symbol,
            file,
            operation,
            new_code,
            dry_run,
            force,
        })
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("[{}] {}", outcome.status, outcome.summary);
        if !outcome.unified_diff.is_empty() {
            println!("\n{}", outcome.unified_diff);
        }
    }
    if outcome.is_error {
        anyhow::bail!("{}", outcome.summary);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn run_rename(
    workspace: PathBuf,
    symbol: String,
    new_name: String,
    file: Option<PathBuf>,
    dry_run: bool,
    lsp: bool,
    force: bool,
    json: bool,
) -> Result<()> {
    let mut session = WorkspaceSession::open(workspace, false)?;
    session.ensure_indexed(None, 400)?;
    let outcome = session
        .refactor_symbol(RefactorSymbolRequest {
            symbol,
            action: RefactorAction::Rename,
            new_name: Some(new_name),
            file,
            dry_run,
            force,
            use_lsp: lsp,
        })
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("[{}] {}", outcome.status, outcome.summary);
        if !outcome.candidate_sites.is_empty() {
            println!("\nCandidate sites requiring review:");
            for c in &outcome.candidate_sites {
                println!(
                    "  #{}: {}:{} [{}] {}",
                    c.index, c.file, c.line, c.kind, c.reason
                );
            }
        }
        if !outcome.unified_diff.is_empty() {
            println!("\n{}", outcome.unified_diff);
        }
    }
    if outcome.is_error {
        anyhow::bail!("{}", outcome.summary);
    }
    Ok(())
}

pub async fn run_delete(
    workspace: PathBuf,
    symbol: String,
    file: Option<PathBuf>,
    dry_run: bool,
    force: bool,
    json: bool,
) -> Result<()> {
    let mut session = WorkspaceSession::open(workspace, false)?;
    session.ensure_indexed(None, 400)?;
    let outcome = session
        .refactor_symbol(RefactorSymbolRequest {
            symbol,
            action: RefactorAction::SafeDelete,
            new_name: None,
            file,
            dry_run,
            force,
            use_lsp: false,
        })
        .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        println!("[{}] {}", outcome.status, outcome.summary);
        if !outcome.unified_diff.is_empty() {
            println!("\n{}", outcome.unified_diff);
        }
    }
    if outcome.is_error {
        anyhow::bail!("{}", outcome.summary);
    }
    Ok(())
}

pub fn run_eval(workspace: PathBuf, script: String, readonly: bool, json: bool) -> Result<()> {
    let mut session = WorkspaceSession::open(workspace, readonly)?;
    session.ensure_indexed(None, 400)?;
    let profile = if readonly {
        ScriptProfile::ReadOnly
    } else {
        ScriptProfile::FullCli
    };
    let outcome = session.eval_script(profile, &script)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
    } else {
        for l in &outcome.printed_logs {
            println!("{l}");
        }
        println!("{}", serde_json::to_string_pretty(&outcome.result)?);
    }
    Ok(())
}

pub fn run_repl(workspace: PathBuf, readonly: bool) -> Result<()> {
    let mut session = WorkspaceSession::open(workspace, readonly)?;
    let stats = session.ensure_indexed(None, 400)?;
    let profile = if readonly {
        ScriptProfile::ReadOnly
    } else {
        ScriptProfile::FullCli
    };
    println!(
        "CHRONOS 5D Rhai REPL v{} ({:?}, {} nodes, {} edges). Type .help or .exit.",
        env!("CARGO_PKG_VERSION"),
        profile,
        stats.total_nodes,
        stats.total_edges
    );
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    loop {
        print!("chronos> ");
        let _ = stdout.flush();
        let mut line = String::new();
        if stdin.lock().read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == ".exit" || trimmed == "quit" || trimmed == "exit" {
            break;
        }
        if trimmed == ".help" {
            println!("ReadOnly fns: explore(q[,n]), search(q), search_kind(k,ld), blast_radius(s), hotspots(n), arch([pref]), snippet(s), sql(q[,n])");
            if profile == ScriptProfile::FullCli {
                println!("Mutation fns: edit_symbol(sym, op, code, file[, dry, force]), refactor_symbol(sym, act, new, file[, dry, force])");
            }
            continue;
        }
        match session.eval_script(profile, trimmed) {
            Ok(out) => {
                for l in &out.printed_logs {
                    println!("{l}");
                }
                println!("{}", serde_json::to_string_pretty(&out.result)?);
            }
            Err(e) => eprintln!("Error: {e}"),
        }
    }
    Ok(())
}

pub fn run_hook(event: String, client: String) -> Result<()> {
    let ev = event.trim().to_ascii_lowercase();
    let cl = client.trim().to_ascii_lowercase();
    let msg = format!(
        "CHRONOS-AGENT v{} 5D Code Intelligence active (15 MCP tools). Use chronos_explore for 1-call context and chronos_blast_radius before editing shared hubs.",
        env!("CARGO_PKG_VERSION")
    );
    if ev == "session-start" || ev == "sessionstart" {
        if cl.contains("claude") {
            let payload = serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": msg
                }
            });
            println!("{}", payload);
        } else {
            let payload = serde_json::json!({
                "injectSteps": [
                    {
                        "ephemeralMessage": msg
                    }
                ]
            });
            println!("{}", payload);
        }
    } else {
        println!("{{}}");
    }
    Ok(())
}

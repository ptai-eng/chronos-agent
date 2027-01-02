//! # Universal Multi-Agent 5D Context & Scaffolding Synthesizer
//!
//! Compiles the 5D Knowledge Graph (Community Clusters, PageRank Hubs, Algorithmic Hotspots,
//! Cross-Boundary HTTP Routes, and Git Temporal Co-Change Coupling) into native context files,
//! skills, rules, slash commands, and MCP manifests for:
//! - **OpenAI Codex CLI & ChatGPT Codex** (`AGENTS.md`, `.codex/config.toml`)
//! - **Google Antigravity (`agy` CLI & IDE)** (`GEMINI.md`, `.agents/skills/chronos-agent/SKILL.md`, `.agents/plugins/chronos-agent/`)
//! - **Anthropic Claude Code & Claude Desktop** (`CLAUDE.md`, `.mcp.json`, `.claude/commands/chronos-audit.md`)
//! - **OpenCode CLI (`opencode`)** (`opencode.json`, `.opencode/agent/chronos-auditor.md`)
//! - **Cursor IDE & Agent CLI** (`.cursor/mcp.json`, `.cursor/rules/chronos-5d.mdc`)
//! - **Windsurf Cascade** (`.windsurf/mcp.json`, `.windsurfrules`)
//! - **GitHub Copilot Coding Agent & VS Code** (`.vscode/mcp.json`, `.github/copilot-instructions.md`)
//! - **Cline & Roo Code** (`.clinerules`, `.roo/mcp.json`)

mod scaffold;

pub use scaffold::{
    scaffold_client_files, scaffold_client_files_with_options, synthesize_antigravity_skill_md,
    ScaffoldedFile,
};

use crate::graph::{
    query::GraphQueryEngine,
    schema::{ChronosGraph, EdgeKind, NodeKind},
};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Supported AI coding CLI and IDE targets for 5D Knowledge Graph synthesis.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentTarget {
    Codex,
    Antigravity,
    ClaudeCode,
    OpenCode,
    Cursor,
    Windsurf,
    Copilot,
    Cline,
    All,
}

impl AgentTarget {
    /// Parse a target identifier from CLI flag or MCP parameter.
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "codex" | "openai" | "chatgpt" | "agents" | "agents.md" => Self::Codex,
            "antigravity" | "agy" | "gemini" | "gemini.md" | "google" => Self::Antigravity,
            "claude" | "claude-code" | "claudecode" | "claude.md" | "anthropic" => Self::ClaudeCode,
            "opencode" | "open-code" | "sst" => Self::OpenCode,
            "cursor" | "mdc" => Self::Cursor,
            "windsurf" | "codeium" | "cascade" => Self::Windsurf,
            "copilot" | "github-copilot" | "vscode" | "github" => Self::Copilot,
            "cline" | "roo" | "roocode" => Self::Cline,
            "all" | "*" | "universal" => Self::All,
            _ => Self::Codex,
        }
    }

    /// Default primary context file path (relative to workspace root) for single-file output.
    pub fn default_context_path(&self) -> &'static str {
        match self {
            Self::Codex | Self::All => "AGENTS.md",
            Self::Antigravity => "GEMINI.md",
            Self::ClaudeCode => "CLAUDE.md",
            Self::OpenCode => ".opencode/agent/chronos-auditor.md",
            Self::Cursor => ".cursor/rules/chronos-5d.mdc",
            Self::Windsurf => ".windsurfrules",
            Self::Copilot => ".github/copilot-instructions.md",
            Self::Cline => ".clinerules",
        }
    }

    /// Human-readable display label for the target ecosystem.
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::Codex => "OpenAI Codex CLI & ChatGPT Codex",
            Self::Antigravity => "Google Antigravity (agy CLI & Antigravity IDE)",
            Self::ClaudeCode => "Anthropic Claude Code CLI & Claude Desktop",
            Self::OpenCode => "OpenCode CLI (opencode)",
            Self::Cursor => "Cursor IDE & Cursor Agent CLI",
            Self::Windsurf => "Windsurf Cascade",
            Self::Copilot => "GitHub Copilot Coding Agent & VS Code",
            Self::Cline => "Cline & Roo Code",
            Self::All => "Universal Multi-Agent Suite (Codex, Antigravity, Claude Code, OpenCode, Cursor, Windsurf, Copilot, Cline)",
        }
    }
}

/// Synthesize a complete, data-driven `AGENTS.md` specification from a populated `ChronosGraph`.
/// Preserved for 100% backward compatibility with `v1.5.0` callers.
pub fn synthesize_agents_md(
    graph: &ChronosGraph,
    workspace: &Path,
    project_name_override: Option<&str>,
) -> String {
    synthesize_target_context(graph, workspace, AgentTarget::Codex, project_name_override)
}

/// Synthesize a tailored 5D Knowledge Graph context document for a specific `AgentTarget`.
pub fn synthesize_target_context(
    graph: &ChronosGraph,
    workspace: &Path,
    target: AgentTarget,
    project_name_override: Option<&str>,
) -> String {
    let project_name = resolve_project_name(workspace, project_name_override);
    let core_body = render_5d_knowledge_sections(graph, workspace);

    let mut out = String::with_capacity(10240);

    match target {
        AgentTarget::Codex | AgentTarget::All => {
            out.push_str(&format!("# AGENTS.md — {project_name}\n\n"));
            out.push_str(
                "> Auto-synthesized by **CHRONOS-AGENT** (5D Living Code Intelligence Engine) for **OpenAI Codex CLI**, **ChatGPT Codex**, **Google Antigravity**, **OpenCode**, and MCP-compliant autonomous coding agents.\n\n",
            );
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. OpenAI Codex & MCP Tool Protocol (Mandatory Before Committing)\n\n");
            out.push_str(
                "When connected to `chronos-mcp` (`codex mcp add chronos-agent -- chronos-mcp --workspace .` or `claude mcp add chronos-agent -- chronos-mcp --workspace .`), follow this 4-step verification loop:\n\n",
            );
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
        AgentTarget::ClaudeCode => {
            out.push_str(&format!("# CLAUDE.md — {project_name}\n\n"));
            out.push_str(
                "> Auto-synthesized by **CHRONOS-AGENT** (5D Living Code Intelligence Engine) for **Anthropic Claude Code (`claude` CLI)** and **Claude Desktop**.\n\n",
            );
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. Claude Code MCP Workflow (`mcp__chronos-agent__*`)\n\n");
            out.push_str(
                "This repository includes `.mcp.json` and `.claude/commands/chronos-audit.md` (`/project:chronos-audit`). Always use the `chronos-agent` MCP server before editing shared symbols:\n\n",
            );
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
        AgentTarget::Antigravity => {
            out.push_str(&format!("# GEMINI.md — {project_name}\n\n"));
            out.push_str(
                "> Auto-synthesized by **CHRONOS-AGENT** (5D Living Code Intelligence Engine) for **Google Antigravity (`agy` CLI & Antigravity 2.0 IDE)** and **Gemini CLI**.\n\n",
            );
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. Antigravity Workspace Customizations & MCP Protocol\n\n");
            out.push_str(
                "This workspace ships native Antigravity customizations under `.agents/skills/chronos-agent/SKILL.md` and `.agents/plugins/chronos-agent/`. Always follow this 4-step 5D verification loop:\n\n",
            );
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
        AgentTarget::OpenCode => {
            out.push_str("---\n");
            out.push_str(
                "description: CHRONOS 5D Blast-Radius, SQLite SQL & Super-Mutant Verification Auditor\n",
            );
            out.push_str("mode: subagent\n");
            out.push_str("tools:\n");
            out.push_str("  chronos-agent_*: true\n");
            out.push_str("  bash: true\n");
            out.push_str("  read: true\n");
            out.push_str("---\n\n");
            out.push_str(&format!("# OpenCode 5D Auditor — {project_name}\n\n"));
            out.push_str(
                "You are the **CHRONOS 5D Verification Subagent** for **OpenCode (`opencode`)**. Use the `chronos-agent` MCP tools configured in `opencode.json` to audit structural blast-radius, Git temporal co-changes, and mutation test gates.\n\n",
            );
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. Mandatory 4-Step Verification Loop\n\n");
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
        AgentTarget::Cursor => {
            out.push_str("---\n");
            out.push_str(&format!(
                "description: CHRONOS 5D Knowledge Graph & Blast-Radius Guardrails for {project_name}\n"
            ));
            out.push_str("globs: **/*\n");
            out.push_str("alwaysApply: true\n");
            out.push_str("---\n\n");
            out.push_str(&format!(
                "# Cursor 5D Code Intelligence Rules — {project_name}\n\n"
            ));
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. Cursor Agent MCP Protocol (`.cursor/mcp.json`)\n\n");
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
        AgentTarget::Windsurf => {
            out.push_str(&format!(
                "# Windsurf Cascade 5D Rules — {project_name}\n\n"
            ));
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. Windsurf Cascade MCP Protocol (`.windsurf/mcp.json`)\n\n");
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
        AgentTarget::Copilot => {
            out.push_str(&format!(
                "# GitHub Copilot Coding Agent Instructions — {project_name}\n\n"
            ));
            out.push_str(
                "> Auto-synthesized by **CHRONOS-AGENT** for **GitHub Copilot Coding Agent** and **VS Code MCP (`.vscode/mcp.json`)**.\n\n",
            );
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. Copilot Agent & VS Code MCP Protocol\n\n");
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
        AgentTarget::Cline => {
            out.push_str(&format!(
                "# Cline & Roo Code 5D Rules (`.clinerules`) — {project_name}\n\n"
            ));
            append_build_commands(&mut out, workspace);
            out.push_str("## 2. Cline / Roo Code MCP Protocol\n\n");
            append_4_step_protocol(&mut out);
            out.push_str(&core_body);
        }
    }

    out
}

pub(super) fn resolve_project_name(workspace: &Path, project_name_override: Option<&str>) -> String {
    project_name_override
        .map(|s| s.to_string())
        .or_else(|| {
            workspace
                .file_name()
                .and_then(|n| n.to_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "workspace".to_string())
}

fn append_build_commands(out: &mut String, workspace: &Path) {
    out.push_str("## 1. Build, Test & Verification Commands\n\n");
    let detected_cmds = detect_workspace_commands(workspace);
    for (label, cmd) in &detected_cmds {
        out.push_str(&format!("- **{label}:** `{cmd}`\n"));
    }
    out.push_str("- **Streaming Parallel Index & Optional SCIP Ingest (`chronos index`):** `chronos index` (add `--scip <index.scip>` for compiler-exact call edges)\n");
    out.push_str("- **Read-Only SQLite v4 WAL/FTS5 Graph Query (`chronos query`):** `chronos query \"SELECT name, file, transitive_loop_depth FROM nodes WHERE transitive_loop_depth >= 2 ORDER BY transitive_loop_depth DESC LIMIT 20\"`\n");
    out.push_str("- **1-Call Subagent Context (`chronos explore`):** `chronos explore \"<query>\" --workspace .`\n");
    out.push_str("- **Architecture Policy Gate (`chronos check`):** `chronos check --ci --json` (validates `chronos.toml` layer boundaries, forbidden imports, and thresholds — `CHRONOS007`–`009`)\n");
    out.push_str("- **Freshness-Checked Coverage Hydration (`chronos coverage`):** `chronos coverage <lcov|llvm-cov|cobertura|istanbul> --json` (persists `content_hash`-verified coverage to SQLite `v4`)\n");
    out.push_str("- **Transactional Multi-File Patch Plan (`chronos apply-plan`):** `chronos apply-plan <plan.json> --json` (atomic staged edits + 5-gate post-edit quality delta: syntax, contract, orphans, complexity, policy)\n");
    out.push_str("- **Risk-Tiered Post-Edit Verification (`chronos verify`):** `chronos verify --changed --json` (graph-traced test selection + zero-shell runner + `residual_unknowns`)\n");
    out.push_str("- **Diff-Scoped CST Super-Mutant Gate (`chronos mutate`):** `chronos mutate --changed --json` (expression-only `OnceLock` Super-Mutant testing on changed non-test hunks)\n");
    out.push_str("- **5D Git Diff Blast-Radius & Policy Gate (CI / Pre-PR):** `chronos diff --staged --coverage <path> --policy-config chronos.toml --json --ci` (`CHRONOS001`–`009`)\n");
    out.push_str("- **Refresh Multi-Agent Context Files (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`):** `chronos init --client all --with-hooks`\n\n");
}

fn append_4_step_protocol(out: &mut String) {
    out.push_str(
        "1. **Locate & Read Without Context Bloat:** Call `chronos_explore` (1-call BM25 + verbatim snippets + verification surfaces + 4-angle audit), `chronos_get_architecture`, `chronos_search_graph`, `chronos_get_snippet`, or `chronos_query_graph` (7-layer sandboxed read-only SQLite `v4` WAL/FTS5 SQL over `nodes` [incl. 5 coverage cols], `edges`, `file_imports`, `file_coverage`, `fts_nodes`, `co_changes`, `file_hashes`, `schema_meta`) instead of dumping entire files. Server exposes **15 canonical MCP tools** (**12 `--readonly`**).\n",
    );
    out.push_str(
        "2. **Pre-Edit Blast-Radius & Policy Check:** Before modifying any function listed in **High-Centrality Hubs** below, call `chronos_blast_radius` (`symbol_name`, `contract_breaking`) to inspect transitive callers, `verification_surfaces`, `structured_findings` (`failure_scenario`), 95% confidence bounds, and Git co-change partners.\n",
    );
    out.push_str(
        "3. **Atomic Patch Plans, Contract Broker, Policy & 4-Angle Review Gate:** For multi-file edits, prefer `chronos_apply_plan` (`dry_run: true` preview then atomic apply with the 5-gate post-edit quality delta: syntax, contract, orphans, complexity, `chronos.toml` policy) or `chronos_edit_symbol` (Stage 2.5 policy delta). After editing public signatures or routes, call `chronos_contract_status`, `chronos_analyze_file` (`detail: \"complete\"` for 4-angle diagnostics + `policy_violations`), or `chronos check --ci --json` (`CHRONOS007`–`009`).\n",
    );
    out.push_str(
        "4. **Coverage, Risk-Tiered Test & Super-Mutant Verification Gate:** Hydrate fresh coverage via `chronos coverage <report>` or `chronos_hydrate_telemetry`, run `chronos verify --changed --json` for graph-traced test execution with explicit `residual_unknowns`, and before finalizing a PR on critical logic run `chronos mutate --changed --json` or `chronos_mutation_gate` (`file_path`).\n\n",
    );
}

fn render_5d_knowledge_sections(graph: &ChronosGraph, workspace: &Path) -> String {
    let qe = GraphQueryEngine::new(graph);
    let arch = qe.get_architecture(None);
    let status = graph.status_report();

    let mut out = String::with_capacity(6144);

    // 3. 5D Graph Telemetry & Topology Summary
    out.push_str("## 3. 5D Knowledge Graph Snapshot\n\n");
    let mut langs: Vec<(&String, &usize)> = arch.languages.iter().collect();
    langs.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    let lang_summary = if langs.is_empty() {
        "None indexed".to_string()
    } else {
        langs
            .iter()
            .map(|(k, v)| format!("{k} ({v})"))
            .collect::<Vec<_>>()
            .join(", ")
    };

    out.push_str(&format!(
        "- **Indexed Symbols:** `{}` nodes (`{}` functions, `{}` tests) | **Directed Edges:** `{}` (`{}` resolved calls, `{}` unresolved dynamic calls)\n",
        status.total_nodes,
        status.function_nodes,
        status.test_nodes,
        status.total_edges,
        status.resolved_calls,
        status.unresolved_calls
    ));
    out.push_str(&format!("- **Language Distribution:** {lang_summary}\n"));
    out.push_str(&format!(
        "- **Runtime Telemetry Hydrated:** `{}` (`{}` hot paths, `{}` bottlenecks)\n\n",
        if status.hydrated_nodes > 0 {
            "Yes"
        } else {
            "Cold-Start Static + PageRank Mode"
        },
        status.hot_paths,
        status.bottlenecks
    ));

    // 4. Community Architecture Clusters
    if !arch.clusters.is_empty() {
        out.push_str("## 4. Architectural Modules (Label-Propagation Communities)\n\n");
        out.push_str("| Module Cluster | Symbols | Internal Cohesion | Primary Symbols |\n");
        out.push_str("| :--- | :---: | :---: | :--- |\n");
        for cluster in arch.clusters.iter().take(12) {
            let top = if cluster.top_nodes.is_empty() {
                "—".to_string()
            } else {
                cluster
                    .top_nodes
                    .iter()
                    .take(4)
                    .map(|n| format!("`{n}`"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            out.push_str(&format!(
                "| `{}` | {} | {:.0}% | {} |\n",
                cluster.label,
                cluster.member_count,
                cluster.cohesion_score * 100.0,
                top
            ));
        }
        out.push('\n');
    }

    // 5. High-Centrality Hub Symbols (PageRank)
    if !arch.top_pagerank_hubs.is_empty() {
        out.push_str("## 5. High-Centrality Hub Symbols (Blast-Radius Sensitive)\n\n");
        out.push_str(
            "Modifying these structural hubs affects the largest transitive caller trees. **Always run `chronos_blast_radius` before changing their signatures or invariants:**\n\n",
        );
        out.push_str(
            "| Symbol | Kind | File | PageRank | Fan-In | Fan-Out | Transitive Loop Depth |\n",
        );
        out.push_str("| :--- | :---: | :--- | :---: | :---: | :---: | :---: |\n");
        for hub in arch.top_pagerank_hubs.iter().take(10) {
            let rel_file = relativize_path(&hub.node.file, workspace);
            out.push_str(&format!(
                "| `{}` | `{}` | `{}:{}` | `{:.4}` | {} | {} | {} |\n",
                hub.node.name,
                hub.node.kind,
                rel_file,
                hub.node.line,
                hub.pagerank,
                hub.node.fan_in,
                hub.node.fan_out,
                hub.node.transitive_loop_depth
            ));
        }
        out.push('\n');
    }

    // 6. Algorithmic Complexity Hotspots
    if !arch.algorithmic_hotspots.is_empty() {
        out.push_str("## 6. Algorithmic Complexity & Loop Hotspots\n\n");
        out.push_str(
            "Functions with interprocedural nested loops (`transitive_loop_depth >= 2`), linear scans inside loops ($O(N^2)$ risk), or recursion:\n\n",
        );
        for h in arch.algorithmic_hotspots.iter().take(10) {
            let rel_file = relativize_path(&h.file, workspace);
            out.push_str(&format!(
                "- **`{}`** (`{}:{}`) — `transitive_loop_depth={}`, `linear_scan_in_loop={}`, `alloc_in_loop={}`, `recursive={}`\n",
                h.name,
                rel_file,
                h.line,
                h.transitive_loop_depth,
                h.linear_scan_in_loop,
                h.alloc_in_loop,
                h.is_recursive
            ));
        }
        out.push('\n');
    }

    // 7. Cross-Boundary HTTP API Routes
    let routes = graph.nodes_by_kind(&NodeKind::ApiRoute);
    if !routes.is_empty() {
        out.push_str("## 7. Cross-Boundary API Routes (Frontend <-> Backend Stitched)\n\n");
        for route in routes.iter().take(15) {
            let callers: Vec<String> = graph
                .callers_of(&route.id)
                .into_iter()
                .map(|c| format!("`{}`", c.name))
                .collect();
            let caller_str = if callers.is_empty() {
                "no stitched callers".to_string()
            } else {
                format!("called by {}", callers.join(", "))
            };
            let rel_file = relativize_path(&route.location.file.to_string_lossy(), workspace);
            out.push_str(&format!(
                "- **`{}`** (`{}:{}`) — {}\n",
                route.name, rel_file, route.location.start_line, caller_str
            ));
        }
        out.push('\n');
    }

    // 8. 5th Dimension: Git Temporal Co-Change Coupling
    let mut co_change_pairs: Vec<(String, String, usize)> = Vec::new();
    for (src_id, dst_id, edge) in graph.all_edges() {
        if matches!(edge.kind, EdgeKind::CoChangesWith) {
            if let (Some(s), Some(d)) = (graph.get_node(&src_id), graph.get_node(&dst_id)) {
                let conf = edge.call_site_line.unwrap_or(50);
                co_change_pairs.push((
                    relativize_path(&s.name, workspace),
                    relativize_path(&d.name, workspace),
                    conf,
                ));
            }
        }
    }
    if co_change_pairs.is_empty() {
        let git_couplings = crate::graph::git_coupling::mine_git_co_changes(workspace, 200);
        for c in git_couplings {
            co_change_pairs.push((c.file_a, c.file_b, c.confidence_pct));
        }
    }
    co_change_pairs.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    co_change_pairs.dedup();

    if !co_change_pairs.is_empty() {
        out.push_str("## 8. Git Temporal Co-Change Coupling (`CO_CHANGES_WITH`)\n\n");
        out.push_str(
            "Files that historically change together in Git commits. When modifying the left file, verify whether the right partner also requires updates:\n\n",
        );
        for (a, b, conf) in co_change_pairs.iter().take(12) {
            out.push_str(&format!(
                "- `{a}` $\\rightarrow$ `{b}` (**{conf}%** co-change confidence)\n"
            ));
        }
        out.push('\n');
    }

    out
}

fn detect_workspace_commands(workspace: &Path) -> Vec<(&'static str, &'static str)> {
    let mut cmds = Vec::new();
    if workspace.join("Cargo.toml").exists() {
        cmds.push(("Rust Build", "cargo build --workspace -j 4"));
        cmds.push(("Rust Test Suite", "cargo test --workspace -j 4"));
    }
    if workspace.join("package.json").exists() {
        cmds.push(("Node / TypeScript Tests", "npm test"));
    }
    if workspace.join("pyproject.toml").exists() || workspace.join("pytest.ini").exists() {
        cmds.push(("Python Test Suite", "pytest"));
    }
    if workspace.join("go.mod").exists() {
        cmds.push(("Go Test Suite", "go test ./..."));
    }
    if cmds.is_empty() {
        cmds.push(("CHRONOS Audit", "chronos arch"));
    }
    cmds
}

fn relativize_path(raw: &str, workspace: &Path) -> String {
    let norm_raw = raw.replace('\\', "/");
    let norm_ws = workspace
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_string();
    if !norm_ws.is_empty() && norm_ws != "." {
        if let Some(stripped) = norm_raw.strip_prefix(&norm_ws) {
            let clean = stripped.trim_start_matches('/');
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
    }
    norm_raw
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::schema::{
        ChronosEdge, ChronosNode, EdgeKind, NodeId, NodeKind, SourceLocation,
    };

    fn sample_graph() -> ChronosGraph {
        let mut graph = ChronosGraph::new();
        let fn_a = NodeId::new("src/auth.rs", "verify_token", &NodeKind::Function);
        let fn_b = NodeId::new("src/api.rs", "login_handler", &NodeKind::Function);

        let mut node_a = ChronosNode::new(
            fn_a.clone(),
            NodeKind::Function,
            "verify_token",
            "src/auth.rs::verify_token",
            SourceLocation::lines("src/auth.rs", 10, 40),
        );
        node_a.heuristics.loop_depth = 2;
        node_a.heuristics.transitive_loop_depth = 2;
        node_a.heuristics.linear_scan_in_loop = 1;

        let node_b = ChronosNode::new(
            fn_b.clone(),
            NodeKind::Function,
            "login_handler",
            "src/api.rs::login_handler",
            SourceLocation::lines("src/api.rs", 5, 25),
        );

        graph.add_node(node_a);
        graph.add_node(node_b);
        graph
            .add_edge(&fn_b, &fn_a, ChronosEdge::new(EdgeKind::Calls))
            .unwrap();

        let mut co_edge = ChronosEdge::new(EdgeKind::CoChangesWith);
        co_edge.call_site_line = Some(88);
        graph.add_edge(&fn_b, &fn_a, co_edge).unwrap();
        graph
    }

    #[test]
    fn test_synthesize_agents_md_contains_clusters_hubs_and_co_changes() {
        let graph = sample_graph();
        let md = synthesize_agents_md(&graph, Path::new("."), Some("demo-repo"));
        assert!(md.contains("# AGENTS.md — demo-repo"));
        assert!(md.contains("verify_token"));
        assert!(md.contains("High-Centrality Hub Symbols"));
        assert!(md.contains("Algorithmic Complexity & Loop Hotspots"));
        assert!(md.contains("88%"));
    }

    #[test]
    fn test_synthesize_multi_agent_targets_and_scaffolding() {
        let graph = sample_graph();

        let claude = synthesize_target_context(
            &graph,
            Path::new("."),
            AgentTarget::ClaudeCode,
            Some("demo-repo"),
        );
        assert!(claude.contains("# CLAUDE.md — demo-repo"));
        assert!(claude.contains("verify_token"));

        let agy = synthesize_target_context(
            &graph,
            Path::new("."),
            AgentTarget::Antigravity,
            Some("demo-repo"),
        );
        assert!(agy.contains("# GEMINI.md — demo-repo"));
        assert!(agy.contains(".agents/skills/chronos-agent/SKILL.md"));

        let cursor = synthesize_target_context(
            &graph,
            Path::new("."),
            AgentTarget::Cursor,
            Some("demo-repo"),
        );
        assert!(cursor.contains("alwaysApply: true"));

        let files = scaffold_client_files(
            &graph,
            Path::new("."),
            AgentTarget::All,
            "chronos-mcp",
            Some("demo-repo"),
        );
        assert!(files.iter().any(|f| f.relative_path == "AGENTS.md"));
        assert!(files.iter().any(|f| f.relative_path == "CLAUDE.md"));
        assert!(files.iter().any(|f| f.relative_path == "GEMINI.md"));
        assert!(files.iter().any(|f| f.relative_path == ".mcp.json"));
        assert!(files
            .iter()
            .any(|f| f.relative_path == ".agents/skills/chronos-agent/SKILL.md"));
        assert!(files
            .iter()
            .any(|f| f.relative_path == ".agents/plugins/chronos-agent/mcp_config.json"));
        assert!(files.iter().any(|f| f.relative_path == "opencode.json"));
        assert!(files
            .iter()
            .any(|f| f.relative_path == ".cursor/rules/chronos-5d.mdc"));

        for f in &files {
            let lower = f.content.to_ascii_lowercase();
            assert!(
                !lower.contains("kuzu")
                    && !lower.contains("cypher")
                    && !lower.contains("graph.kuzu")
                    && !f.content.contains("4D"),
                "Stale legacy term in generated template '{}'",
                f.relative_path
            );
        }
        let skill = files
            .iter()
            .find(|f| f.relative_path == ".agents/skills/chronos-agent/SKILL.md")
            .unwrap();
        assert!(skill.content.contains("SQLite WAL/FTS5"));
        assert!(skill.content.contains("chronos index --scip"));
    }
}

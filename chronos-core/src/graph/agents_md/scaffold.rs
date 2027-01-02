//! Multi-client scaffolding & Antigravity skill generation extracted from `agents_md.rs`
//! (ADR-005 `< 800` LOC cap).

use super::{resolve_project_name, synthesize_target_context, AgentTarget};
use crate::graph::{query::GraphQueryEngine, schema::ChronosGraph};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::Path;

/// A synthesized configuration, rule, or skill file ready to be written to the workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScaffoldedFile {
    /// Workspace-relative file path (using forward slashes).
    pub relative_path: String,
    /// Target client/ecosystem description.
    pub target_client: String,
    /// Full file content.
    pub content: String,
}

/// Synthesize the Antigravity `.agents/skills/chronos-agent/SKILL.md` file with progressive-disclosure YAML frontmatter.
pub fn synthesize_antigravity_skill_md(
    graph: &ChronosGraph,
    workspace: &Path,
    project_name_override: Option<&str>,
) -> String {
    let project_name = resolve_project_name(workspace, project_name_override);
    let qe = GraphQueryEngine::new(graph);
    let arch = qe.get_architecture(None);

    let top_hubs: Vec<String> = arch
        .top_pagerank_hubs
        .iter()
        .take(5)
        .map(|h| format!("`{}` (`{:.4}`)", h.node.name, h.pagerank))
        .collect();
    let hubs_summary = if top_hubs.is_empty() {
        "Run `chronos_get_architecture` to populate".to_string()
    } else {
        top_hubs.join(", ")
    };

    format!(
        r#"---
name: chronos-agent
description: >-
  Use this skill whenever analyzing code architecture, checking blast-radius impact before refactoring,
  finding O(N^2) nested-loop bottlenecks, querying the SQLite WAL/FTS5 5D Knowledge Graph via read-only SQL or BM25,
  running the streaming parallel indexer or repeatable SCIP ingest, hydrating runtime telemetry profiles,
  or running Super-Mutant verification gates in {project_name}.
---

# CHRONOS-AGENT 5D Code Intelligence Skill ({project_name})

This skill connects **Google Antigravity (`agy`)**, **Claude Code**, **OpenAI Codex**, and **OpenCode** to the **CHRONOS 5D Living Code Graph** (`chronos-mcp`, backed by SQLite WAL/FTS5 `.chronos/graph.db`, streaming parallel `chronos index`, and repeatable `chronos index --scip` overlays).

## Primary High-Centrality Hubs in `{project_name}`

- **Top PageRank Hubs:** {hubs_summary}

## Mandatory 4-Step Verification Workflow (15 Canonical / 12 `--readonly` MCP Tools)

1. **1-Call Subagent Discovery (`chronos_explore` — Zero Context Bloat):**
   - Call `chronos_explore` (`query`, `file_filter`, `max_symbols`) to get top BM25 symbols, verbatim source code (`start_line..=end_line`), caller/callee topology, user-facing `verification_surfaces`, and `four_angle_diagnostics` (`Reuse`, `Efficiency`, `Simplification`, `Altitude`) in a single `<15ms` call.
   - Or call `chronos_get_architecture`, `chronos_search_graph`, `chronos_get_snippet`, and `chronos_query_graph` (7-layer sandboxed read-only SQLite `v4` SQL with `WITH RECURSIVE` and FTS5 `bm25()` over `nodes` [incl. 5 coverage cols: `line_coverage_pct`, `covered_lines`, `coverable_lines`, `branch_coverage_pct`, `coverage_hydrated`], `edges`, `file_imports`, `file_coverage`, `fts_nodes`, `co_changes`, `file_hashes`, `schema_meta`, or via CLI `chronos query`).
   - Run `chronos index` (or `chronos index --scip <index.scip>` for compiler-exact SCIP edges) to refresh `.chronos/graph.db`, and `chronos coverage <report>` (or `chronos_hydrate_telemetry`) to hydrate freshness-checked `lcov`/`llvm-cov`/`cobertura`/`istanbul` coverage.

2. **Pre-Edit 5D Blast-Radius & Structured Findings Gate:**
   - Before modifying any public function, struct, or HTTP route, call `chronos_blast_radius` (`symbol_name`, `contract_breaking: true/false`, `detail: "summary"`).
   - Inspect `verification_surfaces` (real API routes / CLI commands / root entrypoints to exercise), `structured_findings` (line-anchored `failure_scenario` + `CONFIRMED`/`PLAUSIBLE` verdicts), `confidence_interval`, and Git `CO_CHANGES_WITH` partners.

3. **Atomic Patch Plans, Policy Governance (`chronos.toml`), Contract Broker & 4-Angle Review Check:**
   - Apply multi-file edits via `chronos_apply_plan` (or `chronos apply-plan <plan.json>`) for fresh-parse staging, 5-gate post-edit quality delta evaluation (syntax, contract, orphans, complexity, line-free `chronos.toml` policy), and rollback-safe atomic commits (`chronos_edit_symbol` enforces Stage 2.5 policy delta too).
   - Run `chronos check --ci --json` (`CHRONOS007`–`009`) or call `chronos_analyze_file` (`file_path`, `detail: "complete"`) to inspect 4-Angle Code Review diagnostics (`Reuse`, `Efficiency`, `Simplification`, `Altitude`) plus `policy_violations`, and `chronos_contract_status` to drain breaking signature alerts.

4. **Risk-Tiered Test & Diff-Scoped Super-Mutant Verification Gate:**
   - Before completing a task on core business logic, run `chronos verify --changed --json`, `chronos mutate --changed --json` (CST-aware `OnceLock` Super-Mutants with freshness-checked `0`-hit skips), `chronos_mutation_gate` (`file_path`), or `chronos diff --staged --coverage <path> --policy-config chronos.toml --json --ci` (`CHRONOS001`–`009`) to verify graph-traced tests pass with explicit `residual_unknowns`.
"#
    )
}

/// Generate the complete set of native config, rule, skill, and slash-command files for `target`.
pub fn scaffold_client_files(
    graph: &ChronosGraph,
    workspace: &Path,
    target: AgentTarget,
    mcp_binary: &str,
    project_name_override: Option<&str>,
) -> Vec<ScaffoldedFile> {
    scaffold_client_files_with_options(
        graph,
        workspace,
        target,
        mcp_binary,
        project_name_override,
        false,
    )
}

/// Generate the complete set of native config, rule, skill, slash-command, and optional `<20ms`
/// lifecycle hook files (`.agents/hooks.json`, `.claude/settings.json`) for `target`.
pub fn scaffold_client_files_with_options(
    graph: &ChronosGraph,
    workspace: &Path,
    target: AgentTarget,
    mcp_binary: &str,
    project_name_override: Option<&str>,
    with_hooks: bool,
) -> Vec<ScaffoldedFile> {
    let project_name = resolve_project_name(workspace, project_name_override);
    let mut files = Vec::new();
    let include_all = target == AgentTarget::All;

    // 1. OpenAI Codex CLI & ChatGPT Codex
    if include_all || target == AgentTarget::Codex {
        files.push(ScaffoldedFile {
            relative_path: "AGENTS.md".to_string(),
            target_client: "OpenAI Codex CLI / ChatGPT Codex / Universal AGENTS.md".to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::Codex,
                Some(&project_name),
            ),
        });
        files.push(ScaffoldedFile {
            relative_path: ".codex/config.toml".to_string(),
            target_client: "OpenAI Codex CLI (.codex/config.toml)".to_string(),
            content: format!(
                r#"# OpenAI Codex CLI Project Configuration — Auto-generated by CHRONOS-AGENT
[mcp_servers.chronos-agent]
command = "{}"
args = ["--workspace", "."]
"#,
                mcp_binary.replace('\\', "\\\\")
            ),
        });
    }

    // 2. Google Antigravity (agy CLI & Antigravity 2.0 IDE)
    if include_all || target == AgentTarget::Antigravity {
        files.push(ScaffoldedFile {
            relative_path: "GEMINI.md".to_string(),
            target_client: "Google Antigravity & Gemini CLI Rule (GEMINI.md)".to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::Antigravity,
                Some(&project_name),
            ),
        });
        files.push(ScaffoldedFile {
            relative_path: ".agents/skills/chronos-agent/SKILL.md".to_string(),
            target_client:
                "Google Antigravity Workspace Skill (.agents/skills/chronos-agent/SKILL.md)"
                    .to_string(),
            content: synthesize_antigravity_skill_md(graph, workspace, Some(&project_name)),
        });
        files.push(ScaffoldedFile {
            relative_path: ".agents/plugins/chronos-agent/plugin.json".to_string(),
            target_client: "Google Antigravity Native Plugin Manifest".to_string(),
            content: serde_json::to_string_pretty(&json!({
                "name": "chronos-agent"
            }))
            .unwrap_or_default()
                + "\n",
        });
        files.push(ScaffoldedFile {
            relative_path: ".agents/plugins/chronos-agent/mcp_config.json".to_string(),
            target_client: "Google Antigravity Plugin MCP Config".to_string(),
            content: serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "chronos-agent": {
                        "command": mcp_binary,
                        "args": ["--workspace", "."]
                    }
                }
            }))
            .unwrap_or_default()
                + "\n",
        });
        if with_hooks {
            files.push(ScaffoldedFile {
                relative_path: ".agents/hooks.json".to_string(),
                target_client:
                    "Google Antigravity Zero-Latency Lifecycle Hooks (.agents/hooks.json)"
                        .to_string(),
                content: serde_json::to_string_pretty(&json!({
                    "hooks": {
                        "SessionStart": [
                            {
                                "type": "command",
                                "command": "chronos hook session-start --workspace . --client antigravity"
                            }
                        ],
                        "PostToolUse": [
                            {
                                "matcher": "edit_file|write_file",
                                "hooks": [
                                    {
                                        "type": "command",
                                        "command": "chronos hook post-edit --workspace . --client antigravity"
                                    }
                                ]
                            }
                        ]
                    }
                }))
                .unwrap_or_default()
                    + "\n",
            });
        }
    }

    // 3. Anthropic Claude Code CLI & Claude Desktop
    if include_all || target == AgentTarget::ClaudeCode {
        files.push(ScaffoldedFile {
            relative_path: "CLAUDE.md".to_string(),
            target_client: "Anthropic Claude Code Project Instructions (CLAUDE.md)".to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::ClaudeCode,
                Some(&project_name),
            ),
        });
        files.push(ScaffoldedFile {
            relative_path: ".mcp.json".to_string(),
            target_client: "Claude Code Project-Scoped MCP Config (.mcp.json)".to_string(),
            content: serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "chronos-agent": {
                        "type": "stdio",
                        "command": mcp_binary,
                        "args": ["--workspace", "."]
                    }
                }
            }))
            .unwrap_or_default()
                + "\n",
        });
        files.push(ScaffoldedFile {
            relative_path: ".claude/commands/chronos-audit.md".to_string(),
            target_client: "Claude Code Slash Command (/project:chronos-audit)".to_string(),
            content: r#"Run a full 5D CHRONOS architectural, 4-angle review, blast-radius, and mutation audit on `$ARGUMENTS`:

1. Call `chronos_explore` on `$ARGUMENTS` to retrieve verbatim source snippets, caller/callee chains, `verification_surfaces` (real API/CLI entrypoints), and 4-Angle Code Review diagnostics (`Reuse`, `Efficiency`, `Simplification`, `Altitude`).
2. Call `chronos_blast_radius` on the target symbol or file in `$ARGUMENTS` (`detail: "complete"`) and report the `RiskZone`, 95% `confidence_interval`, `structured_findings` (`failure_scenario`), `residual_unknowns`, and Git `CO_CHANGES_WITH` partners.
3. Call `chronos_contract_status` to check for any breaking signature drift, and run `chronos check --ci --json` if `chronos.toml` is present.
4. If code changes were made, run `chronos mutate --changed --json` or call `chronos_mutation_gate` to verify semantic test coverage and exercise the reported `verification_surfaces`.
"#
            .to_string(),
        });
        if with_hooks {
            files.push(ScaffoldedFile {
                relative_path: ".claude/settings.json".to_string(),
                target_client:
                    "Claude Code Permissions & Lifecycle Hooks (.claude/settings.json)".to_string(),
                content: serde_json::to_string_pretty(&json!({
                    "permissions": {
                        "allow": [
                            "mcp__chronos-agent__*"
                        ]
                    },
                    "hooks": {
                        "SessionStart": [
                            {
                                "matcher": "*",
                                "hooks": [
                                    {
                                        "type": "command",
                                        "command": "chronos hook session-start --workspace . --client claude"
                                    }
                                ]
                            }
                        ],
                        "PostToolUse": [
                            {
                                "matcher": "Edit|MultiEdit|Write",
                                "hooks": [
                                    {
                                        "type": "command",
                                        "command": "chronos hook post-edit --workspace . --client claude"
                                    }
                                ]
                            }
                        ]
                    }
                }))
                .unwrap_or_default()
                    + "\n",
            });
        }
    }

    // 4. OpenCode CLI (opencode)
    if include_all || target == AgentTarget::OpenCode {
        files.push(ScaffoldedFile {
            relative_path: "opencode.json".to_string(),
            target_client: "OpenCode CLI Project Config (opencode.json)".to_string(),
            content: serde_json::to_string_pretty(&json!({
                "$schema": "https://opencode.ai/config.json",
                "mcp": {
                    "chronos-agent": {
                        "type": "local",
                        "command": [mcp_binary, "--workspace", "."],
                        "enabled": true
                    }
                }
            }))
            .unwrap_or_default()
                + "\n",
        });
        files.push(ScaffoldedFile {
            relative_path: ".opencode/agent/chronos-auditor.md".to_string(),
            target_client: "OpenCode Specialized 5D Auditor Subagent".to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::OpenCode,
                Some(&project_name),
            ),
        });
    }

    // 5. Cursor IDE & Cursor Agent CLI
    if include_all || target == AgentTarget::Cursor {
        files.push(ScaffoldedFile {
            relative_path: ".cursor/mcp.json".to_string(),
            target_client: "Cursor Project MCP Config (.cursor/mcp.json)".to_string(),
            content: serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "chronos-agent": {
                        "command": mcp_binary,
                        "args": ["--workspace", "."]
                    }
                }
            }))
            .unwrap_or_default()
                + "\n",
        });
        files.push(ScaffoldedFile {
            relative_path: ".cursor/rules/chronos-5d.mdc".to_string(),
            target_client: "Cursor 5D Knowledge Graph Rule (.cursor/rules/chronos-5d.mdc)"
                .to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::Cursor,
                Some(&project_name),
            ),
        });
    }

    // 6. Windsurf Cascade
    if include_all || target == AgentTarget::Windsurf {
        files.push(ScaffoldedFile {
            relative_path: ".windsurf/mcp.json".to_string(),
            target_client: "Windsurf MCP Config (.windsurf/mcp.json)".to_string(),
            content: serde_json::to_string_pretty(&json!({
                "mcpServers": {
                    "chronos-agent": {
                        "serverType": "stdio",
                        "command": mcp_binary,
                        "args": ["--workspace", "."]
                    }
                }
            }))
            .unwrap_or_default()
                + "\n",
        });
        files.push(ScaffoldedFile {
            relative_path: ".windsurfrules".to_string(),
            target_client: "Windsurf Cascade Rules (.windsurfrules)".to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::Windsurf,
                Some(&project_name),
            ),
        });
    }

    // 7. GitHub Copilot Coding Agent & VS Code Native MCP
    if include_all || target == AgentTarget::Copilot {
        files.push(ScaffoldedFile {
            relative_path: ".vscode/mcp.json".to_string(),
            target_client: "VS Code & GitHub Copilot Agent MCP Config (.vscode/mcp.json)"
                .to_string(),
            content: serde_json::to_string_pretty(&json!({
                "servers": {
                    "chronos-agent": {
                        "type": "stdio",
                        "command": mcp_binary,
                        "args": ["--workspace", "${workspaceFolder}"]
                    }
                }
            }))
            .unwrap_or_default()
                + "\n",
        });
        files.push(ScaffoldedFile {
            relative_path: ".github/copilot-instructions.md".to_string(),
            target_client:
                "GitHub Copilot Coding Agent Instructions (.github/copilot-instructions.md)"
                    .to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::Copilot,
                Some(&project_name),
            ),
        });
    }

    // 8. Cline & Roo Code
    if include_all || target == AgentTarget::Cline {
        files.push(ScaffoldedFile {
            relative_path: ".clinerules".to_string(),
            target_client: "Cline & Roo Code Rules (.clinerules)".to_string(),
            content: synthesize_target_context(
                graph,
                workspace,
                AgentTarget::Cline,
                Some(&project_name),
            ),
        });
    }

    files
}

//! # ToolRegistry — Single Canonical Tool Schema & Response Budgeting Registry
//!
//! Single source of truth for all CHRONOS tool definitions shared between:
//! - `chronos-mcp` (`tools/list`, dispatch guardrails, `_meta`, `max_answer_chars` budgeting)
//! - `chronos-cli` (`chronos schema --format <openai|responses|anthropic|gemini|codex-toml|mcp>`)
//!
//! Eliminates schema drift (BUG-04) across every supported AI runtime.

mod params;

use anyhow::Result;
use params::{
    ANALYZE_FILE_PARAMS, BLAST_RADIUS_PARAMS, CONTRACT_STATUS_PARAMS, EDIT_SYMBOL_PARAMS,
    EXPLORE_PARAMS, GENERATE_AGENTS_MD_PARAMS, GET_ARCHITECTURE_PARAMS, GET_SNIPPET_PARAMS,
    HYDRATE_TELEMETRY_PARAMS, MUTATION_GATE_PARAMS, QUERY_GRAPH_PARAMS, QUERY_HOTSPOTS_PARAMS,
    REFACTOR_SYMBOL_PARAMS, SEARCH_GRAPH_PARAMS,
};
use serde_json::{json, Map, Value};

/// Default upper character budget applied to every MCP tool response unless overridden
/// via `max_answer_chars`.
pub const DEFAULT_MAX_ANSWER_CHARS: usize = 24_000;

/// Supported external tool-schema export targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaFormat {
    OpenAi,
    Responses,
    Anthropic,
    Gemini,
    Mcp,
    CodexToml,
}

impl SchemaFormat {
    pub fn from_str_loose(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "responses" => Self::Responses,
            "anthropic" | "claude" => Self::Anthropic,
            "gemini" | "antigravity" | "google" => Self::Gemini,
            "mcp" => Self::Mcp,
            "codex-toml" | "toml" => Self::CodexToml,
            _ => Self::OpenAi,
        }
    }
}

/// Typed static default value for MCP/UI parameter hints.
#[derive(Debug, Clone, Copy)]
pub enum DefaultVal {
    Int(i64),
    Bool(bool),
    Str(&'static str),
}

impl DefaultVal {
    pub fn to_json(self) -> Value {
        match self {
            Self::Int(i) => Value::from(i),
            Self::Bool(b) => Value::from(b),
            Self::Str(s) => Value::from(s),
        }
    }
}

/// Canonical parameter specification used to derive MCP & OpenAI/Anthropic/Gemini schemas.
#[derive(Debug, Clone, Copy)]
pub struct ParamSpec {
    pub name: &'static str,
    pub json_type: &'static str,
    pub description: Option<&'static str>,
    pub enum_values: Option<&'static [&'static str]>,
    pub default_val: Option<DefaultVal>,
    pub required_in_mcp: bool,
    pub nullable_in_strict: bool,
}

/// MCP `ToolAnnotations` behavioral metadata attached to every canonical tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolAnnotationsSpec {
    pub title: &'static str,
    pub read_only_hint: bool,
    pub destructive_hint: bool,
    pub idempotent_hint: bool,
    pub open_world_hint: bool,
}

impl ToolAnnotationsSpec {
    /// Read-only, deterministic query against local workspace/graph state.
    pub const fn read_only(title: &'static str) -> Self {
        Self {
            title,
            read_only_hint: true,
            destructive_hint: false,
            idempotent_hint: true,
            open_world_hint: false,
        }
    }
}

/// Canonical definition of a single CHRONOS tool.
#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    /// True if tool never modifies files inside user source directories directly.
    pub readonly: bool,
    pub annotations: ToolAnnotationsSpec,
    pub params: &'static [ParamSpec],
}

impl ToolSpec {
    /// Render MCP `annotations` metadata JSON object.
    pub fn mcp_annotations(&self) -> Value {
        json!({
            "title": self.annotations.title,
            "readOnlyHint": self.annotations.read_only_hint,
            "destructiveHint": self.annotations.destructive_hint,
            "idempotentHint": self.annotations.idempotent_hint,
            "openWorldHint": self.annotations.open_world_hint,
        })
    }

    /// Standard MCP `inputSchema` (`required` contains only mandatory arguments).
    pub fn to_mcp_schema(&self) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        for p in self.params {
            let mut obj = Map::new();
            obj.insert("type".to_string(), Value::String(p.json_type.to_string()));
            if p.json_type == "array" {
                obj.insert("items".to_string(), json!({ "type": "string" }));
            }
            if let Some(desc) = p.description {
                obj.insert("description".to_string(), Value::String(desc.to_string()));
            }
            if let Some(enums) = p.enum_values {
                obj.insert(
                    "enum".to_string(),
                    Value::Array(enums.iter().map(|e| Value::String((*e).to_string())).collect()),
                );
            }
            if let Some(def) = p.default_val {
                obj.insert("default".to_string(), def.to_json());
            }
            props.insert(p.name.to_string(), Value::Object(obj));
            if p.required_in_mcp {
                required.push(Value::String(p.name.to_string()));
            }
        }
        json!({
            "type": "object",
            "properties": Value::Object(props),
            "required": Value::Array(required),
        })
    }

    /// OpenAI `strict: true` JSON Schema (every property is listed in `required`, optional params allow `"null"`).
    pub fn to_strict_openai_schema(&self) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        for p in self.params {
            let mut obj = Map::new();
            let ty = if p.nullable_in_strict {
                json!([p.json_type, "null"])
            } else {
                Value::String(p.json_type.to_string())
            };
            obj.insert("type".to_string(), ty);
            if p.json_type == "array" {
                obj.insert("items".to_string(), json!({ "type": "string" }));
            }
            if let Some(desc) = p.description {
                obj.insert("description".to_string(), Value::String(desc.to_string()));
            }
            if let Some(enums) = p.enum_values {
                obj.insert(
                    "enum".to_string(),
                    Value::Array(enums.iter().map(|e| Value::String((*e).to_string())).collect()),
                );
            }
            props.insert(p.name.to_string(), Value::Object(obj));
            required.push(Value::String(p.name.to_string()));
        }
        json!({
            "type": "object",
            "properties": Value::Object(props),
            "required": Value::Array(required),
            "additionalProperties": false,
        })
    }

    /// Anthropic Claude `input_schema`.
    pub fn to_anthropic_schema(&self) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        for p in self.params {
            let mut obj = Map::new();
            let ty = if p.nullable_in_strict {
                json!([p.json_type, "null"])
            } else {
                Value::String(p.json_type.to_string())
            };
            obj.insert("type".to_string(), ty);
            if p.json_type == "array" {
                obj.insert("items".to_string(), json!({ "type": "string" }));
            }
            if let Some(desc) = p.description {
                obj.insert("description".to_string(), Value::String(desc.to_string()));
            }
            if let Some(enums) = p.enum_values {
                obj.insert(
                    "enum".to_string(),
                    Value::Array(enums.iter().map(|e| Value::String((*e).to_string())).collect()),
                );
            }
            props.insert(p.name.to_string(), Value::Object(obj));
            if p.required_in_mcp {
                required.push(Value::String(p.name.to_string()));
            }
        }
        json!({
            "type": "object",
            "properties": Value::Object(props),
            "required": Value::Array(required),
        })
    }

    /// Google Gemini / Vertex AI `parameters` (single OpenAPI scalar `"type"`, optional `"nullable": true`).
    pub fn to_gemini_schema(&self) -> Value {
        let mut props = Map::new();
        let mut required = Vec::new();
        for p in self.params {
            let mut obj = Map::new();
            obj.insert("type".to_string(), Value::String(p.json_type.to_string()));
            if p.json_type == "array" {
                obj.insert("items".to_string(), json!({ "type": "string" }));
            }
            if p.nullable_in_strict {
                obj.insert("nullable".to_string(), Value::Bool(true));
            }
            if let Some(desc) = p.description {
                obj.insert("description".to_string(), Value::String(desc.to_string()));
            }
            if let Some(enums) = p.enum_values {
                obj.insert(
                    "enum".to_string(),
                    Value::Array(enums.iter().map(|e| Value::String((*e).to_string())).collect()),
                );
            }
            props.insert(p.name.to_string(), Value::Object(obj));
            if p.required_in_mcp {
                required.push(Value::String(p.name.to_string()));
            }
        }
        json!({
            "type": "object",
            "properties": Value::Object(props),
            "required": Value::Array(required),
        })
    }
}

/// Single canonical ordered registry of all 14 CHRONOS MCP tools.
pub const CANONICAL_TOOLS: &[ToolSpec] = &[
    ToolSpec {
        name: "chronos_analyze_file",
        description: "Parse a source file (.ts, .tsx, .js, .py, .rs, .go, .c, .cpp, .java) with CHRONOS's polyglot AST engine and insert all symbols, call edges, HTTP routes, test edges, and loop/complexity metrics into the 5D Code Graph. Call after editing a file to refresh its graph snapshot or run 4-angle review diagnostics.",
        readonly: true,
        annotations: ToolAnnotationsSpec {
            title: "Analyze File (AST + 5D Graph)",
            read_only_hint: false,
            destructive_hint: false,
            idempotent_hint: true,
            open_world_hint: false,
        },
        params: ANALYZE_FILE_PARAMS,
    },
    ToolSpec {
        name: "chronos_query_hotspots",
        description: "Query the 5D Code Graph for the top N performance bottlenecks and hot-path functions using live telemetry or PageRank + O(N^2) loop fallback. Use when profiling slow paths, auditing algorithmic complexity, or prioritizing optimization targets.",
        readonly: true,
        annotations: ToolAnnotationsSpec::read_only("Query Performance Hotspots"),
        params: QUERY_HOTSPOTS_PARAMS,
    },
    ToolSpec {
        name: "chronos_blast_radius",
        description: "Analyze the blast-radius (change impact) of modifying a symbol. Returns a risk zone (SAFE/MEDIUM/HIGH/CRITICAL), PageRank centrality, Git co-change partners, 95% confidence interval, coverage completeness, and residual unknowns. Call before editing high-centrality hubs or changing public signatures.",
        readonly: true,
        annotations: ToolAnnotationsSpec::read_only("Analyze Symbol Blast Radius"),
        params: BLAST_RADIUS_PARAMS,
    },
    ToolSpec {
        name: "chronos_mutation_gate",
        description: "Run targeted mutation testing on a file using CHRONOS's Mutation Arena: generates synthetic mutants, selects covering tests via the 5D Code Graph, runs them in parallel sandboxes, and returns the mutation score. Call before merging critical logic changes to verify test strength.",
        readonly: true,
        annotations: ToolAnnotationsSpec {
            title: "Run Mutation Gate",
            read_only_hint: false,
            destructive_hint: false,
            idempotent_hint: true,
            open_world_hint: false,
        },
        params: MUTATION_GATE_PARAMS,
    },
    ToolSpec {
        name: "chronos_contract_status",
        description: "Drain the Semantic Contract Broker's Pre-Tool Execution Gate and return pending breaking-change alerts detected since the last check. Call after modifying public signatures, exports, or HTTP routes to inspect downstream breakage.",
        readonly: true,
        annotations: ToolAnnotationsSpec {
            title: "Drain Contract Alerts",
            read_only_hint: true,
            destructive_hint: false,
            idempotent_hint: false,
            open_world_hint: false,
        },
        params: CONTRACT_STATUS_PARAMS,
    },
    ToolSpec {
        name: "chronos_query_graph",
        description: "Execute a read-only SQLite SQL query against the embedded 5D Code Graph sandbox. Use when structured search or explore is insufficient for custom joins, WITH RECURSIVE call traversals, or FTS5 bm25() queries. Tables: nodes (id, name, qualified_name, kind, file, start_line, end_line, scip_symbol, cognitive_load, cyclomatic, fan_in, fan_out, sloc, loop_depth, transitive_loop_depth, linear_scan_in_loop, alloc_in_loop, is_recursive, exec_time_p99, cpu_percent, is_hot_path, is_bottleneck), edges (from_id, to_id, kind, provenance, call_site_line, call_loop_depth), file_hashes, co_changes, schema_meta, and fts_nodes.",
        readonly: true,
        annotations: ToolAnnotationsSpec::read_only("Query 5D Graph (Read-Only SQLite SQL)"),
        params: QUERY_GRAPH_PARAMS,
    },
    ToolSpec {
        name: "chronos_search_graph",
        description: "Search the 5D Code Graph using BM25 ranked identifier tokenization (camelCase/snake_case), regex matching, degree filters, and nested-loop complexity filters. Use when locating symbols by name pattern, fan-in/fan-out bounds, or loop hotspots without reading full files.",
        readonly: true,
        annotations: ToolAnnotationsSpec::read_only("Search 5D Code Graph"),
        params: SEARCH_GRAPH_PARAMS,
    },
    ToolSpec {
        name: "chronos_get_snippet",
        description: "Read the verbatim source code (start_line..=end_line) of a function or class from disk along with its callers, callees, covering tests, PageRank, and AST complexity metrics. Use when inspecting one known symbol's implementation without loading the entire file.",
        readonly: true,
        annotations: ToolAnnotationsSpec::read_only("Read Verbatim Symbol Snippet"),
        params: GET_SNIPPET_PARAMS,
    },
    ToolSpec {
        name: "chronos_get_architecture",
        description: "Get a high-level architecture overview: community clusters (Label Propagation + cohesion score), language breakdown, entry points, top PageRank hubs, and hidden O(N^2) hotspots. Use when onboarding to an unfamiliar codebase or planning module boundaries.",
        readonly: true,
        annotations: ToolAnnotationsSpec::read_only("Get Architecture Overview"),
        params: GET_ARCHITECTURE_PARAMS,
    },
    ToolSpec {
        name: "chronos_hydrate_telemetry",
        description: "Hydrate the 4th Dimension (runtime telemetry) of the ChronosGraph from an offline profiler artifact (V8 .cpuprofile JSON, Speedscope/py-spy JSON, Folded Stack Flamegraph text, or OpenTelemetry OTLP trace JSON). Call before querying hotspots when live profiler traces are available.",
        readonly: true,
        annotations: ToolAnnotationsSpec {
            title: "Hydrate Runtime Telemetry",
            read_only_hint: false,
            destructive_hint: false,
            idempotent_hint: true,
            open_world_hint: false,
        },
        params: HYDRATE_TELEMETRY_PARAMS,
    },
    ToolSpec {
        name: "chronos_generate_agents_md",
        description: "Synthesize live, data-driven context rules, skills, and MCP configs from the 5D Code Graph (AGENTS.md, CLAUDE.md, GEMINI.md, SKILL.md, .cursor/rules/chronos-5d.mdc) for multi-agent clients. Use when initializing a repository or refreshing agent context after structural changes.",
        readonly: true,
        annotations: ToolAnnotationsSpec {
            title: "Generate Agent Context & Rules",
            read_only_hint: false,
            destructive_hint: false,
            idempotent_hint: true,
            open_world_hint: false,
        },
        params: GENERATE_AGENTS_MD_PARAMS,
    },
    ToolSpec {
        name: "chronos_explore",
        description: "1-Call Subagent Context Engine (<15ms) returning top BM25/regex matching symbols, Class/* outlines, signature-only views (include_body=false), inline blast-radius, read-only Rhai 5D scripts, caller/callee chains, verification surfaces, and 4-angle diagnostics. Use when starting a task to orient quickly in one call.",
        readonly: true,
        annotations: ToolAnnotationsSpec::read_only("Explore Codebase (1-Call Context)"),
        params: EXPLORE_PARAMS,
    },
    ToolSpec {
        name: "chronos_edit_symbol",
        description: "Perform surgical AST-bounded edits (replace_body, insert_before, insert_after) against a fresh disk parse with indentation/CRLF/BOM preservation and a 2-stage Tree-sitter syntax + contract blast-radius gate. Use when modifying a single symbol body safely without fragile line-number patches.",
        readonly: false,
        annotations: ToolAnnotationsSpec {
            title: "Edit Symbol (AST Gated)",
            read_only_hint: false,
            destructive_hint: true,
            idempotent_hint: false,
            open_world_hint: false,
        },
        params: EDIT_SYMBOL_PARAMS,
    },
    ToolSpec {
        name: "chronos_refactor_symbol",
        description: "Perform graph-edge-verified multi-file refactoring (preview_usages, rename, safe_delete) with syntax validation, atomic rollback, and public/entrypoint/interface-impl delete guards. Call before manual find-and-replace whenever renaming or deleting symbols across files.",
        readonly: false,
        annotations: ToolAnnotationsSpec {
            title: "Refactor Symbol (Edge-Verified)",
            read_only_hint: false,
            destructive_hint: true,
            idempotent_hint: false,
            open_world_hint: false,
        },
        params: REFACTOR_SYMBOL_PARAMS,
    },
];

/// Canonical registry API shared by `chronos-mcp` and `chronos-cli`.
pub struct ToolRegistry;

impl ToolRegistry {
    /// Return tool definitions filtered by `include_write_tools`.
    pub fn specs(include_write_tools: bool) -> Vec<&'static ToolSpec> {
        CANONICAL_TOOLS
            .iter()
            .filter(|t| include_write_tools || t.readonly)
            .collect()
    }

    /// Look up a single tool specification by name.
    pub fn find(name: &str) -> Option<&'static ToolSpec> {
        CANONICAL_TOOLS.iter().find(|t| t.name == name)
    }

    /// Build MCP `tools/list` JSON values.
    pub fn mcp_tools_json(include_write_tools: bool) -> Vec<Value> {
        Self::specs(include_write_tools)
            .into_iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "inputSchema": t.to_mcp_schema(),
                    "annotations": t.mcp_annotations(),
                })
            })
            .collect()
    }

    /// Export schemas in any supported AI SDK / CLI format.
    pub fn export_schema(format: SchemaFormat) -> Result<String> {
        let specs = Self::specs(true);
        match format {
            SchemaFormat::CodexToml => Ok(
                "# ~/.codex/config.toml — OpenAI Codex CLI Configuration for CHRONOS-AGENT\n\
                 [mcp_servers.chronos-agent]\n\
                 command = \"chronos-mcp\"\n\
                 args = [\"--workspace\", \".\"]\n"
                    .to_string(),
            ),
            SchemaFormat::Responses => {
                let mapped: Vec<Value> = specs
                    .into_iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "name": t.name,
                            "description": t.description,
                            "strict": true,
                            "parameters": t.to_strict_openai_schema(),
                        })
                    })
                    .collect();
                Ok(serde_json::to_string_pretty(&mapped)?)
            }
            SchemaFormat::Anthropic => {
                let mapped: Vec<Value> = specs
                    .into_iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "input_schema": t.to_anthropic_schema(),
                        })
                    })
                    .collect();
                Ok(serde_json::to_string_pretty(&mapped)?)
            }
            SchemaFormat::Gemini => {
                let declarations: Vec<Value> = specs
                    .into_iter()
                    .map(|t| {
                        json!({
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.to_gemini_schema(),
                        })
                    })
                    .collect();
                Ok(serde_json::to_string_pretty(&json!([{
                    "functionDeclarations": declarations
                }]))?)
            }
            SchemaFormat::Mcp => {
                let mapped = Self::mcp_tools_json(true);
                Ok(serde_json::to_string_pretty(&json!({ "tools": mapped }))?)
            }
            SchemaFormat::OpenAi => {
                let mapped: Vec<Value> = specs
                    .into_iter()
                    .map(|t| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": t.name,
                                "description": t.description,
                                "strict": true,
                                "parameters": t.to_strict_openai_schema(),
                            }
                        })
                    })
                    .collect();
                Ok(serde_json::to_string_pretty(&mapped)?)
            }
        }
    }
}

/// Resolve effective `max_answer_chars` from optional tool arguments.
/// Returns `None` if explicitly set to `<= 0` (unlimited).
pub fn resolve_max_answer_chars(arguments: Option<&Value>) -> Option<usize> {
    match arguments
        .and_then(|a| a.get("max_answer_chars"))
        .and_then(|v| v.as_i64())
    {
        Some(n) if n <= 0 => None,
        Some(n) => Some(n as usize),
        None => Some(DEFAULT_MAX_ANSWER_CHARS),
    }
}

/// Truncate text safely on a UTF-8 character boundary within `max_answer_chars` characters,
/// preferring a nearby newline boundary and appending an explicit truncation notice.
pub fn truncate_to_budget(text: &str, max_answer_chars: usize) -> String {
    if max_answer_chars == 0 {
        return text.to_string();
    }
    let total_chars = text.chars().count();
    if total_chars <= max_answer_chars {
        return text.to_string();
    }

    // Reserve room for notice when budget allows so total length stays well-bounded.
    let notice_reserve = if max_answer_chars > 320 { 220 } else { 0 };
    let target_chars = max_answer_chars
        .saturating_sub(notice_reserve)
        .max(16)
        .min(max_answer_chars);

    let mut cutoff_byte = text.len();
    for (idx, (byte_pos, _)) in text.char_indices().enumerate() {
        if idx == target_chars {
            cutoff_byte = byte_pos;
            break;
        }
    }

    // Snap backward to a nearby newline if it preserves >= 75% of kept slice
    if let Some(nl) = text[..cutoff_byte].rfind('\n') {
        if nl * 4 >= cutoff_byte * 3 {
            cutoff_byte = nl;
        }
    }

    let kept = &text[..cutoff_byte];
    let kept_chars = kept.chars().count();
    let notice = format!(
        "\n\n... [TRUNCATED by CHRONOS ToolRegistry: showed {}/{} chars (max_answer_chars={}). Narrow query/file_path or pass higher max_answer_chars.]",
        kept_chars, total_chars, max_answer_chars
    );

    if notice_reserve == 0 && kept_chars + notice.chars().count() > max_answer_chars {
        // Extremely tiny budget: still mark cleanly
        format!("{kept}...")
    } else {
        format!("{kept}{notice}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn prop_keys(schema: &Value) -> BTreeSet<String> {
        schema["properties"]
            .as_object()
            .expect("properties object")
            .keys()
            .cloned()
            .collect()
    }

    #[test]
    fn test_zero_schema_drift_across_mcp_openai_responses_anthropic_and_gemini() {
        let mcp_json: Value =
            serde_json::from_str(&ToolRegistry::export_schema(SchemaFormat::Mcp).unwrap()).unwrap();
        let openai_json: Value =
            serde_json::from_str(&ToolRegistry::export_schema(SchemaFormat::OpenAi).unwrap())
                .unwrap();
        let resp_json: Value =
            serde_json::from_str(&ToolRegistry::export_schema(SchemaFormat::Responses).unwrap())
                .unwrap();
        let anth_json: Value =
            serde_json::from_str(&ToolRegistry::export_schema(SchemaFormat::Anthropic).unwrap())
                .unwrap();
        let gem_json: Value =
            serde_json::from_str(&ToolRegistry::export_schema(SchemaFormat::Gemini).unwrap())
                .unwrap();

        let mcp_tools = mcp_json["tools"].as_array().unwrap();
        let openai_tools = openai_json.as_array().unwrap();
        let resp_tools = resp_json.as_array().unwrap();
        let anth_tools = anth_json.as_array().unwrap();
        let gem_tools = gem_json[0]["functionDeclarations"].as_array().unwrap();

        assert_eq!(mcp_tools.len(), 14);
        assert_eq!(openai_tools.len(), 14);
        assert_eq!(resp_tools.len(), 14);
        assert_eq!(anth_tools.len(), 14);
        assert_eq!(gem_tools.len(), 14);

        // Read-only filtering hides write tools (#13 & #14) cleanly
        assert_eq!(ToolRegistry::specs(false).len(), 12);
        assert_eq!(ToolRegistry::specs(true).len(), 14);

        for i in 0..14 {
            let name = mcp_tools[i]["name"].as_str().unwrap();
            assert_eq!(openai_tools[i]["function"]["name"], name);
            assert_eq!(resp_tools[i]["name"], name);
            assert_eq!(anth_tools[i]["name"], name);
            assert_eq!(gem_tools[i]["name"], name);

            let mcp_keys = prop_keys(&mcp_tools[i]["inputSchema"]);
            assert_eq!(
                prop_keys(&openai_tools[i]["function"]["parameters"]),
                mcp_keys,
                "OpenAI drift for {name}"
            );
            assert_eq!(
                prop_keys(&resp_tools[i]["parameters"]),
                mcp_keys,
                "Responses drift for {name}"
            );
            assert_eq!(
                prop_keys(&anth_tools[i]["input_schema"]),
                mcp_keys,
                "Anthropic drift for {name}"
            );
            assert_eq!(
                prop_keys(&gem_tools[i]["parameters"]),
                mcp_keys,
                "Gemini drift for {name}"
            );

            // OpenAI strict invariant: every property must appear in required
            let strict_req: BTreeSet<String> = openai_tools[i]["function"]["parameters"]
                ["required"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert_eq!(
                strict_req, mcp_keys,
                "OpenAI strict required mismatch for {name}"
            );
        }

        // BUG-04 explicit regression checks
        let search = ToolRegistry::find("chronos_search_graph")
            .unwrap()
            .to_strict_openai_schema();
        assert!(
            search["properties"].get("offset").is_some(),
            "BUG-04: offset must exist in strict schema"
        );
        let agents_md = ToolRegistry::find("chronos_generate_agents_md")
            .unwrap()
            .to_strict_openai_schema();
        assert_eq!(
            agents_md["properties"]["output_path"]["type"],
            json!(["string", "null"])
        );

        // v1.8.1 MCP annotations + 5D consistency checks
        for t in mcp_tools {
            let name = t["name"].as_str().unwrap();
            let desc = t["description"].as_str().unwrap();
            assert!(
                !desc.contains("4D"),
                "stale 4D reference in description for {name}"
            );
            let ann = t["annotations"]
                .as_object()
                .expect("annotations present on MCP tool");
            assert!(ann.contains_key("title"));
            assert!(ann.contains_key("readOnlyHint"));
            assert!(ann.contains_key("destructiveHint"));
            assert!(ann.contains_key("idempotentHint"));
            assert!(ann.contains_key("openWorldHint"));
        }
        assert!(ToolRegistry::find("chronos_explore")
            .unwrap()
            .annotations
            .read_only_hint);
        assert!(ToolRegistry::find("chronos_edit_symbol")
            .unwrap()
            .annotations
            .destructive_hint);
    }

    #[test]
    fn test_truncate_to_budget_utf8_safe_and_explicit_notice() {
        let sample = format!("{}\n{}", "á".repeat(500), "b".repeat(500));
        let truncated = truncate_to_budget(&sample, 450);
        assert!(truncated.contains("[TRUNCATED by CHRONOS ToolRegistry"));
        assert!(truncated.chars().count() <= 450);

        let unlimited = resolve_max_answer_chars(Some(&json!({ "max_answer_chars": -1 })));
        assert_eq!(unlimited, None);
        assert_eq!(
            resolve_max_answer_chars(None),
            Some(DEFAULT_MAX_ANSWER_CHARS)
        );
    }
}

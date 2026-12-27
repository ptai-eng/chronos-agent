//! Canonical parameter specifications for the 15 CHRONOS MCP tools.
//!
//! Extracted from `registry.rs` per ADR-005 (`< 800` LOC cap).

use super::{DefaultVal, ParamSpec, DEFAULT_MAX_ANSWER_CHARS};

pub(super) const MAX_ANSWER_CHARS_PARAM: ParamSpec = ParamSpec {
    name: "max_answer_chars",
    json_type: "integer",
    description: Some(
        "Optional maximum character budget for the response (default: 24000; <= 0 disables truncation)",
    ),
    enum_values: None,
    default_val: Some(DefaultVal::Int(DEFAULT_MAX_ANSWER_CHARS as i64)),
    required_in_mcp: false,
    nullable_in_strict: true,
    item_fields: None,
};

const HOTSPOT_FILTERS: &[&str] = &["bottlenecks", "hot_paths", "high_complexity", "all"];
const DETAIL_MODES: &[&str] = &["summary", "complete"];
const EDIT_OPERATIONS: &[&str] = &["replace_body", "insert_before", "insert_after"];
const REFACTOR_ACTIONS: &[&str] = &["preview_usages", "rename", "safe_delete"];
const AGENT_TARGETS: &[&str] = &[
    "codex",
    "antigravity",
    "claude",
    "opencode",
    "cursor",
    "windsurf",
    "copilot",
    "cline",
    "all",
];

pub(super) const ANALYZE_FILE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_path",
        json_type: "string",
        description: Some("Absolute or workspace-relative path to the source file to analyze"),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const QUERY_HOTSPOTS_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "top_n",
        json_type: "integer",
        description: Some("Number of hotspots to return (default: 10)"),
        enum_values: None,
        default_val: Some(DefaultVal::Int(10)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "filter",
        json_type: "string",
        description: Some("Filter type (default: all)"),
        enum_values: Some(HOTSPOT_FILTERS),
        default_val: Some(DefaultVal::Str("all")),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const BLAST_RADIUS_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "symbol_name",
        json_type: "string",
        description: Some(
            "The function/class/name_path symbol to analyze (e.g. 'getUser', 'OrderService/create')",
        ),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "file_path",
        json_type: "string",
        description: Some("File containing the symbol (helps disambiguate same-name symbols)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "contract_breaking",
        json_type: "boolean",
        description: Some("Set true if this change modifies the public API signature"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "detail",
        json_type: "string",
        description: Some(
            "Output verbosity: 'summary' (compact 30s glance) or 'complete' (writes full HTML dashboard)",
        ),
        enum_values: Some(DETAIL_MODES),
        default_val: Some(DefaultVal::Str("summary")),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const MUTATION_GATE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "file_path",
        json_type: "string",
        description: Some("Path to the source file to mutation-test"),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "test_command",
        json_type: "string",
        description: Some("Test runner command (default: 'npx jest --passWithNoTests')"),
        enum_values: None,
        default_val: Some(DefaultVal::Str("npx jest --passWithNoTests")),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "strict",
        json_type: "boolean",
        description: Some("Use 90% threshold (release gate). Default false = 80% dev gate."),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const CONTRACT_STATUS_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "watch_dir",
        json_type: "string",
        description: Some("Directory to index for contract changes (optional)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const QUERY_GRAPH_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "query",
        json_type: "string",
        description: Some("Read-only SQLite SQL (SELECT or WITH RECURSIVE ... SELECT). Examples: \"SELECT name, file, transitive_loop_depth FROM nodes WHERE transitive_loop_depth >= 2 ORDER BY transitive_loop_depth DESC\" or \"SELECT n.name, bm25(fts_nodes) AS rank FROM fts_nodes JOIN nodes n ON n.seq = fts_nodes.rowid WHERE fts_nodes MATCH 'auth' ORDER BY rank LIMIT 20\""),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "max_rows",
        json_type: "integer",
        description: Some("Maximum rows to return (default: 200, ceiling: 2000)"),
        enum_values: None,
        default_val: Some(DefaultVal::Int(200)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const SEARCH_GRAPH_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "query",
        json_type: "string",
        description: Some(
            "Natural-language or keyword query ranked by BM25 + structural boost + PageRank",
        ),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "name_pattern",
        json_type: "string",
        description: Some("Regex pattern to match symbol name or qualified_name"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "file_pattern",
        json_type: "string",
        description: Some("Substring or regex filter on file path"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "kind",
        json_type: "string",
        description: Some("Filter by node kind: Function | Class | ApiRoute | TestCase"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "min_degree",
        json_type: "integer",
        description: Some("Minimum total degree (fan_in + fan_out)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "min_loop_depth",
        json_type: "integer",
        description: Some("Minimum interprocedural nested loop depth (transitive_loop_depth)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "limit",
        json_type: "integer",
        description: Some("Maximum results to return (default: 50)"),
        enum_values: None,
        default_val: Some(DefaultVal::Int(50)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "offset",
        json_type: "integer",
        description: Some("Pagination offset (default: 0)"),
        enum_values: None,
        default_val: Some(DefaultVal::Int(0)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const GET_SNIPPET_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "symbol_name",
        json_type: "string",
        description: Some("Function, method, class name, or 'Class/method' name_path to retrieve"),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "file_path",
        json_type: "string",
        description: Some("Optional file path filter to disambiguate same-name symbols"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const GET_ARCHITECTURE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "path",
        json_type: "string",
        description: Some("Optional directory prefix to scope architecture analysis"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "auto_index",
        json_type: "boolean",
        description: Some("Automatically scan and incrementally index workspace files (default: true)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(true)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const HYDRATE_TELEMETRY_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "profile_path",
        json_type: "string",
        description: Some(
            "Path to the offline profile file (.cpuprofile, .speedscope.json, .folded, .otlp.json)",
        ),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "profile_content",
        json_type: "string",
        description: Some("Optional inline profile content string (alternative to profile_path)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const GENERATE_AGENTS_MD_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "target",
        json_type: "string",
        description: Some("Target AI CLI/IDE ecosystem: codex | antigravity | claude | opencode | cursor | windsurf | copilot | cline | all (default: 'codex')"),
        enum_values: Some(AGENT_TARGETS),
        default_val: Some(DefaultVal::Str("codex")),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "project_name",
        json_type: "string",
        description: Some("Optional project title override for the synthesized header"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "write_to_disk",
        json_type: "boolean",
        description: Some("If true, writes the synthesized file(s) directly into the workspace (default: false)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "scaffold_configs",
        json_type: "boolean",
        description: Some("If true (with write_to_disk=true), also scaffolds native MCP configs, skills, and slash commands for the target client"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "with_hooks",
        json_type: "boolean",
        description: Some("If true (with write_to_disk=true), also scaffolds <20ms lifecycle hook configs (.agents/hooks.json, .claude/settings.json)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "output_path",
        json_type: "string",
        description: Some("Optional relative workspace path override when writing a single context file"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "auto_index",
        json_type: "boolean",
        description: Some("Automatically scan and incrementally index workspace files first (default: true)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(true)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const EXPLORE_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "query",
        json_type: "string",
        description: Some("Natural-language question, symbol name, 'Class/method' or 'Class/*' wildcard name_path, or regex pattern to explore"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "queries",
        json_type: "array",
        description: Some("Optional batch list of symbol names or 'Class/*' paths to explore in a single round-trip"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "file_filter",
        json_type: "string",
        description: Some("Optional file path substring or regex filter"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "max_symbols",
        json_type: "integer",
        description: Some("Maximum number of symbol bundles to return (default: 3, ceiling: 20)"),
        enum_values: None,
        default_val: Some(DefaultVal::Int(3)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "include_body",
        json_type: "boolean",
        description: Some("When false, returns only signature + line/byte spans without full source body to save tokens (default: true)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(true)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "depth",
        json_type: "integer",
        description: Some("Class/module outline expansion depth (default: 1; >1 expands child methods for matched classes)"),
        enum_values: None,
        default_val: Some(DefaultVal::Int(1)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "include_blast_radius",
        json_type: "boolean",
        description: Some("When true, attaches compact inline RiskZone + caller counts per explored symbol (default: false)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "script",
        json_type: "string",
        description: Some("Optional bounded ReadOnly Rhai 5D graph query script (no write functions available in MCP profile)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "auto_index",
        json_type: "boolean",
        description: Some("Automatically scan and incrementally index workspace on cold start (default: true)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(true)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const EDIT_SYMBOL_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "symbol",
        json_type: "string",
        description: Some("Target symbol name or 'Class/method' path to edit (resolved via fresh disk AST parse)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "file",
        json_type: "string",
        description: Some("Relative or absolute path within workspace to the target source file"),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "operation",
        json_type: "string",
        description: Some("Edit operation: replace_body | insert_before | insert_after"),
        enum_values: Some(EDIT_OPERATIONS),
        default_val: Some(DefaultVal::Str("replace_body")),
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "new_code",
        json_type: "string",
        description: Some("Replacement or inserted code block (indentation and CRLF/LF + BOM are auto-preserved)"),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "dry_run",
        json_type: "boolean",
        description: Some("Validate syntax and contract impact without modifying disk (default: false)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "force",
        json_type: "boolean",
        description: Some("Override Stage 2 contract blast-radius block when changing a signature with callers (default: false)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

pub(super) const REFACTOR_SYMBOL_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "symbol",
        json_type: "string",
        description: Some("Target symbol name or 'Class/method' path to analyze, rename, or safely delete"),
        enum_values: None,
        default_val: None,
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "action",
        json_type: "string",
        description: Some("Refactoring action: preview_usages | rename | safe_delete"),
        enum_values: Some(REFACTOR_ACTIONS),
        default_val: Some(DefaultVal::Str("preview_usages")),
        required_in_mcp: true,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "new_name",
        json_type: "string",
        description: Some("New identifier name (required when action == 'rename')"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "file",
        json_type: "string",
        description: Some("Optional defining source file path for symbol disambiguation"),
        enum_values: None,
        default_val: None,
        required_in_mcp: false,
        nullable_in_strict: true,
        item_fields: None,
    },
    ParamSpec {
        name: "dry_run",
        json_type: "boolean",
        description: Some("Preview multi-file diff and candidate sites without writing disk (default: false)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "force",
        json_type: "boolean",
        description: Some("Override ambiguity/homonym or dependent guards when applying rename/safe_delete (default: false)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    ParamSpec {
        name: "use_lsp",
        json_type: "boolean",
        description: Some("Opt-in hybrid compiler LSP reference resolution to disambiguate candidate_sites; falls back cleanly to AST if unavailable (default: false)"),
        enum_values: None,
        default_val: Some(DefaultVal::Bool(false)),
        required_in_mcp: false,
        nullable_in_strict: false,
        item_fields: None,
    },
    MAX_ANSWER_CHARS_PARAM,
];

const PLAN_OPERATIONS: &[&str] = &[
    "replace_body",
    "insert_before",
    "insert_after",
    "delete_symbol",
    "create_file",
];
const QUALITY_GATE_MODES: &[&str] = &["standard", "strict", "advisory"];

pub(super) const APPLY_PLAN_EDIT_FIELDS: &[ParamSpec] = &[
    ParamSpec {
        name: "file",
        json_type: "string",
        description: Some("Workspace-relative or absolute path for the target file"),
        required_in_mcp: true,
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "operation",
        json_type: "string",
        description: Some(
            "Edit operation: replace_body | insert_before | insert_after | delete_symbol | create_file",
        ),
        enum_values: Some(PLAN_OPERATIONS),
        required_in_mcp: true,
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "symbol",
        json_type: "string",
        description: Some("Target symbol name or 'Class/method' path (omit for create_file)"),
        nullable_in_strict: true,
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "new_code",
        json_type: "string",
        description: Some("Replacement, inserted, or new file content (omit for delete_symbol)"),
        nullable_in_strict: true,
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "verify_hash",
        json_type: "string",
        description: Some(
            "Optional optimistic concurrency hash (sym:xxh64:<16-hex>, file:xxh64:<16-hex>, or bare 16-hex)",
        ),
        nullable_in_strict: true,
        ..ParamSpec::SCALAR
    },
];

pub(super) const APPLY_PLAN_PARAMS: &[ParamSpec] = &[
    ParamSpec {
        name: "operations",
        json_type: "array",
        description: Some(
            "Ordered list of symbolic edit operations (max 64 ops, 32 files, 256 KiB/op, 1 MiB total)",
        ),
        required_in_mcp: true,
        item_fields: Some(APPLY_PLAN_EDIT_FIELDS),
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "plan_id",
        json_type: "string",
        description: Some("Optional caller-supplied identifier echoed in the response envelope"),
        nullable_in_strict: true,
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "dry_run",
        json_type: "boolean",
        description: Some(
            "Preview diffs and quality delta without writing disk (default: true; set false to commit)",
        ),
        default_val: Some(DefaultVal::Bool(true)),
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "quality_gate",
        json_type: "string",
        description: Some(
            "Post-edit quality delta mode: standard | strict | advisory (default: standard)",
        ),
        enum_values: Some(QUALITY_GATE_MODES),
        default_val: Some(DefaultVal::Str("standard")),
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "force",
        json_type: "boolean",
        description: Some(
            "Override bypassable contract/complexity/orphan blocks; syntax errors remain unbypassable (default: false)",
        ),
        default_val: Some(DefaultVal::Bool(false)),
        ..ParamSpec::SCALAR
    },
    ParamSpec {
        name: "detail",
        json_type: "string",
        description: Some("Output verbosity: 'summary' (default) or 'complete'"),
        enum_values: Some(DETAIL_MODES),
        default_val: Some(DefaultVal::Str("summary")),
        ..ParamSpec::SCALAR
    },
    MAX_ANSWER_CHARS_PARAM,
];

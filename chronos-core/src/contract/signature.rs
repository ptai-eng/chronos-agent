//! # Polyglot Contract Signature Extractor & Differ
//! Extracts normalized function, method, class, type-definition, and API route
//! signatures across all 7 languages from Tree-sitter CST declaration fields
//! (never `.find('{')` or `.find("=>")` slicing).

use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::edit::{classify_visibility_export, SymbolVisibility};
use crate::ast::ts_parser::ParsedModule;
use crate::graph::schema::{ChronosNode, NodeId, NodeKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use tree_sitter::{Node as TsNode, Parser, Tree};
use xxhash_rust::xxh64::xxh64;

fn default_node_id() -> NodeId { NodeId(String::new()) }
fn default_function_kind() -> NodeKind { NodeKind::Function }

/// The public interface fingerprint of a module (7-language AST-backed).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModuleSignature {
    pub file_path: String,
    /// Hash of the exported public interface (`is_exported == true` + API routes).
    pub interface_hash: u64,
    /// Callable/class/type-definition signatures keyed by canonical `NodeId.0`.
    pub exports: HashMap<String, FunctionSignature>,
    /// API routes exposed by this module.
    pub api_routes: Vec<RouteSignature>,
}

/// A single symbol's normalized contract signature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FunctionSignature {
    pub name: String,
    #[serde(default)]
    pub qualified_name: String,
    #[serde(default = "default_node_id")]
    pub node_id: NodeId,
    #[serde(default = "default_function_kind")]
    pub kind: NodeKind,
    pub signature_text: String,
    pub signature_hash: u64,
    pub is_async: bool,
    pub is_exported: bool,
    #[serde(default)]
    pub is_crate_internal: bool,
}

/// An API route signature.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteSignature {
    pub method: String,
    pub path: String,
    pub handler_name: Option<String>,
}

/// Detailed contract diff classification (consolidated from removed `ast::diff`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContractChangeKind {
    FunctionSignatureChanged { function_name: String, old_signature: String, new_signature: String },
    FunctionAdded { function_name: String },
    FunctionRemoved { function_name: String },
    ApiRouteChanged { old_route: String, new_route: String },
    ApiRouteAdded { route: String },
    ApiRouteRemoved { route: String },
    InternalChange { description: String },
}

impl ContractChangeKind {
    pub fn is_contract_breaking(&self) -> bool {
        !matches!(self, ContractChangeKind::InternalChange { .. })
    }

    pub fn description(&self) -> String {
        match self {
            ContractChangeKind::FunctionSignatureChanged { function_name, old_signature, new_signature } =>
                format!("⚠️ CONTRACT MUTATION: `{function_name}` signature changed\n  Before: {old_signature}\n  After:  {new_signature}"),
            ContractChangeKind::FunctionAdded { function_name } => format!("✨ New symbol added to public interface: `{function_name}`"),
            ContractChangeKind::FunctionRemoved { function_name } => format!("🗑️ BREAKING: Symbol `{function_name}` removed from public interface"),
            ContractChangeKind::ApiRouteChanged { old_route, new_route } => format!("🌐 API ROUTE CHANGED: `{old_route}` → `{new_route}`"),
            ContractChangeKind::ApiRouteAdded { route } => format!("✨ New API route: `{route}`"),
            ContractChangeKind::ApiRouteRemoved { route } => format!("🗑️ BREAKING: API route `{route}` removed"),
            ContractChangeKind::InternalChange { description } => format!("📝 Internal change: {description}"),
        }
    }
}

/// Consolidated module diff between two source snapshots.
#[derive(Debug, Serialize, Deserialize)]
pub struct ModuleDiff {
    pub file_path: String,
    pub changes: Vec<ContractChangeKind>,
    pub has_contract_changes: bool,
    pub has_breaking_changes: bool,
}

impl ModuleDiff {
    pub fn new(file_path: impl Into<String>) -> Self {
        Self { file_path: file_path.into(), changes: vec![], has_contract_changes: false, has_breaking_changes: false }
    }

    pub fn add_change(&mut self, change: ContractChangeKind) {
        if change.is_contract_breaking() { self.has_contract_changes = true; }
        if matches!(
            &change,
            ContractChangeKind::FunctionRemoved { .. }
                | ContractChangeKind::ApiRouteRemoved { .. }
                | ContractChangeKind::FunctionSignatureChanged { .. }
                | ContractChangeKind::ApiRouteChanged { .. }
        ) {
            self.has_breaking_changes = true;
        }
        self.changes.push(change);
    }

    pub fn agent_notification(&self) -> Option<String> {
        if !self.has_contract_changes { return None; }
        let items: Vec<String> = self.changes.iter().filter(|c| c.is_contract_breaking()).map(|c| c.description()).collect();
        Some(format!(
            "🚨 CHRONOS CONTRACT ALERT — {}\n{}\n\nAction required: Update your code to match the new contract before proceeding.",
            self.file_path, items.join("\n")
        ))
    }
}

/// Extract a normalized single-line contract header using Tree-sitter declaration fields.
pub fn extract_header_signature(node: &ChronosNode, source: &str) -> String {
    if let Some(ref existing) = node.contract_signature {
        if !existing.is_empty() && !existing.starts_with("ROUTE::") {
            return collapse_ws(existing);
        }
    }
    if let Some(tree) = parse_cst(&node.location.file, source) {
        if let Some(decl) = find_decl_node(tree.root_node(), node, source.as_bytes()) {
            return extract_header_from_ts_node(decl, source);
        }
    }
    extract_header_balanced(node_source_slice(node, source))
}

fn parse_cst(file_path: &Path, source: &str) -> Option<Tree> {
    if source.is_empty() { return None; }
    let lang = LanguageDispatcher::language_for_path(file_path).ok()?;
    let mut parser = Parser::new();
    parser.set_language(&lang).ok()?;
    parser.parse(source, None)
}

fn node_source_slice<'a>(node: &ChronosNode, source: &'a str) -> &'a str {
    if node.location.end_byte > node.location.start_byte && node.location.end_byte <= source.len() {
        &source[node.location.start_byte..node.location.end_byte]
    } else {
        source
    }
}

fn is_declaration_cst_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_item" | "function_signature_item" | "struct_item" | "enum_item" | "trait_item" | "type_item"
            | "function_declaration" | "generator_function_declaration" | "method_definition"
            | "arrow_function" | "function_expression" | "variable_declarator"
            | "class_declaration" | "abstract_class_declaration" | "interface_declaration" | "type_alias_declaration"
            | "function_definition" | "class_definition" | "method_declaration" | "constructor_declaration"
            | "record_declaration" | "type_spec" | "type_declaration" | "class_specifier" | "struct_specifier"
            | "call_expression" | "decorator" | "attribute_item" | "marker_annotation" | "annotation"
    )
}

fn find_decl_node<'a>(root: TsNode<'a>, target: &ChronosNode, bytes: &[u8]) -> Option<TsNode<'a>> {
    let has_bytes = target.location.end_byte > target.location.start_byte && target.location.end_byte <= bytes.len();
    let leaf = target.name.rsplit(['.', '/', ':']).next().unwrap_or(&target.name);
    let mut stack = vec![root];
    let mut best: Option<(u8, TsNode<'a>)> = None;
    while let Some(n) = stack.pop() {
        let score = if has_bytes && n.start_byte() == target.location.start_byte && n.end_byte() == target.location.end_byte {
            if is_declaration_cst_kind(n.kind()) { 3 } else { 1 }
        } else if !has_bytes
            && n.start_position().row + 1 == target.location.start_line
            && is_declaration_cst_kind(n.kind())
            && n.child_by_field_name("name").and_then(|nm| nm.utf8_text(bytes).ok()).is_some_and(|nm| nm == target.name || nm == leaf)
        {
            2
        } else {
            0
        };
        if score > 0 && best.is_none_or(|(b, _)| score > b) {
            best = Some((score, n));
            if score == 3 { break; }
        }
        let mut cursor = n.walk();
        for child in n.children(&mut cursor) {
            if !has_bytes || (child.start_byte() <= target.location.start_byte && child.end_byte() >= target.location.end_byte) {
                stack.push(child);
            }
        }
    }
    best.map(|(_, n)| n)
}

fn extract_header_from_ts_node(decl: TsNode<'_>, source: &str) -> String {
    let bytes = source.as_bytes();
    let text = |n: TsNode<'_>| n.utf8_text(bytes).unwrap_or("").trim();
    let field_txt = |n: TsNode<'_>, f: &str| n.child_by_field_name(f).map(text).unwrap_or("");
    let kind = decl.kind();

    if kind == "variable_declarator" {
        if let Some(val) = decl.child_by_field_name("value").filter(|v| matches!(v.kind(), "arrow_function" | "function_expression")) {
            let pfx = if has_ts_export(decl) { "export const " } else { "const " };
            return collapse_ws(&format!("{pfx}{} = {}", field_txt(decl, "name"), format_js_callable_fields(val, bytes, false)));
        }
    }
    if matches!(kind, "function_declaration" | "generator_function_declaration" | "method_definition") && !text(decl).starts_with("func ") {
        return format_js_callable_fields(decl, bytes, has_ts_export(decl));
    }
    if matches!(kind, "arrow_function" | "function_expression") {
        let mut pfx = String::new();
        if let Some(vd) = decl.parent().filter(|p| p.kind() == "variable_declarator") {
            if has_ts_export(vd) { pfx.push_str("export "); }
            if let Some(nm) = vd.child_by_field_name("name") { pfx.push_str(&format!("const {} = ", text(nm))); }
        }
        return collapse_ws(&format!("{pfx}{}", format_js_callable_fields(decl, bytes, false)));
    }
    if matches!(kind, "function_item" | "function_signature_item") {
        let mut parts = Vec::new();
        let mut cur = decl.walk();
        for ch in decl.children(&mut cur) {
            if matches!(ch.kind(), "visibility_modifier" | "function_modifiers") { parts.push(text(ch).to_string()); }
        }
        parts.push("fn".to_string());
        parts.push(format!("{}{}{}", field_txt(decl, "name"), field_txt(decl, "type_parameters"), field_txt(decl, "parameters")));
        if let Some(ret) = decl.child_by_field_name("return_type") { parts.push(format!("-> {}", text(ret))); }
        let mut wc = decl.walk();
        for ch in decl.children(&mut wc) {
            if ch.kind() == "where_clause" { parts.push(text(ch).to_string()); }
        }
        return collapse_ws(&parts.join(" "));
    }
    if kind == "function_definition" && (text(decl).starts_with("def ") || text(decl).starts_with("async def ")) {
        let mut cur = decl.walk();
        let async_kw = if decl.children(&mut cur).any(|c| c.kind() == "async") { "async " } else { "" };
        let ret = decl.child_by_field_name("return_type").map(|r| format!(" -> {}", text(r))).unwrap_or_default();
        return collapse_ws(&format!("{async_kw}def {}{}{}{ret}", field_txt(decl, "name"), field_txt(decl, "type_parameters"), field_txt(decl, "parameters")));
    }
    if (kind == "function_declaration" && text(decl).starts_with("func "))
        || (kind == "method_declaration" && decl.child_by_field_name("receiver").is_some())
    {
        let recv = decl.child_by_field_name("receiver").map(|r| format!("{} ", text(r))).unwrap_or_default();
        let res = decl.child_by_field_name("result").map(|r| format!(" {}", text(r))).unwrap_or_default();
        return collapse_ws(&format!("func {recv}{}{}{}{res}", field_txt(decl, "name"), field_txt(decl, "type_parameters"), field_txt(decl, "parameters")));
    }
    if matches!(kind, "interface_declaration" | "type_alias_declaration" | "type_item") {
        let pfx = if has_ts_export(decl) { "export " } else { "" };
        return collapse_ws(&format!("{pfx}{}", text(decl)));
    }
    if let Some(body) = decl.child_by_field_name("body") {
        if body.start_byte() > decl.start_byte() && body.start_byte() <= bytes.len() {
            let pfx = if has_ts_export(decl) { "export " } else { "" };
            let head = source[decl.start_byte()..body.start_byte()].trim().trim_end_matches([':', '=', ';']);
            return collapse_ws(&format!("{pfx}{head}"));
        }
    }
    collapse_ws(text(decl))
}

fn format_js_callable_fields(decl: TsNode<'_>, bytes: &[u8], exported: bool) -> String {
    let text = |n: TsNode<'_>| n.utf8_text(bytes).unwrap_or("").trim();
    let mut parts = Vec::new();
    if exported { parts.push("export".to_string()); }
    let mut cur = decl.walk();
    for ch in decl.children(&mut cur) {
        if matches!(ch.kind(), "accessibility_modifier" | "static" | "async" | "override_modifier") {
            parts.push(text(ch).to_string());
        }
    }
    if matches!(decl.kind(), "function_declaration" | "generator_function_declaration") {
        parts.push("function".to_string());
    }
    let mut sig = decl.child_by_field_name("name").map(|n| text(n).to_string()).unwrap_or_default();
    if let Some(tp) = decl.child_by_field_name("type_parameters") { sig.push_str(text(tp)); }
    if let Some(p) = decl.child_by_field_name("parameters") { sig.push_str(text(p)); }
    else if let Some(p) = decl.child_by_field_name("parameter") { sig.push_str(&format!("({})", text(p))); }
    if !sig.is_empty() { parts.push(sig); }
    if let Some(ret) = decl.child_by_field_name("return_type") { parts.push(text(ret).to_string()); }
    collapse_ws(&parts.join(" "))
}

/// Delimiter-balanced fallback header extractor used only when no Tree-sitter grammar applies.
fn extract_header_balanced(text: &str) -> String {
    let trimmed = text.trim();
    let (mut paren, mut angle, mut bracket, mut end) = (0usize, 0usize, 0usize, trimmed.len());
    for (i, &b) in trimmed.as_bytes().iter().enumerate() {
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'<' => angle += 1,
            b'>' => angle = angle.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' if paren == 0 && angle == 0 && bracket == 0 && i > 0 => { end = i; break; }
            b'\n' if paren == 0 && bracket == 0 && trimmed.starts_with("def ") => { end = i; break; }
            _ => {}
        }
    }
    collapse_ws(trimmed[..end].trim().trim_end_matches(':'))
}

fn collapse_ws(s: &str) -> String { s.split_whitespace().collect::<Vec<_>>().join(" ") }

fn has_ts_export(decl: TsNode<'_>) -> bool {
    let Some(p) = decl.parent() else { return false };
    p.kind() == "export_statement"
        || (matches!(p.kind(), "lexical_declaration" | "variable_declaration")
            && p.named_child_count() == 1
            && p.parent().is_some_and(|gp| gp.kind() == "export_statement"))
}

fn classify_node_visibility(decl: TsNode<'_>, source: &str, name: &str) -> (bool, bool) {
    let target = if matches!(decl.kind(), "arrow_function" | "function_expression") {
        decl.parent()
            .filter(|p| p.kind() == "variable_declarator")
            .unwrap_or(decl)
    } else {
        decl
    };
    match classify_visibility_export(target, source, name) {
        SymbolVisibility::ExternalPublic => (true, false),
        SymbolVisibility::CrateInternal => (false, true),
        SymbolVisibility::Private => (false, false),
    }
}

fn is_node_async(decl: TsNode<'_>, bytes: &[u8]) -> bool {
    let mut cur = decl.walk();
    let found = decl.children(&mut cur).any(|c| {
        c.kind() == "async" || (c.kind() == "function_modifiers" && c.utf8_text(bytes).is_ok_and(|t| t.split_whitespace().any(|w| w == "async")))
    });
    drop(cur);
    found
}

fn resolve_route_handler_name(route: &ChronosNode, parsed: &ParsedModule, root: Option<TsNode<'_>>, source: &str) -> Option<String> {
    if let Some((_, fn_id)) = parsed.exposes_edges.iter().find(|(from, _)| from == &route.id) {
        if let Some(target) = parsed.functions.iter().find(|f| &f.id == fn_id) { return Some(target.name.clone()); }
    }
    if let Some(cr) = parsed.call_refs.iter().find(|c| c.caller_id.as_ref() == Some(&route.id) && !c.callee_name.starts_with("ROUTE::")) {
        return Some(cr.callee_name.clone());
    }
    let bytes = source.as_bytes();
    let decl = find_decl_node(root?, route, bytes)?;
    match decl.kind() {
        "call_expression" => {
            let args = decl.child_by_field_name("arguments")?;
            let mut cur = args.walk();
            let named: Vec<TsNode<'_>> = args.named_children(&mut cur).collect();
            for arg in named.iter().skip(1).rev() {
                match arg.kind() {
                    "identifier" | "member_expression" | "selector_expression" => {
                        let txt = arg.utf8_text(bytes).unwrap_or("").trim();
                        if !txt.is_empty() { return Some(txt.to_string()); }
                    }
                    "arrow_function" | "function_expression" | "func_literal" => return Some("<anonymous>".to_string()),
                    _ => {}
                }
            }
            None
        }
        "decorator" => decl.parent().filter(|p| p.kind() == "decorated_definition")
            .and_then(|p| p.child_by_field_name("definition")).and_then(|d| d.child_by_field_name("name"))
            .and_then(|n| n.utf8_text(bytes).ok()).map(str::to_string),
        "attribute_item" => {
            let mut sib = decl.next_named_sibling();
            while let Some(s) = sib {
                if s.kind() == "function_item" { return s.child_by_field_name("name").and_then(|n| n.utf8_text(bytes).ok()).map(str::to_string); }
                if s.kind() != "attribute_item" { break; }
                sib = s.next_named_sibling();
            }
            None
        }
        "marker_annotation" | "annotation" => {
            let mut p = decl.parent();
            while let Some(anc) = p {
                if anc.kind() == "method_declaration" { return anc.child_by_field_name("name").and_then(|n| n.utf8_text(bytes).ok()).map(str::to_string); }
                p = anc.parent();
            }
            None
        }
        _ => None,
    }
}

fn extract_extra_type_definitions(root: TsNode<'_>, file_path: &str, source: &str, exports: &mut HashMap<String, FunctionSignature>) {
    let bytes = source.as_bytes();
    let mut existing_classes: BTreeSet<String> = exports.values().filter(|s| s.kind == NodeKind::Class).map(|s| s.name.clone()).collect();
    let mut cur = root.walk();
    for top in root.children(&mut cur) {
        let decl = if top.kind() == "export_statement" { top.child_by_field_name("declaration").unwrap_or(top) } else { top };
        if !matches!(decl.kind(), "interface_declaration" | "type_alias_declaration" | "type_item" | "trait_item") { continue; }
        let Some(name) = decl.child_by_field_name("name").and_then(|n| n.utf8_text(bytes).ok()).map(str::trim).filter(|s| !s.is_empty()) else { continue };
        let id = NodeId::new(file_path, name, &NodeKind::TypeDefinition);
        if exports.contains_key(&id.0) || existing_classes.contains(name) { continue; }
        let header = extract_header_from_ts_node(decl, source);
        let (is_exported, is_crate_internal) = classify_node_visibility(decl, source, name);
        existing_classes.insert(name.to_string());
        exports.insert(id.0.clone(), FunctionSignature {
            name: name.to_string(),
            qualified_name: name.to_string(),
            node_id: id,
            kind: NodeKind::TypeDefinition,
            signature_hash: xxh64(header.as_bytes(), 0),
            signature_text: header,
            is_async: false,
            is_exported,
            is_crate_internal,
        });
    }
}

fn kind_tag(kind: &NodeKind) -> &'static str {
    match kind { NodeKind::Function => "fn", NodeKind::Class => "class", NodeKind::TypeDefinition => "type", NodeKind::ApiRoute => "route", NodeKind::TestCase => "test", NodeKind::File => "file" }
}

impl ModuleSignature {
    /// Extract a polyglot `ModuleSignature` from an already-parsed `ParsedModule` + raw source.
    pub fn from_parsed_module(parsed: &ParsedModule, source: &str) -> Self {
        let (mut exports, mut api_routes) = (HashMap::new(), Vec::new());
        let file_path = parsed.file_path.to_string_lossy().to_string();
        let tree = parse_cst(&parsed.file_path, source);
        let root = tree.as_ref().map(Tree::root_node);

        for node in parsed.functions.iter().chain(parsed.classes.iter()).filter(|n| matches!(n.kind, NodeKind::Function | NodeKind::Class | NodeKind::TypeDefinition)) {
            let decl = root.and_then(|r| find_decl_node(r, node, source.as_bytes()));
            let header = match &node.contract_signature {
                Some(existing) if !existing.is_empty() && !existing.starts_with("ROUTE::") => collapse_ws(existing),
                _ => decl.map(|d| extract_header_from_ts_node(d, source)).unwrap_or_else(|| extract_header_balanced(node_source_slice(node, source))),
            };
            let is_async = decl.is_some_and(|d| is_node_async(d, source.as_bytes()));
            let (is_exported, is_crate_internal) = decl.map(|d| classify_node_visibility(d, source, &node.name)).unwrap_or_else(|| (header.starts_with("pub ") || header.starts_with("export "), header.starts_with("pub(")));
            exports.insert(node.id.0.clone(), FunctionSignature {
                name: node.name.clone(),
                qualified_name: node.qualified_name.clone(),
                node_id: node.id.clone(),
                kind: node.kind.clone(),
                signature_hash: xxh64(header.as_bytes(), 0),
                signature_text: header,
                is_async,
                is_exported,
                is_crate_internal,
            });
        }
        if let Some(r) = root { extract_extra_type_definitions(r, &file_path, source, &mut exports); }

        for route in &parsed.api_routes {
            let mut parts = route.name.splitn(2, ' ');
            let method = parts.next().unwrap_or("ANY").to_uppercase();
            let path = parts.next().map(str::to_string)
                .or_else(|| route.contract_signature.as_deref().and_then(|s| s.strip_prefix("ROUTE::")).map(str::to_string))
                .unwrap_or_else(|| route.name.clone());
            api_routes.push(RouteSignature { method, path, handler_name: resolve_route_handler_name(route, parsed, root, source) });
        }
        // Drop generic `ROUTE <path>` fallback entries when a verb-specific route covers the same path.
        let specific_paths: BTreeSet<String> = api_routes
            .iter()
            .filter(|r| r.method != "ROUTE")
            .map(|r| r.path.clone())
            .collect();
        api_routes.retain(|r| r.method != "ROUTE" || !specific_paths.contains(&r.path));

        let mut sigs: Vec<String> = exports.iter().filter(|(_, s)| s.is_exported).map(|(k, s)| format!("{k}|{}|{}", kind_tag(&s.kind), s.signature_text)).collect();
        sigs.sort();
        let mut routes: Vec<String> = api_routes.iter().map(|r| format!("ROUTE|{} {}", r.method, r.path)).collect();
        routes.sort();
        sigs.extend(routes);
        ModuleSignature { file_path, interface_hash: xxh64(sigs.join("\n").as_bytes(), 0), exports, api_routes }
    }

    pub fn export_by_id(&self, id: &NodeId) -> Option<&FunctionSignature> { self.exports.get(&id.0) }
    pub fn exports_by_id(&self) -> HashMap<NodeId, &FunctionSignature> { self.exports.iter().map(|(k, v)| (NodeId(k.clone()), v)).collect() }
    pub fn find_exports_by_name(&self, name: &str) -> Vec<&FunctionSignature> { self.exports.values().filter(|s| s.name == name).collect() }

    pub fn from_source(file_path: &str, source: &str) -> Self {
        if let Ok(mut dispatcher) = LanguageDispatcher::new() {
            if let Ok(parsed) = dispatcher.parse_source(Path::new(file_path), source) {
                return Self::from_parsed_module(&parsed, source);
            }
        }
        ModuleSignature { file_path: file_path.to_string(), interface_hash: 0, exports: HashMap::new(), api_routes: Vec::new() }
    }

    /// Compare two signatures and return a diff description, or `None` when public interfaces match.
    pub fn diff(&self, new_sig: &ModuleSignature) -> Option<SignatureDiff> {
        if self.interface_hash == new_sig.interface_hash { return None; }
        let mut diff = SignatureDiff {
            file_path: self.file_path.clone(),
            added_exports: vec![], removed_exports: vec![],
            added_export_ids: vec![], removed_export_ids: vec![],
            changed_exports: vec![], added_routes: vec![], removed_routes: vec![],
            is_breaking: false,
        };
        let mut old_keys: Vec<&String> = self.exports.keys().collect();
        old_keys.sort();
        for key in old_keys {
            let old_s = &self.exports[key];
            match new_sig.exports.get(key) {
                Some(new_s) if old_s.is_exported && new_s.is_exported => {
                    if old_s.signature_hash != new_s.signature_hash {
                        diff.changed_exports.push(ExportChange {
                            node_id: old_s.node_id.clone(), name: old_s.name.clone(), qualified_name: old_s.qualified_name.clone(),
                            old_signature: old_s.signature_text.clone(), new_signature: new_s.signature_text.clone(),
                        });
                        diff.is_breaking = true;
                    }
                }
                Some(_) | None if old_s.is_exported => {
                    diff.removed_exports.push(old_s.name.clone());
                    diff.removed_export_ids.push(old_s.node_id.clone());
                    diff.is_breaking = true;
                }
                _ => {}
            }
        }
        let mut new_keys: Vec<&String> = new_sig.exports.keys().collect();
        new_keys.sort();
        for key in new_keys {
            let new_s = &new_sig.exports[key];
            if new_s.is_exported && !self.exports.get(key).is_some_and(|o| o.is_exported) {
                diff.added_exports.push(new_s.name.clone());
                diff.added_export_ids.push(new_s.node_id.clone());
            }
        }
        let old_routes: BTreeSet<String> = self.api_routes.iter().map(|r| format!("{} {}", r.method, r.path)).collect();
        let new_routes: BTreeSet<String> = new_sig.api_routes.iter().map(|r| format!("{} {}", r.method, r.path)).collect();
        for removed in old_routes.difference(&new_routes) { diff.removed_routes.push(removed.clone()); diff.is_breaking = true; }
        for added in new_routes.difference(&old_routes) { diff.added_routes.push(added.clone()); }
        if diff.added_exports.is_empty() && diff.removed_exports.is_empty() && diff.changed_exports.is_empty()
            && diff.added_routes.is_empty() && diff.removed_routes.is_empty() { return None; }
        Some(diff)
    }

    pub fn diff_structured(&self, new_sig: &ModuleSignature) -> ModuleDiff {
        let mut md = ModuleDiff::new(&self.file_path);
        if let Some(d) = self.diff(new_sig) {
            for r in d.removed_exports { md.add_change(ContractChangeKind::FunctionRemoved { function_name: r }); }
            for a in d.added_exports { md.add_change(ContractChangeKind::FunctionAdded { function_name: a }); }
            for ch in d.changed_exports {
                md.add_change(ContractChangeKind::FunctionSignatureChanged {
                    function_name: if ch.qualified_name.is_empty() { ch.name } else { ch.qualified_name },
                    old_signature: ch.old_signature, new_signature: ch.new_signature,
                });
            }
            for rr in d.removed_routes { md.add_change(ContractChangeKind::ApiRouteRemoved { route: rr }); }
            for ar in d.added_routes { md.add_change(ContractChangeKind::ApiRouteAdded { route: ar }); }
        }
        md
    }
}

pub fn compute_module_diff(file_path: &str, old_source: &str, new_source: &str) -> anyhow::Result<ModuleDiff> {
    let mut diff = ModuleSignature::from_source(file_path, old_source).diff_structured(&ModuleSignature::from_source(file_path, new_source));
    if diff.changes.is_empty() && old_source != new_source {
        diff.add_change(ContractChangeKind::InternalChange { description: "Implementation modified, no public interface changes".to_string() });
    }
    Ok(diff)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SignatureDiff {
    pub file_path: String,
    pub added_exports: Vec<String>,
    pub removed_exports: Vec<String>,
    #[serde(default)]
    pub added_export_ids: Vec<NodeId>,
    #[serde(default)]
    pub removed_export_ids: Vec<NodeId>,
    pub changed_exports: Vec<ExportChange>,
    pub added_routes: Vec<String>,
    pub removed_routes: Vec<String>,
    pub is_breaking: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ExportChange {
    #[serde(default = "default_node_id")]
    pub node_id: NodeId,
    pub name: String,
    #[serde(default)]
    pub qualified_name: String,
    pub old_signature: String,
    pub new_signature: String,
}

impl SignatureDiff {
    pub fn agent_notification(&self) -> String {
        let mut lines = vec![
            format!("🚨 CHRONOS CONTRACT ALERT — `{}`", self.file_path),
            if self.is_breaking { "⚠️  BREAKING CHANGES DETECTED — Update your code before proceeding!".to_string() } else { "ℹ️  Non-breaking interface changes:".to_string() },
        ];
        for ch in &self.changed_exports {
            let lbl = if ch.qualified_name.is_empty() { &ch.name } else { &ch.qualified_name };
            lines.push(format!("  • `{lbl}` signature changed:\n    Before: {}\n    After:  {}", ch.old_signature, ch.new_signature));
        }
        for r in &self.removed_exports { lines.push(format!("  • `{r}` REMOVED from public interface")); }
        for a in &self.added_exports { lines.push(format!("  • `{a}` added to public interface")); }
        for r in &self.removed_routes { lines.push(format!("  • API route `{r}` REMOVED")); }
        for a in &self.added_routes { lines.push(format!("  • API route `{a}` added")); }
        lines.push("\n🎯 Action: Update all call sites and re-validate before committing.".to_string());
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V1_SOURCE: &str = "export async function getUser(id: string): Promise<User> { return db.find(id); }\nexport const createUser = async (email: string): Promise<User> => { return db.create({ email }); };\nrouter.get('/users/:id', handler);\nrouter.post('/users', createHandler);\n";
    const V2_BREAKING: &str = "export async function getUser(id: string, tenantId: string): Promise<User> { return db.find(id, tenantId); }\nexport const createUser = async (email: string, role: string): Promise<User> => { return db.create({ email, role }); };\nexport async function deleteUser(id: string): Promise<void> { await db.delete(id); }\nrouter.get('/users/:id', handler);\nrouter.post('/users', createHandler);\n";

    #[test]
    fn test_exports_visibility_routes_and_node_id_keys() {
        let sig = ModuleSignature::from_source("src/user.ts", V1_SOURCE);
        let gu = sig.find_exports_by_name("getUser")[0];
        assert!(gu.is_exported && gu.is_async && sig.export_by_id(&gu.node_id).is_some());
        assert_eq!(sig.find_exports_by_name("createUser").len(), 1);
        assert_eq!(sig.api_routes.len(), 2);
        let get_r = sig.api_routes.iter().find(|r| r.method == "GET" && r.path == "/users/:id").expect("GET route");
        let post_r = sig.api_routes.iter().find(|r| r.method == "POST" && r.path == "/users").expect("POST route");
        assert_eq!(get_r.handler_name.as_deref(), Some("handler"));
        assert_eq!(post_r.handler_name.as_deref(), Some("createHandler"));
    }

    #[test]
    fn test_same_file_method_collisions_and_rust_visibility() {
        let rs = "pub struct Foo;\npub struct Bar;\nimpl Foo { pub fn new(a: i32) -> Self { Self } }\nimpl Bar { pub fn new(a: i32, b: i32) -> Self { Self } }\npub(crate) fn crate_h(x: i32) {}\nfn priv_h(x: i32) {}\n";
        let sig = ModuleSignature::from_source("src/models.rs", rs);
        assert_eq!(sig.find_exports_by_name("new").len(), 2);
        assert!(sig.find_exports_by_name("Foo").iter().any(|s| s.kind == NodeKind::Class));
        let cf = sig.find_exports_by_name("crate_h")[0];
        let pf = sig.find_exports_by_name("priv_h")[0];
        assert!(!cf.is_exported && cf.is_crate_internal && !pf.is_exported && !pf.is_crate_internal);
    }

    #[test]
    fn test_ts_destructured_params_inline_object_return_and_type_definitions() {
        let v1 = "export interface Payload { id: string; }\nexport function render({ id, label }: { id: string; label: string }): { ok: boolean } { return { ok: Boolean(id && label) }; }\n";
        let v2 = "export interface Payload { id: string; extra: number; }\nexport function render({ id, label }: { id: string; label: string }): { ok: boolean; code: number } { return { ok: Boolean(id && label), code: 200 }; }\n";
        let (s1, s2) = (ModuleSignature::from_source("src/view.ts", v1), ModuleSignature::from_source("src/view.ts", v2));
        assert!(s1.find_exports_by_name("render")[0].signature_text.contains("{ ok: boolean }"));
        let diff = s1.diff(&s2).expect("must detect interface + return-type change");
        assert!(diff.is_breaking && diff.changed_exports.iter().any(|c| c.name == "Payload") && diff.changed_exports.iter().any(|c| c.name == "render"));
    }

    #[test]
    fn test_detect_breaking_change_and_internal_edit_silence() {
        let diff = ModuleSignature::from_source("src/user.ts", V1_SOURCE).diff(&ModuleSignature::from_source("src/user.ts", V2_BREAKING)).expect("diff");
        assert!(diff.is_breaking && diff.agent_notification().contains("BREAKING"));
        let rs_same = compute_module_diff("auth.rs", "pub fn verify(t: &str) -> bool { t.len() > 5 }\nfn p(x: i32) {}\n", "pub fn verify(t: &str) -> bool { !t.is_empty() }\nfn p(x: i32, y: i32) {}\n").unwrap();
        assert!(!rs_same.has_breaking_changes);
        assert!(compute_module_diff("orders.py", "def proc(id: int) -> bool:\n    return True\n", "def proc(id: int, strict: bool) -> bool:\n    return strict\n").unwrap().has_breaking_changes);
    }
}

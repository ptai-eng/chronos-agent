//! # Rust AST Parser
//!
//! Uses tree-sitter-rust to extract symbols, rich `CallRef` metadata, nested `use`
//! imports, struct field types, local variable/param types, and test modules.

use crate::ast::complexity::enclosing_loop_depth;
use crate::ast::ts_parser::{CallKind, CallRef, ImportRef, ParsedModule};
use crate::graph::schema::{ChronosNode, NodeId, NodeKind, SourceLocation, StaticHeuristics};
use anyhow::{Context, Result};
use std::path::Path;
use tree_sitter::{Node, Parser};

const SKIPPED_MACROS: &[&str] = &[
    "format", "println", "eprintln", "print", "eprint", "write", "writeln", "vec", "json",
    "matches", "info", "warn", "debug", "error", "trace", "include_str", "include_bytes",
    "concat", "cfg", "panic", "todo", "unimplemented", "unreachable", "bail", "anyhow",
    "format_args", "dbg",
];

pub struct RustParser {
    parser: Parser,
}

impl RustParser {
    pub fn new() -> Result<Self> {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::language())
            .context("Failed to load tree-sitter-rust grammar")?;
        Ok(Self { parser })
    }

    pub fn parse_file(&mut self, path: &Path) -> Result<ParsedModule> {
        let source = std::fs::read_to_string(path)
            .with_context(|| format!("Cannot read Rust file: {:?}", path))?;
        self.parse_str(&source, path)
    }

    pub fn parse_str(&mut self, source: &str, path: &Path) -> Result<ParsedModule> {
        let tree = self
            .parser
            .parse(source, None)
            .context("tree-sitter-rust parse returned None")?;

        let root = tree.root_node();
        let src_bytes = source.as_bytes();
        let mut module = ParsedModule::new(path.to_path_buf());
        module.sloc = source
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with("//")
            })
            .count();

        let mut ctx = RsWalkCtx { src: src_bytes, path, module: &mut module };
        visit_node(root, &mut ctx, false, None);

        let excluded = crate::ast::route_guard::excluded_line_ranges(
            root,
            src_bytes,
            crate::ast::route_guard::SourceLang::Rust,
        );
        crate::ast::polyglot_parser::extract_routes_and_http_calls_from_source(
            path,
            source,
            &excluded,
            &mut module,
        );
        Ok(module)
    }
}

struct RsWalkCtx<'a> {
    src: &'a [u8],
    path: &'a Path,
    module: &'a mut ParsedModule,
}

fn make_node(
    tree_node: Node,
    ctx: &RsWalkCtx<'_>,
    name: &str,
    kind: NodeKind,
    param_count: u32,
) -> (ChronosNode, Option<String>) {
    let stem = ctx.path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let enclosing_impl = find_enclosing_impl_type(tree_node, ctx.src);
    let (id_symbol, qualified_name) = if let Some(ref impl_ty) = enclosing_impl {
        (format!("{impl_ty}::{name}"), format!("{stem}::{impl_ty}::{name}"))
    } else {
        (name.to_string(), format!("{stem}::{name}"))
    };
    let id = NodeId::new(&ctx.path.to_string_lossy(), &id_symbol, &kind);
    let location = SourceLocation::from_ts_node(tree_node, ctx.path);
    let fn_text = tree_node.utf8_text(ctx.src).unwrap_or("");
    let mut cyc = 1u32;
    for kw in &["if ", "else if", "for ", "while ", "loop ", "match ", "&&", "||", "?"] {
        cyc += fn_text.matches(kw).count() as u32;
    }
    let sloc = fn_text
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("//")
        })
        .count() as u32;

    let mut heuristics = StaticHeuristics {
        cyclomatic_complexity: cyc,
        param_count,
        sloc,
        ..StaticHeuristics::default()
    };
    crate::ast::polyglot_parser::populate_ast_complexity_metrics(
        tree_node,
        ctx.src,
        name,
        &mut heuristics,
    );

    let mut node = ChronosNode::new(id, kind, name, qualified_name, location);
    node.heuristics = heuristics;
    (node, enclosing_impl)
}

fn find_enclosing_impl_type(mut node: Node, src: &[u8]) -> Option<String> {
    while let Some(parent) = node.parent() {
        if parent.kind() == "impl_item" {
            if let Some(ty_node) = parent.child_by_field_name("type") {
                if let Some(ident) = extract_rust_type_ident(ty_node, src) {
                    return Some(ident);
                }
            }
        }
        node = parent;
    }
    None
}

fn extract_rust_type_ident(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "type_identifier" | "identifier" | "primitive_type" => node
            .utf8_text(src)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        "scoped_type_identifier" | "scoped_identifier" => node
            .child_by_field_name("name")
            .and_then(|n| n.utf8_text(src).ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        "generic_type" | "reference_type" | "pointer_type" => node
            .child_by_field_name("type")
            .and_then(|inner| extract_rust_type_ident(inner, src)),
        "parenthesized_type" => node
            .named_child(0)
            .and_then(|inner| extract_rust_type_ident(inner, src)),
        _ => {
            let raw = node.utf8_text(src).ok()?;
            let clean = raw
                .trim()
                .trim_start_matches('&')
                .trim()
                .trim_start_matches("mut ")
                .split('<')
                .next()?
                .rsplit("::")
                .next()?
                .trim();
            if clean.is_empty() { None } else { Some(clean.to_string()) }
        }
    }
}

/// Unwrap ONLY transparent deref wrappers (`&T`, `&mut T`, `Box<T>`, `Arc<T>`, `Rc<T>`).
/// Keep containers (`Vec`, `HashMap`, `Option`, `Result`, `Mutex`, `RwLock`, etc.) as their outer type.
fn unwrap_rust_type(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "reference_type" | "pointer_type" => node
            .child_by_field_name("type")
            .and_then(|inner| unwrap_rust_type(inner, src)),
        "parenthesized_type" => node
            .named_child(0)
            .and_then(|inner| unwrap_rust_type(inner, src)),
        "generic_type" => {
            let outer = node
                .child_by_field_name("type")
                .and_then(|t| extract_rust_type_ident(t, src))?;
            if matches!(outer.as_str(), "Box" | "Arc" | "Rc") {
                if let Some(args) = node.child_by_field_name("type_arguments") {
                    let mut cursor = args.walk();
                    for arg in args.named_children(&mut cursor) {
                        if !matches!(arg.kind(), "lifetime" | "lifetime_parameter") {
                            if let Some(inner) = unwrap_rust_type(arg, src) {
                                return Some(inner);
                            }
                        }
                    }
                }
            }
            Some(outer)
        }
        "type_identifier" | "primitive_type" | "scoped_type_identifier" => {
            extract_rust_type_ident(node, src)
        }
        _ => None,
    }
}

fn visit_node(
    node: Node,
    ctx: &mut RsWalkCtx<'_>,
    in_test_mod: bool,
    current_fn: Option<(&str, &NodeId)>,
) {
    let mut next_fn_owned: Option<(String, NodeId)> = None;

    match node.kind() {
        "function_item" => {
            next_fn_owned = extract_function(node, ctx, in_test_mod);
        }
        "struct_item" => {
            extract_struct(node, ctx);
        }
        "use_declaration" => {
            extract_use(node, ctx);
        }
        "let_declaration" => {
            if let Some((_, fn_id)) = current_fn {
                extract_let_type(node, ctx, fn_id);
            }
        }
        "call_expression" => {
            extract_call(node, ctx, current_fn);
        }
        "token_tree" => {
            if let Some(caller) = current_fn {
                extract_macro_token_calls(node, ctx, caller);
            }
        }
        _ => {}
    }

    let next_in_test_mod = in_test_mod || is_test_module(node, ctx.src);
    let active_fn = next_fn_owned
        .as_ref()
        .map(|(n, id)| (n.as_str(), id))
        .or(current_fn);

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        visit_node(child, ctx, next_in_test_mod, active_fn);
    }
}

fn is_test_module(node: Node, src: &[u8]) -> bool {
    if node.kind() != "mod_item" {
        return false;
    }
    has_preceding_attribute(node, src, |attr| attr.contains("cfg(test)"))
}

fn has_test_attribute(node: Node, src: &[u8]) -> bool {
    has_preceding_attribute(node, src, |attr| {
        let compact: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
        compact == "#[test]"
            || compact.starts_with("#[tokio::test")
            || compact.starts_with("#[async_test")
            || compact.starts_with("#[rstest")
            || compact.starts_with("#[test_case")
            || compact.contains("::test]")
            || compact.contains("::test(")
    })
}

fn has_preceding_attribute(node: Node, src: &[u8], pred: impl Fn(&str) -> bool) -> bool {
    let mut prev = node.prev_sibling();
    while let Some(sib) = prev {
        match sib.kind() {
            "attribute_item" => {
                if let Ok(text) = sib.utf8_text(src) {
                    if pred(text) {
                        return true;
                    }
                }
            }
            "line_comment" | "block_comment" => {}
            _ => break,
        }
        prev = sib.prev_sibling();
    }
    false
}

fn extract_function(node: Node, ctx: &mut RsWalkCtx<'_>, in_test_mod: bool) -> Option<(String, NodeId)> {
    let name = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(ctx.src).ok())?
        .to_string();

    let is_test = has_test_attribute(node, ctx.src) || (in_test_mod && name.starts_with("test_"));
    let param_count = node
        .child_by_field_name("parameters")
        .map(|p| p.child_count().saturating_sub(2) as u32)
        .unwrap_or(0);

    let kind = if is_test { NodeKind::TestCase } else { NodeKind::Function };
    let (chronos_node, enclosing_impl) = make_node(node, ctx, &name, kind, param_count);
    let fn_id = chronos_node.id.clone();
    let scope_name = chronos_node.qualified_name.clone();

    if let Some(impl_ty) = enclosing_impl {
        ctx.module.local_types.push((fn_id.clone(), "self".to_string(), impl_ty.clone()));
        ctx.module.local_types.push((fn_id.clone(), "Self".to_string(), impl_ty));
    }
    extract_param_types(node, ctx, &fn_id);

    if is_test {
        ctx.module.test_cases.push(chronos_node);
    } else {
        ctx.module.functions.push(chronos_node);
    }
    Some((scope_name, fn_id))
}

fn extract_param_types(fn_node: Node, ctx: &mut RsWalkCtx<'_>, fn_id: &NodeId) {
    let Some(params) = fn_node.child_by_field_name("parameters") else { return };
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        if param.kind() == "parameter" {
            let Some(pat) = param.child_by_field_name("pattern") else { continue };
            let Some(ty_node) = param.child_by_field_name("type") else { continue };
            if let (Some(var), Some(ty)) = (
                extract_pattern_ident(pat, ctx.src),
                unwrap_rust_type(ty_node, ctx.src),
            ) {
                ctx.module.local_types.push((fn_id.clone(), var, ty));
            }
        }
    }
}

fn extract_pattern_ident(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" => node.utf8_text(src).ok().map(|s| s.trim().to_string()),
        "mut_pattern" => node
            .named_child(0)
            .and_then(|c| extract_pattern_ident(c, src)),
        _ => None,
    }
}

fn extract_let_type(node: Node, ctx: &mut RsWalkCtx<'_>, fn_id: &NodeId) {
    let Some(pat) = node.child_by_field_name("pattern") else { return };
    let Some(var) = extract_pattern_ident(pat, ctx.src) else { return };

    let inferred = node
        .child_by_field_name("type")
        .and_then(|ty| unwrap_rust_type(ty, ctx.src))
        .or_else(|| {
            let val = node.child_by_field_name("value")?;
            let impl_ty = find_enclosing_impl_type(node, ctx.src);
            infer_rust_expr_type(val, ctx.src, impl_ty.as_deref())
        });

    if let Some(ty) = inferred {
        ctx.module.local_types.push((fn_id.clone(), var, ty));
    }
}

fn infer_rust_expr_type(expr: Node, src: &[u8], enclosing_impl: Option<&str>) -> Option<String> {
    match expr.kind() {
        "struct_expression" => {
            let ty = expr
                .child_by_field_name("name")
                .and_then(|n| extract_rust_type_ident(n, src))?;
            resolve_self_type(ty, enclosing_impl)
        }
        "call_expression" => {
            let mut target = expr.child_by_field_name("function")?;
            while target.kind() == "generic_function" {
                target = target.child_by_field_name("function")?;
            }
            if target.kind() != "scoped_identifier" {
                return None;
            }
            let method = target.child_by_field_name("name")?.utf8_text(src).ok()?.trim();
            let path = target.child_by_field_name("path")?;
            let owner = extract_rust_type_ident(path, src)?;

            if matches!(owner.as_str(), "Box" | "Arc" | "Rc") && method == "new" {
                if let Some(first_arg) = expr
                    .child_by_field_name("arguments")
                    .and_then(|args| args.named_child(0))
                {
                    if let Some(inner) = infer_rust_expr_type(first_arg, src, enclosing_impl) {
                        return Some(inner);
                    }
                }
            }
            if method == "new" || method == "default" || method.starts_with("from_") {
                let resolved = resolve_self_type(owner, enclosing_impl)?;
                if resolved.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                    return Some(resolved);
                }
            }
            None
        }
        _ => None,
    }
}

fn resolve_self_type(ty: String, enclosing_impl: Option<&str>) -> Option<String> {
    if ty == "Self" {
        enclosing_impl.map(|s| s.to_string())
    } else {
        Some(ty)
    }
}

fn extract_struct(node: Node, ctx: &mut RsWalkCtx<'_>) {
    let Some(name) = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(ctx.src).ok())
        .map(|s| s.to_string())
    else {
        return;
    };

    if let Some(body) = node.child_by_field_name("body") {
        let mut cursor = body.walk();
        for field in body.named_children(&mut cursor) {
            if field.kind() == "field_declaration" {
                if let (Some(fname), Some(ty_node)) = (
                    field.child_by_field_name("name").and_then(|n| n.utf8_text(ctx.src).ok()),
                    field.child_by_field_name("type"),
                ) {
                    if let Some(ty) = unwrap_rust_type(ty_node, ctx.src) {
                        ctx.module.struct_fields.push((name.clone(), fname.trim().to_string(), ty));
                    }
                }
            }
        }
    }

    let (chronos_node, _) = make_node(node, ctx, &name, NodeKind::Class, 0);
    ctx.module.classes.push(chronos_node);
}

fn extract_use(node: Node, ctx: &mut RsWalkCtx<'_>) {
    let Some(arg) = node.child_by_field_name("argument") else { return };
    let mut entries: Vec<(String, String)> = Vec::new();
    collect_use_tree(arg, ctx.src, "", &mut entries);

    let mut grouped: Vec<(String, Vec<String>)> = Vec::new();
    for (source_mod, sym) in entries {
        if sym.is_empty() {
            continue;
        }
        if let Some((_, names)) = grouped.iter_mut().find(|(m, _)| m == &source_mod) {
            if !names.contains(&sym) {
                names.push(sym);
            }
        } else {
            grouped.push((source_mod, vec![sym]));
        }
    }
    for (source_module, imported_names) in grouped {
        ctx.module.import_refs.push(ImportRef {
            from_file: ctx.path.to_path_buf(),
            imported_names,
            source_module,
            line: node.start_position().row + 1,
        });
    }
}

fn join_rust_path(prefix: &str, seg: &str) -> String {
    let seg = seg.trim();
    if prefix.is_empty() {
        seg.to_string()
    } else if seg.is_empty() {
        prefix.to_string()
    } else {
        format!("{prefix}::{seg}")
    }
}

fn collect_use_tree(node: Node, src: &[u8], prefix: &str, out: &mut Vec<(String, String)>) {
    match node.kind() {
        "identifier" => {
            if let Ok(name) = node.utf8_text(src) {
                let name = name.trim().to_string();
                let source_mod = if prefix.is_empty() { name.clone() } else { prefix.to_string() };
                out.push((source_mod, name));
            }
        }
        "self" => {
            if !prefix.is_empty() {
                let short = prefix.rsplit("::").next().unwrap_or(prefix).to_string();
                out.push((prefix.to_string(), short));
            }
        }
        "scoped_identifier" => {
            let path_text = node
                .child_by_field_name("path")
                .and_then(|p| p.utf8_text(src).ok())
                .unwrap_or("");
            let name_text = node
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(src).ok())
                .unwrap_or("")
                .trim();
            let full_mod = join_rust_path(prefix, path_text);
            if !name_text.is_empty() {
                out.push((full_mod, name_text.to_string()));
            }
        }
        "use_as_clause" => {
            let alias = node
                .child_by_field_name("alias")
                .and_then(|a| a.utf8_text(src).ok())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            if let Some(path_node) = node.child_by_field_name("path") {
                let before = out.len();
                collect_use_tree(path_node, src, prefix, out);
                if !alias.is_empty() {
                    if let Some((mod_path, _)) = out.get(before).cloned() {
                        out.push((mod_path, alias));
                    }
                }
            }
        }
        "use_wildcard" => {
            let mut cursor = node.walk();
            let sub_path = node
                .named_children(&mut cursor)
                .next()
                .and_then(|c| c.utf8_text(src).ok())
                .unwrap_or("");
            let full_mod = join_rust_path(prefix, sub_path);
            out.push((full_mod, "*".to_string()));
        }
        "scoped_use_list" => {
            let path_text = node
                .child_by_field_name("path")
                .and_then(|p| p.utf8_text(src).ok())
                .unwrap_or("");
            let next_prefix = join_rust_path(prefix, path_text);
            if let Some(list) = node.child_by_field_name("list") {
                collect_use_tree(list, src, &next_prefix, out);
            }
        }
        "use_list" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                collect_use_tree(child, src, prefix, out);
            }
        }
        _ => {}
    }
}

fn extract_call(node: Node, ctx: &mut RsWalkCtx<'_>, current_fn: Option<(&str, &NodeId)>) {
    let Some(mut target) = node.child_by_field_name("function") else { return };
    while target.kind() == "generic_function" {
        match target.child_by_field_name("function") {
            Some(inner) => target = inner,
            None => break,
        }
    }

    if matches!(
        target.kind(),
        "index_expression" | "parenthesized_expression" | "call_expression"
    ) {
        ctx.module.unresolved_call_sites += 1;
        return;
    }

    let (callee, qualifier, call_kind, call_site_line) = match target.kind() {
        "field_expression" => {
            let Some(field) = target.child_by_field_name("field") else { return };
            let Ok(callee_txt) = field.utf8_text(ctx.src) else { return };
            let qual = target
                .child_by_field_name("value")
                .and_then(|v| extract_rust_receiver(v, ctx.src));
            (
                callee_txt.trim().to_string(),
                qual,
                CallKind::Method,
                field.start_position().row + 1,
            )
        }
        "scoped_identifier" => {
            let Some(name_node) = target.child_by_field_name("name") else { return };
            let Ok(callee_txt) = name_node.utf8_text(ctx.src) else { return };
            let qual = target
                .child_by_field_name("path")
                .and_then(|p| p.utf8_text(ctx.src).ok())
                .map(normalize_rust_scoped_path)
                .filter(|s| !s.is_empty());
            (
                callee_txt.trim().to_string(),
                qual,
                CallKind::ScopedAssoc,
                name_node.start_position().row + 1,
            )
        }
        "identifier" => {
            let Ok(callee_txt) = target.utf8_text(ctx.src) else { return };
            (
                callee_txt.trim().to_string(),
                None,
                CallKind::Free,
                target.start_position().row + 1,
            )
        }
        _ => {
            let Ok(t) = target.utf8_text(ctx.src) else { return };
            let callee_txt = t.rsplit([':', '.']).next().unwrap_or(t).trim().to_string();
            (callee_txt, None, CallKind::Free, target.end_position().row + 1)
        }
    };

    if callee.is_empty() || callee.len() > 128 {
        return;
    }

    if let Some((caller, caller_id)) = current_fn {
        ctx.module.call_refs.push(CallRef {
            caller_name: caller.to_string(),
            caller_id: Some(caller_id.clone()),
            callee_name: callee,
            qualifier,
            call_kind,
            call_site_line,
            enclosing_loop_depth: enclosing_loop_depth(node),
        });
    }
}

fn extract_rust_receiver(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" | "self" => node.utf8_text(src).ok().map(|s| s.trim().to_string()),
        "scoped_identifier" => node
            .utf8_text(src)
            .ok()
            .map(normalize_rust_scoped_path)
            .filter(|s| !s.is_empty()),
        "field_expression" => {
            let base = extract_rust_receiver(node.child_by_field_name("value")?, src)?;
            let field = node.child_by_field_name("field")?.utf8_text(src).ok()?.trim();
            Some(format!("{base}.{field}"))
        }
        "call_expression" => {
            let mut func = node.child_by_field_name("function")?;
            while func.kind() == "generic_function" {
                func = func.child_by_field_name("function")?;
            }
            let base = extract_rust_receiver(func, src)?;
            Some(format!("{base}()"))
        }
        "reference_expression"
        | "parenthesized_expression"
        | "try_expression"
        | "await_expression" => node
            .named_child(0)
            .and_then(|inner| extract_rust_receiver(inner, src)),
        _ => None,
    }
}

fn normalize_rust_scoped_path(raw: &str) -> String {
    raw.split("::")
        .map(|seg| seg.split('<').next().unwrap_or(seg).trim())
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>()
        .join("::")
}

fn extract_macro_token_calls(node: Node, ctx: &mut RsWalkCtx<'_>, caller: (&str, &NodeId)) {
    let mut anc = node.parent();
    let mut enclosing_macro: Option<Node> = None;
    while let Some(p) = anc {
        match p.kind() {
            "attribute_item" | "inner_attribute_item" => return,
            "macro_invocation" if enclosing_macro.is_none() => enclosing_macro = Some(p),
            _ => {}
        }
        anc = p.parent();
    }
    let Some(macro_inv) = enclosing_macro else { return };
    if let Some(mnode) = macro_inv.child_by_field_name("macro") {
        if let Ok(mtext) = mnode.utf8_text(ctx.src) {
            let mshort = mtext.rsplit("::").next().unwrap_or(mtext).trim();
            if SKIPPED_MACROS.contains(&mshort) {
                return;
            }
        }
    }

    let mut cursor = node.walk();
    let children: Vec<_> = node.children(&mut cursor).collect();
    for i in 0..children.len().saturating_sub(1) {
        if children[i].kind() != "identifier" || children[i + 1].kind() != "token_tree" {
            continue;
        }
        let next_text = children[i + 1].utf8_text(ctx.src).unwrap_or("");
        if !next_text.starts_with('(') {
            continue;
        }
        let Ok(callee_name) = children[i].utf8_text(ctx.src) else { continue };
        let caller_short = caller.0.rsplit("::").next().unwrap_or(caller.0);
        if callee_name.is_empty() || callee_name == caller_short {
            continue;
        }
        let qualifier = if i >= 2
            && matches!(children[i - 1].kind(), "." | "::")
            && matches!(children[i - 2].kind(), "identifier" | "self")
        {
            children[i - 2].utf8_text(ctx.src).ok().map(|s| s.to_string())
        } else {
            None
        };
        ctx.module.call_refs.push(CallRef {
            caller_name: caller.0.to_string(),
            caller_id: Some(caller.1.clone()),
            callee_name: callee_name.to_string(),
            qualifier,
            call_kind: CallKind::MacroToken,
            call_site_line: children[i].start_position().row + 1,
            enclosing_loop_depth: enclosing_loop_depth(children[i]),
        });
    }
}

#[cfg(test)]
#[path = "rs_parser_tests.rs"]
mod tests;

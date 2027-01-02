//! # Python AST Parser
//!
//! Uses tree-sitter-python to extract symbols, rich `CallRef` metadata, AST-parsed
//! imports (including multiline parenthesized and aliased forms), and type annotations.

use crate::ast::complexity::enclosing_loop_depth;
use crate::ast::ts_parser::{CallKind, CallRef, ImportRef, ParsedModule};
use crate::graph::schema::{ChronosNode, NodeId, NodeKind, SourceLocation, StaticHeuristics};
use anyhow::{Context, Result};
use std::path::Path;
use tree_sitter::{Node, Parser};

pub struct PythonParser {
    parser: Parser,
}

impl PythonParser {
    pub fn new() -> Result<Self> {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_python::language())
            .context("Failed to load tree-sitter-python grammar")?;
        Ok(Self { parser })
    }

    pub fn parse_file(&mut self, path: &Path) -> Result<ParsedModule> {
        let source = std::fs::read_to_string(path)
            .with_context(|| format!("Cannot read Python file: {:?}", path))?;
        self.parse_str(&source, path)
    }

    pub fn parse_str(&mut self, source: &str, path: &Path) -> Result<ParsedModule> {
        let tree = self
            .parser
            .parse(source, None)
            .context("tree-sitter-python parse returned None")?;

        let root = tree.root_node();
        let src_bytes = source.as_bytes();
        let mut module = ParsedModule::new(path.to_path_buf());
        module.sloc = source
            .lines()
            .filter(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('#')
            })
            .count();

        let mut ctx = PyWalkCtx { src: src_bytes, path, module: &mut module };
        visit_node(root, &mut ctx, None, None);

        let excluded = crate::ast::route_guard::excluded_line_ranges(
            root,
            src_bytes,
            crate::ast::route_guard::SourceLang::Python,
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

struct PyWalkCtx<'a> {
    src: &'a [u8],
    path: &'a Path,
    module: &'a mut ParsedModule,
}

fn make_node(
    tree_node: Node,
    ctx: &PyWalkCtx<'_>,
    name: &str,
    kind: NodeKind,
    param_count: u32,
) -> ChronosNode {
    let id = NodeId::new(&ctx.path.to_string_lossy(), name, &kind);
    let qualified_name = format!(
        "{}::{}",
        ctx.path.file_stem().and_then(|s| s.to_str()).unwrap_or(""),
        name
    );
    let location = SourceLocation::from_ts_node(tree_node, ctx.path);
    let fn_text = tree_node.utf8_text(ctx.src).unwrap_or("");
    let mut cyc = 1u32;
    for kw in &["if ", "elif ", "for ", "while ", "except", " and ", " or ", "match "] {
        cyc += fn_text.matches(kw).count() as u32;
    }
    let sloc = fn_text
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .count() as u32;

    let mut heuristics = StaticHeuristics {
        cyclomatic_complexity: cyc,
        param_count,
        fan_out: count_calls_in_node(tree_node) as u32,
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
    node
}

fn count_calls_in_node(node: Node) -> usize {
    let mut count = 0;
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "call" {
            count += 1;
        }
        count += count_calls_in_node(child);
    }
    count
}

fn visit_node(
    node: Node,
    ctx: &mut PyWalkCtx<'_>,
    parent_class: Option<&str>,
    current_fn: Option<(&str, &NodeId)>,
) {
    let mut next_fn_owned: Option<(String, NodeId)> = None;

    match node.kind() {
        "function_definition" => {
            next_fn_owned = extract_function(node, ctx, parent_class);
        }
        "class_definition" => {
            extract_class(node, ctx);
        }
        "decorated_definition" => {
            extract_decorated(node, ctx, parent_class, current_fn);
            return;
        }
        "import_statement" | "import_from_statement" => {
            extract_import(node, ctx);
        }
        "assignment" => {
            extract_typed_assignment(node, ctx, parent_class, current_fn);
        }
        "call" => {
            extract_call(node, ctx, current_fn);
        }
        _ => {}
    }

    let class_name = if node.kind() == "class_definition" {
        node.child_by_field_name("name")
            .and_then(|n| n.utf8_text(ctx.src).ok())
            .map(|s| s.to_string())
    } else {
        None
    };

    let active_fn = next_fn_owned
        .as_ref()
        .map(|(n, id)| (n.as_str(), id))
        .or(current_fn);

    let mut child_cursor = node.walk();
    for child in node.children(&mut child_cursor) {
        visit_node(
            child,
            ctx,
            class_name.as_deref().or(parent_class),
            active_fn,
        );
    }
}

fn extract_function(
    node: Node,
    ctx: &mut PyWalkCtx<'_>,
    parent_class: Option<&str>,
) -> Option<(String, NodeId)> {
    let name_node = node.child_by_field_name("name")?;
    let name = name_node.utf8_text(ctx.src).ok()?.to_string();
    let full_name = match parent_class {
        Some(class) => format!("{class}.{name}"),
        None => name.clone(),
    };

    let is_test = name.starts_with("test_") || name.starts_with("Test");
    let param_count = node
        .child_by_field_name("parameters")
        .map(|p| p.child_count().saturating_sub(2) as u32)
        .unwrap_or(0);

    let kind = if is_test { NodeKind::TestCase } else { NodeKind::Function };
    let chronos_node = make_node(node, ctx, &full_name, kind, param_count);
    let fn_id = chronos_node.id.clone();

    if let Some(cls) = parent_class {
        ctx.module.local_types.push((fn_id.clone(), "self".to_string(), cls.to_string()));
    }
    extract_py_param_types(node, ctx, &fn_id);

    if is_test {
        ctx.module.test_cases.push(chronos_node);
    } else {
        ctx.module.functions.push(chronos_node);
    }
    Some((full_name, fn_id))
}

fn extract_class(node: Node, ctx: &mut PyWalkCtx<'_>) {
    let Some(name) = node
        .child_by_field_name("name")
        .and_then(|n| n.utf8_text(ctx.src).ok())
        .map(|s| s.to_string())
    else {
        return;
    };
    let chronos_node = make_node(node, ctx, &name, NodeKind::Class, 0);
    ctx.module.classes.push(chronos_node);
}

fn extract_decorated(
    node: Node,
    ctx: &mut PyWalkCtx<'_>,
    parent_class: Option<&str>,
    current_fn: Option<(&str, &NodeId)>,
) {
    let mut routes: Vec<(String, String, Node)> = Vec::new();
    let is_test_file = crate::ast::route_guard::is_test_path(ctx.path);

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "decorator" {
            let decorator_text = child.utf8_text(ctx.src).unwrap_or("");
            if let Some((method, path)) = parse_python_route_decorator(decorator_text) {
                routes.push((method, path, child));
            }
        }

        if child.kind() == "function_definition" {
            let fn_name = child
                .child_by_field_name("name")
                .and_then(|n| n.utf8_text(ctx.src).ok())
                .unwrap_or("")
                .to_string();
            let full_name = match parent_class {
                Some(class) => format!("{class}.{fn_name}"),
                None => fn_name.clone(),
            };
            let param_count = child
                .child_by_field_name("parameters")
                .map(|p| p.child_count().saturating_sub(2) as u32)
                .unwrap_or(0);

            let is_test = fn_name.starts_with("test_") || fn_name.starts_with("Test");
            let kind = if is_test {
                NodeKind::TestCase
            } else {
                NodeKind::Function
            };
            let mut fn_node = make_node(child, ctx, &full_name, kind, param_count);
            if !routes.is_empty() && !is_test_file {
                fn_node.contract_signature = Some(format!("ROUTE::{}", routes[0].1));
            }
            let fn_id = fn_node.id.clone();
            if is_test {
                ctx.module.test_cases.push(fn_node);
            } else {
                ctx.module.functions.push(fn_node);
            }

            if !is_test_file {
                for (http_method, route_path, dec_node) in &routes {
                    let route_name = format!("{http_method} {route_path}");
                    let route_id = NodeId::new(
                        &ctx.path.to_string_lossy(),
                        &route_name,
                        &NodeKind::ApiRoute,
                    );
                    if !ctx.module.api_routes.iter().any(|r| r.id == route_id) {
                        let mut route_node =
                            make_node(*dec_node, ctx, &route_name, NodeKind::ApiRoute, 0);
                        route_node.contract_signature = Some(format!("{http_method}:{route_path}"));
                        ctx.module.api_routes.push(route_node);
                    }
                    ctx.module
                        .exposes_edges
                        .push((route_id.clone(), fn_id.clone()));
                    if !fn_name.is_empty() {
                        ctx.module.call_refs.push(CallRef {
                            caller_name: route_name,
                            caller_id: Some(route_id),
                            callee_name: fn_name.clone(),
                            qualifier: parent_class.map(|c| c.to_string()),
                            call_kind: if parent_class.is_some() {
                                CallKind::Method
                            } else {
                                CallKind::Free
                            },
                            call_site_line: dec_node.start_position().row + 1,
                            enclosing_loop_depth: 0,
                        });
                    }
                }
            }

            if let Some(cls) = parent_class {
                ctx.module
                    .local_types
                    .push((fn_id.clone(), "self".to_string(), cls.to_string()));
            }
            extract_py_param_types(child, ctx, &fn_id);

            if let Some(body) = child.child_by_field_name("body") {
                visit_node(body, ctx, parent_class, Some((&full_name, &fn_id)));
            }
        } else if child.kind() == "class_definition" {
            visit_node(child, ctx, parent_class, current_fn);
        }
    }
}

/// Parse FastAPI, Flask, or Starlette route decorators such as `@app.get("/items")`,
/// `@router.post("/orders")`, `@app.route("/health", methods=["POST"])`, or `@router.api_route(...)`.
fn parse_python_route_decorator(decorator_text: &str) -> Option<(String, String)> {
    let mut http_method = None;
    for (suffix, method) in [
        (".get(", "GET"),
        (".post(", "POST"),
        (".put(", "PUT"),
        (".delete(", "DELETE"),
        (".patch(", "PATCH"),
        (".options(", "OPTIONS"),
        (".head(", "HEAD"),
        (".websocket(", "WEBSOCKET"),
    ] {
        if decorator_text.contains(suffix) {
            http_method = Some(method.to_string());
            break;
        }
    }
    let is_generic_route =
        decorator_text.contains(".route(") || decorator_text.contains(".api_route(");
    if http_method.is_none() && !is_generic_route {
        return None;
    }

    let raw_path = extract_first_py_string_literal(decorator_text)?;
    if !raw_path.is_empty() && !raw_path.starts_with('/') {
        return None;
    }
    let route_path = if raw_path.is_empty() {
        "/".to_string()
    } else {
        raw_path
    };

    let method = http_method.unwrap_or_else(|| {
        if let Some(idx) = decorator_text.find("methods") {
            let tail = &decorator_text[idx..];
            for m in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS", "HEAD", "GET"] {
                if tail.contains(m) {
                    return m.to_string();
                }
            }
        }
        "GET".to_string()
    });
    Some((method, route_path))
}

fn extract_first_py_string_literal(text: &str) -> Option<String> {
    let open_paren = text.find('(')?;
    let args = &text[open_paren + 1..];
    for (idx, ch) in args.char_indices() {
        if ch == '"' || ch == '\'' {
            let rest = &args[idx + 1..];
            if let Some(end) = rest.find(ch) {
                return Some(rest[..end].trim().to_string());
            }
        }
    }
    None
}

fn extract_import(node: Node, ctx: &mut PyWalkCtx<'_>) {
    match node.kind() {
        "import_statement" => {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                match child.kind() {
                    "dotted_name" => {
                        if let Ok(mod_name) = child.utf8_text(ctx.src) {
                            let m = mod_name.trim().to_string();
                            ctx.module.import_refs.push(ImportRef {
                                from_file: ctx.path.to_path_buf(),
                                imported_names: vec![m.clone()],
                                source_module: m,
                                line: child.start_position().row + 1,
                            });
                        }
                    }
                    "aliased_import" => {
                        let name = child
                            .child_by_field_name("name")
                            .and_then(|n| n.utf8_text(ctx.src).ok())
                            .map(|s| s.trim().to_string())
                            .unwrap_or_default();
                        let alias = child
                            .child_by_field_name("alias")
                            .and_then(|a| a.utf8_text(ctx.src).ok())
                            .map(|s| s.trim().to_string())
                            .unwrap_or_default();
                        if !name.is_empty() {
                            let mut names = vec![name.clone()];
                            if !alias.is_empty() && alias != name {
                                names.push(alias);
                            }
                            ctx.module.import_refs.push(ImportRef {
                                from_file: ctx.path.to_path_buf(),
                                imported_names: names,
                                source_module: name,
                                line: child.start_position().row + 1,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        "import_from_statement" => {
            let mod_node = node.child_by_field_name("module_name");
            let mod_id = mod_node.map(|n| n.id());
            let source_module = mod_node
                .and_then(|n| n.utf8_text(ctx.src).ok())
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let mut imported_names = Vec::new();
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor) {
                if Some(child.id()) == mod_id {
                    continue;
                }
                match child.kind() {
                    "dotted_name" => {
                        if let Ok(name) = child.utf8_text(ctx.src) {
                            let n = name.trim().to_string();
                            if !n.is_empty() {
                                imported_names.push(n);
                            }
                        }
                    }
                    "aliased_import" => {
                        if let Some(orig) = child
                            .child_by_field_name("name")
                            .and_then(|n| n.utf8_text(ctx.src).ok())
                            .map(|s| s.trim().to_string())
                        {
                            if !orig.is_empty() {
                                imported_names.push(orig.clone());
                            }
                            if let Some(alias) = child
                                .child_by_field_name("alias")
                                .and_then(|a| a.utf8_text(ctx.src).ok())
                                .map(|s| s.trim().to_string())
                            {
                                if !alias.is_empty() && alias != orig {
                                    imported_names.push(alias);
                                }
                            }
                        }
                    }
                    "wildcard_import" => imported_names.push("*".to_string()),
                    _ => {}
                }
            }
            ctx.module.import_refs.push(ImportRef {
                from_file: ctx.path.to_path_buf(),
                imported_names,
                source_module,
                line: node.start_position().row + 1,
            });
        }
        _ => {}
    }
}

fn extract_py_param_types(fn_node: Node, ctx: &mut PyWalkCtx<'_>, fn_id: &NodeId) {
    let Some(params) = fn_node.child_by_field_name("parameters") else { return };
    let mut cursor = params.walk();
    for param in params.named_children(&mut cursor) {
        if matches!(param.kind(), "typed_parameter" | "typed_default_parameter") {
            let Some(ty_node) = param.child_by_field_name("type") else { continue };
            let mut ident_node = param.child_by_field_name("name");
            if ident_node.is_none() {
                let mut c = param.walk();
                ident_node = param.named_children(&mut c).find(|n| n.kind() == "identifier");
            }
            let name = ident_node
                .and_then(|n| n.utf8_text(ctx.src).ok())
                .map(|s| s.trim().to_string());
            if let (Some(var), Some(ty)) = (name, extract_py_type_name(ty_node, ctx.src)) {
                if !var.is_empty() {
                    ctx.module.local_types.push((fn_id.clone(), var, ty));
                }
            }
        }
    }
}

fn extract_typed_assignment(
    node: Node,
    ctx: &mut PyWalkCtx<'_>,
    parent_class: Option<&str>,
    current_fn: Option<(&str, &NodeId)>,
) {
    let Some(ty_node) = node.child_by_field_name("type") else { return };
    let Some(left) = node.child_by_field_name("left") else { return };
    let Some(ty) = extract_py_type_name(ty_node, ctx.src) else { return };

    match left.kind() {
        "attribute" => {
            if let Some(cls) = parent_class {
                let obj = left.child_by_field_name("object").and_then(|n| n.utf8_text(ctx.src).ok());
                let attr = left.child_by_field_name("attribute").and_then(|n| n.utf8_text(ctx.src).ok());
                if obj == Some("self") {
                    if let Some(field) = attr {
                        ctx.module.struct_fields.push((cls.to_string(), field.trim().to_string(), ty));
                    }
                }
            }
        }
        "identifier" => {
            if let Ok(var) = left.utf8_text(ctx.src) {
                let var = var.trim().to_string();
                if let Some((_, fn_id)) = current_fn {
                    ctx.module.local_types.push((fn_id.clone(), var, ty));
                } else if let Some(cls) = parent_class {
                    ctx.module.struct_fields.push((cls.to_string(), var, ty));
                }
            }
        }
        _ => {}
    }
}

fn extract_py_type_name(node: Node, src: &[u8]) -> Option<String> {
    let raw = node.utf8_text(src).ok()?.trim();
    let first = raw.split('|').next()?.trim();
    let base = first.split('[').next()?.trim();
    let short = base.rsplit('.').next().unwrap_or(base).trim();
    if short.is_empty() { None } else { Some(short.to_string()) }
}

fn extract_py_receiver(node: Node, src: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" => node.utf8_text(src).ok().map(|s| s.trim().to_string()),
        "attribute" => {
            let base = extract_py_receiver(node.child_by_field_name("object")?, src)?;
            let attr = node.child_by_field_name("attribute")?.utf8_text(src).ok()?.trim();
            Some(format!("{base}.{attr}"))
        }
        "call" => {
            let func = node.child_by_field_name("function")?;
            let base = extract_py_receiver(func, src)?;
            Some(format!("{base}()"))
        }
        "parenthesized_expression" | "await" => node
            .named_child(0)
            .and_then(|inner| extract_py_receiver(inner, src)),
        _ => None,
    }
}

fn extract_call(node: Node, ctx: &mut PyWalkCtx<'_>, current_fn: Option<(&str, &NodeId)>) {
    let Some(func_node) = node.child_by_field_name("function") else { return };
    if matches!(func_node.kind(), "subscript" | "parenthesized_expression" | "call") {
        ctx.module.unresolved_call_sites += 1;
        return;
    }

    let (callee, qualifier, call_kind, call_site_line) = match func_node.kind() {
        "attribute" => {
            let Some(attr) = func_node.child_by_field_name("attribute") else { return };
            let Ok(callee_txt) = attr.utf8_text(ctx.src) else { return };
            let qual = func_node
                .child_by_field_name("object")
                .and_then(|o| extract_py_receiver(o, ctx.src));
            (
                callee_txt.trim().to_string(),
                qual,
                CallKind::Method,
                attr.start_position().row + 1,
            )
        }
        "identifier" => {
            let Ok(callee_txt) = func_node.utf8_text(ctx.src) else { return };
            (
                callee_txt.trim().to_string(),
                None,
                CallKind::Free,
                func_node.start_position().row + 1,
            )
        }
        _ => {
            let Ok(t) = func_node.utf8_text(ctx.src) else { return };
            let callee_txt = t.rsplit('.').next().unwrap_or(t).trim().to_string();
            (callee_txt, None, CallKind::Free, func_node.end_position().row + 1)
        }
    };

    if matches!(callee.as_str(), "getattr" | "eval" | "exec") {
        ctx.module.unresolved_call_sites += 1;
    }
    if callee.is_empty() || callee.len() > 100 {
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

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_PY: &str = r#"
from flask import Flask, request
import json

app = Flask(__name__)

class UserService:
    def get_user(self, user_id):
        return {"id": user_id}

    def test_get_user(self):
        result = self.get_user(1)
        assert result["id"] == 1

@app.route("/users")
def list_users():
    return json.dumps([])

def test_create_user():
    pass
"#;

    #[test]
    fn test_python_parser_functions_tests_and_imports() {
        let mut parser = PythonParser::new().expect("parser init");
        let module = parser.parse_str(SAMPLE_PY, Path::new("test.py")).expect("parse");
        assert!(!module.functions.is_empty());
        assert!(!module.test_cases.is_empty());
        assert!(module.import_refs.iter().any(|i| i.source_module == "flask"));
    }

    #[test]
    fn test_python_multiline_imports_aliases_types_and_chain_lines() {
        let src = r#"
from services.orders import (
    OrderRepo as Repo,
    validate_order,
)
import numpy as np

class Billing:
    repo: Repo

    def process(self, items: list, client: HttpClient):
        helper: AuditLog = make_log()
        for item in items:
            (
                client
                .prepare(item)
                .submit()
            )
"#;
        let mut parser = PythonParser::new().expect("parser init");
        let module = parser.parse_str(src, Path::new("billing.py")).expect("parse");

        let orders_imp = module
            .import_refs
            .iter()
            .find(|i| i.source_module == "services.orders")
            .unwrap();
        assert!(orders_imp.imported_names.contains(&"OrderRepo".to_string()));
        assert!(orders_imp.imported_names.contains(&"Repo".to_string()));
        assert!(orders_imp.imported_names.contains(&"validate_order".to_string()));

        let np_imp = module.import_refs.iter().find(|i| i.source_module == "numpy").unwrap();
        assert!(np_imp.imported_names.contains(&"np".to_string()));

        assert!(module.struct_fields.contains(&("Billing".into(), "repo".into(), "Repo".into())));

        let prepare = module.call_refs.iter().find(|c| c.callee_name == "prepare").unwrap();
        let submit = module.call_refs.iter().find(|c| c.callee_name == "submit").unwrap();
        assert_eq!(prepare.call_site_line, 16);
        assert_eq!(submit.call_site_line, 17);
        assert_eq!(prepare.qualifier.as_deref(), Some("client"));
        assert_eq!(prepare.call_kind, CallKind::Method);
        assert_eq!(prepare.enclosing_loop_depth, 1);

        let fn_id = prepare.caller_id.as_ref().unwrap();
        assert!(module.local_types.contains(&(fn_id.clone(), "client".into(), "HttpClient".into())));
        assert!(module.local_types.contains(&(fn_id.clone(), "helper".into(), "AuditLog".into())));
    }
}

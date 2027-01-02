//! # Polyglot AST Parsers (Go, C, C++, Java)
//!
//! Extends CHRONOS's AST engine to Go, C, C++, and Java using Tree-sitter.
//! Complexity analysis and cross-boundary HTTP route extraction live in
//! `crate::ast::complexity` and `crate::ast::route_extractor` and are
//! re-exported here for backward compatibility.

pub use crate::ast::complexity::{enclosing_loop_depth, populate_ast_complexity_metrics};
pub use crate::ast::route_extractor::{
    extract_first_route_literal, extract_routes_and_http_calls_from_source,
};

use crate::ast::route_guard::{excluded_line_ranges, SourceLang};
use crate::ast::ts_parser::{CallKind, CallRef, ImportRef, ParsedModule};
use crate::graph::schema::{ChronosNode, NodeId, NodeKind, SourceLocation};
use anyhow::{Context, Result};
use std::path::Path;
use tree_sitter::Node;

// ── Go Parser (.go) ──────────────────────────────────────────────────────────

pub struct GoParser {
    parser: tree_sitter::Parser,
}

impl GoParser {
    pub fn new() -> Result<Self> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_go::language())
            .context("Failed to set Go language for tree-sitter")?;
        Ok(Self { parser })
    }

    pub fn parse_file(&mut self, file_path: &Path) -> Result<ParsedModule> {
        let source = std::fs::read_to_string(file_path)
            .with_context(|| format!("Failed to read Go file: {}", file_path.display()))?;
        self.parse_source(file_path, &source)
    }

    pub fn parse_source(&mut self, file_path: &Path, source: &str) -> Result<ParsedModule> {
        let tree = self.parser.parse(source, None).ok_or_else(|| {
            anyhow::anyhow!("Tree-sitter failed to parse Go file: {}", file_path.display())
        })?;
        parse_with_walker(tree.root_node(), SourceLang::Go, file_path, source, Self::walk_go)
    }

    fn walk_go(node: Node, ctx: &mut WalkContext<'_>, current_fn: Option<(&str, &NodeId)>) {
        match node.kind() {
            "function_declaration" | "method_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let raw_name = node_text(name_node, ctx.source);
                    if !raw_name.is_empty() {
                        let is_test = raw_name.starts_with("Test")
                            || raw_name.starts_with("Benchmark")
                            || raw_name.starts_with("Example")
                            || raw_name.starts_with("Fuzz");
                        let fn_id = ctx.push_function(node, &raw_name, &raw_name, is_test);
                        let mut cursor = node.walk();
                        for child in node.children(&mut cursor) {
                            Self::walk_go(child, ctx, Some((&raw_name, &fn_id)));
                        }
                        return;
                    }
                }
            }
            "type_spec" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    ctx.push_class(node, &node_text(name_node, ctx.source));
                }
            }
            "import_spec" => {
                if let Some(path_node) = node.child_by_field_name("path") {
                    let pkg = node_text(path_node, ctx.source).trim_matches('"').to_string();
                    let short = pkg.rsplit('/').next().unwrap_or(&pkg).to_string();
                    ctx.push_import(short, pkg, node.start_position().row + 1);
                }
            }
            "call_expression" => {
                if let Some(fn_node) = node.child_by_field_name("function") {
                    let (callee, qualifier, kind, line) = match fn_node.kind() {
                        "selector_expression" => {
                            let field = fn_node.child_by_field_name("field");
                            let op = fn_node
                                .child_by_field_name("operand")
                                .map(|n| node_text(n, ctx.source))
                                .filter(|s| !s.is_empty() && !s.contains('\n'));
                            let (c, l) = field
                                .map(|f| (node_text(f, ctx.source), f.start_position().row + 1))
                                .unwrap_or_else(|| (String::new(), fn_node.end_position().row + 1));
                            (c, op, CallKind::Method, l)
                        }
                        _ => {
                            let raw = node_text(fn_node, ctx.source);
                            let c = raw.rsplit('.').next().unwrap_or(&raw).trim().to_string();
                            (c, None, CallKind::Free, fn_node.start_position().row + 1)
                        }
                    };
                    ctx.push_call(current_fn, &callee, qualifier, kind, line, node);
                }
            }
            _ => {}
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            Self::walk_go(child, ctx, current_fn);
        }
    }
}

// ── C / C++ Parser (.c, .h, .cc, .cpp, .cxx, .hpp) ───────────────────────────

pub struct CppParser {
    c_parser: tree_sitter::Parser,
    cpp_parser: tree_sitter::Parser,
}

impl CppParser {
    pub fn new() -> Result<Self> {
        let mut c_parser = tree_sitter::Parser::new();
        c_parser
            .set_language(&tree_sitter_c::language())
            .context("Failed to set C language for tree-sitter")?;

        let mut cpp_parser = tree_sitter::Parser::new();
        cpp_parser
            .set_language(&tree_sitter_cpp::language())
            .context("Failed to set C++ language for tree-sitter")?;

        Ok(Self { c_parser, cpp_parser })
    }

    pub fn parse_file(&mut self, file_path: &Path) -> Result<ParsedModule> {
        let source = std::fs::read_to_string(file_path)
            .with_context(|| format!("Failed to read C/C++ file: {}", file_path.display()))?;
        self.parse_source(file_path, &source)
    }

    pub fn parse_source(&mut self, file_path: &Path, source: &str) -> Result<ParsedModule> {
        let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("cpp");
        let tree = if ext == "c" {
            self.c_parser.parse(source, None)
        } else {
            self.cpp_parser.parse(source, None)
        }
        .ok_or_else(|| {
            anyhow::anyhow!("Tree-sitter failed to parse C/C++ file: {}", file_path.display())
        })?;
        parse_with_walker(tree.root_node(), SourceLang::Cpp, file_path, source, Self::walk_cpp)
    }

    fn walk_cpp(node: Node, ctx: &mut WalkContext<'_>, current_fn: Option<(&str, &NodeId)>) {
        match node.kind() {
            "function_definition" => {
                if let Some(decl) = node.child_by_field_name("declarator") {
                    let raw_name = extract_cpp_declarator_name(decl, ctx.source);
                    if !raw_name.is_empty() {
                        let is_gtest = raw_name == "TEST"
                            || raw_name == "TEST_F"
                            || raw_name.starts_with("test_");
                        let fn_name = if raw_name == "TEST" || raw_name == "TEST_F" {
                            extract_gtest_name(decl, ctx.source).unwrap_or(raw_name)
                        } else {
                            raw_name
                        };
                        let short_name = fn_name.rsplit("::").next().unwrap_or(&fn_name).to_string();
                        let fn_id = ctx.push_function(node, &short_name, &fn_name, is_gtest);
                        let mut cursor = node.walk();
                        for child in node.children(&mut cursor) {
                            Self::walk_cpp(child, ctx, Some((&short_name, &fn_id)));
                        }
                        return;
                    }
                }
            }
            "class_specifier" | "struct_specifier" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    ctx.push_class(node, &node_text(name_node, ctx.source));
                }
            }
            "preproc_include" => {
                if let Some(path_node) = node.child_by_field_name("path") {
                    let inc = node_text(path_node, ctx.source)
                        .trim_matches(['"', '<', '>'])
                        .to_string();
                    ctx.push_import(inc.clone(), inc, node.start_position().row + 1);
                }
            }
            "call_expression" => {
                if let Some(fn_node) = node.child_by_field_name("function") {
                    let (callee, qualifier, kind, line) = match fn_node.kind() {
                        "field_expression" => {
                            let field = fn_node.child_by_field_name("field");
                            let arg = fn_node
                                .child_by_field_name("argument")
                                .map(|n| node_text(n, ctx.source))
                                .filter(|s| !s.is_empty() && !s.contains('\n'));
                            let (c, l) = field
                                .map(|f| (node_text(f, ctx.source), f.start_position().row + 1))
                                .unwrap_or_else(|| (String::new(), fn_node.end_position().row + 1));
                            (c, arg, CallKind::Method, l)
                        }
                        "qualified_identifier" => {
                            let name = fn_node.child_by_field_name("name");
                            let scope = fn_node
                                .child_by_field_name("scope")
                                .map(|n| node_text(n, ctx.source))
                                .filter(|s| !s.is_empty());
                            let (c, l) = name
                                .map(|n| (node_text(n, ctx.source), n.start_position().row + 1))
                                .unwrap_or_else(|| (String::new(), fn_node.end_position().row + 1));
                            (c, scope, CallKind::ScopedAssoc, l)
                        }
                        _ => {
                            let raw = node_text(fn_node, ctx.source);
                            let c = raw.rsplit(['.', ':', '>']).next().unwrap_or(&raw).trim().to_string();
                            (c, None, CallKind::Free, fn_node.start_position().row + 1)
                        }
                    };
                    ctx.push_call(current_fn, &callee, qualifier, kind, line, node);
                }
            }
            _ => {}
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            Self::walk_cpp(child, ctx, current_fn);
        }
    }
}

fn extract_cpp_declarator_name(node: Node, source: &[u8]) -> String {
    match node.kind() {
        "identifier" | "field_identifier" | "qualified_identifier" | "destructor_name" => {
            node_text(node, source)
        }
        _ => {
            if let Some(inner) = node.child_by_field_name("declarator") {
                return extract_cpp_declarator_name(inner, source);
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                let s = extract_cpp_declarator_name(child, source);
                if !s.is_empty() {
                    return s;
                }
            }
            String::new()
        }
    }
}

fn extract_gtest_name(decl: Node, source: &[u8]) -> Option<String> {
    let text = node_text(decl, source);
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let args = text[open + 1..close]
        .split(',')
        .map(|s| s.trim())
        .collect::<Vec<_>>()
        .join("_");
    if args.is_empty() { None } else { Some(format!("TEST_{args}")) }
}

// ── Java Parser (.java) ──────────────────────────────────────────────────────

pub struct JavaParser {
    parser: tree_sitter::Parser,
}

impl JavaParser {
    pub fn new() -> Result<Self> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_java::language())
            .context("Failed to set Java language for tree-sitter")?;
        Ok(Self { parser })
    }

    pub fn parse_file(&mut self, file_path: &Path) -> Result<ParsedModule> {
        let source = std::fs::read_to_string(file_path)
            .with_context(|| format!("Failed to read Java file: {}", file_path.display()))?;
        self.parse_source(file_path, &source)
    }

    pub fn parse_source(&mut self, file_path: &Path, source: &str) -> Result<ParsedModule> {
        let tree = self.parser.parse(source, None).ok_or_else(|| {
            anyhow::anyhow!("Tree-sitter failed to parse Java file: {}", file_path.display())
        })?;
        parse_with_walker(tree.root_node(), SourceLang::Java, file_path, source, Self::walk_java)
    }

    fn walk_java(node: Node, ctx: &mut WalkContext<'_>, current_fn: Option<(&str, &NodeId)>) {
        match node.kind() {
            "class_declaration" | "interface_declaration" | "record_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    ctx.push_class(node, &node_text(name_node, ctx.source));
                }
            }
            "method_declaration" | "constructor_declaration" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let name = node_text(name_node, ctx.source);
                    if !name.is_empty() {
                        let full_text = node_text(node, ctx.source);
                        let is_test = full_text.contains("@Test")
                            || full_text.contains("@ParameterizedTest")
                            || (ctx.file_str.ends_with("Test.java") && name.starts_with("test"));
                        let is_route = full_text.contains("@GetMapping")
                            || full_text.contains("@PostMapping")
                            || full_text.contains("@PutMapping")
                            || full_text.contains("@DeleteMapping")
                            || full_text.contains("@RequestMapping");

                        let fn_id = ctx.push_function(node, &name, &name, is_test);
                        if is_route {
                            let route_id = NodeId::new(ctx.file_str, &name, &NodeKind::ApiRoute);
                            ctx.module.api_routes.push(ChronosNode::new(
                                route_id,
                                NodeKind::ApiRoute,
                                format!("ROUTE {name}"),
                                format!("{}::ROUTE::{name}", ctx.file_str),
                                SourceLocation::from_ts_node(node, ctx.file_path),
                            ));
                        }

                        let mut cursor = node.walk();
                        for child in node.children(&mut cursor) {
                            Self::walk_java(child, ctx, Some((&name, &fn_id)));
                        }
                        return;
                    }
                }
            }
            "import_declaration" => {
                let raw = node_text(node, ctx.source)
                    .trim_start_matches("import")
                    .trim_start_matches("static")
                    .trim()
                    .trim_end_matches(';')
                    .to_string();
                if !raw.is_empty() {
                    let short = raw.rsplit('.').next().unwrap_or(&raw).to_string();
                    ctx.push_import(short, raw, node.start_position().row + 1);
                }
            }
            "method_invocation" => {
                if let Some(name_node) = node.child_by_field_name("name") {
                    let callee = node_text(name_node, ctx.source);
                    let qualifier = node
                        .child_by_field_name("object")
                        .map(|n| node_text(n, ctx.source))
                        .filter(|s| !s.is_empty() && !s.contains('\n'));
                    let kind = if qualifier.is_some() { CallKind::Method } else { CallKind::Free };
                    let line = name_node.start_position().row + 1;
                    ctx.push_call(current_fn, &callee, qualifier, kind, line, node);
                }
            }
            _ => {}
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            Self::walk_java(child, ctx, current_fn);
        }
    }
}

// ── Shared parser context & helpers ──────────────────────────────────────────

struct WalkContext<'a> {
    source: &'a [u8],
    module: &'a mut ParsedModule,
    file_path: &'a Path,
    file_str: &'a str,
}

impl WalkContext<'_> {
    fn push_function(&mut self, node: Node, name: &str, qualified_suffix: &str, is_test: bool) -> NodeId {
        let kind = if is_test { NodeKind::TestCase } else { NodeKind::Function };
        let id = NodeId::new(self.file_str, name, &kind);
        let mut cnode = ChronosNode::new(
            id.clone(),
            kind,
            name,
            format!("{}::{qualified_suffix}", self.file_str),
            SourceLocation::from_ts_node(node, self.file_path),
        );
        cnode.heuristics.sloc =
            (node.end_position().row.saturating_sub(node.start_position().row) + 1) as u32;
        populate_ast_complexity_metrics(node, self.source, name, &mut cnode.heuristics);
        cnode.contract_signature = Some(extract_signature_line(node, self.source));

        if is_test {
            self.module.test_cases.push(cnode);
        } else {
            self.module.functions.push(cnode);
        }
        id
    }

    fn push_class(&mut self, node: Node, name: &str) {
        if name.is_empty() {
            return;
        }
        let id = NodeId::new(self.file_str, name, &NodeKind::Class);
        self.module.classes.push(ChronosNode::new(
            id,
            NodeKind::Class,
            name,
            format!("{}::{name}", self.file_str),
            SourceLocation::from_ts_node(node, self.file_path),
        ));
    }

    fn push_import(&mut self, short: String, source_module: String, line: usize) {
        self.module.import_refs.push(ImportRef {
            from_file: self.file_path.to_path_buf(),
            imported_names: vec![short],
            source_module,
            line,
        });
    }

    fn push_call(
        &mut self,
        current_fn: Option<(&str, &NodeId)>,
        callee: &str,
        qualifier: Option<String>,
        call_kind: CallKind,
        call_site_line: usize,
        node: Node,
    ) {
        if !callee.is_empty() {
            let (caller_name, caller_id) = match current_fn {
                Some((name, id)) => (name.to_string(), Some(id.clone())),
                None => ("<module>".to_string(), None),
            };
            self.module.call_refs.push(CallRef {
                caller_name,
                caller_id,
                callee_name: callee.to_string(),
                qualifier,
                call_kind,
                call_site_line,
                enclosing_loop_depth: enclosing_loop_depth(node),
            });
        }
    }
}

fn parse_with_walker(
    root: Node,
    lang: SourceLang,
    file_path: &Path,
    source: &str,
    walk: fn(Node, &mut WalkContext<'_>, Option<(&str, &NodeId)>),
) -> Result<ParsedModule> {
    let mut module = ParsedModule::new(file_path.to_path_buf());
    module.sloc = count_sloc(source);
    let bytes = source.as_bytes();
    let file_str = file_path.to_string_lossy().to_string();

    let mut ctx = WalkContext { source: bytes, module: &mut module, file_path, file_str: &file_str };
    walk(root, &mut ctx, None);

    let excluded = excluded_line_ranges(root, bytes, lang);
    extract_routes_and_http_calls_from_source(file_path, source, &excluded, &mut module);
    Ok(module)
}

fn node_text(node: Node, source: &[u8]) -> String {
    node.utf8_text(source).unwrap_or("").trim().to_string()
}

fn extract_signature_line(node: Node, source: &[u8]) -> String {
    node_text(node, source)
        .lines()
        .next()
        .unwrap_or("")
        .trim_end_matches('{')
        .trim()
        .to_string()
}

fn count_sloc(source: &str) -> usize {
    source
        .lines()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty() && !l.starts_with("//") && !l.starts_with("/*") && !l.starts_with('*'))
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn test_go_parser_functions_and_loops() {
        let mut p = GoParser::new().unwrap();
        let src = r#"
package orders

import "slices"

type Order struct {
    ID string
}

func ProcessOrders(orders []string, blacklist []string) int {
    count := 0
    for _, o := range orders {
        for _, b := range blacklist {
            if slices.Contains(blacklist, o) && o == b {
                count++
            }
        }
    }
    return count
}

func TestProcessOrders(t *testing.T) {
    ProcessOrders([]string{"a"}, []string{"b"})
}
"#;
        let m = p.parse_source(Path::new("orders_test.go"), src).unwrap();
        assert_eq!(m.functions.len(), 1);
        assert_eq!(m.test_cases.len(), 1);
        assert_eq!(m.classes.len(), 1);
        let f = &m.functions[0];
        assert_eq!(f.name, "ProcessOrders");
        assert_eq!(f.heuristics.loop_depth, 2);
        assert!(f.heuristics.linear_scan_in_loop >= 1);
        assert!(m
            .call_refs
            .iter()
            .any(|c| c.caller_name == "TestProcessOrders" && c.callee_name == "ProcessOrders"));
    }

    #[test]
    fn test_cpp_parser_and_gtest() {
        let mut p = CppParser::new().unwrap();
        let src = r#"
#include <vector>

class Engine {
public:
    int rank;
};

int computeScore(int n) {
    if (n <= 1) return 1;
    return n * computeScore(n - 1);
}

TEST(EngineSuite, ComputesFactorial) {
    int res = computeScore(5);
}
"#;
        let m = p.parse_source(Path::new("engine_test.cpp"), src).unwrap();
        assert_eq!(m.classes.len(), 1);
        assert_eq!(m.functions.len(), 1);
        assert!(m.functions[0].heuristics.is_recursive);
        assert_eq!(m.test_cases.len(), 1);
        assert!(m.call_refs.iter().any(|c| c.callee_name == "computeScore"));
    }

    #[test]
    fn test_java_parser_and_junit() {
        let mut p = JavaParser::new().unwrap();
        let src = r#"
package com.chronos.billing;
import java.util.List;

public class BillingService {
    @PostMapping("/charge")
    public boolean chargeUsers(List<String> users, List<String> blocked) {
        for (String u : users) {
            if (blocked.contains(u)) {
                return false;
            }
        }
        return true;
    }

    @Test
    public void testChargeUsers() {
        chargeUsers(List.of("u1"), List.of());
    }
}
"#;
        let m = p.parse_source(Path::new("BillingServiceTest.java"), src).unwrap();
        assert_eq!(m.classes.len(), 1);
        assert_eq!(m.functions.len(), 1);
        assert_eq!(m.api_routes.len(), 1);
        assert_eq!(m.test_cases.len(), 1);
        let f = &m.functions[0];
        assert_eq!(f.heuristics.loop_depth, 1);
        assert_eq!(f.heuristics.linear_scan_in_loop, 1);
    }
}

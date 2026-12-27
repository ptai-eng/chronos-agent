//! # Universal AST Complexity & Enclosing Loop Analyzer
//! Computes AST complexity and hidden $O(N^2)$ signals in one Tree-sitter pass
//! (`cyclomatic_complexity`, `loop_count`, `loop_depth`, `linear_scan_in_loop`,
//! `ambiguous_contains_in_loop`, `alloc_in_loop`, `is_recursive`) plus `enclosing_loop_depth`.

use crate::graph::schema::StaticHeuristics;
use std::collections::HashMap;
use tree_sitter::Node;

/// Detailed AST complexity & loop-hotspot breakdown separating unambiguous
/// linear scans from type-ambiguous `.contains(...)` / Python `in` checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ComplexityBreakdown {
    pub branch_count: u32,
    pub loop_count: u32,
    pub max_loop_depth: u32,
    pub linear_scan_in_loop: u32,
    /// `.contains` / `.Contains` / Python `in` calls whose receiver type is unknown.
    pub ambiguous_contains_in_loop: u32,
    pub alloc_in_loop: u32,
    pub is_recursive: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContainerLookupKind { FastLookup, LinearSequence, Unknown }

struct RecursionContext<'a> {
    short_fn_name: &'a str,
    owner_name: Option<String>,
    go_receiver_var: Option<String>,
    has_explicit_self_owner: bool,
    is_brace_method: bool,
}

/// Backwards-compatible wrapper populating `StaticHeuristics` across all parser call sites.
pub fn populate_ast_complexity_metrics(node: Node, source: &[u8], fn_name: &str, heuristics: &mut StaticHeuristics) {
    let b = analyze_ast_complexity_metrics(node, source, fn_name, None, None);
    heuristics.cyclomatic_complexity = heuristics.cyclomatic_complexity.max(b.branch_count);
    heuristics.loop_count = b.loop_count;
    heuristics.loop_depth = b.max_loop_depth;
    heuristics.transitive_loop_depth = heuristics.transitive_loop_depth.max(b.max_loop_depth);
    heuristics.linear_scan_in_loop = b.linear_scan_in_loop;
    heuristics.alloc_in_loop = b.alloc_in_loop;
    if b.is_recursive { heuristics.is_recursive = true; }
    heuristics.compute_cognitive_load();
}

/// Analyze a function/method AST subtree using optional `(var -> Type)` and
/// `("Owner.field" or "field" -> Type)` maps to separate linear scans from hash/tree lookups.
pub fn analyze_ast_complexity_metrics(
    node: Node,
    source: &[u8],
    fn_name: &str,
    local_type_map: Option<&HashMap<String, String>>,
    struct_fields: Option<&HashMap<String, String>>,
) -> ComplexityBreakdown {
    let mut acc = ComplexityBreakdown { branch_count: 1, ..ComplexityBreakdown::default() };
    let (owner_from_name, short_fn_name) = split_owner_and_short(fn_name);
    let (enclosing_owner, go_receiver_var, is_brace_method) = extract_enclosing_method_context(node, source);
    let owner_name = owner_from_name.map(str::to_string).or(enclosing_owner);
    let has_explicit_self_owner = owner_name.is_some() || go_receiver_var.is_some();

    let mut types = local_type_map.cloned().unwrap_or_default();
    harvest_inline_types(node, source, true, &mut types);

    let rctx = RecursionContext { short_fn_name, owner_name, go_receiver_var, has_explicit_self_owner, is_brace_method };
    walk_complexity(node, source, &rctx, &types, struct_fields, 0, true, &mut acc);
    acc
}

/// Counts enclosing loop constructs around `node`, stopping at function/closure boundaries.
pub fn enclosing_loop_depth(node: Node) -> u32 {
    let (mut depth, mut current) = (0u32, node.parent());
    while let Some(parent) = current {
        let kind = parent.kind();
        if is_function_boundary_kind(kind) { break; }
        if is_enclosing_loop_kind(kind) { depth += 1; }
        current = parent.parent();
    }
    depth
}

fn is_imperative_loop_kind(kind: &str) -> bool {
    matches!(
        kind,
        "for_statement" | "for_in_statement" | "for_range_loop" | "enhanced_for_statement"
            | "for_expression" | "while_statement" | "while_expression" | "do_statement" | "loop_expression"
    )
}

fn is_enclosing_loop_kind(kind: &str) -> bool {
    is_imperative_loop_kind(kind)
        || matches!(kind, "list_comprehension" | "dictionary_comprehension" | "set_comprehension" | "generator_expression")
}

fn is_function_boundary_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_item" | "function_signature_item" | "closure_expression"
            | "function_declaration" | "generator_function_declaration" | "function_expression"
            | "function" | "generator_function" | "arrow_function" | "method_definition"
            | "function_definition" | "lambda" | "method_declaration" | "func_literal"
            | "constructor_declaration" | "compact_constructor_declaration" | "lambda_expression"
    )
}

#[allow(clippy::too_many_arguments)]
fn walk_complexity(
    node: Node,
    source: &[u8],
    rctx: &RecursionContext<'_>,
    local_types: &HashMap<String, String>,
    struct_fields: Option<&HashMap<String, String>>,
    current_loop_depth: u32,
    is_root: bool,
    acc: &mut ComplexityBreakdown,
) {
    let kind = node.kind();
    if !is_root && is_function_boundary_kind(kind) { return; }

    let is_loop = is_enclosing_loop_kind(kind);
    let next_loop_depth = if is_loop {
        acc.loop_count += 1;
        acc.branch_count += 1;
        let d = current_loop_depth + 1;
        acc.max_loop_depth = acc.max_loop_depth.max(d);
        d
    } else {
        current_loop_depth
    };

    if !is_loop && matches!(kind, "if_statement" | "if_expression" | "elif_clause" | "switch_case" | "case_statement" | "match_arm" | "conditional_expression" | "ternary_expression" | "catch_clause" | "except_clause" | "&&" | "||") {
        acc.branch_count += 1;
    }
    if next_loop_depth > 0 && kind == "comparison_operator" {
        if let Some(lookup) = classify_python_in_operator(node, source, rctx, local_types, struct_fields) {
            record_contains_lookup(lookup, acc);
        }
    }
    if next_loop_depth > 0 && matches!(kind, "new_expression" | "object_creation_expression") {
        acc.alloc_in_loop += 1;
    }
    if matches!(kind, "call_expression" | "call" | "method_invocation" | "macro_invocation") {
        let (qualifier, callee_short) = extract_call_target(node, source);
        if kind != "macro_invocation" && is_direct_recursive_call(qualifier.as_deref(), &callee_short, rctx) {
            acc.is_recursive = true;
        }
        if next_loop_depth > 0 {
            let q = qualifier.as_deref();
            if is_unambiguous_linear_scan(q, &callee_short) {
                acc.linear_scan_in_loop += 1;
            } else if matches!(callee_short.as_str(), "contains" | "Contains") {
                let lookup = q.map(|r| classify_receiver_type(r, rctx, local_types, struct_fields)).unwrap_or(ContainerLookupKind::Unknown);
                record_contains_lookup(lookup, acc);
            }
            if matches!(callee_short.as_str(), "push" | "append" | "extend" | "insert" | "add" | "put" | "vec" | "make" | "malloc" | "calloc" | "realloc" | "clone") {
                acc.alloc_in_loop += 1;
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_complexity(child, source, rctx, local_types, struct_fields, next_loop_depth, false, acc);
    }
}

fn record_contains_lookup(lookup: ContainerLookupKind, acc: &mut ComplexityBreakdown) {
    match lookup {
        ContainerLookupKind::FastLookup => {}
        ContainerLookupKind::LinearSequence => acc.linear_scan_in_loop += 1,
        ContainerLookupKind::Unknown => acc.ambiguous_contains_in_loop += 1,
    }
}

fn is_unambiguous_linear_scan(qualifier: Option<&str>, callee: &str) -> bool {
    matches!(callee, "find" | "findIndex" | "includes" | "indexOf" | "lastIndexOf" | "linear_search" | "Index")
        || (callee == "Contains" && qualifier.is_some_and(|q| q == "slices" || q.ends_with(".slices")))
}

fn is_direct_recursive_call(qualifier: Option<&str>, callee_short: &str, rctx: &RecursionContext<'_>) -> bool {
    if rctx.short_fn_name.is_empty() || callee_short != rctx.short_fn_name { return false; }
    let Some(q) = qualifier.map(str::trim).filter(|s| !s.is_empty()) else {
        return !rctx.has_explicit_self_owner || rctx.is_brace_method;
    };
    if matches!(q, "self" | "this" | "Self" | "cls") || rctx.go_receiver_var.as_deref() == Some(q) {
        return true;
    }
    rctx.owner_name.as_deref().is_some_and(|owner| !q.contains('.') && (q == owner || q.rsplit("::").next() == Some(owner)))
}

fn split_owner_and_short(fn_name: &str) -> (Option<&str>, &str) {
    if let Some((owner, short)) = fn_name.rsplit_once("::").or_else(|| fn_name.rsplit_once('.')) {
        (Some(owner.rsplit(['.', ':']).next().unwrap_or(owner)), short)
    } else {
        (None, fn_name)
    }
}

fn extract_enclosing_method_context(node: Node, source: &[u8]) -> (Option<String>, Option<String>, bool) {
    if node.kind() == "method_declaration" {
        if let Some(recv) = node.child_by_field_name("receiver") {
            let mut r_cur = recv.walk();
            for child in recv.children(&mut r_cur) {
                if child.kind() == "parameter_declaration" {
                    let rv = child.child_by_field_name("name").map(|n| node_text(n, source));
                    let owner = child.child_by_field_name("type").map(|t| clean_type_base(&node_text(t, source))).filter(|s| !s.is_empty());
                    return (owner, rv, false);
                }
            }
        }
    }
    let is_brace_method = (node.kind() == "method_declaration" && node.child_by_field_name("receiver").is_none())
        || (node.kind() == "function_definition" && node.parent().is_some_and(|p| p.kind() == "field_declaration_list"));
    let mut cur = node.parent();
    while let Some(p) = cur {
        match p.kind() {
            "impl_item" => return (p.child_by_field_name("type").map(|t| clean_type_base(&node_text(t, source))).filter(|s| !s.is_empty()), None, false),
            "class_declaration" | "abstract_class_declaration" | "class_definition" | "class_specifier" | "struct_specifier" => {
                return (p.child_by_field_name("name").map(|n| node_text(n, source)).filter(|s| !s.is_empty()), None, is_brace_method);
            }
            "program" | "source_file" | "module" | "translation_unit" => break,
            _ => {}
        }
        cur = p.parent();
    }
    (None, None, is_brace_method)
}

fn extract_call_target(node: Node, source: &[u8]) -> (Option<String>, String) {
    if node.kind() == "method_invocation" {
        let obj = node.child_by_field_name("object").map(|n| node_text(n, source)).filter(|s| !s.is_empty());
        let name = node.child_by_field_name("name").map(|n| node_text(n, source)).unwrap_or_default();
        return (obj, name);
    }
    if let Some(func) = node.child_by_field_name("function") {
        let target = if func.kind() == "generic_function" { func.child_by_field_name("function").unwrap_or(func) } else { func };
        if target.kind() == "identifier" { return (None, node_text(target, source)); }
        let fields = match target.kind() {
            "field_expression" => Some(("value", "field")),
            "member_expression" => Some(("object", "property")),
            "attribute" => Some(("object", "attribute")),
            "selector_expression" => Some(("operand", "field")),
            "scoped_identifier" => Some(("path", "name")),
            _ => None,
        };
        if let Some((qf, mf)) = fields {
            let q = target.child_by_field_name(qf).map(|n| node_text(n, source));
            let m = target.child_by_field_name(mf).map(|n| node_text(n, source)).unwrap_or_default();
            return (q, m);
        }
    }
    let raw = node_text(node, source);
    let head = raw.split('(').next().unwrap_or(&raw).split("::<").next().unwrap_or(&raw).trim();
    if let Some((q, m)) = head.rsplit_once("::").or_else(|| head.rsplit_once('.')) {
        (Some(q.trim().to_string()), m.trim().trim_end_matches('!').to_string())
    } else {
        (None, head.trim_end_matches('!').to_string())
    }
}

fn classify_python_in_operator(comp: Node, source: &[u8], rctx: &RecursionContext<'_>, local_types: &HashMap<String, String>, struct_fields: Option<&HashMap<String, String>>) -> Option<ContainerLookupKind> {
    let mut cursor = comp.walk();
    let mut saw_in = false;
    for child in comp.children(&mut cursor) {
        if !child.is_named() {
            let tok = child.utf8_text(source).unwrap_or("").trim();
            if tok == "in" || tok == "not in" { saw_in = true; }
        } else if saw_in {
            return Some(match child.kind() {
                "set" | "dictionary" | "set_comprehension" | "dictionary_comprehension" => ContainerLookupKind::FastLookup,
                "list" | "tuple" | "string" | "concatenated_string" | "list_comprehension" => ContainerLookupKind::LinearSequence,
                "identifier" | "attribute" => classify_receiver_type(&node_text(child, source), rctx, local_types, struct_fields),
                _ => ContainerLookupKind::Unknown,
            });
        }
    }
    None
}

fn classify_receiver_type(receiver: &str, rctx: &RecursionContext<'_>, local_types: &HashMap<String, String>, struct_fields: Option<&HashMap<String, String>>) -> ContainerLookupKind {
    let trimmed = receiver.trim();
    if let Some(ty) = local_types.get(trimmed) { return classify_container_type(ty); }
    if let Some(fields) = struct_fields {
        if let Some(ty) = fields.get(trimmed) { return classify_container_type(ty); }
        let leaf = trimmed.strip_prefix("self.").or_else(|| trimmed.strip_prefix("this.")).unwrap_or(trimmed);
        if let Some(ref owner) = rctx.owner_name {
            if let Some(ty) = fields.get(&format!("{owner}.{leaf}")) { return classify_container_type(ty); }
        }
        if let Some(ty) = fields.get(leaf) { return classify_container_type(ty); }
    }
    ContainerLookupKind::Unknown
}

fn classify_container_type(raw_ty: &str) -> ContainerLookupKind {
    let t = raw_ty.trim().trim_start_matches('&').trim();
    let t = t.strip_prefix("mut ").unwrap_or(t).trim();
    if t.starts_with("map[") { return ContainerLookupKind::FastLookup; }
    if t.starts_with('[') || t.ends_with("[]") { return ContainerLookupKind::LinearSequence; }
    match clean_type_base(t).as_str() {
        "HashSet" | "HashMap" | "BTreeSet" | "BTreeMap" | "Set" | "Map" | "set" | "dict" | "frozenset"
            | "IndexSet" | "IndexMap" | "LinkedHashSet" | "LinkedHashMap" | "TreeSet" | "TreeMap"
            | "unordered_set" | "unordered_map" => ContainerLookupKind::FastLookup,
        "Vec" | "VecDeque" | "LinkedList" | "String" | "str" | "Array" | "ReadonlyArray" | "List"
            | "ArrayList" | "list" | "tuple" | "vector" | "deque" | "string" | "string_view" => ContainerLookupKind::LinearSequence,
        _ => ContainerLookupKind::Unknown,
    }
}

fn clean_type_base(raw: &str) -> String {
    let s = raw.trim().trim_start_matches('&').trim();
    let s = s.strip_prefix("mut ").unwrap_or(s).trim().trim_start_matches('*').trim_start_matches("[]").trim();
    let before = s.split(['<', '[']).next().unwrap_or(s).trim();
    before.rsplit([':', '.']).next().unwrap_or(before).trim().to_string()
}

fn harvest_inline_types(node: Node, source: &[u8], is_root: bool, out: &mut HashMap<String, String>) {
    let kind = node.kind();
    if !is_root && is_function_boundary_kind(kind) { return; }
    match kind {
        "parameter" | "required_parameter" | "optional_parameter" | "typed_parameter"
        | "typed_default_parameter" | "parameter_declaration" | "formal_parameter" => {
            let name = node.child_by_field_name("pattern").or_else(|| node.child_by_field_name("name"))
                .or_else(|| { let mut c = node.walk(); let found = node.children(&mut c).find(|ch| ch.kind() == "identifier"); drop(c); found })
                .map(|n| node_text(n, source)).unwrap_or_default();
            if let Some(ty) = node.child_by_field_name("type") {
                let nc = name.trim_start_matches("mut ").trim().to_string();
                let tc = node_text(ty, source).trim_start_matches(':').trim().to_string();
                if !nc.is_empty() && !tc.is_empty() { out.entry(nc).or_insert(tc); }
            }
        }
        "let_declaration" | "variable_declarator" => {
            let name = node.child_by_field_name("pattern").or_else(|| node.child_by_field_name("name"))
                .map(|n| node_text(n, source).trim_start_matches("mut ").trim().to_string()).unwrap_or_default();
            if !name.is_empty() {
                if let Some(ty) = node.child_by_field_name("type") {
                    let tc = node_text(ty, source).trim_start_matches(':').trim().to_string();
                    if !tc.is_empty() { out.entry(name).or_insert(tc); }
                } else if let Some(val) = node.child_by_field_name("value") {
                    if let Some(inf) = infer_expr_container_type(val, source) { out.entry(name).or_insert_with(|| inf.to_string()); }
                }
            }
        }
        "local_variable_declaration" => {
            if let Some(ty) = node.child_by_field_name("type") {
                let tc = node_text(ty, source);
                let mut dc = node.walk();
                for ch in node.children(&mut dc) {
                    if ch.kind() == "variable_declarator" {
                        if let Some(nm) = ch.child_by_field_name("name") {
                            let nc = node_text(nm, source);
                            if !nc.is_empty() && !tc.is_empty() { out.entry(nc).or_insert_with(|| tc.clone()); }
                        }
                    }
                }
            }
        }
        "assignment" => {
            if let (Some(l), Some(r)) = (node.child_by_field_name("left"), node.child_by_field_name("right")) {
                if l.kind() == "identifier" {
                    if let Some(inf) = infer_expr_container_type(r, source) { out.entry(node_text(l, source)).or_insert_with(|| inf.to_string()); }
                }
            }
        }
        _ => {}
    }
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) { harvest_inline_types(child, source, false, out); }
}

fn infer_expr_container_type(expr: Node, source: &[u8]) -> Option<&'static str> {
    let txt = node_text(expr, source);
    match expr.kind() {
        "dictionary" | "dictionary_comprehension" => Some("dict"),
        "set" | "set_comprehension" => Some("set"),
        "list" | "list_comprehension" | "array" => Some("list"),
        "tuple" => Some("tuple"),
        "macro_invocation" if txt.starts_with("vec!") => Some("Vec"),
        "new_expression" | "object_creation_expression" => {
            if txt.contains("HashSet") { Some("HashSet") }
            else if txt.contains("HashMap") { Some("HashMap") }
            else if txt.contains("TreeSet") { Some("TreeSet") }
            else if txt.contains("TreeMap") { Some("TreeMap") }
            else if txt.contains("ArrayList") || txt.contains("LinkedList") { Some("List") }
            else if txt.starts_with("new Set") { Some("Set") }
            else if txt.starts_with("new Map") { Some("Map") }
            else { None }
        }
        "call" | "call_expression" => match txt.split('(').next().unwrap_or("").trim() {
            "set" | "frozenset" => Some("set"),
            "dict" => Some("dict"),
            "list" => Some("list"),
            "tuple" => Some("tuple"),
            h if h.ends_with("HashSet::new") || h.ends_with("HashSet::default") => Some("HashSet"),
            h if h.ends_with("HashMap::new") || h.ends_with("HashMap::default") => Some("HashMap"),
            h if h.ends_with("BTreeSet::new") => Some("BTreeSet"),
            h if h.ends_with("BTreeMap::new") => Some("BTreeMap"),
            h if h.ends_with("Vec::new") => Some("Vec"),
            _ => None,
        },
        _ => None,
    }
}

fn node_text(node: Node, source: &[u8]) -> String { node.utf8_text(source).unwrap_or("").trim().to_string() }

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with(lang: tree_sitter::Language, source: &str) -> tree_sitter::Tree {
        let mut p = tree_sitter::Parser::new();
        p.set_language(&lang).expect("set lang");
        p.parse(source, None).expect("parse")
    }

    fn find_call_node<'a>(root: Node<'a>, source: &[u8], prefix: &str) -> Node<'a> {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if matches!(node.kind(), "call_expression" | "call" | "method_invocation")
                && node.utf8_text(source).unwrap_or("").trim().starts_with(prefix) { return node; }
            let mut c = node.walk();
            for ch in node.children(&mut c) { stack.push(ch); }
        }
        panic!("call `{prefix}` not found");
    }

    fn find_fn_node<'a>(root: Node<'a>, kind: &str) -> Node<'a> {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if node.kind() == kind { return node; }
            let mut c = node.walk();
            for ch in node.children(&mut c) { stack.push(ch); }
        }
        panic!("node `{kind}` not found");
    }

    #[test]
    fn test_enclosing_loop_depth_rust_nested_and_boundaries() {
        let src = "fn d(xs: &[i32]) { call_out(); for x in xs { call_1(x); let cb = || { call_c(); while true { call_cl(); break; } }; fn inner() { call_n(); } while *x > 0 { loop { call_3(); break; } break; } cb(); inner(); } }";
        let (tree, b) = (parse_with(tree_sitter_rust::language(), src), src.as_bytes());
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), b, "call_out(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), b, "call_1(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), b, "call_3(")), 3);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), b, "call_c(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), b, "call_cl(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), b, "call_n(")), 0);
    }

    #[test]
    fn test_python_comprehensions_and_typed_in_operator() {
        let src = "def p(rows, seen: set[str], arr: list[str], unk):\n    a = [x for x in rows if x in seen]\n    b = {x: x for x in rows if x in arr}\n    c = {x for x in rows if x in unk}\n    d = (x for x in rows)\n    for r in rows:\n        e = [y for y in r]\n    return a, b, c, d, e\n";
        let tree = parse_with(tree_sitter_python::language(), src);
        let b = analyze_ast_complexity_metrics(find_fn_node(tree.root_node(), "function_definition"), src.as_bytes(), "p", None, None);
        assert_eq!((b.loop_count, b.max_loop_depth, b.linear_scan_in_loop, b.ambiguous_contains_in_loop), (6, 2, 1, 1));
    }

    #[test]
    fn test_wrapper_inner_call_not_recursive_and_self_call_is_recursive() {
        let rs = "impl Wrapper { pub fn foo(&self, x: i32) -> i32 { self.inner.foo(x) } pub fn bar(&self, x: i32) -> i32 { if x <= 0 { 0 } else { self.bar(x - 1) } } }";
        let (tree, bytes) = (parse_with(tree_sitter_rust::language(), rs), rs.as_bytes());
        let mut fns = Vec::new();
        let mut cur = tree.root_node().walk();
        for c in tree.root_node().children(&mut cur) {
            if let Some(body) = (c.kind() == "impl_item").then(|| c.child_by_field_name("body")).flatten() {
                let mut bc = body.walk();
                fns.extend(body.children(&mut bc).filter(|it| it.kind() == "function_item"));
            }
        }
        assert!(!analyze_ast_complexity_metrics(fns[0], bytes, "Wrapper::foo", None, None).is_recursive);
        assert!(analyze_ast_complexity_metrics(fns[1], bytes, "Wrapper::bar", None, None).is_recursive);
    }

    #[test]
    fn test_rust_hashset_vs_vec_vs_unknown_contains() {
        let rs = "fn check(xs: &[i32], s: &HashSet<i32>, v: &Vec<i32>, u: &Custom) { for x in xs { let _ = (s.contains(x), v.contains(x), u.contains(x)); } }";
        let tree = parse_with(tree_sitter_rust::language(), rs);
        let b = analyze_ast_complexity_metrics(find_fn_node(tree.root_node(), "function_item"), rs.as_bytes(), "check", None, None);
        assert_eq!((b.linear_scan_in_loop, b.ambiguous_contains_in_loop), (1, 1));
    }

    #[test]
    fn test_enclosing_loop_depth_go_cpp_java() {
        let go = "package main\nfunc run(xs []int) { for _, x := range xs { for i := 0; i < x; i++ { goNested() }; fn := func() { goInLiteral() }; fn() } }";
        let go_t = parse_with(tree_sitter_go::language(), go);
        assert_eq!(enclosing_loop_depth(find_call_node(go_t.root_node(), go.as_bytes(), "goNested(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(go_t.root_node(), go.as_bytes(), "goInLiteral(")), 0);
        let cpp = "void run(int* xs) { for (auto x : xs) { while (x > 0) { cppNested(); break; } auto cb = [&]() { cppInLambda(); }; cb(); } }";
        let cpp_t = parse_with(tree_sitter_cpp::language(), cpp);
        assert_eq!(enclosing_loop_depth(find_call_node(cpp_t.root_node(), cpp.as_bytes(), "cppNested(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(cpp_t.root_node(), cpp.as_bytes(), "cppInLambda(")), 0);
        let java = "class W { void run(java.util.List<String> xs) { for (String s : xs) { do { javaNested(); } while (false); Runnable r = () -> javaInLambda(); r.run(); } } }";
        let java_t = parse_with(tree_sitter_java::language(), java);
        assert_eq!(enclosing_loop_depth(find_call_node(java_t.root_node(), java.as_bytes(), "javaNested(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(java_t.root_node(), java.as_bytes(), "javaInLambda(")), 0);
    }
}

//! # Expression-Position Tree-sitter CST Mutator
//!
//! Generates exact byte-span mutants for Rust, TypeScript/JavaScript, and Python
//! strictly inside non-test function/method bodies and strictly in expression position.

use super::{Mutant, MutantKind};
use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::ts_parser::ParsedModule;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use tree_sitter::{Node, Parser};
use super::cst_rules::{
    enters_status_context, extract_fn_name, has_cfg_test_attr, has_py_test_decorator,
    has_status_hint, http_status_swap, is_excluded_subtree, is_falsy_py, is_falsy_ts,
    is_loop_node, is_nested_fn, is_numeric_operand, is_rust_const_fn, is_rust_test_fn,
    is_ts_test_call, lang_for_path, MutLang,
};
pub use super::cst_rules::supported_mutation_ext;

/// Generate all safe expression-position CST mutants for a supported source file.
pub fn generate_mutants(source: &str, file_path: &str) -> Vec<Mutant> {
    generate_mutants_for_ranges(source, file_path, None, None)
}

/// Generate safe expression-position CST mutants using an already-parsed `ParsedModule` for numeric type guards.
pub fn generate_mutants_with_types(
    source: &str,
    file_path: &str,
    target_ranges: Option<&[(usize, usize)]>,
    parsed: &ParsedModule,
) -> Vec<Mutant> {
    generate_mutants_for_ranges(source, file_path, target_ranges, Some(parsed))
}

/// Generate safe expression-position CST mutants restricted to optional inclusive 1-based line ranges.
pub fn generate_mutants_for_ranges(
    source: &str,
    file_path: &str,
    target_ranges: Option<&[(usize, usize)]>,
    parsed: Option<&ParsedModule>,
) -> Vec<Mutant> {
    let path = Path::new(file_path);
    let Some(lang) = lang_for_path(path) else {
        return Vec::new();
    };
    let Ok(ts_lang) = LanguageDispatcher::language_for_path(path) else {
        return Vec::new();
    };
    let mut parser = Parser::new();
    if parser.set_language(&ts_lang).is_err() {
        return Vec::new();
    }
    let Some(tree) = parser.parse(source, None) else {
        return Vec::new();
    };

    let owned_parsed;
    let parsed_ref = match parsed {
        Some(p) => Some(p),
        None if source.contains('+') || source.contains('-') => {
            owned_parsed = LanguageDispatcher::new()
                .ok()
                .and_then(|mut d| d.parse_source(path, source).ok());
            owned_parsed.as_ref()
        }
        None => None,
    };

    let mut ctx = WalkCtx {
        source,
        file_path,
        lang,
        target_ranges,
        fn_types: build_fn_type_index(parsed_ref),
        out: Vec::new(),
        seen_ids: HashSet::new(),
    };
    ctx.walk_top(tree.root_node());
    ctx.out
}

fn build_fn_type_index(parsed: Option<&ParsedModule>) -> Vec<(usize, usize, HashMap<String, String>)> {
    let Some(module) = parsed else {
        return Vec::new();
    };
    let mut spans: HashMap<&crate::graph::schema::NodeId, (usize, usize)> = HashMap::new();
    for n in &module.functions {
        spans.insert(&n.id, (n.location.start_line, n.location.end_line));
    }
    let mut grouped: HashMap<(usize, usize), HashMap<String, String>> = HashMap::new();
    for (fn_id, var_name, ty_name) in &module.local_types {
        if let Some(&span) = spans.get(fn_id) {
            grouped
                .entry(span)
                .or_default()
                .insert(var_name.clone(), ty_name.clone());
        }
    }
    grouped.into_iter().map(|((s, e), m)| (s, e, m)).collect()
}

struct WalkCtx<'a> {
    source: &'a str,
    file_path: &'a str,
    lang: MutLang,
    target_ranges: Option<&'a [(usize, usize)]>,
    fn_types: Vec<(usize, usize, HashMap<String, String>)>,
    out: Vec<Mutant>,
    seen_ids: HashSet<u64>,
}

struct FnState {
    name: String,
    types: HashMap<String, String>,
    in_status_ctx: bool,
}

impl<'a> WalkCtx<'a> {
    fn slice(&self, node: Node<'_>) -> &'a str {
        &self.source[node.start_byte()..node.end_byte()]
    }

    fn overlaps_target(&self, start_line: usize, end_line: usize) -> bool {
        let Some(ranges) = self.target_ranges else {
            return true;
        };
        let end = end_line.max(start_line);
        ranges.iter().any(|&(s, e)| start_line <= e && end >= s)
    }

    fn push_mutant(&mut self, mutant: Option<Mutant>) {
        if let Some(m) = mutant {
            if self.seen_ids.insert(m.id) {
                self.out.push(m);
            }
        }
    }

    fn types_for_fn(&self, start_line: usize, end_line: usize) -> HashMap<String, String> {
        let mut map = HashMap::new();
        for (s, e, entries) in &self.fn_types {
            if *s <= end_line && start_line <= *e {
                for (k, v) in entries {
                    map.insert(k.clone(), v.clone());
                }
            }
        }
        map
    }

    fn walk_top(&mut self, node: Node<'_>) {
        if !self.overlaps_target(node.start_position().row + 1, node.end_position().row + 1) {
            return;
        }
        let kind = node.kind();

        // Skip entire compile-time/test/excluded top-level subtrees
        match self.lang {
            MutLang::Rust => {
                if matches!(
                    kind,
                    "const_item"
                        | "static_item"
                        | "attribute_item"
                        | "inner_attribute_item"
                        | "macro_invocation"
                        | "line_comment"
                        | "block_comment"
                        | "struct_item"
                        | "enum_item"
                        | "trait_item"
                        | "type_item"
                ) {
                    return;
                }
                if kind == "mod_item" && has_cfg_test_attr(node, self.source) {
                    return;
                }
                if kind == "function_item" {
                    if is_rust_const_fn(node, self.source) || is_rust_test_fn(node, self.source) {
                        return;
                    }
                    let fn_name = extract_fn_name(node, self.source, self.lang);
                    let start = node.start_position().row + 1;
                    let end = node.end_position().row + 1;
                    let state = FnState {
                        name: fn_name,
                        types: self.types_for_fn(start, end),
                        in_status_ctx: false,
                    };
                    if let Some(body) = node.child_by_field_name("body") {
                        self.walk_expr_subtree(body, &state);
                    }
                    return;
                }
            }
            MutLang::TsJs => {
                if matches!(
                    kind,
                    "type_alias_declaration"
                        | "interface_declaration"
                        | "type_annotation"
                        | "comment"
                        | "decorator"
                ) {
                    return;
                }
                if is_ts_test_call(node, self.source) {
                    return;
                }
                if matches!(
                    kind,
                    "function_declaration"
                        | "function_expression"
                        | "arrow_function"
                        | "method_definition"
                        | "generator_function"
                        | "generator_function_declaration"
                ) {
                    let fn_name = extract_fn_name(node, self.source, self.lang);
                    let start = node.start_position().row + 1;
                    let end = node.end_position().row + 1;
                    let state = FnState {
                        name: fn_name,
                        types: self.types_for_fn(start, end),
                        in_status_ctx: false,
                    };
                    if let Some(body) = node.child_by_field_name("body") {
                        self.walk_expr_subtree(body, &state);
                    }
                    return;
                }
            }
            MutLang::Python => {
                if matches!(kind, "decorator" | "comment") {
                    return;
                }
                if kind == "class_definition" {
                    let cname = node
                        .child_by_field_name("name")
                        .map(|n| self.slice(n))
                        .unwrap_or("");
                    if cname.starts_with("Test") {
                        return;
                    }
                }
                if kind == "function_definition" {
                    let fn_name = extract_fn_name(node, self.source, self.lang);
                    if fn_name.starts_with("test_") || has_py_test_decorator(node, self.source) {
                        return;
                    }
                    let start = node.start_position().row + 1;
                    let end = node.end_position().row + 1;
                    let state = FnState {
                        name: fn_name,
                        types: self.types_for_fn(start, end),
                        in_status_ctx: false,
                    };
                    if let Some(body) = node.child_by_field_name("body") {
                        self.walk_expr_subtree(body, &state);
                    }
                    return;
                }
            }
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.walk_top(child);
        }
    }

    fn walk_expr_subtree(&mut self, node: Node<'_>, fn_state: &FnState) {
        let start_line = node.start_position().row + 1;
        let end_line = node.end_position().row + 1;
        if !self.overlaps_target(start_line, end_line) {
            return;
        }
        let kind = node.kind();

        // 1. Universal excluded subtrees (patterns, types, const/static/unsafe, macros, decorators, literals, comments)
        if is_excluded_subtree(self.lang, node, self.source) {
            return;
        }

        // Nested function definitions: check nested test/const fn boundaries cleanly
        if is_nested_fn(self.lang, kind) {
            self.walk_top(node);
            return;
        }

        // 2. Handle loop statements: NEVER mutate loop headers/conditions; recurse into body only
        if is_loop_node(self.lang, kind) {
            if let Some(body) = node.child_by_field_name("body") {
                self.walk_expr_subtree(body, fn_state);
            }
            return;
        }

        // 3. Handle selective field recursion for declarations/patterns/type casts/match arms
        if self.recurse_selective_fields(node, fn_state) {
            return;
        }

        // 4. Emit expression-position mutations for this node
        self.try_mutate_node(node, fn_state);

        // 5. Propagate HTTP status context into status call args / status property values / status assignments
        let child_status_ctx = fn_state.in_status_ctx || enters_status_context(node, self.source);
        if child_status_ctx != fn_state.in_status_ctx {
            let sub_state = FnState {
                name: fn_state.name.clone(),
                types: fn_state.types.clone(),
                in_status_ctx: true,
            };
            self.recurse_call_or_assign_rhs(node, &sub_state);
            return;
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.walk_expr_subtree(child, fn_state);
        }
    }

    fn recurse_selective_fields(&mut self, node: Node<'_>, fn_state: &FnState) -> bool {
        let kind = node.kind();
        match (self.lang, kind) {
            // Rust let_declaration: mutate initializer only (skip pattern + type)
            (MutLang::Rust, "let_declaration") => {
                let status_ctx = node
                    .child_by_field_name("pattern")
                    .is_some_and(|p| has_status_hint(self.slice(p)));
                let next = if status_ctx && !fn_state.in_status_ctx {
                    FnState {
                        name: fn_state.name.clone(),
                        types: fn_state.types.clone(),
                        in_status_ctx: true,
                    }
                } else {
                    FnState {
                        name: fn_state.name.clone(),
                        types: fn_state.types.clone(),
                        in_status_ctx: fn_state.in_status_ctx,
                    }
                };
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_expr_subtree(val, &next);
                }
                if let Some(alt) = node.child_by_field_name("alternative") {
                    self.walk_expr_subtree(alt, fn_state);
                }
                true
            }
            // Rust match_arm: skip pattern, mutate guard & body value only
            (MutLang::Rust, "match_arm") => {
                if let Some(pat) = node.child_by_field_name("pattern") {
                    if let Some(cond) = pat.child_by_field_name("condition") {
                        self.walk_expr_subtree(cond, fn_state);
                    }
                }
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_expr_subtree(val, fn_state);
                }
                true
            }
            // Rust `if let Some(x) = expr`: skip pattern, mutate `value` expression only
            (MutLang::Rust, "let_condition") => {
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_expr_subtree(val, fn_state);
                }
                true
            }
            // Rust `expr as Type` / TS `expr as Type`: mutate `value`/LHS only, skip type RHS
            (MutLang::Rust, "type_cast_expression") => {
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_expr_subtree(val, fn_state);
                }
                true
            }
            (MutLang::TsJs, "as_expression" | "satisfies_expression") => {
                if let Some(lhs) = node.named_child(0) {
                    self.walk_expr_subtree(lhs, fn_state);
                }
                true
            }
            // TS variable_declarator: skip LHS pattern/name and type, mutate value only
            (MutLang::TsJs, "variable_declarator") => {
                let status_ctx = node
                    .child_by_field_name("name")
                    .is_some_and(|n| has_status_hint(self.slice(n)));
                if let Some(val) = node.child_by_field_name("value") {
                    if status_ctx && !fn_state.in_status_ctx {
                        let sub = FnState {
                            name: fn_state.name.clone(),
                            types: fn_state.types.clone(),
                            in_status_ctx: true,
                        };
                        self.walk_expr_subtree(val, &sub);
                    } else {
                        self.walk_expr_subtree(val, fn_state);
                    }
                }
                true
            }
            (MutLang::TsJs, "assignment_pattern") => {
                if let Some(right) = node.child_by_field_name("right") {
                    self.walk_expr_subtree(right, fn_state);
                }
                true
            }
            // Python case_clause: skip pattern, mutate guard & consequence only
            (MutLang::Python, "case_clause") => {
                if let Some(guard) = node.child_by_field_name("guard") {
                    self.walk_expr_subtree(guard, fn_state);
                }
                if let Some(body) = node.child_by_field_name("consequence") {
                    self.walk_expr_subtree(body, fn_state);
                }
                true
            }
            (MutLang::Python, "assignment" | "augmented_assignment") => {
                let status_ctx = node
                    .child_by_field_name("left")
                    .is_some_and(|l| has_status_hint(self.slice(l)));
                if let Some(right) = node.child_by_field_name("right") {
                    if status_ctx && !fn_state.in_status_ctx {
                        let sub = FnState {
                            name: fn_state.name.clone(),
                            types: fn_state.types.clone(),
                            in_status_ctx: true,
                        };
                        self.walk_expr_subtree(right, &sub);
                    } else {
                        self.walk_expr_subtree(right, fn_state);
                    }
                }
                true
            }
            _ => false,
        }
    }

    fn recurse_call_or_assign_rhs(&mut self, node: Node<'_>, sub_state: &FnState) {
        match node.kind() {
            "call_expression" | "call" => {
                if let Some(args) = node.child_by_field_name("arguments") {
                    self.walk_expr_subtree(args, sub_state);
                }
            }
            "pair" | "field_initializer" | "keyword_argument" => {
                if let Some(val) = node.child_by_field_name("value") {
                    self.walk_expr_subtree(val, sub_state);
                }
            }
            "assignment_expression" => {
                if let Some(rhs) = node.child_by_field_name("right") {
                    self.walk_expr_subtree(rhs, sub_state);
                }
            }
            _ => {
                let mut cursor = node.walk();
                for child in node.children(&mut cursor) {
                    self.walk_expr_subtree(child, sub_state);
                }
            }
        }
    }

    fn try_mutate_node(&mut self, node: Node<'_>, fn_state: &FnState) {
        let kind = node.kind();
        let start_line = node.start_position().row + 1;
        let end_line = node.end_position().row + 1;

        match (self.lang, kind) {
            // 1. Binary comparison, logical, and numeric-guarded `+` / `-`
            (_, "binary_expression" | "boolean_operator" | "comparison_operator") => {
                self.mutate_binary_op(node, fn_state);
            }
            // 2. Boolean literals (expression position only)
            (MutLang::Rust | MutLang::TsJs, "boolean_literal" | "true" | "false") => {
                let orig = self.slice(node);
                let flipped = match orig {
                    "true" => "false",
                    "false" => "true",
                    _ => return,
                };
                self.push_mutant(Mutant::from_cst_expr(
                    self.file_path,
                    start_line,
                    end_line,
                    MutantKind::LogicalFlip {
                        original: orig.to_string(),
                        mutated: flipped.to_string(),
                    },
                    self.source,
                    node.start_byte(),
                    node.end_byte(),
                    flipped.to_string(),
                    node.start_byte(),
                    node.end_byte(),
                    orig.to_string(),
                    flipped.to_string(),
                ));
            }
            (MutLang::Python, "true" | "false") => {
                let orig = self.slice(node);
                let flipped = match orig {
                    "True" => "False",
                    "False" => "True",
                    _ => return,
                };
                self.push_mutant(Mutant::from_cst_expr(
                    self.file_path,
                    start_line,
                    end_line,
                    MutantKind::LogicalFlip {
                        original: orig.to_string(),
                        mutated: flipped.to_string(),
                    },
                    self.source,
                    node.start_byte(),
                    node.end_byte(),
                    flipped.to_string(),
                    node.start_byte(),
                    node.end_byte(),
                    orig.to_string(),
                    flipped.to_string(),
                ));
            }
            // 3. Rust `Some(expr)` -> `None` (expression position only)
            (MutLang::Rust, "call_expression") => {
                let is_some = node
                    .child_by_field_name("function")
                    .is_some_and(|f| self.slice(f) == "Some");
                let has_arg = node
                    .child_by_field_name("arguments")
                    .is_some_and(|a| a.named_child_count() == 1);
                if is_some && has_arg {
                    let orig = self.slice(node).to_string();
                    self.push_mutant(Mutant::from_cst_expr(
                        self.file_path,
                        start_line,
                        end_line,
                        MutantKind::ReturnNull {
                            function_name: fn_state.name.clone(),
                        },
                        self.source,
                        node.start_byte(),
                        node.end_byte(),
                        "None".to_string(),
                        node.start_byte(),
                        node.end_byte(),
                        orig,
                        "None".to_string(),
                    ));
                }
            }
            // 4. Language-safe return mutants
            (MutLang::TsJs, "return_statement") => {
                let Some(val) = node.named_child(0) else {
                    return;
                };
                let orig = self.slice(val).trim();
                if is_falsy_ts(orig) {
                    return;
                }
                self.push_mutant(Mutant::from_cst_expr(
                    self.file_path,
                    val.start_position().row + 1,
                    val.end_position().row + 1,
                    MutantKind::ReturnNull {
                        function_name: fn_state.name.clone(),
                    },
                    self.source,
                    val.start_byte(),
                    val.end_byte(),
                    "null".to_string(),
                    val.start_byte(),
                    val.end_byte(),
                    orig.to_string(),
                    "null".to_string(),
                ));
            }
            (MutLang::Python, "return_statement") => {
                let Some(val) = node.named_child(0) else {
                    return;
                };
                let orig = self.slice(val).trim();
                if is_falsy_py(orig) {
                    return;
                }
                self.push_mutant(Mutant::from_cst_expr(
                    self.file_path,
                    val.start_position().row + 1,
                    val.end_position().row + 1,
                    MutantKind::ReturnNull {
                        function_name: fn_state.name.clone(),
                    },
                    self.source,
                    val.start_byte(),
                    val.end_byte(),
                    "None".to_string(),
                    val.start_byte(),
                    val.end_byte(),
                    orig.to_string(),
                    "None".to_string(),
                ));
            }
            // Rust `return true` <-> `return false` (NEVER `return null;`)
            (MutLang::Rust, "return_expression") => {
                if let Some(val) = node.named_child(0) {
                    let orig = self.slice(val).trim();
                    let flipped = match orig {
                        "true" => "false",
                        "false" => "true",
                        _ => return,
                    };
                    self.push_mutant(Mutant::from_cst_expr(
                        self.file_path,
                        val.start_position().row + 1,
                        val.end_position().row + 1,
                        MutantKind::ReturnFalsy {
                            function_name: fn_state.name.clone(),
                        },
                        self.source,
                        val.start_byte(),
                        val.end_byte(),
                        flipped.to_string(),
                        val.start_byte(),
                        val.end_byte(),
                        orig.to_string(),
                        flipped.to_string(),
                    ));
                }
            }
            // 5. HTTP status swaps (strictly inside status calls, props, assignments, or status-named returns)
            (_, "integer_literal" | "number" | "integer") => {
                let in_status_return = fn_state.in_status_ctx
                    || (has_status_hint(&fn_state.name)
                        && node
                            .parent()
                            .is_some_and(|p| matches!(p.kind(), "return_statement" | "return_expression")));
                if !in_status_return {
                    return;
                }
                let raw = self.slice(node).trim();
                let Ok(code) = raw.parse::<u16>() else {
                    return;
                };
                if let Some(swapped) = http_status_swap(code) {
                    let swapped_s = swapped.to_string();
                    self.push_mutant(Mutant::from_cst_expr(
                        self.file_path,
                        start_line,
                        end_line,
                        MutantKind::HttpStatusSwap {
                            original_status: code,
                            mutated_status: swapped,
                        },
                        self.source,
                        node.start_byte(),
                        node.end_byte(),
                        swapped_s.clone(),
                        node.start_byte(),
                        node.end_byte(),
                        raw.to_string(),
                        swapped_s,
                    ));
                }
            }
            _ => {}
        }
    }

    fn mutate_binary_op(&mut self, node: Node<'_>, fn_state: &FnState) {
        // Skip Python chained comparisons (`a < b < c`) where child count > 3
        if node.kind() == "comparison_operator" && node.child_count() != 3 {
            return;
        }
        let Some(left) = node.child_by_field_name("left").or_else(|| node.child(0)) else {
            return;
        };
        let Some(op) = node
            .child_by_field_name("operator")
            .or_else(|| node.child(1))
        else {
            return;
        };
        let Some(right) = node.child_by_field_name("right").or_else(|| node.child(2)) else {
            return;
        };

        let op_text = self.slice(op).trim();
        let (mut_op, kind) = match op_text {
            ">=" => ("<", MutantKind::ConditionFlip { original: ">=".into(), mutated: "<".into() }),
            "<=" => (">", MutantKind::ConditionFlip { original: "<=".into(), mutated: ">".into() }),
            "==" => ("!=", MutantKind::ConditionFlip { original: "==".into(), mutated: "!=".into() }),
            "!=" => ("==", MutantKind::ConditionFlip { original: "!=".into(), mutated: "==".into() }),
            "===" => ("!==", MutantKind::ConditionFlip { original: "===".into(), mutated: "!==".into() }),
            "!==" => ("===", MutantKind::ConditionFlip { original: "!==".into(), mutated: "===".into() }),
            ">" => (">=", MutantKind::ConditionFlip { original: ">".into(), mutated: ">=".into() }),
            "<" => ("<=", MutantKind::ConditionFlip { original: "<".into(), mutated: "<=".into() }),
            "&&" => ("||", MutantKind::LogicalFlip { original: "&&".into(), mutated: "||".into() }),
            "||" => ("&&", MutantKind::LogicalFlip { original: "||".into(), mutated: "&&".into() }),
            "and" => ("or", MutantKind::LogicalFlip { original: "and".into(), mutated: "or".into() }),
            "or" => ("and", MutantKind::LogicalFlip { original: "or".into(), mutated: "and".into() }),
            "+" | "-" => {
                if !is_numeric_operand(left, self.source, &fn_state.types)
                    && !is_numeric_operand(right, self.source, &fn_state.types)
                {
                    return;
                }
                let flipped = if op_text == "+" { "-" } else { "+" };
                (
                    flipped,
                    MutantKind::BoundaryShift {
                        original: op_text.into(),
                        mutated: flipped.into(),
                    },
                )
            }
            _ => return,
        };

        let expr_start = node.start_byte();
        let expr_end = node.end_byte();
        let op_start = op.start_byte();
        let op_end = op.end_byte();
        let orig_expr = self.source[expr_start..expr_end].to_string();
        let rel_start = op_start - expr_start;
        let rel_end = op_end - expr_start;
        let mut mutated_expr = String::with_capacity(orig_expr.len() + mut_op.len());
        mutated_expr.push_str(&orig_expr[..rel_start]);
        mutated_expr.push_str(mut_op);
        mutated_expr.push_str(&orig_expr[rel_end..]);

        self.push_mutant(Mutant::from_cst_expr(
            self.file_path,
            op.start_position().row + 1,
            op.end_position().row + 1,
            kind,
            self.source,
            op_start,
            op_end,
            mut_op.to_string(),
            expr_start,
            expr_end,
            orig_expr,
            mutated_expr,
        ));
    }
}


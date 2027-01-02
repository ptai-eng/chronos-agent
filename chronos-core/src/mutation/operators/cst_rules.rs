//! Language-specific exclusion rules, numeric type guards, and helper predicates
//! (split from `cst_mutator.rs` per ADR-005).

use std::collections::HashMap;
use std::path::Path;
use tree_sitter::Node;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MutLang {
    Rust,
    TsJs,
    Python,
}

/// Return normalized mutation language extension if supported (`rs`, `ts`, `tsx`, `js`, `jsx`, `mjs`, `cjs`, `py`).
pub fn supported_mutation_ext(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rs"),
        "ts" => Some("ts"),
        "tsx" => Some("tsx"),
        "js" => Some("js"),
        "jsx" => Some("jsx"),
        "mjs" => Some("mjs"),
        "cjs" => Some("cjs"),
        "py" => Some("py"),
        _ => None,
    }
}

pub(crate) fn lang_for_path(path: &Path) -> Option<MutLang> {
    match supported_mutation_ext(path)? {
        "rs" => Some(MutLang::Rust),
        "py" => Some(MutLang::Python),
        _ => Some(MutLang::TsJs),
    }
}


pub(crate) fn is_nested_fn(lang: MutLang, kind: &str) -> bool {
    match lang {
        MutLang::Rust => kind == "function_item",
        MutLang::TsJs => matches!(
            kind,
            "function_declaration"
                | "function_expression"
                | "arrow_function"
                | "method_definition"
                | "generator_function"
                | "generator_function_declaration"
        ),
        MutLang::Python => kind == "function_definition",
    }
}


pub(crate) fn is_loop_node(lang: MutLang, kind: &str) -> bool {
    match lang {
        MutLang::Rust => matches!(
            kind,
            "for_expression" | "while_expression" | "while_let_expression"
        ),
        MutLang::TsJs => matches!(
            kind,
            "for_statement" | "for_in_statement" | "while_statement" | "do_statement"
        ),
        MutLang::Python => matches!(kind, "for_statement" | "while_statement"),
    }
}


pub(crate) fn is_excluded_subtree(lang: MutLang, node: Node<'_>, source: &str) -> bool {
    let kind = node.kind();
    match lang {
        MutLang::Rust => matches!(
            kind,
            "const_item"
                | "static_item"
                | "unsafe_block"
                | "macro_invocation"
                | "attribute_item"
                | "inner_attribute_item"
                | "line_comment"
                | "block_comment"
                | "string_literal"
                | "raw_string_literal"
                | "char_literal"
                | "match_pattern"
                | "or_pattern"
                | "tuple_pattern"
                | "struct_pattern"
                | "tuple_struct_pattern"
                | "slice_pattern"
                | "ref_pattern"
                | "mut_pattern"
                | "captured_pattern"
                | "remaining_field_pattern"
                | "range_pattern"
                | "literal_pattern"
                | "type_parameters"
                | "type_arguments"
                | "type_identifier"
                | "scoped_type_identifier"
                | "generic_type"
                | "reference_type"
                | "array_type"
                | "tuple_type"
                | "function_type"
                | "where_clause"
                | "trait_bounds"
                | "return_type"
                | "type_item"
                | "struct_item"
                | "enum_item"
                | "trait_item"
                | "closure_parameters"
        ),
        MutLang::TsJs => {
            if is_ts_test_call(node, source) {
                return true;
            }
            matches!(
                kind,
                "comment"
                    | "string"
                    | "template_string"
                    | "regex"
                    | "decorator"
                    | "type_annotation"
                    | "type_alias_declaration"
                    | "interface_declaration"
                    | "generic_type"
                    | "literal_type"
                    | "type_parameters"
                    | "type_arguments"
                    | "implements_clause"
                    | "extends_clause"
                    | "object_pattern"
                    | "array_pattern"
                    | "rest_pattern"
                    | "required_parameter"
                    | "optional_parameter"
            )
        }
        MutLang::Python => matches!(
            kind,
            "comment"
                | "string"
                | "concatenated_string"
                | "decorator"
                | "type"
                | "pattern"
                | "pattern_list"
                | "tuple_pattern"
                | "list_pattern"
                | "case_pattern"
                | "keyword_pattern"
                | "dict_pattern"
                | "class_pattern"
        ),
    }
}


pub(crate) fn enters_status_context(node: Node<'_>, source: &str) -> bool {
    match node.kind() {
        "call_expression" | "call" => node
            .child_by_field_name("function")
            .is_some_and(|f| has_status_hint(node_slice(source, f))),
        "pair" | "field_initializer" | "keyword_argument" => {
            let key = node
                .child_by_field_name("key")
                .or_else(|| node.child_by_field_name("field"))
                .or_else(|| node.child_by_field_name("name"));
            key.is_some_and(|k| has_status_hint(node_slice(source, k)))
        }
        "assignment_expression" => node
            .child_by_field_name("left")
            .is_some_and(|l| has_status_hint(node_slice(source, l))),
        _ => false,
    }
}


pub(crate) fn node_slice<'a>(source: &'a str, node: Node<'_>) -> &'a str {
    &source[node.start_byte()..node.end_byte()]
}

pub(crate) fn unwrap_parens(mut node: Node<'_>) -> Node<'_> {
    while node.kind() == "parenthesized_expression" {
        if let Some(inner) = node.named_child(0) {
            node = inner;
        } else {
            break;
        }
    }
    node
}

pub(crate) fn is_numeric_operand(raw: Node<'_>, source: &str, types: &HashMap<String, String>) -> bool {
    let node = unwrap_parens(raw);
    match node.kind() {
        "integer_literal" | "float_literal" | "number" | "integer" | "float" => true,
        "unary_expression" | "unary_operator" => node
            .named_child(0)
            .is_some_and(|c| is_numeric_operand(c, source, types)),
        "identifier" => {
            let ident = &source[node.start_byte()..node.end_byte()];
            types.get(ident).is_some_and(|t| is_known_numeric_type(t))
        }
        _ => false,
    }
}

pub(crate) fn is_known_numeric_type(ty: &str) -> bool {
    let clean = ty.trim().trim_start_matches('&').trim_start_matches("mut ").trim();
    matches!(
        clean,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "isize"
            | "usize"
            | "f32"
            | "f64"
            | "number"
            | "int"
            | "float"
    )
}

pub(crate) fn http_status_swap(code: u16) -> Option<u16> {
    match code {
        200 => Some(500),
        201 => Some(400),
        204 => Some(500),
        401 | 403 | 404 => Some(200),
        _ => None,
    }
}

pub(crate) fn has_status_hint(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("status")
}

pub(crate) fn is_falsy_ts(expr: &str) -> bool {
    matches!(
        expr,
        "" | "null" | "undefined" | "false" | "0" | "\"\"" | "''" | "``"
    ) || expr.starts_with("void ")
}

pub(crate) fn is_falsy_py(expr: &str) -> bool {
    matches!(
        expr,
        "" | "None" | "False" | "0" | "\"\"" | "''" | "[]" | "{}" | "()"
    )
}

pub(crate) fn extract_fn_name(node: Node<'_>, source: &str, lang: MutLang) -> String {
    if let Some(name) = node.child_by_field_name("name") {
        return source[name.start_byte()..name.end_byte()].trim().to_string();
    }
    if lang == MutLang::TsJs {
        if let Some(parent) = node.parent() {
            if parent.kind() == "variable_declarator" {
                if let Some(name) = parent.child_by_field_name("name") {
                    return source[name.start_byte()..name.end_byte()].trim().to_string();
                }
            }
        }
    }
    "anonymous".to_string()
}

pub(crate) fn is_rust_const_fn(node: Node<'_>, source: &str) -> bool {
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        if child.kind() == "const" {
            return true;
        }
        if child.kind() == "function_modifiers" {
            let txt = &source[child.start_byte()..child.end_byte()];
            if txt.split_whitespace().any(|tok| tok == "const") {
                return true;
            }
        }
    }
    false
}

pub(crate) fn has_cfg_test_attr(node: Node<'_>, source: &str) -> bool {
    let mut prev = node.prev_sibling();
    while let Some(sib) = prev {
        if sib.kind() == "attribute_item" {
            let txt = &source[sib.start_byte()..sib.end_byte()];
            if txt.contains("cfg") && txt.contains("test") {
                return true;
            }
            prev = sib.prev_sibling();
        } else {
            break;
        }
    }
    false
}

pub(crate) fn is_rust_test_fn(node: Node<'_>, source: &str) -> bool {
    let mut prev = node.prev_sibling();
    while let Some(sib) = prev {
        if sib.kind() == "attribute_item" {
            let txt = &source[sib.start_byte()..sib.end_byte()];
            if txt.contains("test") {
                return true;
            }
            prev = sib.prev_sibling();
        } else {
            break;
        }
    }
    false
}

pub(crate) fn has_py_test_decorator(node: Node<'_>, source: &str) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    if parent.kind() != "decorated_definition" {
        return false;
    }
    let mut cursor = parent.walk();
    for child in parent.children(&mut cursor) {
        if child.kind() == "decorator" {
            let txt = source[child.start_byte()..child.end_byte()].to_ascii_lowercase();
            if txt.contains("pytest") || txt.contains("unittest") {
                return true;
            }
        }
    }
    false
}

pub(crate) fn is_ts_test_call(node: Node<'_>, source: &str) -> bool {
    if node.kind() != "call_expression" {
        return false;
    }
    let Some(callee) = node.child_by_field_name("function") else {
        return false;
    };
    let text = source[callee.start_byte()..callee.end_byte()].trim();
    let head = text.split('.').next().unwrap_or("");
    matches!(
        head,
        "it" | "test" | "describe" | "beforeEach" | "afterEach" | "beforeAll" | "afterAll"
    )
}

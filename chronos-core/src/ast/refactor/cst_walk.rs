use super::RefSite;
use crate::ast::edit::ByteSpan;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[allow(clippy::too_many_arguments)]
pub(super) fn collect_file_sites_from_cst(
    root: tree_sitter::Node<'_>,
    source: &str,
    abs_path: &Path,
    rel_path: &str,
    old_short: &str,
    enclosing_type: Option<&str>,
    defining_stem: &str,
    target_decl_ident: Option<ByteSpan>,
    verified_lines: Option<&HashSet<usize>>,
    imports_target_module: bool,
    seen_offsets: &mut HashSet<(PathBuf, usize, usize)>,
    verified_sites: &mut Vec<RefSite>,
    candidate_sites: &mut Vec<RefSite>,
) {
    let lines: Vec<&str> = source.lines().collect();
    let src_bytes = source.as_bytes();
    walk_cst_node(
        root,
        source,
        src_bytes,
        &lines,
        abs_path,
        rel_path,
        old_short,
        enclosing_type,
        defining_stem,
        target_decl_ident,
        verified_lines,
        imports_target_module,
        false,
        seen_offsets,
        verified_sites,
        candidate_sites,
    );
}

#[allow(clippy::too_many_arguments)]
fn walk_cst_node(
    node: tree_sitter::Node<'_>,
    source: &str,
    src_bytes: &[u8],
    lines: &[&str],
    abs_path: &Path,
    rel_path: &str,
    old_short: &str,
    enclosing_type: Option<&str>,
    defining_stem: &str,
    target_decl_ident: Option<ByteSpan>,
    verified_lines: Option<&HashSet<usize>>,
    imports_target_module: bool,
    shadowed_in_scope: bool,
    seen_offsets: &mut HashSet<(PathBuf, usize, usize)>,
    verified_sites: &mut Vec<RefSite>,
    candidate_sites: &mut Vec<RefSite>,
) {
    let kind = node.kind();

    // Never touch comments or string literals
    if matches!(
        kind,
        "line_comment"
            | "block_comment"
            | "comment"
            | "doc_comment"
            | "string"
            | "string_literal"
            | "raw_string_literal"
            | "char_literal"
            | "template_string"
            | "interpreted_string_literal"
            | "string_content"
    ) {
        return;
    }

    // Track local variable / parameter shadowing inside function/block scopes
    let mut local_shadow = shadowed_in_scope;
    if is_function_scope_kind(kind) {
        local_shadow = scope_defines_local_binding(node, src_bytes, old_short, target_decl_ident);
    }

    if is_identifier_kind(kind) && node.utf8_text(src_bytes).ok() == Some(old_short) {
        let start = node.start_byte();
        let end = node.end_byte();
        let line = node.start_position().row + 1;
        let col = node.start_position().column + 1;
        let snippet = lines
            .get(line.saturating_sub(1))
            .map(|l| l.trim().to_string())
            .unwrap_or_default();

        if seen_offsets.insert((abs_path.to_path_buf(), start, end)) {
            let make_site = |site_kind: &str, reason: &str| RefSite {
                index: 0,
                file: rel_path.to_string(),
                line,
                col,
                start_byte: start,
                end_byte: end,
                kind: site_kind.to_string(),
                reason: reason.to_string(),
                snippet: snippet.clone(),
            };

            if target_decl_ident
                .map(|d| d.start_byte == start && d.end_byte == end)
                .unwrap_or(false)
            {
                verified_sites.push(make_site("declaration", "Target symbol declaration"));
            } else if is_other_symbol_declaration_name(node)
                || is_module_qualifier_in_scoped_path(node)
            {
                // Separate symbol declaration or module qualifier prefix (`mod::sym`); never rename module prefix
            } else if is_import_specifier_node(node, source, defining_stem) {
                if imports_target_module {
                    verified_sites.push(make_site("import", "Import/use specifier referencing target module"));
                } else {
                    candidate_sites.push(make_site("import", "Import specifier from unverified module"));
                }
            } else if local_shadow {
                candidate_sites.push(make_site(
                    "shadowed_local",
                    "Local binding or parameter shadows target symbol in this scope",
                ));
            } else if is_member_access_target(node, source, enclosing_type, defining_stem) {
                candidate_sites.push(make_site(
                    "member_access",
                    "Member access receiver type is not statically verified",
                ));
            } else if is_verified_call_target(node, line, verified_lines, defining_stem, source) {
                let is_test_call = is_inside_test_scope(node, src_bytes);
                verified_sites.push(make_site(
                    if is_test_call { "test_call" } else { "call" },
                    "Verified bare/scoped call site matching CALLS/TESTS edge",
                ));
            } else if is_call_callee_position(node) {
                candidate_sites.push(make_site(
                    "unverified_call",
                    "Call expression without verified CALLS edge or import provenance",
                ));
            } else {
                candidate_sites.push(make_site(
                    "unverified_call",
                    "Identifier reference outside verified call-edge set",
                ));
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_cst_node(
            child,
            source,
            src_bytes,
            lines,
            abs_path,
            rel_path,
            old_short,
            enclosing_type,
            defining_stem,
            target_decl_ident,
            verified_lines,
            imports_target_module,
            local_shadow,
            seen_offsets,
            verified_sites,
            candidate_sites,
        );
    }
}

fn is_identifier_kind(kind: &str) -> bool {
    matches!(
        kind,
        "identifier" | "field_identifier" | "property_identifier" | "type_identifier"
    )
}

fn is_function_scope_kind(kind: &str) -> bool {
    matches!(
        kind,
        "function_item"
            | "function_declaration"
            | "function_definition"
            | "method_definition"
            | "method_declaration"
            | "arrow_function"
            | "function_expression"
    )
}

fn scope_defines_local_binding(
    fn_node: tree_sitter::Node<'_>,
    src: &[u8],
    target_name: &str,
    target_decl_ident: Option<ByteSpan>,
) -> bool {
    // Do not treat the target symbol's own body as shadowed by its own function name
    if let Some(decl) = target_decl_ident {
        if decl.start_byte >= fn_node.start_byte() && decl.end_byte <= fn_node.end_byte() {
            return false;
        }
    }
    let mut stack = vec![fn_node];
    while let Some(curr) = stack.pop() {
        let k = curr.kind();
        if k == "let_declaration" || k == "variable_declarator" {
            if let Some(pat) = curr
                .child_by_field_name("pattern")
                .or_else(|| curr.child_by_field_name("name"))
            {
                if pat.utf8_text(src).ok() == Some(target_name) {
                    return true;
                }
            }
        } else if k == "assignment" {
            if let Some(left) = curr.child_by_field_name("left") {
                if left.kind() == "identifier" && left.utf8_text(src).ok() == Some(target_name) {
                    return true;
                }
            }
        } else if matches!(k, "parameter" | "required_parameter" | "optional_parameter" | "typed_parameter") {
            let text = curr.utf8_text(src).unwrap_or("");
            if text
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|tok| tok == target_name)
            {
                return true;
            }
        }
        let mut c = curr.walk();
        for ch in curr.children(&mut c) {
            if ch.kind() == "identifier"
                && matches!(k, "parameters" | "formal_parameters" | "short_var_declaration")
                && ch.utf8_text(src).ok() == Some(target_name)
            {
                return true;
            }
            if !is_function_scope_kind(ch.kind()) {
                stack.push(ch);
            }
        }
    }
    false
}

fn is_other_symbol_declaration_name(id_node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = id_node.parent() else {
        return false;
    };
    let is_decl_kind = matches!(
        parent.kind(),
        "function_item"
            | "function_declaration"
            | "function_definition"
            | "method_definition"
            | "method_declaration"
            | "class_declaration"
            | "class_definition"
            | "struct_item"
    );
    if is_decl_kind {
        return parent
            .child_by_field_name("name")
            .map(|n| n.id() == id_node.id())
            .unwrap_or(false);
    }
    false
}

fn is_import_specifier_node(id_node: tree_sitter::Node<'_>, source: &str, defining_stem: &str) -> bool {
    if is_module_qualifier_in_scoped_path(id_node) {
        return false;
    }

    let mut curr = id_node;
    while let Some(parent) = curr.parent() {
        let k = parent.kind();
        if k == "import_from_statement" {
            // In Python `from <module_name> import <name>`, never rename the `module_name` subtree
            if let Some(mod_node) = parent.child_by_field_name("module_name") {
                if id_node.start_byte() >= mod_node.start_byte()
                    && id_node.end_byte() <= mod_node.end_byte()
                {
                    return false;
                }
            }
        }
        if matches!(
            k,
            "use_declaration"
                | "import_statement"
                | "import_from_statement"
                | "import_spec"
                | "import_declaration"
        ) {
            let text = &source[parent.start_byte()..parent.end_byte()];
            return !defining_stem.is_empty()
                && (text.contains(defining_stem)
                    || text.contains("::")
                    || text.contains("import "));
        }
        curr = parent;
    }
    false
}

fn is_module_qualifier_in_scoped_path(id_node: tree_sitter::Node<'_>) -> bool {
    let mut curr = id_node;
    while let Some(parent) = curr.parent() {
        if matches!(parent.kind(), "scoped_identifier" | "scoped_use_list")
            && parent
                .child_by_field_name("path")
                .map(|p| p.id() == curr.id())
                .unwrap_or(false)
        {
            return true;
        }
        curr = parent;
    }
    false
}

fn is_member_access_target(
    id_node: tree_sitter::Node<'_>,
    source: &str,
    enclosing_type: Option<&str>,
    _defining_stem: &str,
) -> bool {
    let Some(parent) = id_node.parent() else {
        return false;
    };
    match parent.kind() {
        "field_expression" => {
            // `obj.foo` -> `field` field is `id_node`
            parent
                .child_by_field_name("field")
                .map(|f| f.id() == id_node.id())
                .unwrap_or(false)
        }
        "member_expression" => {
            parent
                .child_by_field_name("property")
                .map(|p| p.id() == id_node.id())
                .unwrap_or(false)
        }
        "attribute" => {
            // Python `obj.foo`
            parent
                .child_by_field_name("attribute")
                .map(|a| a.id() == id_node.id())
                .unwrap_or(false)
        }
        "selector_expression" => parent
            .child_by_field_name("field")
            .map(|f| f.id() == id_node.id())
            .unwrap_or(false),
        "field_initializer" | "shorthand_field_initializer" => true,
        "scoped_identifier" => {
            // Static `Parent::foo` or `mod::foo` is NOT unverified member access when qualifier matches
            let scope_text = &source[parent.start_byte()..parent.end_byte()];
            if let Some(ty) = enclosing_type {
                if scope_text.starts_with(&format!("{ty}::")) || scope_text.starts_with("Self::") {
                    return false;
                }
            }
            false
        }
        _ => false,
    }
}

fn is_call_callee_position(id_node: tree_sitter::Node<'_>) -> bool {
    let Some(parent) = id_node.parent() else {
        return false;
    };
    if matches!(parent.kind(), "call_expression" | "call") {
        return parent
            .child_by_field_name("function")
            .map(|f| f.id() == id_node.id() || (f.kind() == "scoped_identifier" && f.child_by_field_name("name").map(|n| n.id() == id_node.id()).unwrap_or(false)))
            .unwrap_or(false);
    }
    if parent.kind() == "scoped_identifier" {
        if let Some(gp) = parent.parent() {
            if gp.kind() == "call_expression"
                && gp
                    .child_by_field_name("function")
                    .map(|f| f.id() == parent.id())
                    .unwrap_or(false)
                && parent
                    .child_by_field_name("name")
                    .map(|n| n.id() == id_node.id())
                    .unwrap_or(false)
            {
                return true;
            }
        }
    }
    if parent.kind() == "token_tree" {
        // Inside Rust macro call e.g. `assert_eq!(foo(1), 2)`
        if let Some(next) = id_node.next_sibling() {
            if next.kind() == "token_tree" {
                return true;
            }
        }
    }
    false
}

fn is_verified_call_target(
    id_node: tree_sitter::Node<'_>,
    line: usize,
    verified_lines: Option<&HashSet<usize>>,
    _defining_stem: &str,
    _source: &str,
) -> bool {
    if !is_call_callee_position(id_node) {
        return false;
    }
    verified_lines
        .map(|set| set.contains(&line))
        .unwrap_or(false)
}

fn is_inside_test_scope(mut node: tree_sitter::Node<'_>, src: &[u8]) -> bool {
    while let Some(parent) = node.parent() {
        if is_function_scope_kind(parent.kind()) {
            if let Some(name) = parent.child_by_field_name("name").and_then(|n| n.utf8_text(src).ok()) {
                if name.starts_with("test_") || name.starts_with("Test") {
                    return true;
                }
            }
        }
        node = parent;
    }
    false
}

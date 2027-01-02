//! # CommonJS Extraction (`require()` & `module.exports` / `exports.*`)
//!
//! Extracted from `ts_parser.rs` to keep TypeScript/JavaScript AST modules concise
//! (ADR-005). Handles CommonJS imports (`const foo = require('./foo')`,
//! `const { a, b: c } = require('./bar')`, bare `require('./baz')`) and CommonJS
//! exports (`module.exports = ...`, `module.exports.foo = ...`, `exports.bar = ...`).

use crate::ast::ts_parser::{
    compute_function_heuristics, extract_ts_param_types, get_child_text, node_text, CallKind,
    CallRef, ImportRef, ParsedModule,
};
use crate::graph::schema::{ChronosNode, NodeId, NodeKind, SourceLocation};
use std::collections::HashSet;
use std::path::Path;

/// Deferred per-file CommonJS alias tracking resolved after the file AST walk finishes.
#[derive(Default)]
pub(crate) struct CommonJsState {
    /// `(exported_name, target_ident, location)` from `exports.foo = bar` / `module.exports = bar`.
    export_aliases: Vec<(String, String, SourceLocation)>,
    /// `(local_alias, original_name)` from top-level `const { orig: alias } = require(...)`.
    import_aliases: Vec<(String, String)>,
}

/// Action instructing `TypeScriptParser::extract_symbols` how to recurse after a
/// CommonJS `assignment_expression` is processed.
pub(crate) enum CommonJsExportAction<'a> {
    /// Recurse into `rhs` with `current_fn = Some((name, id))`.
    FunctionScope {
        name: String,
        id: NodeId,
        rhs: tree_sitter::Node<'a>,
    },
    /// Recurse into `rhs` with `current_class = Some(name)`.
    ClassScope {
        name: String,
        rhs: tree_sitter::Node<'a>,
    },
    /// `module.exports = { ... }`: `pair_scopes` holds `(name, id, value_node)` for
    /// function-valued pairs; caller recurses into other children normally.
    ObjectLiteral {
        rhs: tree_sitter::Node<'a>,
        pair_scopes: Vec<(String, NodeId, tree_sitter::Node<'a>)>,
    },
    /// Fully handled (e.g. re-export `require(...)` or identifier alias); skip child recursion.
    Handled,
    /// Not a CommonJS export assignment; recurse normally.
    NotCommonJs,
}

#[derive(Debug)]
enum ExportTarget {
    Default,
    Named(String),
}

/// Extract a CommonJS `require('...')` import from a `variable_declarator` node:
/// - `const foo = require('./foo')`
/// - `const foo = require('./foo').bar`
/// - `const { a, b: c } = require('./bar')`
pub(crate) fn try_extract_require_declarator(
    declarator: tree_sitter::Node,
    source: &[u8],
    file_path: &Path,
    module: &mut ParsedModule,
    cjs: &mut CommonJsState,
    is_top_level: bool,
) -> bool {
    let Some(name_node) = declarator.child_by_field_name("name") else {
        return false;
    };
    let Some(value_node) = declarator.child_by_field_name("value") else {
        return false;
    };

    // Support both `require('./mod')` and `require('./mod').member`
    let (source_module, member_prop) = if let Some(spec) = extract_require_specifier(value_node, source) {
        (spec, None)
    } else if value_node.kind() == "member_expression" {
        let Some(obj) = value_node.child_by_field_name("object") else {
            return false;
        };
        let Some(spec) = extract_require_specifier(obj, source) else {
            return false;
        };
        let prop = value_node
            .child_by_field_name("property")
            .map(|p| node_text(p, source).trim().to_string())
            .filter(|s| !s.is_empty());
        (spec, prop)
    } else {
        return false;
    };

    let mut imported_names = Vec::new();
    match name_node.kind() {
        "identifier" => {
            let local_name = node_text(name_node, source).trim().to_string();
            if let Some(prop) = member_prop {
                push_unique(&mut imported_names, prop.clone());
                if !local_name.is_empty() {
                    push_unique(&mut imported_names, local_name.clone());
                    if is_top_level && local_name != prop {
                        cjs.import_aliases.push((local_name, prop));
                    }
                }
            } else {
                imported_names.push("*".to_string());
                if !local_name.is_empty() {
                    push_unique(&mut imported_names, local_name);
                }
            }
        }
        "object_pattern" => {
            extract_object_pattern_bindings(
                name_node,
                source,
                &mut imported_names,
                &mut cjs.import_aliases,
                is_top_level,
            );
        }
        _ => {
            imported_names.push("*".to_string());
        }
    }

    module.import_refs.push(ImportRef {
        from_file: file_path.to_path_buf(),
        imported_names,
        source_module,
        line: declarator.start_position().row + 1,
    });
    true
}

/// Extract a statement-level bare `require('./baz');` side-effect import.
pub(crate) fn try_extract_bare_require(
    expr_stmt: tree_sitter::Node,
    source: &[u8],
    file_path: &Path,
    module: &mut ParsedModule,
) -> bool {
    let Some(expr) = expr_stmt.named_child(0) else {
        return false;
    };
    let Some(source_module) = extract_require_specifier(expr, source) else {
        return false;
    };
    module.import_refs.push(ImportRef {
        from_file: file_path.to_path_buf(),
        imported_names: Vec::new(),
        source_module,
        line: expr_stmt.start_position().row + 1,
    });
    true
}

/// Extract CommonJS export assignments:
/// - `module.exports = fn / arrow / class / { ... } / require(...) / ident`
/// - `module.exports.foo = fn / arrow / class / ident`
/// - `exports.bar = fn / arrow / class / ident`
pub(crate) fn try_extract_commonjs_export<'a>(
    assign_node: tree_sitter::Node<'a>,
    source: &[u8],
    file_path: &Path,
    module: &mut ParsedModule,
    cjs: &mut CommonJsState,
) -> CommonJsExportAction<'a> {
    let Some(left) = assign_node.child_by_field_name("left") else {
        return CommonJsExportAction::NotCommonJs;
    };
    let Some(right) = assign_node.child_by_field_name("right") else {
        return CommonJsExportAction::NotCommonJs;
    };
    let Some(target) = classify_export_target(left, source) else {
        return CommonJsExportAction::NotCommonJs;
    };

    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    match right.kind() {
        "function_expression" | "arrow_function" => {
            let export_name = match target {
                ExportTarget::Named(name) => name,
                ExportTarget::Default => get_child_text(right, "name", source)
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!stem.is_empty()).then_some(stem.clone()))
                    .unwrap_or_else(|| "default".to_string()),
            };
            let id = push_cjs_function(assign_node, right, source, file_path, &stem, &export_name, module);
            CommonJsExportAction::FunctionScope {
                name: export_name,
                id,
                rhs: right,
            }
        }
        "class" => {
            let class_name = match target {
                ExportTarget::Named(name) => name,
                ExportTarget::Default => get_child_text(right, "name", source)
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!stem.is_empty()).then_some(stem.clone()))
                    .unwrap_or_else(|| "DefaultClass".to_string()),
            };
            let qualified_name = if stem.is_empty() {
                class_name.clone()
            } else {
                format!("{stem}::{class_name}")
            };
            let id = NodeId::new(&file_path.to_string_lossy(), &class_name, &NodeKind::Class);
            if !module.classes.iter().any(|c| c.id == id) {
                module.classes.push(ChronosNode::new(
                    id,
                    NodeKind::Class,
                    class_name.clone(),
                    qualified_name,
                    SourceLocation::from_ts_node(assign_node, file_path),
                ));
            }
            CommonJsExportAction::ClassScope {
                name: class_name,
                rhs: right,
            }
        }
        "object" if matches!(target, ExportTarget::Default) => {
            let mut pair_scopes = Vec::new();
            let mut cursor = right.walk();
            for child in right.named_children(&mut cursor) {
                if child.kind() != "pair" {
                    continue;
                }
                let Some(key_node) = child.child_by_field_name("key") else {
                    continue;
                };
                let Some(val_node) = child.child_by_field_name("value") else {
                    continue;
                };
                let key = node_text(key_node, source)
                    .trim_matches(['"', '\'', '`'])
                    .trim()
                    .to_string();
                if key.is_empty() {
                    continue;
                }
                match val_node.kind() {
                    "function_expression" | "arrow_function" => {
                        let id = push_cjs_function(
                            child, val_node, source, file_path, &stem, &key, module,
                        );
                        pair_scopes.push((key, id, val_node));
                    }
                    "identifier" => {
                        let target_ident = node_text(val_node, source).trim().to_string();
                        if !target_ident.is_empty() && key != target_ident {
                            cjs.export_aliases.push((
                                key,
                                target_ident,
                                SourceLocation::from_ts_node(child, file_path),
                            ));
                        }
                    }
                    _ => {}
                }
            }
            CommonJsExportAction::ObjectLiteral {
                rhs: right,
                pair_scopes,
            }
        }
        "call_expression" => {
            if let Some(source_module) = extract_require_specifier(right, source) {
                let imported_names = match target {
                    ExportTarget::Default => vec!["*".to_string()],
                    ExportTarget::Named(name) => vec!["*".to_string(), name],
                };
                module.import_refs.push(ImportRef {
                    from_file: file_path.to_path_buf(),
                    imported_names,
                    source_module,
                    line: assign_node.start_position().row + 1,
                });
                CommonJsExportAction::Handled
            } else {
                CommonJsExportAction::NotCommonJs
            }
        }
        "identifier" => {
            let target_ident = node_text(right, source).trim().to_string();
            if !target_ident.is_empty() {
                let exported_name = match target {
                    ExportTarget::Named(name) => Some(name),
                    ExportTarget::Default => (!stem.is_empty() && stem != "index").then_some(stem),
                };
                if let Some(exp_name) = exported_name {
                    if exp_name != target_ident {
                        cjs.export_aliases.push((
                            exp_name,
                            target_ident,
                            SourceLocation::from_ts_node(assign_node, file_path),
                        ));
                    }
                }
            }
            CommonJsExportAction::Handled
        }
        _ => CommonJsExportAction::NotCommonJs,
    }
}

/// Extract JS/TS property & prototype method assignments such as:
/// - `app.use = function use(fn) { ... }`
/// - `res.set = res.header = function header(field, val) { ... }`
/// - `Foo.prototype.bar = (x) => ...`
pub(crate) fn try_extract_member_fn_assignment<'a>(
    assign_node: tree_sitter::Node<'a>,
    source: &[u8],
    file_path: &Path,
    module: &mut ParsedModule,
) -> Option<(String, NodeId, tree_sitter::Node<'a>)> {
    let mut member_targets: Vec<(String, String)> = Vec::new();
    let mut cur = assign_node;
    let fn_rhs = loop {
        let left = cur.child_by_field_name("left")?;
        let right = cur.child_by_field_name("right")?;
        if left.kind() == "member_expression" {
            if let (Some(obj), Some(prop)) = (
                left.child_by_field_name("object"),
                left.child_by_field_name("property"),
            ) {
                let prop_name = node_text(prop, source).trim().to_string();
                let obj_raw = node_text(obj, source).trim().to_string();
                let owner = obj_raw
                    .strip_suffix(".prototype")
                    .unwrap_or(&obj_raw)
                    .rsplit('.')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                if !prop_name.is_empty()
                    && prop_name.len() < 80
                    && !prop_name.contains('\n')
                    && prop_name != "exports"
                {
                    member_targets.push((owner, prop_name));
                }
            }
        }
        match right.kind() {
            "function_expression" | "arrow_function" => break right,
            "assignment_expression" => cur = right,
            _ => return None,
        }
    };
    if member_targets.is_empty() {
        return None;
    }
    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut primary: Option<(String, NodeId)> = None;
    for (owner, prop_name) in member_targets {
        let scope = if !owner.is_empty() && owner != "this" {
            owner
        } else {
            stem.clone()
        };
        let qn = if scope.is_empty() {
            prop_name.clone()
        } else {
            format!("{scope}::{prop_name}")
        };
        let id = NodeId::new(&file_path.to_string_lossy(), &qn, &NodeKind::Function);
        if !module.functions.iter().any(|f| f.id == id) {
            let mut node = ChronosNode::new(
                id.clone(),
                NodeKind::Function,
                prop_name.clone(),
                qn,
                SourceLocation::from_ts_node(assign_node, file_path),
            );
            node.heuristics = compute_function_heuristics(fn_rhs, source);
            extract_ts_param_types(fn_rhs, source, &id, module);
            module.functions.push(node);
        }
        if primary.is_none() {
            primary = Some((prop_name, id));
        }
    }
    primary.map(|(name, id)| (name, id, fn_rhs))
}

/// Post-pass after AST traversal: materialize alias export wrappers (`exports.alias = realFn`)
/// and rewrite unshadowed destructured `require` aliases (`const { orig: alias } = require(...)`).
pub(crate) fn finalize_commonjs(
    file_path: &Path,
    module: &mut ParsedModule,
    cjs: CommonJsState,
) {
    let stem = file_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let defined_fns: HashSet<String> = module.functions.iter().map(|f| f.name.clone()).collect();
    let mut existing_fns = defined_fns.clone();

    for (exported_name, target_ident, loc) in cjs.export_aliases {
        if defined_fns.contains(&target_ident) && existing_fns.insert(exported_name.clone()) {
            let qn = if stem.is_empty() {
                exported_name.clone()
            } else {
                format!("{stem}::{exported_name}")
            };
            let id = NodeId::new(&file_path.to_string_lossy(), &exported_name, &NodeKind::Function);
            let call_line = loc.start_line;
            module.functions.push(ChronosNode::new(
                id.clone(),
                NodeKind::Function,
                exported_name.clone(),
                qn,
                loc,
            ));
            module.call_refs.push(CallRef {
                caller_name: exported_name,
                caller_id: Some(id),
                callee_name: target_ident,
                qualifier: None,
                call_kind: CallKind::Free,
                call_site_line: call_line,
                enclosing_loop_depth: 0,
            });
        }
    }

    if !cjs.import_aliases.is_empty() {
        let local_symbols: HashSet<String> = module
            .functions
            .iter()
            .chain(module.classes.iter())
            .map(|n| n.name.clone())
            .collect();
        for call in &mut module.call_refs {
            if call.call_kind == CallKind::Free
                && call.qualifier.is_none()
                && !local_symbols.contains(&call.callee_name)
            {
                if let Some((_, original)) = cjs
                    .import_aliases
                    .iter()
                    .find(|(alias, _)| alias == &call.callee_name)
                {
                    call.callee_name = original.clone();
                }
            }
        }
    }
}

fn push_cjs_function(
    span_node: tree_sitter::Node,
    fn_node: tree_sitter::Node,
    source: &[u8],
    file_path: &Path,
    stem: &str,
    name: &str,
    module: &mut ParsedModule,
) -> NodeId {
    let qn = if stem.is_empty() {
        name.to_string()
    } else {
        format!("{stem}::{name}")
    };
    let id = NodeId::new(&file_path.to_string_lossy(), name, &NodeKind::Function);
    if !module.functions.iter().any(|f| f.id == id) {
        let mut node = ChronosNode::new(
            id.clone(),
            NodeKind::Function,
            name,
            qn,
            SourceLocation::from_ts_node(span_node, file_path),
        );
        node.heuristics = compute_function_heuristics(fn_node, source);
        extract_ts_param_types(fn_node, source, &id, module);
        module.functions.push(node);
    }
    id
}

fn classify_export_target(left: tree_sitter::Node, source: &[u8]) -> Option<ExportTarget> {
    if left.kind() != "member_expression" {
        return None;
    }
    let obj = left.child_by_field_name("object")?;
    let prop = left.child_by_field_name("property")?;
    let prop_name = node_text(prop, source).trim().to_string();
    if prop_name.is_empty() {
        return None;
    }

    match obj.kind() {
        "identifier" => {
            let obj_name = node_text(obj, source);
            if obj_name == "module" && prop_name == "exports" {
                Some(ExportTarget::Default)
            } else if obj_name == "exports" {
                Some(ExportTarget::Named(prop_name))
            } else {
                None
            }
        }
        "member_expression" => {
            let inner_obj = obj.child_by_field_name("object")?;
            let inner_prop = obj.child_by_field_name("property")?;
            if inner_obj.kind() == "identifier"
                && node_text(inner_obj, source) == "module"
                && node_text(inner_prop, source) == "exports"
            {
                Some(ExportTarget::Named(prop_name))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn extract_require_specifier(node: tree_sitter::Node, source: &[u8]) -> Option<String> {
    if node.kind() != "call_expression" {
        return None;
    }
    let func = node.child_by_field_name("function")?;
    if func.kind() != "identifier" || node_text(func, source).trim() != "require" {
        return None;
    }
    let args = node.child_by_field_name("arguments")?;
    let first_arg = args.named_child(0)?;
    match first_arg.kind() {
        "string" => {
            let s = node_text(first_arg, source)
                .trim_matches(['"', '\''])
                .trim()
                .to_string();
            (!s.is_empty()).then_some(s)
        }
        "template_string" => {
            let raw = node_text(first_arg, source);
            if raw.contains("${") {
                return None;
            }
            let s = raw.trim_matches('`').trim().to_string();
            (!s.is_empty()).then_some(s)
        }
        _ => None,
    }
}

fn extract_object_pattern_bindings(
    pattern: tree_sitter::Node,
    source: &[u8],
    imported_names: &mut Vec<String>,
    import_aliases: &mut Vec<(String, String)>,
    is_top_level: bool,
) {
    let mut cursor = pattern.walk();
    for child in pattern.named_children(&mut cursor) {
        match child.kind() {
            "shorthand_property_identifier_pattern" => {
                let name = node_text(child, source).trim().to_string();
                if !name.is_empty() {
                    push_unique(imported_names, name);
                }
            }
            "object_assignment_pattern" => {
                if let Some(left) = child.child_by_field_name("left") {
                    let name = node_text(left, source).trim().to_string();
                    if !name.is_empty() {
                        push_unique(imported_names, name);
                    }
                }
            }
            "pair_pattern" => {
                let orig = child
                    .child_by_field_name("key")
                    .map(|k| node_text(k, source).trim_matches(['"', '\'']).trim().to_string())
                    .unwrap_or_default();
                if !orig.is_empty() {
                    push_unique(imported_names, orig.clone());
                }
                if let Some(val) = child.child_by_field_name("value") {
                    match val.kind() {
                        "identifier" => {
                            let alias = node_text(val, source).trim().to_string();
                            if !alias.is_empty() {
                                push_unique(imported_names, alias.clone());
                                if is_top_level && !orig.is_empty() && alias != orig {
                                    import_aliases.push((alias, orig));
                                }
                            }
                        }
                        "assignment_pattern" => {
                            if let Some(left) = val.child_by_field_name("left") {
                                if left.kind() == "identifier" {
                                    let alias = node_text(left, source).trim().to_string();
                                    if !alias.is_empty() {
                                        push_unique(imported_names, alias.clone());
                                        if is_top_level && !orig.is_empty() && alias != orig {
                                            import_aliases.push((alias, orig));
                                        }
                                    }
                                }
                            }
                        }
                        "object_pattern" => {
                            extract_object_pattern_bindings(
                                val,
                                source,
                                imported_names,
                                import_aliases,
                                is_top_level,
                            );
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

fn push_unique(vec: &mut Vec<String>, item: String) {
    if !vec.iter().any(|existing| existing == &item) {
        vec.push(item);
    }
}

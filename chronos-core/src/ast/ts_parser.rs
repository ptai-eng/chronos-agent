//! # TypeScript AST Parser
//!
//! Uses tree-sitter-typescript to parse TypeScript/JavaScript source files
//! and extract symbols, call sites, imports, and type hints for graph ingestion.

use crate::ast::complexity::enclosing_loop_depth;
use crate::graph::schema::{ChronosNode, NodeId, NodeKind, SourceLocation, StaticHeuristics};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use tracing::debug;

/// Classification of a statically extracted call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CallKind {
    #[default]
    Free,
    ScopedAssoc,
    Method,
    MacroToken,
    Route,
}

/// A call reference discovered during AST parsing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CallRef {
    pub caller_name: String,
    #[serde(default)]
    pub caller_id: Option<NodeId>,
    pub callee_name: String,
    #[serde(default)]
    pub qualifier: Option<String>,
    #[serde(default)]
    pub call_kind: CallKind,
    pub call_site_line: usize,
    #[serde(default)]
    pub enclosing_loop_depth: u32,
}

impl CallRef {
    /// Construct a simple `Free` call reference with default metadata.
    pub fn simple(
        caller_name: impl Into<String>,
        callee_name: impl Into<String>,
        call_site_line: usize,
    ) -> Self {
        Self {
            caller_name: caller_name.into(),
            caller_id: None,
            callee_name: callee_name.into(),
            qualifier: None,
            call_kind: CallKind::Free,
            call_site_line,
            enclosing_loop_depth: 0,
        }
    }
}

/// An import reference discovered during AST parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportRef {
    pub from_file: PathBuf,
    pub imported_names: Vec<String>,
    pub source_module: String,
    /// 1-based source line of the import declaration (0 when unknown/legacy).
    #[serde(default)]
    pub line: usize,
}

/// All symbols and relationships extracted from a single source file.
#[derive(Debug, Clone)]
pub struct ParsedModule {
    pub file_path: PathBuf,
    pub functions: Vec<ChronosNode>,
    pub classes: Vec<ChronosNode>,
    pub api_routes: Vec<ChronosNode>,
    pub test_cases: Vec<ChronosNode>,
    pub call_refs: Vec<CallRef>,
    pub import_refs: Vec<ImportRef>,
    /// Number of dynamic/computed call sites whose target could not be statically named.
    pub unresolved_call_sites: usize,
    /// Total non-blank, non-comment lines (for complexity scoring).
    pub sloc: usize,
    /// Extracted struct/class field types: `(StructOrClass, field_name, FieldType)`.
    pub struct_fields: Vec<(String, String, String)>,
    /// Extracted local variable & parameter types: `(caller_id, var_or_param_name, TypeName)`.
    pub local_types: Vec<(NodeId, String, String)>,
    /// Directed `EdgeKind::Exposes` links discovered in this module (e.g. `ApiRoute -> handler Fn`).
    pub exposes_edges: Vec<(NodeId, NodeId)>,
}

impl ParsedModule {
    pub fn new(file_path: PathBuf) -> Self {
        Self {
            file_path,
            functions: vec![],
            classes: vec![],
            api_routes: vec![],
            test_cases: vec![],
            call_refs: vec![],
            import_refs: vec![],
            unresolved_call_sites: 0,
            sloc: 0,
            struct_fields: vec![],
            local_types: vec![],
            exposes_edges: vec![],
        }
    }

    /// All nodes from this module (for bulk graph insertion).
    pub fn all_nodes(&self) -> Vec<&ChronosNode> {
        let mut nodes: Vec<&ChronosNode> = vec![];
        nodes.extend(self.functions.iter());
        nodes.extend(self.classes.iter());
        nodes.extend(self.api_routes.iter());
        nodes.extend(self.test_cases.iter());
        nodes
    }
}

/// Tree-sitter based TypeScript/JavaScript/TSX/JSX parser.
pub struct TypeScriptParser {
    parser: tree_sitter::Parser,
    tsx_parser: tree_sitter::Parser,
}

impl TypeScriptParser {
    pub fn new() -> Result<Self> {
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&tree_sitter_typescript::language_typescript())
            .context("Failed to set TypeScript language for tree-sitter")?;
        let mut tsx_parser = tree_sitter::Parser::new();
        tsx_parser
            .set_language(&tree_sitter_typescript::language_tsx())
            .context("Failed to set TSX language for tree-sitter")?;
        Ok(Self { parser, tsx_parser })
    }

    pub fn parse_file(&mut self, file_path: &Path) -> Result<ParsedModule> {
        let source = std::fs::read_to_string(file_path)
            .with_context(|| format!("Failed to read file: {}", file_path.display()))?;
        self.parse_source(file_path, &source)
    }

    pub fn parse_source(&mut self, file_path: &Path, source: &str) -> Result<ParsedModule> {
        let use_tsx = file_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("tsx") || e.eq_ignore_ascii_case("jsx"));
        let active_parser = if use_tsx {
            &mut self.tsx_parser
        } else {
            &mut self.parser
        };
        let tree = active_parser
            .parse(source, None)
            .ok_or_else(|| anyhow::anyhow!("Tree-sitter failed to parse: {}", file_path.display()))?;

        let mut module = ParsedModule::new(file_path.to_path_buf());
        module.sloc = count_sloc(source);
        let root_node = tree.root_node();
        let source_bytes = source.as_bytes();
        let mut cjs = crate::ast::ts_commonjs::CommonJsState::default();

        self.extract_symbols(root_node, source_bytes, &mut module, &mut cjs, file_path, None, None);
        crate::ast::ts_commonjs::finalize_commonjs(file_path, &mut module, cjs);
        let excluded = crate::ast::route_guard::excluded_line_ranges(
            root_node,
            source_bytes,
            crate::ast::route_guard::SourceLang::TypeScript,
        );
        crate::ast::polyglot_parser::extract_routes_and_http_calls_from_source(
            file_path,
            source,
            &excluded,
            &mut module,
        );

        debug!(
            "Parsed {}: {} functions, {} classes, {} routes, {} tests, {} calls ({} unresolved)",
            file_path.display(),
            module.functions.len(),
            module.classes.len(),
            module.api_routes.len(),
            module.test_cases.len(),
            module.call_refs.len(),
            module.unresolved_call_sites,
        );
        Ok(module)
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_symbols(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        module: &mut ParsedModule,
        cjs: &mut crate::ast::ts_commonjs::CommonJsState,
        file_path: &Path,
        current_class: Option<&str>,
        current_fn: Option<(&str, &NodeId)>,
    ) {
        match node.kind() {
            "function_declaration" => {
                let mut owned_scope: Option<(String, NodeId)> = None;
                if let Some(fn_node) = self.extract_function(node, source, file_path, current_class) {
                    extract_ts_param_types(node, source, &fn_node.id, module);
                    owned_scope = Some((fn_node.name.clone(), fn_node.id.clone()));
                    module.functions.push(fn_node);
                }
                let next = owned_scope.as_ref().map(|(n, id)| (n.as_str(), id)).or(current_fn);
                self.recurse_children(node, source, module, cjs, file_path, current_class, next);
            }
            "class_declaration" => {
                let class_name = get_child_text(node, "name", source).unwrap_or_default();
                if let Some(class_node) = self.extract_class(node, file_path, &class_name) {
                    module.classes.push(class_node);
                }
                self.recurse_children(node, source, module, cjs, file_path, Some(class_name.as_str()), current_fn);
            }
            "public_field_definition" => {
                let mut field_fn_scope: Option<(String, NodeId)> = None;
                let field_name = get_child_text(node, "name", source);
                if let (Some(class_name), Some(ref fname)) = (current_class, &field_name) {
                    if !class_name.is_empty() {
                        if let Some(ty_node) = node.child_by_field_name("type") {
                            if let Some(ty) = extract_ts_type_name(ty_node, source) {
                                module.struct_fields.push((class_name.to_string(), fname.clone(), ty));
                            }
                        }
                    }
                }
                if let (Some(fname), Some(val_n)) = (field_name, node.child_by_field_name("value")) {
                    if matches!(val_n.kind(), "arrow_function" | "function_expression") {
                        let qn = match current_class {
                            Some(c) if !c.is_empty() => format!("{c}::{fname}"),
                            _ => fname.clone(),
                        };
                        let id = NodeId::new(&file_path.to_string_lossy(), &qn, &NodeKind::Function);
                        if !module.functions.iter().any(|f| f.id == id) {
                            let mut fn_node = ChronosNode::new(
                                id.clone(),
                                NodeKind::Function,
                                fname,
                                qn.clone(),
                                SourceLocation::from_ts_node(node, file_path),
                            );
                            fn_node.heuristics = compute_function_heuristics(val_n, source);
                            extract_ts_param_types(val_n, source, &id, module);
                            if let Some(cls) = current_class.filter(|c| !c.is_empty()) {
                                module.local_types.push((id.clone(), "this".to_string(), cls.to_string()));
                            }
                            module.functions.push(fn_node);
                        }
                        field_fn_scope = Some((qn, id));
                    }
                }
                let next = field_fn_scope.as_ref().map(|(n, id)| (n.as_str(), id)).or(current_fn);
                self.recurse_children(node, source, module, cjs, file_path, current_class, next);
            }
            "lexical_declaration" | "variable_declaration" => {
                let declared = self.extract_variable_declarations(
                    node, source, module, cjs, file_path, current_class, current_fn,
                );
                let next = declared.as_ref().map(|(n, id)| (n.as_str(), id)).or(current_fn);
                self.recurse_children(node, source, module, cjs, file_path, current_class, next);
            }
            "method_definition" => {
                let mut owned_scope: Option<(String, NodeId)> = None;
                if let Some(fn_node) = self.extract_method(node, source, file_path, current_class) {
                    if let Some(cls) = current_class {
                        if !cls.is_empty() {
                            module.local_types.push((fn_node.id.clone(), "this".to_string(), cls.to_string()));
                        }
                    }
                    extract_ts_param_types(node, source, &fn_node.id, module);
                    owned_scope = Some((fn_node.qualified_name.clone(), fn_node.id.clone()));
                    module.functions.push(fn_node);
                }
                let next = owned_scope.as_ref().map(|(n, id)| (n.as_str(), id)).or(current_fn);
                self.recurse_children(node, source, module, cjs, file_path, current_class, next);
            }
            "assignment_expression" => {
                use crate::ast::ts_commonjs::{try_extract_commonjs_export, CommonJsExportAction};
                match try_extract_commonjs_export(node, source, file_path, module, cjs) {
                    CommonJsExportAction::FunctionScope { name, id, rhs } => {
                        self.recurse_children(
                            rhs, source, module, cjs, file_path, current_class, Some((name.as_str(), &id)),
                        );
                    }
                    CommonJsExportAction::ClassScope { name, rhs } => {
                        self.recurse_children(
                            rhs, source, module, cjs, file_path, Some(name.as_str()), current_fn,
                        );
                    }
                    CommonJsExportAction::ObjectLiteral { rhs, pair_scopes } => {
                        let mut cursor = rhs.walk();
                        for child in rhs.children(&mut cursor) {
                            if child.kind() == "pair" {
                                if let Some(val) = child.child_by_field_name("value") {
                                    if let Some((name, id, _)) =
                                        pair_scopes.iter().find(|(_, _, v)| v.id() == val.id())
                                    {
                                        self.recurse_children(
                                            val, source, module, cjs, file_path, current_class,
                                            Some((name.as_str(), id)),
                                        );
                                        continue;
                                    }
                                }
                            }
                            self.extract_symbols(
                                child, source, module, cjs, file_path, current_class, current_fn,
                            );
                        }
                    }
                    CommonJsExportAction::Handled => {}
                    CommonJsExportAction::NotCommonJs => {
                        if let Some((name, id, rhs)) =
                            crate::ast::ts_commonjs::try_extract_member_fn_assignment(
                                node, source, file_path, module,
                            )
                        {
                            self.recurse_children(
                                rhs,
                                source,
                                module,
                                cjs,
                                file_path,
                                current_class,
                                Some((name.as_str(), &id)),
                            );
                        } else {
                            self.recurse_children(
                                node, source, module, cjs, file_path, current_class, current_fn,
                            );
                        }
                    }
                }
            }
            "call_expression" => {
                let test_scope = parse_test_call_label(node, source).map(|label| {
                    let id = NodeId::new(&file_path.to_string_lossy(), &label, &NodeKind::TestCase);
                    (label, id)
                });
                let route_scope = if test_scope.is_none() {
                    try_extract_express_route(node, source, file_path).map(|route_node| {
                        let scope = (route_node.name.clone(), route_node.id.clone());
                        module.api_routes.push(route_node);
                        scope
                    })
                } else {
                    None
                };
                let active = test_scope
                    .as_ref()
                    .or(route_scope.as_ref())
                    .map(|(n, id)| (n.as_str(), id))
                    .or(current_fn);
                if test_scope.is_none() && route_scope.is_none() {
                    self.extract_call(node, source, module, active);
                }
                self.recurse_children(node, source, module, cjs, file_path, current_class, active);
            }
            "import_statement" => {
                if let Some(import_ref) = self.extract_import(node, source, file_path) {
                    module.import_refs.push(import_ref);
                }
            }
            "expression_statement" => {
                crate::ast::ts_commonjs::try_extract_bare_require(node, source, file_path, module);
                self.extract_test_blocks(node, source, module, file_path);
                self.recurse_children(node, source, module, cjs, file_path, current_class, current_fn);
            }
            _ => {
                self.recurse_children(node, source, module, cjs, file_path, current_class, current_fn);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn recurse_children(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        module: &mut ParsedModule,
        cjs: &mut crate::ast::ts_commonjs::CommonJsState,
        file_path: &Path,
        current_class: Option<&str>,
        current_fn: Option<(&str, &NodeId)>,
    ) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            self.extract_symbols(child, source, module, cjs, file_path, current_class, current_fn);
        }
    }

    fn extract_function(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        file_path: &Path,
        parent_class: Option<&str>,
    ) -> Option<ChronosNode> {
        let name = get_child_text(node, "name", source)?;
        let qn = match parent_class {
            Some(c) => format!("{c}::{name}"),
            None => format!("{}::{name}", file_path.file_stem()?.to_string_lossy()),
        };
        let id = NodeId::new(&file_path.to_string_lossy(), &name, &NodeKind::Function);
        let mut n = ChronosNode::new(id, NodeKind::Function, name, qn, SourceLocation::from_ts_node(node, file_path));
        n.heuristics = compute_function_heuristics(node, source);
        Some(n)
    }

    fn extract_method(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        file_path: &Path,
        parent_class: Option<&str>,
    ) -> Option<ChronosNode> {
        let name = get_child_text(node, "name", source)?;
        let qn = match parent_class {
            Some(c) if !c.is_empty() => format!("{c}::{name}"),
            _ => name.clone(),
        };
        let id = NodeId::new(&file_path.to_string_lossy(), &qn, &NodeKind::Function);
        let mut n = ChronosNode::new(id, NodeKind::Function, name, qn, SourceLocation::from_ts_node(node, file_path));
        n.heuristics = compute_function_heuristics(node, source);
        Some(n)
    }

    fn extract_class(&self, node: tree_sitter::Node, file_path: &Path, name: &str) -> Option<ChronosNode> {
        let qualified_name = format!("{}::{name}", file_path.file_stem()?.to_string_lossy());
        let location = SourceLocation::from_ts_node(node, file_path);
        let id = NodeId::new(&file_path.to_string_lossy(), name, &NodeKind::Class);
        Some(ChronosNode::new(id, NodeKind::Class, name, qualified_name, location))
    }

    #[allow(clippy::too_many_arguments)]
    fn extract_variable_declarations(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        module: &mut ParsedModule,
        cjs: &mut crate::ast::ts_commonjs::CommonJsState,
        file_path: &Path,
        current_class: Option<&str>,
        current_fn: Option<(&str, &NodeId)>,
    ) -> Option<(String, NodeId)> {
        let mut declared = None;
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() != "variable_declarator" {
                continue;
            }
            if crate::ast::ts_commonjs::try_extract_require_declarator(
                child,
                source,
                file_path,
                module,
                cjs,
                current_fn.is_none(),
            ) {
                continue;
            }
            let Some(name_n) = child.child_by_field_name("name") else { continue };
            let name = node_text(name_n, source);
            let value_node = child.child_by_field_name("value");

            if let Some(val_n) = value_node {
                if matches!(val_n.kind(), "arrow_function" | "function_expression") {
                    let qualified_name = if let Some(class) = current_class {
                        format!("{class}::{name}")
                    } else {
                        let stem = file_path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                        format!("{stem}::{name}")
                    };
                    let location = SourceLocation::from_ts_node(child, file_path);
                    let id = NodeId::new(&file_path.to_string_lossy(), &name, &NodeKind::Function);
                    let mut fn_node = ChronosNode::new(id.clone(), NodeKind::Function, name.clone(), qualified_name, location);
                    fn_node.heuristics = compute_function_heuristics(val_n, source);
                    extract_ts_param_types(val_n, source, &id, module);
                    module.functions.push(fn_node);
                    declared = Some((name, id));
                    continue;
                }
            }

            // Record typed local variables (`const x: Foo = ...` or `const x = new Foo(...)`)
            if let Some((_, fn_id)) = current_fn {
                let inferred = child
                    .child_by_field_name("type")
                    .and_then(|t| extract_ts_type_name(t, source))
                    .or_else(|| {
                        let val = value_node?;
                        if val.kind() == "new_expression" {
                            val.child_by_field_name("constructor")
                                .and_then(|c| extract_ts_type_name(c, source))
                        } else {
                            None
                        }
                    });
                if let Some(ty) = inferred {
                    if !name.is_empty() && name_n.kind() == "identifier" {
                        module.local_types.push((fn_id.clone(), name, ty));
                    }
                }
            }
        }
        declared
    }

    fn extract_call(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        module: &mut ParsedModule,
        current_fn: Option<(&str, &NodeId)>,
    ) {
        let Some(fn_node) = node.child_by_field_name("function") else { return };
        if matches!(
            fn_node.kind(),
            "subscript_expression" | "parenthesized_expression" | "call_expression"
        ) {
            module.unresolved_call_sites += 1;
            return;
        }

        let (callee_name, qualifier, call_kind, call_site_line) = match fn_node.kind() {
            "member_expression" => {
                let Some(prop) = fn_node.child_by_field_name("property") else { return };
                let callee = node_text(prop, source).trim().to_string();
                let qual = fn_node
                    .child_by_field_name("object")
                    .and_then(|obj| extract_ts_receiver(obj, source));
                (callee, qual, CallKind::Method, prop.start_position().row + 1)
            }
            "identifier" => (
                node_text(fn_node, source).trim().to_string(),
                None,
                CallKind::Free,
                fn_node.start_position().row + 1,
            ),
            _ => {
                let raw = node_text(fn_node, source);
                let callee = raw.rsplit('.').next().unwrap_or(&raw).trim().to_string();
                (callee, None, CallKind::Free, fn_node.end_position().row + 1)
            }
        };

        if matches!(callee_name.as_str(), "apply" | "call" | "bind" | "eval") {
            module.unresolved_call_sites += 1;
        }

        if !callee_name.is_empty() && callee_name.len() < 100 && !callee_name.contains('\n') {
            if let Some((caller, caller_id)) = current_fn {
                module.call_refs.push(CallRef {
                    caller_name: caller.to_string(),
                    caller_id: Some(caller_id.clone()),
                    callee_name,
                    qualifier,
                    call_kind,
                    call_site_line,
                    enclosing_loop_depth: enclosing_loop_depth(node),
                });
            }
        }
    }

    fn extract_import(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        file_path: &Path,
    ) -> Option<ImportRef> {
        let mut cursor = node.walk();
        let mut source_module = String::new();
        let mut imported_names = vec![];

        for child in node.children(&mut cursor) {
            match child.kind() {
                "string" => {
                    source_module = node_text(child, source)
                        .trim_matches(['"', '\''])
                        .to_string();
                }
                "import_clause" => {
                    let mut clause_cursor = child.walk();
                    for import_child in child.children(&mut clause_cursor) {
                        match import_child.kind() {
                            "named_imports" => {
                                let mut named_cursor = import_child.walk();
                                for named in import_child.children(&mut named_cursor) {
                                    if named.kind() == "import_specifier" {
                                        let orig = get_child_text(named, "name", source)
                                            .unwrap_or_else(|| node_text(named, source));
                                        if !orig.is_empty() {
                                            imported_names.push(orig.clone());
                                        }
                                        if let Some(alias) = get_child_text(named, "alias", source) {
                                            if !alias.is_empty() && alias != orig {
                                                imported_names.push(alias);
                                            }
                                        }
                                    }
                                }
                            }
                            "namespace_import" => {
                                imported_names.push("*".to_string());
                                let mut ns_cursor = import_child.walk();
                                for ns_child in import_child.children(&mut ns_cursor) {
                                    if ns_child.kind() == "identifier" {
                                        let alias = node_text(ns_child, source);
                                        if !alias.is_empty() {
                                            imported_names.push(alias);
                                        }
                                    }
                                }
                            }
                            "identifier" => {
                                imported_names.push(node_text(import_child, source));
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }

        if source_module.is_empty() {
            return None;
        }
        Some(ImportRef {
            from_file: file_path.to_path_buf(),
            imported_names,
            source_module,
            line: node.start_position().row + 1,
        })
    }

    fn extract_test_blocks(
        &self,
        node: tree_sitter::Node,
        source: &[u8],
        module: &mut ParsedModule,
        file_path: &Path,
    ) {
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.kind() == "call_expression" {
                if let Some(display_name) = parse_test_call_label(child, source) {
                    let location = SourceLocation::from_ts_node(child, file_path);
                    let id = NodeId::new(&file_path.to_string_lossy(), &display_name, &NodeKind::TestCase);
                    module.test_cases.push(ChronosNode::new(
                        id,
                        NodeKind::TestCase,
                        display_name.clone(),
                        display_name,
                        location,
                    ));
                }
            }
        }
    }
}

fn parse_test_call_label(node: tree_sitter::Node, source: &[u8]) -> Option<String> {
    let fn_node = node.child_by_field_name("function")?;
    let fn_name = node_text(fn_node, source);
    if !matches!(fn_name.as_str(), "it" | "test" | "describe") {
        return None;
    }
    let args_node = node.child_by_field_name("arguments")?;
    let mut arg_cursor = args_node.walk();
    for arg in args_node.children(&mut arg_cursor) {
        if matches!(arg.kind(), "string" | "template_string") {
            let label = node_text(arg, source).trim_matches(['"', '\'', '`']).to_string();
            return Some(format!("{fn_name}({label})"));
        }
    }
    None
}

fn extract_ts_receiver(node: tree_sitter::Node, source: &[u8]) -> Option<String> {
    match node.kind() {
        "identifier" | "this" | "super" => Some(node_text(node, source)),
        "member_expression" => {
            let obj = node.child_by_field_name("object")?;
            let prop = node.child_by_field_name("property")?;
            let prefix = extract_ts_receiver(obj, source)?;
            Some(format!("{prefix}.{}", node_text(prop, source)))
        }
        "call_expression" => {
            let func = node.child_by_field_name("function")?;
            let base = extract_ts_receiver(func, source)?;
            Some(format!("{base}()"))
        }
        "new_expression" => {
            let ctor = node.child_by_field_name("constructor")?;
            let base = extract_ts_receiver(ctor, source)?;
            Some(format!("{base}()"))
        }
        "parenthesized_expression" | "await_expression" => node
            .named_child(0)
            .and_then(|inner| extract_ts_receiver(inner, source)),
        _ => None,
    }
}

pub(crate) fn extract_ts_param_types(
    fn_node: tree_sitter::Node,
    source: &[u8],
    fn_id: &NodeId,
    module: &mut ParsedModule,
) {
    let Some(params) = fn_node.child_by_field_name("parameters") else { return };
    let mut cursor = params.walk();
    for param in params.children(&mut cursor) {
        if matches!(param.kind(), "required_parameter" | "optional_parameter") {
            let Some(pat) = param.child_by_field_name("pattern") else { continue };
            let Some(ty_node) = param.child_by_field_name("type") else { continue };
            let name = node_text(pat, source).trim().to_string();
            if let Some(ty) = extract_ts_type_name(ty_node, source) {
                if !name.is_empty() {
                    module.local_types.push((fn_id.clone(), name, ty));
                }
            }
        }
    }
}

fn extract_ts_type_name(node: tree_sitter::Node, source: &[u8]) -> Option<String> {
    let raw = node_text(node, source);
    let cleaned = raw.trim().trim_start_matches(':').trim();
    let first_branch = cleaned.split(['|', '&']).next()?.trim();
    let base = first_branch
        .split('<')
        .next()?
        .trim()
        .trim_end_matches("[]")
        .trim();
    if base.is_empty() { None } else { Some(base.to_string()) }
}

/// Detect Express.js route registration patterns: `app.get('/path', handler)`, etc.
fn try_extract_express_route(
    node: tree_sitter::Node,
    source: &[u8],
    file_path: &Path,
) -> Option<ChronosNode> {
    if crate::ast::route_guard::is_test_path(file_path) {
        return None;
    }
    let fn_node = node.child_by_field_name("function")?;
    if fn_node.kind() != "member_expression" {
        return None;
    }
    let method_node = fn_node.child_by_field_name("property")?;
    let method_name = node_text(method_node, source).to_uppercase();
    if !matches!(method_name.as_str(), "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "USE") {
        return None;
    }
    let args_node = node.child_by_field_name("arguments")?;
    let mut cursor = args_node.walk();
    let named_args: Vec<_> = args_node.named_children(&mut cursor).collect();
    if named_args.len() < 2 || !matches!(named_args[0].kind(), "string" | "template_string") {
        return None;
    }
    let path = normalize_ts_route_literal(&node_text(named_args[0], source));
    if !path.starts_with('/') && path != "*" {
        return None;
    }
    let route_name = format!("{method_name} {path}");
    let location = SourceLocation::from_ts_node(node, file_path);
    let id = NodeId::new(&file_path.to_string_lossy(), &route_name, &NodeKind::ApiRoute);
    let mut route_node = ChronosNode::new(id, NodeKind::ApiRoute, route_name.clone(), route_name, location);
    route_node.contract_signature = Some(format!("{method_name}:{path}"));
    Some(route_node)
}

/// Strip surrounding quotes/backticks and normalize JS template `${...}` segments to `:param`.
fn normalize_ts_route_literal(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| trimmed.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .or_else(|| trimmed.strip_prefix('`').and_then(|s| s.strip_suffix('`')))
        .unwrap_or(trimmed);

    let mut out = String::with_capacity(inner.len());
    let mut rest = inner;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find('}') {
            out.push_str(":param");
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

pub(crate) fn compute_function_heuristics(node: tree_sitter::Node, source: &[u8]) -> StaticHeuristics {
    let mut h = StaticHeuristics::default();
    let fn_text = node_text(node, source);
    h.cyclomatic_complexity = 1;
    for kw in &["if ", "else if", "for ", "while ", "switch ", " ? ", "&&", "||", "?."] {
        h.cyclomatic_complexity += fn_text.matches(kw).count() as u32;
    }
    h.sloc = fn_text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.trim().starts_with("//") && !l.trim().starts_with('*'))
        .count() as u32;
    if let Some(params_node) = node.child_by_field_name("parameters") {
        let params_text = node_text(params_node, source);
        if params_text.len() > 2 {
            h.param_count = (params_text.matches(',').count() + 1) as u32;
        }
    }
    let fn_name = get_child_text(node, "name", source).unwrap_or_default();
    crate::ast::polyglot_parser::populate_ast_complexity_metrics(node, source, &fn_name, &mut h);
    h
}

fn count_sloc(source: &str) -> usize {
    source
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with("//") && !t.starts_with('*') && !t.starts_with("/*")
        })
        .count()
}

pub(crate) fn get_child_text(node: tree_sitter::Node, field: &str, source: &[u8]) -> Option<String> {
    node.child_by_field_name(field).map(|n| node_text(n, source))
}

pub(crate) fn node_text(node: tree_sitter::Node, source: &[u8]) -> String {
    let start = node.start_byte();
    let end = node.end_byte().min(source.len());
    String::from_utf8_lossy(&source[start..end]).to_string()
}

#[cfg(test)]
#[path = "ts_parser_tests.rs"]
mod tests;

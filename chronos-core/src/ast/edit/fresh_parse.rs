//! Fresh-from-disk Tree-sitter parsing and exact CST symbol span resolution.

use super::interface_guards::{detect_interface_or_override_guard, has_visibility_export};
use super::text_edit::{extract_line_indent, line_range_to_byte_span, ByteSpan};
use crate::ast::atomic_writer::{AtomicFileWriter, FileEncodingMetadata};
use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::ts_parser::ParsedModule;
use crate::graph::schema::{ChronosNode, NodeKind};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Exact fresh-parsed CST spans for a single symbol (declaration vs. attached leading trivia).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreshSymbolSpan {
    pub name: String,
    pub qualified_name: String,
    pub kind: NodeKind,
    pub enclosing_type: Option<String>,
    /// Span of the symbol declaration node itself (`fn ...`, `def ...`, `function ...`, `class ...`).
    pub declaration_span: ByteSpan,
    /// Full span including immediately attached leading doc-comments, attributes (`#[...]`),
    /// decorators (`@...`), and any wrapping `export` statement.
    pub full_symbol_span: ByteSpan,
    /// Attached leading doc-comments / attributes / decorators prior to `declaration_or_export_start`.
    pub leading_trivia_span: Option<ByteSpan>,
    /// Exact byte span of the declared identifier name token inside `declaration_span`.
    pub name_ident_span: Option<ByteSpan>,
    /// Wrapping `export ` prefix span in TypeScript/JavaScript, when applicable.
    pub export_prefix_span: Option<ByteSpan>,
    /// Whitespace indentation prefix on the declaration's starting line.
    pub base_indent: String,
    pub is_exported: bool,
    pub has_entrypoint_attr: bool,
    pub is_trait_impl: bool,
    #[serde(default)]
    pub interface_impl_reason: Option<String>,
}

/// Fresh-from-disk parse result combining Tree-sitter CST spans and `ParsedModule`.
#[derive(Debug, Clone)]
pub struct FreshParsedFile {
    pub abs_path: PathBuf,
    pub source: String,
    pub encoding: FileEncodingMetadata,
    pub parsed: ParsedModule,
    pub symbols: Vec<FreshSymbolSpan>,
    pub has_syntax_errors: bool,
}

impl FreshParsedFile {
    /// Read and freshly parse `abs_path` directly from disk.
    pub fn from_disk(abs_path: &Path) -> Result<Self> {
        let (source, encoding) = AtomicFileWriter::read_utf8_preserving_metadata(abs_path)?;
        Self::from_source_with_encoding(abs_path, source, encoding)
    }

    /// Freshly parse an in-memory source buffer with known file extension and encoding metadata.
    pub fn from_source_with_encoding(
        abs_path: &Path,
        source: String,
        encoding: FileEncodingMetadata,
    ) -> Result<Self> {
        let lang = LanguageDispatcher::language_for_path(abs_path)?;
        let mut parser = tree_sitter::Parser::new();
        parser
            .set_language(&lang)
            .context("Failed to configure Tree-sitter language for fresh parse")?;
        let tree = parser
            .parse(&source, None)
            .context("Tree-sitter fresh parse returned None")?;
        let has_syntax_errors = tree.root_node().has_error();

        let mut dispatcher = LanguageDispatcher::new()?;
        let parsed = dispatcher.parse_source(abs_path, &source)?;

        let mut symbols = Vec::new();
        for node in parsed
            .classes
            .iter()
            .chain(parsed.functions.iter())
            .chain(parsed.test_cases.iter())
            .chain(parsed.api_routes.iter())
        {
            symbols.push(locate_symbol_with_trivia(&tree, &source, node));
        }

        Ok(Self {
            abs_path: abs_path.to_path_buf(),
            source,
            encoding,
            parsed,
            symbols,
            has_syntax_errors,
        })
    }

    /// Resolve a target symbol by exact name, `qualified_name`, `Class/method`, or `Class::method`
    /// purely against the freshly parsed CST symbols (never cached graph byte offsets).
    pub fn resolve_symbol(&self, query: &str) -> Option<&FreshSymbolSpan> {
        let matches = self.resolve_symbols(query);
        matches.into_iter().next()
    }

    /// Resolve all matching symbols in priority order.
    pub fn resolve_symbols(&self, query: &str) -> Vec<&FreshSymbolSpan> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let (parent_filter, leaf) = if let Some((p, l)) = q.rsplit_once('/') {
            (Some(p), l)
        } else if let Some((p, l)) = q.rsplit_once("::") {
            (Some(p), l)
        } else if let Some((p, l)) = q.rsplit_once('.') {
            (Some(p), l)
        } else {
            (None, q)
        };

        let mut scored: Vec<(u8, &FreshSymbolSpan)> = Vec::new();
        for sym in &self.symbols {
            let tier = if sym.name == q || sym.qualified_name == q {
                0
            } else if let Some(parent) = parent_filter {
                let leaf_matches = sym.name == leaf
                    || sym.name.ends_with(&format!(".{leaf}"))
                    || sym.name.ends_with(&format!("::{leaf}"));
                let parent_matches = sym
                    .enclosing_type
                    .as_deref()
                    .map(|t| t == parent)
                    .unwrap_or(false)
                    || sym.qualified_name.contains(parent)
                    || sym.name.starts_with(&format!("{parent}."))
                    || sym.name.starts_with(&format!("{parent}::"));
                if leaf_matches && parent_matches {
                    1
                } else {
                    continue;
                }
            } else if sym.name.ends_with(&format!(".{q}"))
                || sym.name.ends_with(&format!("::{q}"))
            {
                2
            } else {
                continue;
            };
            scored.push((tier, sym));
        }
        scored.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.declaration_span.start_byte.cmp(&b.1.declaration_span.start_byte))
        });
        scored.into_iter().map(|(_, s)| s).collect()
    }
}

/// Compute `declaration_span` vs. `full_symbol_span` (including immediately attached leading
/// doc-comments, attributes `#[...]`, decorators `@...`, and `export` wrappers) from a fresh CST.
pub fn locate_symbol_with_trivia(
    tree: &tree_sitter::Tree,
    source: &str,
    node: &ChronosNode,
) -> FreshSymbolSpan {
    let raw_start = node.location.start_byte;
    let raw_end = node.location.end_byte;

    let Some(decl_node) = find_cst_node_for_chronos(tree, source, node, raw_start, raw_end) else {
        let fallback_span = if raw_end > raw_start && raw_end <= source.len() {
            ByteSpan::from_byte_range(source, raw_start, raw_end)
        } else {
            line_range_to_byte_span(source, node.location.start_line, node.location.end_line)
        };
        let base_indent = extract_line_indent(source, fallback_span.start_byte);
        let lower_name = node.name.to_lowercase();
        let has_entrypoint_attr =
            lower_name == "main" || node.kind == NodeKind::ApiRoute || node.kind == NodeKind::TestCase;
        return FreshSymbolSpan {
            name: node.name.clone(),
            qualified_name: node.qualified_name.clone(),
            kind: node.kind.clone(),
            enclosing_type: None,
            declaration_span: fallback_span,
            full_symbol_span: fallback_span,
            leading_trivia_span: None,
            name_ident_span: None,
            export_prefix_span: None,
            base_indent,
            is_exported: false,
            has_entrypoint_attr,
            is_trait_impl: false,
            interface_impl_reason: None,
        };
    };

    let declaration_span = ByteSpan::from_ts_node(decl_node);
    let enclosing_type = find_enclosing_type_name(decl_node, source.as_bytes());
    let name_ident_span = find_name_ident_span(decl_node).map(ByteSpan::from_ts_node);
    let interface_impl_reason = detect_interface_or_override_guard(tree.root_node(), decl_node, source);
    let is_trait_impl = interface_impl_reason.is_some();

    // Handle wrapping syntax nodes (`decorated_definition`, single `lexical_declaration`, `export_statement`)
    let mut anchor = decl_node;
    let mut outer_end = declaration_span.end_byte;
    let mut decl_or_export_start = declaration_span.start_byte;
    let mut export_prefix_span: Option<ByteSpan> = None;
    let mut inner_decorator_start: Option<usize> = None;

    if let Some(parent) = anchor.parent() {
        if parent.kind() == "decorated_definition" {
            // Python decorators live inside `decorated_definition` before `function_definition` / `class_definition`
            let p_start = parent.start_byte();
            if p_start < decl_or_export_start {
                inner_decorator_start = Some(p_start);
            }
            anchor = parent;
            outer_end = outer_end.max(parent.end_byte());
        } else if matches!(parent.kind(), "lexical_declaration" | "variable_declaration")
            && decl_node.kind() == "variable_declarator"
            && parent.named_child_count() == 1
        {
            anchor = parent;
            decl_or_export_start = parent.start_byte();
            outer_end = outer_end.max(parent.end_byte());
        }
    }

    let mut is_exported_wrapper = false;
    if let Some(parent) = anchor.parent() {
        if parent.kind() == "export_statement" {
            is_exported_wrapper = true;
            // Collect decorators inside `export_statement` before the `export` token if any
            let mut cursor = parent.walk();
            let mut export_kw_start: Option<usize> = None;
            let mut pre_export_decorator_start: Option<usize> = None;
            for child in parent.children(&mut cursor) {
                if child.id() == anchor.id() {
                    break;
                }
                if child.kind() == "decorator" && export_kw_start.is_none() {
                    pre_export_decorator_start = Some(
                        pre_export_decorator_start
                            .map(|prev| prev.min(child.start_byte()))
                            .unwrap_or_else(|| child.start_byte()),
                    );
                } else if !child.is_named() && child.utf8_text(source.as_bytes()).ok() == Some("export") {
                    export_kw_start = Some(child.start_byte());
                }
            }

            let export_start = export_kw_start.unwrap_or_else(|| parent.start_byte());
            if export_start < decl_or_export_start {
                export_prefix_span = Some(ByteSpan::from_byte_range(
                    source,
                    export_start,
                    decl_or_export_start,
                ));
                decl_or_export_start = export_start;
            }
            if let Some(dec_start) = pre_export_decorator_start {
                inner_decorator_start = Some(
                    inner_decorator_start
                        .map(|p| p.min(dec_start))
                        .unwrap_or(dec_start),
                );
            }
            anchor = parent;
            outer_end = outer_end.max(parent.end_byte());
        }
    }

    let seed_trivia_start = inner_decorator_start.unwrap_or(decl_or_export_start);
    let trivia_start = walk_leading_trivia_start(anchor, source, seed_trivia_start);
    let trivia_end = if inner_decorator_start.is_some() {
        declaration_span.start_byte
    } else {
        decl_or_export_start
    };

    let leading_trivia_span = if trivia_start < trivia_end {
        Some(ByteSpan::from_byte_range(source, trivia_start, trivia_end))
    } else {
        None
    };

    let full_symbol_span = ByteSpan::from_byte_range(source, trivia_start, outer_end);
    let base_indent = extract_line_indent(source, declaration_span.start_byte);

    let full_text = full_symbol_span.slice(source);
    let is_exported = is_exported_wrapper
        || has_visibility_export(decl_node, source, &node.name);
    let short_name = node
        .name
        .rsplit(['.', ':'])
        .next()
        .unwrap_or(&node.name);
    let has_entrypoint_attr = short_name == "main"
        || node.kind == NodeKind::ApiRoute
        || node.kind == NodeKind::TestCase
        || full_text.contains("#[test]")
        || full_text.contains("#[tokio::main]")
        || full_text.contains("#[async_std::main]")
        || full_text.contains("#[actix_web::main]")
        || full_text.contains("#[rocket::main]")
        || full_text.contains(".route(")
        || full_text.contains(".get(")
        || full_text.contains(".post(")
        || full_text.contains(".put(")
        || full_text.contains(".delete(");

    FreshSymbolSpan {
        name: node.name.clone(),
        qualified_name: node.qualified_name.clone(),
        kind: node.kind.clone(),
        enclosing_type,
        declaration_span,
        full_symbol_span,
        leading_trivia_span,
        name_ident_span,
        export_prefix_span,
        base_indent,
        is_exported,
        has_entrypoint_attr,
        is_trait_impl,
        interface_impl_reason,
    }
}

fn find_cst_node_for_chronos<'a>(
    tree: &'a tree_sitter::Tree,
    source: &str,
    node: &ChronosNode,
    start_byte: usize,
    end_byte: usize,
) -> Option<tree_sitter::Node<'a>> {
    if end_byte <= start_byte || end_byte > source.len() {
        return None;
    }
    let mut curr = tree
        .root_node()
        .descendant_for_byte_range(start_byte, end_byte)?;
    while let Some(parent) = curr.parent() {
        if parent.start_byte() == start_byte
            && parent.end_byte() == end_byte
            && parent.kind() != "source_file"
            && parent.kind() != "program"
            && parent.kind() != "module"
            && parent.kind() != "translation_unit"
        {
            curr = parent;
        } else {
            break;
        }
    }
    let _ = node;
    Some(curr)
}

fn walk_leading_trivia_start(
    mut curr: tree_sitter::Node<'_>,
    source: &str,
    mut earliest_byte: usize,
) -> usize {
    while let Some(prev) = curr.prev_sibling() {
        if !is_attached_trivia_kind(prev.kind()) {
            break;
        }
        let gap_start = prev.end_byte();
        let gap_end = curr.start_byte().min(earliest_byte);
        if gap_start > gap_end || gap_end > source.len() {
            break;
        }
        let gap = &source[gap_start..gap_end];
        if !gap.trim().is_empty() {
            break;
        }
        // A blank line (2+ newlines in the gap) detaches the comment/block from this symbol.
        let newline_count = gap.bytes().filter(|&b| b == b'\n').count();
        if newline_count > 1 {
            break;
        }
        earliest_byte = earliest_byte.min(prev.start_byte());
        curr = prev;
    }
    earliest_byte
}

fn is_attached_trivia_kind(kind: &str) -> bool {
    matches!(
        kind,
        "attribute_item"
            | "inner_attribute_item"
            | "decorator"
            | "line_comment"
            | "block_comment"
            | "comment"
            | "doc_comment"
            | "marker_annotation"
            | "annotation"
    )
}

fn find_enclosing_type_name(mut node: tree_sitter::Node<'_>, src: &[u8]) -> Option<String> {
    while let Some(parent) = node.parent() {
        match parent.kind() {
            "class_declaration" | "class_definition" | "struct_item" | "interface_declaration" => {
                if let Some(name) = parent
                    .child_by_field_name("name")
                    .and_then(|n| n.utf8_text(src).ok())
                {
                    return Some(name.to_string());
                }
            }
            "impl_item" => {
                if let Some(ty) = parent
                    .child_by_field_name("type")
                    .and_then(|n| n.utf8_text(src).ok())
                {
                    let clean = ty.split('<').next().unwrap_or(ty).trim();
                    if !clean.is_empty() {
                        return Some(clean.to_string());
                    }
                }
            }
            _ => {}
        }
        node = parent;
    }
    None
}

fn find_name_ident_span(decl_node: tree_sitter::Node<'_>) -> Option<tree_sitter::Node<'_>> {
    if let Some(name_node) = decl_node.child_by_field_name("name") {
        return Some(name_node);
    }
    // C/C++ declarators nest `declarator` -> `identifier` / `field_identifier`
    let mut cursor_node = decl_node;
    while let Some(inner) = cursor_node.child_by_field_name("declarator") {
        if matches!(
            inner.kind(),
            "identifier" | "field_identifier" | "property_identifier" | "type_identifier"
        ) {
            return Some(inner);
        }
        cursor_node = inner;
    }
    let mut cursor = cursor_node.walk();
    for child in cursor_node.children(&mut cursor) {
        if matches!(
            child.kind(),
            "identifier" | "field_identifier" | "property_identifier" | "type_identifier"
        ) {
            return Some(child);
        }
    }
    None
}

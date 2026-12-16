//! AST-backed line exclusion and test-path guards for the polyglot route scanner.
//!
//! Prevents multiline string fixtures, Python docstrings, Rust `#[cfg(test)]` modules,
//! and test files from producing false-positive `ApiRoute` nodes while still allowing
//! outbound HTTP client calls in test files to act as verification surfaces.

use std::ops::RangeInclusive;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceLang {
    Rust,
    TypeScript,
    Python,
    Go,
    Cpp,
    Java,
}

/// Collect merged 1-based inclusive line ranges that must be skipped by the
/// line-based route scanner (multiline strings, Python docstrings/triple-quoted strings,
/// multiline block comments, Rust `#[cfg(test)]` modules, and non-route Rust raw strings).
pub fn excluded_line_ranges(
    root: tree_sitter::Node,
    source: &[u8],
    lang: SourceLang,
) -> Vec<RangeInclusive<usize>> {
    let mut raw_ranges: Vec<RangeInclusive<usize>> = Vec::new();
    let mut stack = vec![root];

    while let Some(node) = stack.pop() {
        let kind = node.kind();
        let start_line = node.start_position().row + 1;
        let end_line = node.end_position().row + 1;

        if lang == SourceLang::Rust && kind == "mod_item" && is_cfg_test_mod(node, source) {
            raw_ranges.push(start_line..=end_line);
            continue;
        }

        if matches!(kind, "block_comment" | "comment") && end_line > start_line {
            raw_ranges.push(start_line..=end_line);
            continue;
        }

        if is_string_literal_kind(kind) {
            if end_line > start_line {
                raw_ranges.push(start_line..=end_line);
                continue;
            }
            if lang == SourceLang::Python && is_python_docstring_or_triple_string(node, source) {
                raw_ranges.push(start_line..=end_line);
                continue;
            }
            if lang == SourceLang::Rust
                && kind == "raw_string_literal"
                && !raw_string_is_route_literal(node, source)
            {
                raw_ranges.push(start_line..=end_line);
                continue;
            }
        }

        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }

    merge_ranges(raw_ranges)
}

/// Binary-search check whether a 1-based line number falls inside any merged excluded range.
pub fn is_line_excluded(line_1based: usize, excluded: &[RangeInclusive<usize>]) -> bool {
    let idx = excluded.partition_point(|r| *r.end() < line_1based);
    excluded
        .get(idx)
        .map(|r| r.contains(&line_1based))
        .unwrap_or(false)
}

/// Returns true if the file path matches standard test file or directory conventions.
pub fn is_test_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let mut parts: Vec<&str> = normalized.split('/').filter(|s| !s.is_empty()).collect();
    let file_name = match parts.pop() {
        Some(f) => f,
        None => return false,
    };

    if parts.iter().any(|seg| *seg == "tests" || *seg == "__tests__") {
        return true;
    }

    if file_name.ends_with("_test.go")
        || file_name.ends_with("_test.py")
        || file_name.ends_with("_test.rs")
        || (file_name.starts_with("test_") && file_name.ends_with(".py"))
    {
        return true;
    }

    file_name.contains(".spec.") || file_name.contains(".test.")
}

fn is_string_literal_kind(kind: &str) -> bool {
    matches!(
        kind,
        "raw_string_literal"
            | "string_literal"
            | "template_string"
            | "string"
            | "concatenated_string"
            | "interpreted_string_literal"
            | "text_block"
    )
}

fn is_cfg_test_mod(node: tree_sitter::Node, source: &[u8]) -> bool {
    let mut prev = node.prev_sibling();
    while let Some(sib) = prev {
        match sib.kind() {
            "attribute_item" => {
                if let Ok(text) = sib.utf8_text(source) {
                    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
                    if compact.contains("cfg(test)") || compact.contains("cfg(all(test") {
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

fn is_python_docstring_or_triple_string(node: tree_sitter::Node, source: &[u8]) -> bool {
    if let Some(parent) = node.parent() {
        if parent.kind() == "expression_statement" {
            return true;
        }
    }
    let text = match node.utf8_text(source) {
        Ok(t) => t,
        Err(_) => return false,
    };
    let trimmed = text.trim_start_matches(|c: char| matches!(c, 'r' | 'R' | 'f' | 'F' | 'b' | 'B' | 'u' | 'U'));
    trimmed.starts_with("\"\"\"") || trimmed.starts_with("'''")
}

fn raw_string_is_route_literal(node: tree_sitter::Node, source: &[u8]) -> bool {
    let text = match node.utf8_text(source) {
        Ok(t) => t,
        Err(_) => return false,
    };
    if let Some(quote_idx) = text.find('"') {
        let inner = text[quote_idx + 1..].trim_start();
        return inner.starts_with('/') || inner.starts_with("http://") || inner.starts_with("https://");
    }
    false
}

fn merge_ranges(mut ranges: Vec<RangeInclusive<usize>>) -> Vec<RangeInclusive<usize>> {
    if ranges.is_empty() {
        return ranges;
    }
    ranges.sort_by_key(|r| (*r.start(), *r.end()));
    let mut merged: Vec<RangeInclusive<usize>> = Vec::with_capacity(ranges.len());
    for r in ranges {
        if let Some(last) = merged.last_mut() {
            if *r.start() <= last.end().saturating_add(1) {
                let new_end = (*last.end()).max(*r.end());
                *last = *last.start()..=new_end;
                continue;
            }
        }
        merged.push(r);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{GoParser, py_parser::PythonParser, rs_parser::RustParser};

    #[test]
    fn test_is_test_path_matrix() {
        assert!(is_test_path(Path::new("tests/api_integration.rs")));
        assert!(is_test_path(Path::new("chronos-core/tests/route_test.rs")));
        assert!(is_test_path(Path::new("pkg/orders_test.go")));
        assert!(is_test_path(Path::new("backend/test_routes.py")));
        assert!(is_test_path(Path::new("backend/routes_test.py")));
        assert!(is_test_path(Path::new("web/user.spec.ts")));
        assert!(is_test_path(Path::new("web/user.test.tsx")));

        assert!(!is_test_path(Path::new("fixtures/ts-express-api/src/orderService.ts")));
        assert!(!is_test_path(Path::new("src/routes/users.ts")));
        assert!(!is_test_path(Path::new("BillingServiceTest.java")));
    }

    #[test]
    fn test_rust_cfg_test_and_raw_string_emit_zero_routes() {
        let mut parser = RustParser::new().unwrap();
        let src = r##"
pub fn helper() {}

const DOC_EXAMPLE: &str = r#"
router.get('/doc-example', handler);
"#;

#[cfg(test)]
mod tests {
    const FIXTURE: &str = r#"router.get('/users/:id', h)"#;
    #[test]
    fn check() {
        let _ = FIXTURE;
    }
}
"##;
        let module = parser.parse_str(src, Path::new("src/parser.rs")).unwrap();
        assert!(
            module.api_routes.is_empty(),
            "Expected 0 routes from Rust raw strings and #[cfg(test)], got: {:?}",
            module.api_routes.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_python_triple_quoted_strings_emit_zero_routes() {
        let mut parser = PythonParser::new().unwrap();
        let src = r#"
def describe():
    """app.get('/x')"""
    sample = """
@app.get('/multiline-doc')
router.post('/multiline-router', h)
"""
    return sample
"#;
        let module = parser.parse_str(src, Path::new("src/docs.py")).unwrap();
        assert!(
            module.api_routes.is_empty(),
            "Expected 0 routes from Python docstrings/triple-quoted strings, got: {:?}",
            module.api_routes.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn test_go_test_file_suppresses_api_routes_but_keeps_http_client_calls() {
        let mut parser = GoParser::new().unwrap();
        let src = r#"
package api

import "net/http"

func TestOrdersEndpoint(t *testing.T) {
    router.GET("/should-not-create-route", handler)
    _, _ = http.Get("/api/orders")
}
"#;
        let module = parser
            .parse_source(Path::new("pkg/orders_test.go"), src)
            .unwrap();
        assert!(
            module.api_routes.is_empty(),
            "Test file must not emit ApiRoute nodes, got: {:?}",
            module.api_routes.iter().map(|r| &r.name).collect::<Vec<_>>()
        );
        assert!(
            module
                .call_refs
                .iter()
                .any(|c| c.callee_name == "ROUTE::/api/orders"),
            "Expected outbound HTTP call ROUTE::/api/orders to be preserved in test file, got: {:?}",
            module.call_refs
        );
    }
}

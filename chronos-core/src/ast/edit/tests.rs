use super::*;
use crate::ast::atomic_writer::FileEncodingMetadata;
use std::path::Path;

#[test]
fn test_apply_edits_in_memory_reverse_order() {
    let src = "fn alpha() { 1 } fn beta() { 2 }";
    let e1 = TextEdit::new("a.rs", 13, 14, 1, 1, "100");
    let e2 = TextEdit::new("a.rs", 29, 30, 1, 1, "200");
    let updated = apply_edits_in_memory(src, &[e1, e2]).unwrap();
    assert_eq!(updated, "fn alpha() { 100 } fn beta() { 200 }");
}

#[test]
fn test_apply_edits_rejects_overlap_and_bad_bounds() {
    let src = "hello world";
    let overlap = [
        TextEdit::new("a.rs", 0, 7, 1, 1, "x"),
        TextEdit::new("a.rs", 5, 11, 1, 1, "y"),
    ];
    assert!(apply_edits_in_memory(src, &overlap).is_err());

    let oob = TextEdit::new("a.rs", 0, 999, 1, 1, "z");
    assert!(oob.apply_in_memory(src).is_err());
}

#[test]
fn test_fresh_parse_locates_leading_attributes_and_doc_comments_across_rust_python_ts() {
    // 1. Rust: attached #[inline] + /// doc vs. detached header comment across blank line
    let rs_src = "// Section banner\n\n#[inline]\n/// Computes sum\npub fn compute_sum(a: i32, b: i32) -> i32 {\n    a + b\n}\n";
    let rs_fresh = FreshParsedFile::from_source_with_encoding(
        Path::new("lib.rs"),
        rs_src.to_string(),
        FileEncodingMetadata::default(),
    )
    .unwrap();
    let rs_sym = rs_fresh.resolve_symbol("compute_sum").unwrap();
    assert!(rs_sym.declaration_span.slice(rs_src).starts_with("pub fn compute_sum"));
    let rs_full = rs_sym.full_symbol_span.slice(rs_src);
    assert!(rs_full.starts_with("#[inline]\n/// Computes sum\npub fn compute_sum"));
    assert!(!rs_full.contains("Section banner"), "Blank-line separated comment must not attach");
    assert!(rs_sym.is_exported);

    // 2. Python: indented method with @staticmethod decorator + leading comment
    let py_src = "class MathSvc:\n    @staticmethod\n    # helper comment\n    def multiply(a, b):\n        return a * b\n";
    let py_fresh = FreshParsedFile::from_source_with_encoding(
        Path::new("svc.py"),
        py_src.to_string(),
        FileEncodingMetadata::default(),
    )
    .unwrap();
    let py_sym = py_fresh.resolve_symbol("MathSvc/multiply").unwrap();
    assert!(py_sym.declaration_span.slice(py_src).starts_with("def multiply(a, b):"));
    let py_full = py_sym.full_symbol_span.slice(py_src);
    assert!(py_full.starts_with("@staticmethod"));
    assert!(py_full.contains("def multiply(a, b):"));
    assert_eq!(py_sym.base_indent, "    ");

    // 3. TypeScript: JSDoc comment + export keyword wrapping function declaration
    let ts_src = "// header\n\n/** Greets a user */\nexport function greet(name: string): string {\n  return `Hi ${name}`;\n}\n";
    let ts_fresh = FreshParsedFile::from_source_with_encoding(
        Path::new("greet.ts"),
        ts_src.to_string(),
        FileEncodingMetadata::default(),
    )
    .unwrap();
    let ts_sym = ts_fresh.resolve_symbol("greet").unwrap();
    assert!(ts_sym.declaration_span.slice(ts_src).starts_with("function greet("));
    let ts_full = ts_sym.full_symbol_span.slice(ts_src);
    assert!(ts_full.starts_with("/** Greets a user */\nexport function greet("));
    assert!(ts_sym.is_exported);
    assert!(ts_sym.export_prefix_span.is_some());
}

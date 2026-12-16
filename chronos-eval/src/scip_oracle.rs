use crate::paths::normalize_scip_rel_path;
use anyhow::{Context, Result};
use protobuf::Message;
use scip::types::{occurrence, Index, Occurrence, PositionEncoding, SymbolRole};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::Path;

/// Internal function/method definition indexed by SCIP (1-based line).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OracleDef {
    pub file: String,
    pub line: usize,
    pub symbol: String,
    pub short_name: String,
}

/// Ground-truth internal function/method call occurrence extracted from SCIP (1-based lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OracleCall {
    pub file: String,
    pub line: usize,
    pub def_file: String,
    pub def_line: usize,
    pub symbol: String,
    pub short_name: String,
}

/// Summary of all internal function calls and coverage metadata extracted from an `index.scip`.
#[derive(Debug, Clone, Default)]
pub struct ScipOracleReport {
    pub calls: Vec<OracleCall>,
    pub internal_fn_defs: usize,
    pub oracle_files: BTreeSet<String>,
    pub skipped_import_or_non_call_refs: usize,
    pub skipped_external_refs: usize,
    pub unreadable_source_files: usize,
}

/// Read and parse a binary `index.scip` file from disk, then extract ground-truth calls.
pub fn load_oracle_from_scip_file(
    scip_path: &Path,
    workspace_root: &Path,
) -> Result<ScipOracleReport> {
    let bytes = fs::read(scip_path)
        .with_context(|| format!("Failed to read SCIP index at {}", scip_path.display()))?;
    let index = Index::parse_from_bytes(&bytes)
        .with_context(|| format!("Failed to decode protobuf SCIP index {}", scip_path.display()))?;
    Ok(extract_oracle_from_index(&index, Some(workspace_root)))
}

/// Extract internal function/method calls from an in-memory `scip::types::Index`.
///
/// When `workspace_root` is `Some`, source lines are loaded from `Document.text` if populated,
/// falling back to `workspace_root.join(doc.relative_path)` on disk.
pub fn extract_oracle_from_index(
    index: &Index,
    workspace_root: Option<&Path>,
) -> ScipOracleReport {
    let mut defs: HashMap<String, OracleDef> = HashMap::new();
    let mut oracle_files: BTreeSet<String> = BTreeSet::new();

    // Pass 1: collect internal function/method definitions.
    for doc in &index.documents {
        let rel_path = normalize_scip_rel_path(&doc.relative_path);
        if rel_path.is_empty() {
            continue;
        }
        oracle_files.insert(rel_path.clone());

        for occ in &doc.occurrences {
            if (occ.symbol_roles & (SymbolRole::Definition as i32)) == 0 {
                continue;
            }
            if !is_function_or_method_symbol(&occ.symbol) {
                continue;
            }
            let Some((start_line, _, _, _)) = extract_occurrence_range(occ) else {
                continue;
            };
            let short_name = extract_scip_method_short_name(&occ.symbol);
            defs.entry(occ.symbol.clone()).or_insert_with(|| OracleDef {
                file: rel_path.clone(),
                line: start_line + 1, // 0-based SCIP -> 1-based editor line
                symbol: occ.symbol.clone(),
                short_name,
            });
        }
    }

    let mut calls: Vec<OracleCall> = Vec::new();
    let mut skipped_import_or_non_call_refs = 0usize;
    let mut skipped_external_refs = 0usize;
    let mut unreadable_source_files = 0usize;

    // Pass 2: collect call-site references targeting internal definitions.
    for doc in &index.documents {
        let rel_path = normalize_scip_rel_path(&doc.relative_path);
        if rel_path.is_empty() {
            continue;
        }

        let source_text = load_document_text(doc, workspace_root);
        if source_text.is_none() {
            unreadable_source_files += 1;
        }
        let lines: Vec<&str> = source_text
            .as_deref()
            .map(|s| s.lines().collect())
            .unwrap_or_default();
        let encoding = doc
            .position_encoding
            .enum_value()
            .unwrap_or(PositionEncoding::UTF8CodeUnitOffsetFromLineStart);

        for occ in &doc.occurrences {
            // Exclude definitions and explicit SCIP import occurrences.
            let is_def = (occ.symbol_roles & (SymbolRole::Definition as i32)) != 0;
            let is_import = (occ.symbol_roles & (SymbolRole::Import as i32)) != 0;
            if is_def {
                continue;
            }
            if !is_function_or_method_symbol(&occ.symbol) {
                continue;
            }
            if is_import {
                skipped_import_or_non_call_refs += 1;
                continue;
            }
            let Some(def) = defs.get(&occ.symbol) else {
                skipped_external_refs += 1;
                continue;
            };
            let Some((start_line, _start_char, end_line, end_char)) =
                extract_occurrence_range(occ)
            else {
                continue;
            };

            if !lines.is_empty() && !looks_like_call_site(&lines, end_line, end_char, encoding) {
                skipped_import_or_non_call_refs += 1;
                continue;
            }

            calls.push(OracleCall {
                file: rel_path.clone(),
                line: start_line + 1,
                def_file: def.file.clone(),
                def_line: def.line,
                symbol: occ.symbol.clone(),
                short_name: def.short_name.clone(),
            });
        }
    }

    ScipOracleReport {
        calls,
        internal_fn_defs: defs.len(),
        oracle_files,
        skipped_import_or_non_call_refs,
        skipped_external_refs,
        unreadable_source_files,
    }
}

/// Returns true if a SCIP symbol string denotes a global function or method descriptor
/// (ending in `(<disambiguator>).`, e.g., `foo().`, `impl#[Foo]new().`, or `new(+1).`).
pub fn is_function_or_method_symbol(symbol: &str) -> bool {
    if symbol.is_empty() || symbol.starts_with("local ") {
        return false;
    }
    if let Ok(parsed) = scip::symbol::parse_symbol(symbol) {
        if let Some(last) = parsed.descriptors.last() {
            return matches!(
                last.suffix.enum_value(),
                Ok(scip::types::descriptor::Suffix::Method)
            );
        }
    }
    let Some(before_suffix) = symbol.strip_suffix(").") else {
        return false;
    };
    let Some(open_paren) = before_suffix.rfind('(') else {
        return false;
    };
    let disambiguator = &before_suffix[open_paren + 1..];
    disambiguator
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_'))
}

/// Extract the bare function/method identifier from a SCIP method symbol string.
/// Handles free functions (`util/helper().`), type methods (`Foo#new(+1).`),
/// and rust-analyzer impl methods (`graph/schema/impl#[ChronosGraph]new().`).
pub fn extract_scip_method_short_name(symbol: &str) -> String {
    if let Ok(parsed) = scip::symbol::parse_symbol(symbol) {
        if let Some(last) = parsed.descriptors.last() {
            if !last.name.is_empty() {
                return last.name.clone();
            }
        }
    }
    let before_suffix = symbol.strip_suffix(").").unwrap_or(symbol);
    let before_paren = match before_suffix.rfind('(') {
        Some(idx) => &before_suffix[..idx],
        None => before_suffix,
    };
    let raw = before_paren
        .rsplit(|c| matches!(c, '/' | '#' | '.' | ' ' | ':' | ']'))
        .next()
        .unwrap_or(before_paren);
    raw.trim_matches('`').to_string()
}

/// Decode a SCIP occurrence range into 0-based `(start_line, start_char, end_line, end_char)`.
/// Prefers `typed_range` when present and falls back to the legacy `range` vector.
pub fn extract_occurrence_range(occ: &Occurrence) -> Option<(usize, usize, usize, usize)> {
    if let Some(ref typed) = occ.typed_range {
        return match typed {
            occurrence::Typed_range::SingleLineRange(r) => {
                if r.line < 0 || r.start_character < 0 || r.end_character < 0 {
                    return None;
                }
                Some((
                    r.line as usize,
                    r.start_character as usize,
                    r.line as usize,
                    r.end_character as usize,
                ))
            }
            occurrence::Typed_range::MultiLineRange(r) => {
                if r.start_line < 0
                    || r.start_character < 0
                    || r.end_line < 0
                    || r.end_character < 0
                {
                    return None;
                }
                Some((
                    r.start_line as usize,
                    r.start_character as usize,
                    r.end_line as usize,
                    r.end_character as usize,
                ))
            }
            _ => None,
        };
    }

    match occ.range.as_slice() {
        [line, start_char, end_char] if *line >= 0 && *start_char >= 0 && *end_char >= 0 => {
            Some((
                *line as usize,
                *start_char as usize,
                *line as usize,
                *end_char as usize,
            ))
        }
        [sl, sc, el, ec] if *sl >= 0 && *sc >= 0 && *el >= 0 && *ec >= 0 => {
            Some((*sl as usize, *sc as usize, *el as usize, *ec as usize))
        }
        _ => None,
    }
}

fn load_document_text(
    doc: &scip::types::Document,
    workspace_root: Option<&Path>,
) -> Option<String> {
    if !doc.text.is_empty() {
        return Some(doc.text.clone());
    }
    let root = workspace_root?;
    let path = root.join(&doc.relative_path);
    fs::read_to_string(path).ok()
}

/// Heuristic call-site check: inspect source text immediately after `(end_line, end_char)`
/// and verify the next non-whitespace token begins with `(` or `::<` (Rust turbofish).
/// Filters out `use foo::bar;`, function values passed as callbacks, and doc references.
pub fn looks_like_call_site(
    lines: &[&str],
    end_line: usize,
    end_char: usize,
    encoding: PositionEncoding,
) -> bool {
    let Some(line) = lines.get(end_line) else {
        return false;
    };
    let tail = slice_from_column(line, end_char, encoding).trim_start();
    if starts_with_call_token(tail) {
        return true;
    }
    // Allow call opener on the immediately following line (e.g. formatted multiline calls).
    if tail.is_empty() || tail.starts_with("//") {
        if let Some(next_line) = lines.get(end_line + 1) {
            let next_trimmed = next_line.trim_start();
            return starts_with_call_token(next_trimmed);
        }
    }
    false
}

fn starts_with_call_token(trimmed: &str) -> bool {
    trimmed.starts_with('(') || trimmed.starts_with("::<")
}

fn slice_from_column(line: &str, col: usize, encoding: PositionEncoding) -> &str {
    match encoding {
        PositionEncoding::UTF16CodeUnitOffsetFromLineStart => {
            let mut utf16_pos = 0usize;
            for (byte_idx, ch) in line.char_indices() {
                if utf16_pos >= col {
                    return &line[byte_idx..];
                }
                utf16_pos += ch.len_utf16();
            }
            ""
        }
        PositionEncoding::UTF32CodeUnitOffsetFromLineStart => {
            for (char_idx, (byte_idx, _)) in line.char_indices().enumerate() {
                if char_idx >= col {
                    return &line[byte_idx..];
                }
            }
            ""
        }
        _ => {
            // Default: UTF-8 byte offset from line start (used by rust-analyzer).
            if col >= line.len() {
                return "";
            }
            let mut idx = col;
            while idx < line.len() && !line.is_char_boundary(idx) {
                idx += 1;
            }
            &line[idx..]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use scip::types::{Document, SingleLineRange};

    fn make_occ(symbol: &str, line0: i32, start_c: i32, end_c: i32, roles: i32) -> Occurrence {
        let mut occ = Occurrence::new();
        occ.symbol = symbol.to_string();
        occ.range = vec![line0, start_c, end_c];
        occ.symbol_roles = roles;
        occ
    }

    #[test]
    fn filters_imports_and_converts_zero_based_lines_to_one_based() {
        let sym_helper = "rust-analyzer cargo demo 0.1.0 util/helper().";
        let sym_ext = "rust-analyzer cargo std 1.0.0 println().";

        let mut def_doc = Document::new();
        def_doc.relative_path = "src/util.rs".to_string();
        def_doc.text = "pub fn helper(x: i32) -> i32 { x + 1 }\n".to_string();
        def_doc.occurrences.push(make_occ(
            sym_helper,
            0,
            7,
            13,
            SymbolRole::Definition as i32,
        ));

        let mut caller_doc = Document::new();
        caller_doc.relative_path = r"src\main.rs".to_string();
        caller_doc.text = concat!(
            "use crate::util::helper;\n",
            "fn run() {\n",
            "    let f = helper;\n",
            "    let a = helper(42);\n",
            "    let b = helper::<i32>(7);\n",
            "    println!(\"{a} {b}\");\n",
            "}\n",
        )
        .to_string();

        // Line 0: `use crate::util::helper;` (not marked Import role, must still be filtered by call check)
        caller_doc
            .occurrences
            .push(make_occ(sym_helper, 0, 17, 23, 0));
        // Line 2: `let f = helper;` (function value reference, not a call)
        caller_doc
            .occurrences
            .push(make_occ(sym_helper, 2, 12, 18, 0));
        // Line 3: `let a = helper(42);` (real call -> 1-based line 4)
        caller_doc
            .occurrences
            .push(make_occ(sym_helper, 3, 12, 18, 0));
        // Line 4: `let b = helper::<i32>(7);` (turbofish call via typed_range -> 1-based line 5)
        let mut turbo = Occurrence::new();
        turbo.symbol = sym_helper.to_string();
        let mut slr = SingleLineRange::new();
        slr.line = 4;
        slr.start_character = 12;
        slr.end_character = 18;
        turbo.set_single_line_range(slr);
        caller_doc.occurrences.push(turbo);
        // Line 5: external stdlib call (not in internal defs)
        caller_doc
            .occurrences
            .push(make_occ(sym_ext, 5, 4, 11, 0));

        let mut index = Index::new();
        index.documents.push(def_doc);
        index.documents.push(caller_doc);

        let report = extract_oracle_from_index(&index, None);
        assert_eq!(report.internal_fn_defs, 1);
        assert_eq!(report.skipped_import_or_non_call_refs, 2);
        assert_eq!(report.skipped_external_refs, 1);
        assert_eq!(report.calls.len(), 2);

        assert_eq!(
            report.calls[0],
            OracleCall {
                file: "src/main.rs".to_string(),
                line: 4,
                def_file: "src/util.rs".to_string(),
                def_line: 1,
                symbol: sym_helper.to_string(),
                short_name: "helper".to_string(),
            }
        );
        assert_eq!(report.calls[1].line, 5);
        assert_eq!(report.calls[1].def_line, 1);
    }

    #[test]
    fn handles_unicode_comments_and_disambiguated_method_symbols() {
        assert!(is_function_or_method_symbol(
            "rust-analyzer cargo demo 0.1.0 Foo#new(+1)."
        ));
        assert!(!is_function_or_method_symbol("local 42"));
        assert!(!is_function_or_method_symbol(
            "rust-analyzer cargo demo 0.1.0 Foo#"
        ));
        assert_eq!(
            extract_scip_method_short_name("rust-analyzer cargo demo 0.1.0 Foo#new(+1)."),
            "new"
        );
        assert!(is_function_or_method_symbol(
            "rust-analyzer cargo chronos-core 1.8.2 graph/schema/impl#[ChronosGraph]new()."
        ));
        assert_eq!(
            extract_scip_method_short_name(
                "rust-analyzer cargo chronos-core 1.8.2 graph/schema/impl#[ChronosGraph]new()."
            ),
            "new"
        );
        let lines = vec!["/* → */ foo(1);"];
        // UTF-8 byte offset of `foo` end: "/* → */ foo" -> 3 + 3 + 4 + 3 = 13
        let end_byte = lines[0].find('(').unwrap();
        assert!(looks_like_call_site(
            &lines,
            0,
            end_byte,
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart
        ));
    }
}

//! # Gate 1 — Unbypassable Syntax & Giant-ERROR Subtree Guard
//!
//! Collects all Tree-sitter `is_error() || is_missing()` CST diagnostics with `[line, end_line]`
//! spans, tracks cumulative multi-edit line shifts, blocks any new error or error overlapping
//! an edited hunk (`unbypassable: true`), and verifies edited symbols nested inside pre-existing
//! giant `ERROR` subtrees via both byte-coverage comparison and standalone CST parsing.

use std::path::Path;

use tree_sitter::{Node, Parser, Tree};

use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::edit::{FreshSymbolSpan, TextEdit};

use super::overlay::{ShadowGraphOverlay, StagedFileOverlay};
use super::{ChangeKind, FindingSeverity, GateKind, QualityFinding, QualityGateReport};

/// A single top-most `ERROR` or `MISSING` CST node span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SyntaxDiag {
    pub line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
    pub is_missing: bool,
    pub snippet: String,
}

/// An edited hunk mapped into `After(f)` 1-based line coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AfterHunk {
    pub start_line: usize,
    pub end_line: usize,
    pub start_byte: usize,
    pub end_byte: usize,
}

/// Execute Gate 1 over every staged/created file. Never bypassed by `Advisory` or `force: true`.
pub(crate) fn run_syntax_gate(overlay: &ShadowGraphOverlay<'_>, report: &mut QualityGateReport) {
    for file in &overlay.files {
        if !file.is_supported {
            continue;
        }
        let Some(ref tree_after) = file.tree_after else {
            report.push(QualityFinding::new(
                GateKind::Syntax,
                "syntax_parse_failed",
                FindingSeverity::Block,
                &file.file_rel,
                None,
                None,
                Some(1),
                Some(1),
                format!("Tree-sitter failed to parse staged file '{}'", file.file_rel),
                Some("Ensure the file contains valid UTF-8 source matching its extension".to_string()),
            ));
            continue;
        };

        let after_diags = collect_cst_error_diags(tree_after, &file.after_source);
        if after_diags.is_empty() {
            continue;
        }

        // Newly created files: every CST error is a hard unbypassable block.
        if file.kind == ChangeKind::CreateFile || file.before_source.is_none() {
            for diag in &after_diags {
                report.push(make_syntax_block(
                    &file.file_rel,
                    None,
                    diag,
                    format!(
                        "Syntax {} in newly created file '{}' at line {}-{}",
                        diag_label(diag),
                        file.file_rel,
                        diag.line,
                        diag.end_line
                    ),
                ));
            }
            continue;
        }

        let before_src = file.before_source.as_deref().unwrap_or("");
        let before_diags = file
            .tree_before
            .as_ref()
            .map(|t| collect_cst_error_diags(t, before_src))
            .unwrap_or_default();
        let after_hunks = compute_after_hunks(before_src, &file.edits);

        let mut reported_spans: Vec<(usize, usize)> = Vec::new();
        for diag in &after_diags {
            let overlaps_hunk = after_hunks
                .iter()
                .any(|h| diag.line <= h.end_line.saturating_add(1) && diag.end_line.saturating_add(1) >= h.start_line);
            let matches_preexisting = before_diags.iter().any(|bd| {
                let shifted_line = shift_before_line(bd.line, before_src, &file.edits);
                let shifted_end = shift_before_line(bd.end_line, before_src, &file.edits);
                bd.is_missing == diag.is_missing
                    && bd.snippet == diag.snippet
                    && diag.line.abs_diff(shifted_line) <= 1
                    && diag.end_line.abs_diff(shifted_end) <= 1
            });

            if overlaps_hunk || !matches_preexisting {
                reported_spans.push((diag.start_byte, diag.end_byte));
                let reason = if overlaps_hunk {
                    format!(
                        "Syntax {} overlapping edited hunk in '{}' at lines {}-{}",
                        diag_label(diag),
                        file.file_rel,
                        diag.line,
                        diag.end_line
                    )
                } else {
                    format!(
                        "New syntax {} introduced in '{}' at lines {}-{}",
                        diag_label(diag),
                        file.file_rel,
                        diag.line,
                        diag.end_line
                    )
                };
                report.push(make_syntax_block(&file.file_rel, None, diag, reason));
            }
        }

        // Giant pre-existing ERROR guard: ensure a new syntax error cannot hide inside
        // an existing ERROR subtree spanning across an edited symbol.
        if !before_diags.is_empty() {
            let before_reported_len = reported_spans.len();
            check_symbols_inside_preexisting_errors(
                file,
                before_src,
                &before_diags,
                &after_diags,
                &after_hunks,
                &reported_spans,
                report,
            );
            // Fallback if Tree-sitter swallowed the edited symbol itself into the ERROR subtree.
            let before_cov = merged_error_bytes(&before_diags);
            let after_cov = merged_error_bytes(&after_diags);
            if after_cov > before_cov
                && reported_spans.len() == before_reported_len
                && report.blocked.iter().all(|f| f.file != file.file_rel || f.gate != GateKind::Syntax)
            {
                let diag = &after_diags[0];
                report.push(QualityFinding::new(
                    GateKind::Syntax,
                    "syntax_error_coverage_grew",
                    FindingSeverity::Block,
                    &file.file_rel,
                    None,
                    None,
                    Some(diag.line),
                    Some(diag.end_line),
                    format!(
                        "Pre-existing ERROR subtree byte coverage grew in '{}' ({before_cov} -> {after_cov} bytes)",
                        file.file_rel
                    ),
                    Some("Fix syntax errors introduced inside the edited region".to_string()),
                ));
            }
        }
    }
}

fn check_symbols_inside_preexisting_errors(
    file: &StagedFileOverlay,
    before_src: &str,
    before_diags: &[SyntaxDiag],
    after_diags: &[SyntaxDiag],
    after_hunks: &[AfterHunk],
    already_reported: &[(usize, usize)],
    report: &mut QualityGateReport,
) {
    let before_cov = merged_error_bytes(before_diags);
    let after_cov = merged_error_bytes(after_diags);

    for sym_after in &file.symbols_after {
        let s_start = sym_after.declaration_span.start_byte;
        let s_end = sym_after.declaration_span.end_byte;
        let touches_hunk = after_hunks.iter().any(|h| h.start_byte <= s_end && h.end_byte >= s_start);
        if !touches_hunk {
            continue;
        }
        let matching_before = file
            .symbols_before
            .iter()
            .find(|sb| sb.name == sym_after.name && sb.kind == sym_after.kind);
        let spanned_by_before_err = matching_before.is_some_and(|sb| {
            before_diags.iter().any(|bd| {
                bd.start_byte <= sb.declaration_span.start_byte
                    && sb.declaration_span.end_byte <= bd.end_byte
            })
        }) || before_diags.iter().any(|bd| {
            let shifted_s = shift_before_line(bd.line, before_src, &file.edits);
            let shifted_e = shift_before_line(bd.end_line, before_src, &file.edits);
            shifted_s <= sym_after.declaration_span.start_line
                && sym_after.declaration_span.end_line <= shifted_e
        });
        if !spanned_by_before_err {
            continue;
        }

        let sym_cov_after = span_overlap_error_bytes(after_diags, s_start, s_end);
        let sym_cov_before = matching_before
            .map(|sb| {
                span_overlap_error_bytes(
                    before_diags,
                    sb.declaration_span.start_byte,
                    sb.declaration_span.end_byte,
                )
            })
            .unwrap_or(0);
        let already_blocked = already_reported
            .iter()
            .any(|&(rs, re)| rs <= s_end && re >= s_start);

        if (after_cov > before_cov || sym_cov_after > sym_cov_before) && !already_blocked {
            report.push(QualityFinding::new(
                GateKind::Syntax,
                "syntax_error_coverage_grew",
                FindingSeverity::Block,
                &file.file_rel,
                Some(sym_after.name.clone()),
                None,
                Some(sym_after.declaration_span.start_line),
                Some(sym_after.declaration_span.end_line),
                format!(
                    "Edited symbol '{}' lies inside a pre-existing ERROR subtree and error byte coverage grew ({} -> {} file bytes, {} -> {} symbol bytes)",
                    sym_after.name, before_cov, after_cov, sym_cov_before, sym_cov_after
                ),
                Some("Fix syntax errors introduced inside the edited symbol".to_string()),
            ));
            continue;
        }

        if let Some(err_diag) = standalone_parse_symbol(&file.file_path, &file.after_source, sym_after) {
            if !already_blocked {
                report.push(make_syntax_block(
                    &file.file_rel,
                    Some(sym_after.name.clone()),
                    &SyntaxDiag {
                        line: sym_after.declaration_span.start_line + err_diag.line.saturating_sub(1),
                        end_line: sym_after.declaration_span.start_line + err_diag.end_line.saturating_sub(1),
                        start_byte: s_start,
                        end_byte: s_end,
                        is_missing: err_diag.is_missing,
                        snippet: err_diag.snippet.clone(),
                    },
                    format!(
                        "Standalone CST parse of edited symbol '{}' (inside pre-existing ERROR subtree) failed with syntax {}",
                        sym_after.name,
                        diag_label(&err_diag)
                    ),
                ));
            }
        }
    }
}

/// Standalone parse of a single symbol snippet, adding minimal enclosing scaffolding for methods.
fn standalone_parse_symbol(
    file_path: &Path,
    source: &str,
    sym: &FreshSymbolSpan,
) -> Option<SyntaxDiag> {
    let slice = sym.declaration_span.slice(source);
    if slice.trim().is_empty() {
        return None;
    }
    let lang = LanguageDispatcher::language_for_path(file_path).ok()?;
    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let wrapped = if sym.enclosing_type.is_some() {
        match ext.as_str() {
            "rs" => format!("impl _ {{\n{slice}\n}}"),
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "java" => format!("class _ {{\n{slice}\n}}"),
            "cpp" | "cc" | "cxx" | "hpp" => format!("struct _ {{\n{slice}\n}};"),
            _ => slice.to_string(),
        }
    } else {
        slice.to_string()
    };
    let mut parser = Parser::new();
    parser.set_language(&lang).ok()?;
    let tree = parser.parse(&wrapped, None)?;
    collect_cst_error_diags(&tree, &wrapped).into_iter().next()
}

/// Compute non-overlapping edited hunk spans mapped to 1-based lines in `After(f)`.
pub(crate) fn compute_after_hunks(before_src: &str, edits: &[TextEdit]) -> Vec<AfterHunk> {
    if edits.is_empty() {
        return Vec::new();
    }
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by_key(|e| (e.start_byte, e.end_byte));

    let mut cum_line_shift: isize = 0;
    let mut cum_byte_shift: isize = 0;
    let mut out = Vec::with_capacity(sorted.len());
    for edit in sorted {
        let old_newlines = if edit.end_byte <= before_src.len() && edit.start_byte <= edit.end_byte {
            before_src[edit.start_byte..edit.end_byte].bytes().filter(|&b| b == b'\n').count() as isize
        } else {
            edit.end_line.saturating_sub(edit.start_line) as isize
        };
        let new_newlines = edit.replacement.bytes().filter(|&b| b == b'\n').count() as isize;
        let old_bytes = edit.end_byte.saturating_sub(edit.start_byte) as isize;
        let new_bytes = edit.replacement.len() as isize;

        let start_line = (edit.start_line as isize + cum_line_shift).max(1) as usize;
        let end_line = (start_line as isize + new_newlines).max(start_line as isize) as usize;
        let start_byte = (edit.start_byte as isize + cum_byte_shift).max(0) as usize;
        let end_byte = (start_byte as isize + new_bytes).max(start_byte as isize) as usize;

        out.push(AfterHunk { start_line, end_line, start_byte, end_byte });
        cum_line_shift += new_newlines - old_newlines;
        cum_byte_shift += new_bytes - old_bytes;
    }
    out
}

/// Shift a 1-based line from `Before(f)` into `After(f)` using `sum(delta_i for edit_i.end_line < L)`.
pub(crate) fn shift_before_line(before_line: usize, before_src: &str, edits: &[TextEdit]) -> usize {
    let mut delta: isize = 0;
    for edit in edits {
        if edit.end_line < before_line {
            let old_nl = if edit.end_byte <= before_src.len() && edit.start_byte <= edit.end_byte {
                before_src[edit.start_byte..edit.end_byte].bytes().filter(|&b| b == b'\n').count() as isize
            } else {
                edit.end_line.saturating_sub(edit.start_line) as isize
            };
            let new_nl = edit.replacement.bytes().filter(|&b| b == b'\n').count() as isize;
            delta += new_nl - old_nl;
        }
    }
    (before_line as isize + delta).max(1) as usize
}

/// Collect top-most `ERROR` and `MISSING` CST nodes from `tree`.
pub(crate) fn collect_cst_error_diags(tree: &Tree, source: &str) -> Vec<SyntaxDiag> {
    let mut out = Vec::new();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.is_error() || node.is_missing() {
            out.push(node_to_diag(node, source));
            continue;
        }
        if !node.has_error() {
            continue;
        }
        let mut cursor = node.walk();
        for child in node.children(&mut cursor) {
            if child.has_error() || child.is_error() || child.is_missing() {
                stack.push(child);
            }
        }
    }
    out.sort_by_key(|d| (d.start_byte, d.end_byte));
    out
}

fn node_to_diag(node: Node<'_>, source: &str) -> SyntaxDiag {
    let start_byte = node.start_byte();
    let end_byte = node.end_byte();
    let line = node.start_position().row + 1;
    let end_line = node.end_position().row + 1;
    let snippet = if node.is_missing() {
        format!("MISSING {}", node.kind())
    } else if end_byte > start_byte && end_byte <= source.len() {
        let raw = &source[start_byte..end_byte];
        let trimmed: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        if trimmed.len() > 64 {
            let mut end = 64;
            while end > 0 && !trimmed.is_char_boundary(end) { end -= 1; }
            format!("{}...", &trimmed[..end])
        } else {
            trimmed
        }
    } else {
        node.kind().to_string()
    };
    SyntaxDiag { line, end_line, start_byte, end_byte, is_missing: node.is_missing(), snippet }
}

fn merged_error_bytes(diags: &[SyntaxDiag]) -> usize {
    span_overlap_error_bytes(diags, 0, usize::MAX)
}

fn span_overlap_error_bytes(diags: &[SyntaxDiag], lo: usize, hi: usize) -> usize {
    let mut intervals: Vec<(usize, usize)> = diags
        .iter()
        .filter_map(|d| {
            let s = d.start_byte.max(lo);
            let e = d.end_byte.min(hi);
            (e > s).then_some((s, e))
        })
        .collect();
    if intervals.is_empty() {
        return 0;
    }
    intervals.sort_unstable();
    let (mut total, mut cur_s, mut cur_e) = (0usize, intervals[0].0, intervals[0].1);
    for (s, e) in intervals.into_iter().skip(1) {
        if s <= cur_e {
            cur_e = cur_e.max(e);
        } else {
            total += cur_e - cur_s;
            cur_s = s;
            cur_e = e;
        }
    }
    total + (cur_e - cur_s)
}

fn diag_label(diag: &SyntaxDiag) -> &'static str {
    if diag.is_missing { "MISSING token" } else { "ERROR" }
}

fn make_syntax_block(
    file_rel: &str,
    symbol: Option<String>,
    diag: &SyntaxDiag,
    message: String,
) -> QualityFinding {
    QualityFinding::new(
        GateKind::Syntax,
        if diag.is_missing { "syntax_missing_token" } else { "syntax_error" },
        FindingSeverity::Block,
        file_rel,
        symbol,
        None,
        Some(diag.line),
        Some(diag.end_line),
        format!("{message} (`{}`)", diag.snippet),
        Some("Fix the syntax error before committing; Gate 1 syntax blocks cannot be bypassed".to_string()),
    )
}

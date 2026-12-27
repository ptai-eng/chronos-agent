//! Byte-span `TextEdit` primitive, `ByteSpan` helpers, and unified diff formatting.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// A single byte-span replacement in a source file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEdit {
    pub file: PathBuf,
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub replacement: String,
}

impl TextEdit {
    pub fn new(
        file: impl Into<PathBuf>,
        start_byte: usize,
        end_byte: usize,
        start_line: usize,
        end_line: usize,
        replacement: impl Into<String>,
    ) -> Self {
        Self {
            file: file.into(),
            start_byte,
            end_byte,
            start_line,
            end_line,
            replacement: replacement.into(),
        }
    }

    /// Apply a single `TextEdit` to an in-memory source string, checking UTF-8 char boundaries.
    pub fn apply_in_memory(&self, source: &str) -> Result<String> {
        apply_edits_in_memory(source, std::slice::from_ref(self))
    }
}

/// Apply non-overlapping `TextEdit`s in reverse byte order to preserve earlier byte offsets.
pub fn apply_edits_in_memory(source: &str, edits: &[TextEdit]) -> Result<String> {
    if edits.is_empty() {
        return Ok(source.to_string());
    }
    let mut sorted: Vec<&TextEdit> = edits.iter().collect();
    sorted.sort_by(|a, b| {
        b.start_byte
            .cmp(&a.start_byte)
            .then_with(|| b.end_byte.cmp(&a.end_byte))
    });

    let mut out = source.to_string();
    let mut last_start = usize::MAX;

    for edit in sorted {
        if edit.start_byte > edit.end_byte || edit.end_byte > source.len() {
            bail!(
                "TextEdit byte range {}..{} out of bounds for source length {}",
                edit.start_byte,
                edit.end_byte,
                source.len()
            );
        }
        if edit.end_byte > last_start {
            bail!(
                "Overlapping TextEdit detected ending at {} (next started at {})",
                edit.end_byte,
                last_start
            );
        }
        if !source.is_char_boundary(edit.start_byte) || !source.is_char_boundary(edit.end_byte) {
            bail!(
                "TextEdit byte range {}..{} is not on UTF-8 char boundaries",
                edit.start_byte,
                edit.end_byte
            );
        }
        out.replace_range(edit.start_byte..edit.end_byte, &edit.replacement);
        last_start = edit.start_byte;
    }

    Ok(out)
}

/// Contiguous UTF-8 byte & 1-indexed line span in a fresh source buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ByteSpan {
    pub start_byte: usize,
    pub end_byte: usize,
    pub start_line: usize,
    pub end_line: usize,
    pub start_col: usize,
    pub end_col: usize,
}

impl ByteSpan {
    pub fn from_ts_node(node: tree_sitter::Node<'_>) -> Self {
        let s = node.start_position();
        let e = node.end_position();
        Self {
            start_byte: node.start_byte(),
            end_byte: node.end_byte(),
            start_line: s.row + 1,
            end_line: e.row + 1,
            start_col: s.column,
            end_col: e.column,
        }
    }

    pub fn from_byte_range(source: &str, start_byte: usize, end_byte: usize) -> Self {
        let clamped_start = start_byte.min(source.len());
        let clamped_end = end_byte.max(clamped_start).min(source.len());
        let (start_line, start_col) = byte_to_line_col(source, clamped_start);
        let (end_line, end_col) = byte_to_line_col(source, clamped_end);
        Self {
            start_byte: clamped_start,
            end_byte: clamped_end,
            start_line,
            end_line,
            start_col,
            end_col,
        }
    }

    pub fn slice<'a>(&self, source: &'a str) -> &'a str {
        let start = self.start_byte.min(source.len());
        let end = self.end_byte.max(start).min(source.len());
        &source[start..end]
    }
}

pub(super) fn extract_line_indent(source: &str, byte_pos: usize) -> String {
    let pos = byte_pos.min(source.len());
    let line_start = source[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    source[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

pub(super) fn line_range_to_byte_span(
    source: &str,
    start_line: usize,
    end_line: usize,
) -> ByteSpan {
    let mut line_starts = vec![0usize];
    for (idx, b) in source.bytes().enumerate() {
        if b == b'\n' {
            line_starts.push(idx + 1);
        }
    }
    let s_idx = start_line.saturating_sub(1).min(line_starts.len().saturating_sub(1));
    let e_idx = end_line.max(start_line);
    let start_byte = line_starts[s_idx];
    let end_byte = if e_idx < line_starts.len() {
        line_starts[e_idx].saturating_sub(1)
    } else {
        source.len()
    };
    ByteSpan::from_byte_range(source, start_byte, end_byte)
}

fn byte_to_line_col(source: &str, byte_pos: usize) -> (usize, usize) {
    let prefix = &source[..byte_pos.min(source.len())];
    let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
    let col = prefix
        .rfind('\n')
        .map(|nl| prefix.len() - nl - 1)
        .unwrap_or(prefix.len());
    (line, col)
}

/// Generate a compact human-readable unified diff between `old_src` and `new_src`.
pub fn generate_unified_diff(file_label: &str, old_src: &str, new_src: &str) -> String {
    if old_src == new_src {
        return String::new();
    }
    let old_lines: Vec<&str> = old_src.lines().collect();
    let new_lines: Vec<&str> = new_src.lines().collect();

    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }

    let mut old_end = old_lines.len();
    let mut new_end = new_lines.len();
    while old_end > prefix
        && new_end > prefix
        && old_lines[old_end - 1] == new_lines[new_end - 1]
    {
        old_end -= 1;
        new_end -= 1;
    }

    let ctx_before = prefix.saturating_sub(2);
    let ctx_after_old = (old_end + 2).min(old_lines.len());
    let ctx_after_new = (new_end + 2).min(new_lines.len());

    let mut out = format!("--- a/{}\n+++ b/{}\n", file_label, file_label);
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        ctx_before + 1,
        ctx_after_old.saturating_sub(ctx_before),
        ctx_before + 1,
        ctx_after_new.saturating_sub(ctx_before)
    ));
    for line in &old_lines[ctx_before..prefix] {
        out.push_str(&format!(" {line}\n"));
    }
    for line in &old_lines[prefix..old_end] {
        out.push_str(&format!("-{line}\n"));
    }
    for line in &new_lines[prefix..new_end] {
        out.push_str(&format!("+{line}\n"));
    }
    for line in &old_lines[old_end..ctx_after_old] {
        out.push_str(&format!(" {line}\n"));
    }
    out
}

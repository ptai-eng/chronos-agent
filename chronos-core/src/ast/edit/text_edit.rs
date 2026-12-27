//! Byte-span `TextEdit` primitive, `ByteSpan` helpers, and multi-hunk unified diff formatting.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const UNIFIED_CONTEXT_LINES: usize = 3;
const MYERS_MAX_D: usize = 512;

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
/// Zero-width insertions at the same anchor preserve declared `op_index` order by sorting
/// `(start_byte DESC, end_byte DESC, op_index DESC)`. Rejects overlapping non-empty spans
/// and zero-width insertions strictly inside a replace/delete span.
pub fn apply_edits_in_memory(source: &str, edits: &[TextEdit]) -> Result<String> {
    if edits.is_empty() {
        return Ok(source.to_string());
    }

    let mut sorted: Vec<(usize, &TextEdit)> = edits.iter().enumerate().collect();
    sorted.sort_by(|(idx_a, a), (idx_b, b)| {
        b.start_byte
            .cmp(&a.start_byte)
            .then_with(|| b.end_byte.cmp(&a.end_byte))
            .then_with(|| idx_b.cmp(idx_a))
    });

    // Validate bounds, UTF-8 boundaries, non-empty overlaps, and strict zero-width containment
    // before mutating the output buffer.
    let mut prev: Option<(usize, &TextEdit)> = None;
    for &(op_idx, edit) in &sorted {
        if edit.start_byte > edit.end_byte || edit.end_byte > source.len() {
            bail!(
                "TextEdit #{op_idx} byte range {}..{} out of bounds for source length {}",
                edit.start_byte,
                edit.end_byte,
                source.len()
            );
        }
        if !source.is_char_boundary(edit.start_byte) || !source.is_char_boundary(edit.end_byte) {
            bail!(
                "TextEdit #{op_idx} byte range {}..{} is not on UTF-8 char boundaries",
                edit.start_byte,
                edit.end_byte
            );
        }
        if let Some((prev_idx, p)) = prev {
            let zero_inside_span = p.start_byte == p.end_byte
                && edit.start_byte < p.start_byte
                && p.start_byte < edit.end_byte;
            let non_empty_overlap = p.start_byte < p.end_byte
                && edit.start_byte < edit.end_byte
                && edit.start_byte < p.end_byte
                && p.start_byte < edit.end_byte;
            if zero_inside_span {
                bail!(
                    "Zero-width insertion #{prev_idx} at byte {} falls strictly inside TextEdit #{op_idx} ({}..{})",
                    p.start_byte,
                    edit.start_byte,
                    edit.end_byte
                );
            }
            if non_empty_overlap || edit.end_byte > p.start_byte {
                bail!(
                    "Overlapping TextEdit #{op_idx} ({}..{}) conflicts with #{prev_idx} ({}..{})",
                    edit.start_byte,
                    edit.end_byte,
                    p.start_byte,
                    p.end_byte
                );
            }
        }
        prev = Some((op_idx, edit));
    }

    let mut out = source.to_string();
    for &(_, edit) in &sorted {
        out.replace_range(edit.start_byte..edit.end_byte, &edit.replacement);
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
    let s_idx = start_line
        .saturating_sub(1)
        .min(line_starts.len().saturating_sub(1));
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DiffOp {
    Equal(usize, usize),
    Delete(usize),
    Insert(usize),
}

fn fallback_delete_insert(
    old_len: usize,
    new_len: usize,
    old_offset: usize,
    new_offset: usize,
) -> Vec<DiffOp> {
    let mut ops = Vec::with_capacity(old_len + new_len);
    for i in 0..old_len {
        ops.push(DiffOp::Delete(old_offset + i));
    }
    for j in 0..new_len {
        ops.push(DiffOp::Insert(new_offset + j));
    }
    ops
}

fn myers_diff_middle(
    old_lines: &[&str],
    new_lines: &[&str],
    old_offset: usize,
    new_offset: usize,
) -> Vec<DiffOp> {
    let n = old_lines.len();
    let m = new_lines.len();
    if n == 0 || m == 0 {
        return fallback_delete_insert(n, m, old_offset, new_offset);
    }

    let max_d = n + m;
    if max_d > 2 * MYERS_MAX_D {
        return fallback_delete_insert(n, m, old_offset, new_offset);
    }

    let offset = max_d as isize;
    let mut v = vec![0isize; 2 * max_d + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let mut found_d: Option<usize> = None;

    'outer: for d in 0..=max_d.min(MYERS_MAX_D) {
        trace.push(v.clone());
        let di = d as isize;
        let mut k = -di;
        while k <= di {
            let idx = (k + offset) as usize;
            let mut x = if k == -di || (k != di && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while x >= 0
                && y >= 0
                && (x as usize) < n
                && (y as usize) < m
                && old_lines[x as usize] == new_lines[y as usize]
            {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= 0 && y >= 0 && x as usize == n && y as usize == m {
                found_d = Some(d);
                break 'outer;
            }
            k += 2;
        }
    }

    let Some(total_d) = found_d else {
        return fallback_delete_insert(n, m, old_offset, new_offset);
    };

    let mut ops = Vec::with_capacity(n + m);
    let mut x = n as isize;
    let mut y = m as isize;
    for d in (0..=total_d).rev() {
        let prev_v = &trace[d];
        let k = x - y;
        let di = d as isize;
        let prev_k = if d == 0 {
            0
        } else if k == -di
            || (k != di && prev_v[(k - 1 + offset) as usize] < prev_v[(k + 1 + offset) as usize])
        {
            k + 1
        } else {
            k - 1
        };
        let prev_x = if d == 0 {
            0
        } else {
            prev_v[(prev_k + offset) as usize]
        };
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
            ops.push(DiffOp::Equal(
                old_offset + x as usize,
                new_offset + y as usize,
            ));
        }
        if d > 0 {
            if x == prev_x {
                y -= 1;
                ops.push(DiffOp::Insert(new_offset + y as usize));
            } else {
                x -= 1;
                ops.push(DiffOp::Delete(old_offset + x as usize));
            }
        }
    }
    ops.reverse();
    ops
}

/// Generate a multi-hunk unified diff with 3 lines of surrounding context between `old_src` and `new_src`.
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

    let mut ops = Vec::with_capacity(old_lines.len().max(new_lines.len()) + 8);
    for i in 0..prefix {
        ops.push(DiffOp::Equal(i, i));
    }
    ops.extend(myers_diff_middle(
        &old_lines[prefix..old_end],
        &new_lines[prefix..new_end],
        prefix,
        prefix,
    ));
    let suffix_len = old_lines.len() - old_end;
    for s in 0..suffix_len {
        ops.push(DiffOp::Equal(old_end + s, new_end + s));
    }

    let changed_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(i, op)| (!matches!(op, DiffOp::Equal(_, _))).then_some(i))
        .collect();
    if changed_indices.is_empty() {
        return String::new();
    }

    // Group edits whose surrounding 3-line context windows touch or overlap.
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    let mut hunk_start = changed_indices[0].saturating_sub(UNIFIED_CONTEXT_LINES);
    let mut hunk_end = (changed_indices[0] + UNIFIED_CONTEXT_LINES + 1).min(ops.len());
    for &idx in &changed_indices[1..] {
        let next_start = idx.saturating_sub(UNIFIED_CONTEXT_LINES);
        let next_end = (idx + UNIFIED_CONTEXT_LINES + 1).min(ops.len());
        if next_start <= hunk_end {
            hunk_end = next_end;
        } else {
            hunks.push((hunk_start, hunk_end));
            hunk_start = next_start;
            hunk_end = next_end;
        }
    }
    hunks.push((hunk_start, hunk_end));

    let mut out = format!("--- a/{file_label}\n+++ b/{file_label}\n");
    for (start, end) in hunks {
        let mut old_count = 0usize;
        let mut new_count = 0usize;
        let mut first_old: Option<usize> = None;
        let mut first_new: Option<usize> = None;

        for op in &ops[start..end] {
            match *op {
                DiffOp::Equal(oi, ni) => {
                    first_old.get_or_insert(oi + 1);
                    first_new.get_or_insert(ni + 1);
                    old_count += 1;
                    new_count += 1;
                }
                DiffOp::Delete(oi) => {
                    first_old.get_or_insert(oi + 1);
                    old_count += 1;
                }
                DiffOp::Insert(ni) => {
                    first_new.get_or_insert(ni + 1);
                    new_count += 1;
                }
            }
        }

        let old_start = first_old.unwrap_or(0);
        let new_start = first_new.unwrap_or(0);
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[start..end] {
            match *op {
                DiffOp::Equal(oi, _) => out.push_str(&format!(" {}\n", old_lines[oi])),
                DiffOp::Delete(oi) => out.push_str(&format!("-{}\n", old_lines[oi])),
                DiffOp::Insert(ni) => out.push_str(&format!("+{}\n", new_lines[ni])),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_zero_width_insertions_preserve_declared_order_and_reject_strict_interior() {
        let src = "hello world";
        let inserts = [
            TextEdit::new("a.rs", 5, 5, 1, 1, " [1]"),
            TextEdit::new("a.rs", 5, 5, 1, 1, " [2]"),
            TextEdit::new("a.rs", 5, 5, 1, 1, " [3]"),
        ];
        assert_eq!(
            apply_edits_in_memory(src, &inserts).unwrap(),
            "hello [1] [2] [3] world"
        );

        let boundary = [
            TextEdit::new("a.rs", 6, 11, 1, 1, "rust"),
            TextEdit::new("a.rs", 6, 6, 1, 1, "<"),
            TextEdit::new("a.rs", 11, 11, 1, 1, ">"),
        ];
        assert_eq!(
            apply_edits_in_memory(src, &boundary).unwrap(),
            "hello <rust>"
        );

        let interior = [
            TextEdit::new("a.rs", 0, 5, 1, 1, "hi"),
            TextEdit::new("a.rs", 2, 2, 1, 1, "X"),
        ];
        assert!(apply_edits_in_memory(src, &interior).is_err());
    }

    #[test]
    fn test_generate_unified_diff_multi_hunk_and_merge() {
        assert_eq!(generate_unified_diff("a.rs", "x\n", "x\n"), "");

        let old_lines: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
        let mut new_lines = old_lines.clone();
        new_lines[1] = "line 2 edited".to_string();
        new_lines[18] = "line 19 edited".to_string();
        let diff = generate_unified_diff(
            "demo.rs",
            &old_lines.join("\n"),
            &new_lines.join("\n"),
        );
        assert_eq!(diff.matches("@@ ").count(), 2, "expected 2 separate hunks:\n{diff}");
        assert!(diff.contains("-line 2\n+line 2 edited\n"));
        assert!(diff.contains("-line 19\n+line 19 edited\n"));
        assert!(diff.contains(" line 5\n"), "3 lines trailing context");
        assert!(diff.contains(" line 16\n"), "3 lines leading context");

        // Close edits (within 6 unchanged lines) merge into a single hunk.
        let mut close_lines = old_lines.clone();
        close_lines[1] = "line 2 edited".to_string();
        close_lines[7] = "line 8 edited".to_string();
        let merged = generate_unified_diff(
            "demo.rs",
            &old_lines.join("\n"),
            &close_lines.join("\n"),
        );
        assert_eq!(merged.matches("@@ ").count(), 1, "close edits must merge:\n{merged}");

        let created = generate_unified_diff("new.rs", "", "a\nb\n");
        assert!(created.contains("@@ -0,0 +1,2 @@\n+a\n+b\n"));
        let deleted = generate_unified_diff("old.rs", "a\nb\n", "");
        assert!(deleted.contains("@@ -1,2 +0,0 @@\n-a\n-b\n"));
    }
}

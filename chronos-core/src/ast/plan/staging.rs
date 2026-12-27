//! # Patch Plan Phase 0 & Phase 1 Staging (Zero Disk Writes, Zero Graph Mutations)
//!
//! Validates caps, writable workspace paths, optimistic `xxHash64` tokens (collecting all
//! mismatches at once), per-symbol conflict rules, `apply_edits_in_memory` composition with
//! local 1-blank-line `DeleteSymbol` trimming, multi-hunk unified diffs, and 4-gate
//! `ShadowGraphOverlay` quality delta evaluation.

use super::hash::{
    compute_canonical_file_hash, compute_raw_disk_xxh64, compute_symbol_hash_for_fresh,
    normalize_lf_no_bom, verify_optimistic_hash,
};
use super::{
    FileDiffSummary, HashMismatchEntry, PatchOperation, PatchPlanRequest, PlanOperationKind,
    MAX_OP_BYTES, MAX_PLAN_FILES, MAX_PLAN_OPS, MAX_TOTAL_BYTES,
};
use crate::ast::atomic_writer::{
    canonical_dedup_key, meta_is_symlink_or_reparse, FileEncodingMetadata,
};
use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::edit::{apply_edits_in_memory, generate_unified_diff, FreshParsedFile, FreshSymbolSpan, TextEdit};
use crate::quality_gate::{evaluate_quality_delta, QualityGateReport, StagedFileChange};
use crate::session::{validate_writable_workspace_path, WorkspaceSession};
use anyhow::{bail, Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// Fully validated, in-memory staged state for one canonical file target.
#[derive(Debug, Clone)]
pub struct StagedPlanFile {
    pub abs_path: PathBuf,
    pub file_rel: String,
    pub is_create: bool,
    pub is_supported_source: bool,
    pub original_raw_bytes: Option<Vec<u8>>,
    pub pre_tx_raw_xxh64: Option<u64>,
    pub unix_mode: Option<u32>,
    pub encoding: FileEncodingMetadata,
    pub after_source_no_bom: String,
    pub encoded_bytes: Vec<u8>,
    pub new_file_hash: String,
    pub unified_diff: String,
    pub ops_count: usize,
}

/// Complete Phase 0/1 staging outcome prior to Phase 2 disk/graph/SQLite commit.
#[derive(Debug, Clone)]
pub struct StagedPlanResult {
    pub files: Vec<StagedPlanFile>,
    pub unified_diffs: Vec<FileDiffSummary>,
    pub hash_mismatches: Vec<HashMismatchEntry>,
    pub rejection_reasons: Vec<String>,
    pub quality_report: QualityGateReport,
    pub total_ops: usize,
}

struct FileOpEntry<'a> {
    op_index: usize,
    op: &'a PatchOperation,
}

struct FileGroup<'a> {
    abs_path: PathBuf,
    file_rel: String,
    entries: Vec<FileOpEntry<'a>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SymbolSpanKey {
    start_byte: usize,
    end_byte: usize,
}

/// Run Phase 0 + Phase 1 without writing to disk or mutating `session.graph` / `session.store`.
pub fn stage_patch_plan(
    session: &WorkspaceSession,
    req: &PatchPlanRequest,
) -> Result<StagedPlanResult> {
    if !req.dry_run {
        session.ensure_writable()?;
    }

    let mut rejection_reasons: Vec<String> = Vec::new();
    let mut hash_mismatches: Vec<HashMismatchEntry> = Vec::new();
    let empty_report = QualityGateReport::new(req.quality_gate);

    if req.operations.is_empty() {
        rejection_reasons.push("Patch plan must contain at least 1 operation.".to_string());
        return Ok(StagedPlanResult {
            files: Vec::new(),
            unified_diffs: Vec::new(),
            hash_mismatches,
            rejection_reasons,
            quality_report: empty_report,
            total_ops: 0,
        });
    }

    if req.operations.len() > MAX_PLAN_OPS {
        rejection_reasons.push(format!(
            "Patch plan has {} operations, exceeding MAX_PLAN_OPS ({MAX_PLAN_OPS}).",
            req.operations.len()
        ));
    }

    let mut total_bytes = 0usize;
    let mut group_order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, FileGroup<'_>> = HashMap::new();

    for (op_index, op) in req.operations.iter().enumerate() {
        if let Some(ref code) = op.new_code {
            let len = code.len();
            if len > MAX_OP_BYTES {
                rejection_reasons.push(format!(
                    "Operation #{op_index} new_code length ({len} bytes) exceeds MAX_OP_BYTES ({MAX_OP_BYTES})."
                ));
            }
            total_bytes = total_bytes.saturating_add(len);
        }

        validate_op_shape(op_index, op, &mut rejection_reasons);

        let abs_path = match validate_writable_workspace_path(&session.workspace_root, &op.file) {
            Ok(p) => p,
            Err(e) => {
                rejection_reasons.push(format!("Operation #{op_index} invalid path: {e}"));
                continue;
            }
        };
        let dedup_key = canonical_dedup_key(&abs_path);
        let file_rel = session.graph.normalize_file_path(&abs_path);

        groups
            .entry(dedup_key.clone())
            .or_insert_with(|| {
                group_order.push(dedup_key);
                FileGroup {
                    abs_path,
                    file_rel,
                    entries: Vec::new(),
                }
            })
            .entries
            .push(FileOpEntry { op_index, op });
    }

    if total_bytes > MAX_TOTAL_BYTES {
        rejection_reasons.push(format!(
            "Patch plan aggregate new_code size ({total_bytes} bytes) exceeds MAX_TOTAL_BYTES ({MAX_TOTAL_BYTES})."
        ));
    }

    if groups.len() > MAX_PLAN_FILES {
        rejection_reasons.push(format!(
            "Patch plan touches {} distinct files, exceeding MAX_PLAN_FILES ({MAX_PLAN_FILES}).",
            groups.len()
        ));
    }

    let mut staged_files: Vec<StagedPlanFile> = Vec::with_capacity(group_order.len());
    let mut gate_changes: Vec<StagedFileChange> = Vec::with_capacity(group_order.len());
    let mut unified_diffs: Vec<FileDiffSummary> = Vec::with_capacity(group_order.len());

    for key in group_order {
        let Some(group) = groups.remove(&key) else {
            continue;
        };
        let has_create = group
            .entries
            .iter()
            .any(|e| e.op.operation == PlanOperationKind::CreateFile);
        if has_create {
            if let Some((file, change)) = stage_create_file_group(
                &group,
                &mut rejection_reasons,
            ) {
                unified_diffs.push(FileDiffSummary {
                    file: file.file_rel.clone(),
                    created: true,
                    unified_diff: file.unified_diff.clone(),
                    new_file_hash: file.new_file_hash.clone(),
                });
                staged_files.push(file);
                if let Some(ch) = change {
                    gate_changes.push(ch);
                }
            }
            continue;
        }

        if let Some((file, change)) = stage_modified_file_group(
            &group,
            &mut hash_mismatches,
            &mut rejection_reasons,
        ) {
            unified_diffs.push(FileDiffSummary {
                file: file.file_rel.clone(),
                created: false,
                unified_diff: file.unified_diff.clone(),
                new_file_hash: file.new_file_hash.clone(),
            });
            staged_files.push(file);
            gate_changes.push(change);
        }
    }

    if !hash_mismatches.is_empty() || !rejection_reasons.is_empty() {
        return Ok(StagedPlanResult {
            files: Vec::new(),
            unified_diffs,
            hash_mismatches,
            rejection_reasons,
            quality_report: empty_report,
            total_ops: 0,
        });
    }

    let quality_report = evaluate_quality_delta(&session.graph, &gate_changes, req.quality_gate);
    let total_ops = staged_files.iter().map(|f| f.ops_count).sum();

    Ok(StagedPlanResult {
        files: staged_files,
        unified_diffs,
        hash_mismatches,
        rejection_reasons,
        quality_report,
        total_ops,
    })
}

fn validate_op_shape(op_index: usize, op: &PatchOperation, reasons: &mut Vec<String>) {
    let has_sym = op.symbol.as_deref().is_some_and(|s| !s.trim().is_empty());
    let has_code = op.new_code.as_deref().is_some_and(|c| !c.trim().is_empty());
    match op.operation {
        PlanOperationKind::CreateFile => {
            if has_sym {
                reasons.push(format!("Operation #{op_index} (create_file) must not specify a symbol."));
            }
            if op.verify_hash.is_some() {
                reasons.push(format!("Operation #{op_index} (create_file) must not specify verify_hash."));
            }
        }
        PlanOperationKind::DeleteSymbol => {
            if !has_sym {
                reasons.push(format!("Operation #{op_index} (delete_symbol) requires a non-empty symbol."));
            }
            if op.new_code.as_deref().is_some_and(|c| !c.is_empty()) {
                reasons.push(format!("Operation #{op_index} (delete_symbol) must not include non-empty new_code."));
            }
        }
        PlanOperationKind::ReplaceBody | PlanOperationKind::InsertBefore | PlanOperationKind::InsertAfter => {
            if !has_sym {
                reasons.push(format!("Operation #{op_index} ({}) requires a non-empty symbol.", op.operation.as_str()));
            }
            if !has_code {
                reasons.push(format!("Operation #{op_index} ({}) requires non-empty new_code.", op.operation.as_str()));
            }
        }
    }
}

fn stage_create_file_group(
    group: &FileGroup<'_>,
    reasons: &mut Vec<String>,
) -> Option<(StagedPlanFile, Option<StagedFileChange>)> {
    if group.entries.len() > 1 {
        reasons.push(format!(
            "Cannot combine create_file with other operations on '{}'.",
            group.file_rel
        ));
        return None;
    }
    let entry = &group.entries[0];
    if std::fs::symlink_metadata(&group.abs_path).is_ok() {
        reasons.push(format!(
            "Operation #{} (create_file) rejected: target '{}' already exists on disk (including dangling symlinks).",
            entry.op_index, group.file_rel
        ));
        return None;
    }

    let after_source_no_bom = normalize_lf_no_bom(entry.op.new_code.as_deref().unwrap_or(""));
    let encoding = FileEncodingMetadata::default();
    let encoded_bytes = encoding.encode_content(&after_source_no_bom);
    let new_file_hash = compute_canonical_file_hash(&after_source_no_bom);
    let unified_diff = generate_unified_diff(&group.file_rel, "", &after_source_no_bom);
    let is_supported_source = LanguageDispatcher::is_supported(&group.abs_path);

    let gate_change = is_supported_source.then(|| StagedFileChange {
        file_path: group.abs_path.clone(),
        file_rel: group.file_rel.clone(),
        kind: crate::quality_gate::ChangeKind::CreateFile,
        before_source: None,
        after_source: after_source_no_bom.clone(),
        edits: Vec::new(),
    });

    Some((
        StagedPlanFile {
            abs_path: group.abs_path.clone(),
            file_rel: group.file_rel.clone(),
            is_create: true,
            is_supported_source,
            original_raw_bytes: None,
            pre_tx_raw_xxh64: None,
            unix_mode: None,
            encoding,
            after_source_no_bom,
            encoded_bytes,
            new_file_hash,
            unified_diff,
            ops_count: 1,
        },
        gate_change,
    ))
}

fn stage_modified_file_group(
    group: &FileGroup<'_>,
    hash_mismatches: &mut Vec<HashMismatchEntry>,
    reasons: &mut Vec<String>,
) -> Option<(StagedPlanFile, StagedFileChange)> {
    let meta = match std::fs::symlink_metadata(&group.abs_path) {
        Ok(m) => m,
        Err(e) => {
            reasons.push(format!("Cannot inspect target '{}': {e}", group.file_rel));
            return None;
        }
    };
    if meta_is_symlink_or_reparse(&meta) {
        reasons.push(format!(
            "Security: refusing to modify symlink or NTFS reparse point '{}'.",
            group.file_rel
        ));
        return None;
    }
    if !meta.is_file() {
        reasons.push(format!("Target '{}' is not a regular file.", group.file_rel));
        return None;
    }
    if !LanguageDispatcher::is_supported(&group.abs_path) {
        reasons.push(format!(
            "Unsupported source file extension for symbol edits: '{}'.",
            group.file_rel
        ));
        return None;
    }

    let raw_bytes = match std::fs::read(&group.abs_path) {
        Ok(b) => b,
        Err(e) => {
            reasons.push(format!("Failed to read '{}': {e}", group.file_rel));
            return None;
        }
    };
    let pre_tx_raw_xxh64 = compute_raw_disk_xxh64(&raw_bytes);
    let unix_mode = capture_unix_mode(&meta);
    let encoding = FileEncodingMetadata::detect(&raw_bytes);
    let body_bytes = if encoding.has_utf8_bom {
        &raw_bytes[UTF8_BOM.len()..]
    } else {
        &raw_bytes[..]
    };
    let source_no_bom = match String::from_utf8(body_bytes.to_vec()) {
        Ok(s) => s,
        Err(e) => {
            reasons.push(format!("File '{}' is not valid UTF-8: {e}", group.file_rel));
            return None;
        }
    };
    let fresh = match FreshParsedFile::from_source_with_encoding(
        &group.abs_path,
        source_no_bom,
        encoding,
    ) {
        Ok(f) => f,
        Err(e) => {
            reasons.push(format!("Failed to parse '{}': {e}", group.file_rel));
            return None;
        }
    };

    let file_hash = compute_canonical_file_hash(&fresh.source);
    let mut ops_by_symbol: HashMap<SymbolSpanKey, Vec<(usize, PlanOperationKind)>> = HashMap::new();
    let mut resolved_targets: Vec<(&FileOpEntry<'_>, FreshSymbolSpan)> = Vec::new();
    let file_mismatch_start = hash_mismatches.len();

    for entry in &group.entries {
        let Some(sym_query) = entry.op.symbol.as_deref() else {
            continue;
        };
        let Some(target) = fresh.resolve_symbol(sym_query).cloned() else {
            if let Some(expected) = entry.op.verify_hash.as_deref() {
                if let Err(m) = verify_optimistic_hash(expected, None, &file_hash) {
                    hash_mismatches.push(HashMismatchEntry {
                        op_index: entry.op_index,
                        file: group.file_rel.clone(),
                        symbol: Some(sym_query.to_string()),
                        expected: m.expected,
                        actual: m.actual,
                        reason: m.reason,
                    });
                }
            }
            reasons.push(format!(
                "Operation #{}: symbol '{}' not found in '{}'.",
                entry.op_index, sym_query, group.file_rel
            ));
            continue;
        };

        let sym_hash = compute_symbol_hash_for_fresh(&fresh, &target);
        if let Some(expected) = entry.op.verify_hash.as_deref() {
            if let Err(m) = verify_optimistic_hash(expected, Some(&sym_hash), &file_hash) {
                hash_mismatches.push(HashMismatchEntry {
                    op_index: entry.op_index,
                    file: group.file_rel.clone(),
                    symbol: Some(target.name.clone()),
                    expected: m.expected,
                    actual: m.actual,
                    reason: m.reason,
                });
            }
        }

        let key = SymbolSpanKey {
            start_byte: target.full_symbol_span.start_byte,
            end_byte: target.full_symbol_span.end_byte,
        };
        ops_by_symbol
            .entry(key)
            .or_default()
            .push((entry.op_index, entry.op.operation));
        resolved_targets.push((entry, target));
    }

    for sym_ops in ops_by_symbol.values() {
        let has_delete = sym_ops
            .iter()
            .any(|(_, k)| *k == PlanOperationKind::DeleteSymbol);
        if has_delete && sym_ops.len() > 1 {
            reasons.push(format!(
                "Conflicting operations on same symbol in '{}': delete_symbol cannot be combined with any other operation.",
                group.file_rel
            ));
        }
        let replace_count = sym_ops
            .iter()
            .filter(|(_, k)| *k == PlanOperationKind::ReplaceBody)
            .count();
        if replace_count > 1 {
            reasons.push(format!(
                "Conflicting operations on same symbol in '{}': multiple replace_body operations target the same symbol.",
                group.file_rel
            ));
        }
    }

    if hash_mismatches.len() > file_mismatch_start || resolved_targets.len() != group.entries.len() {
        return None;
    }

    let mut edits: Vec<TextEdit> = Vec::with_capacity(resolved_targets.len());
    for (entry, target) in &resolved_targets {
        match build_plan_text_edit(&fresh, target, entry.op) {
            Ok(edit) => edits.push(edit),
            Err(e) => {
                reasons.push(format!("Operation #{} failed building edit in '{}': {e}", entry.op_index, group.file_rel));
                return None;
            }
        }
    }
    clamp_adjacent_delete_edits(&mut edits);

    let candidate_source = match apply_edits_in_memory(&fresh.source, &edits) {
        Ok(s) => s,
        Err(e) => {
            reasons.push(format!("Failed composing edits in '{}': {e}", group.file_rel));
            return None;
        }
    };

    let before_source_lf = normalize_lf_no_bom(&fresh.source);
    let after_source_no_bom = normalize_lf_no_bom(&candidate_source);
    let encoded_bytes = encoding.encode_content(&after_source_no_bom);
    let new_file_hash = compute_canonical_file_hash(&after_source_no_bom);
    let unified_diff = generate_unified_diff(&group.file_rel, &before_source_lf, &after_source_no_bom);

    let gate_change = StagedFileChange {
        file_path: group.abs_path.clone(),
        file_rel: group.file_rel.clone(),
        kind: crate::quality_gate::ChangeKind::Edit,
        before_source: Some(before_source_lf),
        after_source: after_source_no_bom.clone(),
        edits,
    };

    Some((
        StagedPlanFile {
            abs_path: group.abs_path.clone(),
            file_rel: group.file_rel.clone(),
            is_create: false,
            is_supported_source: true,
            original_raw_bytes: Some(raw_bytes),
            pre_tx_raw_xxh64: Some(pre_tx_raw_xxh64),
            unix_mode,
            encoding,
            after_source_no_bom,
            encoded_bytes,
            new_file_hash,
            unified_diff,
            ops_count: group.entries.len(),
        },
        gate_change,
    ))
}

fn build_plan_text_edit(
    fresh: &FreshParsedFile,
    target: &FreshSymbolSpan,
    op: &PatchOperation,
) -> Result<TextEdit> {
    let source = &fresh.source;
    let file = &fresh.abs_path;
    match op.operation {
        PlanOperationKind::ReplaceBody => {
            let new_code = op.new_code.as_deref().context("replace_body missing new_code")?;
            let new_has_trivia = code_starts_with_trivia(new_code);
            let new_has_export = new_code.trim_start().starts_with("export ");
            let replace_start = if new_has_trivia {
                target.full_symbol_span.start_byte
            } else if new_has_export {
                target
                    .export_prefix_span
                    .map(|s| s.start_byte)
                    .unwrap_or(target.declaration_span.start_byte)
            } else {
                target.declaration_span.start_byte
            };
            let replace_end = if new_has_trivia || new_has_export {
                target.full_symbol_span.end_byte
            } else {
                target.declaration_span.end_byte
            };
            let prefix_ws = line_prefix_is_whitespace_only(source, replace_start);
            let mut replacement =
                normalize_block_for_inline_start(new_code, &target.base_indent, !prefix_ws);
            if new_has_trivia && target.export_prefix_span.is_some() && !new_has_export {
                replacement = preserve_ts_export_keyword_if_split(&replacement);
            }
            Ok(TextEdit::new(
                file,
                replace_start,
                replace_end,
                target.full_symbol_span.start_line,
                target.full_symbol_span.end_line,
                replacement,
            ))
        }
        PlanOperationKind::InsertBefore => {
            let new_code = op.new_code.as_deref().context("insert_before missing new_code")?;
            let line_start = source[..target.full_symbol_span.start_byte].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let insertion = format!("{}\n", indent_full_block(new_code, &target.base_indent));
            Ok(TextEdit::new(file, line_start, line_start, target.full_symbol_span.start_line, target.full_symbol_span.start_line, insertion))
        }
        PlanOperationKind::InsertAfter => {
            let new_code = op.new_code.as_deref().context("insert_after missing new_code")?;
            let anchor = target.full_symbol_span.end_byte;
            let insertion = format!("\n\n{}", indent_full_block(new_code, &target.base_indent));
            Ok(TextEdit::new(file, anchor, anchor, target.full_symbol_span.end_line, target.full_symbol_span.end_line, insertion))
        }
        PlanOperationKind::DeleteSymbol => Ok(build_delete_symbol_edit(file, source, target)),
        PlanOperationKind::CreateFile => bail!("create_file does not produce a TextEdit"),
    }
}

/// Build a `DeleteSymbol` edit removing `full_symbol_span` plus its line ending and applying
/// a strictly local 1-blank-line trim at the deletion seam (never touching other sections).
fn build_delete_symbol_edit(file: &Path, source: &str, target: &FreshSymbolSpan) -> TextEdit {
    let mut del_start = target.full_symbol_span.start_byte.min(source.len());
    let line_start = source[..del_start].rfind('\n').map(|i| i + 1).unwrap_or(0);
    if source[line_start..del_start].bytes().all(|b| b == b' ' || b == b'\t') {
        del_start = line_start;
    }

    let mut del_end = target.full_symbol_span.end_byte.min(source.len());
    let bytes = source.as_bytes();
    while del_end < bytes.len() && (bytes[del_end] == b' ' || bytes[del_end] == b'\t') {
        del_end += 1;
    }
    if del_end + 1 < bytes.len() && bytes[del_end] == b'\r' && bytes[del_end + 1] == b'\n' {
        del_end += 2;
    } else if del_end < bytes.len() && bytes[del_end] == b'\n' {
        del_end += 1;
    }

    let (before_blank, _) = count_blank_lines_before(source, del_start);
    let (after_blank, after_blank_ends) = count_blank_lines_after(source, del_end);
    let keep_blank = usize::from(!source[..del_start].trim().is_empty() && !source[del_end..].trim().is_empty());
    let mut total_blank = before_blank + after_blank;
    let mut trim_after_idx = 0usize;
    while total_blank > keep_blank && trim_after_idx < after_blank_ends.len() {
        del_end = after_blank_ends[trim_after_idx];
        trim_after_idx += 1;
        total_blank -= 1;
    }
    while total_blank > keep_blank && del_start > 0 {
        let prev_line_start = source[..del_start]
            .strip_suffix('\n')
            .map(|s| s.rfind('\n').map(|i| i + 1).unwrap_or(0))
            .unwrap_or(0);
        if source[prev_line_start..del_start].trim().is_empty() {
            del_start = prev_line_start;
            total_blank -= 1;
        } else {
            break;
        }
    }

    TextEdit::new(file, del_start, del_end, target.full_symbol_span.start_line, target.full_symbol_span.end_line, "")
}

fn count_blank_lines_before(source: &str, pos: usize) -> (usize, usize) {
    let mut count = 0usize;
    let mut cursor = pos;
    while cursor > 0 {
        let Some(without_nl) = source[..cursor].strip_suffix('\n') else {
            break;
        };
        let line_start = without_nl.rfind('\n').map(|i| i + 1).unwrap_or(0);
        if source[line_start..cursor].trim().is_empty() {
            count += 1;
            cursor = line_start;
        } else {
            break;
        }
    }
    (count, cursor)
}

fn count_blank_lines_after(source: &str, pos: usize) -> (usize, Vec<usize>) {
    let mut ends = Vec::new();
    let mut cursor = pos;
    let bytes = source.as_bytes();
    while cursor < bytes.len() {
        let next_nl = source[cursor..].find('\n').map(|off| cursor + off + 1);
        let line_end = next_nl.unwrap_or(bytes.len());
        if source[cursor..line_end].trim().is_empty() && line_end > cursor {
            ends.push(line_end);
            cursor = line_end;
            if next_nl.is_none() {
                break;
            }
        } else {
            break;
        }
    }
    (ends.len(), ends)
}

fn clamp_adjacent_delete_edits(edits: &mut [TextEdit]) {
    let mut order: Vec<usize> = (0..edits.len())
        .filter(|&i| edits[i].start_byte < edits[i].end_byte && edits[i].replacement.is_empty())
        .collect();
    order.sort_by_key(|&i| (edits[i].start_byte, edits[i].end_byte));
    for pair in order.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if edits[a].end_byte > edits[b].start_byte {
            edits[a].end_byte = edits[b].start_byte;
        }
    }
}

fn code_starts_with_trivia(code: &str) -> bool {
    let t = code.trim_start();
    ["#[", "@", "///", "//!", "/**", "/*", "//", "# "].iter().any(|p| t.starts_with(p))
}

fn preserve_ts_export_keyword_if_split(block: &str) -> String {
    let mut lines: Vec<String> = block.lines().map(ToString::to_string).collect();
    for line in &mut lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with("function ") || trimmed.starts_with("async function ") || trimmed.starts_with("class ") {
            let indent = &line[..line.len() - trimmed.len()];
            *line = format!("{indent}export {trimmed}");
            break;
        }
    }
    lines.join("\n")
}

fn line_prefix_is_whitespace_only(source: &str, byte_pos: usize) -> bool {
    let pos = byte_pos.min(source.len());
    let line_start = source[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    source[line_start..pos].chars().all(|c| c == ' ' || c == '\t')
}

fn dedent_trimmed_lines(raw_code: &str) -> Vec<String> {
    let normalized = normalize_lf_no_bom(raw_code);
    let lines: Vec<&str> = normalized.trim_matches('\n').lines().collect();
    let min_indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.bytes().take_while(|&b| b == b' ' || b == b'\t').count())
        .min()
        .unwrap_or(0);
    lines
        .into_iter()
        .map(|l| {
            if l.trim().is_empty() {
                String::new()
            } else {
                let cut = l.char_indices().take(min_indent).last().map(|(i, c)| i + c.len_utf8()).unwrap_or(0);
                l[cut.min(l.len())..].to_string()
            }
        })
        .collect()
}

fn indent_full_block(raw_code: &str, base_indent: &str) -> String {
    dedent_trimmed_lines(raw_code)
        .into_iter()
        .map(|l| if l.is_empty() { l } else { format!("{base_indent}{l}") })
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_block_for_inline_start(raw_code: &str, base_indent: &str, indent_first_line: bool) -> String {
    dedent_trimmed_lines(raw_code)
        .into_iter()
        .enumerate()
        .map(|(idx, l)| if l.is_empty() || (idx == 0 && !indent_first_line) { l } else { format!("{base_indent}{l}") })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(unix)]
fn capture_unix_mode(meta: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(meta.permissions().mode())
}

#[cfg(not(unix))]
fn capture_unix_mode(_meta: &std::fs::Metadata) -> Option<u32> {
    None
}

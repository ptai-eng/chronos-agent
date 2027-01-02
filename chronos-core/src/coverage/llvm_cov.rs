//! LLVM coverage JSON export parser (`llvm-cov export --format=text`).
//!
//! Walks sorted `segments` `[line, col, count, has_count, is_region_entry, is_gap_region?]`,
//! tracking the active `(count, has_count, is_gap)` region, recording `max(count)` across
//! executable (`has_count == true`) regions per line, and ignoring gap regions (`true`).

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;

use super::{CoverageFormat, ParsedCoverageFile, MAX_SPAN_LINES};

#[derive(Clone, Copy)]
struct Segment {
    line: usize,
    col: usize,
    count: u64,
    has_count: bool,
    is_gap: bool,
}

#[derive(Default)]
struct LlvmFileAcc {
    raw_path: String,
    line_hits: BTreeMap<usize, u64>,
    branches_found: u32,
    branches_hit: u32,
}

/// Return `true` when `val` matches the `llvm-cov` JSON export shape.
pub(crate) fn is_llvm_cov_json(val: &Value) -> bool {
    if val.get("type").and_then(Value::as_str) == Some("llvm.coverage.json.export") {
        return true;
    }
    val.get("data")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|entry| entry.get("files"))
        .and_then(Value::as_array)
        .is_some_and(|files| files.iter().any(|f| f.get("segments").is_some_and(Value::is_array)))
}

/// Parse an `llvm-cov` JSON export into normalized per-file coverage records.
pub fn parse_llvm_cov(content: &str) -> Result<Vec<ParsedCoverageFile>> {
    let root: Value =
        serde_json::from_str(content).context("Failed to parse llvm-cov JSON payload")?;
    if !is_llvm_cov_json(&root) {
        bail!(
            "JSON payload is not a valid llvm-cov export (expected type='llvm.coverage.json.export' or data[0].files[].segments)"
        );
    }

    let data = root
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("llvm-cov JSON missing 'data' array"))?;

    let mut files_acc: BTreeMap<String, LlvmFileAcc> = BTreeMap::new();

    for entry in data {
        let Some(files) = entry.get("files").and_then(Value::as_array) else {
            continue;
        };
        for file_obj in files {
            let Some(filename) = file_obj.get("filename").and_then(Value::as_str) else {
                continue;
            };
            let trimmed = filename.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.replace('\\', "/");
            let acc = files_acc.entry(key).or_insert_with(|| LlvmFileAcc {
                raw_path: trimmed.to_string(),
                ..Default::default()
            });

            if let Some(segs_val) = file_obj.get("segments").and_then(Value::as_array) {
                let mut segments = Vec::with_capacity(segs_val.len());
                for seg_val in segs_val {
                    if let Some(seg) = parse_segment(seg_val) {
                        segments.push(seg);
                    }
                }
                segments.sort_by_key(|s| (s.line, s.col));
                apply_segments(&segments, &mut acc.line_hits)?;
            }

            let (bf, bh) = extract_branch_counts(file_obj);
            acc.branches_found = acc.branches_found.max(bf);
            acc.branches_hit = acc.branches_hit.max(bh).min(acc.branches_found);
        }
    }

    if files_acc.is_empty() {
        bail!("llvm-cov JSON report contains no file coverage entries");
    }

    Ok(files_acc
        .into_values()
        .map(|acc| ParsedCoverageFile {
            raw_path: acc.raw_path,
            format: CoverageFormat::LlvmCov,
            line_hits: acc.line_hits,
            branches_found: acc.branches_found,
            branches_hit: acc.branches_hit,
            source_hints: Vec::new(),
        })
        .collect())
}

fn parse_segment(val: &Value) -> Option<Segment> {
    let arr = val.as_array()?;
    if arr.len() < 5 {
        return None;
    }
    let line = arr[0].as_u64()? as usize;
    let col = arr[1].as_u64()? as usize;
    let count = arr[2].as_u64()?;
    let has_count = arr[3].as_bool()?;
    let _is_region_entry = arr[4].as_bool()?;
    let is_gap = arr.get(5).and_then(Value::as_bool).unwrap_or(false);
    if line == 0 || line > 10_000_000 {
        return None;
    }
    Some(Segment {
        line,
        col,
        count,
        has_count,
        is_gap,
    })
}

fn apply_segments(segments: &[Segment], line_hits: &mut BTreeMap<usize, u64>) -> Result<()> {
    let mut active: Option<(u64, bool, bool)> = None; // (count, has_count, is_gap)
    let mut prev_line = 0usize;

    for seg in segments {
        if let Some((active_count, active_has_count, active_is_gap)) = active {
            if active_has_count && !active_is_gap && seg.line > prev_line {
                let span = seg.line.saturating_sub(prev_line);
                if span > MAX_SPAN_LINES {
                    bail!(
                        "llvm-cov segment span ({span} lines from L{prev_line} to L{}) exceeds safety cap {MAX_SPAN_LINES}",
                        seg.line
                    );
                }
                for line in (prev_line + 1)..seg.line {
                    record_max(line_hits, line, active_count);
                }
                if seg.col > 1 {
                    record_max(line_hits, seg.line, active_count);
                }
            }
        }

        if seg.has_count && !seg.is_gap {
            record_max(line_hits, seg.line, seg.count);
        }

        active = Some((seg.count, seg.has_count, seg.is_gap));
        prev_line = seg.line;
    }

    Ok(())
}

fn extract_branch_counts(file_obj: &Value) -> (u32, u32) {
    if let Some(branches_summary) = file_obj.get("summary").and_then(|s| s.get("branches")) {
        let found = branches_summary
            .get("count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let hit = branches_summary
            .get("covered")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(found);
        if found > 0 {
            return (
                found.min(u32::MAX as u64) as u32,
                hit.min(u32::MAX as u64) as u32,
            );
        }
    }

    if let Some(branches) = file_obj.get("branches").and_then(Value::as_array) {
        let mut found = 0u64;
        let mut hit = 0u64;
        for br in branches {
            let Some(arr) = br.as_array() else {
                continue;
            };
            if arr.len() >= 6 {
                let true_count = arr[4].as_u64().unwrap_or(0);
                let false_count = arr[5].as_u64().unwrap_or(0);
                found = found.saturating_add(2);
                if true_count > 0 {
                    hit = hit.saturating_add(1);
                }
                if false_count > 0 {
                    hit = hit.saturating_add(1);
                }
            }
        }
        return (
            found.min(u32::MAX as u64) as u32,
            hit.min(found).min(u32::MAX as u64) as u32,
        );
    }

    (0, 0)
}

#[inline]
fn record_max(line_hits: &mut BTreeMap<usize, u64>, line: usize, count: u64) {
    let entry = line_hits.entry(line).or_insert(0);
    if count > *entry {
        *entry = count;
    }
}

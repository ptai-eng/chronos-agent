//! Istanbul JSON coverage parser (`coverage-final.json`).
//!
//! Maps `s[id]` hit counts onto `statementMap[id].start.line..=end.line` (`max` per line)
//! and aggregates `branchMap`/`b` arm hit counts. Explicitly rejects `coverage-summary.json`
//! with an actionable error message pointing users to per-line JSON or LCOV output.

use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;

use super::{CoverageFormat, ParsedCoverageFile, MAX_SPAN_LINES};

#[derive(Default)]
struct IstanbulFileAcc {
    raw_path: String,
    line_hits: BTreeMap<usize, u64>,
    branches_found: u32,
    branches_hit: u32,
}

/// Return `true` when `val` is a JSON object whose entries carry `"path"`, `"statementMap"`, and `"s"`.
pub(crate) fn is_istanbul_json(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    !obj.is_empty() && obj.values().any(is_istanbul_file_entry)
}

fn is_istanbul_file_entry(entry: &Value) -> bool {
    let Some(map) = entry.as_object() else {
        return false;
    };
    map.get("path").is_some_and(Value::is_string)
        && map.get("statementMap").is_some_and(Value::is_object)
        && map.get("s").is_some_and(Value::is_object)
}

fn is_istanbul_summary_json(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj.is_empty() {
        return false;
    }
    obj.values().any(|entry| {
        entry.get("lines").is_some_and(|l| {
            l.get("total").is_some_and(Value::is_number)
                && l.get("covered").is_some_and(Value::is_number)
        }) && entry.get("statementMap").is_none()
            && entry.get("s").is_none()
    })
}

/// Parse an Istanbul `coverage-final.json` report into normalized per-file records.
pub fn parse_istanbul(content: &str) -> Result<Vec<ParsedCoverageFile>> {
    let root: Value =
        serde_json::from_str(content).context("Failed to parse Istanbul JSON payload")?;
    let Some(obj) = root.as_object() else {
        bail!("Istanbul coverage JSON must be a top-level object keyed by file path");
    };

    if is_istanbul_summary_json(&root) {
        bail!(
            "Detected Istanbul 'coverage-summary.json' (aggregate totals only, missing per-line 'statementMap' and 's'). \
             Re-run your test suite with per-line JSON output ('coverage-final.json', e.g. Jest/Vitest --coverageReporters=json or nyc --reporter=json) or LCOV (--coverageReporters=lcov)."
        );
    }

    let mut files: BTreeMap<String, IstanbulFileAcc> = BTreeMap::new();

    for entry in obj.values() {
        if !is_istanbul_file_entry(entry) {
            continue;
        }
        let raw_path = entry["path"].as_str().unwrap_or_default().trim();
        if raw_path.is_empty() {
            continue;
        }
        let key = raw_path.replace('\\', "/");
        let acc = files.entry(key).or_insert_with(|| IstanbulFileAcc {
            raw_path: raw_path.to_string(),
            ..Default::default()
        });

        let stmt_map = entry["statementMap"].as_object().expect("checked");
        let s_hits = entry["s"].as_object().expect("checked");
        for (stmt_id, hit_val) in s_hits {
            let Some(hits) = hit_val.as_u64() else {
                continue;
            };
            let Some(loc) = stmt_map.get(stmt_id) else {
                continue;
            };
            let Some(start_line) = loc
                .get("start")
                .and_then(|st| st.get("line"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .filter(|&n| n > 0)
            else {
                continue;
            };
            let end_line = loc
                .get("end")
                .and_then(|en| en.get("line"))
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .filter(|&n| n >= start_line)
                .unwrap_or(start_line);
            let span = end_line.saturating_sub(start_line);
            if span > MAX_SPAN_LINES {
                bail!(
                    "Istanbul statement span ({span} lines in '{raw_path}') exceeds safety cap {MAX_SPAN_LINES}"
                );
            }
            for line in start_line..=end_line {
                let slot = acc.line_hits.entry(line).or_insert(0);
                if hits > *slot {
                    *slot = hits;
                }
            }
        }

        let (bf, bh) = extract_istanbul_branches(entry);
        acc.branches_found = acc.branches_found.max(bf);
        acc.branches_hit = acc.branches_hit.max(bh).min(acc.branches_found);
    }

    if files.is_empty() {
        bail!(
            "Istanbul JSON contains no valid entries with 'path', 'statementMap', and 's' (use coverage-final.json, not coverage-summary.json)"
        );
    }

    Ok(files
        .into_values()
        .map(|acc| ParsedCoverageFile {
            raw_path: acc.raw_path,
            format: CoverageFormat::Istanbul,
            line_hits: acc.line_hits,
            branches_found: acc.branches_found,
            branches_hit: acc.branches_hit,
            source_hints: Vec::new(),
        })
        .collect())
}

fn extract_istanbul_branches(entry: &Value) -> (u32, u32) {
    let Some(b_obj) = entry.get("b").and_then(Value::as_object) else {
        return (0, 0);
    };
    let mut found = 0u64;
    let mut hit = 0u64;
    for counts_val in b_obj.values() {
        let Some(counts) = counts_val.as_array() else {
            continue;
        };
        for arm in counts {
            if let Some(c) = arm.as_u64() {
                found = found.saturating_add(1);
                if c > 0 {
                    hit = hit.saturating_add(1);
                }
            }
        }
    }
    (
        found.min(u32::MAX as u64) as u32,
        hit.min(found).min(u32::MAX as u64) as u32,
    )
}

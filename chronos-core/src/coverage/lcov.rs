//! LCOV coverage report parser (`lcov.info`).
//!
//! Handles Windows CRLF line endings, drive-letter paths (`SF:C:\...`), `BRDA:` `"-"`
//! taken markers (treated as `0`), `LF:`/`LH:` & `BRF:`/`BRH:` directives, and merges
//! multiple `TN:` sections referencing the same `SF:` using `saturating_add`.

use anyhow::{bail, Result};
use std::collections::BTreeMap;

use super::{CoverageFormat, ParsedCoverageFile};

#[derive(Default)]
struct LcovFileAcc {
    raw_path: String,
    line_hits: BTreeMap<usize, u64>,
    branch_hits: BTreeMap<(usize, String, String), u64>,
    brf_fallback: u64,
    brh_fallback: u64,
    lf_seen: u64,
    lh_seen: u64,
}

/// Parse an LCOV report into normalized per-file coverage records.
pub fn parse_lcov(content: &str) -> Result<Vec<ParsedCoverageFile>> {
    let mut files: BTreeMap<String, LcovFileAcc> = BTreeMap::new();
    let mut active_key: Option<String> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() || line.starts_with("TN:") {
            continue;
        }
        if line == "end_of_record" {
            active_key = None;
            continue;
        }

        if let Some(sf_raw) = line.strip_prefix("SF:") {
            let sf = sf_raw.trim();
            if sf.is_empty() {
                active_key = None;
                continue;
            }
            let key = sf.replace('\\', "/");
            files.entry(key.clone()).or_insert_with(|| LcovFileAcc {
                raw_path: sf.to_string(),
                ..Default::default()
            });
            active_key = Some(key);
            continue;
        }

        let Some(ref key) = active_key else {
            continue;
        };
        let Some(acc) = files.get_mut(key) else {
            continue;
        };

        if let Some(rest) = line.strip_prefix("DA:") {
            let mut parts = rest.split(',');
            if let (Some(line_s), Some(hits_s)) = (parts.next(), parts.next()) {
                if let (Ok(line_no), Ok(hits)) =
                    (line_s.trim().parse::<usize>(), hits_s.trim().parse::<u64>())
                {
                    if line_no > 0 {
                        let entry = acc.line_hits.entry(line_no).or_insert(0);
                        *entry = entry.saturating_add(hits);
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("BRDA:") {
            let mut parts = rest.split(',');
            if let (Some(line_s), Some(block_s), Some(branch_s), Some(taken_s)) =
                (parts.next(), parts.next(), parts.next(), parts.next())
            {
                if let Ok(line_no) = line_s.trim().parse::<usize>() {
                    if line_no > 0 {
                        let taken_trimmed = taken_s.trim();
                        let taken = if taken_trimmed == "-" {
                            Some(0u64)
                        } else {
                            taken_trimmed.parse::<u64>().ok()
                        };
                        if let Some(t) = taken {
                            let bkey = (
                                line_no,
                                block_s.trim().to_string(),
                                branch_s.trim().to_string(),
                            );
                            let entry = acc.branch_hits.entry(bkey).or_insert(0);
                            *entry = entry.saturating_add(t);
                        }
                    }
                }
            }
        } else if let Some(rest) = line.strip_prefix("BRF:") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                acc.brf_fallback = acc.brf_fallback.saturating_add(n);
            }
        } else if let Some(rest) = line.strip_prefix("BRH:") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                acc.brh_fallback = acc.brh_fallback.saturating_add(n);
            }
        } else if let Some(rest) = line.strip_prefix("LF:") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                acc.lf_seen = acc.lf_seen.saturating_add(n);
            }
        } else if let Some(rest) = line.strip_prefix("LH:") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                acc.lh_seen = acc.lh_seen.saturating_add(n);
            }
        }
    }

    if files.is_empty() {
        bail!("LCOV report contains no valid SF: source file records");
    }

    let mut out = Vec::with_capacity(files.len());
    for acc in files.into_values() {
        let (branches_found, branches_hit) = if !acc.branch_hits.is_empty() {
            let found = acc.branch_hits.len().min(u32::MAX as usize) as u32;
            let hit = acc
                .branch_hits
                .values()
                .filter(|&&h| h > 0)
                .count()
                .min(u32::MAX as usize) as u32;
            (found, hit)
        } else {
            let found = acc.brf_fallback.min(u32::MAX as u64) as u32;
            let hit = acc.brh_fallback.min(acc.brf_fallback).min(u32::MAX as u64) as u32;
            (found, hit)
        };

        out.push(ParsedCoverageFile {
            raw_path: acc.raw_path,
            format: CoverageFormat::Lcov,
            line_hits: acc.line_hits,
            branches_found,
            branches_hit,
            source_hints: Vec::new(),
        });
    }

    Ok(out)
}

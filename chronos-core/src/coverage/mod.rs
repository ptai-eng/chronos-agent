//! # Multi-Format Coverage Hydration Engine
//!
//! Pure-Rust, zero-XML-crate coverage ingestion supporting:
//! - **LCOV** (`lcov.info`) — merges multiple `TN:` sections with `saturating_add`
//! - **LLVM Coverage JSON** (`llvm-cov export`) — walks sorted segments, ignores gap regions
//! - **Cobertura XML** — bounded streaming parser hard-rejecting `<!DOCTYPE` / `<!ENTITY`
//! - **Istanbul JSON** (`coverage-final.json`) — maps `statementMap` / `s` and `branchMap` / `b`
//!
//! All ingested coverage records carry the file's `xxHash64` `content_hash` so downstream
//! consumers (`chronos mutate --changed`, policy gates, `CHRONOS005`) never trust stale hits.

pub mod cobertura;
pub mod hydrate;
pub mod istanbul;
pub mod lcov;
pub mod llvm_cov;
pub mod path_match;

#[cfg(test)]
mod tests;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::ast::atomic_writer::meta_is_symlink_or_reparse;

pub use hydrate::{
    build_node_coverage_snapshot, compute_live_file_hash, fresh_file_coverage_record,
    hydrate_graph_coverage, is_file_coverage_fresh,
};
pub use path_match::{normalize_coverage_path, MatchOutcome, PathMatcher};

/// Maximum accepted coverage artifact size (`64 MiB`).
pub const MAX_COVERAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Bounded prefix/suffix window inspected during fast format auto-detection.
const DETECT_SNIFF_BYTES: usize = 64 * 1024;

/// Maximum line span expanded from a single statement or segment region (DoS guard).
pub(crate) const MAX_SPAN_LINES: usize = 100_000;

/// Supported runtime line/branch coverage report formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CoverageFormat {
    Lcov,
    LlvmCov,
    Cobertura,
    Istanbul,
}

impl CoverageFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            CoverageFormat::Lcov => "lcov",
            CoverageFormat::LlvmCov => "llvm-cov",
            CoverageFormat::Cobertura => "cobertura",
            CoverageFormat::Istanbul => "istanbul",
        }
    }

    /// Parse an explicit CLI/MCP format selector string.
    pub fn parse(raw: &str) -> Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "lcov" => Ok(CoverageFormat::Lcov),
            "llvm-cov" | "llvm_cov" | "llvm" | "llvm-cov-json" => Ok(CoverageFormat::LlvmCov),
            "cobertura" | "cobertura-xml" | "xml" => Ok(CoverageFormat::Cobertura),
            "istanbul" | "istanbul-json" | "nyc" | "coverage-final" => Ok(CoverageFormat::Istanbul),
            other => bail!(
                "Unsupported coverage format '{other}'. Expected one of: lcov, llvm-cov, cobertura, istanbul"
            ),
        }
    }
}

impl std::fmt::Display for CoverageFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

/// Normalized per-file coverage data emitted by all 4 format parsers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCoverageFile {
    pub raw_path: String,
    pub format: CoverageFormat,
    pub line_hits: BTreeMap<usize, u64>,
    pub branches_found: u32,
    pub branches_hit: u32,
    pub source_hints: Vec<String>,
}

/// Summary report returned by `hydrate_graph_coverage` and `WorkspaceSession::hydrate_coverage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageHydrationReport {
    pub format: CoverageFormat,
    pub files_in_report: usize,
    pub files_matched: usize,
    pub files_unmatched: usize,
    pub files_ambiguous: usize,
    pub nodes_updated: usize,
    pub persisted_to_store: bool,
    pub coverage_completeness: String,
    pub residual_unknowns: Vec<String>,
}

/// Validate that `path` is a regular, non-symlink file within `MAX_COVERAGE_FILE_BYTES`.
fn open_validated_coverage_file(path: &Path) -> Result<(File, u64)> {
    let meta = std::fs::symlink_metadata(path)
        .with_context(|| format!("Failed to stat coverage file '{}'", path.display()))?;
    if meta_is_symlink_or_reparse(&meta) {
        bail!(
            "Security: refusing symlink or reparse point as coverage file '{}'",
            path.display()
        );
    }
    if !meta.is_file() {
        bail!(
            "Coverage input '{}' is not a regular file",
            path.display()
        );
    }
    let len = meta.len();
    if len > MAX_COVERAGE_FILE_BYTES {
        bail!(
            "Coverage file '{}' exceeds {} MiB limit ({} bytes)",
            path.display(),
            MAX_COVERAGE_FILE_BYTES / (1024 * 1024),
            len
        );
    }
    let file = File::open(path)
        .with_context(|| format!("Failed to open coverage file '{}'", path.display()))?;
    Ok((file, len))
}

/// Read a validated regular coverage file capped strictly at `MAX_COVERAGE_FILE_BYTES`.
pub fn read_coverage_file(path: &Path) -> Result<String> {
    let (file, _) = open_validated_coverage_file(path)?;
    let mut buf = Vec::new();
    let limit = MAX_COVERAGE_FILE_BYTES + 1;
    file.take(limit)
        .read_to_end(&mut buf)
        .with_context(|| format!("Failed to read coverage file '{}'", path.display()))?;
    if buf.len() as u64 > MAX_COVERAGE_FILE_BYTES {
        bail!(
            "Coverage file '{}' grew beyond {} MiB limit during read",
            path.display(),
            MAX_COVERAGE_FILE_BYTES / (1024 * 1024)
        );
    }
    String::from_utf8(buf)
        .with_context(|| format!("Coverage file '{}' is not valid UTF-8", path.display()))
}

/// Detect coverage format from an in-memory string slice.
pub fn detect_coverage_format(content: &str) -> Option<CoverageFormat> {
    let trimmed = strip_bom(content).trim_start();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with('<') {
        if looks_like_cobertura(trimmed) {
            return Some(CoverageFormat::Cobertura);
        }
        return None;
    }

    if trimmed.starts_with('{') {
        if looks_like_llvm_cov_str(trimmed) {
            return Some(CoverageFormat::LlvmCov);
        }
        if looks_like_istanbul_str(trimmed) {
            return Some(CoverageFormat::Istanbul);
        }
        return None;
    }

    if trimmed.starts_with('[') {
        return None;
    }

    if looks_like_lcov(trimmed) {
        return Some(CoverageFormat::Lcov);
    }
    None
}

/// Fast file-based auto-detection helper (also used by `chronos_hydrate_telemetry`).
/// Validates regular file and `<= 64 MiB` cap; inspects a bounded prefix and tail
/// window so `llvm-cov` exports with `"type"` near EOF are still detected in O(1) I/O.
pub fn detect_coverage_format_file(path: &Path) -> Result<Option<CoverageFormat>> {
    let (mut file, len) = open_validated_coverage_file(path)?;
    if len == 0 {
        return Ok(None);
    }

    let mut head_bytes = Vec::with_capacity((len as usize).min(DETECT_SNIFF_BYTES));
    (&mut file)
        .take(DETECT_SNIFF_BYTES as u64)
        .read_to_end(&mut head_bytes)
        .with_context(|| format!("Failed to sniff coverage file '{}'", path.display()))?;
    let head = String::from_utf8_lossy(&head_bytes);
    if let Some(fmt) = detect_coverage_format(&head) {
        return Ok(Some(fmt));
    }

    if len > DETECT_SNIFF_BYTES as u64 {
        let trimmed = strip_bom(&head).trim_start();
        if trimmed.starts_with('{') || trimmed.starts_with('<') {
            let tail_start = len.saturating_sub(DETECT_SNIFF_BYTES as u64);
            file.seek(SeekFrom::Start(tail_start))
                .with_context(|| format!("Failed to seek coverage file '{}'", path.display()))?;
            let mut tail_bytes = Vec::with_capacity(DETECT_SNIFF_BYTES);
            file.take(DETECT_SNIFF_BYTES as u64)
                .read_to_end(&mut tail_bytes)
                .with_context(|| {
                    format!("Failed to read tail of coverage file '{}'", path.display())
                })?;
            let tail = String::from_utf8_lossy(&tail_bytes);
            if trimmed.starts_with('{') {
                if tail.contains("\"llvm.coverage.json.export\"")
                    || (trimmed.contains("\"data\"")
                        && trimmed.contains("\"files\"")
                        && (trimmed.contains("\"segments\"") || tail.contains("\"segments\"")))
                {
                    return Ok(Some(CoverageFormat::LlvmCov));
                }
                if trimmed.contains("\"path\"")
                    && (trimmed.contains("\"statementMap\"") || tail.contains("\"statementMap\""))
                    && (trimmed.contains("\"s\"") || tail.contains("\"s\""))
                {
                    return Ok(Some(CoverageFormat::Istanbul));
                }
            } else if trimmed.starts_with('<')
                && (trimmed.contains("<coverage") || tail.contains("<coverage"))
                && (trimmed.contains("<packages")
                    || tail.contains("<packages")
                    || contains_class_tag(trimmed)
                    || contains_class_tag(&tail))
            {
                return Ok(Some(CoverageFormat::Cobertura));
            }
        }
    }

    Ok(None)
}

/// Parse coverage data from an in-memory string, auto-detecting format if `None`.
pub fn parse_coverage_str(
    content: &str,
    format: Option<CoverageFormat>,
) -> Result<(CoverageFormat, Vec<ParsedCoverageFile>)> {
    let cleaned = strip_bom(content);
    let fmt = match format {
        Some(f) => f,
        None => detect_coverage_format(cleaned).ok_or_else(|| {
            anyhow::anyhow!(
                "Could not auto-detect coverage format. Supported formats: lcov, llvm-cov, cobertura, istanbul (pass explicit format to see format-specific guidance)."
            )
        })?,
    };
    let parsed = match fmt {
        CoverageFormat::Lcov => lcov::parse_lcov(cleaned)?,
        CoverageFormat::LlvmCov => llvm_cov::parse_llvm_cov(cleaned)?,
        CoverageFormat::Cobertura => cobertura::parse_cobertura(cleaned)?,
        CoverageFormat::Istanbul => istanbul::parse_istanbul(cleaned)?,
    };
    Ok((fmt, parsed))
}

/// Validate, read (`<= 64 MiB`), auto-detect (if `format` is `None`), and parse a coverage file.
pub fn parse_coverage_file(
    path: &Path,
    format: Option<CoverageFormat>,
) -> Result<(CoverageFormat, Vec<ParsedCoverageFile>)> {
    let content = read_coverage_file(path)?;
    parse_coverage_str(&content, format)
}

pub(crate) fn strip_bom(input: &str) -> &str {
    input.strip_prefix('\u{feff}').unwrap_or(input)
}

fn looks_like_cobertura(trimmed: &str) -> bool {
    trimmed.contains("<coverage") && (trimmed.contains("<packages") || contains_class_tag(trimmed))
}

fn contains_class_tag(text: &str) -> bool {
    let bytes = text.as_bytes();
    let needle = b"<class";
    let mut start = 0usize;
    while let Some(rel) = text[start..].find("<class") {
        let end = start + rel + needle.len();
        if end < bytes.len() {
            let next = bytes[end];
            if matches!(next, b' ' | b'\t' | b'\r' | b'\n' | b'>' | b'/') {
                return true;
            }
        }
        start = start + rel + needle.len();
    }
    false
}

fn looks_like_lcov(trimmed: &str) -> bool {
    let mut has_sf = false;
    let mut has_da_or_eor = false;
    for raw_line in trimmed.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("SF:") {
            has_sf = true;
        } else if line.starts_with("DA:") || line.trim() == "end_of_record" {
            has_da_or_eor = true;
        }
        if has_sf && has_da_or_eor {
            return true;
        }
    }
    false
}

fn looks_like_llvm_cov_str(trimmed: &str) -> bool {
    if trimmed.contains("\"llvm.coverage.json.export\"") {
        return true;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return trimmed.contains("\"data\"")
            && trimmed.contains("\"files\"")
            && trimmed.contains("\"segments\"");
    };
    llvm_cov::is_llvm_cov_json(&val)
}

fn looks_like_istanbul_str(trimmed: &str) -> bool {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return trimmed.contains("\"path\"")
            && trimmed.contains("\"statementMap\"")
            && trimmed.contains("\"s\"");
    };
    istanbul::is_istanbul_json(&val)
}

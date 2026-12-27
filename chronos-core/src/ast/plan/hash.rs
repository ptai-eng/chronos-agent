//! # Optimistic Symbol & File Hashing (`xxHash64`)
//!
//! Single-source hashing helpers shared between `CodeSnippetResult` (`get_snippet`/`explore`)
//! and transactional patch-plan staging/verification (`ast::plan`).

use crate::ast::edit::{FreshParsedFile, FreshSymbolSpan};
use serde::{Deserialize, Serialize};
use std::fmt;
use xxhash_rust::xxh64::xxh64;

/// Prefix for canonical symbol-level optimistic concurrency tokens.
pub const SYMBOL_HASH_PREFIX: &str = "sym:xxh64:";
/// Prefix for canonical file-level optimistic concurrency tokens.
pub const FILE_HASH_PREFIX: &str = "file:xxh64:";

/// Structured optimistic-concurrency mismatch emitted during plan staging.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HashMismatch {
    pub expected: String,
    pub actual: String,
    pub reason: String,
}

impl fmt::Display for HashMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} (expected {}, actual {})",
            self.reason, self.expected, self.actual
        )
    }
}

impl std::error::Error for HashMismatch {}

/// Strip a leading UTF-8 BOM (`\u{FEFF}`) and normalize CRLF (`\r\n`) to LF (`\n`).
#[inline]
pub fn normalize_lf_no_bom(input: &str) -> String {
    input.trim_start_matches('\u{FEFF}').replace("\r\n", "\n")
}

/// Compute the raw 64-bit `xxHash64` digest over exact on-disk bytes (TOCTOU & watcher echoes).
#[inline]
pub fn compute_raw_disk_xxh64(bytes: &[u8]) -> u64 {
    xxh64(bytes, 0)
}

/// Compute the canonical `sym:xxh64:<16-hex>` digest of `span.full_symbol_span`
/// after BOM stripping and CRLF-to-LF normalization.
pub fn compute_symbol_hash_for_fresh(fresh: &FreshParsedFile, span: &FreshSymbolSpan) -> String {
    let raw_slice = span.full_symbol_span.slice(&fresh.source);
    let normalized = normalize_lf_no_bom(raw_slice);
    format!("{SYMBOL_HASH_PREFIX}{:016x}", xxh64(normalized.as_bytes(), 0))
}

/// Compute the canonical `file:xxh64:<16-hex>` digest of an LF-normalized, BOM-stripped source buffer.
pub fn compute_canonical_file_hash(source_lf_no_bom: &str) -> String {
    let normalized = normalize_lf_no_bom(source_lf_no_bom);
    format!("{FILE_HASH_PREFIX}{:016x}", xxh64(normalized.as_bytes(), 0))
}

/// Verify an optimistic concurrency hash token against the fresh symbol and file digests.
///
/// Accepts:
/// - `"sym:xxh64:<16-hex>"` (matched against `sym_hash`)
/// - `"file:xxh64:<16-hex>"` (matched against `file_hash`)
/// - bare 16-hex digest (interpreted as a symbol hash)
pub fn verify_optimistic_hash(
    expected: &str,
    sym_hash: Option<&str>,
    file_hash: &str,
) -> Result<(), HashMismatch> {
    let trimmed = expected.trim();
    let lower = trimmed.to_ascii_lowercase();

    if let Some(hex) = lower.strip_prefix(SYMBOL_HASH_PREFIX) {
        if !is_16_hex(hex) {
            return Err(HashMismatch {
                expected: trimmed.to_string(),
                actual: sym_hash.unwrap_or(file_hash).to_string(),
                reason: "Malformed sym:xxh64 hash; expected exactly 16 hex digits".to_string(),
            });
        }
        let Some(actual) = sym_hash else {
            return Err(HashMismatch {
                expected: trimmed.to_string(),
                actual: file_hash.to_string(),
                reason: "Symbol hash verification requested without a resolved symbol span"
                    .to_string(),
            });
        };
        let canonical_expected = format!("{SYMBOL_HASH_PREFIX}{hex}");
        if actual.eq_ignore_ascii_case(&canonical_expected) {
            return Ok(());
        }
        return Err(HashMismatch {
            expected: canonical_expected,
            actual: actual.to_string(),
            reason: "Stale symbol hash: target symbol changed on disk".to_string(),
        });
    }

    if let Some(hex) = lower.strip_prefix(FILE_HASH_PREFIX) {
        if !is_16_hex(hex) {
            return Err(HashMismatch {
                expected: trimmed.to_string(),
                actual: file_hash.to_string(),
                reason: "Malformed file:xxh64 hash; expected exactly 16 hex digits".to_string(),
            });
        }
        let canonical_expected = format!("{FILE_HASH_PREFIX}{hex}");
        if file_hash.eq_ignore_ascii_case(&canonical_expected) {
            return Ok(());
        }
        return Err(HashMismatch {
            expected: canonical_expected,
            actual: file_hash.to_string(),
            reason: "Stale file hash: target file changed on disk".to_string(),
        });
    }

    if is_16_hex(&lower) {
        let Some(actual) = sym_hash else {
            return Err(HashMismatch {
                expected: trimmed.to_string(),
                actual: file_hash.to_string(),
                reason: "Bare 16-hex symbol hash requested without a resolved symbol span"
                    .to_string(),
            });
        };
        let canonical_expected = format!("{SYMBOL_HASH_PREFIX}{lower}");
        if actual.eq_ignore_ascii_case(&canonical_expected) {
            return Ok(());
        }
        return Err(HashMismatch {
            expected: canonical_expected,
            actual: actual.to_string(),
            reason: "Stale symbol hash: target symbol changed on disk".to_string(),
        });
    }

    Err(HashMismatch {
        expected: trimmed.to_string(),
        actual: sym_hash.unwrap_or(file_hash).to_string(),
        reason: "Unrecognized verify_hash format; expected sym:xxh64:<16-hex>, file:xxh64:<16-hex>, or 16-hex symbol hash".to_string(),
    })
}

#[inline]
fn is_16_hex(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

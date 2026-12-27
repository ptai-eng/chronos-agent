//! # Bounded, Adversarial-Hardened SCIP Protobuf Decoder (Gate G4)
//!
//! Enforces regular-file validation, `256 MiB` bounded reads, protobuf nesting depth `<= 32`,
//! strict document/occurrence/symbol/text/line caps, workspace-contained `relative_path`
//! sanitization, BiDi stripping, and zero trust of SCIP `documentation` fields.

use super::dialect::ScipDialect;
use super::sanitize::{
    derive_project_root_prefix, enforce_doc_caps, load_document_text_bounded, safe_diag_str,
};
pub use super::sanitize::{
    extract_occurrence_range, sanitize_scip_relative_path, strip_bidi_controls,
};
use crate::graph::store::compute_bytes_xxhash64;
use protobuf::{CodedInputStream, Message};
use scip::types::{
    symbol_information::Kind as SymbolKind, Document, Index, PositionEncoding, SymbolRole,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::Read;
use std::path::Path;

pub const MAX_SCIP_FILE_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_SCIP_DOCUMENTS: usize = 100_000;
pub const MAX_SCIP_OCCURRENCES_PER_DOC: usize = 500_000;
pub const MAX_SCIP_TOTAL_OCCURRENCES: usize = 5_000_000;
pub const MAX_SCIP_SYMBOL_LEN: usize = 4_096;
pub const MAX_SCIP_DOC_TEXT_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_PROTOBUF_RECURSION_DEPTH: u32 = 32;
pub const MAX_SCIP_LINE: usize = 1_000_000;

/// Resource and security caps enforced while decoding a `.scip` binary index.
#[derive(Debug, Clone, Copy)]
pub struct ScipDecodeLimits {
    pub max_file_bytes: u64,
    pub max_documents: usize,
    pub max_occurrences_per_doc: usize,
    pub max_total_occurrences: usize,
    pub max_symbol_len: usize,
    pub max_doc_text_bytes: usize,
    pub max_protobuf_depth: u32,
    pub max_line: usize,
}

impl Default for ScipDecodeLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: MAX_SCIP_FILE_BYTES,
            max_documents: MAX_SCIP_DOCUMENTS,
            max_occurrences_per_doc: MAX_SCIP_OCCURRENCES_PER_DOC,
            max_total_occurrences: MAX_SCIP_TOTAL_OCCURRENCES,
            max_symbol_len: MAX_SCIP_SYMBOL_LEN,
            max_doc_text_bytes: MAX_SCIP_DOC_TEXT_BYTES,
            max_protobuf_depth: MAX_PROTOBUF_RECURSION_DEPTH,
            max_line: MAX_SCIP_LINE,
        }
    }
}

/// Options controlling SCIP decoding, workspace path containment, and monorepo prefixing.
#[derive(Debug, Clone, Default)]
pub struct ScipDecodeOptions<'a> {
    pub workspace_root: Option<&'a Path>,
    pub project_root_prefix: Option<&'a str>,
    pub limits: ScipDecodeLimits,
}

/// Errors returned when a SCIP artifact violates I/O, protobuf, or Gate G4 security bounds.
#[derive(Debug, thiserror::Error)]
pub enum ScipDecodeError {
    #[error("SCIP path '{path}' is not a regular file (directory, FIFO, or device rejected)")]
    NotRegularFile { path: String },
    #[error("SCIP file exceeds maximum allowed size ({max_bytes} bytes)")]
    FileTooLarge { max_bytes: u64 },
    #[error("SCIP index exceeded security limit: {0}")]
    LimitExceeded(String),
    #[error("Invalid or overly nested SCIP protobuf payload: {0}")]
    InvalidProtobuf(String),
    #[error("Invalid project_root_prefix '{prefix}': {reason}")]
    InvalidProjectRootPrefix { prefix: String, reason: String },
    #[error("I/O error reading SCIP file: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipDocumentInfo {
    pub relative_path: String,
    pub language: String,
    pub text_xxhash64: Option<String>,
    pub occurrence_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipDefinition {
    pub file: String,
    pub line: usize,
    pub symbol: String,
    pub short_name: String,
    pub owner_type: Option<String>,
    pub dialect: ScipDialect,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScipCallOccurrence {
    pub file: String,
    pub line: usize,
    pub def_file: String,
    pub def_line: usize,
    pub symbol: String,
    pub short_name: String,
    pub owner_type: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct DecodedScipIndex {
    pub tool_name: String,
    pub tool_version: String,
    pub dialect: ScipDialect,
    pub documents: Vec<ScipDocumentInfo>,
    pub definitions: Vec<ScipDefinition>,
    pub calls: Vec<ScipCallOccurrence>,
    pub indexed_files: BTreeSet<String>,
    pub rejected_paths: usize,
    pub skipped_out_of_range_occurrences: usize,
    pub skipped_import_or_non_call_refs: usize,
    pub skipped_external_refs: usize,
    pub unreadable_source_files: usize,
    pub residual_unknowns: Vec<String>,
}

/// Read a regular `.scip` file with bounded `File::take(max_file_bytes + 1)` and decode it.
pub fn decode_scip_file(
    scip_path: &Path,
    options: &ScipDecodeOptions<'_>,
) -> Result<DecodedScipIndex, ScipDecodeError> {
    let meta = std::fs::metadata(scip_path)?;
    if !meta.is_file() {
        return Err(ScipDecodeError::NotRegularFile {
            path: safe_diag_str(&scip_path.to_string_lossy()),
        });
    }
    if meta.len() > options.limits.max_file_bytes {
        return Err(ScipDecodeError::FileTooLarge {
            max_bytes: options.limits.max_file_bytes,
        });
    }
    let file = File::open(scip_path)?;
    if !file.metadata()?.is_file() {
        return Err(ScipDecodeError::NotRegularFile {
            path: safe_diag_str(&scip_path.to_string_lossy()),
        });
    }
    let mut bytes = Vec::with_capacity(meta.len().min(4 * 1024 * 1024) as usize);
    file.take(options.limits.max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > options.limits.max_file_bytes {
        return Err(ScipDecodeError::FileTooLarge {
            max_bytes: options.limits.max_file_bytes,
        });
    }
    decode_scip_bytes(&bytes, options)
}

/// Decode an in-memory `.scip` protobuf payload under Gate G4 limits and sanitization.
pub fn decode_scip_bytes(
    bytes: &[u8],
    options: &ScipDecodeOptions<'_>,
) -> Result<DecodedScipIndex, ScipDecodeError> {
    if bytes.len() as u64 > options.limits.max_file_bytes {
        return Err(ScipDecodeError::FileTooLarge {
            max_bytes: options.limits.max_file_bytes,
        });
    }
    let mut cis = CodedInputStream::from_bytes(bytes);
    cis.set_recursion_limit(options.limits.max_protobuf_depth);
    let mut index = Index::new();
    index.merge_from(&mut cis).map_err(|e| ScipDecodeError::InvalidProtobuf(e.to_string()))?;
    index.check_initialized().map_err(|e| ScipDecodeError::InvalidProtobuf(e.to_string()))?;
    decode_scip_index(&index, options)
}

/// Extract sanitized definitions and call sites from a parsed `scip::types::Index`.
pub fn decode_scip_index(
    index: &Index,
    options: &ScipDecodeOptions<'_>,
) -> Result<DecodedScipIndex, ScipDecodeError> {
    let limits = options.limits;
    if index.documents.len() > limits.max_documents {
        return Err(ScipDecodeError::LimitExceeded(format!(
            "documents {} exceeds cap {}",
            index.documents.len(),
            limits.max_documents
        )));
    }
    let validated_prefix = match options.project_root_prefix {
        Some(raw) if !raw.is_empty() => Some(sanitize_scip_relative_path(raw, None, None).map_err(
            |reason| ScipDecodeError::InvalidProjectRootPrefix {
                prefix: safe_diag_str(raw),
                reason,
            },
        )?),
        _ => derive_project_root_prefix(index, options.workspace_root),
    };

    let (tool_name, tool_version) = index
        .metadata
        .as_ref()
        .and_then(|m| m.tool_info.as_ref())
        .map(|t| (strip_bidi_controls(&t.name), strip_bidi_controls(&t.version)))
        .unwrap_or_default();

    let mut total_occurrences = 0usize;
    let mut valid_docs: Vec<(&Document, String, ScipDialect, Option<String>)> = Vec::new();
    let mut doc_infos: Vec<ScipDocumentInfo> = Vec::new();
    let mut indexed_files: BTreeSet<String> = BTreeSet::new();
    let mut rejected_paths = 0usize;
    let mut residual_unknowns: Vec<String> = Vec::new();

    for doc in &index.documents {
        enforce_doc_caps(doc, &mut total_occurrences, limits)?;
        let rel_path = match sanitize_scip_relative_path(
            &doc.relative_path,
            options.workspace_root,
            validated_prefix.as_deref(),
        ) {
            Ok(p) => p,
            Err(reason) => {
                rejected_paths += 1;
                if residual_unknowns.len() < 64 {
                    residual_unknowns.push(format!(
                        "Rejected unsafe SCIP document path '{}': {reason}",
                        safe_diag_str(&doc.relative_path)
                    ));
                }
                continue;
            }
        };
        let first_sym = doc.occurrences.first().map(|o| o.symbol.as_str()).unwrap_or("");
        let dialect = ScipDialect::detect(&tool_name, &doc.language, first_sym);
        let text_hash = (!doc.text.is_empty()).then(|| compute_bytes_xxhash64(doc.text.as_bytes()));
        let source_text = load_document_text_bounded(doc, &rel_path, options.workspace_root, limits.max_doc_text_bytes);
        indexed_files.insert(rel_path.clone());
        doc_infos.push(ScipDocumentInfo {
            relative_path: rel_path.clone(),
            language: strip_bidi_controls(&doc.language),
            text_xxhash64: text_hash,
            occurrence_count: doc.occurrences.len(),
        });
        valid_docs.push((doc, rel_path, dialect, source_text));
    }

    // Read ONLY SymbolInformation.kind (strictly ignore untrusted `documentation`).
    let mut symbol_kinds: HashMap<&str, SymbolKind> = HashMap::new();
    for (doc, _, _, _) in &valid_docs {
        for info in &doc.symbols {
            if let Ok(kind) = info.kind.enum_value() {
                if kind != SymbolKind::UnspecifiedKind {
                    symbol_kinds.entry(info.symbol.as_str()).or_insert(kind);
                }
            }
        }
    }

    let mut defs_by_raw_sym: HashMap<String, ScipDefinition> = HashMap::new();
    let mut skipped_out_of_range = 0usize;
    let mut dominant_dialect = ScipDialect::detect(&tool_name, "", "");

    for (doc, rel_path, dialect, source_text) in &valid_docs {
        if dominant_dialect == ScipDialect::Generic && *dialect != ScipDialect::Generic {
            dominant_dialect = *dialect;
        }
        let lines: Vec<&str> = source_text.as_deref().map(|s| s.lines().collect()).unwrap_or_default();
        for occ in &doc.occurrences {
            if (occ.symbol_roles & (SymbolRole::Definition as i32)) == 0 {
                continue;
            }
            let Some((sl, _, el, _)) = extract_occurrence_range(occ) else {
                skipped_out_of_range += 1;
                continue;
            };
            if sl > limits.max_line || el > limits.max_line {
                skipped_out_of_range += 1;
                continue;
            }
            let window = (!lines.is_empty() && sl < lines.len())
                .then(|| &lines[sl.saturating_sub(1)..(sl + 3).min(lines.len())]);
            let kind = symbol_kinds.get(occ.symbol.as_str()).copied();
            if !dialect.is_callable_symbol(&occ.symbol, kind, window) {
                continue;
            }
            let (short_name, owner_type) = dialect.extract_short_name_and_owner(&occ.symbol);
            defs_by_raw_sym.entry(occ.symbol.clone()).or_insert_with(|| ScipDefinition {
                file: rel_path.clone(),
                line: sl + 1,
                symbol: strip_bidi_controls(&occ.symbol),
                short_name,
                owner_type,
                dialect: *dialect,
            });
        }
    }

    let mut calls: Vec<ScipCallOccurrence> = Vec::new();
    let (mut skipped_non_call, mut skipped_ext, mut unreadable) = (0usize, 0usize, 0usize);

    for (doc, rel_path, dialect, source_text) in &valid_docs {
        if source_text.is_none() {
            unreadable += 1;
        }
        let lines: Vec<&str> = source_text.as_deref().map(|s| s.lines().collect()).unwrap_or_default();
        let enc = doc.position_encoding.enum_value().unwrap_or(PositionEncoding::UTF8CodeUnitOffsetFromLineStart);

        for occ in &doc.occurrences {
            if (occ.symbol_roles & (SymbolRole::Definition as i32)) != 0 {
                continue;
            }
            let kind = symbol_kinds.get(occ.symbol.as_str()).copied();
            let def = defs_by_raw_sym.get(&occ.symbol);
            if def.is_none() && !dialect.is_callable_symbol(&occ.symbol, kind, None) {
                continue;
            }
            if (occ.symbol_roles & (SymbolRole::Import as i32)) != 0 {
                skipped_non_call += 1;
                continue;
            }
            let Some(def) = def else {
                skipped_ext += 1;
                continue;
            };
            let Some((sl, sc, el, ec)) = extract_occurrence_range(occ) else {
                skipped_out_of_range += 1;
                continue;
            };
            if sl > limits.max_line || el > limits.max_line {
                skipped_out_of_range += 1;
                continue;
            }
            if !lines.is_empty() && !dialect.looks_like_call_site(&lines, sl, sc, el, ec, enc) {
                skipped_non_call += 1;
                continue;
            }
            calls.push(ScipCallOccurrence {
                file: rel_path.clone(),
                line: sl + 1,
                def_file: def.file.clone(),
                def_line: def.line,
                symbol: def.symbol.clone(),
                short_name: def.short_name.clone(),
                owner_type: def.owner_type.clone(),
            });
        }
    }

    if skipped_out_of_range > 0 {
        residual_unknowns.push(format!(
            "Skipped {skipped_out_of_range} SCIP occurrence(s) with invalid or out-of-range (> {}) line coordinates",
            limits.max_line
        ));
    }

    doc_infos.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    let mut definitions: Vec<ScipDefinition> = defs_by_raw_sym.into_values().collect();
    definitions.sort_by(|a, b| a.file.cmp(&b.file).then_with(|| a.line.cmp(&b.line)).then_with(|| a.symbol.cmp(&b.symbol)));
    calls.sort_by(|a, b| {
        a.file.cmp(&b.file)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.def_file.cmp(&b.def_file))
            .then_with(|| a.def_line.cmp(&b.def_line))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    Ok(DecodedScipIndex {
        tool_name,
        tool_version,
        dialect: dominant_dialect,
        documents: doc_infos,
        definitions,
        calls,
        indexed_files,
        rejected_paths,
        skipped_out_of_range_occurrences: skipped_out_of_range,
        skipped_import_or_non_call_refs: skipped_non_call,
        skipped_external_refs: skipped_ext,
        unreadable_source_files: unreadable,
        residual_unknowns,
    })
}

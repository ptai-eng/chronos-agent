//! # Hardened SCIP Decoding, Polyglot Dialects & Repeatable Overlay Ingest
//!
//! Shared pure-Rust SCIP engine (enabled by default via the `scip` feature) powering both
//! `chronos index --scip <FILE>...` and the polyglot `chronos-eval` benchmark harness.
//!
//! Security invariants (Gate G4):
//! - Rejects non-regular files (FIFOs, devices, directories) and bounds reads to `256 MiB`.
//! - Enforces hard structural caps on documents, occurrences, symbol lengths, embedded text,
//!   line numbers, and protobuf recursion depth (`<= 32`).
//! - Sanitizes `Document.relative_path` against traversal (`..`), drive letters, UNC, verbatim
//!   device prefixes, NTFS ADS (`:`), control/BiDi characters, and symlinks escaping workspace root.
//! - Hardcodes `EdgeProvenance::Scip`, strips BiDi overrides, ignores untrusted SCIP
//!   `documentation`, and tags reports with `_meta.provenance.untrusted_content = true`.

pub mod decoder;
pub mod dialect;
pub mod ingest;
mod match_nodes;
mod sanitize;

pub use decoder::{
    decode_scip_bytes, decode_scip_file, extract_occurrence_range, sanitize_scip_relative_path,
    strip_bidi_controls, DecodedScipIndex, ScipCallOccurrence, ScipDecodeError, ScipDecodeLimits,
    ScipDecodeOptions, ScipDefinition, ScipDocumentInfo, MAX_PROTOBUF_RECURSION_DEPTH,
    MAX_SCIP_DOCUMENTS, MAX_SCIP_DOC_TEXT_BYTES, MAX_SCIP_FILE_BYTES, MAX_SCIP_LINE,
    MAX_SCIP_OCCURRENCES_PER_DOC, MAX_SCIP_SYMBOL_LEN, MAX_SCIP_TOTAL_OCCURRENCES,
};
pub use dialect::ScipDialect;
pub use ingest::{
    ingest_scip_files, ScipFileIngestSummary, ScipIngestError, ScipIngestMeta, ScipIngestOptions,
    ScipIngestReport, ScipProvenanceMeta, ScipReportMeta,
};

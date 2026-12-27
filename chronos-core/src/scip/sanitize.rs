//! Path sanitization, BiDi stripping, and bounded document loading for Gate G4 SCIP decoding.

use super::decoder::{ScipDecodeError, ScipDecodeLimits};
use crate::graph::store::is_symlink_or_reparse_point;
use crate::session::strip_windows_verbatim;
use scip::types::{occurrence, Document, Index, Occurrence};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Strip Unicode BiDi override/isolate characters and NUL bytes from untrusted strings.
pub fn strip_bidi_controls(input: &str) -> String {
    input.chars().filter(|&c| !is_bidi_or_nul(c)).collect()
}

pub(crate) fn is_bidi_or_nul(c: char) -> bool {
    matches!(
        c,
        '\u{0000}'
            | '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

pub(crate) fn safe_diag_str(raw: &str) -> String {
    strip_bidi_controls(raw)
        .chars()
        .map(|c| if c.is_control() { '?' } else { c })
        .take(160)
        .collect()
}

/// Strictly validate and normalize an untrusted SCIP `Document.relative_path`.
///
/// Rejects empty paths, NUL/control/BiDi chars, `:` (drive letters & NTFS ADS),
/// leading `/` / `\` / `//` / `\\?\` / `\\.\`, any `..` segment, empty segments,
/// and symlinks/NTFS junctions escaping `workspace_root`.
pub fn sanitize_scip_relative_path(
    raw: &str,
    workspace_root: Option<&Path>,
    project_root_prefix: Option<&str>,
) -> Result<String, String> {
    if raw.is_empty() {
        return Err("empty relative_path".to_string());
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err("leading path separator or UNC/device prefix".to_string());
    }
    if raw.contains(':') {
        return Err("forbidden ':' (Windows drive letter or NTFS ADS)".to_string());
    }
    if raw.chars().any(|c| c.is_control() || is_bidi_or_nul(c)) {
        return Err("forbidden NUL, control, or BiDi character".to_string());
    }

    let mut segments: Vec<&str> = Vec::new();
    if let Some(prefix) = project_root_prefix {
        for seg in prefix.split('/').filter(|s| !s.is_empty()) {
            segments.push(seg);
        }
    }

    let mut raw_had_segment = false;
    for seg in raw.split(['/', '\\']) {
        if seg.is_empty() {
            return Err("empty path segment or trailing separator".to_string());
        }
        if seg == ".." {
            return Err("forbidden parent traversal segment '..'".to_string());
        }
        if seg == "." {
            continue;
        }
        raw_had_segment = true;
        segments.push(seg);
    }

    if !raw_had_segment || segments.is_empty() {
        return Err("path resolves to empty relative path".to_string());
    }

    if let Some(root) = workspace_root {
        verify_workspace_containment(root, &segments, raw)?;
    }
    Ok(segments.join("/"))
}

fn verify_workspace_containment(
    workspace_root: &Path,
    segments: &[&str],
    raw: &str,
) -> Result<(), String> {
    let canonical_root = strip_windows_verbatim(
        workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf()),
    );
    let mut cur = canonical_root.clone();
    for seg in segments {
        cur.push(seg);
        if is_symlink_or_reparse_point(&cur).unwrap_or(false) {
            let canon = cur
                .canonicalize()
                .map_err(|_| format!("dangling or unreadable symlink '{}'", safe_diag_str(raw)))?;
            if !strip_windows_verbatim(canon).starts_with(&canonical_root) {
                return Err(format!(
                    "symlink or junction escapes workspace root: '{}'",
                    safe_diag_str(raw)
                ));
            }
        }
    }
    if cur.exists() {
        let canon = cur
            .canonicalize()
            .map_err(|_| format!("failed to canonicalize '{}'", safe_diag_str(raw)))?;
        if !strip_windows_verbatim(canon).starts_with(&canonical_root) {
            return Err(format!(
                "canonical path escapes workspace root: '{}'",
                safe_diag_str(raw)
            ));
        }
    }
    Ok(())
}

pub(crate) fn load_document_text_bounded(
    doc: &Document,
    sanitized_rel_path: &str,
    workspace_root: Option<&Path>,
    max_bytes: usize,
) -> Option<String> {
    if !doc.text.is_empty() {
        return Some(doc.text.clone());
    }
    let abs = workspace_root?.join(sanitized_rel_path);
    let meta = std::fs::metadata(&abs).ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let f = File::open(&abs).ok()?;
    let mut buf = Vec::with_capacity(meta.len().min(256 * 1024) as usize);
    f.take(max_bytes as u64 + 1).read_to_end(&mut buf).ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

pub(crate) fn derive_project_root_prefix(
    index: &Index,
    workspace_root: Option<&Path>,
) -> Option<String> {
    let ws = workspace_root?;
    let raw_uri = index.metadata.as_ref()?.project_root.as_str();
    if raw_uri.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(raw_uri).ok()?;
    if parsed.scheme() != "file" {
        return None;
    }
    let proj_path = parsed.to_file_path().ok()?;
    let canon_ws = strip_windows_verbatim(ws.canonicalize().unwrap_or_else(|_| ws.to_path_buf()));
    let canon_proj = strip_windows_verbatim(proj_path.canonicalize().ok()?);
    let rel = canon_proj.strip_prefix(&canon_ws).ok()?;
    if rel.as_os_str().is_empty() {
        return None;
    }
    let posix = rel.to_string_lossy().replace('\\', "/");
    sanitize_scip_relative_path(&posix, None, None).ok()
}

pub(crate) fn enforce_doc_caps(
    doc: &Document,
    total_occurrences: &mut usize,
    limits: ScipDecodeLimits,
) -> Result<(), ScipDecodeError> {
    if doc.text.len() > limits.max_doc_text_bytes {
        return Err(ScipDecodeError::LimitExceeded(format!(
            "document text {} bytes exceeds cap {}",
            doc.text.len(),
            limits.max_doc_text_bytes
        )));
    }
    if doc.occurrences.len() > limits.max_occurrences_per_doc {
        return Err(ScipDecodeError::LimitExceeded(format!(
            "document occurrences {} exceeds cap {}",
            doc.occurrences.len(),
            limits.max_occurrences_per_doc
        )));
    }
    *total_occurrences = total_occurrences.saturating_add(doc.occurrences.len());
    if *total_occurrences > limits.max_total_occurrences {
        return Err(ScipDecodeError::LimitExceeded(format!(
            "total occurrences {} exceeds cap {}",
            *total_occurrences, limits.max_total_occurrences
        )));
    }
    if doc.occurrences.iter().any(|o| o.symbol.len() > limits.max_symbol_len)
        || doc.symbols.iter().any(|s| s.symbol.len() > limits.max_symbol_len)
    {
        return Err(ScipDecodeError::LimitExceeded(format!(
            "symbol length exceeds cap {}",
            limits.max_symbol_len
        )));
    }
    Ok(())
}

/// Decode a SCIP occurrence range into 0-based `(start_line, start_char, end_line, end_char)`.
pub fn extract_occurrence_range(occ: &Occurrence) -> Option<(usize, usize, usize, usize)> {
    if let Some(ref typed) = occ.typed_range {
        return match typed {
            occurrence::Typed_range::SingleLineRange(r)
                if r.line >= 0 && r.start_character >= 0 && r.end_character >= 0 =>
            {
                Some((
                    r.line as usize,
                    r.start_character as usize,
                    r.line as usize,
                    r.end_character as usize,
                ))
            }
            occurrence::Typed_range::MultiLineRange(r)
                if r.start_line >= 0
                    && r.start_character >= 0
                    && r.end_line >= 0
                    && r.end_character >= 0 =>
            {
                Some((
                    r.start_line as usize,
                    r.start_character as usize,
                    r.end_line as usize,
                    r.end_character as usize,
                ))
            }
            _ => None,
        };
    }
    match occ.range.as_slice() {
        [l, sc, ec] if *l >= 0 && *sc >= 0 && *ec >= 0 => {
            Some((*l as usize, *sc as usize, *l as usize, *ec as usize))
        }
        [sl, sc, el, ec] if *sl >= 0 && *sc >= 0 && *el >= 0 && *ec >= 0 => {
            Some((*sl as usize, *sc as usize, *el as usize, *ec as usize))
        }
        _ => None,
    }
}

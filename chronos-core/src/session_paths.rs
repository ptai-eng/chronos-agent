//! Workspace path canonicalization, Windows verbatim/UNC prefix handling, and
//! canonical ignored-directory file collection extracted from `session.rs` (ADR-005).

use crate::ast::dispatcher::LanguageDispatcher;
use anyhow::Result;
use std::path::{Component, Path, PathBuf};

/// Canonical directory names excluded from automated workspace indexing.
pub const IGNORED_DIR_NAMES: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    ".chronos",
    "dist",
    "build",
    "out",
    "__pycache__",
    ".next",
    ".turbo",
];

/// Walk `dir` collecting supported source files up to `max_files` while respecting `IGNORED_DIR_NAMES`.
pub fn collect_supported_files(dir: &Path, out: &mut Vec<PathBuf>, max_files: usize) {
    if out.len() >= max_files {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= max_files {
            break;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if path.is_dir() {
            if IGNORED_DIR_NAMES.iter().any(|ignored| *ignored == name) {
                continue;
            }
            collect_supported_files(&path, out, max_files);
        } else if LanguageDispatcher::is_supported(&path) {
            out.push(path);
        }
    }
}

/// Clean URI prefixes and strip Windows `\\?\` verbatim prefix after canonicalization.
pub fn normalize_workspace_root(raw: &Path) -> PathBuf {
    let text = raw.to_string_lossy();
    let uri_cleaned = if let Some(rest) = text.strip_prefix("file://") {
        if rest.starts_with('/') && rest.as_bytes().get(2) == Some(&b':') {
            PathBuf::from(&rest[1..])
        } else {
            PathBuf::from(rest)
        }
    } else {
        raw.to_path_buf()
    };

    let canonical = uri_cleaned.canonicalize().unwrap_or(uri_cleaned);
    strip_windows_verbatim(canonical)
}

/// Strip Windows `\\?\` verbatim prefixes while preserving UNC network paths
/// (`\\?\UNC\server\share` -> `\\server\share`).
pub fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if s.len() >= 8 && s[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{}", &s[8..]))
    } else if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

pub(super) fn resolve_nonexistent_within_workspace(target: &Path) -> Result<PathBuf> {
    let lexical = lexically_normalize(target);
    let mut missing_suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = lexical.clone();

    while !cursor.exists() {
        match cursor.file_name() {
            Some(name) => {
                missing_suffix.push(name.to_os_string());
                if !cursor.pop() {
                    break;
                }
            }
            None => break,
        }
    }

    if cursor.exists() {
        let mut base = strip_windows_verbatim(cursor.canonicalize()?);
        for seg in missing_suffix.into_iter().rev() {
            base.push(seg);
        }
        Ok(base)
    } else {
        Ok(lexical)
    }
}

fn lexically_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

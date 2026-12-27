//! Workspace path canonicalization, Windows verbatim/UNC prefix handling,
//! write-safety symlink/NTFS reparse/ADS/reserved-subtree validation, and
//! canonical ignored-directory file collection extracted from `session.rs` (ADR-005).

use crate::ast::atomic_writer::{
    canonical_dedup_key, is_symlink_or_reparse_point, meta_is_symlink_or_reparse,
};
use crate::ast::dispatcher::LanguageDispatcher;
use anyhow::{bail, Context, Result};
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

/// Validate that `raw_path` is a safe writable target strictly inside `workspace_root`:
/// - Rejects empty paths, NUL bytes, drive-relative paths, NTFS Alternate Data Streams (`:`),
///   and reserved subtrees (`.git/`, `.chronos/`)
/// - Walks every ancestor component inside `workspace_root` AND the target leaf via
///   `std::fs::symlink_metadata` (never `exists()`), rejecting symlinks (including dangling)
///   and Windows NTFS reparse points (`FILE_ATTRIBUTE_REPARSE_POINT`)
/// - Canonicalizes the deepest existing ancestor and appends non-existing suffix segments
///   so `create_file` targets inside new subdirectories are validated cleanly
/// - Uses case-folding POSIX deduplication keys on Windows for containment checks.
pub fn validate_writable_workspace_path(workspace_root: &Path, raw_path: &Path) -> Result<PathBuf> {
    if raw_path.as_os_str().is_empty() {
        bail!("Security: writable target path must not be empty");
    }
    let raw_lossy = raw_path.to_string_lossy();
    if raw_lossy.contains('\0') {
        bail!("Security: writable target path contains NUL byte");
    }

    let mut has_prefix = false;
    let mut has_root_dir = false;
    for comp in raw_path.components() {
        match comp {
            Component::Prefix(_) => has_prefix = true,
            Component::RootDir => has_root_dir = true,
            Component::Normal(seg) => {
                if seg.to_string_lossy().contains(':') {
                    bail!(
                        "Security: path '{}' contains disallowed ':' segment (NTFS ADS)",
                        raw_path.display()
                    );
                }
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }
    if has_prefix && !has_root_dir {
        bail!(
            "Security: drive-relative path '{}' is not allowed",
            raw_path.display()
        );
    }

    let root = normalize_workspace_root(workspace_root);
    let root_key = canonical_dedup_key(&root);

    let resolved = if !has_prefix && !has_root_dir {
        walk_and_validate_descendants(&root, raw_path)?
    } else {
        let clean_abs = strip_windows_verbatim(raw_path.to_path_buf());
        if let Some(rel) = strip_workspace_prefix(&clean_abs, &root) {
            walk_and_validate_descendants(&root, &rel)?
        } else {
            // Check raw leaf immediately so dangling symlinks outside/into workspace fail closed.
            if is_symlink_or_reparse_point(&clean_abs)? {
                bail!(
                    "Security: symlink or NTFS reparse point '{}' is not allowed",
                    raw_path.display()
                );
            }
            let canon = resolve_nonexistent_within_workspace(&clean_abs)?;
            let Some(rel) = strip_workspace_prefix(&canon, &root) else {
                bail!(
                    "Security: path '{}' escapes workspace root '{}'",
                    raw_path.display(),
                    root.display()
                );
            };
            walk_and_validate_descendants(&root, &rel)?
        }
    };

    let resolved_key = canonical_dedup_key(&resolved);
    if !is_strictly_inside_key(&resolved_key, &root_key) {
        bail!(
            "Security: path '{}' escapes workspace root '{}'",
            raw_path.display(),
            root.display()
        );
    }

    Ok(resolved)
}

pub(super) fn resolve_nonexistent_within_workspace(target: &Path) -> Result<PathBuf> {
    let lexical = lexically_normalize(target);
    let mut missing_suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut cursor = lexical.clone();

    let found_existing = loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta_is_symlink_or_reparse(&meta) {
                    bail!(
                        "Security: path component '{}' is a symlink or NTFS reparse point",
                        cursor.display()
                    );
                }
                break true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => match cursor.file_name() {
                Some(name) => {
                    missing_suffix.push(name.to_os_string());
                    if !cursor.pop() {
                        break false;
                    }
                }
                None => break false,
            },
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to inspect path metadata for '{}'", cursor.display())
                });
            }
        }
    };

    if found_existing {
        let mut base = strip_windows_verbatim(
            cursor
                .canonicalize()
                .with_context(|| format!("Failed to canonicalize '{}'", cursor.display()))?,
        );
        for seg in missing_suffix.into_iter().rev() {
            base.push(seg);
        }
        Ok(base)
    } else {
        Ok(lexical)
    }
}

fn walk_and_validate_descendants(root: &Path, rel: &Path) -> Result<PathBuf> {
    let mut cursor = root.to_path_buf();
    let mut depth = 0usize;
    let mut seen_missing = false;
    let mut missing_suffix: Vec<std::ffi::OsString> = Vec::new();

    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if depth == 0 {
                    bail!(
                        "Security: traversal '{}' escapes workspace root '{}'",
                        rel.display(),
                        root.display()
                    );
                }
                cursor.pop();
                depth -= 1;
                if !missing_suffix.is_empty() {
                    missing_suffix.pop();
                    if missing_suffix.is_empty() {
                        seen_missing = false;
                    }
                }
            }
            Component::Normal(seg) => {
                if is_reserved_subtree_segment(seg) {
                    bail!(
                        "Security: writing inside reserved subtree '{}' is forbidden",
                        seg.to_string_lossy()
                    );
                }
                cursor.push(seg);
                depth += 1;
                if seen_missing {
                    missing_suffix.push(seg.to_os_string());
                    continue;
                }
                match std::fs::symlink_metadata(&cursor) {
                    Ok(meta) => {
                        if meta_is_symlink_or_reparse(&meta) {
                            bail!(
                                "Security: path component '{}' is a symlink or NTFS reparse point",
                                cursor.display()
                            );
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        seen_missing = true;
                        missing_suffix.push(seg.to_os_string());
                    }
                    Err(e) => {
                        return Err(e).with_context(|| {
                            format!("Failed to inspect metadata for '{}'", cursor.display())
                        });
                    }
                }
            }
            Component::Prefix(_) | Component::RootDir => {
                bail!(
                    "Security: unexpected absolute prefix in relative path '{}'",
                    rel.display()
                );
            }
        }
    }

    if depth == 0 {
        bail!(
            "Security: writable path '{}' resolves to workspace root directory",
            rel.display()
        );
    }

    // Canonicalize the deepest existing ancestor inside `root`, then append non-existing tail.
    let mut existing = cursor.clone();
    for _ in 0..missing_suffix.len() {
        existing.pop();
    }
    let mut final_path = strip_windows_verbatim(
        existing
            .canonicalize()
            .with_context(|| format!("Failed to canonicalize '{}'", existing.display()))?,
    );
    for seg in missing_suffix {
        final_path.push(seg);
    }
    Ok(final_path)
}

fn is_reserved_subtree_segment(seg: &std::ffi::OsStr) -> bool {
    let s = seg.to_string_lossy();
    s.eq_ignore_ascii_case(".git") || s.eq_ignore_ascii_case(".chronos")
}

fn strip_workspace_prefix(candidate: &Path, root: &Path) -> Option<PathBuf> {
    let root_comps: Vec<Component<'_>> = root.components().collect();
    let cand_comps: Vec<Component<'_>> = candidate.components().collect();
    if cand_comps.len() < root_comps.len() {
        return None;
    }
    for (rc, cc) in root_comps.iter().zip(cand_comps.iter()) {
        if !components_equal(*rc, *cc) {
            return None;
        }
    }
    let mut tail = PathBuf::new();
    for cc in &cand_comps[root_comps.len()..] {
        tail.push(cc.as_os_str());
    }
    Some(tail)
}

fn components_equal(a: Component<'_>, b: Component<'_>) -> bool {
    #[cfg(windows)]
    {
        a.as_os_str()
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.as_os_str().to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn is_strictly_inside_key(candidate_key: &str, root_key: &str) -> bool {
    if root_key.ends_with('/') {
        candidate_key.len() > root_key.len() && candidate_key.starts_with(root_key)
    } else {
        candidate_key.starts_with(root_key)
            && candidate_key.as_bytes().get(root_key.len()) == Some(&b'/')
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_validate_writable_rejects_hazards_and_allows_nested_new_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let root = normalize_workspace_root(dir.path());

        assert!(validate_writable_workspace_path(&root, Path::new("")).is_err());
        assert!(validate_writable_workspace_path(&root, Path::new("a\0b.rs")).is_err());
        assert!(validate_writable_workspace_path(&root, Path::new("foo.rs:stream")).is_err());
        assert!(validate_writable_workspace_path(&root, Path::new(".git/config")).is_err());
        assert!(validate_writable_workspace_path(&root, Path::new(".chronos/graph.db")).is_err());
        assert!(validate_writable_workspace_path(&root, Path::new("../outside.rs")).is_err());
        assert!(validate_writable_workspace_path(&root, &root).is_err());

        let allowed = validate_writable_workspace_path(&root, Path::new("src/new_dir/mod.rs")).unwrap();
        assert!(allowed.ends_with(Path::new("src").join("new_dir").join("mod.rs")));
        assert!(validate_writable_workspace_path(&root, Path::new(".github/ci.yml")).is_ok());
    }

    #[test]
    fn test_validate_writable_rejects_dangling_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = normalize_workspace_root(dir.path());
        let link = root.join("dangling.rs");
        let target = outside.path().join("nope.rs");

        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();

        #[cfg(windows)]
        if let Err(e) = std::os::windows::fs::symlink_file(&target, &link) {
            if e.raw_os_error() == Some(1314) {
                return;
            }
            panic!("unexpected symlink_file error: {e}");
        }

        assert!(validate_writable_workspace_path(&root, Path::new("dangling.rs")).is_err());
        assert!(validate_writable_workspace_path(&root, &link).is_err());
    }
}

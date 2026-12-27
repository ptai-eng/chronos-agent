//! # AtomicFileWriter — Line-Ending/BOM Preserving Transactional Disk Writer
//!
//! Provides safe, single-file and multi-file atomic writes for CHRONOS symbolic editing
//! and refactoring (`v1.8.0`):
//! - Preserves original UTF-8 BOM (`0xEF 0xBB 0xBF`), majority line endings (`CRLF` vs `LF`),
//!   and Unix file permission mode bits (`#[cfg(unix)]`)
//! - Enforces symlink and Windows NTFS reparse-point guards (`FILE_ATTRIBUTE_REPARSE_POINT`)
//!   via `std::fs::symlink_metadata` before staging or persisting
//! - Retries transient Windows file-lock errors (`5`/`32`/`33`) with bounded backoff for both
//!   `persist_with_retry` and `remove_file_with_retry`
//! - Multi-file transactions stage all temp files first, track `persisted` strictly after
//!   atomic rename succeeds, roll back only persisted files, and drop all unpersisted
//!   `NamedTempFile` handles before removing newly created directories in reverse depth order.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

#[cfg(windows)]
const WINDOWS_RETRY_BACKOFF_MS: [u64; 5] = [15, 30, 60, 120, 160];

/// Dominant line-ending convention of a source file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
}

/// Encoding and line-ending metadata captured from disk before editing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FileEncodingMetadata {
    pub line_ending: LineEnding,
    pub has_utf8_bom: bool,
}

impl FileEncodingMetadata {
    /// Detect UTF-8 BOM and majority CRLF/LF convention from raw disk bytes.
    pub fn detect(raw_bytes: &[u8]) -> Self {
        let has_utf8_bom = raw_bytes.starts_with(&UTF8_BOM);
        let body = if has_utf8_bom {
            &raw_bytes[UTF8_BOM.len()..]
        } else {
            raw_bytes
        };
        let mut crlf_count = 0usize;
        let mut bare_lf_count = 0usize;
        let mut prev = 0u8;
        for &b in body {
            if b == b'\n' {
                if prev == b'\r' {
                    crlf_count += 1;
                } else {
                    bare_lf_count += 1;
                }
            }
            prev = b;
        }
        let line_ending = if crlf_count > bare_lf_count {
            LineEnding::Crlf
        } else {
            LineEnding::Lf
        };
        Self {
            line_ending,
            has_utf8_bom,
        }
    }

    /// Detect metadata from an existing file on disk, defaulting to `Lf` + no BOM if absent.
    pub fn detect_from_path(path: &Path) -> Self {
        match std::fs::read(path) {
            Ok(bytes) => Self::detect(&bytes),
            Err(_) => Self::default(),
        }
    }

    /// Encode UTF-8 string content preserving original BOM and CRLF/LF line endings
    /// without duplicating `\r` or BOM bytes.
    pub fn encode_content(&self, content: &str) -> Vec<u8> {
        let without_bom = content.trim_start_matches('\u{FEFF}');
        let normalized_lf = without_bom.replace("\r\n", "\n");
        let body = match self.line_ending {
            LineEnding::Lf => normalized_lf,
            LineEnding::Crlf => normalized_lf.replace('\n', "\r\n"),
        };

        let mut out =
            Vec::with_capacity(body.len() + if self.has_utf8_bom { UTF8_BOM.len() } else { 0 });
        if self.has_utf8_bom {
            out.extend_from_slice(&UTF8_BOM);
        }
        out.extend_from_slice(body.as_bytes());
        out
    }
}

/// Inspect `Metadata` without following links to detect symlinks and Windows NTFS reparse points.
pub fn meta_is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink() || (meta.file_attributes() & 0x0400) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Check whether `path` itself (without following symlinks) is a symlink or NTFS reparse point.
/// Returns `Ok(false)` when `path` does not exist (`ErrorKind::NotFound`).
pub fn is_symlink_or_reparse_point(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta_is_symlink_or_reparse(&meta)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| {
            format!(
                "Failed to inspect symlink metadata for '{}'",
                path.display()
            )
        }),
    }
}

/// Canonical deduplication key for comparing and deduplicating file paths across platforms.
/// Strips Windows verbatim prefixes, converts separators to POSIX `/`, collapses redundant
/// slashes and `.` segments (preserving leading `//` for UNC paths), trims trailing `/`
/// (except root `/` or `C:/`), and lowercases on Windows.
pub fn canonical_dedup_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let unverbatim = if raw.len() >= 8 && raw[..8].eq_ignore_ascii_case(r"\\?\UNC\") {
        format!("//{}", &raw[8..])
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw.into_owned()
    };
    let posix = unverbatim.replace('\\', "/");
    let is_unc = posix.starts_with("//");
    let has_leading_slash = posix.starts_with('/');

    let mut segments: Vec<&str> = Vec::new();
    for seg in posix.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        segments.push(seg);
    }

    let mut normalized = if is_unc {
        format!("//{}", segments.join("/"))
    } else if has_leading_slash {
        format!("/{}", segments.join("/"))
    } else {
        segments.join("/")
    };

    if normalized.len() == 2 && normalized.as_bytes().get(1) == Some(&b':') && posix.contains('/') {
        normalized.push('/');
    }

    #[cfg(windows)]
    {
        normalized.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        normalized
    }
}

#[cfg(windows)]
fn is_retryable_windows_io_error(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

/// Atomically persist `tmp` over `target`, retrying transient Windows file-lock errors
/// (`ACCESS_DENIED`=5, `SHARING_VIOLATION`=32, `LOCK_VIOLATION`=33) with bounded backoff.
/// On non-Windows platforms performs a single `persist` attempt.
pub fn persist_with_retry(tmp: NamedTempFile, target: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        let mut current = tmp;
        for &delay_ms in &WINDOWS_RETRY_BACKOFF_MS {
            match current.persist(target) {
                Ok(_) => return Ok(()),
                Err(persist_err) => {
                    if is_retryable_windows_io_error(&persist_err.error) {
                        current = persist_err.file;
                        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                    } else {
                        return Err(anyhow::anyhow!(
                            "Failed atomic rename over '{}': {}",
                            target.display(),
                            persist_err.error
                        ));
                    }
                }
            }
        }
        current.persist(target).map(|_| ()).map_err(|e| {
            anyhow::anyhow!(
                "Failed atomic rename over '{}' after retries: {}",
                target.display(),
                e.error
            )
        })
    }
    #[cfg(not(windows))]
    {
        tmp.persist(target).map(|_| ()).map_err(|e| {
            anyhow::anyhow!(
                "Failed atomic rename over '{}': {}",
                target.display(),
                e.error
            )
        })
    }
}

/// Remove `path`, treating `NotFound` as success and retrying transient Windows file-lock
/// errors (`ACCESS_DENIED`=5, `SHARING_VIOLATION`=32, `LOCK_VIOLATION`=33) with bounded backoff.
/// On non-Windows platforms performs a single removal attempt.
pub fn remove_file_with_retry(path: &Path) -> Result<()> {
    #[cfg(windows)]
    {
        for &delay_ms in &WINDOWS_RETRY_BACKOFF_MS {
            match std::fs::remove_file(path) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) if is_retryable_windows_io_error(&e) => {
                    std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                }
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("Failed to remove file '{}'", path.display())
                    });
                }
            }
        }
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| {
                format!(
                    "Failed to remove file '{}' after retries",
                    path.display()
                )
            }),
        }
    }
    #[cfg(not(windows))]
    {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e)
                .with_context(|| format!("Failed to remove file '{}'", path.display())),
        }
    }
}

/// Create missing directories up to `parent`, recording every newly created directory in
/// creation order (shallowest first) while rejecting symlink/reparse ancestors.
pub fn create_missing_dirs_tracked(
    parent: &Path,
    created_dirs: &mut Vec<PathBuf>,
) -> Result<()> {
    if parent.as_os_str().is_empty() || parent == Path::new(".") {
        return Ok(());
    }
    let mut to_create: Vec<PathBuf> = Vec::new();
    let mut cursor = parent.to_path_buf();
    loop {
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta_is_symlink_or_reparse(&meta) {
                    bail!(
                        "Security: refusing to write through symlink or NTFS reparse point '{}'",
                        cursor.display()
                    );
                }
                if !meta.is_dir() {
                    bail!(
                        "Parent path '{}' exists and is not a directory",
                        cursor.display()
                    );
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                to_create.push(cursor.clone());
                if !cursor.pop() || cursor.as_os_str().is_empty() {
                    break;
                }
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to inspect directory '{}'", cursor.display())
                });
            }
        }
    }

    let mut tracked_keys: HashSet<String> = created_dirs
        .iter()
        .map(|d| canonical_dedup_key(d))
        .collect();
    for dir in to_create.into_iter().rev() {
        match std::fs::create_dir(&dir) {
            Ok(()) => {
                if tracked_keys.insert(canonical_dedup_key(&dir)) {
                    created_dirs.push(dir);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let meta = std::fs::symlink_metadata(&dir).with_context(|| {
                    format!("Failed to inspect existing directory '{}'", dir.display())
                })?;
                if meta_is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    bail!(
                        "Security: directory '{}' is a symlink/reparse point or non-directory",
                        dir.display()
                    );
                }
            }
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Failed to create parent directory '{}'", dir.display())
                });
            }
        }
    }
    Ok(())
}

/// Remove newly created directories in reverse component-depth order (deepest first).
/// Callers MUST drop all unpersisted `NamedTempFile` handles inside these directories first.
pub fn remove_created_dirs_reverse(created_dirs: &[PathBuf]) -> Vec<String> {
    let mut dirs: Vec<&PathBuf> = created_dirs.iter().collect();
    dirs.sort_by(|a, b| {
        b.components()
            .count()
            .cmp(&a.components().count())
            .then_with(|| b.as_os_str().len().cmp(&a.as_os_str().len()))
    });

    let mut errors = Vec::new();
    for dir in dirs {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("{}: {}", dir.display(), e)),
        }
    }
    errors
}

/// Write raw bytes into a synced `NamedTempFile` inside `parent`, preserving optional Unix mode.
pub fn stage_temp_file(parent: &Path, bytes: &[u8], unix_mode: Option<u32>) -> Result<NamedTempFile> {
    let mut tmp = NamedTempFile::new_in(parent).with_context(|| {
        format!("Failed to create temporary file in {}", parent.display())
    })?;
    tmp.write_all(bytes)
        .with_context(|| format!("Failed writing temporary bytes in {}", parent.display()))?;
    tmp.flush()
        .with_context(|| format!("Failed flushing temporary bytes in {}", parent.display()))?;
    apply_unix_mode(tmp.as_file(), unix_mode)?;
    tmp.as_file()
        .sync_all()
        .with_context(|| format!("Failed syncing temporary file in {}", parent.display()))?;
    Ok(tmp)
}

#[cfg(unix)]
fn capture_unix_mode(path: &Path) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.permissions().mode())
}

#[cfg(not(unix))]
fn capture_unix_mode(_path: &Path) -> Option<u32> {
    None
}

#[cfg(unix)]
fn apply_unix_mode(file: &std::fs::File, mode: Option<u32>) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(m) = mode {
        file.set_permissions(std::fs::Permissions::from_mode(m))
            .with_context(|| format!("Failed to preserve Unix file mode {:o}", m))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn apply_unix_mode(_file: &std::fs::File, _mode: Option<u32>) -> Result<()> {
    Ok(())
}

fn ensure_target_and_parent_not_symlink(path: &Path) -> Result<()> {
    if is_symlink_or_reparse_point(path)? {
        bail!(
            "Security: refusing to write to symlink or NTFS reparse point '{}'",
            path.display()
        );
    }
    let parent = parent_dir_of(path);
    if is_symlink_or_reparse_point(parent)? {
        bail!(
            "Security: refusing to write inside symlink or NTFS reparse point '{}'",
            parent.display()
        );
    }
    Ok(())
}

fn parent_dir_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

struct StagedWrite {
    path: PathBuf,
    tmp: Option<NamedTempFile>,
    backup: Option<Vec<u8>>,
    unix_mode: Option<u32>,
    persisted: bool,
}

/// Transactional atomic disk writer preserving original file encoding and line endings.
pub struct AtomicFileWriter;

impl AtomicFileWriter {
    /// Read a UTF-8 file from disk alongside its `FileEncodingMetadata`, stripping any leading BOM
    /// from the returned `String` so Tree-sitter and `TextEdit` see clean UTF-8 byte offsets.
    pub fn read_utf8_preserving_metadata(path: &Path) -> Result<(String, FileEncodingMetadata)> {
        let raw_bytes = std::fs::read(path)
            .with_context(|| format!("Failed to read file bytes: {}", path.display()))?;
        let meta = FileEncodingMetadata::detect(&raw_bytes);
        let body_bytes = if meta.has_utf8_bom {
            &raw_bytes[UTF8_BOM.len()..]
        } else {
            &raw_bytes[..]
        };
        let text = String::from_utf8(body_bytes.to_vec())
            .with_context(|| format!("File is not valid UTF-8: {}", path.display()))?;
        Ok((text, meta))
    }

    /// Atomically write `content` to `path`, auto-detecting existing BOM & CRLF/LF metadata on disk.
    pub fn write_atomic(path: &Path, content: &str) -> Result<()> {
        let meta = FileEncodingMetadata::detect_from_path(path);
        let encoded = meta.encode_content(content);
        Self::write_raw_atomic(path, &encoded)
    }

    /// Atomically write `content` using explicit `FileEncodingMetadata`.
    pub fn write_atomic_with_metadata(
        path: &Path,
        content: &str,
        meta: FileEncodingMetadata,
    ) -> Result<()> {
        let encoded = meta.encode_content(content);
        Self::write_raw_atomic(path, &encoded)
    }

    /// Write raw bytes via a temp file in the same directory + `sync_all` + atomic `persist_with_retry`,
    /// enforcing symlink/NTFS reparse guards and preserving Unix permission bits.
    pub fn write_raw_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
        Self::write_raw_atomic_with_mode(path, bytes, capture_unix_mode(path))
    }

    fn write_raw_atomic_with_mode(
        path: &Path,
        bytes: &[u8],
        unix_mode: Option<u32>,
    ) -> Result<()> {
        ensure_target_and_parent_not_symlink(path)?;
        let parent = parent_dir_of(path);
        let mut created_dirs = Vec::new();
        create_missing_dirs_tracked(parent, &mut created_dirs)?;

        let tmp = match stage_temp_file(parent, bytes, unix_mode) {
            Ok(t) => t,
            Err(e) => {
                let _ = remove_created_dirs_reverse(&created_dirs);
                return Err(e);
            }
        };

        if let Err(e) = persist_with_retry(tmp, path) {
            let _ = remove_created_dirs_reverse(&created_dirs);
            return Err(e);
        }
        Ok(())
    }

    /// Execute an all-or-nothing multi-file atomic write transaction.
    /// Rejects duplicate target paths (case-insensitively on Windows), guards against
    /// symlinks/NTFS reparse points, and rolls back only successfully persisted files.
    pub fn commit_transaction(writes: &[(PathBuf, String)]) -> Result<()> {
        Self::commit_transaction_with_hook(writes, |_| Ok(()))
    }

    /// Transaction core accepting a per-file post-write validation hook (used both internally
    /// and in rollback fault-injection unit tests).
    pub fn commit_transaction_with_hook<F>(
        writes: &[(PathBuf, String)],
        mut after_write_hook: F,
    ) -> Result<()>
    where
        F: FnMut(&Path) -> Result<()>,
    {
        if writes.is_empty() {
            return Ok(());
        }

        let mut seen = HashSet::new();
        let mut plans = Vec::with_capacity(writes.len());

        for (path, content) in writes {
            let key = canonical_dedup_key(path);
            if !seen.insert(key) {
                bail!(
                    "Duplicate target path in atomic transaction: {}",
                    path.display()
                );
            }
            ensure_target_and_parent_not_symlink(path)?;

            let (backup, unix_mode) = match std::fs::symlink_metadata(path) {
                Ok(meta) => {
                    if meta_is_symlink_or_reparse(&meta) {
                        bail!(
                            "Security: refusing to modify symlink or NTFS reparse point '{}'",
                            path.display()
                        );
                    }
                    if !meta.is_file() {
                        bail!("Target path '{}' is not a regular file", path.display());
                    }
                    let bytes = std::fs::read(path).with_context(|| {
                        format!("Failed to snapshot original file {}", path.display())
                    })?;
                    (Some(bytes), capture_unix_mode(path))
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, None),
                Err(e) => {
                    return Err(e).with_context(|| {
                        format!("Failed to inspect target file '{}'", path.display())
                    });
                }
            };

            let encoding = backup
                .as_deref()
                .map(FileEncodingMetadata::detect)
                .unwrap_or_default();
            let encoded = encoding.encode_content(content);
            plans.push((path.clone(), encoded, backup, unix_mode));
        }

        let mut created_dirs: Vec<PathBuf> = Vec::new();
        let mut staged: Vec<StagedWrite> = Vec::with_capacity(plans.len());

        for (path, encoded, backup, unix_mode) in plans {
            let parent = parent_dir_of(&path);
            let stage_res = create_missing_dirs_tracked(parent, &mut created_dirs)
                .and_then(|()| stage_temp_file(parent, &encoded, unix_mode));
            let tmp = match stage_res {
                Ok(t) => t,
                Err(err) => {
                    drop(staged);
                    let dir_errs = remove_created_dirs_reverse(&created_dirs);
                    if dir_errs.is_empty() {
                        return Err(err);
                    }
                    bail!(
                        "Failed staging atomic transaction at '{}' ({}); dir cleanup errors: {}",
                        path.display(),
                        err,
                        dir_errs.join("; ")
                    );
                }
            };
            staged.push(StagedWrite {
                path,
                tmp: Some(tmp),
                backup,
                unix_mode,
                persisted: false,
            });
        }

        for idx in 0..staged.len() {
            let tmp = staged[idx].tmp.take().expect("staged temp file present");
            let path = staged[idx].path.clone();
            let persist_res = persist_with_retry(tmp, &path);
            if persist_res.is_ok() {
                staged[idx].persisted = true;
            }
            let step_res = persist_res.and_then(|()| after_write_hook(&path));

            if let Err(err) = step_res {
                // Drop ALL unpersisted NamedTempFile handles BEFORE rollback dir cleanup.
                for item in &mut staged {
                    item.tmp.take();
                }
                let mut rollback_errors = Self::rollback(&staged);
                rollback_errors.extend(remove_created_dirs_reverse(&created_dirs));
                if rollback_errors.is_empty() {
                    return Err(err).with_context(|| {
                        format!(
                            "Atomic transaction aborted at '{}' (all modified files rolled back)",
                            path.display()
                        )
                    });
                }
                bail!(
                    "Atomic transaction failed at '{}' ({}); rollback errors: {}",
                    path.display(),
                    err,
                    rollback_errors.join("; ")
                );
            }
        }

        Ok(())
    }

    fn rollback(staged: &[StagedWrite]) -> Vec<String> {
        let mut errors = Vec::new();
        for entry in staged.iter().rev() {
            if !entry.persisted {
                continue;
            }
            match &entry.backup {
                Some(bytes) => {
                    if let Err(e) =
                        Self::write_raw_atomic_with_mode(&entry.path, bytes, entry.unix_mode)
                    {
                        errors.push(format!("{}: {}", entry.path.display(), e));
                    }
                }
                None => {
                    if let Err(e) = remove_file_with_retry(&entry.path) {
                        errors.push(format!("{}: {}", entry.path.display(), e));
                    }
                }
            }
        }
        errors
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_majority_line_ending_detection() {
        assert_eq!(FileEncodingMetadata::detect(b"a\r\nb\r\nc\n").line_ending, LineEnding::Crlf);
        assert_eq!(FileEncodingMetadata::detect(b"a\nb\nc\r\n").line_ending, LineEnding::Lf);
        assert_eq!(FileEncodingMetadata::detect(b"a\r\nb\n").line_ending, LineEnding::Lf);
        assert_eq!(FileEncodingMetadata::detect(b"").line_ending, LineEnding::Lf);
        let bom_crlf = [UTF8_BOM.as_slice(), b"a\r\nb\r\n"].concat();
        let meta = FileEncodingMetadata::detect(&bom_crlf);
        assert!(meta.has_utf8_bom);
        assert_eq!(meta.line_ending, LineEnding::Crlf);
    }

    #[test]
    fn test_atomic_writer_preserves_crlf_and_bom_and_rolls_back_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let file_a = dir.path().join("alpha.rs");
        let file_b = dir.path().join("beta.rs");
        let nested_new_dir = dir.path().join("new_sub").join("deep");
        let file_c = nested_new_dir.join("gamma.rs");

        let mut raw_a = UTF8_BOM.to_vec();
        raw_a.extend_from_slice(b"fn alpha() {\r\n    let x = 1;\r\n}\r\n");
        std::fs::write(&file_a, &raw_a).unwrap();

        let raw_b = b"fn beta() {\n    let y = 2;\n}\n";
        std::fs::write(&file_b, raw_b).unwrap();

        AtomicFileWriter::write_atomic(&file_a, "fn alpha() {\n    let x = 99;\n}\n").unwrap();
        let disk_a = std::fs::read(&file_a).unwrap();
        assert!(disk_a.starts_with(&UTF8_BOM));
        assert!(disk_a.windows(2).any(|w| w == b"\r\n"));
        assert!(!disk_a.windows(3).any(|w| w == b"\r\r\n"));
        let expected_a = disk_a.clone();

        let tx = vec![
            (file_a.clone(), "fn alpha() { 123 }\n".to_string()),
            (file_c.clone(), "fn gamma() { 789 }\n".to_string()),
            (file_b.clone(), "fn beta() { 456 }\n".to_string()),
        ];
        let err = AtomicFileWriter::commit_transaction_with_hook(&tx, |p| {
            if p == file_b {
                anyhow::bail!("simulated failure on third file");
            }
            Ok(())
        });
        assert!(err.is_err());

        assert_eq!(std::fs::read(&file_a).unwrap(), expected_a);
        assert_eq!(std::fs::read(&file_b).unwrap(), raw_b);
        assert!(!file_c.exists());
        assert!(!dir.path().join("new_sub").exists(), "created dirs must be removed on rollback");
    }

    #[test]
    fn test_canonical_dedup_key_normalizes_separators_and_verbatim() {
        let a = Path::new(r"\\?\C:\Repo\src\Foo.rs");
        let b = Path::new("c:/repo/./src//foo.rs");
        #[cfg(windows)]
        assert_eq!(canonical_dedup_key(a), canonical_dedup_key(b));
        #[cfg(not(windows))]
        {
            assert_eq!(canonical_dedup_key(Path::new("/a/./b//c.rs")), "/a/b/c.rs");
            assert_ne!(canonical_dedup_key(a), canonical_dedup_key(b));
        }
        assert_eq!(
            canonical_dedup_key(Path::new(r"\\?\UNC\srv\share\a.rs")),
            "//srv/share/a.rs"
        );
    }

    #[cfg(unix)]
    #[test]
    fn test_atomic_writer_preserves_unix_mode_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("run.sh");
        std::fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o751)).unwrap();

        AtomicFileWriter::write_atomic(&script, "#!/bin/sh\necho bye\n").unwrap();
        let mode = std::fs::symlink_metadata(&script).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o751);
    }

    #[test]
    fn test_commit_rejects_duplicate_paths_and_leaves_unpersisted_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("dup.rs");
        std::fs::write(&target, "fn x() {}\n").unwrap();

        let alt = if cfg!(windows) {
            dir.path().join("DUP.RS")
        } else {
            dir.path().join("./dup.rs")
        };
        let tx = vec![
            (target.clone(), "fn x() { 1 }\n".to_string()),
            (alt, "fn x() { 2 }\n".to_string()),
        ];
        assert!(AtomicFileWriter::commit_transaction(&tx).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "fn x() {}\n");
    }

    #[test]
    fn test_rollback_skips_unpersisted_file_when_persist_fails() {
        let dir = tempfile::tempdir().unwrap();
        let file_a = dir.path().join("a.rs");
        let file_b = dir.path().join("b.rs");
        let blocker_marker = file_b.join("keep.txt");
        std::fs::write(&file_a, "fn a() {}\n").unwrap();

        let tx = vec![
            (file_a.clone(), "fn a() { 1 }\n".to_string()),
            (file_b.clone(), "fn b() { 2 }\n".to_string()),
        ];
        // Turn file_b into a non-empty directory after file_a persists so persist(file_b) fails.
        let err = AtomicFileWriter::commit_transaction_with_hook(&tx, |p| {
            if p == file_a {
                std::fs::create_dir(&file_b)?;
                std::fs::write(&blocker_marker, "untouched")?;
            }
            Ok(())
        });
        assert!(err.is_err());
        assert_eq!(std::fs::read_to_string(&file_a).unwrap(), "fn a() {}\n");
        assert_eq!(std::fs::read_to_string(&blocker_marker).unwrap(), "untouched");
    }
}

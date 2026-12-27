//! Legacy `.chronos/graph.kuzu*` migration, corruption recovery, and Windows/POSIX
//! symlink + NTFS junction containment hardening.

use super::{StoreError, GRAPH_SCHEMA_VERSION};
use crate::session::strip_windows_verbatim;
use rusqlite::{Connection, OpenFlags};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use tracing::warn;

/// The ONLY 4 legacy KuzuDB artifact names eligible for cleanup inside `.chronos/`.
/// Unrelated user files in `.chronos/` are strictly untouched.
pub const LEGACY_KUZU_ARTIFACTS: &[&str] = &[
    "graph.kuzu",
    "graph.kuzu.wal",
    "graph.kuzu.lock",
    "graph.kuzu.shadow",
];

const SQLITE_HEADER_MAGIC: &[u8; 16] = b"SQLite format 3\0";

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Diagnostic report returned when preparing `.chronos/graph.db`.
#[derive(Debug, Clone, Default)]
pub struct MigrationReport {
    pub cleaned_legacy_artifacts: Vec<String>,
    pub rebuilt_corrupt_db: bool,
    pub needs_full_reindex: bool,
    pub warnings: Vec<String>,
}

/// Returns `true` if `path` exists and is a symlink or (on Windows) an NTFS reparse point/junction.
pub fn is_symlink_or_reparse_point(path: &Path) -> Result<bool, StoreError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(StoreError::Io(e)),
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        Ok(meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0)
    }
    #[cfg(not(windows))]
    {
        Ok(meta.file_type().is_symlink())
    }
}

/// Validate that `<workspace_root>/.chronos` (and any existing SQLite DB files inside it)
/// are NOT symlinks/NTFS junctions and remain canonically contained within `workspace_root`.
pub fn validate_chronos_dir(workspace_root: &Path) -> Result<PathBuf, StoreError> {
    let canonical_root = strip_windows_verbatim(
        workspace_root
            .canonicalize()
            .unwrap_or_else(|_| workspace_root.to_path_buf()),
    );
    let chronos_dir = canonical_root.join(".chronos");

    if is_symlink_or_reparse_point(&chronos_dir)? {
        return Err(StoreError::UnsafePath(format!(
            "Refusing to access symlink or NTFS junction at '{}'",
            chronos_dir.display()
        )));
    }

    if chronos_dir.exists() {
        let meta = std::fs::symlink_metadata(&chronos_dir)?;
        if !meta.is_dir() {
            return Err(StoreError::UnsafePath(format!(
                "'.chronos' exists but is not a directory: '{}'",
                chronos_dir.display()
            )));
        }
        let canonical_dir = strip_windows_verbatim(chronos_dir.canonicalize()?);
        if !canonical_dir.starts_with(&canonical_root) {
            return Err(StoreError::UnsafePath(format!(
                "'.chronos' canonical path '{}' escapes workspace root '{}'",
                canonical_dir.display(),
                canonical_root.display()
            )));
        }

        for name in ["graph.db", "graph.db-wal", "graph.db-shm"] {
            let candidate = canonical_dir.join(name);
            if is_symlink_or_reparse_point(&candidate)? {
                return Err(StoreError::UnsafePath(format!(
                    "Refusing to access symlink or NTFS junction at '{}'",
                    candidate.display()
                )));
            }
        }
    }

    Ok(chronos_dir)
}

/// Prepare `<workspace_root>/.chronos/graph.db`, safely migrating legacy `graph.kuzu*`
/// files in writable mode and strictly performing ZERO disk mutations in `readonly` mode.
pub fn prepare_sqlite_storage(
    workspace_root: &Path,
    readonly: bool,
) -> Result<(PathBuf, MigrationReport), StoreError> {
    let chronos_dir = validate_chronos_dir(workspace_root)?;
    let db_path = chronos_dir.join("graph.db");
    let mut report = MigrationReport::default();

    if readonly {
        if !db_path.exists() {
            report.needs_full_reindex = true;
            return Ok((db_path, report));
        }
        validate_existing_sqlite_file(&db_path)?;
        return Ok((db_path, report));
    }

    // Writable mode: create `.chronos` if absent, then re-verify containment.
    if !chronos_dir.exists() {
        std::fs::create_dir_all(&chronos_dir)?;
        validate_chronos_dir(workspace_root)?;
    }

    // Clean ONLY the 4 exact legacy KuzuDB artifacts; never touch unrelated user files.
    for artifact_name in LEGACY_KUZU_ARTIFACTS {
        let artifact_path = chronos_dir.join(artifact_name);
        if !artifact_path.exists() && std::fs::symlink_metadata(&artifact_path).is_err() {
            continue;
        }
        if is_symlink_or_reparse_point(&artifact_path)? {
            let msg = format!(
                "Skipped legacy artifact '{}' because it is a symlink or NTFS junction",
                artifact_path.display()
            );
            warn!("{msg}");
            report.warnings.push(msg);
            continue;
        }
        match remove_legacy_artifact_safely(&chronos_dir, &artifact_path, artifact_name) {
            Ok(true) => report
                .cleaned_legacy_artifacts
                .push((*artifact_name).to_string()),
            Ok(false) => {}
            Err(msg) => {
                warn!("{msg}");
                report.warnings.push(msg);
            }
        }
    }

    // Verify existing `graph.db` or rebuild cleanly if corrupt / mismatched user_version.
    if db_path.exists() {
        match validate_existing_sqlite_file(&db_path) {
            Ok(()) => {}
            Err(reason) => {
                let msg = format!(
                    "Rebuilding '{}' due to incompatible or corrupt state: {reason}",
                    db_path.display()
                );
                warn!("{msg}");
                report.warnings.push(msg);
                remove_sqlite_triplet_safely(&chronos_dir)?;
                report.rebuilt_corrupt_db = true;
                report.needs_full_reindex = true;
            }
        }
    } else {
        report.needs_full_reindex = true;
    }

    Ok((db_path, report))
}

fn validate_existing_sqlite_file(db_path: &Path) -> Result<(), StoreError> {
    let meta = std::fs::symlink_metadata(db_path)?;
    if !meta.is_file() {
        return Err(StoreError::CorruptDatabase(format!(
            "'{}' is not a regular file",
            db_path.display()
        )));
    }
    if meta.len() < SQLITE_HEADER_MAGIC.len() as u64 {
        return Err(StoreError::CorruptDatabase(format!(
            "'{}' is truncated ({} bytes)",
            db_path.display(),
            meta.len()
        )));
    }
    let mut magic = [0u8; 16];
    let mut f = File::open(db_path)?;
    f.read_exact(&mut magic)?;
    if &magic != SQLITE_HEADER_MAGIC {
        return Err(StoreError::CorruptDatabase(format!(
            "'{}' does not have a valid SQLite 3 file header",
            db_path.display()
        )));
    }

    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.execute_batch("PRAGMA busy_timeout = 5000; PRAGMA query_only = ON;");
    let version: u32 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != GRAPH_SCHEMA_VERSION {
        return Err(StoreError::SchemaVersionMismatch {
            found: version,
            expected: GRAPH_SCHEMA_VERSION,
        });
    }
    let qc: String = conn.pragma_query_value(None, "quick_check", |row| row.get(0))?;
    if !qc.eq_ignore_ascii_case("ok") {
        return Err(StoreError::CorruptDatabase(format!(
            "PRAGMA quick_check failed: {qc}"
        )));
    }
    Ok(())
}

fn remove_legacy_artifact_safely(
    chronos_dir: &Path,
    artifact_path: &Path,
    artifact_name: &str,
) -> Result<bool, String> {
    let meta = match std::fs::symlink_metadata(artifact_path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("Failed to stat '{artifact_name}': {e}")),
    };

    // Best-effort atomic rename to a temporary sibling first so concurrent v1.x readers
    // holding a sharing lock fail cleanly without leaving half-deleted state.
    let tmp_name = format!(".chronos-cleanup-{}-{artifact_name}", std::process::id());
    let tmp_path = chronos_dir.join(tmp_name);
    let target_to_delete = match std::fs::rename(artifact_path, &tmp_path) {
        Ok(()) => tmp_path,
        Err(e) if is_sharing_or_busy_error(&e) => {
            return Err(format!(
                "Legacy artifact '{artifact_name}' is locked by another process ({e}); skipping cleanup"
            ));
        }
        Err(_) => artifact_path.to_path_buf(),
    };

    let remove_res = if meta.is_dir() {
        std::fs::remove_dir_all(&target_to_delete)
    } else {
        std::fs::remove_file(&target_to_delete)
    };

    match remove_res {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) if is_sharing_or_busy_error(&e) => Err(format!(
            "Legacy artifact '{artifact_name}' could not be deleted while locked ({e})"
        )),
        Err(e) => Err(format!("Failed to remove legacy artifact '{artifact_name}': {e}")),
    }
}

fn remove_sqlite_triplet_safely(chronos_dir: &Path) -> Result<(), StoreError> {
    for name in ["graph.db", "graph.db-wal", "graph.db-shm"] {
        let path = chronos_dir.join(name);
        if is_symlink_or_reparse_point(&path)? {
            return Err(StoreError::UnsafePath(format!(
                "Refusing to remove symlink/junction '{}'",
                path.display()
            )));
        }
        if path.exists() {
            let meta = std::fs::symlink_metadata(&path)?;
            if meta.is_dir() {
                std::fs::remove_dir_all(&path)?;
            } else {
                std::fs::remove_file(&path)?;
            }
        }
    }
    Ok(())
}

fn is_sharing_or_busy_error(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    matches!(e.raw_os_error(), Some(32) | Some(33) | Some(5))
}

//! # Secure `chronos.toml` Filesystem Loader & Containment Checks
//!
//! Enforces non-symlink/reparse validation (including intermediate components),
//! canonical workspace containment, regular-file check, and bounded `<= 256 KiB` read.

use std::io::Read;
use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::ast::atomic_writer::meta_is_symlink_or_reparse;
use crate::graph::schema::normalize_graph_path;

use super::config::{parse_and_compile_toml, LoadedPolicy, DEFAULT_POLICY_FILENAME, MAX_POLICY_BYTES};

/// Load and validate `<workspace_root>/chronos.toml` or an explicit `--config <path>`.
///
/// - Missing default `chronos.toml` returns `Ok(LoadedPolicy::none())` (`policy_loaded: false`).
/// - Missing explicit `explicit_config`, symlink/reparse point, outside-workspace path,
///   oversized file (`> 256 KiB`), malformed TOML, or invalid policy rules return `Err`.
pub fn load_policy(workspace_root: &Path, explicit_config: Option<&Path>) -> Result<LoadedPolicy> {
    let candidate = match explicit_config {
        Some(p) if p.is_absolute() => p.to_path_buf(),
        Some(p) => workspace_root.join(p),
        None => workspace_root.join(DEFAULT_POLICY_FILENAME),
    };
    let is_explicit = explicit_config.is_some();

    let meta = match std::fs::symlink_metadata(&candidate) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !is_explicit => {
            return Ok(LoadedPolicy::none());
        }
        Err(e) => {
            return Err(e).with_context(|| {
                format!("Failed to inspect policy config '{}'", candidate.display())
            });
        }
    };

    if meta_is_symlink_or_reparse(&meta) {
        bail!(
            "Security: policy config '{}' must not be a symlink or NTFS reparse point",
            candidate.display()
        );
    }
    if !meta.is_file() {
        bail!(
            "Policy config '{}' must be a regular file",
            candidate.display()
        );
    }

    let canon_root = workspace_root
        .canonicalize()
        .with_context(|| format!("Failed to canonicalize workspace '{}'", workspace_root.display()))?;
    verify_no_intermediate_symlink(workspace_root, &candidate)?;
    let canon_file = candidate
        .canonicalize()
        .with_context(|| format!("Failed to canonicalize policy config '{}'", candidate.display()))?;
    verify_contained_in_workspace(&canon_root, &canon_file)?;

    if meta.len() > MAX_POLICY_BYTES {
        bail!(
            "Policy config '{}' exceeds {} byte limit ({} bytes)",
            candidate.display(),
            MAX_POLICY_BYTES,
            meta.len()
        );
    }

    let file = std::fs::File::open(&canon_file)
        .with_context(|| format!("Failed to open policy config '{}'", canon_file.display()))?;
    let mut bytes = Vec::with_capacity(meta.len().min(MAX_POLICY_BYTES) as usize);
    file.take(MAX_POLICY_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("Failed to read policy config '{}'", canon_file.display()))?;
    if bytes.len() as u64 > MAX_POLICY_BYTES {
        bail!(
            "Policy config '{}' grew past {} byte limit during read",
            candidate.display(),
            MAX_POLICY_BYTES
        );
    }

    let text = std::str::from_utf8(&bytes)
        .with_context(|| format!("Policy config '{}' is not valid UTF-8", candidate.display()))?;
    let compiled = parse_and_compile_toml(text)
        .with_context(|| format!("Invalid policy config '{}'", candidate.display()))?;

    Ok(LoadedPolicy {
        policy_loaded: true,
        path: Some(canon_file),
        compiled: Some(compiled),
    })
}

/// Load a policy from an explicit path inside `workspace_root`.
pub fn load_policy_from_path(workspace_root: &Path, config_path: &Path) -> Result<LoadedPolicy> {
    load_policy(workspace_root, Some(config_path))
}

fn verify_contained_in_workspace(canon_root: &Path, canon_file: &Path) -> Result<()> {
    let root_norm = normalize_graph_path(canon_root, None);
    let file_norm = normalize_graph_path(canon_file, None);
    let root_trimmed = root_norm.trim_end_matches('/');
    let prefix_ok = if cfg!(windows) {
        file_norm.len() > root_trimmed.len()
            && file_norm
                .get(..root_trimmed.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(root_trimmed))
            && file_norm.as_bytes().get(root_trimmed.len()) == Some(&b'/')
    } else {
        file_norm.len() > root_trimmed.len()
            && file_norm.starts_with(root_trimmed)
            && file_norm.as_bytes().get(root_trimmed.len()) == Some(&b'/')
    };
    if !prefix_ok {
        bail!(
            "Security: policy config '{}' escapes workspace root '{}'",
            canon_file.display(),
            canon_root.display()
        );
    }
    Ok(())
}

fn verify_no_intermediate_symlink(workspace_root: &Path, candidate: &Path) -> Result<()> {
    let Ok(rel) = candidate.strip_prefix(workspace_root) else {
        return Ok(());
    };
    let mut cursor = workspace_root.to_path_buf();
    for comp in rel.components() {
        cursor.push(comp);
        let meta = std::fs::symlink_metadata(&cursor).with_context(|| {
            format!("Failed to inspect policy path component '{}'", cursor.display())
        })?;
        if meta_is_symlink_or_reparse(&meta) {
            bail!(
                "Security: policy path component '{}' is a symlink or NTFS reparse point",
                cursor.display()
            );
        }
    }
    Ok(())
}

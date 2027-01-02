//! # Hardened Mutation Sandbox — Tempdir Isolation & Safe Dependency Linking
//!
//! Creates an isolated project copy in a temporary directory while:
//! - Skipping `.git`, `.chronos`, `target`, `.next`, `dist`, `build`, `__pycache__`,
//!   `.pytest_cache`, and `.mypy_cache`.
//! - Linking `node_modules`, `.venv`, and `venv` at ANY depth (monorepo-safe), tracking
//!   all created links in `linked_dep_dirs` and detaching ALL on `Drop` before `TempDir` removal.
//! - Applying the deterministic dependency-linking policy:
//!   - Unix: `std::os::unix::fs::symlink` -> copy if `<= 32 MiB` -> `Err` (`RunnerError`)
//!   - Windows: `std::os::windows::fs::symlink_dir` -> validated `cmd /D /C mklink /J`
//!     -> copy if `<= 32 MiB` -> `Err` (`RunnerError`)
//! - Resolving shared `CARGO_TARGET_DIR = <workspace_root>/.chronos/mutant-target`
//!   (validated non-symlink inside `.chronos`; caller falls back to `<sandbox>/target`).

use crate::ast::atomic_writer::{is_symlink_or_reparse_point, meta_is_symlink_or_reparse};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// Maximum fallback copy size when symlink/junction creation is unavailable (`32 MiB`).
pub const MAX_FALLBACK_COPY_BYTES: u64 = 32 * 1024 * 1024;

pub(crate) const SKIP_DIRS: &[&str] = &[
    ".git",
    ".chronos",
    "target",
    ".next",
    "dist",
    "build",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
];

pub(crate) const DEP_DIRS: &[&str] = &["node_modules", ".venv", "venv"];

/// An isolated sandbox directory with tracked monorepo dependency links.
/// Automatically detaches all links before removing the temporary directory on `Drop`.
pub struct MutantSandbox {
    /// Temporary directory (auto-deleted on drop AFTER `linked_dep_dirs` are detached).
    _dir: TempDir,
    /// Path to the primary mutated source file inside the sandbox.
    pub source_file: PathBuf,
    /// Working directory for test execution (sandbox root).
    pub working_dir: PathBuf,
    /// Test file paths mapped into the sandbox.
    pub test_files: Vec<String>,
    /// All linked dependency directories (`node_modules`, `.venv`, `venv`) at any depth.
    pub linked_dep_dirs: Vec<PathBuf>,
}

impl MutantSandbox {
    /// Create a new sandbox with a single mutated file overlay.
    pub fn create(
        mutated_content: &str,
        original_source: &Path,
        working_dir: &Path,
        test_files: &[&str],
    ) -> Result<Self> {
        let overlays = vec![(original_source.to_path_buf(), mutated_content.to_string())];
        Self::create_multi(&overlays, working_dir, test_files)
    }

    /// Create a single sandbox containing multiple overlaid source files (e.g., all changed files'
    /// Super-Mutant waves in `chronos mutate --changed`).
    pub fn create_multi(
        overlays: &[(PathBuf, String)],
        working_dir: &Path,
        test_files: &[&str],
    ) -> Result<Self> {
        let dir = tempfile::tempdir().context("Failed to create temp sandbox directory")?;
        let canon_ws = std::fs::canonicalize(working_dir)
            .with_context(|| format!("Failed to canonicalize workspace root {:?}", working_dir))?;
        let canon_sb = std::fs::canonicalize(dir.path())
            .with_context(|| format!("Failed to canonicalize sandbox dir {:?}", dir.path()))?;

        let mut linked_dep_dirs = Vec::new();
        if let Err(err) = copy_dir_all(
            working_dir,
            dir.path(),
            &canon_ws,
            &canon_sb,
            &mut linked_dep_dirs,
        ) {
            // Ensure partial links are detached before `dir` drops on error.
            detach_linked_dirs(&mut linked_dep_dirs);
            return Err(err).context("Failed to copy project into sandbox");
        }

        let mut primary_source = dir.path().to_path_buf();
        for (idx, (original_source, content)) in overlays.iter().enumerate() {
            let relative = match original_source.strip_prefix(working_dir) {
                Ok(rel) => rel.to_path_buf(),
                Err(_) => std::fs::canonicalize(original_source)
                    .ok()
                    .and_then(|c| c.strip_prefix(&canon_ws).ok().map(PathBuf::from))
                    .with_context(|| {
                        format!(
                            "Source file {:?} is not inside working_dir {:?}",
                            original_source, working_dir
                        )
                    })?,
            };

            let sandbox_source = dir.path().join(&relative);
            if let Some(parent) = sandbox_source.parent() {
                if let Err(e) = std::fs::create_dir_all(parent) {
                    detach_linked_dirs(&mut linked_dep_dirs);
                    return Err(e.into());
                }
            }
            if let Err(e) = std::fs::write(&sandbox_source, content) {
                detach_linked_dirs(&mut linked_dep_dirs);
                return Err(e).context("Failed to write mutated source into sandbox");
            }
            if idx == 0 {
                primary_source = sandbox_source;
            }
        }

        let sandbox_tests: Vec<String> = test_files
            .iter()
            .map(|t| remap_path_into_sandbox(t, working_dir, &canon_ws, dir.path()))
            .collect();

        Ok(Self {
            working_dir: dir.path().to_path_buf(),
            source_file: primary_source,
            test_files: sandbox_tests,
            linked_dep_dirs,
            _dir: dir,
        })
    }

    /// Overwrite a single file inside an already-created sandbox (used during compile-error bisection).
    pub fn write_overlay(&self, rel_path: &Path, content: &str) -> Result<()> {
        let dst = self.working_dir.join(rel_path);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&dst, content).with_context(|| format!("Failed to write overlay {:?}", dst))
    }
}

impl Drop for MutantSandbox {
    fn drop(&mut self) {
        detach_linked_dirs(&mut self.linked_dep_dirs);
    }
}

fn detach_linked_dirs(linked: &mut Vec<PathBuf>) {
    while let Some(p) = linked.pop() {
        if p.symlink_metadata().is_ok() {
            let _ = std::fs::remove_dir(&p).or_else(|_| std::fs::remove_file(&p));
        }
    }
}

fn remap_path_into_sandbox(raw: &str, ws: &Path, canon_ws: &Path, sb_root: &Path) -> String {
    let tp = Path::new(raw);
    if !tp.is_absolute() {
        return sb_root.join(tp).to_string_lossy().to_string();
    }
    if let Ok(rel) = tp.strip_prefix(ws) {
        return sb_root.join(rel).to_string_lossy().to_string();
    }
    if let Ok(canon_tp) = std::fs::canonicalize(tp) {
        if let Ok(rel) = canon_tp.strip_prefix(canon_ws) {
            return sb_root.join(rel).to_string_lossy().to_string();
        }
    }
    raw.to_string()
}

/// Strip Windows verbatim `\\?\` prefix for display and `mklink /J` compatibility.
pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

/// Validate a junction path against containment inside `allowed_root` and shell metacharacters.
///
/// Rejects NUL, `\r`, `\n`, and `&|<>^%"!;` so `cmd /D /C mklink /J` cannot suffer command injection.
pub fn validate_safe_junction_path(path: &Path, allowed_root: &Path) -> Result<PathBuf> {
    let canon_root = std::fs::canonicalize(allowed_root)
        .with_context(|| format!("Cannot canonicalize allowed root {:?}", allowed_root))?;

    // Destination may not exist yet; canonicalize its parent and re-join the leaf name.
    let canon_path = if path.exists() {
        std::fs::canonicalize(path)
            .with_context(|| format!("Cannot canonicalize junction path {:?}", path))?
    } else {
        let parent = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Junction path {:?} has no parent", path))?;
        let leaf = path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("Junction path {:?} has no file name", path))?;
        std::fs::canonicalize(parent)
            .with_context(|| format!("Cannot canonicalize parent of junction path {:?}", path))?
            .join(leaf)
    };

    if !canon_path.starts_with(&canon_root) {
        bail!(
            "Junction path {:?} escapes allowed root {:?}",
            canon_path,
            canon_root
        );
    }

    let cleaned = strip_verbatim_prefix(canon_path);
    let s = cleaned
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Junction path {:?} is not valid UTF-8", cleaned))?;
    if s.chars()
        .any(|c| matches!(c, '\0' | '\r' | '\n' | '&' | '|' | '<' | '>' | '^' | '%' | '"' | '!' | ';'))
    {
        bail!("Junction path '{s}' contains disallowed control or shell metacharacters");
    }
    Ok(cleaned)
}

/// Resolve the shared Rust `CARGO_TARGET_DIR = <workspace_root>/.chronos/mutant-target`.
///
/// Returns `(Some(target_dir), cold_cache_warmup)` when writable and non-symlinked inside
/// `.chronos`; returns `(None, true)` when `readonly` or symlink/permission checks fail
/// (caller should fall back to `<sandbox>/target`).
pub fn resolve_shared_cargo_target_dir(
    workspace_root: &Path,
    readonly: bool,
) -> (Option<PathBuf>, bool) {
    if readonly {
        return (None, true);
    }
    let Ok(canon_ws) = std::fs::canonicalize(workspace_root) else {
        return (None, true);
    };
    let chronos_dir = workspace_root.join(".chronos");
    if chronos_dir.exists() {
        if is_symlink_or_reparse_point(&chronos_dir).unwrap_or(true) {
            return (None, true);
        }
        let Ok(canon_chronos) = std::fs::canonicalize(&chronos_dir) else {
            return (None, true);
        };
        if !canon_chronos.starts_with(&canon_ws) {
            return (None, true);
        }
    } else if std::fs::create_dir_all(&chronos_dir).is_err() {
        return (None, true);
    }

    let target_dir = chronos_dir.join("mutant-target");
    if target_dir.exists() {
        if is_symlink_or_reparse_point(&target_dir).unwrap_or(true) {
            return (None, true);
        }
        let Ok(canon_target) = std::fs::canonicalize(&target_dir) else {
            return (None, true);
        };
        if !canon_target.starts_with(&canon_ws) {
            return (None, true);
        }
    } else if std::fs::create_dir_all(&target_dir).is_err() {
        return (None, true);
    }

    let cold_cache_warmup = is_target_dir_cold(&target_dir);
    (Some(strip_verbatim_prefix(target_dir)), cold_cache_warmup)
}

fn dir_has_entry(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

fn is_target_dir_cold(target_dir: &Path) -> bool {
    let debug_dir = target_dir.join("debug");
    // Support both legacy Cargo (< 1.100: `debug/deps`) and Cargo >= 1.100
    // unit-based layout (`debug/build/<pkg>/<unit-hash>`).
    !dir_has_entry(&debug_dir.join("deps")) && !dir_has_entry(&debug_dir.join("build"))
}

fn dir_size_capped(dir: &Path, limit: u64) -> Result<u64> {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        for entry in std::fs::read_dir(&cur)? {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_symlink() {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path)?;
            if meta_is_symlink_or_reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
                if total > limit {
                    return Ok(total);
                }
            }
        }
    }
    Ok(total)
}

fn copy_plain_dir_all(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let ft = entry.file_type()?;
        if ft.is_dir() {
            copy_plain_dir_all(&src_path, &dst_path)?;
        } else if ft.is_file() {
            std::fs::copy(&src_path, &dst_path)
                .with_context(|| format!("Failed to copy {:?} -> {:?}", src_path, dst_path))?;
        }
    }
    Ok(())
}

fn fallback_copy_if_small(src: &Path, dst: &Path, reason: &str) -> Result<bool> {
    let size = dir_size_capped(src, MAX_FALLBACK_COPY_BYTES)
        .with_context(|| format!("Failed to measure dependency dir {:?} after {reason}", src))?;
    if size <= MAX_FALLBACK_COPY_BYTES {
        copy_plain_dir_all(src, dst)
            .with_context(|| format!("Fallback copy failed for {:?} -> {:?}", src, dst))?;
        Ok(false)
    } else {
        bail!(
            "Unable to link dependency dir {:?} ({reason}) and size exceeds {} MiB copy limit",
            src,
            MAX_FALLBACK_COPY_BYTES / (1024 * 1024)
        );
    }
}

/// Link a heavy dependency directory (`node_modules`, `.venv`, `venv`).
/// Returns `Ok(true)` if a symlink/junction was created (must be detached on `Drop`),
/// or `Ok(false)` if a bounded fallback copy (`<= 32 MiB`) was performed.
fn link_dependency_dir(
    src: &Path,
    dst: &Path,
    canon_ws_root: &Path,
    canon_sb_root: &Path,
) -> Result<bool> {
    #[cfg(unix)]
    {
        match std::os::unix::fs::symlink(src, dst) {
            Ok(()) => Ok(true),
            Err(e) => {
                let _ = (canon_ws_root, canon_sb_root);
                fallback_copy_if_small(src, dst, &format!("unix symlink failed: {e}"))
            }
        }
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_dir(src, dst).is_ok() {
            return Ok(true);
        }
        let safe_src = match validate_safe_junction_path(src, canon_ws_root) {
            Ok(p) => p,
            Err(e) => return fallback_copy_if_small(src, dst, &format!("unsafe src junction: {e}")),
        };
        let safe_dst = match validate_safe_junction_path(dst, canon_sb_root) {
            Ok(p) => p,
            Err(e) => return fallback_copy_if_small(src, dst, &format!("unsafe dst junction: {e}")),
        };
        let status = std::process::Command::new("cmd")
            .args([
                "/D",
                "/C",
                "mklink",
                "/J",
                &safe_dst.to_string_lossy(),
                &safe_src.to_string_lossy(),
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        match status {
            Ok(st) if st.success() => Ok(true),
            Ok(st) => fallback_copy_if_small(src, dst, &format!("mklink /J exited {st}")),
            Err(e) => fallback_copy_if_small(src, dst, &format!("mklink /J spawn failed: {e}")),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (canon_ws_root, canon_sb_root);
        fallback_copy_if_small(src, dst, "symlinks unsupported on platform")
    }
}

fn copy_dir_all(
    src: &Path,
    dst: &Path,
    canon_ws_root: &Path,
    canon_sb_root: &Path,
    linked_dep_dirs: &mut Vec<PathBuf>,
) -> Result<()> {
    std::fs::create_dir_all(dst)?;

    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let src_path = entry.path();
        let dst_path = dst.join(&name);

        if DEP_DIRS.contains(&name_str.as_ref()) {
            if src_path.is_dir() {
                let is_link = link_dependency_dir(&src_path, &dst_path, canon_ws_root, canon_sb_root)?;
                if is_link {
                    linked_dep_dirs.push(dst_path);
                }
            }
            continue;
        }

        if SKIP_DIRS.contains(&name_str.as_ref()) {
            continue;
        }

        if src_path.is_dir() {
            copy_dir_all(&src_path, &dst_path, canon_ws_root, canon_sb_root, linked_dep_dirs)?;
        } else if src_path.is_file() {
            std::fs::copy(&src_path, &dst_path)
                .with_context(|| format!("Failed to copy {:?} -> {:?}", src_path, dst_path))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sandbox_skips_chronos_and_detaches_nested_dep_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path();
        let src_file = ws.join("packages/app/src/index.ts");
        std::fs::create_dir_all(src_file.parent().unwrap()).unwrap();
        std::fs::write(&src_file, "export const x = 1;").unwrap();

        // Artifacts that MUST be skipped
        for skipped in [
            ".git",
            ".chronos",
            "target",
            ".next",
            "dist",
            "build",
            "__pycache__",
            ".pytest_cache",
            ".mypy_cache",
        ] {
            let p = ws.join(skipped);
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("artifact.bin"), "skip-me").unwrap();
        }

        // Nested monorepo node_modules + .venv
        let nested_nm = ws.join("packages/app/node_modules/pkg");
        std::fs::create_dir_all(&nested_nm).unwrap();
        let marker_nm = nested_nm.join("index.js");
        std::fs::write(&marker_nm, "module.exports = 42;").unwrap();

        let venv_dir = ws.join("services/py/.venv/lib");
        std::fs::create_dir_all(&venv_dir).unwrap();
        let marker_venv = venv_dir.join("mod.py");
        std::fs::write(&marker_venv, "VALUE = 1").unwrap();

        {
            let sandbox = MutantSandbox::create(
                "export const x = 0;",
                &src_file,
                ws,
                &[],
            )
            .unwrap();

            assert_eq!(
                std::fs::read_to_string(&sandbox.source_file).unwrap(),
                "export const x = 0;"
            );
            for skipped in [".chronos", ".pytest_cache", ".mypy_cache", "target", "__pycache__"] {
                assert!(!sandbox.working_dir.join(skipped).exists(), "{skipped} must be skipped");
            }
            assert!(sandbox
                .working_dir
                .join("packages/app/node_modules/pkg/index.js")
                .exists());
            assert!(sandbox
                .working_dir
                .join("services/py/.venv/lib/mod.py")
                .exists());
        }

        assert!(marker_nm.exists(), "Drop must never delete host nested node_modules");
        assert!(marker_venv.exists(), "Drop must never delete host nested .venv");
    }

    #[test]
    fn test_validate_safe_junction_path_blocks_traversal_and_metachars() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let good = root.join("node_modules");
        std::fs::create_dir_all(&good).unwrap();
        assert!(validate_safe_junction_path(&good, root).is_ok());

        let evil_dir = root.join("bad&dir");
        std::fs::create_dir_all(&evil_dir).unwrap();
        assert!(validate_safe_junction_path(&evil_dir, root).is_err());

        let other = tempfile::tempdir().unwrap();
        assert!(validate_safe_junction_path(other.path(), root).is_err());
    }

    #[test]
    fn test_resolve_shared_cargo_target_dir_readonly_and_cold_detection() {
        let tmp = tempfile::tempdir().unwrap();
        let (ro, ro_cold) = resolve_shared_cargo_target_dir(tmp.path(), true);
        assert!(ro.is_none());
        assert!(ro_cold);

        let (rw, cold_first) = resolve_shared_cargo_target_dir(tmp.path(), false);
        let dir = rw.expect("writable target dir");
        assert!(dir.ends_with(".chronos/mutant-target") || dir.ends_with(r".chronos\mutant-target"));
        assert!(cold_first);

        let deps = dir.join("debug/deps");
        std::fs::create_dir_all(&deps).unwrap();
        std::fs::write(deps.join("fake.rlib"), b"x").unwrap();
        let (_, cold_second) = resolve_shared_cargo_target_dir(tmp.path(), false);
        assert!(!cold_second);

        // Cargo >= 1.100 unit-based layout (`debug/build/<pkg>/<unit-hash>` without `debug/deps`).
        let tmp_v1100 = tempfile::tempdir().unwrap();
        let (rw_v1100, cold_v1100_first) = resolve_shared_cargo_target_dir(tmp_v1100.path(), false);
        let dir_v1100 = rw_v1100.expect("writable v1.100+ target dir");
        assert!(cold_v1100_first);
        let unit_dir = dir_v1100.join("debug/build/tiny_mut/unit0123");
        std::fs::create_dir_all(&unit_dir).unwrap();
        let (_, cold_v1100_second) = resolve_shared_cargo_target_dir(tmp_v1100.path(), false);
        assert!(!cold_v1100_second);
    }

    #[test]
    fn test_dir_size_capped_skips_links_and_counts_regular_files() {
        let outside = tempfile::tempdir().unwrap();
        let big = outside.path().join("big.bin");
        std::fs::write(&big, vec![0u8; 4096]).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let small = tmp.path().join("small.bin");
        std::fs::write(&small, vec![1u8; 128]).unwrap();

        let link_dst = tmp.path().join("linked_outside");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(outside.path(), &link_dst).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_dir(outside.path(), &link_dst).is_ok()
            || std::process::Command::new("cmd")
                .args([
                    "/D",
                    "/C",
                    "mklink",
                    "/J",
                    &strip_verbatim_prefix(link_dst.clone()).to_string_lossy(),
                    &strip_verbatim_prefix(outside.path().to_path_buf()).to_string_lossy(),
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
        #[cfg(not(any(unix, windows)))]
        let linked = false;

        let measured = dir_size_capped(tmp.path(), 1024).unwrap();
        if linked {
            let _ = std::fs::remove_dir(&link_dst).or_else(|_| std::fs::remove_file(&link_dst));
        }
        assert_eq!(
            measured, 128,
            "dir_size_capped must ignore symlinks/junctions and count only regular files"
        );
    }
}

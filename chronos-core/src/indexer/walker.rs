//! Stage 1 — Respectful Deterministic File Discovery (`ignore::WalkBuilder`).
//!
//! Respects `.gitignore` + `.chronosignore`, skips hidden directories and `.git`/`.chronos`,
//! does not follow symlinks, enforces `max_file_bytes` (recording oversized files into
//! `residual_unknowns`), normalizes paths to workspace-relative POSIX `Arc<str>`, and
//! sorts lexically BEFORE applying `max_files`.

use crate::ast::dispatcher::LanguageDispatcher;
use crate::session::{strip_windows_verbatim, IGNORED_DIR_NAMES};
use ignore::{WalkBuilder, WalkState};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

const MAX_OVERSIZED_UNKNOWN_ITEMS: usize = 25;

/// A discovered supported source file with pre-fetched stat metadata and normalized POSIX path.
#[derive(Debug, Clone)]
pub struct DiscoveredFile {
    pub abs_path: PathBuf,
    pub rel_path: Arc<str>,
    pub byte_len: u64,
    pub mtime_ns: i64,
}

/// Output of Stage 1 workspace discovery.
#[derive(Debug, Default)]
pub struct DiscoveryResult {
    pub files: Vec<DiscoveredFile>,
    pub skipped_oversized: usize,
    pub truncated_by_max_files: bool,
    pub residual_unknowns: Vec<String>,
}

/// Discover supported source files inside `workspace_root` (optionally scoped to `scope`),
/// sorted lexically by workspace-relative POSIX path before applying `max_files`.
pub fn discover_workspace_files(
    workspace_root: &Path,
    scope: Option<&Path>,
    max_files: usize,
    max_file_bytes: u64,
) -> DiscoveryResult {
    let walk_root = scope.unwrap_or(workspace_root);
    let mut result = DiscoveryResult::default();
    let mut interner: HashSet<Arc<str>> = HashSet::new();

    if walk_root.is_file() {
        inspect_single_file(
            workspace_root,
            walk_root,
            max_file_bytes,
            &mut interner,
            &mut result,
        );
        return result;
    }

    collect_via_walk_builder(
        workspace_root,
        walk_root,
        max_file_bytes,
        &mut interner,
        &mut result,
    );
    finalize_sorted_and_capped(&mut result, max_files);
    result
}

/// Discover supported source files from an explicit CLI list of files/directories.
pub fn discover_explicit_files(
    workspace_root: &Path,
    explicit_files: &[PathBuf],
    max_files: usize,
    max_file_bytes: u64,
) -> DiscoveryResult {
    let mut result = DiscoveryResult::default();
    let mut interner: HashSet<Arc<str>> = HashSet::new();
    let mut seen: HashSet<Arc<str>> = HashSet::new();

    for raw in explicit_files {
        let resolved = if raw.is_absolute() {
            strip_windows_verbatim(raw.canonicalize().unwrap_or_else(|_| raw.clone()))
        } else {
            let joined = workspace_root.join(raw);
            strip_windows_verbatim(joined.canonicalize().unwrap_or(joined))
        };

        if resolved.is_dir() {
            let mut sub = DiscoveryResult::default();
            collect_via_walk_builder(
                workspace_root,
                &resolved,
                max_file_bytes,
                &mut interner,
                &mut sub,
            );
            result.skipped_oversized += sub.skipped_oversized;
            result.residual_unknowns.extend(sub.residual_unknowns);
            for item in sub.files {
                if seen.insert(Arc::clone(&item.rel_path)) {
                    result.files.push(item);
                }
            }
        } else if resolved.is_file() {
            let before = result.files.len();
            inspect_single_file(
                workspace_root,
                &resolved,
                max_file_bytes,
                &mut interner,
                &mut result,
            );
            if result.files.len() > before {
                let rel = Arc::clone(&result.files[before].rel_path);
                if !seen.insert(rel) {
                    result.files.pop();
                }
            }
        }
    }

    finalize_sorted_and_capped(&mut result, max_files);
    result
}

fn collect_via_walk_builder(
    workspace_root: &Path,
    walk_root: &Path,
    max_file_bytes: u64,
    interner: &mut HashSet<Arc<str>>,
    result: &mut DiscoveryResult,
) {
    let walk_threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 8))
        .unwrap_or(4);
    let mut builder = WalkBuilder::new(walk_root);
    builder
        .threads(walk_threads)
        .hidden(true)
        .follow_links(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(true)
        .require_git(false)
        .add_custom_ignore_filename(".chronosignore")
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            if entry.file_type().is_some_and(|ft| ft.is_dir()) {
                let name = entry.file_name().to_string_lossy();
                if name == ".git"
                    || name == ".chronos"
                    || IGNORED_DIR_NAMES.iter().any(|ignored| *ignored == name.as_ref())
                {
                    return false;
                }
            }
            true
        });

    struct ThreadBatch<'a> {
        files: Vec<(PathBuf, String, u64, i64)>,
        oversized_cnt: usize,
        oversized_msgs: Vec<String>,
        shared_files: &'a Mutex<Vec<(PathBuf, String, u64, i64)>>,
        shared_oversized: &'a Mutex<(usize, Vec<String>)>,
    }
    impl Drop for ThreadBatch<'_> {
        fn drop(&mut self) {
            if !self.files.is_empty() {
                if let Ok(mut guard) = self.shared_files.lock() {
                    guard.append(&mut self.files);
                }
            }
            if self.oversized_cnt > 0 {
                if let Ok(mut guard) = self.shared_oversized.lock() {
                    guard.0 += self.oversized_cnt;
                    guard.1.append(&mut self.oversized_msgs);
                }
            }
        }
    }

    let shared_files: Mutex<Vec<(PathBuf, String, u64, i64)>> = Mutex::new(Vec::new());
    let shared_oversized: Mutex<(usize, Vec<String>)> = Mutex::new((0, Vec::new()));

    builder.build_parallel().run(|| {
        let mut batch = ThreadBatch {
            files: Vec::new(),
            oversized_cnt: 0,
            oversized_msgs: Vec::new(),
            shared_files: &shared_files,
            shared_oversized: &shared_oversized,
        };

        Box::new(move |entry_res| {
            let Ok(entry) = entry_res else {
                return WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|ft| ft.is_file()) {
                return WalkState::Continue;
            }
            let path = entry.path();
            if !LanguageDispatcher::is_supported(path) {
                return WalkState::Continue;
            }
            let Ok(meta) = entry.metadata() else {
                return WalkState::Continue;
            };
            let abs_path = strip_windows_verbatim(path.to_path_buf());
            let rel_str = normalize_rel_posix(workspace_root, &abs_path);
            let byte_len = meta.len();
            if byte_len > max_file_bytes {
                batch.oversized_cnt += 1;
                if batch.oversized_msgs.len() < MAX_OVERSIZED_UNKNOWN_ITEMS {
                    batch.oversized_msgs.push(format!(
                        "Skipped oversized file '{}' ({} bytes > max_file_bytes={} bytes)",
                        rel_str, byte_len, max_file_bytes
                    ));
                }
            } else {
                let mtime_ns = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
                    .unwrap_or(0);
                batch.files.push((abs_path, rel_str, byte_len, mtime_ns));
            }
            WalkState::Continue
        })
    });

    if let Ok(mut raw_files) = shared_files.into_inner() {
        result.files.reserve(raw_files.len());
        for (abs_path, rel_str, byte_len, mtime_ns) in raw_files.drain(..) {
            let rel_path = intern_arc_str(interner, &rel_str);
            result.files.push(DiscoveredFile {
                abs_path,
                rel_path,
                byte_len,
                mtime_ns,
            });
        }
    }
    if let Ok((cnt, mut msgs)) = shared_oversized.into_inner() {
        result.skipped_oversized += cnt;
        msgs.sort();
        for msg in msgs {
            if result.residual_unknowns.len() < MAX_OVERSIZED_UNKNOWN_ITEMS {
                result.residual_unknowns.push(msg);
            }
        }
    }
}

fn inspect_single_file(
    workspace_root: &Path,
    file_path: &Path,
    max_file_bytes: u64,
    interner: &mut HashSet<Arc<str>>,
    result: &mut DiscoveryResult,
) {
    if !LanguageDispatcher::is_supported(file_path) {
        return;
    }
    let Ok(meta) = std::fs::symlink_metadata(file_path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    record_file_with_metadata(
        workspace_root,
        file_path,
        &meta,
        max_file_bytes,
        interner,
        result,
    );
}

fn record_file_with_metadata(
    workspace_root: &Path,
    path: &Path,
    meta: &std::fs::Metadata,
    max_file_bytes: u64,
    interner: &mut HashSet<Arc<str>>,
    result: &mut DiscoveryResult,
) {
    let abs_path = strip_windows_verbatim(path.to_path_buf());
    let rel_str = normalize_rel_posix(workspace_root, &abs_path);
    let byte_len = meta.len();

    if byte_len > max_file_bytes {
        result.skipped_oversized += 1;
        if result.skipped_oversized <= MAX_OVERSIZED_UNKNOWN_ITEMS {
            result.residual_unknowns.push(format!(
                "Skipped oversized file '{}' ({} bytes > max_file_bytes={} bytes)",
                rel_str, byte_len, max_file_bytes
            ));
        }
        return;
    }

    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0);

    let rel_path = intern_arc_str(interner, &rel_str);
    result.files.push(DiscoveredFile {
        abs_path,
        rel_path,
        byte_len,
        mtime_ns,
    });
}

fn finalize_sorted_and_capped(result: &mut DiscoveryResult, max_files: usize) {
    if result.skipped_oversized > MAX_OVERSIZED_UNKNOWN_ITEMS {
        result.residual_unknowns.push(format!(
            "... plus {} additional oversized file(s) skipped",
            result.skipped_oversized - MAX_OVERSIZED_UNKNOWN_ITEMS
        ));
    }

    // Strict lexical sort BEFORE applying `max_files` for cross-OS/cross-thread determinism.
    result
        .files
        .sort_by(|a, b| a.rel_path.cmp(&b.rel_path).then_with(|| a.abs_path.cmp(&b.abs_path)));

    if result.files.len() > max_files {
        let total = result.files.len();
        result.files.truncate(max_files);
        result.truncated_by_max_files = true;
        result.residual_unknowns.push(format!(
            "Workspace discovery truncated at max_files={} ({} supported files found)",
            max_files, total
        ));
    }
}

pub(crate) fn intern_arc_str(interner: &mut HashSet<Arc<str>>, value: &str) -> Arc<str> {
    if let Some(existing) = interner.get(value) {
        return Arc::clone(existing);
    }
    let arc: Arc<str> = Arc::from(value);
    interner.insert(Arc::clone(&arc));
    arc
}

pub(crate) fn normalize_rel_posix(workspace_root: &Path, abs_path: &Path) -> String {
    let stripped = abs_path
        .strip_prefix(workspace_root)
        .unwrap_or(abs_path);
    let raw = stripped.to_string_lossy().replace('\\', "/");
    raw.trim_start_matches("./").to_string()
}

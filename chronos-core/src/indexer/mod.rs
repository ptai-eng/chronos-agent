//! # Streaming Parallel Indexer (`T7a`)
//!
//! 5-stage deterministic indexing pipeline:
//! 1. **Discovery (`walker.rs`)**: `ignore::WalkBuilder` respecting `.gitignore` + `.chronosignore`,
//!    skipping hidden/ignored dirs and oversized files (`> max_file_bytes`), sorted lexically.
//! 2. **Zero-Redundancy Stat Filter (`pipeline.rs`)**: parallel `(mtime_ns, byte_len)` comparison
//!    against `file_hashes` (0 disk bytes read for unchanged files).
//! 3. **Bounded `rayon` Parse**: `256`-file chunks with single-read `xxHash64`, dropping source
//!    and `tree_sitter::Tree` inside worker closures, `Arc<str>` interning, 1-pass `O(N)` eviction.
//! 4. **Deterministic Resolution & Co-Change Cache**: `NodeKind::File` emission, lexical ingestion
//!    order, and `cochange_head_sha` skip when Git `HEAD` is unchanged.
//! 5. **Single WAL Commit**: atomic `replace_all` or `apply_multi_file_delta` transaction.

pub mod pipeline;
pub mod walker;

pub use pipeline::run_streaming_index;
pub use walker::{discover_explicit_files, discover_workspace_files, DiscoveredFile, DiscoveryResult};

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Default upper bound on indexed source files per workspace (`v2.0.0` scale target).
pub const DEFAULT_MAX_FILES: usize = 100_000;

/// Default maximum source file size (2 MiB); larger files are skipped and reported in `residual_unknowns`.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Bounded chunk size for parallel `rayon` AST parsing to cap peak RSS on large repositories.
pub const PARSE_CHUNK_SIZE: usize = 256;

/// Configuration for `run_streaming_index` / `WorkspaceSession::index_workspace`.
#[derive(Debug, Clone)]
pub struct IndexOptions {
    pub scope: Option<PathBuf>,
    pub explicit_files: Vec<PathBuf>,
    pub force: bool,
    pub max_files: usize,
    pub max_file_bytes: u64,
    pub threads: Option<usize>,
    pub no_git: bool,
}

impl Default for IndexOptions {
    fn default() -> Self {
        Self {
            scope: None,
            explicit_files: Vec::new(),
            force: false,
            max_files: DEFAULT_MAX_FILES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            threads: None,
            no_git: false,
        }
    }
}

/// Per-stage wall-clock timings in milliseconds.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StageTimingsMs {
    pub discovery_ms: u64,
    pub stat_filter_ms: u64,
    pub parse_ms: u64,
    pub resolve_ms: u64,
    pub git_cochange_ms: u64,
    pub persist_ms: u64,
    pub total_ms: u64,
}

/// Structured telemetry and counts returned by the streaming indexer.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndexReport {
    pub files_scanned: usize,
    pub files_reparsed: usize,
    pub unchanged_files: usize,
    pub files_deleted: usize,
    pub files_skipped_oversized: usize,
    pub total_nodes: usize,
    pub total_edges: usize,
    pub git_co_change_edges: usize,
    pub git_cochange_skipped_cached: bool,
    pub peak_rss_bytes: u64,
    pub timings: StageTimingsMs,
    pub residual_unknowns: Vec<String>,
}

/// Read the current process peak resident set size (Peak RSS / Peak Working Set) in bytes
/// using zero external crates.
pub fn current_peak_rss_bytes() -> u64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct ProcessMemoryCounters {
            cb: u32,
            page_fault_count: u32,
            peak_working_set_size: usize,
            working_set_size: usize,
            quota_peak_paged_pool_usage: usize,
            quota_paged_pool_usage: usize,
            quota_peak_non_paged_pool_usage: usize,
            quota_non_paged_pool_usage: usize,
            pagefile_usage: usize,
            peak_pagefile_usage: usize,
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn GetCurrentProcess() -> *mut core::ffi::c_void;
            fn K32GetProcessMemoryInfo(
                process: *mut core::ffi::c_void,
                counters: *mut ProcessMemoryCounters,
                cb: u32,
            ) -> i32;
        }

        let mut counters = ProcessMemoryCounters {
            cb: core::mem::size_of::<ProcessMemoryCounters>() as u32,
            page_fault_count: 0,
            peak_working_set_size: 0,
            working_set_size: 0,
            quota_peak_paged_pool_usage: 0,
            quota_paged_pool_usage: 0,
            quota_peak_non_paged_pool_usage: 0,
            quota_non_paged_pool_usage: 0,
            pagefile_usage: 0,
            peak_pagefile_usage: 0,
        };
        // SAFETY: `GetCurrentProcess()` returns a valid pseudo-handle; `counters` is properly
        // initialized with its exact `cb` size before invoking `K32GetProcessMemoryInfo`.
        let ok = unsafe {
            K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb)
        };
        if ok != 0 {
            counters.peak_working_set_size as u64
        } else {
            0
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            let mut rss_fallback = 0u64;
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmHWM:") {
                    if let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        return kb.saturating_mul(1024);
                    }
                } else if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(kb) = rest
                        .split_whitespace()
                        .next()
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        rss_fallback = kb.saturating_mul(1024);
                    }
                }
            }
            return rss_fallback;
        }
        0
    }

    #[cfg(target_os = "macos")]
    {
        #[repr(C)]
        struct Timeval {
            tv_sec: isize,
            tv_usec: i32,
        }
        #[repr(C)]
        struct Rusage {
            ru_utime: Timeval,
            ru_stime: Timeval,
            ru_maxrss: isize,
            _rest: [isize; 13],
        }
        extern "C" {
            fn getrusage(who: i32, usage: *mut Rusage) -> i32;
        }
        let mut usage = Rusage {
            ru_utime: Timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            ru_stime: Timeval {
                tv_sec: 0,
                tv_usec: 0,
            },
            ru_maxrss: 0,
            _rest: [0; 13],
        };
        // SAFETY: `RUSAGE_SELF` (0) fills the initialized `Rusage` struct. On macOS, `ru_maxrss` is bytes.
        let rc = unsafe { getrusage(0, &mut usage) };
        if rc == 0 && usage.ru_maxrss > 0 {
            usage.ru_maxrss as u64
        } else {
            0
        }
    }

    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

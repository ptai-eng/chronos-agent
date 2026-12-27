//! # Real-time File Watcher
//!
//! Monitors the workspace for source file changes and automatically
//! re-parses them into the 4D graph — so AI agents always see an
//! up-to-date knowledge graph without having to call `chronos_analyze_file`.

use crate::state::SharedState;
use chronos_core::{
    ast::{atomic_writer::meta_is_symlink_or_reparse, dispatcher::LanguageDispatcher},
    graph::store::compute_bytes_xxhash64,
    session::strip_windows_verbatim,
};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

enum WatcherDiskState {
    File { hex: String, xxh64: Option<u64> },
    Missing,
    Skip,
}

fn inspect_watcher_path(path: &Path) -> WatcherDiskState {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return WatcherDiskState::Missing,
        Err(e) => {
            debug!("Skipping unreadable watcher path {}: {}", path.display(), e);
            return WatcherDiskState::Skip;
        }
    };
    if meta_is_symlink_or_reparse(&meta) || !meta.is_file() {
        debug!("Skipping non-regular or symlink watcher path {}", path.display());
        return WatcherDiskState::Skip;
    }
    match std::fs::read(path) {
        Ok(bytes) => {
            let hex = compute_bytes_xxhash64(&bytes);
            let xxh64 = u64::from_str_radix(&hex, 16).ok();
            WatcherDiskState::File { hex, xxh64 }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => WatcherDiskState::Missing,
        Err(e) => {
            debug!("Transient read error for watcher path {}: {}", path.display(), e);
            WatcherDiskState::Skip
        }
    }
}

pub struct FileWatcher {
    handle: JoinHandle<()>,
    rebind_tx: mpsc::UnboundedSender<PathBuf>,
    pub workspace: PathBuf,
}

/// Status snapshot returned by `chronos_watcher_status`
#[derive(serde::Serialize)]
pub struct WatcherStatus {
    pub watching: bool,
    pub workspace: String,
    pub last_sync: Option<String>,
    pub auto_synced_count: usize,
}

impl FileWatcher {
    /// Start the background file watcher for the given workspace.
    pub fn start(workspace_root: PathBuf, state: SharedState) -> anyhow::Result<Self> {
        let ws = workspace_root.clone();
        let (tx, mut rx) = mpsc::channel::<notify::Result<notify::Event>>(64);
        let (rebind_tx, mut rebind_rx) = mpsc::unbounded_channel::<PathBuf>();

        // Spawn the notify watcher on a blocking thread
        let mut current_root = workspace_root.clone();
        let mut watcher: RecommendedWatcher = notify::recommended_watcher(move |event| {
            let _ = tx.blocking_send(event);
        })?;
        watcher.watch(&current_root, RecursiveMode::Recursive)?;

        let handle = tokio::spawn(async move {
            let tx_quiesce_counter = state.read().await.session.tx_quiesce_counter();
            let mut pending: HashSet<PathBuf> = HashSet::new();
            let debounce = Duration::from_millis(300);
            let mut last_event = Instant::now();

            loop {
                while let Ok(new_root) = rebind_rx.try_recv() {
                    if new_root != current_root && new_root.exists() {
                        let _ = watcher.unwatch(&current_root);
                        match watcher.watch(&new_root, RecursiveMode::Recursive) {
                            Ok(()) => {
                                info!(
                                    "File watcher rebound from {} to {}",
                                    current_root.display(),
                                    new_root.display()
                                );
                                current_root = new_root;
                                pending.clear();
                            }
                            Err(e) => {
                                warn!("Failed to rebind watcher to {}: {}", new_root.display(), e);
                                let _ = watcher.watch(&current_root, RecursiveMode::Recursive);
                            }
                        }
                    }
                }

                // Try to receive with a short poll timeout for debounce flushing
                let recv = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;

                match recv {
                    Ok(Some(Ok(event))) => {
                        // Collect all modified / created paths
                        for path in event.paths {
                            if LanguageDispatcher::is_supported(&path) {
                                pending.insert(path);
                                last_event = Instant::now();
                            }
                        }
                    }
                    Ok(Some(Err(e))) => {
                        warn!("File watcher error: {}", e);
                    }
                    Ok(None) => {
                        // Channel closed — shut down
                        info!("File watcher channel closed, stopping.");
                        break;
                    }
                    Err(_) => {
                        // Timeout — check debounce
                    }
                }

                // Flush pending files after debounce window
                if !pending.is_empty() && last_event.elapsed() >= debounce {
                    // Check quiesce counter BEFORE draining so mid-tx external edits are preserved.
                    if tx_quiesce_counter.load(Ordering::Acquire) > 0 {
                        debug!(
                            "Deferring {} pending file watcher events while transaction is active",
                            pending.len()
                        );
                        continue;
                    }
                    if state.read().await.session.readonly {
                        pending.clear();
                        debug!("Skipping file watcher sync in --readonly mode");
                        continue;
                    }
                    let paths: Vec<PathBuf> = pending.drain().collect();
                    debug!("Auto-syncing {} changed files via WorkspaceSession", paths.len());

                    let mut requeue: Vec<PathBuf> = Vec::new();
                    for (idx, path) in paths.iter().enumerate() {
                        if tx_quiesce_counter.load(Ordering::Acquire) > 0 {
                            requeue.extend(paths[idx..].iter().cloned());
                            break;
                        }
                        let mut st = state.write().await;
                        if st.session.readonly {
                            break;
                        }
                        if st.session.tx_quiesce_counter().load(Ordering::Acquire) > 0 {
                            requeue.extend(paths[idx..].iter().cloned());
                            break;
                        }

                        match inspect_watcher_path(path) {
                            WatcherDiskState::Skip => continue,
                            WatcherDiskState::File { hex, xxh64 } => {
                                let canonical_path = path
                                    .canonicalize()
                                    .map(strip_windows_verbatim)
                                    .unwrap_or_else(|_| path.clone());
                                if st.session.is_watcher_echo_suppressed(&canonical_path, xxh64) {
                                    debug!(
                                        "Suppressed watcher echo for {} (digest={:?})",
                                        canonical_path.display(),
                                        xxh64
                                    );
                                    continue;
                                }
                                if st.session.indexed_hash_for_path(&canonical_path)
                                    == Some(hex.as_str())
                                {
                                    debug!(
                                        "Skipping unchanged watcher file {} (xxHash64={})",
                                        canonical_path.display(),
                                        hex
                                    );
                                    continue;
                                }
                                match st.session.index_file(&canonical_path).await {
                                    Ok(report) => {
                                        if !report.skipped_unchanged {
                                            info!(
                                                "Auto-synced {} ({} symbols, {} edges)",
                                                canonical_path.display(),
                                                report.nodes_inserted,
                                                report.edges_added
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        warn!(
                                            "Auto-sync skipped/failed for {:?}: {}",
                                            canonical_path, e
                                        );
                                    }
                                }
                            }
                            WatcherDiskState::Missing => {
                                if st.session.is_watcher_echo_suppressed(path, None) {
                                    debug!(
                                        "Suppressed watcher deletion echo for {}",
                                        path.display()
                                    );
                                    continue;
                                }
                                if st.session.indexed_hash_for_path(path).is_some() {
                                    st.session.evict_file(path);
                                    info!("Evicted deleted file {} from graph", path.display());
                                } else {
                                    debug!(
                                        "Ignoring watcher deletion for untracked path {}",
                                        path.display()
                                    );
                                }
                            }
                        }
                    }

                    if !requeue.is_empty() {
                        pending.extend(requeue);
                        debug!(
                            "Re-queued {} watcher events interrupted by active transaction",
                            pending.len()
                        );
                    }
                }
            }
        });

        Ok(Self {
            handle,
            rebind_tx,
            workspace: ws,
        })
    }

    /// Return a sender handle so MCP `initialize` can re-root the watcher after `rebind_workspace`.
    pub fn rebind_sender(&self) -> mpsc::UnboundedSender<PathBuf> {
        self.rebind_tx.clone()
    }

    /// Check if the watcher task is still running
    pub fn is_alive(&self) -> bool {
        !self.handle.is_finished()
    }
}

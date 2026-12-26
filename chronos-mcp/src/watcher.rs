//! # Real-time File Watcher
//!
//! Monitors the workspace for source file changes and automatically
//! re-parses them into the 4D graph — so AI agents always see an
//! up-to-date knowledge graph without having to call `chronos_analyze_file`.

use crate::state::SharedState;
use chronos_core::ast::dispatcher::LanguageDispatcher;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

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
                    let paths: Vec<PathBuf> = pending.drain().collect();
                    if state.read().await.session.readonly {
                        debug!("Skipping file watcher sync in --readonly mode");
                        continue;
                    }
                    debug!("Auto-syncing {} changed files via WorkspaceSession", paths.len());

                    for path in paths {
                        let mut st = state.write().await;
                        if st.session.readonly {
                            break;
                        }
                        if path.exists() {
                            match st.session.index_file(&path).await {
                                Ok(report) => {
                                    info!(
                                        "Auto-synced {} ({} symbols, {} edges)",
                                        path.display(),
                                        report.nodes_inserted,
                                        report.edges_added
                                    );
                                }
                                Err(e) => {
                                    warn!("Auto-sync skipped/failed for {:?}: {}", path, e);
                                }
                            }
                        } else {
                            st.session.evict_file(&path);
                            info!("Evicted deleted file {} from graph", path.display());
                        }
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

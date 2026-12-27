//! # WorkspaceSession — Deep Canonical Workspace Lifecycle Manager
//!
//! Consolidates workspace validation, ignore-list directory walking, incremental
//! xxHash64 AST indexing, SQLite WAL/FTS5 persistence (`GraphStore`), git coupling
//! ingestion, contract diffing, telemetry hydration, and `--readonly` guards.

use crate::{
    ast::{
        dispatcher::LanguageDispatcher,
        edit::FreshParsedFile,
        refactor::{execute_refactor_symbol, RefactorSymbolOutcome, RefactorSymbolRequest},
        symbol_editor::{execute_edit_symbol, EditSymbolOutcome, EditSymbolRequest},
        ts_parser::ParsedModule,
    },
    contract::{broker::ContractEvent, ContractEngine},
    graph::{
        schema::ChronosGraph,
        store::{
            build_file_hash_record, compute_file_xxhash64, FileDelta, FileHashRecord,
            GraphPersistBatch, GraphStore, MigrationReport, QueryRequest, QueryResult,
            SqliteGraphStore, StoreError, DEFAULT_IN_MEMORY_SNAPSHOT_MAX_NODES,
        },
    },
    indexer::{run_streaming_index, IndexOptions, IndexReport},
    script::{ScriptEngine, ScriptEvalOutcome, ScriptProfile},
    telemetry::{
        adapter::TelemetrySession,
        hydration::{collect_telemetry_upsert_rows, hydrate_graph, HydrationReport},
    },
};
#[path = "session_paths.rs"]
mod paths;
pub use paths::{
    collect_supported_files, normalize_workspace_root, strip_windows_verbatim, IGNORED_DIR_NAMES,
};
use paths::resolve_nonexistent_within_workspace;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tracing::{debug, info, warn};

/// Summary of a workspace or scoped batch index operation.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IndexStats {
    pub files_scanned: usize,
    pub files_reparsed: usize,
    pub unchanged_files: usize,
    pub total_nodes: usize,
    pub total_edges: usize,
    pub git_co_change_edges: usize,
}

/// Summary of an atomic single-file re-index operation (`WorkspaceSession::index_file`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FileIndexReport {
    pub abs_path: PathBuf,
    pub functions: usize,
    pub classes: usize,
    pub api_routes: usize,
    pub test_cases: usize,
    pub call_refs: usize,
    pub import_refs: usize,
    pub unresolved_call_sites: usize,
    pub nodes_inserted: usize,
    pub edges_added: usize,
    pub breaking_contract_event: Option<ContractEvent>,
    #[serde(default)]
    pub skipped_unchanged: bool,
}

/// Canonical runtime session bound to a single workspace root.
pub struct WorkspaceSession {
    pub workspace_root: PathBuf,
    pub graph: ChronosGraph,
    pub store: Option<Arc<dyn GraphStore>>,
    pub contracts: ContractEngine,
    pub readonly: bool,
    pub dirty_gen: u64,
    pub persisted_gen: u64,
    pub last_migration: Option<MigrationReport>,
    /// Tracks last indexed `xxHash64` per canonical file path so `FileWatcher` bursts
    /// after direct AST writes skip redundant re-parsing in <0.2ms.
    pub last_indexed_hashes: HashMap<PathBuf, String>,
}

impl WorkspaceSession {
    /// Open a workspace session backed by `.chronos/graph.db` when writable/present,
    /// falling back cleanly to pure in-memory mode if persistence is unavailable or unsafe.
    pub fn open(workspace_root: PathBuf, readonly: bool) -> Result<Self> {
        let root = normalize_workspace_root(&workspace_root);
        let (store, last_migration) = open_store_if_allowed(&root, readonly);

        let mut graph = ChronosGraph::with_workspace_root(root.clone());
        let mut last_indexed_hashes = HashMap::new();
        let needs_full_reindex = last_migration
            .as_ref()
            .is_some_and(|m| m.needs_full_reindex);

        if let Some(ref s) = store {
            if !needs_full_reindex {
                match s.load_into_graph(&mut graph) {
                    Ok(rep) => info!(
                        "Restored {} nodes, {} edges from SQLite graph store",
                        rep.nodes_loaded, rep.edges_loaded
                    ),
                    Err(e) => warn!("Failed to restore persisted graph (starting empty): {}", e),
                }
                if let Ok(hashes) = s.load_file_hashes() {
                    for (rel, rec) in hashes {
                        let abs = graph.resolve_disk_path(Path::new(&rel));
                        last_indexed_hashes.insert(abs, rec.xxhash64);
                    }
                }
            }
        }

        Ok(Self {
            workspace_root: root,
            graph,
            store,
            contracts: ContractEngine::new(),
            readonly,
            dirty_gen: 0,
            persisted_gen: 0,
            last_migration,
            last_indexed_hashes,
        })
    }

    /// Create an in-memory-only session without opening or creating `.chronos/graph.db`.
    pub fn open_in_memory(workspace_root: PathBuf, readonly: bool) -> Self {
        let root = normalize_workspace_root(&workspace_root);
        Self {
            graph: ChronosGraph::with_workspace_root(root.clone()),
            workspace_root: root,
            store: None,
            contracts: ContractEngine::new(),
            readonly,
            dirty_gen: 0,
            persisted_gen: 0,
            last_migration: None,
            last_indexed_hashes: HashMap::new(),
        }
    }

    /// Rebind the session when MCP `initialize` specifies a different existing workspace root.
    pub fn rebind_workspace(&mut self, new_root: PathBuf) -> Result<()> {
        let normalized = normalize_workspace_root(&new_root);
        if normalized == self.workspace_root || !normalized.exists() {
            return Ok(());
        }
        let reopened = Self::open(normalized, self.readonly)?;
        self.workspace_root = reopened.workspace_root;
        self.graph = reopened.graph;
        self.store = reopened.store;
        self.contracts = reopened.contracts;
        self.dirty_gen = reopened.dirty_gen;
        self.persisted_gen = reopened.persisted_gen;
        self.last_migration = reopened.last_migration;
        self.last_indexed_hashes = reopened.last_indexed_hashes;
        Ok(())
    }

    pub fn graph(&self) -> &ChronosGraph {
        &self.graph
    }

    pub fn graph_mut(&mut self) -> &mut ChronosGraph {
        &mut self.graph
    }

    pub fn contracts(&self) -> &ContractEngine {
        &self.contracts
    }

    pub fn store(&self) -> Option<&Arc<dyn GraphStore>> {
        self.store.as_ref()
    }

    pub fn mark_dirty(&mut self) {
        self.dirty_gen = self.dirty_gen.wrapping_add(1);
    }

    pub fn mark_persisted(&mut self) {
        self.persisted_gen = self.dirty_gen;
    }

    pub fn ensure_writable(&self) -> Result<()> {
        if self.readonly {
            anyhow::bail!(
                "CHRONOS is running in --readonly mode; workspace modifications are disabled."
            );
        }
        Ok(())
    }

    /// Return a `GraphStore` handle ready for read-only SQL queries.
    ///
    /// - Syncs to disk ONLY when `!self.readonly && self.dirty_gen != self.persisted_gen`.
    /// - In `--readonly` mode, performs strictly ZERO disk writes; if `store` is `None`
    ///   (no `.chronos/graph.db`) or in-memory state diverged from disk, builds an
    ///   on-demand `:memory:` SQLite snapshot capped at `DEFAULT_IN_MEMORY_SNAPSHOT_MAX_NODES`.
    pub fn prepare_query_store(&mut self) -> Result<Arc<dyn GraphStore>, StoreError> {
        if let Some(ref store) = self.store {
            if !self.readonly && self.dirty_gen != self.persisted_gen {
                let hashes = self.collect_cached_file_hash_records();
                let batch = GraphPersistBatch {
                    graph: &self.graph,
                    file_hashes: &hashes,
                    co_changes: None,
                    cochange_head_sha: None,
                    scip_ingest_meta: None,
                };
                store.replace_all(&batch)?;
                self.persisted_gen = self.dirty_gen;
                return Ok(Arc::clone(store));
            }
            if !self.readonly || self.dirty_gen == self.persisted_gen {
                return Ok(Arc::clone(store));
            }
        }

        let mem = SqliteGraphStore::from_graph_in_memory_snapshot(
            &self.graph,
            DEFAULT_IN_MEMORY_SNAPSHOT_MAX_NODES,
        )?;
        Ok(Arc::new(mem) as Arc<dyn GraphStore>)
    }

    /// Execute a sandboxed read-only SQL query against the session's `GraphStore`
    /// (or on-demand `:memory:` SQLite snapshot when disk persistence is absent).
    pub fn query_readonly_sql(&mut self, req: &QueryRequest) -> Result<QueryResult, StoreError> {
        let store = self.prepare_query_store()?;
        store.query_readonly(req)
    }

    /// Hydrate runtime telemetry into `self.graph` and persist via
    /// `GraphStore::upsert_telemetry_batch` when `!self.readonly`.
    pub fn hydrate_telemetry(&mut self, telemetry_session: &TelemetrySession) -> HydrationReport {
        let was_dirty = self.dirty_gen != self.persisted_gen;
        let report = hydrate_graph(&mut self.graph, telemetry_session);
        self.mark_dirty();

        if !self.readonly {
            if let Some(ref store) = self.store {
                if was_dirty {
                    let hashes = self.collect_cached_file_hash_records();
                    let batch = GraphPersistBatch {
                        graph: &self.graph,
                        file_hashes: &hashes,
                        co_changes: None,
                        cochange_head_sha: None,
                        scip_ingest_meta: None,
                    };
                    if let Err(e) = store.replace_all(&batch) {
                        warn!("SQLite pre-telemetry sync failed: {}", e);
                    }
                }
                let (rows, last_hydrated) = collect_telemetry_upsert_rows(&self.graph);
                match store.upsert_telemetry_batch(&rows, &last_hydrated) {
                    Ok(_) => self.mark_persisted(),
                    Err(e) => warn!("SQLite telemetry batch upsert failed: {}", e),
                }
            }
        }
        report
    }

    /// Validate that `candidate` (relative or absolute) resolves strictly inside `workspace_root`.
    pub fn validate_workspace_path(&self, candidate: &Path) -> Result<PathBuf> {
        let joined = if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            self.workspace_root.join(candidate)
        };

        let resolved = if joined.exists() {
            strip_windows_verbatim(
                joined
                    .canonicalize()
                    .with_context(|| format!("Failed to canonicalize path {}", joined.display()))?,
            )
        } else {
            resolve_nonexistent_within_workspace(&joined)?
        };

        if !resolved.starts_with(&self.workspace_root) {
            anyhow::bail!(
                "Security: path '{}' escapes workspace root '{}'",
                candidate.display(),
                self.workspace_root.display()
            );
        }

        Ok(resolved)
    }

    /// Parse an in-memory buffer with Tree-sitter and return `Some((line, col))` on first syntax error.
    pub fn validate_syntax(path: &Path, source: &str) -> Result<Option<(usize, usize)>> {
        LanguageDispatcher::check_syntax_errors(path, source)
    }

    /// Always read current disk bytes and freshly parse a workspace file via Tree-sitter before
    /// any mutation or symbol-boundary resolution (never trusts cached graph byte offsets).
    pub fn parse_fresh_file(&self, file_path: &Path) -> Result<FreshParsedFile> {
        let abs_path = self.validate_workspace_path(file_path)?;
        if !abs_path.exists() {
            anyhow::bail!("File not found: {}", abs_path.display());
        }
        if !LanguageDispatcher::is_supported(&abs_path) {
            let ext = abs_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("?");
            anyhow::bail!(
                "Unsupported file type: '.{}'. Supported: .ts .tsx .js .jsx .py .rs .go .c .cpp .java",
                ext
            );
        }
        FreshParsedFile::from_disk(&abs_path)
    }

    /// Execute a 2-stage syntax & blast-radius gated symbol edit against a fresh disk parse.
    pub async fn edit_symbol(&mut self, req: EditSymbolRequest) -> Result<EditSymbolOutcome> {
        execute_edit_symbol(self, req).await
    }

    /// Execute graph-edge-verified multi-file refactoring (`preview_usages`, `rename`, `safe_delete`).
    pub async fn refactor_symbol(
        &mut self,
        req: RefactorSymbolRequest,
    ) -> Result<RefactorSymbolOutcome> {
        execute_refactor_symbol(self, req).await
    }

    /// Evaluate a bounded `rhai` 5D graph script under strict `ScriptProfile` capabilities.
    pub fn eval_script(
        &mut self,
        profile: ScriptProfile,
        script: &str,
    ) -> Result<ScriptEvalOutcome> {
        ScriptEngine::eval(self, profile, script)
    }

    /// Run the full 5-stage streaming parallel indexer with explicit options (`chronos index`).
    pub fn index_workspace(&mut self, opts: &IndexOptions) -> Result<IndexReport> {
        run_streaming_index(self, opts)
    }

    /// Ensure the workspace (or an optional scoped subdirectory/file) is indexed incrementally.
    pub fn ensure_indexed(
        &mut self,
        scope: Option<&Path>,
        max_files: usize,
    ) -> Result<IndexStats> {
        let opts = IndexOptions {
            scope: scope.map(Path::to_path_buf),
            max_files,
            ..Default::default()
        };
        let report = run_streaming_index(self, &opts)?;
        Ok(IndexStats {
            files_scanned: report.files_scanned,
            files_reparsed: report.files_reparsed,
            unchanged_files: report.unchanged_files,
            total_nodes: report.total_nodes,
            total_edges: report.total_edges,
            git_co_change_edges: report.git_co_change_edges,
        })
    }

    /// Index an explicit list of files/directories (used by CLI subcommands with optional `-f` args).
    pub fn ensure_indexed_files(
        &mut self,
        explicit_files: &[PathBuf],
        max_files: usize,
    ) -> Result<IndexStats> {
        if explicit_files.is_empty() {
            return self.ensure_indexed(None, max_files);
        }
        let opts = IndexOptions {
            explicit_files: explicit_files.to_vec(),
            max_files,
            ..Default::default()
        };
        let report = run_streaming_index(self, &opts)?;
        Ok(IndexStats {
            files_scanned: report.files_scanned,
            files_reparsed: report.files_reparsed,
            unchanged_files: report.unchanged_files,
            total_nodes: report.total_nodes,
            total_edges: report.total_edges,
            git_co_change_edges: report.git_co_change_edges,
        })
    }

    /// Atomically re-index a single source file (BUG-02 fix):
    /// 1. Validate canonical path is inside workspace root
    /// 2. Evict all stale nodes previously belonging to this file
    /// 3. Parse fresh AST and ingest updated symbols + resolve call/route edges
    /// 4. Run polyglot ContractEngine diff cross-referenced with downstream callers
    /// 5. Flush file-scoped SQLite delta (preserving incoming edges) + xxHash64
    pub async fn index_file(&mut self, file_path: &Path) -> Result<FileIndexReport> {
        let abs_path = self.validate_workspace_path(file_path)?;
        if !abs_path.exists() {
            anyhow::bail!("File not found: {}", abs_path.display());
        }
        if !LanguageDispatcher::is_supported(&abs_path) {
            let ext = abs_path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("?");
            anyhow::bail!(
                "Unsupported file type: '.{}'. Supported: .ts .tsx .js .jsx .py .rs .go .c .cpp .java",
                ext
            );
        }

        let current_hash = compute_file_xxhash64(&abs_path)?;
        if self.last_indexed_hashes.get(&abs_path) == Some(&current_hash) {
            return Ok(FileIndexReport {
                abs_path,
                skipped_unchanged: true,
                ..Default::default()
            });
        }

        let (source, _enc) = crate::ast::AtomicFileWriter::read_utf8_preserving_metadata(&abs_path)?;
        let mut dispatcher = LanguageDispatcher::new()?;
        let parsed: ParsedModule = dispatcher.parse_source(&abs_path, &source)?;

        let functions = parsed.functions.len();
        let classes = parsed.classes.len();
        let api_routes = parsed.api_routes.len();
        let test_cases = parsed.test_cases.len();
        let call_refs = parsed.call_refs.len();
        let import_refs = parsed.import_refs.len();
        let unresolved_call_sites = parsed.unresolved_call_sites;

        // BUG-02 fix: always evict stale symbols before ingesting updated AST
        self.graph.remove_nodes_for_file(&abs_path);
        let nodes_inserted = self.graph.ingest_parsed_module_deferred(&parsed);
        let edges_added = self.graph.resolve_pending_calls_and_routes();
        self.mark_dirty();

        let breaking_contract_event = self
            .contracts
            .update_from_parsed(&parsed, &source, Some(&self.graph))
            .await;

        if !self.readonly {
            if let Some(ref store) = self.store {
                let file_rel = self.graph.normalize_file_path(&abs_path);
                let hash_rec =
                    build_file_hash_record(file_rel.clone(), &abs_path, current_hash.clone());
                let delta = FileDelta::from_graph(&self.graph, file_rel, Some(&hash_rec));
                match store.apply_file_delta(&delta) {
                    Ok(_) => self.mark_persisted(),
                    Err(e) => warn!(
                        "SQLite delta sync failed for {}: {}",
                        abs_path.display(),
                        e
                    ),
                }
            }
        }
        self.last_indexed_hashes.insert(abs_path.clone(), current_hash);

        Ok(FileIndexReport {
            abs_path,
            functions,
            classes,
            api_routes,
            test_cases,
            call_refs,
            import_refs,
            unresolved_call_sites,
            nodes_inserted,
            edges_added,
            breaking_contract_event,
            skipped_unchanged: false,
        })
    }

    /// Evict nodes and persisted delta when a tracked workspace file is deleted.
    /// In `--readonly` mode, strictly avoids any on-disk persistence writes.
    pub fn evict_file(&mut self, file_path: &Path) {
        self.last_indexed_hashes.remove(file_path);
        let disk_path = self.graph.resolve_disk_path(file_path);
        self.last_indexed_hashes.remove(&disk_path);
        self.graph.remove_nodes_for_file(file_path);
        self.mark_dirty();
        if !self.readonly {
            if let Some(ref store) = self.store {
                let file_rel = self.graph.normalize_file_path(file_path);
                let delta = FileDelta::from_graph(&self.graph, file_rel, None);
                match store.apply_file_delta(&delta) {
                    Ok(_) => self.mark_persisted(),
                    Err(e) => warn!(
                        "Failed to evict deleted file {} from SQLite store: {}",
                        file_path.display(),
                        e
                    ),
                }
            }
        }
    }

    fn collect_cached_file_hash_records(&self) -> Vec<FileHashRecord> {
        let mut out = Vec::with_capacity(self.last_indexed_hashes.len());
        for (abs_path, hash) in &self.last_indexed_hashes {
            let rel = self.graph.normalize_file_path(abs_path);
            out.push(build_file_hash_record(rel, abs_path, hash.clone()));
        }
        out
    }
}

fn open_store_if_allowed(
    workspace_root: &Path,
    readonly: bool,
) -> (Option<Arc<dyn GraphStore>>, Option<MigrationReport>) {
    match SqliteGraphStore::open(workspace_root, readonly) {
        Ok((sqlite, report)) => {
            if !report.cleaned_legacy_artifacts.is_empty() {
                info!(
                    "Migrated legacy KuzuDB artifacts from .chronos/: {:?}",
                    report.cleaned_legacy_artifacts
                );
            }
            for w in &report.warnings {
                warn!("Storage migration warning: {}", w);
            }
            (Some(Arc::new(sqlite) as Arc<dyn GraphStore>), Some(report))
        }
        Err(StoreError::UnsafePath(msg)) => {
            warn!(
                "Refusing unsafe .chronos storage path ({}); falling back to in-memory mode",
                msg
            );
            (None, None)
        }
        Err(e) if readonly => {
            debug!(
                "No readable SQLite graph in --readonly mode ({}); using in-memory mode with on-demand SQL snapshots",
                e
            );
            (None, None)
        }
        Err(e) => {
            warn!(
                "SQLite storage unavailable ({}); falling back to in-memory mode",
                e
            );
            (None, None)
        }
    }
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;

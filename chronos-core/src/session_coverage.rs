//! `WorkspaceSession` coverage hydration extension (kept separate so `session.rs` stays untouched).

use anyhow::Result;
use std::collections::HashMap;
use std::path::Path;
use tracing::warn;

use crate::coverage::{
    hydrate_graph_coverage, parse_coverage_file, parse_coverage_str, CoverageFormat,
    CoverageHydrationReport, ParsedCoverageFile,
};
use crate::graph::store::{build_file_hash_record, FileHashRecord, GraphPersistBatch};
use crate::session::WorkspaceSession;

impl WorkspaceSession {
    /// Parse a coverage report (`lcov`, `llvm-cov`, `cobertura`, `istanbul`), map line/branch
    /// hits onto graph files and non-file symbols stamped with `content_hash`, and persist via
    /// `GraphStore::upsert_coverage_batch` when writable (in `--readonly` mode, updates memory
    /// only and records an explicit `residual_unknown`).
    pub fn hydrate_coverage(
        &mut self,
        path: &Path,
        format: Option<CoverageFormat>,
        strip_prefix: Option<&str>,
    ) -> Result<CoverageHydrationReport> {
        let (detected_format, parsed_files) = parse_coverage_file(path, format)?;
        Ok(self.apply_parsed_coverage(detected_format, &parsed_files, strip_prefix))
    }

    /// Parse inline coverage report text (`lcov`, `llvm-cov`, `cobertura`, `istanbul`) and
    /// hydrate the graph and writable SQLite `v4` store identically to `hydrate_coverage`.
    pub fn hydrate_coverage_str(
        &mut self,
        content: &str,
        format: Option<CoverageFormat>,
        strip_prefix: Option<&str>,
    ) -> Result<CoverageHydrationReport> {
        let (detected_format, parsed_files) = parse_coverage_str(content, format)?;
        Ok(self.apply_parsed_coverage(detected_format, &parsed_files, strip_prefix))
    }

    fn apply_parsed_coverage(
        &mut self,
        detected_format: CoverageFormat,
        parsed_files: &[ParsedCoverageFile],
        strip_prefix: Option<&str>,
    ) -> CoverageHydrationReport {
        let mut indexed_hashes: HashMap<String, String> = HashMap::new();
        for (abs_path, hash) in &self.last_indexed_hashes {
            let rel = self.graph.normalize_file_path(abs_path);
            if !rel.is_empty() && !hash.is_empty() {
                indexed_hashes.insert(rel, hash.clone());
            }
        }
        if indexed_hashes.is_empty() {
            if let Some(ref store) = self.store {
                if let Ok(stored) = store.load_file_hashes() {
                    for (rel, rec) in stored {
                        if !rec.xxhash64.is_empty() {
                            indexed_hashes.insert(rel, rec.xxhash64);
                        }
                    }
                }
            }
        }

        let was_dirty = self.dirty_gen != self.persisted_gen;
        let (mut report, file_records, node_snapshots) = hydrate_graph_coverage(
            &mut self.graph,
            &self.workspace_root,
            detected_format,
            parsed_files,
            &indexed_hashes,
            strip_prefix,
        );
        self.mark_dirty();

        if self.readonly {
            report.persisted_to_store = false;
            report.residual_unknowns.push(
                "Running in --readonly mode: coverage hydrated in-memory only and not persisted to .chronos/graph.db"
                    .to_string(),
            );
            return report;
        }

        if let Some(ref store) = self.store {
            if was_dirty {
                let hash_records: Vec<FileHashRecord> = self
                    .last_indexed_hashes
                    .iter()
                    .map(|(abs_path, hash)| {
                        let rel = self.graph.normalize_file_path(abs_path);
                        build_file_hash_record(rel, abs_path, hash.clone())
                    })
                    .collect();
                let batch = GraphPersistBatch {
                    graph: &self.graph,
                    file_hashes: &hash_records,
                    co_changes: None,
                    cochange_head_sha: None,
                    scip_ingest_meta: None,
                };
                if let Err(e) = store.replace_all(&batch) {
                    warn!("SQLite pre-coverage sync failed: {}", e);
                }
            }
            match store.upsert_coverage_batch(&file_records, &node_snapshots) {
                Ok(_) => {
                    self.mark_persisted();
                    report.persisted_to_store = true;
                }
                Err(e) => {
                    warn!("SQLite coverage batch upsert failed: {}", e);
                    report.persisted_to_store = false;
                    report.residual_unknowns.push(format!(
                        "Failed to persist coverage batch to SQLite store: {e}"
                    ));
                }
            }
        } else {
            report.persisted_to_store = false;
            report.residual_unknowns.push(
                "No persistent GraphStore attached; coverage hydrated in-memory only".to_string(),
            );
        }

        report
    }
}

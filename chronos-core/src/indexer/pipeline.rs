//! Stages 2–5 — Zero-Redundancy Stat Filter, Bounded `rayon` Parse, Deterministic
//! Graph Ingestion, `cochange_head_sha` Git Coupling Cache, and Single WAL Commit.

use super::{
    current_peak_rss_bytes,
    walker::{discover_explicit_files, discover_workspace_files, DiscoveredFile},
    IndexOptions, IndexReport, StageTimingsMs, PARSE_CHUNK_SIZE,
};
use crate::ast::{dispatcher::LanguageDispatcher, ts_parser::ParsedModule};
use crate::graph::{
    git_coupling::{mine_git_co_changes, CoChangePair},
    schema::{ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, NodeId, NodeKind, SourceLocation},
    store::{
        compute_bytes_xxhash64, FileDelta, FileHashRecord, GraphPersistBatch,
    },
};
use crate::session::WorkspaceSession;
use anyhow::Result;
use chrono::Utc;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Instant;
use tracing::warn;

enum ChunkWorkOutcome {
    HashUnchanged {
        file: DiscoveredFile,
        digest: String,
    },
    Parsed {
        file: DiscoveredFile,
        digest: String,
        parsed: Box<ParsedModule>,
        line_count: usize,
    },
    Failed {
        rel_path: Arc<str>,
        reason: String,
    },
}

/// Execute the full 5-stage streaming parallel indexer against `session`.
pub fn run_streaming_index(
    session: &mut WorkspaceSession,
    opts: &IndexOptions,
) -> Result<IndexReport> {
    let total_start = Instant::now();
    let mut timings = StageTimingsMs::default();
    let mut residual_unknowns = Vec::new();

    // Stage 1: Respectful lexical discovery
    let disc_start = Instant::now();
    let full_workspace = opts.scope.is_none() && opts.explicit_files.is_empty();
    let discovery = if !opts.explicit_files.is_empty() {
        discover_explicit_files(
            &session.workspace_root,
            &opts.explicit_files,
            opts.max_files,
            opts.max_file_bytes,
        )
    } else {
        let resolved_scope = match opts.scope.as_deref() {
            Some(p) => Some(session.validate_workspace_path(p)?),
            None => None,
        };
        discover_workspace_files(
            &session.workspace_root,
            resolved_scope.as_deref(),
            opts.max_files,
            opts.max_file_bytes,
        )
    };
    timings.discovery_ms = disc_start.elapsed().as_millis() as u64;
    residual_unknowns.extend(discovery.residual_unknowns);

    // Stage 2: Parallel zero-redundancy (mtime_ns, byte_len) stat filter
    let stat_start = Instant::now();
    let persisted_hashes: HashMap<String, FileHashRecord> = session
        .store
        .as_ref()
        .and_then(|s| s.load_file_hashes().ok())
        .unwrap_or_default();

    let initial_empty = opts.force
        || session.graph.node_count() == 0
        || (session.store.is_some() && persisted_hashes.is_empty());

    let seen_rel: HashSet<Arc<str>> = discovery
        .files
        .iter()
        .map(|f| Arc::clone(&f.rel_path))
        .collect();

    let mut deleted_rels: Vec<String> = if full_workspace {
        persisted_hashes
            .keys()
            .filter(|rel| !seen_rel.contains(rel.as_str()))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    deleted_rels.sort();

    let (unchanged_stat, candidates): (Vec<DiscoveredFile>, Vec<DiscoveredFile>) =
        if initial_empty || !opts.explicit_files.is_empty() {
            (Vec::new(), discovery.files)
        } else {
            run_in_pool(opts.threads, || {
                discovery.files.into_par_iter().partition(|f| {
                    f.mtime_ns > 0
                        && persisted_hashes.get(f.rel_path.as_ref()).is_some_and(|rec| {
                            rec.byte_len == f.byte_len && rec.mtime_ns == f.mtime_ns
                        })
                })
            })?
        };

    let mut unchanged_files = unchanged_stat.len();
    for f in &unchanged_stat {
        if let Some(rec) = persisted_hashes.get(f.rel_path.as_ref()) {
            session
                .last_indexed_hashes
                .insert(f.abs_path.clone(), rec.xxhash64.clone());
        }
    }
    timings.stat_filter_ms = stat_start.elapsed().as_millis() as u64;

    // Evict deleted files in 1 batch pass O(N)
    let files_deleted = deleted_rels.len();
    if !deleted_rels.is_empty() {
        let mut del_paths = HashSet::with_capacity(deleted_rels.len());
        for rel in &deleted_rels {
            let abs = session.graph.resolve_disk_path(Path::new(rel));
            session.last_indexed_hashes.remove(&abs);
            del_paths.insert(abs);
        }
        session.graph.remove_nodes_for_files(&del_paths);
    }

    // Stage 3: Bounded 256-file chunked rayon parse + deterministic lexical ingestion
    let parse_start = Instant::now();
    let mut files_reparsed = 0usize;
    let mut changed_records: Vec<FileHashRecord> = Vec::new();
    let mut refreshed_records: Vec<FileHashRecord> = Vec::new();
    let now_rfc3339 = Utc::now().to_rfc3339();
    let check_content_hash = !initial_empty && opts.explicit_files.is_empty();

    for chunk in candidates.chunks(PARSE_CHUNK_SIZE) {
        let mut outcomes: Vec<ChunkWorkOutcome> = run_in_pool(opts.threads, || {
            chunk
                .par_iter()
                .map_init(
                    || LanguageDispatcher::new().ok(),
                    |disp_opt, file| {
                        parse_single_candidate(
                            disp_opt.as_mut(),
                            file,
                            check_content_hash,
                            &persisted_hashes,
                        )
                    },
                )
                .collect()
        })?;

        // Sort chunk outcomes lexically by workspace-relative POSIX path for determinism.
        outcomes.sort_by(|a, b| outcome_rel(a).cmp(outcome_rel(b)));

        // Collect all files parsed in this chunk and evict stale nodes in ONE O(N) pass.
        let mut evict_paths: HashSet<PathBuf> = HashSet::new();
        for item in &outcomes {
            if let ChunkWorkOutcome::Parsed { file, .. } = item {
                evict_paths.insert(file.abs_path.clone());
            }
        }
        if !evict_paths.is_empty() {
            session.graph.remove_nodes_for_files(&evict_paths);
        }

        for item in outcomes {
            match item {
                ChunkWorkOutcome::HashUnchanged { file, digest } => {
                    unchanged_files += 1;
                    session
                        .last_indexed_hashes
                        .insert(file.abs_path.clone(), digest.clone());
                    refreshed_records.push(FileHashRecord {
                        file: file.rel_path.to_string(),
                        xxhash64: digest,
                        byte_len: file.byte_len,
                        mtime_ns: file.mtime_ns,
                        indexed_at: now_rfc3339.clone(),
                    });
                }
                ChunkWorkOutcome::Parsed {
                    file,
                    digest,
                    parsed,
                    line_count,
                } => {
                    emit_file_node(&mut session.graph, file.rel_path.as_ref(), line_count);
                    session.graph.ingest_parsed_module_deferred(&parsed);
                    files_reparsed += 1;
                    session
                        .last_indexed_hashes
                        .insert(file.abs_path.clone(), digest.clone());
                    changed_records.push(FileHashRecord {
                        file: file.rel_path.to_string(),
                        xxhash64: digest,
                        byte_len: file.byte_len,
                        mtime_ns: file.mtime_ns,
                        indexed_at: now_rfc3339.clone(),
                    });
                }
                ChunkWorkOutcome::Failed { rel_path, reason } => {
                    if residual_unknowns.len() < 64 {
                        residual_unknowns
                            .push(format!("Failed to parse '{}': {}", rel_path, reason));
                    }
                }
            }
        }
    }
    timings.parse_ms = parse_start.elapsed().as_millis() as u64;

    // Stage 4: Deterministic resolution & Git co-change coupling with `cochange_head_sha` skip
    let resolve_start = Instant::now();
    if files_reparsed > 0 || files_deleted > 0 {
        session.graph.resolve_pending_calls_and_routes();
        session.mark_dirty();
    }
    timings.resolve_ms = resolve_start.elapsed().as_millis() as u64;

    let git_start = Instant::now();
    let mut git_co_change_edges = 0usize;
    let mut git_cochange_skipped_cached = false;
    let mut co_changes_to_persist: Option<(Vec<CoChangePair>, Option<String>)> = None;

    if !opts.no_git {
        let current_head = git_head_sha(&session.workspace_root);
        let cached = session
            .store
            .as_ref()
            .and_then(|s| s.load_co_changes().ok());

        let can_reuse_cache = !opts.force
            && current_head.is_some()
            && cached
                .as_ref()
                .and_then(|(_, sha)| sha.as_ref())
                == current_head.as_ref();

        if can_reuse_cache {
            git_cochange_skipped_cached = true;
            if let Some((pairs, _)) = cached {
                git_co_change_edges = link_co_changes_into_graph(&mut session.graph, &pairs);
            }
        } else {
            let pairs = mine_git_co_changes(&session.workspace_root, 200);
            git_co_change_edges = link_co_changes_into_graph(&mut session.graph, &pairs);
            if git_co_change_edges > 0 {
                session.mark_dirty();
            }
            if current_head.is_some() || !pairs.is_empty() {
                co_changes_to_persist = Some((pairs, current_head));
            }
        }
    }
    timings.git_cochange_ms = git_start.elapsed().as_millis() as u64;

    // Stage 5: Single atomic WAL commit (writable mode only)
    let persist_start = Instant::now();
    let files_scanned = unchanged_files + files_reparsed;
    if !session.readonly {
        if let Some(store) = session.store.clone() {
            let needs_persist = session.dirty_gen != session.persisted_gen
                || co_changes_to_persist.is_some()
                || !refreshed_records.is_empty();

            if needs_persist {
                let changed_total = changed_records.len() + deleted_rels.len();
                let use_full_replace = initial_empty
                    || opts.force
                    || co_changes_to_persist.is_some()
                    || changed_total * 4 >= files_scanned.max(1);

                let res = if use_full_replace {
                    let all_hashes = merge_file_hash_records(
                        &persisted_hashes,
                        &changed_records,
                        &refreshed_records,
                        &deleted_rels,
                    );
                    let (co_slice, head_ref) = match co_changes_to_persist.as_ref() {
                        Some((pairs, sha)) => (Some(pairs.as_slice()), sha.as_deref()),
                        None => (None, None),
                    };
                    let batch = GraphPersistBatch {
                        graph: &session.graph,
                        file_hashes: &all_hashes,
                        co_changes: co_slice,
                        cochange_head_sha: head_ref,
                        scip_ingest_meta: None,
                    };
                    store.replace_all(&batch)
                } else {
                    let mut deltas =
                        Vec::with_capacity(changed_records.len() + refreshed_records.len() + deleted_rels.len());
                    for rec in &changed_records {
                        deltas.push(FileDelta::from_graph(
                            &session.graph,
                            rec.file.clone(),
                            Some(rec),
                        ));
                    }
                    for rec in &refreshed_records {
                        deltas.push(FileDelta::from_graph(
                            &session.graph,
                            rec.file.clone(),
                            Some(rec),
                        ));
                    }
                    for rel in &deleted_rels {
                        deltas.push(FileDelta::from_graph(&session.graph, rel.clone(), None));
                    }
                    store.apply_multi_file_delta(&deltas)
                };

                match res {
                    Ok(_) => session.mark_persisted(),
                    Err(e) => warn!("SQLite streaming index commit failed: {}", e),
                }
            }
        }
    }
    timings.persist_ms = persist_start.elapsed().as_millis() as u64;
    timings.total_ms = total_start.elapsed().as_millis() as u64;

    Ok(IndexReport {
        files_scanned,
        files_reparsed,
        unchanged_files,
        files_deleted,
        files_skipped_oversized: discovery.skipped_oversized,
        total_nodes: session.graph.node_count(),
        total_edges: session.graph.edge_count(),
        git_co_change_edges,
        git_cochange_skipped_cached,
        peak_rss_bytes: current_peak_rss_bytes(),
        timings,
        residual_unknowns,
    })
}

fn parse_single_candidate(
    dispatcher: Option<&mut LanguageDispatcher>,
    file: &DiscoveredFile,
    check_content_hash: bool,
    persisted_hashes: &HashMap<String, FileHashRecord>,
) -> ChunkWorkOutcome {
    let raw_bytes = match std::fs::read(&file.abs_path) {
        Ok(b) => b,
        Err(e) => {
            return ChunkWorkOutcome::Failed {
                rel_path: Arc::clone(&file.rel_path),
                reason: e.to_string(),
            }
        }
    };
    let digest = compute_bytes_xxhash64(&raw_bytes);
    if check_content_hash
        && persisted_hashes
            .get(file.rel_path.as_ref())
            .is_some_and(|rec| rec.xxhash64 == digest)
    {
        return ChunkWorkOutcome::HashUnchanged {
            file: file.clone(),
            digest,
        };
    }

    let Some(disp) = dispatcher else {
        return ChunkWorkOutcome::Failed {
            rel_path: Arc::clone(&file.rel_path),
            reason: "LanguageDispatcher unavailable in worker thread".to_string(),
        };
    };

    let source = String::from_utf8_lossy(&raw_bytes);
    let line_count = source.lines().count().max(1);
    match disp.parse_source(&file.abs_path, &source) {
        Ok(parsed) => ChunkWorkOutcome::Parsed {
            file: file.clone(),
            digest,
            parsed: Box::new(parsed),
            line_count,
        },
        Err(e) => ChunkWorkOutcome::Failed {
            rel_path: Arc::clone(&file.rel_path),
            reason: e.to_string(),
        },
    }
    // `raw_bytes`, `source`, and `tree_sitter::Tree` are dropped here before leaving the worker closure.
}

fn outcome_rel(outcome: &ChunkWorkOutcome) -> &str {
    match outcome {
        ChunkWorkOutcome::HashUnchanged { file, .. }
        | ChunkWorkOutcome::Parsed { file, .. } => file.rel_path.as_ref(),
        ChunkWorkOutcome::Failed { rel_path, .. } => rel_path.as_ref(),
    }
}

fn emit_file_node(graph: &mut ChronosGraph, rel_path: &str, line_count: usize) {
    let name = Path::new(rel_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(rel_path);
    let node = ChronosNode::new(
        NodeId::file(rel_path),
        NodeKind::File,
        name,
        rel_path,
        SourceLocation::lines(rel_path, 1, line_count.max(1)),
    );
    graph.add_node(node);
}

fn link_co_changes_into_graph(graph: &mut ChronosGraph, pairs: &[CoChangePair]) -> usize {
    if pairs.is_empty() {
        return 0;
    }
    let file_nodes: HashMap<String, NodeId> = graph
        .all_nodes()
        .into_iter()
        .filter(|n| n.kind == NodeKind::File)
        .map(|n| (graph.normalize_file_path(&n.location.file), n.id.clone()))
        .collect();

    let mut edges_added = 0usize;
    for pair in pairs {
        let a_norm = pair.file_a.trim_start_matches("./").replace('\\', "/");
        let b_norm = pair.file_b.trim_start_matches("./").replace('\\', "/");
        if let (Some(id_a), Some(id_b)) = (file_nodes.get(&a_norm), file_nodes.get(&b_norm)) {
            if id_a != id_b {
                let mut edge = ChronosEdge::new(EdgeKind::CoChangesWith);
                edge.call_site_line = Some(pair.confidence_pct);
                if graph.add_edge(id_a, id_b, edge).is_ok() {
                    edges_added += 1;
                }
            }
        }
    }
    edges_added
}

fn merge_file_hash_records(
    persisted: &HashMap<String, FileHashRecord>,
    changed: &[FileHashRecord],
    refreshed: &[FileHashRecord],
    deleted: &[String],
) -> Vec<FileHashRecord> {
    let mut map = persisted.clone();
    for rel in deleted {
        map.remove(rel);
    }
    for rec in refreshed {
        map.insert(rec.file.clone(), rec.clone());
    }
    for rec in changed {
        map.insert(rec.file.clone(), rec.clone());
    }
    let mut out: Vec<FileHashRecord> = map.into_values().collect();
    out.sort_by(|a, b| a.file.cmp(&b.file));
    out
}

fn git_head_sha(workspace_root: &Path) -> Option<String> {
    // Fast path: read `.git/HEAD` directly (~0.05ms vs ~25ms git.exe spawn on Windows).
    let git_dir = workspace_root.join(".git");
    if git_dir.is_dir() {
        if let Ok(head_raw) = std::fs::read_to_string(git_dir.join("HEAD")) {
            let trimmed = head_raw.trim();
            if let Some(ref_rel) = trimmed.strip_prefix("ref:") {
                let ref_path = git_dir.join(ref_rel.trim());
                if let Ok(sha_raw) = std::fs::read_to_string(ref_path) {
                    let sha = sha_raw.trim();
                    if sha.len() >= 40 && sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Some(sha.to_string());
                    }
                }
            } else if trimmed.len() >= 40 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(trimmed.to_string());
            }
        }
    }
    let out = Command::new("git")
        .arg("-C")
        .arg(workspace_root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if sha.is_empty() {
        None
    } else {
        Some(sha)
    }
}

fn run_in_pool<R: Send>(threads: Option<usize>, f: impl FnOnce() -> R + Send) -> Result<R> {
    if let Some(n) = threads {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(n.max(1))
            .build()?;
        Ok(pool.install(f))
    } else {
        Ok(f())
    }
}

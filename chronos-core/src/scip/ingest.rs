//! # Repeatable Multi-File SCIP Overlay Ingestor
//!
//! Overlays compiler-verified SCIP symbols and call edges onto `ChronosGraph` and persists
//! them atomically through `GraphStore::apply_scip_overlay`.

use super::decoder::{
    decode_scip_file, DecodedScipIndex, ScipDecodeError, ScipDecodeLimits, ScipDecodeOptions,
};
use super::dialect::ScipDialect;
use super::match_nodes::{
    check_doc_staleness, index_graph_nodes_by_file, match_caller_node, match_definition_to_node,
    scip_label, short_symbol_name,
};
use crate::graph::schema::{
    ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, NodeId, NodeKind,
    SourceLocation,
};
use crate::graph::store::{
    GraphStore, ScipEdgePrune, ScipNodeSymbolUpdate, ScipOverlayBatch, StoreError,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScipProvenanceMeta {
    pub untrusted_content: bool,
    pub source: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScipReportMeta {
    pub provenance: ScipProvenanceMeta,
}

impl Default for ScipReportMeta {
    fn default() -> Self {
        Self {
            provenance: ScipProvenanceMeta {
                untrusted_content: true,
                source: "scip-index".to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScipIngestOptions {
    pub project_root_prefix: Option<String>,
    pub limits: ScipDecodeLimits,
    pub indexed_file_hashes: Option<HashMap<String, String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScipFileIngestSummary {
    pub scip_file: String,
    pub dialect: ScipDialect,
    pub tool_name: String,
    pub documents: usize,
    pub stale_documents: usize,
    pub rejected_paths: usize,
    pub definitions: usize,
    pub calls: usize,
}

/// Metadata persisted to `schema_meta['scip_ingest_meta']` (zero absolute host paths).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScipIngestMeta {
    pub ingested_at: String,
    pub scip_files: Vec<String>,
    pub dialects: Vec<String>,
    pub stale_files: Vec<String>,
    pub nodes_annotated: usize,
    pub scip_edges_upserted: usize,
    pub ast_homonym_edges_pruned: usize,
    pub rejected_paths: usize,
    #[serde(rename = "_meta")]
    pub meta: ScipReportMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScipIngestReport {
    pub scip_files_processed: usize,
    pub per_file: Vec<ScipFileIngestSummary>,
    pub documents_processed: usize,
    pub stale_documents: usize,
    pub stale_files: Vec<String>,
    pub rejected_paths: usize,
    pub nodes_annotated: usize,
    pub scip_edges_upserted: usize,
    pub ast_homonym_edges_pruned: usize,
    pub ast_homonym_call_sites_pruned: usize,
    pub unmatched_definitions: usize,
    pub unmatched_calls: usize,
    pub elapsed_ms: u64,
    pub residual_unknowns: Vec<String>,
    #[serde(rename = "_meta")]
    pub meta: ScipReportMeta,
}

#[derive(Debug, thiserror::Error)]
pub enum ScipIngestError {
    #[error("SCIP decode failed for '{path}': {source}")]
    Decode {
        path: String,
        #[source]
        source: ScipDecodeError,
    },
    #[error("GraphStore persistence error during SCIP overlay: {0}")]
    Store(#[from] StoreError),
}

/// Ingest one or more `.scip` files into `graph` and (optionally) persist via `store.apply_scip_overlay`.
pub fn ingest_scip_files(
    graph: &mut ChronosGraph,
    store: Option<&dyn GraphStore>,
    workspace_root: &Path,
    scip_files: &[PathBuf],
    options: &ScipIngestOptions,
) -> Result<ScipIngestReport, ScipIngestError> {
    let started = Instant::now();
    if store.is_some_and(GraphStore::is_readonly) {
        return Err(ScipIngestError::Store(StoreError::ReadonlyViolation(
            "Cannot ingest SCIP overlay in --readonly mode".to_string(),
        )));
    }

    let indexed_hashes = load_indexed_hashes(store, options)?;
    let mut disk_hash_cache: HashMap<String, Option<String>> = HashMap::new();
    let decode_opts = ScipDecodeOptions {
        workspace_root: Some(workspace_root),
        project_root_prefix: options.project_root_prefix.as_deref(),
        limits: options.limits,
    };

    let mut decoded_batch: Vec<(String, DecodedScipIndex)> = Vec::with_capacity(scip_files.len());
    for scip_path in scip_files {
        let label = scip_label(scip_path);
        let decoded = decode_scip_file(scip_path, &decode_opts)
            .map_err(|source| ScipIngestError::Decode { path: label.clone(), source })?;
        decoded_batch.push((label, decoded));
    }

    let (nodes_by_file, file_nodes_by_path) = index_graph_nodes_by_file(graph);
    let mut stale_files: BTreeSet<String> = BTreeSet::new();
    let mut non_stale_files: BTreeSet<String> = BTreeSet::new();
    let mut per_file_summaries = Vec::new();
    let mut residual_unknowns = Vec::new();
    let mut dialects_seen: BTreeSet<String> = BTreeSet::new();
    let (mut documents_processed, mut rejected_paths) = (0usize, 0usize);

    for (label, decoded) in &decoded_batch {
        dialects_seen.insert(decoded.dialect.as_str().to_string());
        rejected_paths += decoded.rejected_paths;
        residual_unknowns.extend(decoded.residual_unknowns.iter().cloned());

        let mut file_stale = 0usize;
        for doc in &decoded.documents {
            documents_processed += 1;
            if check_doc_staleness(
                &doc.relative_path,
                doc.text_xxhash64.as_deref(),
                &indexed_hashes,
                workspace_root,
                &mut disk_hash_cache,
            ) {
                file_stale += 1;
                stale_files.insert(doc.relative_path.clone());
            } else {
                non_stale_files.insert(doc.relative_path.clone());
            }
        }
        per_file_summaries.push(ScipFileIngestSummary {
            scip_file: label.clone(),
            dialect: decoded.dialect,
            tool_name: decoded.tool_name.clone(),
            documents: decoded.documents.len(),
            stale_documents: file_stale,
            rejected_paths: decoded.rejected_paths,
            definitions: decoded.definitions.len(),
            calls: decoded.calls.len(),
        });
    }

    for sf in &stale_files {
        non_stale_files.remove(sf);
    }
    if !stale_files.is_empty() {
        residual_unknowns.push(format!(
            "Skipped SCIP overlay and AST pruning on {} stale file(s) whose xxHash64 drifted from the workspace/index",
            stale_files.len()
        ));
    }

    // Step 1: Map non-stale definitions to ChronosNode IDs and annotate `scip_symbol`.
    // For compiler-verified SCIP callables in indexed workspace files without an exact AST node
    // (e.g., dynamically-bound TS class properties or prototype factories), synthesize a SCIP-backed
    // Function node so SCIP call edges and homonym pruning preserve full compiler recall.
    let mut symbol_to_node: HashMap<String, (NodeId, String)> = HashMap::new();
    let mut node_symbol_updates: BTreeMap<String, String> = BTreeMap::new();
    let mut node_overload_start: HashMap<String, usize> = HashMap::new();
    let mut synthesized_nodes: BTreeMap<String, (String, ChronosNode)> = BTreeMap::new();
    let mut unmatched_definitions = 0usize;

    for (_, decoded) in &decoded_batch {
        for def in &decoded.definitions {
            if stale_files.contains(&def.file) {
                continue;
            }
            if let Some(node_id) = match_definition_to_node(def, &nodes_by_file) {
                symbol_to_node
                    .entry(def.symbol.clone())
                    .or_insert_with(|| (node_id.clone(), def.short_name.clone()));
                node_symbol_updates
                    .entry(node_id.0.clone())
                    .or_insert_with(|| def.symbol.clone());
                if def.line > 0 {
                    node_overload_start
                        .entry(node_id.0.clone())
                        .and_modify(|cur| *cur = (*cur).min(def.line))
                        .or_insert(def.line);
                }
            } else if nodes_by_file.contains_key(&def.file)
                || file_nodes_by_path.contains_key(&def.file)
            {
                let stem = Path::new(&def.file)
                    .file_stem()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                let qn = match def.owner_type.as_deref() {
                    Some(owner) if !owner.is_empty() => format!("{owner}::{}", def.short_name),
                    _ if !stem.is_empty() => format!("{stem}::{}", def.short_name),
                    _ => def.short_name.clone(),
                };
                let synth_id = NodeId::new(
                    &def.file,
                    &format!("scip:{qn}#L{}", def.line),
                    &NodeKind::Function,
                );
                synthesized_nodes.entry(synth_id.0.clone()).or_insert_with(|| {
                    let mut synth = ChronosNode::new(
                        synth_id.clone(),
                        NodeKind::Function,
                        def.short_name.clone(),
                        qn,
                        SourceLocation::lines(&def.file, def.line, def.line),
                    );
                    synth.scip_symbol = Some(def.symbol.clone());
                    graph.add_node(synth.clone());
                    (def.file.clone(), synth)
                });
                symbol_to_node
                    .entry(def.symbol.clone())
                    .or_insert_with(|| (synth_id, def.short_name.clone()));
            } else {
                unmatched_definitions += 1;
            }
        }
    }
    for (node_id, scip_sym) in &node_symbol_updates {
        if let Some(node) = graph.get_node_mut(&NodeId(node_id.clone())) {
            node.scip_symbol = Some(scip_sym.clone());
            if let Some(&def_line) = node_overload_start.get(node_id) {
                if def_line > 0
                    && def_line < node.location.start_line
                    && node.location.start_line - def_line <= 60
                {
                    node.location.start_line = def_line;
                }
            }
        }
    }

    // Step 2: Resolve non-stale SCIP calls to `(caller_id, callee_id, call_line, short_name)`.
    let mut confirmed_by_site: HashMap<(String, usize, String), HashSet<NodeId>> = HashMap::new();
    let mut scip_edges_lines: BTreeMap<(String, String), BTreeSet<usize>> = BTreeMap::new();
    let mut unmatched_calls = 0usize;

    for (_, decoded) in &decoded_batch {
        for call in &decoded.calls {
            if stale_files.contains(&call.file) || stale_files.contains(&call.def_file) {
                continue;
            }
            let Some((callee_id, callee_short)) = symbol_to_node.get(&call.symbol) else {
                unmatched_calls += 1;
                continue;
            };
            let Some(caller_id) =
                match_caller_node(&call.file, call.line, &nodes_by_file, &file_nodes_by_path)
            else {
                unmatched_calls += 1;
                continue;
            };
            confirmed_by_site
                .entry((call.file.clone(), call.line, callee_short.clone()))
                .or_default()
                .insert(callee_id.clone());
            scip_edges_lines
                .entry((caller_id.0, callee_id.0.clone()))
                .or_default()
                .insert(call.line);
        }
    }

    // Step 3: Prune AST homonym `Calls` edges ONLY on non-stale files (preserving Lsp, ApiRoute,
    // CoChangesWith, and macro lines where SCIP emitted no call).
    let mut prune_candidates: Vec<(NodeId, NodeId, HashSet<usize>)> = Vec::new();
    for (src_id, dst_id, edge) in graph.all_edges() {
        if edge.kind != EdgeKind::Calls || edge.provenance != EdgeProvenance::Ast {
            continue;
        }
        let (Some(src), Some(dst)) = (graph.get_node(&src_id), graph.get_node(&dst_id)) else {
            continue;
        };
        let src_file_norm = graph.normalize_file_path(&src.location.file);
        if dst.kind == NodeKind::ApiRoute || !non_stale_files.contains(&src_file_norm) {
            continue;
        }
        let dst_short = short_symbol_name(&dst.name);
        let lines_to_remove: HashSet<usize> = edge
            .all_call_site_lines()
            .into_iter()
            .filter(|&line| {
                confirmed_by_site
                    .get(&(src_file_norm.clone(), line, dst_short.clone()))
                    .is_some_and(|targets| !targets.contains(&dst_id))
            })
            .collect();
        if !lines_to_remove.is_empty() {
            prune_candidates.push((src_id, dst_id, lines_to_remove));
        }
    }

    let mut prune_ast_edges: Vec<ScipEdgePrune> = Vec::new();
    let mut upsert_edges_map: BTreeMap<(String, String), (NodeId, NodeId, ChronosEdge)> =
        BTreeMap::new();
    let (mut ast_homonym_edges_pruned, mut ast_homonym_call_sites_pruned) = (0usize, 0usize);

    for (src_id, dst_id, lines_to_remove) in prune_candidates {
        if let Some(outcome) = graph.prune_ast_call_lines(&src_id, &dst_id, &lines_to_remove) {
            ast_homonym_call_sites_pruned += lines_to_remove.len();
            prune_ast_edges.push(ScipEdgePrune {
                from_id: src_id.0.clone(),
                to_id: dst_id.0.clone(),
                kind: EdgeKind::Calls,
            });
            match outcome {
                None => ast_homonym_edges_pruned += 1,
                Some(surviving_edge) => {
                    upsert_edges_map.insert(
                        (src_id.0.clone(), dst_id.0.clone()),
                        (src_id, dst_id, surviving_edge),
                    );
                }
            }
        }
    }

    // Step 4: Upsert SCIP-confirmed `Calls` edges with HARDCODED `EdgeProvenance::Scip`.
    let mut scip_edges_upserted = 0usize;
    for ((caller_raw, callee_raw), lines_set) in scip_edges_lines {
        let caller_id = NodeId(caller_raw.clone());
        let callee_id = NodeId(callee_raw.clone());
        let lines: Vec<usize> = lines_set.into_iter().collect();
        let mut edge = ChronosEdge::new(EdgeKind::Calls);
        edge.call_site_line = lines.first().copied();
        edge.call_site_lines = lines;
        edge.provenance = EdgeProvenance::Scip;

        if graph.add_edge(&caller_id, &callee_id, edge).is_ok() {
            scip_edges_upserted += 1;
            if let Some(merged) = graph.get_edge(&caller_id, &callee_id, &EdgeKind::Calls) {
                upsert_edges_map.insert(
                    (caller_raw, callee_raw),
                    (caller_id, callee_id, merged.clone()),
                );
            }
        }
    }

    let upsert_nodes: Vec<(String, ChronosNode)> = synthesized_nodes.into_values().collect();
    let node_symbols: Vec<ScipNodeSymbolUpdate> = node_symbol_updates
        .into_iter()
        .map(|(node_id, scip_symbol)| ScipNodeSymbolUpdate { node_id, scip_symbol })
        .collect();
    let nodes_annotated_total = node_symbols.len() + upsert_nodes.len();
    prune_ast_edges.sort_by(|a, b| a.from_id.cmp(&b.from_id).then_with(|| a.to_id.cmp(&b.to_id)));
    let upsert_edges: Vec<(NodeId, NodeId, ChronosEdge)> = upsert_edges_map.into_values().collect();

    let stale_files_vec: Vec<String> = stale_files.into_iter().collect();
    let meta = ScipReportMeta::default();
    let ingest_meta = ScipIngestMeta {
        ingested_at: Utc::now().to_rfc3339(),
        scip_files: per_file_summaries.iter().map(|s| s.scip_file.clone()).collect(),
        dialects: dialects_seen.into_iter().collect(),
        stale_files: stale_files_vec.clone(),
        nodes_annotated: nodes_annotated_total,
        scip_edges_upserted,
        ast_homonym_edges_pruned,
        rejected_paths,
        meta: meta.clone(),
    };
    let ingest_meta_json = serde_json::to_string(&ingest_meta).unwrap_or_else(|_| "{}".to_string());

    if let Some(s) = store {
        s.apply_scip_overlay(&ScipOverlayBatch {
            upsert_nodes: &upsert_nodes,
            node_symbols: &node_symbols,
            prune_ast_edges: &prune_ast_edges,
            upsert_edges: &upsert_edges,
            scip_ingest_meta_json: &ingest_meta_json,
        })?;
    }

    Ok(ScipIngestReport {
        scip_files_processed: per_file_summaries.len(),
        per_file: per_file_summaries,
        documents_processed,
        stale_documents: stale_files_vec.len(),
        stale_files: stale_files_vec,
        rejected_paths,
        nodes_annotated: nodes_annotated_total,
        scip_edges_upserted,
        ast_homonym_edges_pruned,
        ast_homonym_call_sites_pruned,
        unmatched_definitions,
        unmatched_calls,
        elapsed_ms: started.elapsed().as_millis() as u64,
        residual_unknowns,
        meta,
    })
}

fn load_indexed_hashes(
    store: Option<&dyn GraphStore>,
    options: &ScipIngestOptions,
) -> Result<HashMap<String, String>, ScipIngestError> {
    if let Some(ref map) = options.indexed_file_hashes {
        return Ok(map.clone());
    }
    if let Some(s) = store {
        return Ok(s
            .load_file_hashes()?
            .into_iter()
            .map(|(k, v)| (k, v.xxhash64))
            .collect());
    }
    Ok(HashMap::new())
}

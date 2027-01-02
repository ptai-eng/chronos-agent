//! # Call & Route Resolver for `ChronosGraph`
//!
//! Handles deferred/immediate AST module ingestion, cross-file precision call resolution
//! via `CandidateIndex`, cross-boundary HTTP route stitching, inbound-edge-preserving
//! multi-file replacement with 6-class rollback snapshots, and exact loop/degree metrics.

use chrono::{DateTime, Utc};
use petgraph::visit::EdgeRef;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::ast::ts_parser::{CallKind, ImportRef, ParsedModule};

pub use super::external_calls::normalize_http_route;
use super::resolver_index::{CallResolution, CandidateIndex};
use super::schema::{
    rewrite_node_id_file, ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance,
    FileCoverageRecord, NodeId, NodeKind, PendingCallRef, SourceLocation,
};
use super::store::FileHashRecord;

type PlannedCall = (NodeId, NodeId, ChronosEdge, bool);
type AddedUntouchedEdge = (NodeId, NodeId, EdgeKind, Option<ChronosEdge>);
type StructFieldMap = HashMap<String, Vec<(String, String, String)>>;
type LocalTypeMap = HashMap<String, Vec<(NodeId, String, String)>>;
type NodeMetricTuple = (u32, u32, u32, bool);

/// Incoming edge from an untouched file whose target symbol no longer exists after replacing `T`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DanglingInboundEdge {
    pub from_id: NodeId,
    pub missing_to_id: NodeId,
    pub kind: EdgeKind,
    pub provenance: EdgeProvenance,
    pub call_site_lines: Vec<usize>,
    pub call_loop_depth: u32,
    pub coverage_traced: bool,
}

/// Updated heuristics for an untouched neighbor whose call counts or SCC metrics changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeighborMetricUpdate {
    pub node_id: NodeId,
    pub fan_in: u32,
    pub fan_out: u32,
    pub transitive_loop_depth: u32,
    pub is_recursive: bool,
}

/// Summary returned by `ChronosGraph::replace_files_preserving_inbound`.
#[derive(Debug, Clone, Default)]
pub struct InboundReplaceReport {
    pub touched_files: Vec<String>,
    pub nodes_inserted: usize,
    pub edges_added: usize,
    pub reattached_inbound_edges: usize,
    pub dangling_inbound_edges: Vec<DanglingInboundEdge>,
    pub neighbor_updates: Vec<NeighborMetricUpdate>,
}

impl InboundReplaceReport {
    /// Return untouched affected neighbors' `(NodeId, fan_in, fan_out, transitive_loop_depth, is_recursive)`.
    pub fn neighbor_metric_updates(&self) -> Vec<(NodeId, u32, u32, u32, bool)> {
        self.neighbor_updates
            .iter()
            .map(|u| (u.node_id.clone(), u.fan_in, u.fan_out, u.transitive_loop_depth, u.is_recursive))
            .collect()
    }
}

/// Pre-transaction snapshot covering all 6 live state classes for atomic rollback across `T`:
/// (1) old nodes & all incident edges of `T`, (2) per-file resolver maps & parser unresolved counts,
/// (3) `pending_call_refs` of untouched files `B`, (4) counters & `last_parsed`,
/// (5) `pre_tx_file_hashes`, and (6) `(dirty_gen, persisted_gen)`.
#[derive(Debug, Clone)]
pub struct GraphFileBackup {
    pub touched_files: Vec<String>,
    pub old_nodes: Vec<ChronosNode>,
    pub old_incident_edges: Vec<(NodeId, NodeId, ChronosEdge)>,
    pub old_file_imports: HashMap<String, Vec<ImportRef>>,
    pub old_pending_import_refs: HashMap<String, Vec<ImportRef>>,
    pub old_file_coverage: HashMap<String, FileCoverageRecord>,
    pub old_file_struct_fields: StructFieldMap,
    pub old_file_local_types: LocalTypeMap,
    pub old_parser_unresolved_by_file: HashMap<String, usize>,
    untouched_pending_call_refs: Vec<PendingCallRef>,
    touched_pending_call_refs: Vec<PendingCallRef>,
    added_untouched_edges: Vec<AddedUntouchedEdge>,
    pub resolved_call_sites: usize,
    pub external_calls: usize,
    pub unresolved_call_sites: usize,
    pub last_parsed: Option<DateTime<Utc>>,
    pub pre_tx_file_hashes: Vec<FileHashRecord>,
    pub dirty_gen: u64,
    pub persisted_gen: u64,
}

impl GraphFileBackup {
    /// Number of untouched-file pending call refs snapshotted for rollback safety.
    pub fn untouched_pending_count(&self) -> usize {
        self.untouched_pending_call_refs.len()
    }

    /// Restore snapshotted nodes, edges, per-file maps, `pending_call_refs`, and counters,
    /// then recompute SCC loop depths, exact `fan_in`/`fan_out`/`cognitive_load`, and clear caches.
    pub fn restore_into(&self, graph: &mut ChronosGraph) {
        let touched_paths: HashSet<PathBuf> = self.touched_files.iter().map(PathBuf::from).collect();
        graph.remove_nodes_for_files(&touched_paths);
        for node in &self.old_nodes {
            graph.add_node(node.clone());
        }
        for (src, dst, edge) in &self.old_incident_edges {
            let _ = graph.add_edge(src, dst, edge.clone());
        }
        for (src, dst, kind, prev_edge) in &self.added_untouched_edges {
            let edge_id = match (graph.node_index.get(src), graph.node_index.get(dst)) {
                (Some(&s), Some(&d)) => graph
                    .graph
                    .edges_directed(s, petgraph::Direction::Outgoing)
                    .find(|e| e.target() == d && e.weight().kind == *kind)
                    .map(|e| e.id()),
                _ => None,
            };
            match (edge_id, prev_edge) {
                (Some(id), Some(old)) => graph.graph[id] = old.clone(),
                (Some(id), None) => {
                    graph.graph.remove_edge(id);
                }
                (None, Some(old)) => {
                    let _ = graph.add_edge(src, dst, old.clone());
                }
                (None, None) => {}
            }
        }
        for (k, v) in &self.old_file_imports {
            graph.file_imports.insert(k.clone(), v.clone());
        }
        graph.pending_import_refs = self.old_pending_import_refs.clone();
        for (k, v) in &self.old_file_coverage {
            graph.file_coverage.insert(k.clone(), v.clone());
        }
        for (k, v) in &self.old_file_struct_fields {
            graph.file_struct_fields.insert(k.clone(), v.clone());
        }
        for (k, v) in &self.old_file_local_types {
            graph.file_local_types.insert(k.clone(), v.clone());
        }
        for (k, &v) in &self.old_parser_unresolved_by_file {
            graph.parser_unresolved_by_file.insert(k.clone(), v);
        }
        graph.pending_call_refs = self
            .untouched_pending_call_refs
            .iter()
            .chain(self.touched_pending_call_refs.iter())
            .cloned()
            .collect();
        graph.resolved_call_sites = self.resolved_call_sites;
        graph.external_calls = self.external_calls;
        graph.unresolved_call_sites = self.unresolved_call_sites;
        graph.last_parsed = self.last_parsed;
        graph.refresh_topology_metrics();
    }
}

struct PendingPlan {
    planned_calls: Vec<PlannedCall>,
    recursive_callers: Vec<NodeId>,
    external_count: usize,
    unresolved_count: usize,
    still_pending: Vec<PendingCallRef>,
}

fn pending_sort_key(p: &PendingCallRef) -> (&str, &str, usize, &str, Option<&str>, u8, u32) {
    let cr = &p.call_ref;
    (
        &p.file_norm,
        &p.caller_id.0,
        cr.call_site_line,
        &cr.callee_name,
        cr.qualifier.as_deref(),
        cr.call_kind as u8,
        cr.enclosing_loop_depth,
    )
}

fn is_route_call(item: &PendingCallRef) -> bool {
    item.call_ref.call_kind == CallKind::Route || item.call_ref.callee_name.starts_with("ROUTE::")
}

fn resolve_route_targets<'a>(
    index: &'a CandidateIndex<'_>,
    item: &PendingCallRef,
) -> Option<&'a [NodeId]> {
    let raw = item
        .call_ref
        .callee_name
        .strip_prefix("ROUTE::")
        .unwrap_or(item.call_ref.callee_name.as_str());
    index.route_to_ids.get(&normalize_http_route(raw)?).map(Vec::as_slice)
}

fn count_pending_classifications(graph: &ChronosGraph, pending: &[PendingCallRef]) -> (usize, usize) {
    let live: Vec<PendingCallRef> = pending
        .iter()
        .filter(|i| graph.node_index.contains_key(&i.caller_id))
        .cloned()
        .collect();
    if live.is_empty() {
        return (0, 0);
    }
    let index = CandidateIndex::build_for_pending(graph, &live);
    let (mut ext, mut unres) = (0usize, 0usize);
    for item in &live {
        if is_route_call(item) {
            if resolve_route_targets(&index, item).is_none() {
                unres += 1;
            }
            continue;
        }
        match index.resolve(item) {
            CallResolution::Resolved(_) | CallResolution::DropMacro => {}
            CallResolution::External => ext += 1,
            CallResolution::Unresolved => unres += 1,
        }
    }
    (ext, unres)
}

fn resolve_pending_plan(graph: &ChronosGraph, mut pending: Vec<PendingCallRef>) -> PendingPlan {
    pending.retain(|item| graph.node_index.contains_key(&item.caller_id));
    pending.sort_unstable_by(|a, b| pending_sort_key(a).cmp(&pending_sort_key(b)));
    let (mut planned_calls, mut recursive_callers, mut still_pending) = (Vec::new(), Vec::new(), Vec::new());
    let (mut external_count, mut unresolved_count) = (0usize, 0usize);
    if !pending.is_empty() {
        let index = CandidateIndex::build_for_pending(graph, &pending);
        for item in pending {
            let (caller, cr) = (&item.caller_id, &item.call_ref);
            if is_route_call(&item) {
                if let Some(targets) = resolve_route_targets(&index, &item) {
                    let is_test = index.test_ids.contains(caller);
                    for target_id in targets.iter().filter(|t| *t != caller) {
                        planned_calls.push((
                            caller.clone(),
                            target_id.clone(),
                            ChronosEdge {
                                kind: EdgeKind::Calls,
                                call_site_line: Some(cr.call_site_line),
                                call_site_lines: vec![cr.call_site_line],
                                call_loop_depth: cr.enclosing_loop_depth,
                                coverage_traced: is_test,
                                provenance: EdgeProvenance::Ast,
                            },
                            false,
                        ));
                    }
                    continue;
                }
                unresolved_count += 1;
                still_pending.push(item);
                continue;
            }
            match index.resolve(&item) {
                CallResolution::Resolved(callee) => {
                    if caller == &callee {
                        recursive_callers.push(caller.clone());
                    }
                    let is_test = index.test_ids.contains(caller);
                    planned_calls.push((
                        caller.clone(),
                        callee,
                        ChronosEdge {
                            kind: EdgeKind::Calls,
                            call_site_line: Some(cr.call_site_line),
                            call_site_lines: vec![cr.call_site_line],
                            call_loop_depth: cr.enclosing_loop_depth,
                            coverage_traced: is_test,
                            provenance: EdgeProvenance::Ast,
                        },
                        is_test,
                    ));
                }
                CallResolution::External => {
                    external_count += 1;
                    still_pending.push(item);
                }
                CallResolution::Unresolved => {
                    unresolved_count += 1;
                    still_pending.push(item);
                }
                CallResolution::DropMacro => {}
            }
        }
    }
    PendingPlan { planned_calls, recursive_callers, external_count, unresolved_count, still_pending }
}

fn snapshot_untouched_edge(
    graph: &ChronosGraph,
    untouched: &HashMap<NodeId, NodeMetricTuple>,
    added: &mut Vec<AddedUntouchedEdge>,
    src: &NodeId,
    dst: &NodeId,
    kind: &EdgeKind,
) {
    if untouched.contains_key(src)
        && untouched.contains_key(dst)
        && !added.iter().any(|(s, d, k, _)| s == src && d == dst && k == kind)
    {
        added.push((src.clone(), dst.clone(), kind.clone(), graph.get_edge(src, dst, kind).cloned()));
    }
}

impl ChronosGraph {
    /// Pre-allocate petgraph node/edge storage before bulk hydration from SQLite.
    pub fn reserve_capacity(&mut self, nodes: usize, edges: usize) {
        self.graph.reserve_nodes(nodes);
        self.graph.reserve_edges(edges);
        self.node_index.reserve(nodes);
    }

    /// Insert a node during bulk store loading without per-node cache lock invalidation.
    #[inline]
    pub fn insert_loaded_node(&mut self, node: ChronosNode) {
        let id = node.id.clone();
        if let Some(&existing_idx) = self.node_index.get(&id) {
            self.graph[existing_idx] = node;
        } else {
            let idx = self.graph.add_node(node);
            self.node_index.insert(id, idx);
        }
    }

    /// Insert a deduplicated edge during bulk store loading (caller guarantees PK uniqueness).
    #[inline]
    pub fn insert_loaded_edge(&mut self, from: &NodeId, to: &NodeId, edge: ChronosEdge) -> bool {
        if let (Some(&f), Some(&t)) = (self.node_index.get(from), self.node_index.get(to)) {
            self.graph.add_edge(f, t, edge);
            true
        } else {
            false
        }
    }

    /// Insert a deduplicated edge by borrowed node ID slices (zero String allocations on bulk load).
    #[inline]
    pub fn insert_loaded_edge_str(&mut self, from: &str, to: &str, edge: ChronosEdge) -> bool {
        if let (Some(&f), Some(&t)) = (self.node_index.get(from), self.node_index.get(to)) {
            self.graph.add_edge(f, t, edge);
            true
        } else {
            false
        }
    }

    /// Finalize bulk store loading by invalidating memoized caches once.
    pub fn finish_bulk_load(&mut self) {
        self.invalidate_caches();
    }

    /// Collect all edges incident to any node in `target_ids` in O(deg) without cloning the graph.
    pub fn incident_edges_for_ids(
        &self,
        target_ids: &HashSet<NodeId>,
    ) -> Vec<(NodeId, NodeId, ChronosEdge)> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for id in target_ids {
            let Some(&idx) = self.node_index.get(id) else { continue; };
            for dir in [petgraph::Direction::Outgoing, petgraph::Direction::Incoming] {
                for e in self.graph.edges_directed(idx, dir) {
                    if seen.insert(e.id()) {
                        out.push((
                            self.graph[e.source()].id.clone(),
                            self.graph[e.target()].id.clone(),
                            e.weight().clone(),
                        ));
                    }
                }
            }
        }
        out
    }

    /// Ingest all symbols, imports, type hints, and pending calls from `parsed` WITHOUT
    /// triggering cross-file resolution. Intended for bulk workspace indexing loops followed
    /// by a single `resolve_pending_calls_and_routes()` pass (eliminating O(F^2) parse bias).
    pub fn ingest_parsed_module_deferred(&mut self, parsed: &ParsedModule) -> usize {
        let file_norm = self.normalize_file_path(&parsed.file_path);
        let rel_path = PathBuf::from(&file_norm);
        self.pending_call_refs.retain(|p| p.file_norm != file_norm);

        let mut id_remap: HashMap<NodeId, NodeId> = HashMap::new();
        let mut module_caller_map: HashMap<String, NodeId> = HashMap::new();
        let mut inserted = 0usize;
        for raw_node in parsed.all_nodes() {
            let mut node = raw_node.clone();
            let old_id = node.id.clone();
            let new_id = rewrite_node_id_file(&old_id, &node.kind, &node.name, &file_norm);
            node.id = new_id.clone();
            node.location.file = rel_path.clone();
            id_remap.insert(old_id, new_id.clone());
            module_caller_map.insert(node.name.clone(), new_id.clone());
            if !node.qualified_name.is_empty() {
                module_caller_map.insert(node.qualified_name.clone(), new_id);
            }
            self.add_node(node);
            inserted += 1;
        }
        let file_id = NodeId::file(&file_norm);
        if !self.node_index.contains_key(&file_id) {
            let file_name = std::path::Path::new(&file_norm)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&file_norm);
            let max_end_line = parsed
                .all_nodes()
                .iter()
                .map(|n| n.location.end_line)
                .max()
                .unwrap_or(1)
                .max(parsed.sloc)
                .max(1);
            self.add_node(ChronosNode::new(
                file_id,
                NodeKind::File,
                file_name,
                file_norm.as_str(),
                SourceLocation::lines(&file_norm, 1, max_end_line),
            ));
        }
        for (raw_from, raw_to) in &parsed.exposes_edges {
            let from_id = id_remap.get(raw_from).cloned().unwrap_or_else(|| raw_from.clone());
            let to_id = id_remap.get(raw_to).cloned().unwrap_or_else(|| raw_to.clone());
            let _ = self.add_edge(&from_id, &to_id, ChronosEdge::new(EdgeKind::Exposes));
        }
        if parsed.import_refs.is_empty() {
            self.file_imports.remove(&file_norm);
        } else {
            self.file_imports.insert(file_norm.clone(), parsed.import_refs.clone());
        }
        if parsed.struct_fields.is_empty() {
            self.file_struct_fields.remove(&file_norm);
        } else {
            self.file_struct_fields.insert(file_norm.clone(), parsed.struct_fields.clone());
        }
        if parsed.local_types.is_empty() {
            self.file_local_types.remove(&file_norm);
        } else {
            let remapped = parsed
                .local_types
                .iter()
                .map(|(cid, var, ty)| {
                    (id_remap.get(cid).cloned().unwrap_or_else(|| cid.clone()), var.clone(), ty.clone())
                })
                .collect();
            self.file_local_types.insert(file_norm.clone(), remapped);
        }
        if parsed.unresolved_call_sites > 0 {
            self.parser_unresolved_by_file.insert(file_norm.clone(), parsed.unresolved_call_sites);
        } else {
            self.parser_unresolved_by_file.remove(&file_norm);
        }
        for call_ref in &parsed.call_refs {
            let caller_id = call_ref
                .caller_id
                .as_ref()
                .map(|id| id_remap.get(id).cloned().unwrap_or_else(|| id.clone()))
                .filter(|id| self.node_index.contains_key(id))
                .or_else(|| module_caller_map.get(&call_ref.caller_name).cloned());
            if let Some(caller_id) = caller_id {
                let mut cr = call_ref.clone();
                cr.caller_id = Some(caller_id.clone());
                self.pending_call_refs.push(PendingCallRef { caller_id, file_norm: file_norm.clone(), call_ref: cr });
            }
        }
        self.last_parsed = Some(Utc::now());
        inserted
    }

    /// Ingest a `ParsedModule` and immediately run `resolve_pending_calls_and_routes()`.
    pub fn ingest_parsed_module(&mut self, parsed: &ParsedModule) -> (usize, usize) {
        let inserted = self.ingest_parsed_module_deferred(parsed);
        (inserted, self.resolve_pending_calls_and_routes())
    }

    fn apply_pending_plan(
        &mut self,
        plan: PendingPlan,
        pre_untouched: Option<&HashMap<NodeId, NodeMetricTuple>>,
        added_untouched: &mut Vec<AddedUntouchedEdge>,
    ) -> (usize, usize, usize, Vec<PendingCallRef>) {
        for caller in plan.recursive_callers {
            if let Some(node) = self.get_node_mut(&caller) {
                node.heuristics.is_recursive = true;
            }
        }
        let mut edges_added = 0usize;
        for (caller, callee, call_edge, is_test) in plan.planned_calls {
            let (line, loop_depth) = (call_edge.call_site_line, call_edge.call_loop_depth);
            if let Some(pre) = pre_untouched {
                snapshot_untouched_edge(self, pre, added_untouched, &caller, &callee, &call_edge.kind);
            }
            if self.add_edge(&caller, &callee, call_edge).is_ok() {
                edges_added += 1;
            }
            if caller != callee && is_test {
                if let Some(pre) = pre_untouched {
                    snapshot_untouched_edge(self, pre, added_untouched, &caller, &callee, &EdgeKind::Tests);
                }
                let _ = self.add_edge(
                    &caller,
                    &callee,
                    ChronosEdge {
                        kind: EdgeKind::Tests,
                        call_site_line: line,
                        call_site_lines: line.into_iter().collect(),
                        call_loop_depth: loop_depth,
                        coverage_traced: true,
                        provenance: EdgeProvenance::Ast,
                    },
                );
            }
        }
        (edges_added, plan.external_count, plan.unresolved_count, plan.still_pending)
    }

    fn count_resolved_call_sites(&self) -> usize {
        self.graph
            .edge_weights()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| e.call_site_lines.len().max(1))
            .sum()
    }

    /// Resolve all pending cross-file calls and HTTP routes, then refresh exact topology metrics.
    pub fn resolve_pending_calls_and_routes(&mut self) -> usize {
        let pending = std::mem::take(&mut self.pending_call_refs);
        let plan = resolve_pending_plan(self, pending);
        let mut ignored = Vec::new();
        let (edges_added, ext, unres, still_pending) =
            self.apply_pending_plan(plan, None, &mut ignored);
        let parser_unres: usize = self.parser_unresolved_by_file.values().sum();
        self.resolved_call_sites = self.count_resolved_call_sites();
        self.external_calls = ext;
        self.unresolved_call_sites = unres.saturating_add(parser_unres);
        self.pending_call_refs = still_pending;
        let _ = super::import_resolver::resolve_file_imports(self, None);
        self.refresh_topology_metrics();
        edges_added
    }

    /// Replace touched files `T` with `parsed_files`, re-attaching surviving incoming edges
    /// (preserving `Ast`/`Scip`/`Lsp` provenance), preserving baseline counters when
    /// `pending_call_refs` lacks untouched files (e.g. cold SQLite reload), and returning
    /// a complete 6-class `GraphFileBackup` for atomic rollback.
    pub fn replace_files_preserving_inbound(
        &mut self,
        parsed_files: &[ParsedModule],
        pre_tx_file_hashes: Vec<FileHashRecord>,
        session_gens: (u64, u64),
    ) -> (GraphFileBackup, InboundReplaceReport) {
        let mut touched_files: Vec<String> =
            parsed_files.iter().map(|p| self.normalize_file_path(&p.file_path)).collect();
        touched_files.sort_unstable();
        touched_files.dedup();
        let touched_set: HashSet<String> = touched_files.iter().cloned().collect();

        // (1) Touched nodes, incident edges, and untouched node baseline metrics.
        let (mut old_nodes, mut old_touched_ids, mut pre_untouched) =
            (Vec::new(), HashSet::new(), HashMap::new());
        for node in self.graph.node_weights() {
            let norm = self.normalize_file_path(&node.location.file);
            if touched_set.contains(&norm) {
                old_touched_ids.insert(node.id.clone());
                old_nodes.push(node.clone());
            } else {
                let h = &node.heuristics;
                pre_untouched.insert(
                    node.id.clone(),
                    (h.fan_in, h.fan_out, h.transitive_loop_depth, h.is_recursive),
                );
            }
        }
        old_nodes.sort_unstable_by(|a, b| a.id.0.cmp(&b.id.0));
        let old_incident_edges = self.incident_edges_for_ids(&old_touched_ids);
        let external_inbound: Vec<(NodeId, NodeId, ChronosEdge)> = old_incident_edges
            .iter()
            .filter(|(src, dst, _)| !old_touched_ids.contains(src) && old_touched_ids.contains(dst))
            .cloned()
            .collect();

        // (2) Per-file resolver metadata, coverage records & parser unresolved counts for `T`.
        let (mut old_file_imports, mut old_file_struct_fields, mut old_file_local_types) =
            (HashMap::new(), HashMap::new(), HashMap::new());
        let mut old_file_coverage = HashMap::new();
        let mut old_parser_unresolved_by_file = HashMap::new();
        let old_pending_import_refs = self.pending_import_refs.clone();
        for f in &touched_files {
            if let Some(v) = self.file_imports.get(f) {
                old_file_imports.insert(f.clone(), v.clone());
            }
            if let Some(v) = self.file_coverage.get(f) {
                old_file_coverage.insert(f.clone(), v.clone());
            }
            if let Some(v) = self.file_struct_fields.get(f) {
                old_file_struct_fields.insert(f.clone(), v.clone());
            }
            if let Some(v) = self.file_local_types.get(f) {
                old_file_local_types.insert(f.clone(), v.clone());
            }
            if let Some(&c) = self.parser_unresolved_by_file.get(f) {
                old_parser_unresolved_by_file.insert(f.clone(), c);
            }
        }

        // (3)-(4) Partition pending refs and snapshot counters/timestamp.
        let (touched_pending, untouched_pending): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.pending_call_refs)
                .into_iter()
                .partition(|p| touched_set.contains(&p.file_norm));
        let (pre_resolved, pre_external, pre_unresolved, pre_last_parsed) = (
            self.resolved_call_sites,
            self.external_calls,
            self.unresolved_call_sites,
            self.last_parsed,
        );
        let pre_parser_total: usize = self.parser_unresolved_by_file.values().sum();
        let pre_pending_len = touched_pending.len().saturating_add(untouched_pending.len());
        let covers_untouched = if pre_untouched.is_empty() {
            true
        } else if untouched_pending.is_empty()
            && (pre_external > 0 || pre_unresolved > pre_parser_total)
        {
            false
        } else {
            pre_external.saturating_add(pre_unresolved)
                <= pre_pending_len.saturating_add(pre_parser_total)
        };
        let (baseline_ext, baseline_unres) = if covers_untouched {
            (0usize, 0usize)
        } else {
            let (old_t_ext, old_t_unres) = count_pending_classifications(self, &touched_pending);
            let (old_b_ext, old_b_unres) = count_pending_classifications(self, &untouched_pending);
            (
                pre_external.saturating_sub(old_t_ext.saturating_add(old_b_ext)),
                pre_unresolved.saturating_sub(
                    old_t_unres.saturating_add(old_b_unres).saturating_add(pre_parser_total),
                ),
            )
        };

        let mut added_untouched_edges = Vec::new();
        let mut report = InboundReplaceReport { touched_files: touched_files.clone(), ..Default::default() };
        if parsed_files.is_empty() {
            self.pending_call_refs =
                untouched_pending.iter().chain(touched_pending.iter()).cloned().collect();
        } else {
            let touched_paths: HashSet<PathBuf> = touched_files.iter().map(PathBuf::from).collect();
            self.remove_nodes_for_files(&touched_paths);
            for parsed in parsed_files {
                report.nodes_inserted += self.ingest_parsed_module_deferred(parsed);
            }
            self.pending_call_refs.extend(untouched_pending.iter().cloned());

            let pending = std::mem::take(&mut self.pending_call_refs);
            let plan = resolve_pending_plan(self, pending);
            let (edges_added, ext, unres, still_pending) =
                self.apply_pending_plan(plan, Some(&pre_untouched), &mut added_untouched_edges);
            report.edges_added = edges_added;

            for (src, dst, edge) in &external_inbound {
                if self.node_index.contains_key(src) && self.node_index.contains_key(dst) {
                    let _ = self.add_edge(src, dst, edge.clone());
                    report.reattached_inbound_edges += 1;
                } else {
                    report.dangling_inbound_edges.push(DanglingInboundEdge {
                        from_id: src.clone(),
                        missing_to_id: dst.clone(),
                        kind: edge.kind.clone(),
                        provenance: edge.provenance,
                        call_site_lines: edge.all_call_site_lines(),
                        call_loop_depth: edge.call_loop_depth,
                        coverage_traced: edge.coverage_traced,
                    });
                }
            }

            let new_parser_total: usize = self.parser_unresolved_by_file.values().sum();
            self.resolved_call_sites = self.count_resolved_call_sites();
            self.external_calls = baseline_ext.saturating_add(ext);
            self.unresolved_call_sites =
                baseline_unres.saturating_add(unres).saturating_add(new_parser_total);
            self.pending_call_refs = still_pending;
            report.edges_added +=
                super::import_resolver::resolve_file_imports(self, Some(&touched_set));
            self.last_parsed = Some(Utc::now());
            self.refresh_topology_metrics();

            for (node_id, old_m) in &pre_untouched {
                if let Some(node) = self.get_node(node_id) {
                    let h = &node.heuristics;
                    if (h.fan_in, h.fan_out, h.transitive_loop_depth, h.is_recursive) != *old_m {
                        report.neighbor_updates.push(NeighborMetricUpdate {
                            node_id: node_id.clone(),
                            fan_in: h.fan_in,
                            fan_out: h.fan_out,
                            transitive_loop_depth: h.transitive_loop_depth,
                            is_recursive: h.is_recursive,
                        });
                    }
                }
            }
            report.neighbor_updates.sort_unstable_by(|a, b| a.node_id.0.cmp(&b.node_id.0));
        }

        let backup = GraphFileBackup {
            touched_files,
            old_nodes,
            old_incident_edges,
            old_file_imports,
            old_pending_import_refs,
            old_file_coverage,
            old_file_struct_fields,
            old_file_local_types,
            old_parser_unresolved_by_file,
            untouched_pending_call_refs: untouched_pending,
            touched_pending_call_refs: touched_pending,
            added_untouched_edges,
            resolved_call_sites: pre_resolved,
            external_calls: pre_external,
            unresolved_call_sites: pre_unresolved,
            last_parsed: pre_last_parsed,
            pre_tx_file_hashes,
            dirty_gen: session_gens.0,
            persisted_gen: session_gens.1,
        };
        (backup, report)
    }

    /// Recompute SCC `transitive_loop_depth`/`is_recursive`, exact `fan_in`/`fan_out`
    /// (removing the prior monotonic `max()` latch), `cognitive_load`, and clear caches.
    fn refresh_topology_metrics(&mut self) {
        self.recompute_transitive_loop_depths_scc();
        for idx in self.graph.node_indices() {
            let fin = self
                .graph
                .edges_directed(idx, petgraph::Direction::Incoming)
                .filter(|e| e.weight().kind == EdgeKind::Calls)
                .count() as u32;
            let fout = self
                .graph
                .edges_directed(idx, petgraph::Direction::Outgoing)
                .filter(|e| e.weight().kind == EdgeKind::Calls)
                .count() as u32;
            let node = &mut self.graph[idx];
            node.heuristics.fan_in = fin;
            node.heuristics.fan_out = fout;
            node.heuristics.compute_cognitive_load();
        }
        self.invalidate_caches();
    }
}

//! # Call & Route Resolver for `ChronosGraph`
//!
//! Handles deferred/immediate AST module ingestion, cross-file precision call resolution
//! via `CandidateIndex`, cross-boundary HTTP route stitching, and loop-depth propagation.

use chrono::Utc;
use petgraph::visit::EdgeRef;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use crate::ast::ts_parser::{CallKind, ParsedModule};

pub use super::external_calls::normalize_http_route;
use super::resolver_index::{CallResolution, CandidateIndex};
use super::schema::{
    rewrite_node_id_file, ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, NodeId,
    PendingCallRef,
};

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
            let Some(&idx) = self.node_index.get(id) else {
                continue;
            };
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
        // Clear any stale pending call refs for this file so re-ingesting never duplicates counts.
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

        for (raw_from, raw_to) in &parsed.exposes_edges {
            let from_id = id_remap
                .get(raw_from)
                .cloned()
                .unwrap_or_else(|| raw_from.clone());
            let to_id = id_remap
                .get(raw_to)
                .cloned()
                .unwrap_or_else(|| raw_to.clone());
            let _ = self.add_edge(&from_id, &to_id, ChronosEdge::new(EdgeKind::Exposes));
        }

        if parsed.import_refs.is_empty() {
            self.file_imports.remove(&file_norm);
        } else {
            self.file_imports
                .insert(file_norm.clone(), parsed.import_refs.clone());
        }
        if parsed.struct_fields.is_empty() {
            self.file_struct_fields.remove(&file_norm);
        } else {
            self.file_struct_fields
                .insert(file_norm.clone(), parsed.struct_fields.clone());
        }
        if parsed.local_types.is_empty() {
            self.file_local_types.remove(&file_norm);
        } else {
            let remapped_locals = parsed
                .local_types
                .iter()
                .map(|(cid, var, ty)| {
                    let mapped_id = id_remap.get(cid).cloned().unwrap_or_else(|| cid.clone());
                    (mapped_id, var.clone(), ty.clone())
                })
                .collect();
            self.file_local_types
                .insert(file_norm.clone(), remapped_locals);
        }
        if parsed.unresolved_call_sites > 0 {
            self.parser_unresolved_by_file
                .insert(file_norm.clone(), parsed.unresolved_call_sites);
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
                self.pending_call_refs.push(PendingCallRef {
                    caller_id,
                    file_norm: file_norm.clone(),
                    call_ref: cr,
                });
            }
        }

        self.last_parsed = Some(Utc::now());
        inserted
    }

    /// Ingest a `ParsedModule` and immediately run `resolve_pending_calls_and_routes()`.
    /// Preserved for single-file callers and unit tests; bulk loops should use
    /// `ingest_parsed_module_deferred` followed by one `resolve_pending_calls_and_routes()`.
    pub fn ingest_parsed_module(&mut self, parsed: &ParsedModule) -> (usize, usize) {
        let inserted = self.ingest_parsed_module_deferred(parsed);
        let edges_added = self.resolve_pending_calls_and_routes();
        (inserted, edges_added)
    }

    /// Resolve all pending cross-file function calls and cross-boundary HTTP `ApiRoute` calls
    /// using the 4-tier `CandidateIndex`, propagate loop depth, and refresh `fan_in`/`fan_out`.
    pub fn resolve_pending_calls_and_routes(&mut self) -> usize {
        let mut pending = std::mem::take(&mut self.pending_call_refs);
        pending.retain(|item| self.node_index.contains_key(&item.caller_id));
        pending.sort_unstable_by(|a, b| {
            a.file_norm
                .cmp(&b.file_norm)
                .then_with(|| a.caller_id.0.cmp(&b.caller_id.0))
                .then_with(|| a.call_ref.call_site_line.cmp(&b.call_ref.call_site_line))
                .then_with(|| a.call_ref.callee_name.cmp(&b.call_ref.callee_name))
                .then_with(|| a.call_ref.qualifier.cmp(&b.call_ref.qualifier))
                .then_with(|| (a.call_ref.call_kind as u8).cmp(&(b.call_ref.call_kind as u8)))
                .then_with(|| {
                    a.call_ref
                        .enclosing_loop_depth
                        .cmp(&b.call_ref.enclosing_loop_depth)
                })
        });

        // Phase 1: Pure read-only resolution borrowing `&self.file_imports` (zero cloning).
        let mut planned_calls: Vec<(NodeId, NodeId, ChronosEdge, bool)> = Vec::new();
        let mut recursive_callers: Vec<NodeId> = Vec::new();
        let mut external_count = 0usize;
        let mut unresolved_count = 0usize;
        let mut still_pending: Vec<PendingCallRef> = Vec::new();

        if !pending.is_empty() {
            let index = CandidateIndex::build_for_pending(self, &pending);
            for item in pending {
                let caller = &item.caller_id;
                let cr = &item.call_ref;

                // Tier 0a: Cross-boundary HTTP route calls (`CallKind::Route` or `"ROUTE::..."`)
                if cr.call_kind == CallKind::Route || cr.callee_name.starts_with("ROUTE::") {
                    let route_str = cr
                        .callee_name
                        .strip_prefix("ROUTE::")
                        .unwrap_or(cr.callee_name.as_str());
                    if let Some(norm) = normalize_http_route(route_str) {
                        if let Some(targets) = index.route_to_ids.get(&norm) {
                            let is_test = index.test_ids.contains(caller);
                            for target_id in targets {
                                if caller != target_id {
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
                            }
                            continue;
                        }
                    }
                    unresolved_count += 1;
                    still_pending.push(item);
                    continue;
                }

                // Tiers 0b..3: Precision symbol resolution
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

        // Phase 2: Apply resolved edges & recompute exact site counts without double-counting.
        for caller in recursive_callers {
            if let Some(node) = self.get_node_mut(&caller) {
                node.heuristics.is_recursive = true;
            }
        }

        let mut edges_added = 0usize;
        for (caller, callee, call_edge, is_test) in planned_calls {
            let line = call_edge.call_site_line;
            let loop_depth = call_edge.call_loop_depth;
            if self.add_edge(&caller, &callee, call_edge).is_ok() {
                edges_added += 1;
            }
            if caller != callee && is_test {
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

        let parser_unresolved: usize = self.parser_unresolved_by_file.values().sum();
        self.resolved_call_sites = self
            .graph
            .edge_weights()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| e.call_site_lines.len().max(1))
            .sum();
        self.external_calls = external_count;
        self.unresolved_call_sites = unresolved_count + parser_unresolved;
        self.pending_call_refs = still_pending;

        self.recompute_transitive_loop_depths_scc();

        // Refresh fan_in / fan_out directly via petgraph adjacency iterators (zero Vec allocations).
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
            node.heuristics.fan_out = node.heuristics.fan_out.max(fout);
            node.heuristics.compute_cognitive_load();
        }

        self.invalidate_caches();
        edges_added
    }
}

//! # Call & Route Resolver for `ChronosGraph`
//!
//! Handles deferred/immediate AST module ingestion, cross-file precision call resolution
//! via `CandidateIndex`, cross-boundary HTTP route stitching, and loop-depth propagation.

use chrono::Utc;
use std::collections::HashMap;

use crate::ast::ts_parser::{CallKind, ParsedModule};

pub use super::external_calls::normalize_http_route;
use super::resolver_index::{CallResolution, CandidateIndex};
use super::schema::{ChronosEdge, ChronosGraph, EdgeKind, NodeId, PendingCallRef};

impl ChronosGraph {
    /// Ingest all symbols, imports, type hints, and pending calls from `parsed` WITHOUT
    /// triggering cross-file resolution. Intended for bulk workspace indexing loops followed
    /// by a single `resolve_pending_calls_and_routes()` pass (eliminating O(F^2) parse bias).
    pub fn ingest_parsed_module_deferred(&mut self, parsed: &ParsedModule) -> usize {
        let mut inserted = 0usize;
        for node in parsed.all_nodes() {
            self.add_node(node.clone());
            inserted += 1;
        }

        let file_norm = parsed.file_path.to_string_lossy().replace('\\', "/");
        if !parsed.import_refs.is_empty() {
            self.file_imports
                .insert(file_norm.clone(), parsed.import_refs.clone());
        }
        if !parsed.struct_fields.is_empty() {
            self.file_struct_fields
                .insert(file_norm.clone(), parsed.struct_fields.clone());
        }
        if !parsed.local_types.is_empty() {
            self.file_local_types
                .insert(file_norm.clone(), parsed.local_types.clone());
        }
        if parsed.unresolved_call_sites > 0 {
            self.parser_unresolved_by_file
                .insert(file_norm.clone(), parsed.unresolved_call_sites);
        }

        let mut module_caller_map: HashMap<String, NodeId> = HashMap::new();
        for node in parsed.all_nodes() {
            module_caller_map.insert(node.name.clone(), node.id.clone());
            if !node.qualified_name.is_empty() {
                module_caller_map.insert(node.qualified_name.clone(), node.id.clone());
            }
        }

        for call_ref in &parsed.call_refs {
            let caller_id = call_ref
                .caller_id
                .clone()
                .filter(|id| self.node_index.contains_key(id))
                .or_else(|| module_caller_map.get(&call_ref.caller_name).cloned());
            if let Some(caller_id) = caller_id {
                self.pending_call_refs.push(PendingCallRef {
                    caller_id,
                    file_norm: file_norm.clone(),
                    call_ref: call_ref.clone(),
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
        let index = CandidateIndex::build(self);
        let pending = std::mem::take(&mut self.pending_call_refs);

        let mut edges_added = 0usize;
        let mut external_count = 0usize;
        let mut unresolved_count = 0usize;
        let mut still_pending: Vec<PendingCallRef> = Vec::new();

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
                        for target_id in targets {
                            if caller != target_id {
                                let edge = ChronosEdge {
                                    kind: EdgeKind::Calls,
                                    call_site_line: Some(cr.call_site_line),
                                    call_site_lines: vec![cr.call_site_line],
                                    call_loop_depth: cr.enclosing_loop_depth,
                                    coverage_traced: index.test_ids.contains(caller),
                                };
                                if self.add_edge(caller, target_id, edge).is_ok() {
                                    edges_added += 1;
                                    self.resolved_call_sites += 1;
                                }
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
                        if let Some(node) = self.get_node_mut(caller) {
                            node.heuristics.is_recursive = true;
                        }
                    }
                    let call_edge = ChronosEdge {
                        kind: EdgeKind::Calls,
                        call_site_line: Some(cr.call_site_line),
                        call_site_lines: vec![cr.call_site_line],
                        call_loop_depth: cr.enclosing_loop_depth,
                        coverage_traced: index.test_ids.contains(caller),
                    };
                    if self.add_edge(caller, &callee, call_edge).is_ok() {
                        edges_added += 1;
                        self.resolved_call_sites += 1;
                    }
                    if caller != &callee && index.test_ids.contains(caller) {
                        let _ = self.add_edge(
                            caller,
                            &callee,
                            ChronosEdge {
                                kind: EdgeKind::Tests,
                                call_site_line: Some(cr.call_site_line),
                                call_site_lines: vec![cr.call_site_line],
                                call_loop_depth: cr.enclosing_loop_depth,
                                coverage_traced: true,
                            },
                        );
                    }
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

        let parser_unresolved: usize = self.parser_unresolved_by_file.values().sum();
        self.external_calls = external_count;
        self.unresolved_call_sites = unresolved_count + parser_unresolved;
        self.pending_call_refs = still_pending;

        self.propagate_loop_depths_legacy();

        // Refresh fan_in / fan_out on nodes
        let all_ids: Vec<NodeId> = self.node_index.keys().cloned().collect();
        for id in all_ids {
            let fin = self.callers_of(&id).len() as u32;
            let fout = self.callees_of(&id).len() as u32;
            if let Some(node) = self.get_node_mut(&id) {
                node.heuristics.fan_in = fin;
                node.heuristics.fan_out = node.heuristics.fan_out.max(fout);
                node.heuristics.compute_cognitive_load();
            }
        }

        self.invalidate_caches();
        edges_added
    }

    fn propagate_loop_depths_legacy(&mut self) {
        let all_ids: Vec<NodeId> = self.node_index.keys().cloned().collect();
        for id in &all_ids {
            if let Some(node) = self.get_node_mut(id) {
                if node.heuristics.transitive_loop_depth < node.heuristics.loop_depth {
                    node.heuristics.transitive_loop_depth = node.heuristics.loop_depth;
                }
            }
        }
        for _ in 0..4 {
            let mut updates: Vec<(NodeId, u32, bool)> = Vec::new();
            for id in &all_ids {
                let Some(caller_node) = self.get_node(id) else {
                    continue;
                };
                let own_depth = caller_node.heuristics.loop_depth;
                let mut max_callee_trans = 0u32;
                let mut mutual_rec = caller_node.heuristics.is_recursive;

                for callee in self.callees_of(id) {
                    if &callee.id == id {
                        mutual_rec = true;
                        continue;
                    }
                    max_callee_trans =
                        max_callee_trans.max(callee.heuristics.transitive_loop_depth);
                    if self.callees_of(&callee.id).iter().any(|c| &c.id == id) {
                        mutual_rec = true;
                    }
                }
                let candidate = (own_depth + max_callee_trans).min(10);
                if candidate > caller_node.heuristics.transitive_loop_depth
                    || mutual_rec != caller_node.heuristics.is_recursive
                {
                    updates.push((
                        id.clone(),
                        candidate.max(caller_node.heuristics.transitive_loop_depth),
                        mutual_rec,
                    ));
                }
            }
            if updates.is_empty() {
                break;
            }
            for (id, new_trans, rec) in updates {
                if let Some(node) = self.get_node_mut(&id) {
                    node.heuristics.transitive_loop_depth = new_trans;
                    node.heuristics.is_recursive = rec;
                }
            }
        }
    }
}

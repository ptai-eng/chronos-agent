//! # Call & Route Resolver for `ChronosGraph`
//!
//! Handles AST module ingestion, cross-file function call resolution, cross-boundary
//! HTTP route stitching, builtin filtering, and interprocedural loop-depth propagation.

use chrono::Utc;
use std::collections::{HashMap, HashSet};

use super::schema::{ChronosEdge, ChronosGraph, EdgeKind, NodeId, NodeKind};

impl ChronosGraph {
    /// Ingest all symbols and call references from a `ParsedModule` into the graph.
    ///
    /// Automatically links `Calls` and `Tests` edges, stitches cross-boundary HTTP `ApiRoute` calls
    /// regardless of file parse order, updates `fan_in`/`fan_out` heuristics,
    /// and tracks resolved vs. unresolved call sites for coverage reporting.
    /// Returns `(nodes_inserted, edges_added)`.
    pub fn ingest_parsed_module(
        &mut self,
        parsed: &crate::ast::ts_parser::ParsedModule,
    ) -> (usize, usize) {
        let mut inserted = 0usize;
        for node in parsed.all_nodes() {
            self.add_node(node.clone());
            inserted += 1;
        }

        // Build local module lookup first to resolve caller_id for new call_refs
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
                self.pending_call_refs.push((
                    caller_id,
                    call_ref.callee_name.clone(),
                    call_ref.call_site_line,
                ));
            }
        }

        self.unresolved_call_sites += parsed.unresolved_call_sites;
        let edges_added = self.resolve_pending_calls_and_routes();

        self.last_parsed = Some(Utc::now());
        (inserted, edges_added)
    }

    /// Resolve all pending cross-file function calls and cross-boundary HTTP `ApiRoute` calls,
    /// then propagate interprocedural `transitive_loop_depth` and refresh `fan_in`/`fan_out`.
    pub fn resolve_pending_calls_and_routes(&mut self) -> usize {
        let mut name_to_id: HashMap<String, NodeId> = HashMap::new();
        let mut route_to_ids: HashMap<String, Vec<NodeId>> = HashMap::new();
        let mut test_ids: HashSet<NodeId> = HashSet::new();

        for node in self.graph.node_weights() {
            if matches!(
                node.kind,
                NodeKind::Function | NodeKind::Class | NodeKind::TestCase | NodeKind::ApiRoute
            ) {
                name_to_id.insert(node.name.clone(), node.id.clone());
                if !node.qualified_name.is_empty() {
                    name_to_id.insert(node.qualified_name.clone(), node.id.clone());
                }
                if let Some(short) = node.name.rsplit(['.', ':']).next() {
                    if !short.is_empty() {
                        name_to_id
                            .entry(short.to_string())
                            .or_insert_with(|| node.id.clone());
                    }
                }
                if node.kind == NodeKind::TestCase {
                    test_ids.insert(node.id.clone());
                }
                if node.kind == NodeKind::ApiRoute {
                    if let Some(norm) = normalize_http_route(&node.name) {
                        route_to_ids.entry(norm).or_default().push(node.id.clone());
                    }
                } else if let Some(sig) = &node.contract_signature {
                    if sig.starts_with("ROUTE::") {
                        if let Some(norm) = normalize_http_route(sig) {
                            route_to_ids.entry(norm).or_default().push(node.id.clone());
                        }
                    }
                }
            }
        }

        let mut edges_added = 0usize;
        let mut still_pending: Vec<(NodeId, String, usize)> = Vec::new();
        let pending = std::mem::take(&mut self.pending_call_refs);

        for (caller, callee_raw, call_site_line) in pending {
            // 1. Check if this is a cross-boundary HTTP route call ("ROUTE::/api/...")
            if let Some(route_str) = callee_raw.strip_prefix("ROUTE::") {
                if let Some(norm) = normalize_http_route(route_str) {
                    if let Some(targets) = route_to_ids.get(&norm) {
                        for target_id in targets {
                            if &caller != target_id {
                                let edge = ChronosEdge {
                                    kind: EdgeKind::Calls,
                                    call_site_line: Some(call_site_line),
                                    call_site_lines: vec![call_site_line],
                                    call_loop_depth: 0,
                                    coverage_traced: test_ids.contains(&caller),
                                };
                                if self.add_edge(&caller, target_id, edge).is_ok() {
                                    edges_added += 1;
                                    self.resolved_call_sites += 1;
                                }
                            }
                        }
                        continue;
                    }
                }
                still_pending.push((caller, callee_raw, call_site_line));
                continue;
            }

            // 2. Standard symbol call resolution
            if let Some(callee) = name_to_id.get(&callee_raw).cloned() {
                if caller == callee {
                    if let Some(node) = self.get_node_mut(&caller) {
                        node.heuristics.is_recursive = true;
                    }
                    self.resolved_call_sites += 1;
                } else {
                    let call_edge = ChronosEdge {
                        kind: EdgeKind::Calls,
                        call_site_line: Some(call_site_line),
                        call_site_lines: vec![call_site_line],
                        call_loop_depth: 0,
                        coverage_traced: test_ids.contains(&caller),
                    };
                    if self.add_edge(&caller, &callee, call_edge).is_ok() {
                        edges_added += 1;
                        self.resolved_call_sites += 1;
                    }
                    if test_ids.contains(&caller) {
                        let _ = self.add_edge(
                            &caller,
                            &callee,
                            ChronosEdge {
                                kind: EdgeKind::Tests,
                                call_site_line: Some(call_site_line),
                                call_site_lines: vec![call_site_line],
                                call_loop_depth: 0,
                                coverage_traced: true,
                            },
                        );
                    }
                }
            } else {
                still_pending.push((caller, callee_raw, call_site_line));
            }
        }

        // Recompute unresolved_call_sites accurately from remaining non-builtin pending calls
        self.unresolved_call_sites = still_pending
            .iter()
            .filter(|(_, callee_name, _)| !is_common_builtin(callee_name))
            .count();
        self.pending_call_refs = still_pending;

        // Propagate interprocedural transitive_loop_depth & mutual recursion across CALLS edges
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
                    max_callee_trans = max_callee_trans.max(callee.heuristics.transitive_loop_depth);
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

        // Refresh fan_in / fan_out on nodes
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
}

/// Normalize an HTTP route or client URL into a canonical path pattern for cross-boundary stitching.
/// Examples:
/// - `"GET /api/orders/:id"` -> `Some("/api/orders/{*}")`
/// - `"ROUTE::/api/orders/${orderId}?expand=1"` -> `Some("/api/orders/{*}")`
/// - `"http://localhost:8000/api/orders/42"` -> `Some("/api/orders/{*}")`
/// - `"/api/orders/{order_id}"` -> `Some("/api/orders/{*}")`
pub fn normalize_http_route(raw: &str) -> Option<String> {
    let mut s = raw.trim().trim_matches(['"', '\'', '`']);
    if let Some(rest) = s.strip_prefix("ROUTE::") {
        s = rest.trim();
    }
    for method in ["GET ", "POST ", "PUT ", "DELETE ", "PATCH ", "HEAD ", "OPTIONS "] {
        if let Some(rest) = s.strip_prefix(method) {
            s = rest.trim();
            break;
        }
    }
    if let Some(after_scheme) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
    {
        let slash_pos = after_scheme.find('/')?;
        s = &after_scheme[slash_pos..];
    }
    if !s.starts_with('/') {
        return None;
    }
    if let Some(q_pos) = s.find(['?', '#']) {
        s = &s[..q_pos];
    }
    let mut parts: Vec<String> = Vec::new();
    for seg in s.split('/') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let is_param = seg.starts_with(':')
            || seg.starts_with('{')
            || seg.starts_with('$')
            || seg.starts_with('<')
            || seg.contains("${")
            || seg.contains('{')
            || seg.chars().all(|c| c.is_ascii_digit());
        if is_param {
            parts.push("{*}".to_string());
        } else {
            parts.push(seg.to_lowercase());
        }
    }
    if parts.is_empty() {
        Some("/".to_string())
    } else {
        Some(format!("/{}", parts.join("/")))
    }
}

fn is_common_builtin(name: &str) -> bool {
    matches!(
        name,
        "log"
            | "info"
            | "warn"
            | "error"
            | "debug"
            | "print"
            | "println"
            | "format"
            | "len"
            | "push"
            | "pop"
            | "map"
            | "filter"
            | "collect"
            | "iter"
            | "into_iter"
            | "unwrap"
            | "expect"
            | "ok"
            | "err"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "clone"
            | "to_string"
            | "as_str"
            | "toBeDefined"
            | "toBe"
            | "toEqual"
            | "describe"
            | "it"
            | "test"
            | "assert"
            | "assert_eq"
            | "new"
            | "default"
            | "json"
            | "status"
            | "Router"
            | "Flask"
            | "dumps"
            | "loads"
    )
}

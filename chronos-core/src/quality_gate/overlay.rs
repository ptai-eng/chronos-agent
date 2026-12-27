//! # Zero-Clone `ShadowGraphOverlay<'g>` & Local Complexity Subgraph
//!
//! Single-pass parses staged/created files once, overlays `After(T)`'s nodes, imports,
//! struct fields, and local types over `Before` **without cloning `ChronosGraph`**,
//! resolves same-plan cross-file calls (including into `create_file` targets),
//! collects 1-hop incoming boundary `B`, seeds untouched upstream callers with sibling
//! callee loop depths outside `G_sub`, and runs Tarjan SCC + bounded cycle-return DFS.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use petgraph::algo::tarjan_scc;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::EdgeRef;
use tree_sitter::{Parser, Tree};

use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::edit::{locate_symbol_with_trivia, FreshSymbolSpan, TextEdit};
use crate::ast::ts_parser::{ImportRef, ParsedModule};
use crate::graph::schema::{
    rewrite_node_id_file, ChronosGraph, ChronosNode, EdgeKind, NodeId, NodeKind, PendingCallRef,
};

use super::overlay_resolve::resolve_overlay_calls;
use super::{ChangeKind, CombinedBlastRadius, StagedFileChange};

const OUTBOUND_DEPTH_CAP: usize = 6;
const INBOUND_DEPTH_CAP: usize = 5;
const CYCLE_DFS_DEPTH_CAP: usize = 8;
const MAX_SUBGRAPH_NODES: usize = 2_000;

/// 1-hop incoming call edge from untouched code `u not in T` into touched code `v in T`.
#[derive(Debug, Clone)]
pub struct BoundaryEdge {
    pub from_id: NodeId,
    pub to_id: NodeId,
    pub call_site_lines: Vec<usize>,
    pub call_loop_depth: u32,
    pub coverage_traced: bool,
}

/// Overlay call classification for outgoing calls from `After(T)`.
#[derive(Debug, Clone)]
pub enum OverlayCallOutcome {
    Resolved(NodeId),
    External,
    Unresolved,
    DropMacro,
}

/// Resolved outgoing call edge synthesized from `After(T)`.
#[derive(Debug, Clone)]
pub struct OverlayCallEdge {
    pub from_id: NodeId,
    pub to_id: NodeId,
    pub call_site_line: usize,
    pub call_loop_depth: u32,
}

/// Local Tarjan SCC & bounded cycle metrics for a node in `G_sub`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SubgraphMetrics {
    pub transitive_loop_depth: u32,
    pub is_recursive: bool,
    pub scc_size: usize,
    pub has_intra_scc_loop_call: bool,
    pub scc_id: usize,
}

/// Single-pass parsed before/after snapshot for one staged/created file in `T`.
pub struct StagedFileOverlay {
    pub file_rel: String,
    pub file_path: PathBuf,
    pub kind: ChangeKind,
    pub before_source: Option<String>,
    pub after_source: String,
    pub edits: Vec<TextEdit>,
    pub is_supported: bool,
    pub tree_before: Option<Tree>,
    pub tree_after: Option<Tree>,
    pub parsed_before: Option<ParsedModule>,
    pub parsed_after: ParsedModule,
    pub symbols_before: Vec<FreshSymbolSpan>,
    pub symbols_after: Vec<FreshSymbolSpan>,
    pub after_nodes: Vec<ChronosNode>,
    pub after_id_remap: HashMap<NodeId, NodeId>,
    pub after_exposes: Vec<(NodeId, NodeId)>,
    pub after_local_types: Vec<(NodeId, String, String)>,
    pub(crate) after_pending_calls: Vec<PendingCallRef>,
    pub parse_error: Option<String>,
}

impl StagedFileOverlay {
    /// Locate a normalized `After(T)` symbol span matching `node_id` / `node`.
    pub fn find_symbol_after(&self, node: &ChronosNode) -> Option<&FreshSymbolSpan> {
        self.symbols_after.iter().find(|s| {
            s.name == node.name
                && s.kind == node.kind
                && (s.declaration_span.start_byte == node.location.start_byte
                    || s.qualified_name == node.qualified_name)
        })
    }

    /// Locate a `Before` symbol span matching `node`.
    pub fn find_symbol_before(&self, node: &ChronosNode) -> Option<&FreshSymbolSpan> {
        self.symbols_before.iter().find(|s| {
            s.name == node.name
                && s.kind == node.kind
                && (s.declaration_span.start_byte == node.location.start_byte
                    || s.qualified_name == node.qualified_name)
        })
    }
}

/// Read-only overlay joining staged `After(T)` files onto `&'g ChronosGraph` with zero cloning.
pub struct ShadowGraphOverlay<'g> {
    pub before: &'g ChronosGraph,
    pub files: Vec<StagedFileOverlay>,
    pub file_index: HashMap<String, usize>,
    pub touched_files: HashSet<String>,
    pub touched_node_ids_before: HashSet<NodeId>,
    pub touched_node_ids_after: HashSet<NodeId>,
    after_node_loc: HashMap<NodeId, (usize, usize)>,
    pub overlay_imports: HashMap<String, Vec<ImportRef>>,
    pub overlay_struct_fields: HashMap<String, Vec<(String, String, String)>>,
    pub overlay_local_types: HashMap<String, Vec<(NodeId, String, String)>>,
    pub boundary_inbound: Vec<BoundaryEdge>,
    pub resolved_after_calls: Vec<OverlayCallEdge>,
    pub(crate) unresolved_after_calls: Vec<PendingCallRef>,
    pub external_after_calls: usize,
    pub after_sub_metrics: HashMap<NodeId, SubgraphMetrics>,
    pub before_sub_metrics: HashMap<NodeId, SubgraphMetrics>,
    pub subgraph_truncated: bool,
    pub subgraph_unknowns: Vec<String>,
    pub combined_blast_radius: CombinedBlastRadius,
}

impl<'g> ShadowGraphOverlay<'g> {
    /// Build a zero-clone overlay over `before` for all staged/created changes `changes`.
    pub fn build(before: &'g ChronosGraph, changes: &[StagedFileChange]) -> Self {
        let mut dispatcher = LanguageDispatcher::new().ok();
        let mut files = Vec::with_capacity(changes.len());
        let mut file_index = HashMap::with_capacity(changes.len());
        let mut touched_files = HashSet::with_capacity(changes.len());
        let mut after_node_loc = HashMap::new();
        let mut touched_node_ids_after = HashSet::new();
        let mut overlay_imports = HashMap::new();
        let mut overlay_struct_fields = HashMap::new();
        let mut overlay_local_types = HashMap::new();
        let mut subgraph_unknowns = Vec::new();

        for (fi, change) in changes.iter().enumerate() {
            let file_rel = change.normalized_rel(before);
            let is_supported = LanguageDispatcher::is_supported(&change.file_path);
            if !is_supported {
                subgraph_unknowns.push(format!(
                    "Unsupported language extension for '{file_rel}'; AST gates skipped for this file"
                ));
            }
            let overlay = parse_staged_file(change, &file_rel, is_supported, dispatcher.as_mut());
            if let Some(ref err) = overlay.parse_error {
                subgraph_unknowns.push(format!("Partial parse metadata for '{file_rel}': {err}"));
            }
            for (ni, node) in overlay.after_nodes.iter().enumerate() {
                touched_node_ids_after.insert(node.id.clone());
                after_node_loc.insert(node.id.clone(), (fi, ni));
            }
            if !overlay.parsed_after.import_refs.is_empty() {
                overlay_imports.insert(file_rel.clone(), overlay.parsed_after.import_refs.clone());
            }
            if !overlay.parsed_after.struct_fields.is_empty() {
                overlay_struct_fields
                    .insert(file_rel.clone(), overlay.parsed_after.struct_fields.clone());
            }
            if !overlay.after_local_types.is_empty() {
                overlay_local_types.insert(file_rel.clone(), overlay.after_local_types.clone());
            }
            touched_files.insert(file_rel.clone());
            file_index.insert(file_rel, fi);
            files.push(overlay);
        }

        let mut touched_node_ids_before = HashSet::new();
        for node in before.all_nodes() {
            let norm = before.normalize_file_path(&node.location.file);
            if touched_files.contains(&norm) {
                touched_node_ids_before.insert(node.id.clone());
            }
        }

        let boundary_inbound = collect_boundary_inbound(before, &touched_node_ids_before);
        let (resolved_after_calls, unresolved_after_calls, external_after_calls) =
            resolve_overlay_calls(
                before,
                &files,
                &touched_files,
                &overlay_imports,
                &overlay_struct_fields,
                &overlay_local_types,
            );

        let mut overlay = Self {
            before,
            files,
            file_index,
            touched_files,
            touched_node_ids_before,
            touched_node_ids_after,
            after_node_loc,
            overlay_imports,
            overlay_struct_fields,
            overlay_local_types,
            boundary_inbound,
            resolved_after_calls,
            unresolved_after_calls,
            external_after_calls,
            after_sub_metrics: HashMap::new(),
            before_sub_metrics: HashMap::new(),
            subgraph_truncated: false,
            subgraph_unknowns,
            combined_blast_radius: CombinedBlastRadius::default(),
        };
        overlay.compute_subgraph_metrics_and_blast_radius();
        overlay
    }

    #[inline]
    pub fn get_node_after(&self, id: &NodeId) -> Option<&ChronosNode> {
        let &(fi, ni) = self.after_node_loc.get(id)?;
        self.files.get(fi)?.after_nodes.get(ni)
    }

    #[inline]
    pub fn get_node_before(&self, id: &NodeId) -> Option<&ChronosNode> {
        self.before.get_node(id)
    }

    pub fn file_overlay(&self, file_rel: &str) -> Option<&StagedFileOverlay> {
        let &fi = self.file_index.get(file_rel)?;
        self.files.get(fi)
    }

    /// Return true if any unresolved pending call ref in `Before` matches `short_name`.
    pub fn has_pending_ref_for_short_name(&self, short_name: &str) -> bool {
        self.before.pending_call_refs.iter().any(|p| {
            let leaf = p
                .call_ref
                .callee_name
                .rsplit(['.', ':'])
                .next()
                .unwrap_or(&p.call_ref.callee_name);
            leaf == short_name
        })
    }

    /// Collect merged `(var -> Type)` map for a caller in `After(T)`.
    pub fn local_types_for_caller(&self, file_rel: &str, caller_id: &NodeId) -> HashMap<String, String> {
        let mut out = HashMap::new();
        if let Some(entries) = self.overlay_local_types.get(file_rel) {
            for (cid, var, ty) in entries {
                if cid == caller_id {
                    out.insert(var.clone(), ty.clone());
                }
            }
        }
        out
    }

    /// Collect merged `("Owner.field" -> Type, "field" -> Type)` map across `After(T) U (Before \ T)`.
    pub fn merged_struct_fields(&self) -> HashMap<String, String> {
        let mut out = HashMap::new();
        for (f, fields) in &self.before.file_struct_fields {
            if !self.touched_files.contains(f) {
                for (owner, field, ty) in fields {
                    out.insert(format!("{owner}.{field}"), ty.clone());
                    out.entry(field.clone()).or_insert_with(|| ty.clone());
                }
            }
        }
        for fields in self.overlay_struct_fields.values() {
            for (owner, field, ty) in fields {
                out.insert(format!("{owner}.{field}"), ty.clone());
                out.entry(field.clone()).or_insert_with(|| ty.clone());
            }
        }
        out
    }

    /// Return all `Before` nodes matching `(kind, file_rel)` normalized to `file_rel`.
    pub fn before_nodes_in_file(&self, file_rel: &str) -> Vec<&ChronosNode> {
        self.before
            .all_nodes()
            .into_iter()
            .filter(|n| self.before.normalize_file_path(&n.location.file) == file_rel)
            .collect()
    }

    fn compute_subgraph_metrics_and_blast_radius(&mut self) {
        let mut out_adj_after: HashMap<NodeId, Vec<(NodeId, u32)>> = HashMap::new();
        for e in &self.resolved_after_calls {
            out_adj_after
                .entry(e.from_id.clone())
                .or_default()
                .push((e.to_id.clone(), e.call_loop_depth));
        }

        let mut g_sub: HashSet<NodeId> = HashSet::new();
        let mut touched_callables: Vec<NodeId> = Vec::new();
        for f in &self.files {
            for n in &f.after_nodes {
                if matches!(n.kind, NodeKind::Function | NodeKind::TestCase | NodeKind::ApiRoute) {
                    touched_callables.push(n.id.clone());
                    g_sub.insert(n.id.clone());
                }
            }
        }
        let mut touched_sym_ids = touched_callables.clone();
        touched_sym_ids.sort_by(|a, b| a.0.cmp(&b.0));
        touched_sym_ids.dedup();
        self.combined_blast_radius.touched_symbols = touched_sym_ids;

        // Outbound BFS from T (depth <= 6, capped at MAX_SUBGRAPH_NODES).
        let mut out_q: VecDeque<(NodeId, usize)> = touched_callables.iter().cloned().map(|id| (id, 0)).collect();
        while let Some((curr, depth)) = out_q.pop_front() {
            if depth >= OUTBOUND_DEPTH_CAP || g_sub.len() >= MAX_SUBGRAPH_NODES {
                if depth >= OUTBOUND_DEPTH_CAP {
                    self.subgraph_truncated = true;
                }
                continue;
            }
            if self.touched_node_ids_after.contains(&curr) {
                if let Some(nbrs) = out_adj_after.get(&curr) {
                    for (dst, _) in nbrs {
                        if g_sub.insert(dst.clone()) {
                            if g_sub.len() >= MAX_SUBGRAPH_NODES {
                                self.subgraph_truncated = true;
                                break;
                            }
                            out_q.push_back((dst.clone(), depth + 1));
                        }
                    }
                }
            } else if let Some(&idx) = self.before.node_index.get(&curr) {
                for e in self.before.graph.edges_directed(idx, petgraph::Direction::Outgoing) {
                    if e.weight().kind == EdgeKind::Calls {
                        let dst = self.before.graph[e.target()].id.clone();
                        if g_sub.insert(dst.clone()) {
                            if g_sub.len() >= MAX_SUBGRAPH_NODES {
                                self.subgraph_truncated = true;
                                break;
                            }
                            out_q.push_back((dst, depth + 1));
                        }
                    }
                }
            }
        }

        // Inbound BFS from Before(T) (depth <= 5, capped at MAX_SUBGRAPH_NODES).
        let mut in_seen: HashSet<NodeId> = self.touched_node_ids_before.clone();
        let mut in_q: VecDeque<(NodeId, usize)> =
            self.touched_node_ids_before.iter().cloned().map(|id| (id, 0)).collect();
        let mut impacted: HashSet<NodeId> = HashSet::new();
        let mut verif_surfaces: HashSet<NodeId> = HashSet::new();
        while let Some((curr, depth)) = in_q.pop_front() {
            if depth >= INBOUND_DEPTH_CAP {
                self.subgraph_truncated = true;
                continue;
            }
            let Some(&idx) = self.before.node_index.get(&curr) else { continue };
            for e in self.before.graph.edges_directed(idx, petgraph::Direction::Incoming) {
                if !matches!(e.weight().kind, EdgeKind::Calls | EdgeKind::Tests) {
                    continue;
                }
                let src_node = &self.before.graph[e.source()];
                let src_id = src_node.id.clone();
                if !self.touched_node_ids_before.contains(&src_id) {
                    impacted.insert(src_id.clone());
                    if matches!(src_node.kind, NodeKind::TestCase | NodeKind::ApiRoute) {
                        verif_surfaces.insert(src_id.clone());
                    }
                }
                if e.weight().kind == EdgeKind::Calls && g_sub.len() < MAX_SUBGRAPH_NODES {
                    g_sub.insert(src_id.clone());
                } else if g_sub.len() >= MAX_SUBGRAPH_NODES {
                    self.subgraph_truncated = true;
                }
                if in_seen.insert(src_id.clone()) {
                    in_q.push_back((src_id, depth + 1));
                }
            }
        }
        let mut impacted_vec: Vec<NodeId> = impacted.into_iter().collect();
        impacted_vec.sort_by(|a, b| a.0.cmp(&b.0));
        let mut verif_vec: Vec<NodeId> = verif_surfaces.into_iter().collect();
        verif_vec.sort_by(|a, b| a.0.cmp(&b.0));
        self.combined_blast_radius.impacted_callers = impacted_vec;
        self.combined_blast_radius.verification_surfaces = verif_vec;

        // Build and run Tarjan SCC on Before view (for delta comparison against mutual recursion)
        self.before_sub_metrics =
            compute_tarjan_metrics(self, &g_sub, &out_adj_after, false);
        // Build and run Tarjan SCC on After overlay view WITH boundary seeding fix!
        self.after_sub_metrics =
            compute_tarjan_metrics(self, &g_sub, &out_adj_after, true);

        // Bounded cycle-return DFS (depth 8 / 2,000 nodes) from touched nodes for long cycles.
        self.run_bounded_cycle_dfs(&touched_callables, &out_adj_after);

        if self.subgraph_truncated {
            self.subgraph_unknowns.push(format!(
                "Complexity subgraph traversal hit cap (outbound={OUTBOUND_DEPTH_CAP}, inbound={INBOUND_DEPTH_CAP}, dfs={CYCLE_DFS_DEPTH_CAP}, max_nodes={MAX_SUBGRAPH_NODES}); deeper transitive paths unverified"
            ));
        }
    }

    fn run_bounded_cycle_dfs(
        &mut self,
        roots: &[NodeId],
        out_adj_after: &HashMap<NodeId, Vec<(NodeId, u32)>>,
    ) {
        let mut hit_cap = false;
        for start in roots {
            let mut visited: HashSet<NodeId> = HashSet::new();
            let mut stack: Vec<(NodeId, usize, bool)> = vec![(start.clone(), 0, false)];
            while let Some((curr, depth, seen_loop)) = stack.pop() {
                if depth >= CYCLE_DFS_DEPTH_CAP {
                    hit_cap = true;
                    continue;
                }
                if visited.len() >= MAX_SUBGRAPH_NODES {
                    hit_cap = true;
                    break;
                }
                let next_edges: Vec<(NodeId, u32)> = if self.touched_node_ids_after.contains(&curr) {
                    out_adj_after.get(&curr).cloned().unwrap_or_default()
                } else if let Some(&idx) = self.before.node_index.get(&curr) {
                    self.before
                        .graph
                        .edges_directed(idx, petgraph::Direction::Outgoing)
                        .filter(|e| e.weight().kind == EdgeKind::Calls)
                        .map(|e| (self.before.graph[e.target()].id.clone(), e.weight().call_loop_depth))
                        .collect()
                } else {
                    Vec::new()
                };
                for (dst, call_loop) in next_edges {
                    let edge_loop = seen_loop || call_loop > 0;
                    if &dst == start {
                        let m = self.after_sub_metrics.entry(start.clone()).or_default();
                        m.is_recursive = true;
                        if depth > 0 {
                            m.scc_size = m.scc_size.max(depth + 1);
                        }
                        if edge_loop {
                            m.has_intra_scc_loop_call = true;
                        }
                    } else if visited.insert(dst.clone()) {
                        stack.push((dst, depth + 1, edge_loop));
                    }
                }
            }
        }
        if hit_cap {
            self.subgraph_truncated = true;
        }
    }
}

fn compute_tarjan_metrics(
    overlay: &ShadowGraphOverlay<'_>,
    g_sub: &HashSet<NodeId>,
    out_adj_after: &HashMap<NodeId, Vec<(NodeId, u32)>>,
    use_after: bool,
) -> HashMap<NodeId, SubgraphMetrics> {
    let mut node_list: Vec<NodeId> = g_sub.iter().cloned().collect();
    node_list.sort_by(|a, b| a.0.cmp(&b.0));

    let mut dg: DiGraph<usize, u32> = DiGraph::with_capacity(node_list.len(), node_list.len() * 2);
    let mut id_to_idx: HashMap<&NodeId, NodeIndex> = HashMap::with_capacity(node_list.len());
    let mut own_depth: Vec<u32> = Vec::with_capacity(node_list.len());

    for (i, id) in node_list.iter().enumerate() {
        let idx = dg.add_node(i);
        id_to_idx.insert(id, idx);
        let base_loop = if use_after {
            overlay
                .get_node_after(id)
                .or_else(|| overlay.get_node_before(id))
                .map_or(0, |n| n.heuristics.loop_depth)
        } else {
            overlay
                .get_node_before(id)
                .map_or(0, |n| n.heuristics.loop_depth)
        };
        own_depth.push(base_loop);
    }

    for (i, u_id) in node_list.iter().enumerate() {
        let u_idx = NodeIndex::new(i);
        let u_is_touched = if use_after {
            overlay.touched_node_ids_after.contains(u_id)
        } else {
            overlay.touched_node_ids_before.contains(u_id)
        };

        if use_after && u_is_touched {
            if let Some(nbrs) = out_adj_after.get(u_id) {
                for (v_id, d) in nbrs {
                    if let Some(&v_idx) = id_to_idx.get(v_id) {
                        dg.add_edge(u_idx, v_idx, *d);
                    } else if !overlay.touched_node_ids_after.contains(v_id) {
                        // Seed callee outside G_sub using untouched Before transitive depth.
                        if let Some(v_node) = overlay.before.get_node(v_id) {
                            own_depth[i] = own_depth[i]
                                .max(d.saturating_add(v_node.heuristics.transitive_loop_depth));
                        }
                    }
                }
            }
        } else if let Some(&b_idx) = overlay.before.node_index.get(u_id) {
            for e in overlay.before.graph.edges_directed(b_idx, petgraph::Direction::Outgoing) {
                if e.weight().kind != EdgeKind::Calls {
                    continue;
                }
                let v_node = &overlay.before.graph[e.target()];
                let v_id = &v_node.id;
                let d = e.weight().call_loop_depth;
                let v_in_touched_before = overlay.touched_node_ids_before.contains(v_id);
                if use_after && v_in_touched_before && !overlay.touched_node_ids_after.contains(v_id) {
                    // Target symbol deleted in After(T); Gate 4 handles dangling edge.
                    continue;
                }
                if let Some(&v_idx) = id_to_idx.get(v_id) {
                    dg.add_edge(u_idx, v_idx, d);
                } else if !v_in_touched_before {
                    // Boundary seeding fix: preserve untouched sibling callees Z not in G_sub!
                    own_depth[i] = own_depth[i]
                        .max(d.saturating_add(v_node.heuristics.transitive_loop_depth));
                }
            }
        }
    }

    let sccs = tarjan_scc(&dg);
    let mut scc_of = vec![usize::MAX; node_list.len()];
    for (cid, comp) in sccs.iter().enumerate() {
        for &u in comp {
            scc_of[u.index()] = cid;
        }
    }

    let mut trans = own_depth.clone();
    let mut metrics = vec![SubgraphMetrics::default(); node_list.len()];
    for (cid, comp) in sccs.iter().enumerate() {
        if comp.len() == 1 {
            let u = comp[0];
            let mut base = own_depth[u.index()];
            let (mut self_edge, mut self_loop) = (false, false);
            for e in dg.edges_directed(u, petgraph::Direction::Outgoing) {
                let (v, d) = (e.target(), *e.weight());
                if v == u {
                    self_edge = true;
                    if d > 0 { self_loop = true; }
                } else {
                    base = base.max(d.saturating_add(trans[v.index()]));
                }
            }
            trans[u.index()] = base.saturating_add(u32::from(self_loop)).min(10);
            metrics[u.index()] = SubgraphMetrics {
                transitive_loop_depth: trans[u.index()],
                is_recursive: self_edge,
                scc_size: 1,
                has_intra_scc_loop_call: self_loop,
                scc_id: cid,
            };
        } else {
            let mut base = 0u32;
            let mut intra_loop = false;
            for &u in comp {
                base = base.max(own_depth[u.index()]);
                for e in dg.edges_directed(u, petgraph::Direction::Outgoing) {
                    let (v, d) = (e.target(), *e.weight());
                    if scc_of[v.index()] == cid {
                        if d > 0 { intra_loop = true; }
                    } else {
                        base = base.max(d.saturating_add(trans[v.index()]));
                    }
                }
            }
            let scc_trans = base.saturating_add(u32::from(intra_loop)).min(10);
            for &u in comp {
                trans[u.index()] = scc_trans;
                metrics[u.index()] = SubgraphMetrics {
                    transitive_loop_depth: scc_trans,
                    is_recursive: true,
                    scc_size: comp.len(),
                    has_intra_scc_loop_call: intra_loop,
                    scc_id: cid,
                };
            }
        }
    }

    node_list.into_iter().zip(metrics).collect()
}

fn parse_cst_tree(path: &Path, source: &str) -> Option<Tree> {
    let lang = LanguageDispatcher::language_for_path(path).ok()?;
    let mut parser = Parser::new();
    parser.set_language(&lang).ok()?;
    parser.parse(source, None)
}

fn parse_staged_file(
    change: &StagedFileChange,
    file_rel: &str,
    is_supported: bool,
    dispatcher: Option<&mut LanguageDispatcher>,
) -> StagedFileOverlay {
    let tree_before = if is_supported {
        change.before_source.as_deref().and_then(|s| parse_cst_tree(&change.file_path, s))
    } else {
        None
    };
    let tree_after = if is_supported {
        parse_cst_tree(&change.file_path, &change.after_source)
    } else {
        None
    };

    let mut parse_error = None;
    let (parsed_before, parsed_after) = if is_supported {
        match dispatcher {
            Some(disp) => {
                let pb = change
                    .before_source
                    .as_deref()
                    .and_then(|s| disp.parse_source(&change.file_path, s).ok());
                let pa = match disp.parse_source(&change.file_path, &change.after_source) {
                    Ok(m) => m,
                    Err(e) => {
                        parse_error = Some(e.to_string());
                        ParsedModule::new(PathBuf::from(file_rel))
                    }
                };
                (pb, pa)
            }
            None => {
                parse_error = Some("LanguageDispatcher initialization failed".to_string());
                (None, ParsedModule::new(PathBuf::from(file_rel)))
            }
        }
    } else {
        (None, ParsedModule::new(PathBuf::from(file_rel)))
    };

    let symbols_before = match (&tree_before, &change.before_source, &parsed_before) {
        (Some(tree), Some(src), Some(pb)) => collect_symbol_spans(tree, src, pb),
        _ => Vec::new(),
    };
    let symbols_after = match &tree_after {
        Some(tree) => collect_symbol_spans(tree, &change.after_source, &parsed_after),
        None => Vec::new(),
    };

    let rel_path = PathBuf::from(file_rel);
    let mut after_id_remap = HashMap::new();
    let mut module_caller_map = HashMap::new();
    let mut after_nodes = Vec::new();
    for raw in parsed_after.all_nodes() {
        let mut node = raw.clone();
        let old_id = node.id.clone();
        let new_id = rewrite_node_id_file(&old_id, &node.kind, &node.name, file_rel);
        node.id = new_id.clone();
        node.location.file = rel_path.clone();
        after_id_remap.insert(old_id, new_id.clone());
        module_caller_map.insert(node.name.clone(), new_id.clone());
        if !node.qualified_name.is_empty() {
            module_caller_map.insert(node.qualified_name.clone(), new_id);
        }
        after_nodes.push(node);
    }
    let after_exposes = parsed_after
        .exposes_edges
        .iter()
        .map(|(f, t)| {
            (
                after_id_remap.get(f).cloned().unwrap_or_else(|| f.clone()),
                after_id_remap.get(t).cloned().unwrap_or_else(|| t.clone()),
            )
        })
        .collect();
    let after_local_types = parsed_after
        .local_types
        .iter()
        .map(|(cid, var, ty)| {
            (after_id_remap.get(cid).cloned().unwrap_or_else(|| cid.clone()), var.clone(), ty.clone())
        })
        .collect();
    let node_id_set: HashSet<&NodeId> = after_nodes.iter().map(|n| &n.id).collect();
    let after_pending_calls = parsed_after
        .call_refs
        .iter()
        .filter_map(|cr| {
            let cid = cr
                .caller_id
                .as_ref()
                .map(|id| after_id_remap.get(id).cloned().unwrap_or_else(|| id.clone()))
                .filter(|id| node_id_set.contains(id))
                .or_else(|| module_caller_map.get(&cr.caller_name).cloned())?;
            let mut cloned = cr.clone();
            cloned.caller_id = Some(cid.clone());
            Some(PendingCallRef { caller_id: cid, file_norm: file_rel.to_string(), call_ref: cloned })
        })
        .collect();

    StagedFileOverlay {
        file_rel: file_rel.to_string(),
        file_path: change.file_path.clone(),
        kind: change.kind,
        before_source: change.before_source.clone(),
        after_source: change.after_source.clone(),
        edits: change.edits.clone(),
        is_supported,
        tree_before,
        tree_after,
        parsed_before,
        parsed_after,
        symbols_before,
        symbols_after,
        after_nodes,
        after_id_remap,
        after_exposes,
        after_local_types,
        after_pending_calls,
        parse_error,
    }
}

fn collect_symbol_spans(tree: &Tree, source: &str, parsed: &ParsedModule) -> Vec<FreshSymbolSpan> {
    parsed
        .classes
        .iter()
        .chain(parsed.functions.iter())
        .chain(parsed.test_cases.iter())
        .chain(parsed.api_routes.iter())
        .map(|n| locate_symbol_with_trivia(tree, source, n))
        .collect()
}

fn collect_boundary_inbound(
    before: &ChronosGraph,
    touched_before: &HashSet<NodeId>,
) -> Vec<BoundaryEdge> {
    let mut out = Vec::new();
    for (src, dst, edge) in before.incident_edges_for_ids(touched_before) {
        if matches!(edge.kind, EdgeKind::Calls | EdgeKind::Tests)
            && !touched_before.contains(&src)
            && touched_before.contains(&dst)
        {
            out.push(BoundaryEdge {
                from_id: src,
                to_id: dst,
                call_site_lines: edge.all_call_site_lines(),
                call_loop_depth: edge.call_loop_depth,
                coverage_traced: edge.coverage_traced,
            });
        }
    }
    out.sort_by(|a, b| a.from_id.0.cmp(&b.from_id.0).then_with(|| a.to_id.0.cmp(&b.to_id.0)));
    out
}

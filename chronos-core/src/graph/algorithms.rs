//! # Graph Algorithms & Traversals for `ChronosGraph`
//!
//! Contains PageRank centrality, deterministic Label Propagation community detection,
//! unified symbol path resolution, co-change partner queries, and call/test graph traversals.

use petgraph::algo::tarjan_scc;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::visit::{Bfs, EdgeRef, NodeIndexable};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

use super::schema::{ChronosGraph, ChronosNode, EdgeKind, NodeId, NodeKind};

/// Traversal mode for Personalized PageRank (`compute_personalized_pagerank`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PprDirection {
    /// Walk `Calls`, `Contains`, and `Tests` edges in both directions for local context discovery.
    Bidirectional,
    /// Walk incoming `Calls` (callee -> caller, weight `1.0`) plus undirected `CoChangesWith`
    /// (`0.35 * confidence`) for upstream blast-radius propagation.
    Reverse,
}

/// An architectural community cluster discovered via Label Propagation over the code graph.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchCluster {
    pub label: String,
    pub member_count: usize,
    pub internal_edges: usize,
    pub external_edges: usize,
    pub cohesion_score: f32,
    pub top_nodes: Vec<String>,
    pub files: Vec<String>,
}

impl ChronosGraph {
    /// Return co-change partners for a node (or its parent File node) discovered from Git history.
    pub fn co_change_partners_of(&self, id: &NodeId) -> Vec<(&ChronosNode, usize)> {
        let Some(&idx) = self.node_index.get(id) else {
            return vec![];
        };
        let node_file = self.graph[idx].location.file.clone();
        let mut results: Vec<(&ChronosNode, usize)> = Vec::new();
        let mut seen = HashSet::new();

        for check_idx in self.graph.node_indices() {
            let n = &self.graph[check_idx];
            if check_idx == idx || (n.kind == NodeKind::File && n.location.file == node_file) {
                for edge in self.graph.edges_directed(check_idx, petgraph::Direction::Outgoing) {
                    if matches!(edge.weight().kind, EdgeKind::CoChangesWith) {
                        let target = &self.graph[edge.target()];
                        if seen.insert(target.id.clone()) {
                            results.push((target, edge.weight().call_site_line.unwrap_or(50)));
                        }
                    }
                }
                for edge in self.graph.edges_directed(check_idx, petgraph::Direction::Incoming) {
                    if matches!(edge.weight().kind, EdgeKind::CoChangesWith) {
                        let source = &self.graph[edge.source()];
                        if seen.insert(source.id.clone()) {
                            results.push((source, edge.weight().call_site_line.unwrap_or(50)));
                        }
                    }
                }
            }
        }
        results
    }

    /// Compute PageRank centrality across all CALLS edges in the graph (memoized per mutation).
    ///
    /// Uses flat `Vec<f64>` buffers indexed by `NodeIndex::index()` with precomputed adjacency
    /// lists so power iterations perform zero heap allocations.
    pub fn compute_pagerank(&self, iterations: usize, damping: f64) -> HashMap<NodeId, f64> {
        let damping_bits = damping.to_bits();
        if let Ok(guard) = self.pagerank_cache.read() {
            if let Some((cached_iters, cached_damping, ref cached_ranks)) = *guard {
                if cached_iters == iterations && cached_damping == damping_bits {
                    return cached_ranks.clone();
                }
            }
        }

        let n = self.graph.node_count();
        if n == 0 {
            return HashMap::new();
        }

        let mut out_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
        for idx in self.graph.node_indices() {
            out_adj[idx.index()] = self
                .graph
                .edges_directed(idx, petgraph::Direction::Outgoing)
                .filter(|e| matches!(e.weight().kind, EdgeKind::Calls) && e.source() != e.target())
                .map(|e| e.target().index())
                .collect();
        }

        let init_val = 1.0 / (n as f64);
        let base_rank = (1.0 - damping) / (n as f64);
        let mut ranks = vec![init_val; n];
        let mut next_ranks = vec![0.0_f64; n];

        for _ in 0..iterations {
            next_ranks.fill(base_rank);
            let mut dangling_sum = 0.0_f64;

            for (u, targets) in out_adj.iter().enumerate() {
                let r = ranks[u];
                if targets.is_empty() {
                    dangling_sum += r;
                } else {
                    let share = damping * r / (targets.len() as f64);
                    for &t in targets {
                        next_ranks[t] += share;
                    }
                }
            }

            let dangling_share = damping * dangling_sum / (n as f64);
            for val in &mut next_ranks {
                *val += dangling_share;
            }
            std::mem::swap(&mut ranks, &mut next_ranks);
        }

        let computed: HashMap<NodeId, f64> = self
            .graph
            .node_indices()
            .map(|idx| (self.graph[idx].id.clone(), ranks[idx.index()]))
            .collect();

        if let Ok(mut guard) = self.pagerank_cache.write() {
            *guard = Some((iterations, damping_bits, computed.clone()));
        }
        computed
    }

    /// Compute Personalized PageRank (PPR) biased toward a weighted set of `seeds`.
    ///
    /// Positive seed weights for nodes present in the graph are normalized to sum to `1.0`.
    /// Dangling-node probability mass is redistributed strictly back into the seed teleportation
    /// vector so `sum_i p_i ≈ 1.0` holds regardless of sinks or disconnected components.
    pub fn compute_personalized_pagerank(
        &self,
        seeds: &[(NodeId, f64)],
        direction: PprDirection,
        iterations: usize,
        damping: f64,
    ) -> HashMap<NodeId, f64> {
        let n = self.graph.node_count();
        if n == 0 || seeds.is_empty() {
            return HashMap::new();
        }

        let mut seed_vec = vec![0.0_f64; n];
        let mut seed_total = 0.0_f64;
        for (node_id, weight) in seeds {
            if !weight.is_finite() || *weight <= 0.0 {
                continue;
            }
            if let Some(&idx) = self.node_index.get(node_id) {
                seed_vec[idx.index()] += *weight;
                seed_total += *weight;
            }
        }
        if seed_total <= 0.0 {
            return HashMap::new();
        }
        for val in &mut seed_vec {
            *val /= seed_total;
        }

        let mut adj: Vec<Vec<(usize, f64)>> = vec![Vec::new(); n];
        let mut out_weight_sum = vec![0.0_f64; n];

        for edge in self.graph.edge_references() {
            let u = edge.source().index();
            let v = edge.target().index();
            if u == v {
                continue;
            }
            match direction {
                PprDirection::Bidirectional => {
                    if matches!(
                        edge.weight().kind,
                        EdgeKind::Calls | EdgeKind::Contains | EdgeKind::Tests
                    ) {
                        adj[u].push((v, 1.0));
                        out_weight_sum[u] += 1.0;
                        adj[v].push((u, 1.0));
                        out_weight_sum[v] += 1.0;
                    }
                }
                PprDirection::Reverse => match edge.weight().kind {
                    EdgeKind::Calls => {
                        // Incoming CALLS: propagate from callee (v) to caller (u).
                        adj[v].push((u, 1.0));
                        out_weight_sum[v] += 1.0;
                    }
                    EdgeKind::CoChangesWith => {
                        let conf =
                            (edge.weight().call_site_line.unwrap_or(50).min(100) as f64) / 100.0;
                        let w = 0.35 * conf;
                        if w > 0.0 {
                            adj[u].push((v, w));
                            out_weight_sum[u] += w;
                            adj[v].push((u, w));
                            out_weight_sum[v] += w;
                        }
                    }
                    _ => {}
                },
            }
        }

        let mut ranks = seed_vec.clone();
        let mut next_ranks = vec![0.0_f64; n];

        for _ in 0..iterations {
            next_ranks.fill(0.0);
            let mut dangling_sum = 0.0_f64;

            for (u, neighbors) in adj.iter().enumerate() {
                let r = ranks[u];
                if r == 0.0 {
                    continue;
                }
                let w_sum = out_weight_sum[u];
                if neighbors.is_empty() || w_sum <= 0.0 {
                    dangling_sum += r;
                } else {
                    let factor = damping * r / w_sum;
                    for &(v, w) in neighbors {
                        next_ranks[v] += factor * w;
                    }
                }
            }

            let teleport_scale = (1.0 - damping) + damping * dangling_sum;
            for (val, &s) in next_ranks.iter_mut().zip(seed_vec.iter()) {
                if s > 0.0 {
                    *val += teleport_scale * s;
                }
            }
            std::mem::swap(&mut ranks, &mut next_ranks);
        }

        self.graph
            .node_indices()
            .map(|idx| (self.graph[idx].id.clone(), ranks[idx.index()]))
            .collect()
    }

    /// Unified symbol resolution supporting exact names, `qualified_name`, `Class/method` (`name_path`),
    /// wildcard `Class/*`, and suffix matching (`Class.method` / `mod::method`) with optional file disambiguation.
    pub fn resolve_symbols(&self, query: &str, file_hint: Option<&str>) -> Vec<&ChronosNode> {
        let q = query.trim();
        if q.is_empty() {
            return Vec::new();
        }
        let hint_norm = file_hint.map(|h| self.normalize_file_path(std::path::Path::new(h)));

        // Support Serena-style slash paths (`ClassName/methodName`, `ClassName/*`, or `module/symbol`)
        let (parent_filter, leaf_name) = if let Some((parent, leaf)) = q.rsplit_once('/') {
            (Some(parent), leaf)
        } else {
            (None, q)
        };

        // Precompute `Class/*` parent nodes, Contains edges, and enclosing spans when wildcard `*` is used
        let mut wildcard_contains_ids: HashSet<NodeId> = HashSet::new();
        let mut wildcard_parent_spans: Vec<(&ChronosNode, String)> = Vec::new();
        if let Some(parent) = parent_filter {
            if leaf_name == "*" {
                for idx in self.graph.node_indices() {
                    let candidate = &self.graph[idx];
                    let cand_file = candidate.location.file.to_string_lossy().replace('\\', "/");
                    if let Some(ref hint) = hint_norm {
                        if !cand_file.ends_with(hint)
                            && !cand_file.contains(hint)
                            && !hint.ends_with(&cand_file)
                        {
                            continue;
                        }
                    }
                    let is_parent_match = candidate.name == parent
                        || candidate.qualified_name == parent
                        || candidate.qualified_name.ends_with(&format!("::{parent}"));
                    if is_parent_match && candidate.kind != NodeKind::File {
                        for edge in self.graph.edges_directed(idx, petgraph::Direction::Outgoing) {
                            if matches!(edge.weight().kind, EdgeKind::Contains) {
                                wildcard_contains_ids.insert(self.graph[edge.target()].id.clone());
                            }
                        }
                        if candidate.kind == NodeKind::Class {
                            wildcard_parent_spans.push((candidate, cand_file));
                        }
                    }
                }
            }
        }

        let mut scored: Vec<(u8, &ChronosNode)> = Vec::new();
        for node in self.graph.node_weights() {
            let file_norm = node.location.file.to_string_lossy().replace('\\', "/");
            if let Some(ref hint) = hint_norm {
                if !file_norm.ends_with(hint)
                    && !file_norm.contains(hint)
                    && !hint.ends_with(&file_norm)
                {
                    continue;
                }
            }

            let tier = if node.name == q || node.qualified_name == q {
                0
            } else if let Some(parent) = parent_filter {
                if leaf_name == "*" {
                    if node.kind == NodeKind::File {
                        continue;
                    }
                    let via_contains = wildcard_contains_ids.contains(&node.id);
                    let via_prefix = node.name.starts_with(&format!("{parent}."))
                        || node.name.starts_with(&format!("{parent}::"))
                        || node.qualified_name.starts_with(&format!("{parent}::"))
                        || node.qualified_name.contains(&format!("::{parent}::"))
                        || node.qualified_name.contains(&format!("::{parent}."));
                    let via_span = wildcard_parent_spans.iter().any(|(p_node, p_file)| {
                        node.id != p_node.id
                            && &file_norm == p_file
                            && node.location.start_line >= p_node.location.start_line
                            && node.location.end_line <= p_node.location.end_line
                    });
                    if via_contains || via_prefix || via_span {
                        1
                    } else {
                        continue;
                    }
                } else {
                    let name_matches = node.name == leaf_name
                        || node.name.ends_with(&format!(".{leaf_name}"))
                        || node.name.ends_with(&format!("::{leaf_name}"));
                    let parent_matches = node.qualified_name.contains(parent)
                        || file_norm.contains(parent)
                        || node.name.starts_with(&format!("{parent}."))
                        || node.name.starts_with(&format!("{parent}::"));
                    if name_matches && parent_matches {
                        1
                    } else {
                        continue;
                    }
                }
            } else if node.name.ends_with(&format!(".{q}")) || node.name.ends_with(&format!("::{q}")) {
                2
            } else {
                continue;
            };

            let kind_penalty = if node.kind == NodeKind::File { 10 } else { 0 };
            scored.push((tier + kind_penalty, node));
        }

        scored.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.location.file.cmp(&b.1.location.file))
                .then_with(|| a.1.location.start_line.cmp(&b.1.location.start_line))
        });

        scored.into_iter().map(|(_, n)| n).collect()
    }

    /// Resolve the highest-priority single matching symbol (falling back to global search if
    /// `file_hint` produced zero hits).
    pub fn resolve_first_symbol(&self, query: &str, file_hint: Option<&str>) -> Option<&ChronosNode> {
        let with_hint = self.resolve_symbols(query, file_hint);
        if let Some(first) = with_hint.into_iter().next() {
            return Some(first);
        }
        if file_hint.is_some() {
            return self.resolve_symbols(query, None).into_iter().next();
        }
        None
    }

    /// Detect architectural communities (clusters) over the CALLS/CONTAINS graph
    /// using deterministic Label Propagation initialized by file/module stem,
    /// computing internal Cohesion and cross-cluster Coupling.
    pub fn detect_communities(&self) -> Vec<ArchCluster> {
        if self.graph.node_count() == 0 {
            return vec![];
        }

        let pagerank = self.compute_pagerank(15, 0.85);

        // Initialize labels from parent folder + file stem so disconnected nodes group sensibly
        let mut labels: HashMap<NodeIndex, String> = HashMap::new();
        for idx in self.graph.node_indices() {
            let node = &self.graph[idx];
            let stem = node
                .location
                .file
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("root");
            let parent = node
                .location
                .file
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("");
            let init_label = if parent.is_empty() || parent == "." || parent == "src" {
                stem.to_string()
            } else {
                format!("{parent}/{stem}")
            };
            labels.insert(idx, init_label);
        }

        // Deterministic Label Propagation (6 iterations): strongly connected cross-file call groups merge
        let mut indices: Vec<NodeIndex> = self.graph.node_indices().collect();
        indices.sort_by_key(|idx| self.graph[*idx].id.0.clone());

        for _ in 0..6 {
            let mut changed = false;
            for &idx in &indices {
                let mut freq: HashMap<String, usize> = HashMap::new();
                // Self-weight = 1 to stabilize file boundaries unless call coupling dominates
                if let Some(own) = labels.get(&idx) {
                    *freq.entry(own.clone()).or_insert(0) += 1;
                }
                for edge in self.graph.edges_directed(idx, petgraph::Direction::Outgoing) {
                    if let Some(lbl) = labels.get(&edge.target()) {
                        *freq.entry(lbl.clone()).or_insert(0) += 2;
                    }
                }
                for edge in self.graph.edges_directed(idx, petgraph::Direction::Incoming) {
                    if let Some(lbl) = labels.get(&edge.source()) {
                        *freq.entry(lbl.clone()).or_insert(0) += 2;
                    }
                }
                if let Some((best_label, _)) = freq
                    .into_iter()
                    .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
                {
                    if labels.get(&idx) != Some(&best_label) {
                        labels.insert(idx, best_label);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }

        // Group nodes by final community label
        let mut groups: HashMap<String, Vec<NodeIndex>> = HashMap::new();
        for (idx, lbl) in &labels {
            groups.entry(lbl.clone()).or_default().push(*idx);
        }

        let mut clusters: Vec<ArchCluster> = Vec::new();
        for (label, member_indices) in groups {
            let mut internal_edges = 0usize;
            let mut external_edges = 0usize;
            let member_set: HashSet<NodeIndex> = member_indices.iter().copied().collect();

            for &idx in &member_indices {
                for edge in self.graph.edges_directed(idx, petgraph::Direction::Outgoing) {
                    if member_set.contains(&edge.target()) {
                        internal_edges += 1;
                    } else {
                        external_edges += 1;
                    }
                }
                for edge in self.graph.edges_directed(idx, petgraph::Direction::Incoming) {
                    if !member_set.contains(&edge.source()) {
                        external_edges += 1;
                    }
                }
            }

            let total_incident = internal_edges + external_edges;
            let cohesion = if total_incident > 0 {
                internal_edges as f32 / total_incident as f32
            } else {
                1.0
            };

            let mut sorted_members = member_indices.clone();
            sorted_members.sort_by(|a, b| {
                let pr_a = pagerank.get(&self.graph[*a].id).copied().unwrap_or(0.0);
                let pr_b = pagerank.get(&self.graph[*b].id).copied().unwrap_or(0.0);
                pr_b.partial_cmp(&pr_a).unwrap_or(std::cmp::Ordering::Equal)
            });

            let top_nodes: Vec<String> = sorted_members
                .iter()
                .take(5)
                .map(|&idx| self.graph[idx].name.clone())
                .collect();

            let mut files: Vec<String> = member_indices
                .iter()
                .map(|&idx| {
                    self.graph[idx]
                        .location
                        .file
                        .to_string_lossy()
                        .replace('\\', "/")
                })
                .collect();
            files.sort();
            files.dedup();

            clusters.push(ArchCluster {
                label,
                member_count: member_indices.len(),
                internal_edges,
                external_edges,
                cohesion_score: cohesion,
                top_nodes,
                files,
            });
        }

        clusters.sort_by(|a, b| {
            b.member_count
                .cmp(&a.member_count)
                .then_with(|| a.label.cmp(&b.label))
        });
        clusters
    }

    /// Return direct callers of a given node (inbound CALLS edges).
    pub fn callers_of(&self, id: &NodeId) -> Vec<&ChronosNode> {
        let Some(&target_idx) = self.node_index.get(id) else {
            return vec![];
        };
        self.graph
            .edges_directed(target_idx, petgraph::Direction::Incoming)
            .filter(|e| matches!(e.weight().kind, EdgeKind::Calls))
            .map(|e| &self.graph[e.source()])
            .collect()
    }

    /// Return direct callees of a given node (outbound CALLS edges).
    pub fn callees_of(&self, id: &NodeId) -> Vec<&ChronosNode> {
        let Some(&source_idx) = self.node_index.get(id) else {
            return vec![];
        };
        self.graph
            .edges_directed(source_idx, petgraph::Direction::Outgoing)
            .filter(|e| matches!(e.weight().kind, EdgeKind::Calls))
            .map(|e| &self.graph[e.target()])
            .collect()
    }

    /// BFS reachability: all nodes reachable from `start` following outgoing edges.
    pub fn reachable_from(&self, start: &NodeId) -> Vec<&ChronosNode> {
        let Some(&start_idx) = self.node_index.get(start) else {
            return vec![];
        };
        let mut bfs = Bfs::new(&self.graph, start_idx);
        let mut result = vec![];
        while let Some(idx) = bfs.next(&self.graph) {
            if idx != start_idx {
                result.push(&self.graph[idx]);
            }
        }
        result
    }

    /// Find test cases that cover a given function (traverse TEST edges + CALLS paths).
    /// Used by Mutation Arena to find the minimal set of tests to run.
    pub fn find_covering_tests(&self, target: &NodeId) -> Vec<&ChronosNode> {
        let Some(&start_idx) = self.node_index.get(target) else {
            return vec![];
        };
        let mut covering_tests = vec![];
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();

        queue.push_back(start_idx);
        visited.insert(start_idx);

        while let Some(current_idx) = queue.pop_front() {
            let node = &self.graph[current_idx];
            if matches!(node.kind, NodeKind::TestCase) {
                covering_tests.push(node);
            }

            // Traverse incoming edges (who calls us, or who tests us)
            for edge in self.graph.edges_directed(current_idx, petgraph::Direction::Incoming) {
                let kind = &edge.weight().kind;
                if matches!(kind, EdgeKind::Calls | EdgeKind::Tests) {
                    let source_idx = edge.source();
                    if visited.insert(source_idx) {
                        queue.push_back(source_idx);
                    }
                }
            }
        }

        covering_tests
    }

    /// Alias for `find_covering_tests` returning all test cases covering `target`.
    pub fn tests_for(&self, target: &NodeId) -> Vec<&ChronosNode> {
        self.find_covering_tests(target)
    }

    /// Recompute interprocedural `transitive_loop_depth` and `is_recursive` across all
    /// `EdgeKind::Calls` edges in $O(V + E)$ time using Tarjan's SCC decomposition.
    ///
    /// Processes SCCs in reverse topological order (callees before callers), summing
    /// per-call-site `call_loop_depth` along inter-SCC edges and capping intra-SCC
    /// cycle amplification to at most `+1` when an intra-SCC call executes inside a loop.
    pub fn recompute_transitive_loop_depths_scc(&mut self) {
        let n = self.graph.node_count();
        if n == 0 {
            return;
        }

        let mut call_graph: DiGraph<NodeIndex, u32> =
            DiGraph::with_capacity(n, self.graph.edge_count());
        let mut orig_to_call: Vec<Option<NodeIndex>> = vec![None; self.graph.node_bound()];
        let mut own_depth: Vec<u32> = Vec::with_capacity(n);

        for orig_idx in self.graph.node_indices() {
            let c_idx = call_graph.add_node(orig_idx);
            orig_to_call[orig_idx.index()] = Some(c_idx);
            own_depth.push(self.graph[orig_idx].heuristics.loop_depth);
        }

        for edge in self.graph.edge_references() {
            if matches!(edge.weight().kind, EdgeKind::Calls) {
                if let (Some(u), Some(v)) = (
                    orig_to_call[edge.source().index()],
                    orig_to_call[edge.target().index()],
                ) {
                    call_graph.add_edge(u, v, edge.weight().call_loop_depth);
                }
            }
        }

        // petgraph::algo::tarjan_scc returns SCCs in reverse topological order (callees first).
        let sccs = tarjan_scc(&call_graph);
        let mut scc_id: Vec<usize> = vec![usize::MAX; n];
        for (cid, comp) in sccs.iter().enumerate() {
            for &u in comp {
                scc_id[u.index()] = cid;
            }
        }

        let mut trans: Vec<u32> = own_depth.clone();
        let mut is_recursive: Vec<bool> = vec![false; n];

        for (cid, comp) in sccs.iter().enumerate() {
            if comp.len() == 1 {
                let u = comp[0];
                let mut base = own_depth[u.index()];
                let mut has_self_edge = false;
                let mut self_in_loop = false;

                for edge in call_graph.edges_directed(u, petgraph::Direction::Outgoing) {
                    let v = edge.target();
                    let d = *edge.weight();
                    if v == u {
                        has_self_edge = true;
                        if d > 0 {
                            self_in_loop = true;
                        }
                    } else {
                        base = base.max(d.saturating_add(trans[v.index()]));
                    }
                }

                if has_self_edge {
                    is_recursive[u.index()] = true;
                }
                let intra_bonus = u32::from(self_in_loop);
                trans[u.index()] = base.saturating_add(intra_bonus).min(10);
            } else {
                let mut base = 0u32;
                let mut has_intra_loop_call = false;

                for &u in comp {
                    is_recursive[u.index()] = true;
                    base = base.max(own_depth[u.index()]);
                    for edge in call_graph.edges_directed(u, petgraph::Direction::Outgoing) {
                        let v = edge.target();
                        let d = *edge.weight();
                        if scc_id[v.index()] == cid {
                            if d > 0 {
                                has_intra_loop_call = true;
                            }
                        } else {
                            base = base.max(d.saturating_add(trans[v.index()]));
                        }
                    }
                }

                let intra_bonus = u32::from(has_intra_loop_call);
                let scc_trans = base.saturating_add(intra_bonus).min(10);
                for &u in comp {
                    trans[u.index()] = scc_trans;
                }
            }
        }

        for c_idx in call_graph.node_indices() {
            let orig_idx = call_graph[c_idx];
            let node = &mut self.graph[orig_idx];
            node.heuristics.transitive_loop_depth = trans[c_idx.index()];
            node.heuristics.is_recursive = is_recursive[c_idx.index()];
            node.heuristics.compute_cognitive_load();
        }
    }
}

#[cfg(test)]
#[path = "algorithms_tests.rs"]
mod algo_tests;

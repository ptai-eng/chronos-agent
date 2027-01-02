//! # 4D Temporal Knowledge Graph
//!
//! This module defines the schema and storage engine for the CHRONOS 4D Graph.
//!
//! ## Dimensions
//! - **Dimension 1-3 (Space):** Static AST topology — Files, Classes, Functions, call relationships
//! - **Dimension 4 (Time/Energy):** Runtime telemetry overlay — CPU cycles, RAM delta, latency
//!
//! ## Design: Start Lean (Ratified Spec)
//! Using Rust HashMap + petgraph in-memory. No embedded DB until Phase 5.

pub mod agents_md;
pub mod algorithms;
pub(crate) mod external_calls;
pub mod git_coupling;
pub mod import_resolver;
pub mod query;
pub mod resolver;
mod resolver_index;
pub mod schema;
pub mod store;

pub use schema::{ChronosGraph, EdgeKind, EdgeProvenance, NodeId, NodeKind};
pub use store::{
    compute_bytes_xxhash64, compute_file_xxhash64, GraphStore, SqliteGraphStore, StoreError,
};

impl ChronosGraph {
    /// Look up an existing directed edge by `(from, to, kind)`.
    pub fn get_edge(
        &self,
        from: &NodeId,
        to: &NodeId,
        kind: &EdgeKind,
    ) -> Option<&schema::ChronosEdge> {
        use petgraph::visit::EdgeRef;
        let &from_idx = self.node_index.get(from)?;
        let &to_idx = self.node_index.get(to)?;
        self.graph
            .edges_directed(from_idx, petgraph::Direction::Outgoing)
            .find(|e| e.target() == to_idx && &e.weight().kind == kind)
            .map(|e| e.weight())
    }

    /// Prune specific 1-based call-site lines from an `EdgeProvenance::Ast` `Calls` edge.
    ///
    /// Strictly leaves `Scip`/`Lsp` provenance edges and non-`Calls` edges untouched.
    /// Returns:
    /// - `None` if no matching AST `Calls` edge changed,
    /// - `Some(None)` if all call lines were pruned and the edge was removed,
    /// - `Some(Some(edge))` if surviving call lines remain (e.g., macro call sites).
    pub fn prune_ast_call_lines(
        &mut self,
        from: &NodeId,
        to: &NodeId,
        lines_to_remove: &std::collections::HashSet<usize>,
    ) -> Option<Option<schema::ChronosEdge>> {
        use petgraph::visit::EdgeRef;
        if lines_to_remove.is_empty() {
            return None;
        }
        let &from_idx = self.node_index.get(from)?;
        let &to_idx = self.node_index.get(to)?;
        let edge_id = self
            .graph
            .edges_directed(from_idx, petgraph::Direction::Outgoing)
            .find(|e| {
                e.target() == to_idx
                    && e.weight().kind == EdgeKind::Calls
                    && e.weight().provenance == EdgeProvenance::Ast
            })?
            .id();

        let existing_lines = self.graph[edge_id].all_call_site_lines();
        if existing_lines.is_empty()
            || !existing_lines.iter().any(|l| lines_to_remove.contains(l))
        {
            return None;
        }
        let surviving: Vec<usize> = existing_lines
            .into_iter()
            .filter(|l| !lines_to_remove.contains(l))
            .collect();
        self.invalidate_caches();
        if surviving.is_empty() {
            self.graph.remove_edge(edge_id);
            Some(None)
        } else {
            let edge = &mut self.graph[edge_id];
            edge.call_site_line = surviving.first().copied();
            edge.call_site_lines = surviving;
            Some(Some(edge.clone()))
        }
    }
}

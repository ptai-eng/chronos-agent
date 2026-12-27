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
mod external_calls;
pub mod git_coupling;
pub mod query;
pub mod resolver;
mod resolver_index;
pub mod schema;
pub mod store;

pub use schema::{ChronosGraph, EdgeKind, EdgeProvenance, NodeId, NodeKind};
pub use store::{
    compute_bytes_xxhash64, compute_file_xxhash64, GraphStore, SqliteGraphStore, StoreError,
};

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
pub mod persistent;
mod persistent_helpers;
pub mod query;
pub mod resolver;
mod resolver_index;
pub mod schema;
pub mod store;

pub use persistent::GraphRepository;
pub use schema::{ChronosGraph, EdgeKind, EdgeProvenance, NodeId, NodeKind};
pub use store::{GraphStore, SqliteGraphStore, StoreError};

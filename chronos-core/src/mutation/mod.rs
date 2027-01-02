//! # Mutation Testing Arena
//!
//! Pillar 2: Eradicates "TDD hallucination" — AI-written tests that pass
//! but detect zero real bugs.
//!
//! ## Architecture
//! - **Expression-Position CST Mutators:** Rust, TS/JS, and Python via Tree-sitter
//! - **`OnceLock` Super-Mutant Waves:** Single-compile runtime env guard (`CHRONOS_MUTANT_ID`)
//! - **Hardened Sandbox & Watchdog:** Monorepo dep linking, `kill_on_drop(true)`, `64 KiB` cap,
//!   and explicit 6-state `MutantVerdict` (spawn errors are `RunnerError`, never `Killed`)
//! - **Diff-Scoped CLI (`chronos mutate --changed`):** Reuses `verify::{git_scope, selector, runner}`

pub mod arena;
pub mod changed;
mod changed_exec;
pub mod operators;
pub mod runner;
pub mod sandbox;
pub mod selector;
pub mod verdict;
pub mod watchdog;

pub use arena::{MutationArena, MutationReport};
pub use changed::{run_changed_mutation, ChangedMutationConfig, ChangedMutationReport, MutantOutcome};
pub use operators::{Mutant, MutantKind};
pub use verdict::{ChangedMutationStatus, MutantVerdict, MutationScores, MutationTiming};

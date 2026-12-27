//! # TextEdit Primitive & Fresh-Parse Symbol Span Resolver
//!
//! Provides byte-span `TextEdit` operations and fresh-from-disk AST symbol span resolution
//! shared across:
//! - Pillar 2 (`MutationArena` / Super-Mutant source synthesis)
//! - v1.8 Symbolic AST Editing & Atomic Refactoring (`chronos_edit_symbol`, `chronos_refactor_symbol`)

mod fresh_parse;
mod interface_guards;
mod text_edit;

#[cfg(test)]
mod tests;

pub use fresh_parse::{locate_symbol_with_trivia, FreshParsedFile, FreshSymbolSpan};
pub(crate) use interface_guards::{
    classify_visibility_export, extract_go_method_sig, find_go_interface_match_in_tree,
    SymbolVisibility,
};
pub use text_edit::{apply_edits_in_memory, generate_unified_diff, ByteSpan, TextEdit};

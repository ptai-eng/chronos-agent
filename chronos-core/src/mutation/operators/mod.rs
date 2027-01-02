//! # Safe AST Mutators
//!
//! Generates carefully controlled code mutations (fault injections).
//!
//! ## Safety Rules (Ratified Spec)
//! - NEVER mutate loop condition operators (avoids infinite loops)
//! - NEVER mutate code touching file I/O or network in loop contexts
//! - Use text-level substitution on exact patterns (safe and fast)
//!
//! ## Mutation Categories
//! 1. **Condition Operators:** `>` ↔ `<=`, `>=` ↔ `<`, `===` ↔ `!==`
//! 2. **Boundary Values:** `+ 1` ↔ `- 1`, `>= 0` ↔ `> 0`
//! 3. **Return Values:** `return val` → `return null/undefined/false/0`
//! 4. **Error Swallowing:** Suppress `throw` / empty catch blocks
//! 5. **HTTP Status Codes:** `200` ↔ `500`, `201` ↔ `400`

use crate::ast::TextEdit;
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh64::xxh64;

mod cst_mutator;
mod super_mutant;

pub use cst_mutator::generate_mutants;
pub use super_mutant::build_super_mutant_source;

/// The category of mutation applied
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MutantKind {
    /// Flipped comparison operator: `>` → `<=`
    ConditionFlip { original: String, mutated: String },
    /// Off-by-one boundary: `i < len` → `i <= len`
    BoundaryShift { original: String, mutated: String },
    /// Return null/undefined instead of actual value
    ReturnNull { function_name: String },
    /// Return false/0 instead of actual value
    ReturnFalsy { function_name: String },
    /// Swallow error (empty catch body)
    ErrorSwallow { original_throw: String },
    /// HTTP status code swap
    HttpStatusSwap { original_status: u16, mutated_status: u16 },
}

impl MutantKind {
    /// Human-readable description for AI agent feedback
    pub fn description(&self) -> String {
        match self {
            MutantKind::ConditionFlip { original, mutated } =>
                format!("Condition operator flipped: `{}` → `{}`", original, mutated),
            MutantKind::BoundaryShift { original, mutated } =>
                format!("Boundary shifted: `{}` → `{}`", original, mutated),
            MutantKind::ReturnNull { function_name } =>
                format!("Function `{}` now returns null/undefined", function_name),
            MutantKind::ReturnFalsy { function_name } =>
                format!("Function `{}` now returns false/0", function_name),
            MutantKind::ErrorSwallow { original_throw } =>
                format!("Error suppressed: `{}` removed from catch block", original_throw),
            MutantKind::HttpStatusSwap { original_status, mutated_status } =>
                format!("HTTP status swapped: {} → {}", original_status, mutated_status),
        }
    }

    /// Is this mutation safe to run in-process? (no infinite loop risk)
    pub fn is_safe(&self) -> bool {
        // All our defined mutants are safe by design
        // (we explicitly exclude loop condition mutations)
        true
    }
}

/// A single mutant: a modified version of source code ready for test execution
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mutant {
    /// Unique identifier for this mutant (hash of original + mutation)
    pub id: u64,
    /// The file this mutant targets
    pub target_file: String,
    /// Line number where the mutation occurs
    pub target_line: usize,
    /// The kind of mutation applied
    pub kind: MutantKind,
    /// Tight byte-span `TextEdit` representing this mutation (shared seam with `v1.8` AST editing)
    #[serde(default)]
    pub text_edit: Option<TextEdit>,
    /// The mutated source code (full file content)
    pub mutated_source: String,
    /// Whether this mutant was killed (test failed = detected the bug)
    pub killed: bool,
    /// Whether this mutant timed out
    pub timed_out: bool,
    /// Which test killed this mutant (if any)
    pub killed_by: Option<String>,
}

impl Mutant {
    pub fn new(
        target_file: impl Into<String>,
        target_line: usize,
        kind: MutantKind,
        original_source: &str,
        mutated_source: impl Into<String>,
    ) -> Self {
        let target_file_str = target_file.into();
        let mutated = mutated_source.into();
        let id = xxh64(mutated.as_bytes(), 42);
        let text_edit = compute_line_text_edit(
            &target_file_str,
            target_line,
            original_source,
            &mutated,
        );
        Self {
            id,
            target_file: target_file_str,
            target_line,
            kind,
            text_edit,
            mutated_source: mutated,
            killed: false,
            timed_out: false,
            killed_by: None,
        }
    }

    /// Mark this mutant as killed (test detected the bug)
    pub fn kill(&mut self, test_name: impl Into<String>) {
        self.killed = true;
        self.killed_by = Some(test_name.into());
    }

    /// Mark as timed out (treated as killed by timeout — expected behavior)
    pub fn timeout(&mut self) {
        self.timed_out = true;
        self.killed = true;
        self.killed_by = Some("[timeout]".to_string());
    }
}

fn compute_line_text_edit(
    file_path: &str,
    target_line: usize,
    original_source: &str,
    mutated_source: &str,
) -> Option<TextEdit> {
    let idx = target_line.checked_sub(1)?;
    let mut_line = mutated_source.lines().nth(idx)?;
    let mut offset = 0usize;
    for (i, seg) in original_source.split_inclusive('\n').enumerate() {
        if i == idx {
            let trimmed_len = seg.trim_end_matches(&['\r', '\n'][..]).len();
            return Some(TextEdit::new(
                file_path,
                offset,
                offset + trimmed_len,
                target_line,
                target_line,
                mut_line,
            ));
        }
        offset += seg.len();
    }
    None
}

#[cfg(test)]
mod tests;

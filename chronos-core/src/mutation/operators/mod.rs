//! # Safe CST-Aware Mutators
//!
//! Generates expression-position-only Tree-sitter CST mutations for Rust,
//! TypeScript/JavaScript, and Python, plus byte-span `OnceLock` Super-Mutants.
//!
//! ## Safety Rules
//! - NEVER mutate loop condition clauses, patterns, type positions, Rust `const fn`,
//!   `const_item`, `static_item`, `unsafe_block`, macros, attributes/decorators,
//!   string literals, comments, or `TestCase` spans.
//! - Numeric-guard `+` ↔ `-` strictly when at least one operand is a numeric literal
//!   or typed as a known numeric primitive in `ParsedModule.local_types`.
//! - Never emit `return null;` in Rust or Python.

use crate::ast::TextEdit;
use crate::mutation::verdict::MutantVerdict;
use serde::{Deserialize, Serialize};
use xxhash_rust::xxh64::xxh64;

mod cst_mutator;
mod cst_rules;
mod super_mutant;

pub use cst_mutator::{
    generate_mutants, generate_mutants_for_ranges, generate_mutants_with_types,
    supported_mutation_ext,
};
pub use super_mutant::{build_super_mutant_source, build_super_mutant_waves};

/// The category of mutation applied.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MutantKind {
    /// Flipped comparison operator: `>=` ↔ `<`, `<=` ↔ `>`, `==` ↔ `!=`, `===` ↔ `!==`, `>` → `>=`, `<` → `<=`
    ConditionFlip { original: String, mutated: String },
    /// Logical connector or boolean literal flip: `&&` ↔ `||`, `and` ↔ `or`, `true` ↔ `false`
    LogicalFlip { original: String, mutated: String },
    /// Numeric-guarded arithmetic shift: `+` ↔ `-`
    BoundaryShift { original: String, mutated: String },
    /// Return null/None or `Some(expr)` → `None`
    ReturnNull { function_name: String },
    /// Language-safe boolean return flip: `return true` ↔ `return false`
    ReturnFalsy { function_name: String },
    /// Swallow error (empty catch body)
    ErrorSwallow { original_throw: String },
    /// HTTP status code swap
    HttpStatusSwap { original_status: u16, mutated_status: u16 },
}

impl MutantKind {
    /// Human-readable description for AI agent feedback.
    pub fn description(&self) -> String {
        match self {
            MutantKind::ConditionFlip { original, mutated } => {
                format!("Condition operator flipped: `{}` → `{}`", original, mutated)
            }
            MutantKind::LogicalFlip { original, mutated } => {
                format!("Logical/boolean flipped: `{}` → `{}`", original, mutated)
            }
            MutantKind::BoundaryShift { original, mutated } => {
                format!("Boundary shifted: `{}` → `{}`", original, mutated)
            }
            MutantKind::ReturnNull { function_name } => {
                format!("Function `{}` expression replaced with null/None", function_name)
            }
            MutantKind::ReturnFalsy { function_name } => {
                format!("Function `{}` boolean return flipped", function_name)
            }
            MutantKind::ErrorSwallow { original_throw } => {
                format!("Error suppressed: `{}` removed from catch block", original_throw)
            }
            MutantKind::HttpStatusSwap { original_status, mutated_status } => {
                format!("HTTP status swapped: {} → {}", original_status, mutated_status)
            }
        }
    }

    /// All emitted CST mutants exclude loop conditions and compile-time/unsafe contexts.
    pub fn is_safe(&self) -> bool {
        true
    }
}

/// A single mutant: exact CST expression edit plus full mutated source code.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mutant {
    /// Non-zero unique identifier (`0` is reserved for unmodified baseline).
    pub id: u64,
    /// The file this mutant targets.
    pub target_file: String,
    /// 1-based line number where the mutation occurs.
    pub target_line: usize,
    /// The kind of mutation applied.
    pub kind: MutantKind,
    /// Tight byte-span `TextEdit` representing this mutation.
    #[serde(default)]
    pub text_edit: Option<TextEdit>,
    /// Start byte of the enclosing CST expression wrapped in Super-Mutant mode.
    #[serde(default)]
    pub expr_start_byte: Option<usize>,
    /// End byte of the enclosing CST expression wrapped in Super-Mutant mode.
    #[serde(default)]
    pub expr_end_byte: Option<usize>,
    /// Original enclosing CST expression slice.
    #[serde(default)]
    pub original_expr: Option<String>,
    /// Mutated enclosing CST expression slice.
    #[serde(default)]
    pub mutated_expr: Option<String>,
    /// Full mutated source code (single-mutant view).
    pub mutated_source: String,
    /// Whether this mutant was detected (`Killed` or `TimedOut`).
    pub killed: bool,
    /// Whether this mutant timed out.
    pub timed_out: bool,
    /// Structured 6-state verdict.
    #[serde(default)]
    pub verdict: MutantVerdict,
    /// Which test or status detected this mutant (if any).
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
        let raw_id = xxh64(mutated.as_bytes(), 42);
        let id = if raw_id == 0 { 1 } else { raw_id };
        let text_edit = compute_line_text_edit(&target_file_str, target_line, original_source, &mutated);
        Self {
            id,
            target_file: target_file_str,
            target_line,
            kind,
            text_edit,
            expr_start_byte: None,
            expr_end_byte: None,
            original_expr: None,
            mutated_expr: None,
            mutated_source: mutated,
            killed: false,
            timed_out: false,
            verdict: MutantVerdict::Survived,
            killed_by: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_cst_expr(
        target_file: &str,
        target_line: usize,
        end_line: usize,
        kind: MutantKind,
        original_source: &str,
        edit_start: usize,
        edit_end: usize,
        replacement: String,
        expr_start: usize,
        expr_end: usize,
        original_expr: String,
        mutated_expr: String,
    ) -> Option<Self> {
        if edit_start > edit_end
            || edit_end > original_source.len()
            || expr_start > edit_start
            || edit_end > expr_end
            || expr_end > original_source.len()
            || original_expr == mutated_expr
        {
            return None;
        }
        let mut mutated_source = String::with_capacity(original_source.len() + replacement.len());
        mutated_source.push_str(&original_source[..edit_start]);
        mutated_source.push_str(&replacement);
        mutated_source.push_str(&original_source[edit_end..]);
        if mutated_source == original_source {
            return None;
        }

        let raw_id = xxh64(mutated_source.as_bytes(), 42);
        let id = if raw_id == 0 { 1 } else { raw_id };
        let text_edit = Some(TextEdit::new(
            target_file,
            edit_start,
            edit_end,
            target_line,
            end_line.max(target_line),
            replacement,
        ));
        Some(Self {
            id,
            target_file: target_file.to_string(),
            target_line,
            kind,
            text_edit,
            expr_start_byte: Some(expr_start),
            expr_end_byte: Some(expr_end),
            original_expr: Some(original_expr),
            mutated_expr: Some(mutated_expr),
            mutated_source,
            killed: false,
            timed_out: false,
            verdict: MutantVerdict::Survived,
            killed_by: None,
        })
    }

    /// Mark this mutant as killed (test failed = detected the bug).
    pub fn kill(&mut self, test_name: impl Into<String>) {
        self.killed = true;
        self.timed_out = false;
        self.verdict = MutantVerdict::Killed;
        self.killed_by = Some(test_name.into());
    }

    /// Mark as timed out (counted as detected).
    pub fn timeout(&mut self) {
        self.timed_out = true;
        self.killed = true;
        self.verdict = MutantVerdict::TimedOut;
        self.killed_by = Some("[timeout]".to_string());
    }

    /// Apply an explicit 6-state verdict without ever counting `RunnerError` / `CompileError` as killed.
    pub fn set_verdict(&mut self, verdict: MutantVerdict, detail: Option<String>) {
        self.verdict = verdict;
        match verdict {
            MutantVerdict::Killed => {
                self.killed = true;
                self.timed_out = false;
                self.killed_by = detail;
            }
            MutantVerdict::TimedOut => {
                self.killed = true;
                self.timed_out = true;
                self.killed_by = detail.or_else(|| Some("[timeout]".to_string()));
            }
            MutantVerdict::Survived
            | MutantVerdict::Uncovered
            | MutantVerdict::CompileError
            | MutantVerdict::RunnerError => {
                self.killed = false;
                self.timed_out = false;
                self.killed_by = detail;
            }
        }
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

//! Mutant generation logic (extracted verbatim in T0; upgraded to CST in T5).

use super::{Mutant, MutantKind};

/// Generate all safe mutants from a TypeScript/JavaScript source string.
///
/// Returns a vector of mutants, each with the full mutated source code.
/// Does NOT mutate loop conditions to avoid infinite loop risk.
pub fn generate_mutants(source: &str, file_path: &str) -> Vec<Mutant> {
    let mut mutants = vec![];

    for (line_idx, line) in source.lines().enumerate() {
        let line_num = line_idx + 1;
        let trimmed = line.trim();

        // Skip loop conditions — safety constraint
        if is_loop_line(trimmed) {
            continue;
        }

        // Skip comment lines
        if trimmed.starts_with("//") || trimmed.starts_with("*") || trimmed.starts_with("/*") {
            continue;
        }

        // 1. Condition Operator Flips (only in if/while that are NOT for-loop conditions)
        if !trimmed.starts_with("for ") && !trimmed.starts_with("for(") {
            for (original, mutated) in CONDITION_FLIPS {
                if line.contains(original) {
                    let mutated_source = replace_first_in_line(source, line_idx, original, mutated);
                    if mutated_source != source {
                        mutants.push(Mutant::new(
                            file_path,
                            line_num,
                            MutantKind::ConditionFlip {
                                original: original.to_string(),
                                mutated: mutated.to_string(),
                            },
                            source,
                            mutated_source,
                        ));
                    }
                }
            }
        }

        // 2. Boundary Value Mutations
        for (original, mutated) in BOUNDARY_SHIFTS {
            if line.contains(original) && !is_loop_line(trimmed) {
                let mutated_source = replace_first_in_line(source, line_idx, original, mutated);
                if mutated_source != source {
                    mutants.push(Mutant::new(
                        file_path,
                        line_num,
                        MutantKind::BoundaryShift {
                            original: original.to_string(),
                            mutated: mutated.to_string(),
                        },
                        source,
                        mutated_source,
                    ));
                }
            }
        }

        // 3. Return Value Mutations
        if let Some(fn_name) = detect_return_statement(trimmed, source, line_idx) {
            // return null mutation
            let null_mutation = mutate_return_to_null(source, line_idx);
            if null_mutation != source {
                mutants.push(Mutant::new(
                    file_path,
                    line_num,
                    MutantKind::ReturnNull { function_name: fn_name.clone() },
                    source,
                    null_mutation,
                ));
            }
        }

        // 4. HTTP Status Code Swaps
        for (original_status, mutated_status) in HTTP_STATUS_SWAPS {
            let original_str = original_status.to_string();
            if line.contains(&original_str) && (line.contains("status") || line.contains("Status")) {
                let mutated_source = replace_first_in_line(source, line_idx, &original_str, &mutated_status.to_string());
                if mutated_source != source {
                    mutants.push(Mutant::new(
                        file_path,
                        line_num,
                        MutantKind::HttpStatusSwap {
                            original_status: **original_status,
                            mutated_status: **mutated_status,
                        },
                        source,
                        mutated_source,
                    ));
                }
            }
        }
    }

    // Deduplicate by mutant ID (content hash)
    let mut seen = std::collections::HashSet::new();
    mutants.retain(|m| seen.insert(m.id));

    mutants
}

/// Safe condition flip pairs — only applied outside loop conditions
const CONDITION_FLIPS: &[(&str, &str)] = &[
    (" === ", " !== "),
    (" !== ", " === "),
    (" == ", " != "),
    (" != ", " == "),
    (" >= ", " < "),
    (" <= ", " > "),
    (" > ", " < "),
];

/// Boundary shift pairs
const BOUNDARY_SHIFTS: &[(&str, &str)] = &[
    (" + 1", " - 1"),
    (" - 1", " + 1"),
    (">= 0", "> 0"),
    ("> 0", ">= 0"),
    ("length - 1", "length"),
    ("length", "length - 1"),
];

/// HTTP status code swaps
const HTTP_STATUS_SWAPS: &[(&u16, &u16)] = &[
    (&200, &500),
    (&201, &400),
    (&204, &500),
    (&401, &200),
    (&403, &200),
    (&404, &200),
];

/// Check if a line is a for/while loop condition (unsafe to mutate)
fn is_loop_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.starts_with("for ") || trimmed.starts_with("for(")
        || trimmed.starts_with("while ") || trimmed.starts_with("while(")
        || trimmed.contains(".forEach(") || trimmed.contains(".map(")
        || trimmed.contains(".filter(") || trimmed.contains(".reduce(")
}

/// Detect a return statement and extract the enclosing function name (heuristic)
fn detect_return_statement(line: &str, full_source: &str, line_idx: usize) -> Option<String> {
    let trimmed = line.trim();
    if !trimmed.starts_with("return ") { return None; }
    // Don't mutate "return null", "return undefined", "return false", "return 0" (already falsy)
    if matches!(trimmed, "return null;" | "return undefined;" | "return false;" | "return 0;" | "return;") {
        return None;
    }

    // Find nearest enclosing function name (scan backwards)
    let lines: Vec<&str> = full_source.lines().collect();
    for i in (0..line_idx).rev() {
        let l = lines[i].trim();
        if l.contains("function ") || l.contains("=> {") || l.contains("async ") || l.contains("fn ") || l.contains("def ") || l.contains("func ") {
            // Extract function name heuristically
            let name = l.split("function ").nth(1)
                .or_else(|| l.split("fn ").nth(1))
                .or_else(|| l.split("def ").nth(1))
                .or_else(|| l.split("func ").nth(1))
                .and_then(|s| s.split('(').next())
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| "anonymous".to_string());
            return Some(name);
        }
    }
    Some("anonymous".to_string())
}

/// Mutate a return statement on a specific line to return null
fn mutate_return_to_null(source: &str, line_idx: usize) -> String {
    let mut new_lines: Vec<String> = source.lines().map(|l| l.to_string()).collect();

    if let Some(line) = new_lines.get_mut(line_idx) {
        let trimmed = line.trim();
        if trimmed.starts_with("return ") {
            let indent: String = line.chars().take_while(|c| c.is_whitespace()).collect();
            *line = format!("{}return null;", indent);
        }
    }

    new_lines.join("\n")
}

/// Replace the first occurrence of a pattern within a specific line of source
fn replace_first_in_line(source: &str, line_idx: usize, from: &str, to: &str) -> String {
    let lines: Vec<&str> = source.lines().collect();
    let mut new_lines: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    
    if let Some(line) = new_lines.get_mut(line_idx) {
        if let Some(pos) = line.find(from) {
            line.replace_range(pos..pos + from.len(), to);
        }
    }
    
    new_lines.join("\n")
}

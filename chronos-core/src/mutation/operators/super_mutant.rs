//! # Byte-Span `OnceLock` Super-Mutant Source Builder
//!
//! Wraps each mutant's exact enclosing CST expression span `[expr_start..expr_end]`
//! behind a runtime `CHRONOS_MUTANT_ID` check so compiled languages build ONCE per
//! non-overlapping wave (`O(waves)` instead of `O(M)`).
//!
//! Zero legacy `/*CHRONOS_MUTANT:id*/` no-op comments remain.

use super::Mutant;

/// Pack mutants into non-overlapping byte-span waves and wrap each wave into a Super-Mutant source.
///
/// Returns `Vec<(super_source, mutant_indices)>` where `mutant_indices` are indices into `mutants`.
/// Overlapping mutants cleanly spill into subsequent waves (`O(waves)`).
pub fn build_super_mutant_waves(
    original_source: &str,
    mutants: &[Mutant],
    ext: &str,
) -> Vec<(String, Vec<usize>)> {
    if mutants.is_empty() {
        return Vec::new();
    }

    let mut candidates: Vec<(usize, usize, usize)> = mutants
        .iter()
        .enumerate()
        .filter_map(|(idx, m)| {
            let start = m.expr_start_byte?;
            let end = m.expr_end_byte?;
            let orig = m.original_expr.as_deref()?;
            let _ = m.mutated_expr.as_deref()?;
            if start < end
                && end <= original_source.len()
                && &original_source[start..end] == orig
            {
                Some((idx, start, end))
            } else {
                None
            }
        })
        .collect();

    if candidates.is_empty() {
        return Vec::new();
    }

    // Sort shortest-first per start position to pack the maximum number of mutants into wave 0.
    candidates.sort_by_key(|&(_, s, e)| (s, e));

    let mut waves: Vec<Vec<(usize, usize, usize)>> = Vec::new();
    for cand in candidates {
        let mut placed = false;
        for wave in &mut waves {
            let overlaps = wave.iter().any(|&(_, ws, we)| cand.1 < we && cand.2 > ws);
            if !overlaps {
                wave.push(cand);
                placed = true;
                break;
            }
        }
        if !placed {
            waves.push(vec![cand]);
        }
    }

    waves
        .into_iter()
        .map(|mut wave| {
            // Apply byte-range replacements from right to left so earlier offsets remain exact.
            wave.sort_by_key(|a| std::cmp::Reverse(a.1));
            let mut source = original_source.to_string();
            let mut indices = Vec::with_capacity(wave.len());
            for (idx, start, end) in wave {
                let m = &mutants[idx];
                let orig = m.original_expr.as_deref().unwrap_or("");
                let mut_expr = m.mutated_expr.as_deref().unwrap_or("");
                let wrapped = wrap_expr_guard(ext, m.id, orig, mut_expr);
                source.replace_range(start..end, &wrapped);
                indices.push(idx);
            }
            indices.sort_unstable();
            (source, indices)
        })
        .collect()
}

/// Build the primary non-overlapping Super-Mutant source wave for `original_source`.
/// Returns `original_source` unchanged when no CST-span mutants are present.
pub fn build_super_mutant_source(original_source: &str, mutants: &[Mutant], ext: &str) -> String {
    build_super_mutant_waves(original_source, mutants, ext)
        .into_iter()
        .next()
        .map(|(src, _)| src)
        .unwrap_or_else(|| original_source.to_string())
}

fn wrap_expr_guard(ext: &str, id: u64, orig_expr: &str, mut_expr: &str) -> String {
    match ext.to_ascii_lowercase().as_str() {
        "rs" => format!(
            "({{ static __CHRONOS_MID: ::std::sync::OnceLock<Option<String>> = ::std::sync::OnceLock::new(); if __CHRONOS_MID.get_or_init(|| ::std::env::var(\"CHRONOS_MUTANT_ID\").ok()).as_deref() == Some(\"{id}\") {{ {mut_expr} }} else {{ {orig_expr} }} }})"
        ),
        "py" => format!(
            "(({mut_expr}) if __import__(\"os\").environ.get(\"CHRONOS_MUTANT_ID\") == \"{id}\" else ({orig_expr}))"
        ),
        _ => format!(
            "(process.env.CHRONOS_MUTANT_ID === \"{id}\" ? ({mut_expr}) : ({orig_expr}))"
        ),
    }
}

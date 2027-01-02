//! # Static Glob Overlap Detection for `chronos.toml` Layers
//!
//! Probes witness paths generated from compiled layer glob patterns to reject
//! equal-priority overlapping `[layers.<name>]` definitions at config load time.

use anyhow::{bail, Result};

use super::config::CompiledLayer;

/// Reject any pair of layers with equal `priority` that match a shared witness path.
pub(super) fn detect_static_layer_overlaps(layers: &[CompiledLayer]) -> Result<()> {
    for i in 0..layers.len() {
        for j in (i + 1)..layers.len() {
            let a = &layers[i];
            let b = &layers[j];
            if a.priority != b.priority {
                continue;
            }
            if let Some(witness) = find_overlap_witness(a, b) {
                bail!(
                    "Ambiguous layer overlap: layers '{}' and '{}' both match '{}' with equal priority {}; set distinct `priority` values to disambiguate",
                    a.name,
                    b.name,
                    witness,
                    a.priority
                );
            }
        }
    }
    Ok(())
}

fn find_overlap_witness(a: &CompiledLayer, b: &CompiledLayer) -> Option<String> {
    for pat in &a.patterns {
        for w in generate_glob_witnesses(pat) {
            if a.matcher.is_match(&w) && b.matcher.is_match(&w) {
                return Some(w);
            }
        }
    }
    for pat in &b.patterns {
        for w in generate_glob_witnesses(pat) {
            if a.matcher.is_match(&w) && b.matcher.is_match(&w) {
                return Some(w);
            }
        }
    }
    for pa in &a.patterns {
        for pb in &b.patterns {
            for w in cross_pattern_witnesses(pa, pb) {
                if a.matcher.is_match(&w) && b.matcher.is_match(&w) {
                    return Some(w);
                }
            }
        }
    }
    None
}

fn generate_glob_witnesses(pattern: &str) -> Vec<String> {
    let mut out = Vec::new();
    for expanded in expand_simple_braces(pattern, 16) {
        if !expanded.contains(['*', '?', '[']) {
            out.push(expanded);
            continue;
        }
        for mid in ["a", "a/b"] {
            let candidate = instantiate_wildcards(&expanded, mid, "x");
            if !candidate.is_empty() && !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

fn cross_pattern_witnesses(pa: &str, pb: &str) -> Vec<String> {
    let mut out = Vec::new();
    let pfx_a = literal_prefix_dir(pa);
    let pfx_b = literal_prefix_dir(pb);
    if !(pfx_a.starts_with(pfx_b) || pfx_b.starts_with(pfx_a)) {
        return out;
    }
    if let Some(sfx) = tail_after_globstar(pb) {
        let candidate = instantiate_wildcards(&format!("{pfx_a}{sfx}"), "a", "x");
        if !candidate.is_empty() {
            out.push(candidate);
        }
    }
    if let Some(sfx) = tail_after_globstar(pa) {
        let candidate = instantiate_wildcards(&format!("{pfx_b}{sfx}"), "a", "x");
        if !candidate.is_empty() && !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

fn literal_prefix_dir(pat: &str) -> &str {
    let meta = pat.find(['*', '?', '[', '{']).unwrap_or(pat.len());
    match pat[..meta].rfind('/') {
        Some(idx) => &pat[..=idx],
        None => "",
    }
}

fn tail_after_globstar(pat: &str) -> Option<&str> {
    pat.rsplit_once("**/").map(|(_, tail)| tail)
}

fn expand_simple_braces(pat: &str, cap: usize) -> Vec<String> {
    let Some(open) = pat.find('{') else {
        return vec![pat.to_string()];
    };
    let Some(rel_close) = pat[open..].find('}') else {
        return vec![pat.to_string()];
    };
    let close = open + rel_close;
    let inner = &pat[open + 1..close];
    if inner.contains('{') {
        return vec![pat.to_string()];
    }
    let prefix = &pat[..open];
    let suffix = &pat[close + 1..];
    inner
        .split(',')
        .take(cap)
        .map(|part| format!("{prefix}{part}{suffix}"))
        .collect()
}

fn instantiate_wildcards(pat: &str, globstar_sub: &str, star_sub: &str) -> String {
    let mut out = String::with_capacity(pat.len());
    let bytes = pat.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'*' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                out.push_str(globstar_sub);
                i += 2;
            }
            b'*' => {
                out.push_str(star_sub);
                i += 1;
            }
            b'?' => {
                out.push('a');
                i += 1;
            }
            b'[' => {
                if let Some(rel_end) = pat[i + 1..].find(']') {
                    let cls = &pat[i + 1..i + 1 + rel_end];
                    let ch = cls
                        .chars()
                        .find(|&c| c != '!' && c != '^')
                        .unwrap_or('a');
                    out.push(ch);
                    i += rel_end + 2;
                } else {
                    out.push('[');
                    i += 1;
                }
            }
            _ => {
                let ch = pat[i..].chars().next().unwrap_or('a');
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    out
}

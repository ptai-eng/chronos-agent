//! Cross-platform 4-tier coverage path matcher against indexed workspace files.
//!
//! Matching tiers:
//! 1. **Exact POSIX match** (normalizes `\`, verbatim prefixes, `./`, `..`, strips `workspace_root`)
//! 2. **Cobertura `<source>` prefix join** (and prefix strip when `raw_path` includes `<source>`)
//! 3. **Explicit `--strip-prefix`** exact match (disambiguates before suffix fallback)
//! 4. **Unique suffix match** on POSIX segment boundaries (ambiguous multi-matches are NEVER guessed)

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::graph::schema::normalize_graph_path;

/// Which matching tier resolved a coverage report path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchTier {
    ExactPosix,
    CoberturaSource,
    StripPrefix,
    UniqueSuffix,
}

/// Resolution result for a single `ParsedCoverageFile::raw_path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchOutcome {
    Matched { rel_path: String, tier: MatchTier },
    Ambiguous { raw_path: String, candidates: Vec<String> },
    Unmatched { raw_path: String },
}

/// Pre-indexed workspace path matcher for `O(1)` exact and `O(basename_bucket)` suffix resolution.
pub struct PathMatcher {
    workspace_root: Option<String>,
    strip_prefix: Option<String>,
    exact: HashMap<String, String>,
    exact_lower: HashMap<String, Vec<String>>,
    by_basename: HashMap<String, Vec<String>>,
}

impl PathMatcher {
    /// Construct a matcher over canonical workspace-relative POSIX paths.
    pub fn new<I, S>(indexed_files: I, workspace_root: Option<&Path>, strip_prefix: Option<&str>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let root_norm = workspace_root.map(|r| {
            normalize_coverage_path(&r.to_string_lossy(), None)
                .trim_end_matches('/')
                .to_string()
        });
        let strip_norm = strip_prefix
            .map(|p| normalize_coverage_path(p, None).trim_end_matches('/').to_string())
            .filter(|s| !s.is_empty());

        let mut exact = HashMap::new();
        let mut exact_lower: HashMap<String, Vec<String>> = HashMap::new();
        let mut by_basename: HashMap<String, Vec<String>> = HashMap::new();
        let mut seen = HashSet::new();

        for raw in indexed_files {
            let rel = normalize_coverage_path(&raw.into(), workspace_root);
            if rel.is_empty() || !seen.insert(rel.clone()) {
                continue;
            }
            exact.insert(rel.clone(), rel.clone());
            let lower = rel.to_ascii_lowercase();
            exact_lower.entry(lower).or_default().push(rel.clone());
            let base = basename(&rel).to_string();
            by_basename.entry(base).or_default().push(rel);
        }

        for list in exact_lower.values_mut() {
            list.sort_unstable();
        }
        for list in by_basename.values_mut() {
            list.sort_unstable();
        }

        Self {
            workspace_root: root_norm.filter(|s| !s.is_empty()),
            strip_prefix: strip_norm,
            exact,
            exact_lower,
            by_basename,
        }
    }

    /// Resolve a foreign/local coverage path against indexed workspace files.
    pub fn match_path(&self, raw_path: &str, source_hints: &[String]) -> MatchOutcome {
        let raw_norm = normalize_coverage_path(raw_path, None);
        if raw_norm.is_empty() {
            return MatchOutcome::Unmatched {
                raw_path: raw_path.to_string(),
            };
        }

        // Tier 1: Exact POSIX match (after stripping workspace_root if present).
        let stripped_root = self
            .workspace_root
            .as_deref()
            .and_then(|root| strip_path_prefix(&raw_norm, root))
            .unwrap_or(raw_norm.as_str());
        if let Some(hit) = self.lookup_exact(stripped_root) {
            return MatchOutcome::Matched {
                rel_path: hit,
                tier: MatchTier::ExactPosix,
            };
        }

        // Tier 2: Cobertura `<source>` prefix join (and `<source>` prefix strip fallback).
        for hint in source_hints {
            let hint_norm = normalize_coverage_path(hint, None);
            let hint_trimmed = hint_norm.trim_end_matches('/');
            if hint_trimmed.is_empty() {
                continue;
            }
            let joined = format!("{hint_trimmed}/{}", raw_norm.trim_start_matches('/'));
            let joined_norm = collapse_posix_segments(&joined);
            let joined_rel = self
                .workspace_root
                .as_deref()
                .and_then(|root| strip_path_prefix(&joined_norm, root))
                .unwrap_or(joined_norm.as_str());
            if let Some(hit) = self.lookup_exact(joined_rel) {
                return MatchOutcome::Matched {
                    rel_path: hit,
                    tier: MatchTier::CoberturaSource,
                };
            }
            if let Some(stripped) = strip_path_prefix(&raw_norm, hint_trimmed) {
                if let Some(hit) = self.lookup_exact(stripped) {
                    return MatchOutcome::Matched {
                        rel_path: hit,
                        tier: MatchTier::CoberturaSource,
                    };
                }
            }
        }

        // Tier 4 (explicit user override): --strip-prefix exact match before suffix guessing.
        if let Some(prefix) = self.strip_prefix.as_deref() {
            if let Some(stripped) = strip_path_prefix(&raw_norm, prefix) {
                if let Some(hit) = self.lookup_exact(stripped) {
                    return MatchOutcome::Matched {
                        rel_path: hit,
                        tier: MatchTier::StripPrefix,
                    };
                }
            }
        }

        // Tier 3: Unique suffix match on POSIX segment boundaries (never guess ties).
        self.match_unique_suffix(raw_path, stripped_root)
    }

    fn lookup_exact(&self, candidate: &str) -> Option<String> {
        let trimmed = candidate.trim_start_matches("./").trim_start_matches('/');
        if let Some(hit) = self.exact.get(trimmed) {
            return Some(hit.clone());
        }
        if cfg!(windows) {
            let lower = trimmed.to_ascii_lowercase();
            if let Some(hits) = self.exact_lower.get(&lower) {
                if hits.len() == 1 {
                    return Some(hits[0].clone());
                }
            }
        }
        None
    }

    fn match_unique_suffix(&self, raw_path: &str, normalized: &str) -> MatchOutcome {
        let base = basename(normalized);
        let Some(bucket) = self.by_basename.get(base) else {
            return MatchOutcome::Unmatched {
                raw_path: raw_path.to_string(),
            };
        };

        // 3a: CI absolute path ending with "/<indexed_rel>" (pick longest matching indexed rel).
        let mut best_len = 0usize;
        let mut best_hits: Vec<String> = Vec::new();
        for rel in bucket {
            if path_ends_with_segment(normalized, rel) {
                if rel.len() > best_len {
                    best_len = rel.len();
                    best_hits.clear();
                    best_hits.push(rel.clone());
                } else if rel.len() == best_len {
                    best_hits.push(rel.clone());
                }
            }
        }
        if best_hits.len() == 1 {
            return MatchOutcome::Matched {
                rel_path: best_hits.pop().expect("len == 1"),
                tier: MatchTier::UniqueSuffix,
            };
        }
        if best_hits.len() > 1 {
            best_hits.sort_unstable();
            return MatchOutcome::Ambiguous {
                raw_path: raw_path.to_string(),
                candidates: best_hits,
            };
        }

        // 3b: Workspace-relative suffix of `normalized` (longest to shortest; require >= 2
        // segments when `normalized` itself has >= 2 segments so unrelated basenames don't collide).
        let clean = normalized.trim_start_matches('/');
        let segs: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
        let min_segs = if segs.len() >= 2 { 2 } else { 1 };
        for start in 0..=segs.len().saturating_sub(min_segs) {
            let suffix = segs[start..].join("/");
            let mut hits: Vec<String> = bucket
                .iter()
                .filter(|rel| path_ends_with_segment(rel, &suffix))
                .cloned()
                .collect();
            if hits.is_empty() {
                continue;
            }
            if hits.len() == 1 {
                return MatchOutcome::Matched {
                    rel_path: hits.pop().expect("len == 1"),
                    tier: MatchTier::UniqueSuffix,
                };
            }
            hits.sort_unstable();
            return MatchOutcome::Ambiguous {
                raw_path: raw_path.to_string(),
                candidates: hits,
            };
        }

        MatchOutcome::Unmatched {
            raw_path: raw_path.to_string(),
        }
    }
}

/// Normalize a coverage path to clean POSIX format, resolving `.` / `..` segments lexically.
pub fn normalize_coverage_path(raw: &str, workspace_root: Option<&Path>) -> String {
    let base = normalize_graph_path(Path::new(raw.trim()), workspace_root);
    collapse_posix_segments(&base)
}

fn collapse_posix_segments(path: &str) -> String {
    let is_unc = path.starts_with("//");
    let is_abs = !is_unc && path.starts_with('/');
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if let Some(&last) = out.last() {
                    if last != ".." && !is_drive_root(last) {
                        out.pop();
                    } else if !is_abs && !is_unc {
                        out.push("..");
                    }
                } else if !is_abs && !is_unc {
                    out.push("..");
                }
            }
            s => out.push(s),
        }
    }
    let joined = out.join("/");
    if is_unc {
        format!("//{joined}")
    } else if is_abs {
        format!("/{joined}")
    } else {
        joined
    }
}

fn is_drive_root(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn strip_path_prefix<'a>(path: &'a str, prefix: &str) -> Option<&'a str> {
    let p_trimmed = prefix.trim_end_matches('/');
    if p_trimmed.is_empty() {
        return None;
    }
    let matches = if path.starts_with(p_trimmed) {
        true
    } else {
        cfg!(windows)
            && path.len() >= p_trimmed.len()
            && path
                .get(..p_trimmed.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(p_trimmed))
    };
    if !matches {
        return None;
    }
    let tail = &path[p_trimmed.len()..];
    if tail.is_empty() {
        Some("")
    } else {
        tail.strip_prefix('/')
    }
}

fn path_ends_with_segment(full: &str, suffix: &str) -> bool {
    if full == suffix {
        return true;
    }
    let suffix_len = suffix.len();
    if full.len() <= suffix_len {
        return false;
    }
    let boundary = full.len() - suffix_len;
    let matches = if full.ends_with(suffix) {
        true
    } else {
        cfg!(windows)
            && full
                .get(boundary..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
    };
    matches && full.as_bytes().get(boundary - 1) == Some(&b'/')
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

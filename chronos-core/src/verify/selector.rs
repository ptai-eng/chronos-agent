//! # Multi-Tier Graph-Guided Test Selector (Uncapped Tier 1)
//!
//! Maps changed files/symbols from `GitScopeResult` to runnable verification targets across
//! explicit epistemic confidence tiers:
//! - **Tier 1 (`graph_traced`)**: Reverse BFS `find_covering_tests` + uncapped depth-6
//!   verification surface tracing (NO 8-item truncation cap from `audit.rs:201`).
//! - **Tier 2a (`inline_test`)**: Same-file `TestCase` nodes.
//! - **Tier 2b (`filename_fallback`)**: Source file **stem** matching (fixes
//!   `mutation/selector.rs:84`, which matched symbol name instead of file stem).
//! - **Tier 2c (`co_change_fallback`)**: `EdgeKind::CoChangesWith` partners with
//!   `confidence >= 50%` that are test files.
//! - **Tier 3 (`unverified`)**: Unmatched symbols emitted explicitly in `unverified_symbols`.

use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::route_guard::is_test_path;
use crate::graph::query::VerificationSurface;
use crate::graph::schema::{ChronosGraph, ChronosNode, EdgeKind, NodeId, NodeKind};
use crate::verify::git_scope::{ChangedFile, GitScopeResult};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

const SURFACE_TRACE_DEPTH: usize = 6;
const MIN_CO_CHANGE_CONFIDENCE: usize = 50;

/// Explicit epistemic tier explaining how a test was selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SelectionTier {
    GraphTraced,
    InlineTest,
    FilenameFallback,
    CoChangeFallback,
    Unverified,
}

impl SelectionTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::GraphTraced => "graph_traced",
            Self::InlineTest => "inline_test",
            Self::FilenameFallback => "filename_fallback",
            Self::CoChangeFallback => "co_change_fallback",
            Self::Unverified => "unverified",
        }
    }

    pub fn is_tier1(self) -> bool {
        self == Self::GraphTraced
    }

    fn confidence(self) -> f32 {
        match self {
            Self::GraphTraced => 0.95,
            Self::InlineTest => 0.70,
            Self::FilenameFallback => 0.55,
            Self::CoChangeFallback => 0.45,
            Self::Unverified => 0.0,
        }
    }
}

/// Compact reference to a changed AST symbol resolved from a git diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedSymbolRef {
    pub node_id: NodeId,
    pub name: String,
    pub qualified_name: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    pub kind: NodeKind,
}

/// A selected test case or file-level test target annotated with its selection tier.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SelectedTest {
    pub test_id: Option<String>,
    pub test_name: String,
    pub test_file: String,
    pub test_line: usize,
    pub tier: SelectionTier,
    pub is_file_level: bool,
    pub confidence: f32,
    pub via_symbol: String,
    pub hop_distance: usize,
}

/// Changed symbol with zero covering tests discovered across Tiers 1–2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnverifiedSymbol {
    pub name: String,
    pub file: String,
    pub line: usize,
    pub reason: String,
}

/// Complete multi-tier test selection result for a diff or symbol set.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SelectionPlan {
    pub changed_symbols: Vec<ChangedSymbolRef>,
    pub selected_tests: Vec<SelectedTest>,
    pub verification_surfaces: Vec<VerificationSurface>,
    pub unverified_symbols: Vec<UnverifiedSymbol>,
    pub unverified_files: Vec<String>,
    pub fallback_tiers_used: Vec<SelectionTier>,
    pub truncated: bool,
}

/// Return true if `path` is a test file across Rust, TS/JS, Python, Go, Java, and C/C++.
pub fn is_test_file_path(path: &Path) -> bool {
    if is_test_path(path) {
        return true;
    }
    let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = file_name.to_ascii_lowercase();
    let stem = file_name.rsplit_once('.').map(|(s, _)| s).unwrap_or(file_name);
    let stem_lower = stem.to_ascii_lowercase();

    if lower.ends_with(".java") && (stem.ends_with("Test") || stem.ends_with("Tests") || stem.ends_with("IT")) {
        return true;
    }
    if matches!(
        path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref(),
        Some("c" | "cc" | "cpp" | "cxx")
    ) && (stem_lower.starts_with("test_") || stem_lower.ends_with("_test") || stem_lower.ends_with("_tests"))
    {
        return true;
    }
    false
}

fn norm_path(p: &str) -> String {
    p.trim_start_matches("./").replace('\\', "/")
}

fn paths_match(node_path: &str, rel_path: &str) -> bool {
    let n = norm_path(node_path);
    let r = norm_path(rel_path);
    if n.is_empty() || r.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        if n.eq_ignore_ascii_case(&r) {
            return true;
        }
        let suffix = format!("/{r}");
        n.len() > suffix.len() && n[n.len() - suffix.len()..].eq_ignore_ascii_case(&suffix)
    }
    #[cfg(not(windows))]
    {
        n == r || n.ends_with(&format!("/{r}"))
    }
}

fn normalize_stem_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

fn source_file_stem(rel_path: &str) -> Option<String> {
    let file_name = Path::new(rel_path).file_name()?.to_str()?;
    let stem = file_name.split('.').next()?;
    let lower = stem.to_ascii_lowercase();
    let generic = [
        "mod", "lib", "main", "index", "__init__", "utils", "helpers", "types", "config",
        "constants", "errors",
    ];
    if lower.len() < 3 || generic.contains(&lower.as_str()) {
        return None;
    }
    Some(stem.to_string())
}

fn test_stem_matches_source(test_file: &str, source_stem: &str) -> bool {
    let Some(file_name) = Path::new(test_file).file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower_name = file_name.to_ascii_lowercase();
    let raw_stem = lower_name
        .strip_suffix(".test.ts")
        .or_else(|| lower_name.strip_suffix(".spec.ts"))
        .or_else(|| lower_name.strip_suffix(".test.tsx"))
        .or_else(|| lower_name.strip_suffix(".spec.tsx"))
        .or_else(|| lower_name.strip_suffix(".test.js"))
        .or_else(|| lower_name.strip_suffix(".spec.js"))
        .or_else(|| lower_name.strip_suffix(".test.jsx"))
        .or_else(|| lower_name.strip_suffix(".spec.jsx"))
        .or_else(|| lower_name.strip_suffix(".test.mjs"))
        .or_else(|| lower_name.strip_suffix(".spec.mjs"))
        .unwrap_or_else(|| {
            lower_name
                .rsplit_once('.')
                .map(|(s, _)| s)
                .unwrap_or(&lower_name)
        });
    let stripped = raw_stem
        .strip_prefix("test_")
        .or_else(|| raw_stem.strip_suffix("_tests"))
        .or_else(|| raw_stem.strip_suffix("_test"))
        .or_else(|| raw_stem.strip_suffix("tests"))
        .or_else(|| raw_stem.strip_suffix("test"))
        .unwrap_or(raw_stem);

    let key = normalize_stem_key(source_stem);
    if key.is_empty() {
        return false;
    }
    let test_key = normalize_stem_key(stripped);
    if test_key == key {
        return true;
    }
    let src_tokens: Vec<String> = source_stem
        .split(['_', '-'])
        .filter(|s| !s.is_empty())
        .map(normalize_stem_key)
        .collect();
    let tst_tokens: Vec<String> = raw_stem
        .split(['_', '-', '.'])
        .filter(|s| !s.is_empty() && !matches!(*s, "test" | "tests" | "spec" | "integration"))
        .map(normalize_stem_key)
        .collect();
    !src_tokens.is_empty()
        && tst_tokens.len() >= src_tokens.len()
        && tst_tokens.windows(src_tokens.len()).any(|w| w == src_tokens.as_slice())
}

/// Map `GitScopeResult` changed files/hunks/pure-renames to graph symbols and unverified files.
pub fn map_diff_to_symbols(
    graph: &ChronosGraph,
    changed_files: &[ChangedFile],
) -> (Vec<ChangedSymbolRef>, Vec<String>) {
    let mut symbols = Vec::new();
    let mut unverified_files = Vec::new();
    let mut seen_ids = HashSet::new();
    let all_nodes = graph.all_nodes();

    for cf in changed_files {
        let Some(rel) = cf.primary_rel_path() else {
            continue;
        };
        let norm_rel = norm_path(rel);
        if !LanguageDispatcher::is_supported(Path::new(&norm_rel)) {
            unverified_files.push(norm_rel);
            continue;
        }
        let file_nodes: Vec<&ChronosNode> = all_nodes
            .iter()
            .copied()
            .filter(|n| {
                n.kind != NodeKind::File
                    && paths_match(&n.location.file.to_string_lossy(), &norm_rel)
            })
            .collect();

        let mut matched_any = false;
        for node in file_nodes {
            let start = node.location.start_line.max(1);
            let end = node.location.end_line.max(start);
            if cf.touches_line_range(start, end) && seen_ids.insert(node.id.clone()) {
                symbols.push(ChangedSymbolRef {
                    node_id: node.id.clone(),
                    name: node.name.clone(),
                    qualified_name: node.qualified_name.clone(),
                    file: norm_rel.clone(),
                    start_line: start,
                    end_line: end,
                    kind: node.kind.clone(),
                });
                matched_any = true;
            }
        }
        if !matched_any {
            unverified_files.push(norm_rel);
        }
    }

    unverified_files.sort();
    unverified_files.dedup();
    (symbols, unverified_files)
}

/// Uncapped reverse BFS from `target_id` up to `max_depth` hops over `Calls` and `Tests` edges.
fn trace_uncapped_surfaces(
    graph: &ChronosGraph,
    target_id: &NodeId,
    max_depth: usize,
) -> (Vec<VerificationSurface>, HashMap<NodeId, usize>) {
    let Some(target_node) = graph.get_node(target_id) else {
        return (Vec::new(), HashMap::new());
    };
    let mut surfaces = Vec::new();
    let mut test_hops = HashMap::new();
    let mut seen_surfaces = HashSet::new();
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();

    visited.insert(target_id.clone());
    queue.push_back((target_id.clone(), vec![target_node.name.clone()], 0usize));

    while let Some((curr_id, chain_rev, depth)) = queue.pop_front() {
        let Some(curr_node) = graph.get_node(&curr_id) else {
            continue;
        };
        let callers = graph.callers_of(&curr_id);
        let file_norm = norm_path(&curr_node.location.file.to_string_lossy());
        let is_api_route = curr_node.kind == NodeKind::ApiRoute;
        let is_cli_cmd = curr_node.name == "main"
            || curr_node.name.starts_with("cmd_")
            || curr_node.name.starts_with("run_")
            || (callers.is_empty()
                && (file_norm.contains("cli")
                    || file_norm.contains("commands/")
                    || file_norm.ends_with("main.rs")
                    || file_norm.ends_with("main.py")
                    || file_norm.ends_with("main.go")));
        let is_test_case = curr_node.kind == NodeKind::TestCase;
        let is_root_fn = callers.is_empty()
            && curr_node.kind == NodeKind::Function
            && (curr_node.heuristics.fan_out > 0 || depth > 0);

        if is_test_case {
            test_hops.entry(curr_id.clone()).or_insert(depth);
        }

        if (is_api_route || is_cli_cmd || is_test_case || is_root_fn)
            && seen_surfaces.insert(curr_id.clone())
        {
            let mut call_chain = chain_rev.clone();
            call_chain.reverse();
            let surface_kind = if is_api_route {
                "ApiRoute"
            } else if is_cli_cmd {
                "CliCommand"
            } else if is_test_case {
                "TestCase"
            } else {
                "RootEntrypoint"
            };
            surfaces.push(VerificationSurface {
                surface_kind: surface_kind.to_string(),
                name: curr_node.name.clone(),
                file: file_norm.clone(),
                line: curr_node.location.start_line,
                hop_distance: depth,
                call_chain: call_chain.clone(),
                suggested_verification: format!(
                    "Verify {} '{}' ({}:{}) — reaches '{}' in {} hop(s): {}",
                    surface_kind,
                    curr_node.name,
                    file_norm,
                    curr_node.location.start_line,
                    target_node.name,
                    depth,
                    call_chain.join(" -> ")
                ),
            });
        }

        if depth >= max_depth {
            continue;
        }
        for caller in callers {
            if visited.insert(caller.id.clone()) {
                let mut next_chain = chain_rev.clone();
                next_chain.push(caller.name.clone());
                queue.push_back((caller.id.clone(), next_chain, depth + 1));
            }
        }
    }

    for test_node in graph.find_covering_tests(target_id) {
        let hops = *test_hops.entry(test_node.id.clone()).or_insert(1);
        if seen_surfaces.insert(test_node.id.clone()) {
            let file_norm = norm_path(&test_node.location.file.to_string_lossy());
            surfaces.push(VerificationSurface {
                surface_kind: "TestCase".to_string(),
                name: test_node.name.clone(),
                file: file_norm.clone(),
                line: test_node.location.start_line,
                hop_distance: hops,
                call_chain: vec![test_node.name.clone(), target_node.name.clone()],
                suggested_verification: format!(
                    "Execute covering test '{}' ({}:{}) — covers '{}'",
                    test_node.name, file_norm, test_node.location.start_line, target_node.name
                ),
            });
        }
    }

    (surfaces, test_hops)
}

fn push_selected_test(
    out: &mut Vec<SelectedTest>,
    seen: &mut HashSet<(String, String)>,
    candidate: SelectedTest,
    max_tests: Option<usize>,
    truncated: &mut bool,
) {
    let key = (candidate.test_file.clone(), candidate.test_name.clone());
    if !seen.insert(key) {
        return;
    }
    if let Some(cap) = max_tests {
        if out.len() >= cap {
            *truncated = true;
            return;
        }
    }
    out.push(candidate);
}

/// Select tests across Tiers 1 -> 2a -> 2b -> 2c -> 3 without capping Tier-1 surfaces unless requested.
pub fn select_tests_for_symbols(
    graph: &ChronosGraph,
    symbols: &[ChangedSymbolRef],
    max_tests: Option<usize>,
) -> SelectionPlan {
    let mut tests_by_file: HashMap<String, Vec<&ChronosNode>> = HashMap::new();
    let mut all_test_nodes: Vec<(&ChronosNode, String)> = Vec::new();
    let mut all_test_files: HashSet<String> = HashSet::new();

    for node in graph.nodes_by_kind(&NodeKind::TestCase) {
        let f = norm_path(&node.location.file.to_string_lossy());
        tests_by_file.entry(f.clone()).or_default().push(node);
        all_test_files.insert(f.clone());
        all_test_nodes.push((node, f));
    }

    // Build undirected CoChangesWith adjacency once (O(E)).
    let mut co_change_adj: HashMap<String, Vec<(String, usize)>> = HashMap::new();
    for (src_id, dst_id, edge) in graph.all_edges() {
        if !matches!(edge.kind, EdgeKind::CoChangesWith) {
            continue;
        }
        let conf = edge.call_site_line.unwrap_or(0);
        if conf < MIN_CO_CHANGE_CONFIDENCE {
            continue;
        }
        let (Some(src), Some(dst)) = (graph.get_node(&src_id), graph.get_node(&dst_id)) else {
            continue;
        };
        let sf = norm_path(&src.location.file.to_string_lossy());
        let df = norm_path(&dst.location.file.to_string_lossy());
        if sf == df {
            continue;
        }
        co_change_adj.entry(sf.clone()).or_default().push((df.clone(), conf));
        co_change_adj.entry(df).or_default().push((sf, conf));
    }

    let mut plan = SelectionPlan {
        changed_symbols: symbols.to_vec(),
        ..Default::default()
    };
    let mut seen_tests = HashSet::new();
    let mut seen_surfaces = HashSet::new();
    let mut fallback_set = HashSet::new();

    for sym in symbols {
        let (surfaces, test_hops) = trace_uncapped_surfaces(graph, &sym.node_id, SURFACE_TRACE_DEPTH);
        for surf in surfaces {
            let key = (surf.surface_kind.clone(), surf.file.clone(), surf.name.clone());
            if seen_surfaces.insert(key) {
                plan.verification_surfaces.push(surf);
            }
        }

        // Tier 1: graph_traced (directly changed TestCase or reverse-BFS covering TestCase)
        let mut covering = graph.find_covering_tests(&sym.node_id);
        if covering.is_empty() && sym.kind == NodeKind::TestCase {
            if let Some(n) = graph.get_node(&sym.node_id) {
                covering.push(n);
            }
        }
        if !covering.is_empty() {
            for t in covering {
                let tf = norm_path(&t.location.file.to_string_lossy());
                let hops = test_hops.get(&t.id).copied().unwrap_or(1);
                push_selected_test(
                    &mut plan.selected_tests,
                    &mut seen_tests,
                    SelectedTest {
                        test_id: Some(t.id.to_string()),
                        test_name: t.name.clone(),
                        test_file: tf,
                        test_line: t.location.start_line,
                        tier: SelectionTier::GraphTraced,
                        is_file_level: false,
                        confidence: SelectionTier::GraphTraced.confidence(),
                        via_symbol: sym.name.clone(),
                        hop_distance: hops,
                    },
                    max_tests,
                    &mut plan.truncated,
                );
            }
            continue;
        }

        // Tier 2a: inline_test (same-file TestCase nodes)
        let inline_hits: Vec<&ChronosNode> = tests_by_file
            .iter()
            .filter(|(f, _)| paths_match(f, &sym.file))
            .flat_map(|(_, nodes)| nodes.iter().copied())
            .collect();
        if !inline_hits.is_empty() {
            fallback_set.insert(SelectionTier::InlineTest);
            for t in inline_hits {
                let tf = norm_path(&t.location.file.to_string_lossy());
                push_selected_test(
                    &mut plan.selected_tests,
                    &mut seen_tests,
                    SelectedTest {
                        test_id: Some(t.id.to_string()),
                        test_name: t.name.clone(),
                        test_file: tf,
                        test_line: t.location.start_line,
                        tier: SelectionTier::InlineTest,
                        is_file_level: false,
                        confidence: SelectionTier::InlineTest.confidence(),
                        via_symbol: sym.name.clone(),
                        hop_distance: 0,
                    },
                    max_tests,
                    &mut plan.truncated,
                );
            }
            continue;
        }

        // Tier 2b: filename_fallback (source file stem matching, not symbol name)
        if let Some(stem) = source_file_stem(&sym.file) {
            let mut matched_stem: Vec<(&ChronosNode, &str)> = Vec::new();
            for (node, tf) in &all_test_nodes {
                if test_stem_matches_source(tf, &stem) {
                    matched_stem.push((node, tf.as_str()));
                }
            }
            if !matched_stem.is_empty() {
                fallback_set.insert(SelectionTier::FilenameFallback);
                for (t, tf) in matched_stem {
                    push_selected_test(
                        &mut plan.selected_tests,
                        &mut seen_tests,
                        SelectedTest {
                            test_id: Some(t.id.to_string()),
                            test_name: t.name.clone(),
                            test_file: tf.to_string(),
                            test_line: t.location.start_line,
                            tier: SelectionTier::FilenameFallback,
                            is_file_level: false,
                            confidence: SelectionTier::FilenameFallback.confidence(),
                            via_symbol: sym.name.clone(),
                            hop_distance: 0,
                        },
                        max_tests,
                        &mut plan.truncated,
                    );
                }
                continue;
            }
        }

        // Tier 2c: co_change_fallback (CoChangesWith partners with confidence >= 50% that are test files)
        let mut co_partners: Vec<(String, usize)> = co_change_adj
            .iter()
            .filter(|(k, _)| paths_match(k, &sym.file))
            .flat_map(|(_, v)| v.iter().cloned())
            .filter(|(partner, _)| all_test_files.contains(partner) || is_test_file_path(Path::new(partner)))
            .collect();
        co_partners.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        co_partners.dedup_by(|a, b| a.0 == b.0);

        if !co_partners.is_empty() {
            fallback_set.insert(SelectionTier::CoChangeFallback);
            for (partner_file, conf) in co_partners {
                if let Some(nodes) = tests_by_file.get(&partner_file) {
                    for t in nodes {
                        push_selected_test(
                            &mut plan.selected_tests,
                            &mut seen_tests,
                            SelectedTest {
                                test_id: Some(t.id.to_string()),
                                test_name: t.name.clone(),
                                test_file: partner_file.clone(),
                                test_line: t.location.start_line,
                                tier: SelectionTier::CoChangeFallback,
                                is_file_level: false,
                                confidence: (conf.min(100) as f32) / 100.0 * 0.6,
                                via_symbol: sym.name.clone(),
                                hop_distance: 0,
                            },
                            max_tests,
                            &mut plan.truncated,
                        );
                    }
                } else {
                    push_selected_test(
                        &mut plan.selected_tests,
                        &mut seen_tests,
                        SelectedTest {
                            test_id: None,
                            test_name: String::new(),
                            test_file: partner_file,
                            test_line: 1,
                            tier: SelectionTier::CoChangeFallback,
                            is_file_level: true,
                            confidence: (conf.min(100) as f32) / 100.0 * 0.5,
                            via_symbol: sym.name.clone(),
                            hop_distance: 0,
                        },
                        max_tests,
                        &mut plan.truncated,
                    );
                }
            }
            continue;
        }

        // Tier 3: unverified
        fallback_set.insert(SelectionTier::Unverified);
        plan.unverified_symbols.push(UnverifiedSymbol {
            name: sym.name.clone(),
            file: sym.file.clone(),
            line: sym.start_line,
            reason: "No covering tests via graph edges, same-file inline tests, file-stem match, or >=50% co-change test partner".to_string(),
        });
    }

    let mut fallback_tiers: Vec<SelectionTier> = fallback_set.into_iter().collect();
    fallback_tiers.sort();
    plan.fallback_tiers_used = fallback_tiers;
    plan
}

/// Convenience entry point mapping `GitScopeResult` directly into a `SelectionPlan`.
pub fn select_tests_for_diff(
    graph: &ChronosGraph,
    diff: &GitScopeResult,
    max_tests: Option<usize>,
) -> SelectionPlan {
    let (symbols, unverified_files) = map_diff_to_symbols(graph, &diff.files);
    let mut plan = select_tests_for_symbols(graph, &symbols, max_tests);
    plan.unverified_files = unverified_files;
    plan
}

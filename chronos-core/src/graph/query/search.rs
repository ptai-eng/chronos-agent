//! # BM25 Search & Code Snippet Extraction
//!
//! Implements identifier-tokenized BM25 + regex + structural graph search,
//! verbatim/outline code snippet retrieval, and identifier tokenization helpers.

use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::edit::{FreshParsedFile, FreshSymbolSpan};
use crate::ast::plan::hash::compute_symbol_hash_for_fresh;
use crate::contract::signature::extract_header_signature;
use crate::graph::algorithms::PprDirection;
use crate::graph::schema::{ChronosNode, NodeId, NodeKind, StaticHeuristics};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use super::{GraphQueryEngine, NodeSummary};

/// Request parameters for BM25 + Regex + Structural Graph Search.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GraphSearchRequest {
    /// Natural-language or keyword query (splits camelCase & snake_case, ranked by BM25 + label boost)
    pub query: Option<String>,
    /// Regex pattern to match against symbol name or qualified_name
    pub name_pattern: Option<String>,
    /// Optional substring or regex filter on file path
    pub file_pattern: Option<String>,
    /// Optional node kind filter: "Function" | "Class" | "ApiRoute" | "TestCase"
    pub kind: Option<String>,
    /// Minimum total degree (`fan_in + fan_out`)
    pub min_degree: Option<u32>,
    /// Minimum nested loop depth (`transitive_loop_depth`)
    pub min_loop_depth: Option<u32>,
    /// Max results per page (default 50)
    pub limit: usize,
    /// Pagination offset (default 0)
    pub offset: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredNodeMatch {
    pub score: f32,
    pub pagerank: f64,
    pub node: NodeSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphSearchResponse {
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub has_more: bool,
    pub results: Vec<ScoredNodeMatch>,
}

/// Full code snippet response with caller/callee/test topology and AST complexity metrics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeSnippetResult {
    pub id: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub file: String,
    pub start_line: usize,
    pub end_line: usize,
    #[serde(default)]
    pub start_byte: usize,
    #[serde(default)]
    pub end_byte: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_hash: Option<String>,
    pub source_code: String,
    pub pagerank_score: f64,
    pub heuristics: StaticHeuristics,
    pub callers: Vec<String>,
    pub callees: Vec<String>,
    pub covering_tests: Vec<String>,
}

impl<'g> GraphQueryEngine<'g> {
    /// Search the 4D knowledge graph using BM25 identifier tokenization (`camelCase` / `snake_case`),
    /// regex matching, degree/loop filters, and structural label boosting.
    pub fn search_graph(&self, req: &GraphSearchRequest) -> GraphSearchResponse {
        let limit = if req.limit == 0 { 50 } else { req.limit.min(500) };
        let pagerank = self.graph.compute_pagerank(15, 0.85);

        let name_regex = req
            .name_pattern
            .as_ref()
            .and_then(|pat| Regex::new(pat).ok());
        let file_regex = req
            .file_pattern
            .as_ref()
            .and_then(|pat| Regex::new(pat).ok());

        let query_tokens: Vec<String> = req
            .query
            .as_ref()
            .map(|q| tokenize_identifier(q))
            .unwrap_or_default();

        // Compute document frequencies for BM25 IDF across all nodes
        let all_nodes = self.graph.all_nodes();
        let total_docs = all_nodes.len().max(1) as f32;
        let mut doc_freq: HashMap<String, usize> = HashMap::new();
        if !query_tokens.is_empty() {
            for node in &all_nodes {
                let mut seen = HashSet::new();
                for tok in tokenize_identifier(&node.name)
                    .into_iter()
                    .chain(tokenize_identifier(&node.qualified_name))
                {
                    seen.insert(tok);
                }
                for tok in seen {
                    *doc_freq.entry(tok).or_insert(0) += 1;
                }
            }
        }

        let mut matches: Vec<ScoredNodeMatch> = Vec::new();

        for node in all_nodes {
            // Filter by kind
            if let Some(kind_filter) = &req.kind {
                let node_kind_str = format!("{:?}", node.kind);
                if !node_kind_str.eq_ignore_ascii_case(kind_filter) {
                    continue;
                }
            }

            // Filter by file pattern
            let file_str = node.location.file.to_string_lossy().replace('\\', "/");
            if let Some(fp) = &req.file_pattern {
                let matched = file_regex
                    .as_ref()
                    .map(|re| re.is_match(&file_str))
                    .unwrap_or_else(|| file_str.contains(fp));
                if !matched {
                    continue;
                }
            }

            // Filter by degree
            if let Some(min_deg) = req.min_degree {
                let deg = node.heuristics.fan_in + node.heuristics.fan_out;
                if deg < min_deg {
                    continue;
                }
            }

            // Filter by loop depth
            if let Some(min_ld) = req.min_loop_depth {
                if node.heuristics.transitive_loop_depth < min_ld {
                    continue;
                }
            }

            // Filter by regex name_pattern
            if let Some(pat) = &req.name_pattern {
                let matched = name_regex
                    .as_ref()
                    .map(|re| re.is_match(&node.name) || re.is_match(&node.qualified_name))
                    .unwrap_or_else(|| node.name.contains(pat));
                if !matched {
                    continue;
                }
            }

            // Compute BM25 + structural boost score
            let mut score = match node.kind {
                NodeKind::Function => 10.0,
                NodeKind::ApiRoute => 8.0,
                NodeKind::Class => 5.0,
                NodeKind::TestCase => 3.0,
                NodeKind::TypeDefinition => 2.0,
                NodeKind::File => 1.0,
            };

            if !query_tokens.is_empty() {
                let node_tokens = tokenize_identifier(&node.name);
                let qn_tokens = tokenize_identifier(&node.qualified_name);
                let mut bm25_hits = 0usize;
                let mut bm25_score = 0.0f32;

                for qtok in &query_tokens {
                    let tf_name = node_tokens
                        .iter()
                        .filter(|t| *t == qtok || (qtok.len() >= 3 && t.starts_with(qtok.as_str())))
                        .count() as f32
                        * 2.0;
                    let tf_qn = qn_tokens
                        .iter()
                        .filter(|t| *t == qtok || (qtok.len() >= 3 && t.starts_with(qtok.as_str())))
                        .count() as f32;
                    let sub_match = if node.name.to_lowercase().contains(qtok) {
                        1.0
                    } else {
                        0.0
                    };
                    let tf = tf_name + tf_qn + sub_match;

                    if tf > 0.0 {
                        bm25_hits += 1;
                        let df = *doc_freq.get(qtok).unwrap_or(&1) as f32;
                        let idf = ((total_docs - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.1);
                        let k1 = 1.2f32;
                        bm25_score += idf * ((tf * (k1 + 1.0)) / (tf + k1));
                    }
                }

                if bm25_hits == 0 {
                    continue;
                }
                score += bm25_score * 10.0 + (bm25_hits as f32) * 15.0;
                if node
                    .name
                    .eq_ignore_ascii_case(req.query.as_deref().unwrap_or(""))
                {
                    score += 50.0;
                }
            }

            let pr = pagerank.get(&node.id).copied().unwrap_or(0.0);
            score += (pr * 25.0) as f32;

            matches.push(ScoredNodeMatch {
                score,
                pagerank: pr,
                node: NodeSummary::from_node(node),
            });
        }

        matches.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.node.name.cmp(&b.node.name))
        });

        let total = matches.len();
        let results: Vec<ScoredNodeMatch> = matches
            .into_iter()
            .skip(req.offset)
            .take(limit)
            .collect();
        let has_more = total > req.offset + results.len();

        GraphSearchResponse {
            total,
            offset: req.offset,
            limit,
            has_more,
            results,
        }
    }

    /// Retrieve the exact source snippet (`start_line..=end_line`) for a symbol
    /// along with its callers, callees, covering tests, PageRank, and AST complexity metrics.
    pub fn get_code_snippet(
        &self,
        symbol_name: &str,
        file_filter: Option<&str>,
    ) -> Option<CodeSnippetResult> {
        self.get_code_snippet_with_options(symbol_name, file_filter, true)
    }

    /// Retrieve source snippet or progressive signature-only outline (`include_body = false`)
    /// preserving exact byte/line spans for subsequent `chronos_edit_symbol` calls.
    pub fn get_code_snippet_with_options(
        &self,
        symbol_name: &str,
        file_filter: Option<&str>,
        include_body: bool,
    ) -> Option<CodeSnippetResult> {
        let matched = self.graph.resolve_first_symbol(symbol_name, file_filter)?;
        self.build_snippet_for_node(matched, include_body)
    }

    pub(super) fn fuse_bm25_with_ppr(
        &self,
        bm25_candidates: Vec<(f32, &'g ChronosNode)>,
        file_filter: Option<&str>,
        cap: usize,
    ) -> Vec<(f32, &'g ChronosNode)> {
        if bm25_candidates.is_empty() {
            return Vec::new();
        }

        let mut best_bm25: HashMap<NodeId, (f32, &'g ChronosNode)> = HashMap::new();
        for (score, node) in bm25_candidates {
            best_bm25
                .entry(node.id.clone())
                .and_modify(|existing| {
                    if score > existing.0 {
                        existing.0 = score;
                    }
                })
                .or_insert((score, node));
        }

        let mut ranked_seeds: Vec<(f32, &'g ChronosNode)> = best_bm25.values().copied().collect();
        ranked_seeds.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.name.cmp(&b.1.name))
        });

        let seeds: Vec<(NodeId, f64)> = ranked_seeds
            .iter()
            .take(8)
            .map(|(score, node)| (node.id.clone(), (*score as f64).max(1e-6)))
            .collect();

        let ppr =
            self.graph
                .compute_personalized_pagerank(&seeds, PprDirection::Bidirectional, 15, 0.85);
        let max_ppr = ppr.values().copied().fold(0.0_f64, f64::max);
        if max_ppr <= 0.0 {
            ranked_seeds.truncate(cap);
            return ranked_seeds;
        }

        const PPR_FUSION_WEIGHT: f32 = 55.0;
        const PPR_NEIGHBOR_THRESHOLD: f64 = 0.05;

        let file_regex = file_filter.and_then(|pat| Regex::new(pat).ok());

        let mut fused: Vec<(f32, &'g ChronosNode)> = best_bm25
            .values()
            .map(|&(score, node)| {
                let norm_ppr = (ppr.get(&node.id).copied().unwrap_or(0.0) / max_ppr) as f32;
                (score + norm_ppr * PPR_FUSION_WEIGHT, node)
            })
            .collect();

        // Expand high-PPR subsystem neighbors connected to the BM25 seeds without exceeding cap.
        for node in self.graph.all_nodes() {
            if node.kind == NodeKind::File || best_bm25.contains_key(&node.id) {
                continue;
            }
            if let Some(fp) = file_filter {
                let file_str = node.location.file.to_string_lossy().replace('\\', "/");
                let matched = file_regex
                    .as_ref()
                    .map(|re| re.is_match(&file_str))
                    .unwrap_or_else(|| file_str.contains(fp));
                if !matched {
                    continue;
                }
            }
            let norm_ppr = ppr.get(&node.id).copied().unwrap_or(0.0) / max_ppr;
            if norm_ppr < PPR_NEIGHBOR_THRESHOLD {
                continue;
            }
            let kind_base = match node.kind {
                NodeKind::Function => 10.0,
                NodeKind::ApiRoute => 8.0,
                NodeKind::Class => 5.0,
                NodeKind::TestCase => 3.0,
                NodeKind::TypeDefinition => 2.0,
                NodeKind::File => 0.0,
            };
            fused.push((kind_base + (norm_ppr as f32) * PPR_FUSION_WEIGHT, node));
        }

        fused.sort_by(|a, b| {
            b.0.partial_cmp(&a.0)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.1.name.cmp(&b.1.name))
                .then_with(|| a.1.location.file.cmp(&b.1.location.file))
        });
        fused.truncate(cap);
        fused
    }

    pub(super) fn build_snippet_for_node(
        &self,
        matched: &ChronosNode,
        include_body: bool,
    ) -> Option<CodeSnippetResult> {
        let mut fresh_cache: HashMap<PathBuf, Option<FreshParsedFile>> = HashMap::new();
        self.build_snippet_for_node_cached(matched, include_body, &mut fresh_cache)
    }

    pub(super) fn build_snippet_for_node_cached(
        &self,
        matched: &ChronosNode,
        include_body: bool,
        fresh_cache: &mut HashMap<PathBuf, Option<FreshParsedFile>>,
    ) -> Option<CodeSnippetResult> {
        let pagerank = self.graph.compute_pagerank(15, 0.85);
        let pr = pagerank.get(&matched.id).copied().unwrap_or(0.0);

        let disk_path = self.graph.resolve_disk_path(&matched.location.file);
        let (fallback_content, symbol_hash) = if matched.kind != NodeKind::File
            && LanguageDispatcher::is_supported(&disk_path)
        {
            let entry = fresh_cache
                .entry(disk_path.clone())
                .or_insert_with(|| FreshParsedFile::from_disk(&disk_path).ok());
            if let Some(fresh) = entry.as_ref() {
                let sym_hash = find_matching_fresh_symbol(fresh, matched)
                    .map(|span| compute_symbol_hash_for_fresh(fresh, span));
                (None, sym_hash)
            } else {
                (std::fs::read_to_string(&disk_path).ok(), None)
            }
        } else {
            (std::fs::read_to_string(&disk_path).ok(), None)
        };
        let disk_content = fresh_cache
            .get(&disk_path)
            .and_then(|opt| opt.as_ref().map(|f| f.source.as_str()))
            .or(fallback_content.as_deref());
        let signature = disk_content
            .map(|c| extract_header_signature(matched, c))
            .or_else(|| matched.contract_signature.clone());

        let source_code = if include_body {
            if let Some(content) = disk_content {
                let lines: Vec<&str> = content.lines().collect();
                let start = matched.location.start_line.saturating_sub(1);
                let end = matched.location.end_line.min(lines.len()).max(start + 1);
                lines[start..end]
                    .iter()
                    .enumerate()
                    .map(|(idx, line)| format!("{:>4} | {}", start + idx + 1, line))
                    .collect::<Vec<_>>()
                    .join("\n")
            } else {
                format!(
                    "// Source file not readable on disk: {}",
                    matched.location.file.display()
                )
            }
        } else {
            let sig_line = signature.as_deref().unwrap_or(&matched.name);
            format!(
                "// [signature outline] {} (lines {}..={}, bytes {}..{})",
                sig_line,
                matched.location.start_line,
                matched.location.end_line,
                matched.location.start_byte,
                matched.location.end_byte
            )
        };

        let callers = self
            .graph
            .callers_of(&matched.id)
            .into_iter()
            .map(|n| n.name.clone())
            .collect();
        let callees = self
            .graph
            .callees_of(&matched.id)
            .into_iter()
            .map(|n| n.name.clone())
            .collect();
        let covering_tests = self
            .graph
            .tests_for(&matched.id)
            .into_iter()
            .map(|n| n.name.clone())
            .collect();

        Some(CodeSnippetResult {
            id: matched.id.to_string(),
            name: matched.name.clone(),
            qualified_name: matched.qualified_name.clone(),
            kind: format!("{:?}", matched.kind),
            file: matched.location.file.to_string_lossy().replace('\\', "/"),
            start_line: matched.location.start_line,
            end_line: matched.location.end_line,
            start_byte: matched.location.start_byte,
            end_byte: matched.location.end_byte,
            signature,
            symbol_hash,
            source_code,
            pagerank_score: pr,
            heuristics: matched.heuristics.clone(),
            callers,
            callees,
            covering_tests,
        })
    }
}

fn find_matching_fresh_symbol<'a>(
    fresh: &'a FreshParsedFile,
    matched: &ChronosNode,
) -> Option<&'a FreshSymbolSpan> {
    fresh
        .symbols
        .iter()
        .filter(|s| {
            s.kind == matched.kind
                && s.qualified_name == matched.qualified_name
                && s.name == matched.name
        })
        .min_by_key(|s| s.declaration_span.start_line.abs_diff(matched.location.start_line))
        .or_else(|| {
            fresh
                .symbols
                .iter()
                .filter(|s| s.kind == matched.kind && s.name == matched.name)
                .min_by_key(|s| s.declaration_span.start_line.abs_diff(matched.location.start_line))
        })
        .or_else(|| fresh.resolve_symbol(&matched.qualified_name))
        .or_else(|| fresh.resolve_symbol(&matched.name))
}

/// Split `camelCase`, `PascalCase`, `snake_case`, and whitespace into lowercase tokens.
pub fn tokenize_identifier(input: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = input.chars().collect();

    for i in 0..chars.len() {
        let c = chars[i];
        if !c.is_alphanumeric() {
            if !current.is_empty() {
                tokens.push(current.to_lowercase());
                current.clear();
            }
            continue;
        }
        if c.is_uppercase() && !current.is_empty() {
            let prev_lower = i > 0 && chars[i - 1].is_lowercase();
            let next_lower = i + 1 < chars.len() && chars[i + 1].is_lowercase();
            if prev_lower || next_lower {
                tokens.push(current.to_lowercase());
                current.clear();
            }
        }
        current.push(c);
    }
    if !current.is_empty() {
        tokens.push(current.to_lowercase());
    }
    tokens
}

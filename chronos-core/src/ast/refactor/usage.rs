use super::cst_walk::collect_file_sites_from_cst;
use super::target::{short_symbol_name, to_rel_display, ResolvedTarget};
use super::RefSite;
use crate::graph::schema::{EdgeKind, NodeKind};
use crate::lsp::{
    byte_offset_to_utf16_position, resolve_references_hybrid, DEFAULT_LSP_QUERY_TIMEOUT,
};
use crate::session::WorkspaceSession;
use anyhow::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

pub(super) struct UsageAnalysis {
    pub(super) verified_sites: Vec<RefSite>,
    pub(super) candidate_sites: Vec<RefSite>,
    pub(super) homonyms: usize,
    pub(super) unresolved_calls: usize,
    pub(super) file_sources: HashMap<PathBuf, String>,
}

/// Promote ambiguous `candidate_sites` matched by compiler LSP `textDocument/references` into `verified_sites`.
/// Returns `Some(fallback_note)` if LSP fell back to `AstSemanticAdapter`.
pub(super) async fn promote_candidates_via_lsp(
    session: &WorkspaceSession,
    resolved: &ResolvedTarget,
    analysis: &mut UsageAnalysis,
) -> Option<String> {
    let target_span = resolved
        .fresh_symbol
        .name_ident_span
        .unwrap_or(resolved.fresh_symbol.declaration_span);
    let (line_zero, col_utf16) =
        byte_offset_to_utf16_position(&resolved.fresh_file.source, target_span.start_byte);
    let target_rel = to_rel_display(&session.workspace_root, &resolved.fresh_file.abs_path);

    let lsp = resolve_references_hybrid(
        session,
        &resolved.fresh_file.abs_path,
        &resolved.fresh_file.source,
        line_zero,
        col_utf16,
        &resolved.fresh_symbol.name,
        Some(&target_rel),
        DEFAULT_LSP_QUERY_TIMEOUT,
    )
    .await;

    if lsp.used_fallback {
        return lsp.fallback_reason;
    }

    let mut remaining = Vec::with_capacity(analysis.candidate_sites.len());
    let mut promoted_count = 0usize;

    for mut site in analysis.candidate_sites.drain(..) {
        let matched = lsp.references.iter().any(|r| {
            r.file == site.file
                && (r.start_byte == Some(site.start_byte)
                    || (r.line == site.line && r.column == site.col))
        });
        if matched {
            site.kind = "lsp_verified_reference".to_string();
            site.reason = format!(
                "Promoted from ambiguous AST candidate via compiler LSP ({})",
                lsp.adapter_name
            );
            analysis.verified_sites.push(site);
            promoted_count += 1;
        } else {
            remaining.push(site);
        }
    }

    analysis.candidate_sites = remaining;
    analysis.unresolved_calls = analysis.unresolved_calls.saturating_sub(promoted_count);
    for (idx, site) in analysis.verified_sites.iter_mut().enumerate() {
        site.index = idx + 1;
    }
    for (idx, site) in analysis.candidate_sites.iter_mut().enumerate() {
        site.index = idx + 1;
    }
    None
}

pub(super) fn collect_usage_classification(
    session: &WorkspaceSession,
    resolved: &ResolvedTarget,
) -> Result<UsageAnalysis> {
    let old_short = resolved.short_name.as_str();
    let defining_abs = resolved.fresh_file.abs_path.clone();
    let defining_stem = defining_abs
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();

    // Count homonym symbol definitions across the entire workspace graph
    let mut homonym_ids: HashSet<String> = HashSet::new();
    for node in session.graph.all_nodes() {
        if node.kind == NodeKind::File || node.kind == NodeKind::ApiRoute {
            continue;
        }
        if short_symbol_name(&node.name) == old_short {
            homonym_ids.insert(node.id.0.clone());
        }
    }
    let homonyms = homonym_ids.len().max(1);

    // Map inbound CALLS and TESTS edges pointing to target_id -> verified (file -> (caller_name -> lines))
    let mut verified_call_lines: HashMap<PathBuf, HashSet<usize>> = HashMap::new();
    let mut verified_caller_files: HashSet<PathBuf> = HashSet::new();
    verified_caller_files.insert(defining_abs.clone());

    if let Some(ref gnode) = resolved.graph_node {
        for (src_id, dst_id, edge) in session.graph.all_edges() {
            if dst_id == gnode.id && matches!(edge.kind, EdgeKind::Calls | EdgeKind::Tests) {
                if let Some(caller_node) = session.graph.get_node(&src_id) {
                    if let Ok(abs_caller) = session.validate_workspace_path(&caller_node.location.file) {
                        verified_caller_files.insert(abs_caller.clone());
                        if let Some(line) = edge.call_site_line {
                            verified_call_lines.entry(abs_caller).or_default().insert(line);
                        }
                    }
                }
            }
        }
    }

    // Also include every workspace file indexed in graph whose content mentions `old_short`
    // (so unverified member accesses `other.old_short()` or shadowed locals are caught!).
    let mut candidate_files: BTreeMap<PathBuf, ()> = BTreeMap::new();
    candidate_files.insert(defining_abs.clone(), ());
    for f in &verified_caller_files {
        candidate_files.insert(f.clone(), ());
    }
    for node in session.graph.all_nodes() {
        if let Ok(abs_f) = session.validate_workspace_path(&node.location.file) {
            if abs_f.exists() {
                candidate_files.insert(abs_f, ());
            }
        }
    }

    let mut verified_sites = Vec::new();
    let mut candidate_sites = Vec::new();
    let mut file_sources: HashMap<PathBuf, String> = HashMap::new();
    let mut unresolved_calls = 0usize;

    let mut seen_offsets: HashSet<(PathBuf, usize, usize)> = HashSet::new();

    for abs_path in candidate_files.keys() {
        let fresh = if abs_path == &defining_abs {
            resolved.fresh_file.clone()
        } else {
            let Ok(raw) = std::fs::read_to_string(abs_path) else {
                continue;
            };
            if !raw.contains(old_short) {
                continue;
            }
            let Ok(fp) = session.parse_fresh_file(abs_path) else {
                continue;
            };
            fp
        };

        // Include local calls inside defining_file calling `old_short` directly
        for call in &fresh.parsed.call_refs {
            if short_symbol_name(&call.callee_name) == old_short {
                let callers_match = abs_path == &defining_abs
                    || fresh.parsed.import_refs.iter().any(|imp| {
                        imp.source_module.contains(&defining_stem)
                            || imp.imported_names.iter().any(|n| n == old_short || n == "*")
                    });
                if callers_match {
                    verified_call_lines
                        .entry(abs_path.clone())
                        .or_default()
                        .insert(call.call_site_line);
                }
            }
        }

        unresolved_calls += fresh.parsed.unresolved_call_sites;
        file_sources.insert(abs_path.clone(), fresh.source.clone());

        let imports_target_module = abs_path == &defining_abs
            || fresh.parsed.import_refs.iter().any(|imp| {
                !defining_stem.is_empty()
                    && (imp.source_module.contains(&defining_stem)
                        || imp.imported_names.iter().any(|n| n == old_short))
            });

        let rel_path = to_rel_display(&session.workspace_root, abs_path);
        let lang = crate::ast::dispatcher::LanguageDispatcher::language_for_path(abs_path)?;
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&lang)?;
        let Some(tree) = parser.parse(&fresh.source, None) else {
            continue;
        };

        let verified_lines_for_file = verified_call_lines.get(abs_path);
        let target_decl_ident = if abs_path == &defining_abs {
            resolved.fresh_symbol.name_ident_span
        } else {
            None
        };

        collect_file_sites_from_cst(
            tree.root_node(),
            &fresh.source,
            abs_path,
            &rel_path,
            old_short,
            resolved.fresh_symbol.enclosing_type.as_deref(),
            &defining_stem,
            target_decl_ident,
            verified_lines_for_file,
            imports_target_module,
            &mut seen_offsets,
            &mut verified_sites,
            &mut candidate_sites,
        );
    }

    for (idx, site) in verified_sites.iter_mut().enumerate() {
        site.index = idx + 1;
    }
    for (idx, site) in candidate_sites.iter_mut().enumerate() {
        site.index = idx + 1;
    }

    Ok(UsageAnalysis {
        verified_sites,
        candidate_sites,
        homonyms,
        unresolved_calls,
        file_sources,
    })
}

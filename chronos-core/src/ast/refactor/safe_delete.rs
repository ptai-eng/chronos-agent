use super::target::{collapse_excess_blank_lines, ResolvedTarget};
use super::{RefactorSymbolOutcome, RefactorSymbolRequest};
use crate::ast::atomic_writer::AtomicFileWriter;
use crate::ast::edit::{
    extract_go_method_sig, find_go_interface_match_in_tree, generate_unified_diff,
};
use crate::ast::dispatcher::LanguageDispatcher;
use crate::blast_radius::impact_matrix::CoverageReport;
use crate::graph::query::{GraphQueryEngine, VerificationSurface};
use crate::graph::schema::NodeKind;
use crate::session::WorkspaceSession;
use anyhow::Result;
use std::path::{Path, PathBuf};

pub(super) async fn execute_safe_delete(
    session: &mut WorkspaceSession,
    req: &RefactorSymbolRequest,
    resolved: ResolvedTarget,
    target_file_rel: String,
) -> Result<RefactorSymbolOutcome> {
    let mut blockers: Vec<String> = Vec::new();
    let mut surfaces: Vec<VerificationSurface> = Vec::new();

    let (coverage, _, _) = CoverageReport::from_graph(&session.graph);

    if let Some(ref gnode) = resolved.graph_node {
        let callers = session.graph.callers_of(&gnode.id);
        if !callers.is_empty() {
            let names: Vec<String> = callers.iter().map(|c| c.name.clone()).collect();
            blockers.push(format!("Active CALLS dependents: {}", names.join(", ")));
            for caller in callers {
                if caller.kind == NodeKind::ApiRoute {
                    blockers.push(format!("Impacts exposed ApiRoute '{}'", caller.name));
                }
            }
        }
        let tests: Vec<_> = session
            .graph
            .find_covering_tests(&gnode.id)
            .into_iter()
            .filter(|t| t.id != gnode.id)
            .collect();
        if !tests.is_empty() {
            let names: Vec<String> = tests.iter().map(|t| t.name.clone()).collect();
            blockers.push(format!("Covered by TESTS: {}", names.join(", ")));
        }

        surfaces = GraphQueryEngine::new(&session.graph).trace_verification_surfaces(&gnode.id, 5);
        for s in &surfaces {
            if s.surface_kind == "CliCommand" || s.surface_kind == "ApiRoute" {
                blockers.push(format!(
                    "Reachable surface {} '{}' ({}:{})",
                    s.surface_kind, s.name, s.file, s.line
                ));
            }
        }
    }

    if resolved.fresh_symbol.has_entrypoint_attr {
        blockers.push(format!(
            "Entrypoint/test/route attribute guard on '{}'",
            resolved.fresh_symbol.name
        ));
    }
    if let Some(reason) = &resolved.fresh_symbol.interface_impl_reason {
        blockers.push(format!("{reason} cannot be safely deleted automatically"));
    } else if resolved.fresh_symbol.is_trait_impl {
        blockers.push(format!(
            "Rust trait implementation method '{}' cannot be safely deleted automatically",
            resolved.fresh_symbol.name
        ));
    } else if resolved
        .fresh_file
        .abs_path
        .extension()
        .and_then(|e| e.to_str())
        == Some("go")
    {
        if let Some(reason) = find_cross_file_go_interface_match(
            session,
            &resolved.fresh_file.abs_path,
            &resolved.fresh_file.source,
            resolved.fresh_symbol.declaration_span.start_byte,
            resolved.fresh_symbol.declaration_span.end_byte,
        ) {
            blockers.push(format!("{reason} cannot be safely deleted automatically"));
        }
    }
    if resolved.fresh_symbol.is_exported && coverage.completeness != "complete" {
        blockers.push(format!(
            "Exported/public symbol '{}' with coverage='{}' (pass force=true to override)",
            resolved.fresh_symbol.name, coverage.completeness
        ));
    }

    let full = resolved.fresh_symbol.full_symbol_span;
    let orig_src = &resolved.fresh_file.source;

    // Expand deletion range cleanly to swallow leading indent + trailing line break
    let line_start = orig_src[..full.start_byte]
        .rfind('\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let del_start = if orig_src[line_start..full.start_byte].trim().is_empty() {
        line_start
    } else {
        full.start_byte
    };

    let mut del_end = full.end_byte;
    if orig_src[del_end..].starts_with("\r\n") {
        del_end += 2;
    } else if orig_src[del_end..].starts_with('\n') {
        del_end += 1;
    }

    let mut edited = String::with_capacity(orig_src.len());
    edited.push_str(&orig_src[..del_start]);
    edited.push_str(&orig_src[del_end..]);
    let candidate_source = collapse_excess_blank_lines(&edited);

    let unified_diff = generate_unified_diff(&target_file_rel, orig_src, &candidate_source);

    // Stage 1 syntax validation before write
    if let Some((err_line, err_col)) =
        WorkspaceSession::validate_syntax(&resolved.fresh_file.abs_path, &candidate_source)?
    {
        return Ok(RefactorSymbolOutcome {
            status: "syntax_error".to_string(),
            is_error: true,
            action: req.action.as_str().to_string(),
            symbol: resolved.fresh_symbol.name.clone(),
            target_file: target_file_rel,
            new_name: None,
            homonyms: 0,
            unresolved_calls: coverage.unresolved_calls,
            verified_edits: Vec::new(),
            candidate_sites: Vec::new(),
            files_modified: Vec::new(),
            blockers: vec![format!(
                "Deleting '{}' would break syntax at {}:{}",
                resolved.fresh_symbol.name, err_line, err_col
            )],
            verification_surfaces: surfaces,
            unified_diff,
            summary: format!(
                "Aborted safe_delete due to syntax error at {}:{} — disk untouched.",
                err_line, err_col
            ),
        });
    }

    if req.dry_run {
        return Ok(RefactorSymbolOutcome {
            status: "dry_run".to_string(),
            is_error: false,
            action: req.action.as_str().to_string(),
            symbol: resolved.fresh_symbol.name.clone(),
            target_file: target_file_rel,
            new_name: None,
            homonyms: 0,
            unresolved_calls: coverage.unresolved_calls,
            verified_edits: Vec::new(),
            candidate_sites: Vec::new(),
            files_modified: vec![resolved.fresh_file.abs_path.to_string_lossy().to_string()],
            blockers,
            verification_surfaces: surfaces,
            unified_diff,
            summary: "Dry-run safe_delete preview computed cleanly; disk untouched.".to_string(),
        });
    }

    if !blockers.is_empty() && !req.force {
        return Ok(RefactorSymbolOutcome {
            status: "blocked_active_dependents".to_string(),
            is_error: true,
            action: req.action.as_str().to_string(),
            symbol: resolved.fresh_symbol.name.clone(),
            target_file: target_file_rel.clone(),
            new_name: None,
            homonyms: 0,
            unresolved_calls: coverage.unresolved_calls,
            verified_edits: Vec::new(),
            candidate_sites: Vec::new(),
            files_modified: Vec::new(),
            blockers: blockers.clone(),
            verification_surfaces: surfaces,
            unified_diff,
            summary: format!(
                "Blocked safe_delete of '{}': {}",
                resolved.fresh_symbol.name,
                blockers.join("; ")
            ),
        });
    }

    AtomicFileWriter::write_atomic_with_metadata(
        &resolved.fresh_file.abs_path,
        &candidate_source,
        resolved.fresh_file.encoding,
    )?;
    let _ = session.index_file(&resolved.fresh_file.abs_path).await?;

    Ok(RefactorSymbolOutcome {
        status: "applied".to_string(),
        is_error: false,
        action: req.action.as_str().to_string(),
        symbol: resolved.fresh_symbol.name.clone(),
        target_file: target_file_rel.clone(),
        new_name: None,
        homonyms: 0,
        unresolved_calls: coverage.unresolved_calls,
        verified_edits: Vec::new(),
        candidate_sites: Vec::new(),
        files_modified: vec![target_file_rel],
        blockers,
        verification_surfaces: surfaces,
        unified_diff,
        summary: format!(
            "Deleted '{}' (including attached leading attributes/docs) cleanly and synced graph.",
            resolved.fresh_symbol.name
        ),
    })
}

/// Inspect sibling `.go` files (and indexed `.go` files in the graph) to detect structural Go interface satisfaction.
fn find_cross_file_go_interface_match(
    session: &WorkspaceSession,
    target_abs: &Path,
    target_source: &str,
    decl_start: usize,
    decl_end: usize,
) -> Option<String> {
    let lang = LanguageDispatcher::language_for_path(target_abs).ok()?;
    let mut parser = tree_sitter::Parser::new();
    parser.set_language(&lang).ok()?;
    let tree = parser.parse(target_source, None)?;

    let mut decl_node = tree
        .root_node()
        .descendant_for_byte_range(decl_start, decl_end)?;
    while decl_node.kind() != "method_declaration" {
        decl_node = decl_node.parent()?;
    }
    let (method_name, param_count) = extract_go_method_sig(decl_node, target_source.as_bytes())?;

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(parent_dir) = target_abs.parent() {
        if let Ok(entries) = std::fs::read_dir(parent_dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) == Some("go") && p != target_abs {
                    candidates.push(p);
                }
            }
        }
    }
    for n in session.graph.all_nodes() {
        if n.location.file.ends_with(".go") {
            let abs = session.workspace_root.join(&n.location.file);
            if abs != target_abs && !candidates.contains(&abs) {
                candidates.push(abs);
            }
        }
    }

    for go_file in candidates {
        let Ok(src) = std::fs::read_to_string(&go_file) else {
            continue;
        };
        if !src.contains(&method_name) {
            continue;
        }
        let Some(other_tree) = parser.parse(&src, None) else {
            continue;
        };
        if let Some(found) = find_go_interface_match_in_tree(
            other_tree.root_node(),
            src.as_bytes(),
            &method_name,
            param_count,
        ) {
            return Some(found);
        }
    }
    None
}

use super::target::{is_valid_identifier, short_symbol_name, to_rel_display, ResolvedTarget};
use super::usage::{collect_usage_classification, promote_candidates_via_lsp};
use super::{RefactorSymbolOutcome, RefactorSymbolRequest};
use crate::ast::atomic_writer::AtomicFileWriter;
use crate::ast::edit::{apply_edits_in_memory, generate_unified_diff, TextEdit};
use crate::graph::query::GraphQueryEngine;
use crate::session::WorkspaceSession;
use anyhow::{anyhow, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub(super) async fn execute_rename(
    session: &mut WorkspaceSession,
    req: &RefactorSymbolRequest,
    resolved: ResolvedTarget,
    target_file_rel: String,
) -> Result<RefactorSymbolOutcome> {
    let raw_new_input = req
        .new_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("'new_name' is required for refactor action 'rename'"))?;
    let raw_new = short_symbol_name(raw_new_input);

    if !is_valid_identifier(raw_new) {
        return Err(anyhow!(
            "Invalid target identifier '{}': must start with letter/underscore and contain alphanumeric/underscore characters.",
            raw_new
        ));
    }
    if raw_new == resolved.short_name {
        return Err(anyhow!(
            "Target name '{}' is identical to existing symbol name.",
            raw_new
        ));
    }

    // Prevent colliding with an existing symbol definition in the same file / class scope
    let collision = resolved.fresh_file.symbols.iter().any(|s| {
        let leaf = short_symbol_name(&s.name);
        leaf == raw_new
            && s.enclosing_type == resolved.fresh_symbol.enclosing_type
            && s.declaration_span.start_byte != resolved.fresh_symbol.declaration_span.start_byte
    });
    if collision {
        return Err(anyhow!(
            "Rename collision: symbol '{}' already exists in '{}'",
            raw_new,
            target_file_rel
        ));
    }

    let mut analysis = collect_usage_classification(session, &resolved)?;
    let mut lsp_fallback_note: Option<String> = None;
    if req.use_lsp && !analysis.candidate_sites.is_empty() {
        lsp_fallback_note = promote_candidates_via_lsp(session, &resolved, &mut analysis).await;
    }
    if analysis.verified_sites.is_empty() {
        return Err(anyhow!(
            "Could not locate declaration identifier span to rename for symbol '{}' in '{}'",
            resolved.fresh_symbol.name,
            target_file_rel
        ));
    }
    let mut surfaces = Vec::new();
    if let Some(ref gnode) = resolved.graph_node {
        surfaces = GraphQueryEngine::new(&session.graph).trace_verification_surfaces(&gnode.id, 5);
    }

    // Build proposed multi-file in-memory edits from `verified_edits`
    let mut edits_by_file: BTreeMap<PathBuf, Vec<TextEdit>> = BTreeMap::new();
    for site in &analysis.verified_sites {
        let abs = session.validate_workspace_path(Path::new(&site.file))?;
        edits_by_file.entry(abs).or_default().push(TextEdit::new(
            &site.file,
            site.start_byte,
            site.end_byte,
            site.line,
            site.line,
            raw_new,
        ));
    }

    let mut staged_writes: Vec<(PathBuf, String)> = Vec::with_capacity(edits_by_file.len());
    let mut diff_chunks: Vec<String> = Vec::new();
    let mut modified_rel: Vec<String> = Vec::new();

    for (abs_path, file_edits) in &edits_by_file {
        let orig_buf = analysis
            .file_sources
            .get(abs_path)
            .cloned()
            .ok_or_else(|| anyhow!("Missing source snapshot for {}", abs_path.display()))?;
        let rel = to_rel_display(&session.workspace_root, abs_path);
        let updated_buf = apply_edits_in_memory(&orig_buf, file_edits)?;

        // Stage 1 multi-file syntax check before any disk write or gate decision
        if let Some((err_line, err_col)) =
            WorkspaceSession::validate_syntax(abs_path, &updated_buf)?
        {
            let diff = generate_unified_diff(&rel, &orig_buf, &updated_buf);
            return Ok(RefactorSymbolOutcome {
                status: "syntax_error".to_string(),
                is_error: true,
                action: req.action.as_str().to_string(),
                symbol: resolved.fresh_symbol.name.clone(),
                target_file: target_file_rel,
                new_name: Some(raw_new.to_string()),
                homonyms: analysis.homonyms,
                unresolved_calls: analysis.unresolved_calls,
                verified_edits: analysis.verified_sites,
                candidate_sites: analysis.candidate_sites,
                files_modified: Vec::new(),
                blockers: vec![format!(
                    "In-memory syntax validation failed on '{}' at {}:{} — no files written.",
                    rel, err_line, err_col
                )],
                verification_surfaces: surfaces,
                unified_diff: diff,
                summary: format!(
                    "Aborted rename cleanly at {}:{} in '{}' — all files untouched.",
                    err_line, err_col, rel
                ),
            });
        }

        let diff = generate_unified_diff(&rel, &orig_buf, &updated_buf);
        if !diff.is_empty() {
            diff_chunks.push(diff);
        }
        modified_rel.push(rel);
        staged_writes.push((abs_path.clone(), updated_buf));
    }

    let combined_diff = diff_chunks.join("\n");
    let mut blockers = Vec::new();
    if let Some(note) = lsp_fallback_note {
        blockers.push(note);
    }
    if !analysis.candidate_sites.is_empty() {
        blockers.push(format!(
            "{} unverified/ambiguous candidate site(s) detected (member accesses or shadowed locals)",
            analysis.candidate_sites.len()
        ));
    }
    if analysis.homonyms > 1 {
        blockers.push(format!(
            "{} homonym definitions found across workspace with name '{}'",
            analysis.homonyms, resolved.short_name
        ));
    }
    if analysis.unresolved_calls > 0 {
        blockers.push(format!(
            "{} dynamic/unresolved call site(s) exist in affected workspace files",
            analysis.unresolved_calls
        ));
    }

    if req.dry_run {
        return Ok(RefactorSymbolOutcome {
            status: "dry_run".to_string(),
            is_error: false,
            action: req.action.as_str().to_string(),
            symbol: resolved.fresh_symbol.name.clone(),
            target_file: target_file_rel,
            new_name: Some(raw_new.to_string()),
            homonyms: analysis.homonyms,
            unresolved_calls: analysis.unresolved_calls,
            verified_edits: analysis.verified_sites,
            candidate_sites: analysis.candidate_sites,
            files_modified: modified_rel,
            blockers,
            verification_surfaces: surfaces,
            unified_diff: combined_diff,
            summary: "Dry-run multi-file rename syntax validated cleanly; disk untouched."
                .to_string(),
        });
    }

    if !blockers.is_empty() && !req.force {
        return Ok(RefactorSymbolOutcome {
            status: "blocked_ambiguous_rename".to_string(),
            is_error: true,
            action: req.action.as_str().to_string(),
            symbol: resolved.fresh_symbol.name.clone(),
            target_file: target_file_rel,
            new_name: Some(raw_new.to_string()),
            homonyms: analysis.homonyms,
            unresolved_calls: analysis.unresolved_calls,
            verified_edits: analysis.verified_sites,
            candidate_sites: analysis.candidate_sites,
            files_modified: Vec::new(),
            blockers: blockers.clone(),
            verification_surfaces: surfaces,
            unified_diff: combined_diff,
            summary: format!(
                "Blocked rename '{} -> {}': {}. Review candidate_sites or pass force=true.",
                resolved.fresh_symbol.name,
                raw_new,
                blockers.join("; ")
            ),
        });
    }

    // All-or-nothing transactional disk write (with full rollback if any file fails)
    AtomicFileWriter::commit_transaction(&staged_writes)?;
    for (abs_path, _) in &staged_writes {
        let _ = session.index_file(abs_path).await?;
    }

    let skipped_note = if analysis.candidate_sites.is_empty() {
        String::new()
    } else {
        format!(
            " ({} unverified candidate site(s) left untouched for manual review)",
            analysis.candidate_sites.len()
        )
    };

    Ok(RefactorSymbolOutcome {
        status: "applied".to_string(),
        is_error: false,
        action: req.action.as_str().to_string(),
        symbol: resolved.fresh_symbol.name.clone(),
        target_file: target_file_rel,
        new_name: Some(raw_new.to_string()),
        homonyms: analysis.homonyms,
        unresolved_calls: analysis.unresolved_calls,
        verified_edits: analysis.verified_sites,
        candidate_sites: analysis.candidate_sites,
        files_modified: modified_rel.clone(),
        blockers,
        verification_surfaces: surfaces,
        unified_diff: combined_diff,
        summary: format!(
            "Renamed '{}' -> '{}' across {} file(s){}.",
            resolved.fresh_symbol.name,
            raw_new,
            modified_rel.len(),
            skipped_note
        ),
    })
}

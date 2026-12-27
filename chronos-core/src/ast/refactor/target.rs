use crate::ast::edit::{FreshParsedFile, FreshSymbolSpan};
use crate::graph::schema::{ChronosNode, NodeKind};
use crate::session::WorkspaceSession;
use anyhow::{anyhow, Result};
use std::path::Path;

/// Internal target resolution record pairing optional graph node with fresh CST parse.
pub(super) struct ResolvedTarget {
    pub(super) graph_node: Option<ChronosNode>,
    pub(super) fresh_file: FreshParsedFile,
    pub(super) fresh_symbol: FreshSymbolSpan,
    pub(super) short_name: String,
}

pub(super) fn resolve_refactor_target(
    session: &WorkspaceSession,
    symbol: &str,
    file_hint: Option<&Path>,
) -> Result<ResolvedTarget> {
    let hint_str = file_hint.map(|p| p.to_string_lossy().replace('\\', "/"));

    let graph_node = if let Some(ref hint) = hint_str {
        session
            .graph
            .resolve_symbols(symbol, Some(hint))
            .into_iter()
            .find(|n| n.kind != NodeKind::File)
            .cloned()
            .or_else(|| {
                session
                    .graph
                    .resolve_symbols(symbol, None)
                    .into_iter()
                    .find(|n| n.kind != NodeKind::File)
                    .cloned()
            })
    } else {
        session
            .graph
            .resolve_symbols(symbol, None)
            .into_iter()
            .find(|n| n.kind != NodeKind::File)
            .cloned()
    };

    let target_path = if let Some(hint_path) = file_hint {
        session.validate_workspace_path(hint_path)?
    } else if let Some(ref gn) = graph_node {
        session.validate_workspace_path(&gn.location.file)?
    } else {
        anyhow::bail!(
            "Symbol '{}' not found in graph and no file hint was provided.",
            symbol
        );
    };

    let fresh_file = session.parse_fresh_file(&target_path)?;
    let fresh_symbol = fresh_file
        .resolve_symbol(symbol)
        .ok_or_else(|| {
            anyhow!(
                "Symbol '{}' not found in freshly parsed '{}'",
                symbol,
                fresh_file.abs_path.display()
            )
        })?
        .clone();

    let short_name = short_symbol_name(&fresh_symbol.name).to_string();

    Ok(ResolvedTarget {
        graph_node,
        fresh_file,
        fresh_symbol,
        short_name,
    })
}

pub(super) fn short_symbol_name(name: &str) -> &str {
    name.rsplit(['.', ':', '/'])
        .next()
        .unwrap_or(name)
}

pub(super) fn is_valid_identifier(ident: &str) -> bool {
    let mut chars = ident.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_alphabetic() || first == '_') && chars.all(|c| c.is_alphanumeric() || c == '_')
}

pub(super) fn to_rel_display(root: &Path, abs: &Path) -> String {
    abs.strip_prefix(root)
        .unwrap_or(abs)
        .to_string_lossy()
        .replace('\\', "/")
}

pub(super) fn collapse_excess_blank_lines(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut consecutive_newlines = 0usize;
    for ch in s.chars() {
        if ch == '\n' {
            consecutive_newlines += 1;
            if consecutive_newlines <= 2 {
                out.push('\n');
            }
        } else {
            if ch != '\r' {
                consecutive_newlines = 0;
            }
            out.push(ch);
        }
    }
    out
}

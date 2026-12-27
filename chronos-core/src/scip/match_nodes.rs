//! Node matching and xxHash64 staleness helpers for SCIP overlay ingestion.

use super::decoder::ScipDefinition;
use super::sanitize::strip_bidi_controls;
use crate::graph::schema::{ChronosGraph, NodeId, NodeKind};
use crate::graph::store::compute_file_xxhash64;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub(crate) struct IndexedNodeRef {
    pub id: NodeId,
    pub kind: NodeKind,
    pub name: String,
    pub qualified_name: String,
    pub short_name: String,
    pub start_line: usize,
    pub end_line: usize,
}

pub(crate) fn check_doc_staleness(
    rel_path: &str,
    scip_text_hash: Option<&str>,
    indexed_hashes: &HashMap<String, String>,
    workspace_root: &Path,
    disk_hash_cache: &mut HashMap<String, Option<String>>,
) -> bool {
    let indexed_hash = indexed_hashes.get(rel_path).map(|s| s.as_str());
    let disk_hash = disk_hash_cache
        .entry(rel_path.to_string())
        .or_insert_with(|| {
            let abs = workspace_root.join(rel_path);
            abs.is_file().then(|| compute_file_xxhash64(&abs).ok()).flatten()
        })
        .as_deref();

    if let Some(scip_hash) = scip_text_hash {
        if indexed_hash.is_some_and(|ih| ih != scip_hash) {
            return true;
        }
        if disk_hash.is_some_and(|dh| dh != scip_hash) {
            return true;
        }
        false
    } else {
        matches!((indexed_hash, disk_hash), (Some(ih), Some(dh)) if ih != dh)
    }
}

pub(crate) fn index_graph_nodes_by_file(
    graph: &ChronosGraph,
) -> (HashMap<String, Vec<IndexedNodeRef>>, HashMap<String, NodeId>) {
    let mut by_file: HashMap<String, Vec<IndexedNodeRef>> = HashMap::new();
    let mut file_nodes: HashMap<String, NodeId> = HashMap::new();
    for node in graph.all_nodes() {
        let file_norm = graph.normalize_file_path(&node.location.file);
        if node.kind == NodeKind::File {
            file_nodes.insert(file_norm, node.id.clone());
            continue;
        }
        if !matches!(
            node.kind,
            NodeKind::Function | NodeKind::TestCase | NodeKind::ApiRoute | NodeKind::Class
        ) {
            continue;
        }
        by_file.entry(file_norm).or_default().push(IndexedNodeRef {
            id: node.id.clone(),
            kind: node.kind.clone(),
            name: node.name.clone(),
            qualified_name: node.qualified_name.clone(),
            short_name: short_symbol_name(&node.name),
            start_line: node.location.start_line,
            end_line: node.location.end_line.max(node.location.start_line),
        });
    }
    for list in by_file.values_mut() {
        list.sort_by(|a, b| {
            a.start_line
                .cmp(&b.start_line)
                .then_with(|| a.end_line.cmp(&b.end_line))
                .then_with(|| a.id.0.cmp(&b.id.0))
        });
    }
    (by_file, file_nodes)
}

pub(crate) fn match_definition_to_node(
    def: &ScipDefinition,
    nodes_by_file: &HashMap<String, Vec<IndexedNodeRef>>,
) -> Option<NodeId> {
    let candidates = nodes_by_file.get(&def.file)?;

    let mut best_named: Option<(u8, usize, &IndexedNodeRef)> = None;
    for node in candidates {
        if node.kind == NodeKind::Class {
            continue;
        }
        if node.start_line.saturating_sub(1) > def.line
            || def.line > node.end_line
            || node.short_name != def.short_name
        {
            continue;
        }
        let owner_bonus = match def.owner_type.as_deref() {
            Some(owner) if node.qualified_name.contains(owner) || node.name.contains(owner) => 0u8,
            Some(_) => 1u8,
            None => 0u8,
        };
        let span = node.end_line.saturating_sub(node.start_line);
        if best_named.is_none_or(|(bo, bs, _)| (owner_bonus, span) < (bo, bs)) {
            best_named = Some((owner_bonus, span, node));
        }
    }
    if let Some((_, _, node)) = best_named {
        return Some(node.id.clone());
    }

    // Pass 2: Handle TypeScript overload signatures (SCIP defines at first overload line while
    // Tree-sitter records the implementation body 1..60 lines below) and minor decorator offsets.
    let mut best_offset: Option<(u8, u8, usize, usize, &IndexedNodeRef)> = None;
    for node in candidates {
        if node.kind == NodeKind::Class || node.short_name != def.short_name {
            continue;
        }
        let is_following = node.start_line >= def.line;
        let dist = node.start_line.abs_diff(def.line);
        if (is_following && dist > 60) || (!is_following && dist > 10) {
            continue;
        }
        let owner_bonus = match def.owner_type.as_deref() {
            Some(owner) if node.qualified_name.contains(owner) || node.name.contains(owner) => 0u8,
            Some(_) => 1u8,
            None => 0u8,
        };
        let dir_bonus = if is_following { 0u8 } else { 1u8 };
        let span = node.end_line.saturating_sub(node.start_line);
        let key = (owner_bonus, dir_bonus, dist, span);
        if best_offset.is_none_or(|(bo, bd, bdist, bspan, _)| key < (bo, bd, bdist, bspan)) {
            best_offset = Some((owner_bonus, dir_bonus, dist, span, node));
        }
    }
    if let Some((_, _, _, _, node)) = best_offset {
        return Some(node.id.clone());
    }

    if let Some(route) = candidates
        .iter()
        .filter(|n| {
            n.kind == NodeKind::ApiRoute
                && n.start_line <= def.line
                && def.line <= n.end_line
                && def.line.saturating_sub(n.start_line) <= 5
        })
        .min_by_key(|n| n.end_line.saturating_sub(n.start_line))
    {
        return Some(route.id.clone());
    }

    if def.short_name == "constructor" {
        return candidates
            .iter()
            .filter(|n| n.kind == NodeKind::Class && n.start_line <= def.line && def.line <= n.end_line)
            .min_by_key(|n| n.end_line.saturating_sub(n.start_line))
            .map(|n| n.id.clone());
    }
    None
}

pub(crate) fn match_caller_node(
    file: &str,
    call_line: usize,
    nodes_by_file: &HashMap<String, Vec<IndexedNodeRef>>,
    file_nodes: &HashMap<String, NodeId>,
) -> Option<NodeId> {
    if let Some(candidates) = nodes_by_file.get(file) {
        if let Some(innermost) = candidates
            .iter()
            .filter(|n| {
                matches!(n.kind, NodeKind::Function | NodeKind::TestCase | NodeKind::ApiRoute)
                    && n.start_line <= call_line
                    && call_line <= n.end_line
            })
            .min_by_key(|n| n.end_line.saturating_sub(n.start_line))
        {
            return Some(innermost.id.clone());
        }
    }
    file_nodes.get(file).cloned()
}

pub(crate) fn short_symbol_name(name: &str) -> String {
    name.rsplit([':', '.', '/'])
        .next()
        .unwrap_or(name)
        .trim_matches('`')
        .to_string()
}

pub(crate) fn scip_label(path: &Path) -> String {
    strip_bidi_controls(
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("index.scip"),
    )
}

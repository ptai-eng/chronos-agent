//! # Overlay Cross-File Call Resolver
//!
//! Resolves outgoing calls from `After(T)` against the overlaid universe
//! `After(T) U (Before \ T)` (including newly created `create_file` targets)
//! reusing `crate::graph::external_calls` helpers with zero `ChronosGraph` cloning.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::ast::ts_parser::{CallKind, CallRef, ImportRef};
use crate::graph::external_calls::{
    detect_owner_type, extract_fluent_chain_root, extract_workspace_crate_roots,
    is_common_free_builtin, is_external_crate_or_module_root, is_parent_module_file,
    is_stdlib_type_name, is_ubiquitous_stdlib_method, module_path_matches_file, ChainRoot,
};
use crate::graph::resolver::normalize_http_route;
use crate::graph::schema::{ChronosGraph, ChronosNode, NodeId, NodeKind, PendingCallRef};

use super::overlay::{OverlayCallEdge, OverlayCallOutcome, StagedFileOverlay};

pub(super) fn resolve_overlay_calls(
    before: &ChronosGraph,
    files: &[StagedFileOverlay],
    touched_files: &HashSet<String>,
    overlay_imports: &HashMap<String, Vec<ImportRef>>,
    overlay_struct_fields: &HashMap<String, Vec<(String, String, String)>>,
    overlay_local_types: &HashMap<String, Vec<(NodeId, String, String)>>,
) -> (Vec<OverlayCallEdge>, Vec<PendingCallRef>, usize) {
    let mut workspace_roots = extract_workspace_crate_roots(before);
    for f in files {
        if let Some(stem) = Path::new(&f.file_rel).file_stem().and_then(|s| s.to_str()) {
            if !matches!(stem, "" | "mod" | "lib" | "main" | "index" | "__init__") {
                workspace_roots.insert(stem.to_string());
            }
        }
    }

    let mut global_struct_fields: HashMap<(String, String), String> = HashMap::new();
    let mut local_type_map: HashMap<(NodeId, String), String> = HashMap::new();
    let mut workspace_types: HashSet<String> = HashSet::new();

    for (f, fields) in &before.file_struct_fields {
        if !touched_files.contains(f) {
            for (o, fld, ty) in fields {
                workspace_types.insert(o.clone());
                global_struct_fields.insert((o.clone(), fld.clone()), ty.clone());
            }
        }
    }
    for fields in overlay_struct_fields.values() {
        for (o, fld, ty) in fields {
            workspace_types.insert(o.clone());
            global_struct_fields.insert((o.clone(), fld.clone()), ty.clone());
        }
    }
    for (f, entries) in &before.file_local_types {
        if !touched_files.contains(f) {
            for (cid, v, ty) in entries {
                local_type_map.insert((cid.clone(), v.clone()), ty.clone());
            }
        }
    }
    for entries in overlay_local_types.values() {
        for (cid, v, ty) in entries {
            local_type_map.insert((cid.clone(), v.clone()), ty.clone());
        }
    }

    let mut by_type_method: HashMap<(String, String), Vec<NodeId>> = HashMap::new();
    let mut free_by_name: HashMap<String, Vec<NodeId>> = HashMap::new();
    let mut by_short_name: HashMap<String, Vec<NodeId>> = HashMap::new();
    let mut node_file: HashMap<NodeId, String> = HashMap::new();
    let mut node_owner: HashMap<NodeId, String> = HashMap::new();
    let mut route_to_ids: HashMap<String, Vec<NodeId>> = HashMap::new();

    let mut register = |node: &ChronosNode, fnorm: &str| {
        if matches!(node.kind, NodeKind::Class | NodeKind::TypeDefinition) {
            let s = node.name.rsplit(['.', ':']).next().unwrap_or(&node.name);
            if !s.is_empty() { workspace_types.insert(s.to_string()); }
            return;
        }
        if !matches!(node.kind, NodeKind::Function | NodeKind::TestCase | NodeKind::ApiRoute) {
            return;
        }
        node_file.insert(node.id.clone(), fnorm.to_string());
        if node.kind == NodeKind::ApiRoute {
            if let Some(norm) = normalize_http_route(&node.name) {
                route_to_ids.entry(norm).or_default().push(node.id.clone());
            }
        }
        let short = node.name.rsplit(['.', ':']).next().unwrap_or(&node.name).to_string();
        if short.is_empty() { return; }
        by_short_name.entry(short.clone()).or_default().push(node.id.clone());
        if let Some(owner) = detect_owner_type(node, &local_type_map) {
            workspace_types.insert(owner.clone());
            node_owner.insert(node.id.clone(), owner.clone());
            by_type_method.entry((owner, short)).or_default().push(node.id.clone());
        } else {
            free_by_name.entry(short).or_default().push(node.id.clone());
        }
    };

    for node in before.all_nodes() {
        let fnorm = before.normalize_file_path(&node.location.file);
        if !touched_files.contains(&fnorm) {
            register(node, &fnorm);
        }
    }
    for f in files {
        for node in &f.after_nodes {
            register(node, &f.file_rel);
        }
    }

    let get_imports = |f: &str| -> Option<&Vec<ImportRef>> {
        if touched_files.contains(f) { overlay_imports.get(f) } else { before.file_imports.get(f) }
    };
    let pick_cand = |cands: &[NodeId], caller_file: &str, callee: &str, owner: Option<&str>| -> Option<NodeId> {
        let same: Vec<&NodeId> = cands.iter().filter(|id| node_file.get(*id).map(String::as_str) == Some(caller_file)).collect();
        if same.len() == 1 { return Some(same[0].clone()); }
        if same.len() > 1 { return None; }
        if let Some(imps) = get_imports(caller_file) {
            let matching: Vec<&ImportRef> = imps
                .iter()
                .filter(|imp| imp.imported_names.iter().any(|n| n == "*" || n == callee || owner.is_some_and(|ty| n == ty)))
                .collect();
            if !matching.is_empty() {
                let hits: Vec<&NodeId> = cands
                    .iter()
                    .filter(|id| {
                        node_file.get(*id).is_some_and(|f| {
                            matching.iter().any(|imp| module_path_matches_file(&imp.source_module, f, &workspace_roots))
                        })
                    })
                    .collect();
                if hits.len() == 1 { return Some(hits[0].clone()); }
            }
        }
        (cands.len() == 1).then(|| cands[0].clone())
    };
    let resolve_type_method = |ty: &str, mod_pfx: Option<&str>, caller_file: &str, callee: &str| -> OverlayCallOutcome {
        if !workspace_types.contains(ty) { return OverlayCallOutcome::External; }
        let Some(cands) = by_type_method.get(&(ty.to_string(), callee.to_string())) else {
            return if is_ubiquitous_stdlib_method(callee) || is_stdlib_type_name(ty) {
                OverlayCallOutcome::External
            } else {
                OverlayCallOutcome::Unresolved
            };
        };
        if let Some(pfx) = mod_pfx {
            let scoped: Vec<NodeId> = cands
                .iter()
                .filter(|id| node_file.get(*id).is_some_and(|f| module_path_matches_file(pfx, f, &workspace_roots)))
                .cloned()
                .collect();
            if scoped.len() == 1 { return OverlayCallOutcome::Resolved(scoped[0].clone()); }
            if scoped.len() > 1 { return OverlayCallOutcome::Unresolved; }
        }
        pick_cand(cands, caller_file, callee, Some(ty))
            .map_or(OverlayCallOutcome::Unresolved, OverlayCallOutcome::Resolved)
    };
    let owner_of = |cid: &NodeId| -> Option<&str> {
        node_owner
            .get(cid)
            .or_else(|| local_type_map.get(&(cid.clone(), "Self".to_string())))
            .or_else(|| local_type_map.get(&(cid.clone(), "self".to_string())))
            .or_else(|| local_type_map.get(&(cid.clone(), "this".to_string())))
            .map(String::as_str)
    };

    let (mut resolved, mut unresolved, mut external) = (Vec::new(), Vec::new(), 0usize);
    for f in files {
        for p in &f.after_pending_calls {
            let (cid, cf, cr) = (&p.caller_id, p.file_norm.as_str(), &p.call_ref);
            let callee = cr.callee_name.as_str();
            if cr.call_kind == CallKind::Route || callee.starts_with("ROUTE::") {
                let raw = callee.strip_prefix("ROUTE::").unwrap_or(callee);
                if let Some(targets) = normalize_http_route(raw).and_then(|r| route_to_ids.get(&r)) {
                    for t in targets.iter().filter(|t| *t != cid) {
                        resolved.push(OverlayCallEdge {
                            from_id: cid.clone(), to_id: t.clone(),
                            call_site_line: cr.call_site_line, call_loop_depth: cr.enclosing_loop_depth,
                        });
                    }
                } else {
                    unresolved.push(p.clone());
                }
                continue;
            }
            let outcome = classify_overlay_call(
                cid, cf, cr, &workspace_roots, &workspace_types, &global_struct_fields,
                &local_type_map, &free_by_name, &by_short_name, &node_file,
                get_imports, owner_of, pick_cand, resolve_type_method,
            );
            match outcome {
                OverlayCallOutcome::Resolved(to_id) => resolved.push(OverlayCallEdge {
                    from_id: cid.clone(), to_id,
                    call_site_line: cr.call_site_line, call_loop_depth: cr.enclosing_loop_depth,
                }),
                OverlayCallOutcome::External => external += 1,
                OverlayCallOutcome::Unresolved => unresolved.push(p.clone()),
                OverlayCallOutcome::DropMacro => {}
            }
        }
    }
    (resolved, unresolved, external)
}

#[allow(clippy::too_many_arguments)]
fn classify_overlay_call<'a>(
    cid: &NodeId,
    cf: &str,
    cr: &CallRef,
    ws_roots: &HashSet<String>,
    ws_types: &HashSet<String>,
    struct_fields: &HashMap<(String, String), String>,
    local_types: &HashMap<(NodeId, String), String>,
    free_by_name: &HashMap<String, Vec<NodeId>>,
    by_short_name: &HashMap<String, Vec<NodeId>>,
    node_file: &HashMap<NodeId, String>,
    get_imports: impl Fn(&str) -> Option<&'a Vec<ImportRef>>,
    owner_of: impl Fn(&NodeId) -> Option<&'a str>,
    pick_cand: impl Fn(&[NodeId], &str, &str, Option<&str>) -> Option<NodeId>,
    resolve_tm: impl Fn(&str, Option<&str>, &str, &str) -> OverlayCallOutcome,
) -> OverlayCallOutcome {
    let callee = cr.callee_name.as_str();
    if let Some(ref qual) = cr.qualifier {
        let root = qual.trim().trim_start_matches(['&', '*', '(']).split([':', '.']).next().unwrap_or("");
        if !root.is_empty()
            && !matches!(root, "self" | "Self" | "this" | "crate" | "super")
            && is_external_crate_or_module_root(root, ws_roots)
        {
            return OverlayCallOutcome::External;
        }
    }
    match cr.call_kind {
        CallKind::Route => OverlayCallOutcome::Unresolved,
        CallKind::MacroToken => free_by_name
            .get(callee)
            .and_then(|c| pick_cand(c, cf, callee, None))
            .map_or(OverlayCallOutcome::DropMacro, OverlayCallOutcome::Resolved),
        CallKind::Free => {
            if let Some(c) = free_by_name.get(callee) {
                pick_cand(c, cf, callee, None)
                    .map_or(OverlayCallOutcome::Unresolved, OverlayCallOutcome::Resolved)
            } else if is_common_free_builtin(callee) || is_ubiquitous_stdlib_method(callee) {
                OverlayCallOutcome::External
            } else {
                OverlayCallOutcome::Unresolved
            }
        }
        CallKind::ScopedAssoc => {
            let Some(qual) = cr.qualifier.as_deref() else {
                return free_by_name
                    .get(callee)
                    .and_then(|c| pick_cand(c, cf, callee, None))
                    .map_or(OverlayCallOutcome::Unresolved, OverlayCallOutcome::Resolved);
            };
            let last = qual.rsplit("::").next().unwrap_or(qual).trim();
            if last == "Self" {
                return owner_of(cid).map_or(OverlayCallOutcome::Unresolved, |o| resolve_tm(o, None, cf, callee));
            }
            if last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                let pfx = qual.rsplit_once("::").map(|(p, _)| p);
                return resolve_tm(last, pfx, cf, callee);
            }
            let Some(cands) = free_by_name.get(callee).or_else(|| by_short_name.get(callee)) else {
                return if is_common_free_builtin(callee) || is_ubiquitous_stdlib_method(callee) {
                    OverlayCallOutcome::External
                } else {
                    OverlayCallOutcome::Unresolved
                };
            };
            if qual == "self" {
                let same: Vec<&NodeId> = cands.iter().filter(|id| node_file.get(*id).map(String::as_str) == Some(cf)).collect();
                return (same.len() == 1).then(|| same[0].clone()).map_or(OverlayCallOutcome::Unresolved, OverlayCallOutcome::Resolved);
            }
            if qual == "super" {
                let hits: Vec<&NodeId> = cands.iter().filter(|id| node_file.get(*id).is_some_and(|f| f == cf || is_parent_module_file(cf, f))).collect();
                return (hits.len() == 1).then(|| hits[0].clone()).map_or(OverlayCallOutcome::Unresolved, OverlayCallOutcome::Resolved);
            }
            let hits: Vec<&NodeId> = cands.iter().filter(|id| node_file.get(*id).is_some_and(|f| module_path_matches_file(qual, f, ws_roots))).collect();
            if hits.len() == 1 { return OverlayCallOutcome::Resolved(hits[0].clone()); }
            if let Some(imps) = get_imports(cf) {
                let aliases: Vec<&str> = imps.iter().filter(|i| i.imported_names.iter().any(|n| n == last) || i.source_module.ends_with(last)).map(|i| i.source_module.as_str()).collect();
                let ahits: Vec<&NodeId> = cands.iter().filter(|id| node_file.get(*id).is_some_and(|f| aliases.iter().any(|s| module_path_matches_file(s, f, ws_roots) || module_path_matches_file(&format!("{s}::{last}"), f, ws_roots)))).collect();
                if ahits.len() == 1 { return OverlayCallOutcome::Resolved(ahits[0].clone()); }
            }
            if is_ubiquitous_stdlib_method(callee) { OverlayCallOutcome::External } else { OverlayCallOutcome::Unresolved }
        }
        CallKind::Method => {
            if let Some(qual) = cr.qualifier.as_deref().map(str::trim) {
                if qual == "self" || qual == "this" {
                    return owner_of(cid).map_or(OverlayCallOutcome::Unresolved, |o| resolve_tm(o, None, cf, callee));
                }
                if let Some(fld) = qual.strip_prefix("self.").or_else(|| qual.strip_prefix("this.")).filter(|r| !r.contains('.') && !r.contains('(')) {
                    if let Some(ty) = owner_of(cid).and_then(|o| struct_fields.get(&(o.to_string(), fld.to_string()))) {
                        return resolve_tm(ty, None, cf, callee);
                    }
                }
                if !qual.contains('.') && !qual.contains('(') && !qual.contains("::") {
                    if let Some(ty) = local_types.get(&(cid.clone(), qual.to_string())).filter(|t| t.len() > 1) {
                        return resolve_tm(ty, None, cf, callee);
                    }
                    if qual.chars().next().is_some_and(|c| c.is_ascii_uppercase()) && ws_types.contains(qual) {
                        return resolve_tm(qual, None, cf, callee);
                    }
                }
                if let Some(root) = extract_fluent_chain_root(qual, ws_roots) {
                    match root {
                        ChainRoot::ExternalRoot(_) => return OverlayCallOutcome::External,
                        ChainRoot::Type { type_name, module_prefix } => {
                            return resolve_tm(&type_name, module_prefix.as_deref(), cf, callee);
                        }
                        ChainRoot::SelfRef => {
                            if let Some(o) = owner_of(cid) {
                                return resolve_tm(o, None, cf, callee);
                            }
                        }
                        ChainRoot::SelfField(fld) => {
                            if let Some(ty) = owner_of(cid).and_then(|o| struct_fields.get(&(o.to_string(), fld))) {
                                return if ws_types.contains(ty) { resolve_tm(ty, None, cf, callee) } else if is_stdlib_type_name(ty) { OverlayCallOutcome::External } else { OverlayCallOutcome::Unresolved };
                            }
                        }
                        ChainRoot::LocalVar(v) => {
                            if let Some(ty) = local_types.get(&(cid.clone(), v)).filter(|t| t.len() > 1) {
                                return if ws_types.contains(ty) { resolve_tm(ty, None, cf, callee) } else { OverlayCallOutcome::External };
                            }
                        }
                    }
                }
            }
            if is_ubiquitous_stdlib_method(callee) { return OverlayCallOutcome::External; }
            by_short_name
                .get(callee)
                .and_then(|c| pick_cand(c, cf, callee, None))
                .map_or(OverlayCallOutcome::Unresolved, OverlayCallOutcome::Resolved)
        }
    }
}

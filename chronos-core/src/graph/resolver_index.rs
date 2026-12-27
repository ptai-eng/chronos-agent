//! # 4-Tier `CandidateIndex` for Precision Call Resolution
//!
//! Built once per `resolve_pending_calls_and_routes()` pass to disambiguate scoped,
//! receiver-typed, fluent-builder, free-function, and macro-token calls without false edges.

use std::collections::{HashMap, HashSet};

use crate::ast::ts_parser::{CallKind, CallRef, ImportRef};

use super::external_calls::{
    detect_owner_type, extract_fluent_chain_root, extract_workspace_crate_roots,
    is_common_free_builtin, is_external_crate_or_module_root, is_parent_module_file,
    is_stdlib_type_name, is_ubiquitous_stdlib_method, module_path_matches_file,
    normalize_http_route, ChainRoot,
};
use super::schema::{ChronosGraph, NodeId, NodeKind, PendingCallRef};

pub(super) enum CallResolution {
    Resolved(NodeId),
    External,
    Unresolved,
    DropMacro,
}

pub(super) struct CandidateIndex<'a> {
    by_type_method: HashMap<(String, String), Vec<NodeId>>,
    free_by_name: HashMap<String, Vec<NodeId>>,
    by_short_name: HashMap<String, Vec<NodeId>>,
    node_file: HashMap<NodeId, String>,
    node_owner_type: HashMap<NodeId, String>,
    workspace_types: HashSet<String>,
    workspace_crate_roots: HashSet<String>,
    global_struct_fields: HashMap<(String, String), String>,
    local_type_map: HashMap<(NodeId, String), String>,
    pub(super) route_to_ids: HashMap<String, Vec<NodeId>>,
    pub(super) test_ids: HashSet<NodeId>,
    file_imports: &'a HashMap<String, Vec<ImportRef>>,
}

impl<'a> CandidateIndex<'a> {
    pub(super) fn build_for_pending(graph: &'a ChronosGraph, pending: &[PendingCallRef]) -> Self {
        let mut by_type_method: HashMap<(String, String), Vec<NodeId>> = HashMap::new();
        let mut free_by_name: HashMap<String, Vec<NodeId>> = HashMap::new();
        let mut by_short_name: HashMap<String, Vec<NodeId>> = HashMap::new();
        let mut node_file: HashMap<NodeId, String> = HashMap::new();
        let mut node_owner_type: HashMap<NodeId, String> = HashMap::new();
        let mut workspace_types: HashSet<String> = HashSet::new();
        let mut route_to_ids: HashMap<String, Vec<NodeId>> = HashMap::new();
        let mut test_ids: HashSet<NodeId> = HashSet::new();

        let use_narrow_filter = pending.len() <= 256;
        let mut needed_callees: HashSet<&str> = HashSet::new();
        let mut needed_callers: HashSet<&NodeId> = HashSet::new();
        let mut needs_routes = !use_narrow_filter;
        if use_narrow_filter {
            for item in pending {
                needed_callers.insert(&item.caller_id);
                if item.call_ref.call_kind == CallKind::Route
                    || item.call_ref.callee_name.starts_with("ROUTE::")
                {
                    needs_routes = true;
                } else {
                    let s = item
                        .call_ref
                        .callee_name
                        .rsplit(['.', ':'])
                        .next()
                        .unwrap_or(&item.call_ref.callee_name);
                    if !s.is_empty() {
                        needed_callees.insert(s);
                    }
                }
            }
        }

        let mut global_struct_fields: HashMap<(String, String), String> = HashMap::new();
        let mut sf_keys: Vec<&String> = graph.file_struct_fields.keys().collect();
        sf_keys.sort_unstable();
        for key in sf_keys {
            if let Some(fields) = graph.file_struct_fields.get(key) {
                for (owner, field, ty) in fields {
                    workspace_types.insert(owner.clone());
                    global_struct_fields.insert((owner.clone(), field.clone()), ty.clone());
                }
            }
        }

        let mut local_type_map: HashMap<(NodeId, String), String> = HashMap::new();
        let mut lt_keys: Vec<&String> = graph.file_local_types.keys().collect();
        lt_keys.sort_unstable();
        for key in lt_keys {
            if let Some(entries) = graph.file_local_types.get(key) {
                for (fn_id, var, ty) in entries {
                    local_type_map.insert((fn_id.clone(), var.clone()), ty.clone());
                }
            }
        }

        let mut relevant_nodes = Vec::new();
        for node in graph.all_nodes() {
            if matches!(node.kind, NodeKind::Class | NodeKind::TypeDefinition) {
                let short = node.name.rsplit(['.', ':']).next().unwrap_or(&node.name);
                if !short.is_empty() {
                    workspace_types.insert(short.to_string());
                }
                continue;
            }
            if !matches!(
                node.kind,
                NodeKind::Function | NodeKind::TestCase | NodeKind::ApiRoute
            ) {
                continue;
            }
            if use_narrow_filter {
                if node.kind == NodeKind::TestCase && needed_callers.contains(&node.id) {
                    test_ids.insert(node.id.clone());
                }
                let is_route = needs_routes
                    && (node.kind == NodeKind::ApiRoute
                        || node
                            .contract_signature
                            .as_deref()
                            .is_some_and(|s| s.starts_with("ROUTE::")));
                let short = node.name.rsplit(['.', ':']).next().unwrap_or(&node.name);
                if !is_route && !needed_callees.contains(short) {
                    continue;
                }
            }
            relevant_nodes.push(node);
        }
        relevant_nodes.sort_unstable_by(|a, b| a.id.0.cmp(&b.id.0));

        for node in relevant_nodes {
            let fnorm = node.location.file.to_string_lossy().replace('\\', "/");
            node_file.insert(node.id.clone(), fnorm);

            if node.kind == NodeKind::TestCase {
                test_ids.insert(node.id.clone());
            }
            if node.kind == NodeKind::ApiRoute {
                if let Some(norm) = normalize_http_route(&node.name) {
                    route_to_ids.entry(norm).or_default().push(node.id.clone());
                }
            } else if let Some(sig) = node
                .contract_signature
                .as_deref()
                .filter(|s| s.starts_with("ROUTE::"))
            {
                if let Some(norm) = normalize_http_route(sig) {
                    route_to_ids.entry(norm).or_default().push(node.id.clone());
                }
            }

            let short = node
                .name
                .rsplit(['.', ':'])
                .next()
                .unwrap_or(&node.name)
                .to_string();
            if short.is_empty() {
                continue;
            }

            by_short_name
                .entry(short.clone())
                .or_default()
                .push(node.id.clone());

            if let Some(owner_ty) = detect_owner_type(node, &local_type_map) {
                workspace_types.insert(owner_ty.clone());
                node_owner_type.insert(node.id.clone(), owner_ty.clone());
                by_type_method
                    .entry((owner_ty, short))
                    .or_default()
                    .push(node.id.clone());
            } else {
                free_by_name
                    .entry(short)
                    .or_default()
                    .push(node.id.clone());
            }
        }

        Self {
            by_type_method,
            free_by_name,
            by_short_name,
            node_file,
            node_owner_type,
            workspace_types,
            workspace_crate_roots: extract_workspace_crate_roots(graph),
            global_struct_fields,
            local_type_map,
            route_to_ids,
            test_ids,
            file_imports: &graph.file_imports,
        }
    }

    pub(super) fn resolve(&self, pending: &PendingCallRef) -> CallResolution {
        let cr = &pending.call_ref;
        let callee = cr.callee_name.as_str();
        let caller_id = &pending.caller_id;
        let caller_file = pending.file_norm.as_str();

        // Tier 0: External crate/module prefixes on ScopedAssoc or Method
        if let Some(ref qual) = cr.qualifier {
            let root = qual
                .trim()
                .trim_start_matches(['&', '*', '('])
                .split([':', '.'])
                .next()
                .unwrap_or("");
            if !root.is_empty()
                && !matches!(root, "self" | "Self" | "this" | "crate" | "super")
                && is_external_crate_or_module_root(root, &self.workspace_crate_roots)
            {
                return CallResolution::External;
            }
        }

        match cr.call_kind {
            CallKind::Route => CallResolution::Unresolved,
            CallKind::ScopedAssoc => self.resolve_scoped_assoc(caller_id, caller_file, cr),
            CallKind::Method => self.resolve_method(caller_id, caller_file, cr),
            CallKind::Free => self.resolve_free(caller_file, callee),
            CallKind::MacroToken => self.resolve_macro_token(caller_file, callee),
        }
    }

    fn resolve_scoped_assoc(
        &self,
        caller_id: &NodeId,
        caller_file: &str,
        cr: &CallRef,
    ) -> CallResolution {
        let callee = cr.callee_name.as_str();
        let Some(qual) = cr.qualifier.as_deref() else {
            return self.resolve_free(caller_file, callee);
        };

        let last_seg = qual.rsplit("::").next().unwrap_or(qual).trim();

        if last_seg == "Self" {
            return self.resolve_self_method(caller_id, caller_file, callee);
        }
        if last_seg
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
        {
            let module_prefix = qual.rsplit_once("::").map(|(p, _)| p);
            return self.resolve_type_method(last_seg, module_prefix, caller_file, callee);
        }

        let candidates = self
            .free_by_name
            .get(callee)
            .or_else(|| self.by_short_name.get(callee));
        let Some(cands) = candidates else {
            return if is_common_free_builtin(callee) || is_ubiquitous_stdlib_method(callee) {
                CallResolution::External
            } else {
                CallResolution::Unresolved
            };
        };

        if qual == "self" {
            return self
                .pick_unique_in_file(cands, caller_file)
                .map_or(CallResolution::Unresolved, CallResolution::Resolved);
        }
        if qual == "super" {
            if let Some(id) = self.pick_unique_in_file(cands, caller_file) {
                return CallResolution::Resolved(id);
            }
            let parent_hits: Vec<NodeId> = cands
                .iter()
                .filter(|id| {
                    self.node_file
                        .get(*id)
                        .is_some_and(|f| is_parent_module_file(caller_file, f))
                })
                .cloned()
                .collect();
            return if parent_hits.len() == 1 {
                CallResolution::Resolved(parent_hits[0].clone())
            } else {
                CallResolution::Unresolved
            };
        }

        let mut matched: Vec<NodeId> = cands
            .iter()
            .filter(|id| {
                self.node_file.get(*id).is_some_and(|f| {
                    module_path_matches_file(qual, f, &self.workspace_crate_roots)
                })
            })
            .cloned()
            .collect();

        if matched.is_empty() {
            if let Some(imports) = self.file_imports.get(caller_file) {
                let alias_sources: Vec<&str> = imports
                    .iter()
                    .filter(|imp| {
                        imp.imported_names.iter().any(|n| n == last_seg)
                            || imp.source_module.ends_with(last_seg)
                    })
                    .map(|imp| imp.source_module.as_str())
                    .collect();
                if !alias_sources.is_empty() {
                    matched = cands
                        .iter()
                        .filter(|id| {
                            self.node_file.get(*id).is_some_and(|f| {
                                alias_sources.iter().any(|src| {
                                    module_path_matches_file(src, f, &self.workspace_crate_roots)
                                        || module_path_matches_file(
                                            &format!("{src}::{last_seg}"),
                                            f,
                                            &self.workspace_crate_roots,
                                        )
                                })
                            })
                        })
                        .cloned()
                        .collect();
                }
            }
        }

        if matched.len() == 1 {
            CallResolution::Resolved(matched[0].clone())
        } else if matched.is_empty() && is_ubiquitous_stdlib_method(callee) {
            CallResolution::External
        } else {
            CallResolution::Unresolved
        }
    }

    fn resolve_method(
        &self,
        caller_id: &NodeId,
        caller_file: &str,
        cr: &CallRef,
    ) -> CallResolution {
        let callee = cr.callee_name.as_str();

        if let Some(qual) = cr.qualifier.as_deref() {
            let q = qual.trim();

            if q == "self" || q == "this" {
                return self.resolve_self_method(caller_id, caller_file, callee);
            }

            if let Some(field) = q
                .strip_prefix("self.")
                .or_else(|| q.strip_prefix("this."))
                .filter(|rest| !rest.contains('.') && !rest.contains('('))
            {
                return self.resolve_self_field_method(caller_id, caller_file, field, callee);
            }

            if !q.contains('.') && !q.contains('(') && !q.contains("::") {
                if let Some(var_ty) = self
                    .local_type_map
                    .get(&(caller_id.clone(), q.to_string()))
                {
                    if var_ty.len() > 1 {
                        return self.resolve_type_method(var_ty, None, caller_file, callee);
                    }
                }
                if q.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                    && self.workspace_types.contains(q)
                {
                    return self.resolve_type_method(q, None, caller_file, callee);
                }
                // Module-namespace receiver (e.g. CommonJS `const foo = require('./foo'); foo.bar()`,
                // ES `import * as foo from './foo'; foo.bar()`, or Python `import mod as m; m.fn()`).
                if let Some(imports) = self.file_imports.get(caller_file) {
                    let qual_imports: Vec<&ImportRef> = imports
                        .iter()
                        .filter(|imp| {
                            imp.imported_names.iter().any(|n| n == q)
                                || imp.source_module.rsplit(['/', '.', ':']).next() == Some(q)
                        })
                        .collect();
                    if !qual_imports.is_empty() {
                        if let Some(cands) = self.by_short_name.get(callee) {
                            let hits: Vec<&NodeId> = cands
                                .iter()
                                .filter(|id| {
                                    self.node_file.get(*id).is_some_and(|f| {
                                        qual_imports.iter().any(|imp| {
                                            module_path_matches_file(
                                                &imp.source_module,
                                                f,
                                                &self.workspace_crate_roots,
                                            )
                                        })
                                    })
                                })
                                .collect();
                            if hits.len() == 1 {
                                return CallResolution::Resolved(hits[0].clone());
                            }
                        }
                    }
                }
            }

            if q.contains('(') || q.contains('.') || q.contains("::") {
                if let Some(res) = self.resolve_fluent_chain(caller_id, caller_file, q, callee) {
                    return res;
                }
            }
        }

        // Tier 2: Untyped Method fallback
        if is_ubiquitous_stdlib_method(callee) {
            return CallResolution::External;
        }
        self.by_short_name
            .get(callee)
            .and_then(|cands| self.pick_candidate(cands, caller_file, callee, None))
            .map_or(CallResolution::Unresolved, CallResolution::Resolved)
    }

    fn resolve_fluent_chain(
        &self,
        caller_id: &NodeId,
        caller_file: &str,
        qual: &str,
        callee: &str,
    ) -> Option<CallResolution> {
        match extract_fluent_chain_root(qual, &self.workspace_crate_roots)? {
            ChainRoot::ExternalRoot(_) => Some(CallResolution::External),
            ChainRoot::Type {
                type_name,
                module_prefix,
            } => {
                if !self.workspace_types.contains(&type_name) {
                    return Some(CallResolution::External);
                }
                if self
                    .by_type_method
                    .contains_key(&(type_name.clone(), callee.to_string()))
                {
                    return Some(self.resolve_type_method(
                        &type_name,
                        module_prefix.as_deref(),
                        caller_file,
                        callee,
                    ));
                }
                if is_ubiquitous_stdlib_method(callee) {
                    Some(CallResolution::External)
                } else {
                    Some(CallResolution::Unresolved)
                }
            }
            ChainRoot::SelfRef => {
                let owner = self.owner_of(caller_id)?;
                if self
                    .by_type_method
                    .contains_key(&(owner.to_string(), callee.to_string()))
                {
                    return Some(self.resolve_type_method(owner, None, caller_file, callee));
                }
                None
            }
            ChainRoot::SelfField(field) => {
                let owner = self.owner_of(caller_id)?;
                let ft = self
                    .global_struct_fields
                    .get(&(owner.to_string(), field))?;
                if self.workspace_types.contains(ft) {
                    if self
                        .by_type_method
                        .contains_key(&(ft.clone(), callee.to_string()))
                    {
                        return Some(self.resolve_type_method(ft, None, caller_file, callee));
                    }
                    None
                } else if is_stdlib_type_name(ft) {
                    Some(CallResolution::External)
                } else {
                    None
                }
            }
            ChainRoot::LocalVar(var) => {
                let vt = self.local_type_map.get(&(caller_id.clone(), var))?;
                if vt.len() <= 1 {
                    return None;
                }
                if self.workspace_types.contains(vt) {
                    if self
                        .by_type_method
                        .contains_key(&(vt.clone(), callee.to_string()))
                    {
                        return Some(self.resolve_type_method(vt, None, caller_file, callee));
                    }
                    None
                } else {
                    Some(CallResolution::External)
                }
            }
        }
    }

    fn resolve_self_method(
        &self,
        caller_id: &NodeId,
        caller_file: &str,
        callee: &str,
    ) -> CallResolution {
        if let Some(owner) = self.owner_of(caller_id) {
            return self.resolve_type_method(owner, None, caller_file, callee);
        }
        if is_ubiquitous_stdlib_method(callee) {
            CallResolution::External
        } else {
            CallResolution::Unresolved
        }
    }

    fn resolve_self_field_method(
        &self,
        caller_id: &NodeId,
        caller_file: &str,
        field: &str,
        callee: &str,
    ) -> CallResolution {
        if let Some(owner) = self.owner_of(caller_id) {
            if let Some(field_ty) = self
                .global_struct_fields
                .get(&(owner.to_string(), field.to_string()))
            {
                return self.resolve_type_method(field_ty, None, caller_file, callee);
            }
        }
        if is_ubiquitous_stdlib_method(callee) {
            return CallResolution::External;
        }
        self.by_short_name
            .get(callee)
            .and_then(|c| self.pick_candidate(c, caller_file, callee, None))
            .map_or(CallResolution::Unresolved, CallResolution::Resolved)
    }

    fn resolve_type_method(
        &self,
        type_name: &str,
        module_prefix: Option<&str>,
        caller_file: &str,
        callee: &str,
    ) -> CallResolution {
        if !self.workspace_types.contains(type_name) {
            return CallResolution::External;
        }
        let Some(cands) = self
            .by_type_method
            .get(&(type_name.to_string(), callee.to_string()))
        else {
            return if is_ubiquitous_stdlib_method(callee) || is_stdlib_type_name(type_name) {
                CallResolution::External
            } else {
                CallResolution::Unresolved
            };
        };

        if let Some(prefix) = module_prefix {
            let scoped: Vec<NodeId> = cands
                .iter()
                .filter(|id| {
                    self.node_file.get(*id).is_some_and(|f| {
                        module_path_matches_file(prefix, f, &self.workspace_crate_roots)
                    })
                })
                .cloned()
                .collect();
            if scoped.len() == 1 {
                return CallResolution::Resolved(scoped[0].clone());
            } else if scoped.len() > 1 {
                return CallResolution::Unresolved;
            }
        }

        self.pick_candidate(cands, caller_file, callee, Some(type_name))
            .map_or(CallResolution::Unresolved, CallResolution::Resolved)
    }

    fn resolve_free(&self, caller_file: &str, callee: &str) -> CallResolution {
        if let Some(cands) = self.free_by_name.get(callee) {
            return self
                .pick_candidate(cands, caller_file, callee, None)
                .map_or(CallResolution::Unresolved, CallResolution::Resolved);
        }
        if is_common_free_builtin(callee) || is_ubiquitous_stdlib_method(callee) {
            CallResolution::External
        } else {
            CallResolution::Unresolved
        }
    }

    fn resolve_macro_token(&self, caller_file: &str, callee: &str) -> CallResolution {
        if let Some(cands) = self.free_by_name.get(callee) {
            if let Some(id) = self.pick_candidate(cands, caller_file, callee, None) {
                return CallResolution::Resolved(id);
            }
        }
        CallResolution::DropMacro
    }

    fn owner_of(&self, caller_id: &NodeId) -> Option<&str> {
        self.node_owner_type
            .get(caller_id)
            .or_else(|| self.local_type_map.get(&(caller_id.clone(), "Self".to_string())))
            .or_else(|| self.local_type_map.get(&(caller_id.clone(), "self".to_string())))
            .or_else(|| self.local_type_map.get(&(caller_id.clone(), "this".to_string())))
            .map(String::as_str)
    }

    fn pick_unique_in_file(&self, cands: &[NodeId], caller_file: &str) -> Option<NodeId> {
        let same: Vec<&NodeId> = cands
            .iter()
            .filter(|id| self.node_file.get(*id).map(String::as_str) == Some(caller_file))
            .collect();
        if same.len() == 1 {
            Some(same[0].clone())
        } else {
            None
        }
    }

    /// Strict 3-step disambiguation: same file -> `file_imports` -> unique candidate.
    fn pick_candidate(
        &self,
        cands: &[NodeId],
        caller_file: &str,
        callee: &str,
        owner_type: Option<&str>,
    ) -> Option<NodeId> {
        if cands.is_empty() {
            return None;
        }
        let same_file: Vec<&NodeId> = cands
            .iter()
            .filter(|id| self.node_file.get(*id).map(String::as_str) == Some(caller_file))
            .collect();
        if same_file.len() == 1 {
            return Some(same_file[0].clone());
        }
        if same_file.len() > 1 {
            return None;
        }

        if let Some(imports) = self.file_imports.get(caller_file) {
            let matching_imports: Vec<&ImportRef> = imports
                .iter()
                .filter(|imp| {
                    imp.imported_names
                        .iter()
                        .any(|n| n == "*" || n == callee || owner_type.is_some_and(|ty| n == ty))
                })
                .collect();
            if !matching_imports.is_empty() {
                let imported_hits: Vec<&NodeId> = cands
                    .iter()
                    .filter(|id| {
                        self.node_file.get(*id).is_some_and(|f| {
                            matching_imports.iter().any(|imp| {
                                module_path_matches_file(
                                    &imp.source_module,
                                    f,
                                    &self.workspace_crate_roots,
                                )
                            })
                        })
                    })
                    .collect();
                if imported_hits.len() == 1 {
                    return Some(imported_hits[0].clone());
                }
            }
        }

        if cands.len() == 1 {
            Some(cands[0].clone())
        } else {
            None
        }
    }
}

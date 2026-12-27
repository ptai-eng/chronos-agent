//! # Gate 4 — Newly Dangling Calls & 5-Point-Filtered Orphan Private Symbols
//!
//! - **4A Newly dangling calls** (`BLOCK` in Standard/Strict, `WARN` in Advisory):
//!   - Outgoing calls from `T` becoming `Unresolved` matched against deleted symbols by
//!     `(enclosing_type, short_name)` when qualified (never bare `new`/`run`/`get`).
//!   - Incoming boundary edges `B -> T` whose target disappeared from `After(T)`.
//! - **4B Newly unreferenced private/dead symbols** (`WARN` in Standard, `BLOCK` in Strict):
//!   - Checks `Before.pending_call_refs` before flagging `fan_in == 0`.
//!   - Applies the 5-point exclusion filter (visibility, entrypoints/attrs/serde/decorators,
//!     polymorphic overrides, value/callback/identifier references, non-callable types).

use std::collections::{HashMap, HashSet};

use tree_sitter::Node;

use crate::ast::edit::{classify_visibility_export, FreshSymbolSpan, SymbolVisibility};
use crate::graph::schema::{ChronosNode, NodeId, NodeKind};

use super::overlay::{ShadowGraphOverlay, StagedFileOverlay};
use super::{mode_severity, FindingSeverity, GateKind, QualityFinding, QualityGateReport};

#[derive(Debug, Clone)]
struct DeletedSymbol {
    id: NodeId,
    short_name: String,
    enclosing_type: Option<String>,
}

/// Execute Gate 4A (dangling calls) and Gate 4B (newly unreferenced private symbols).
pub(crate) fn run_orphans_gate(overlay: &ShadowGraphOverlay<'_>, report: &mut QualityGateReport) {
    let deleted_syms = collect_deleted_symbols(overlay);
    run_dangling_calls_check(overlay, &deleted_syms, report);
    run_orphan_symbols_check(overlay, report);
}

fn collect_deleted_symbols(overlay: &ShadowGraphOverlay<'_>) -> Vec<DeletedSymbol> {
    let mut out = Vec::new();
    for id in &overlay.touched_node_ids_before {
        if overlay.touched_node_ids_after.contains(id) {
            continue;
        }
        let Some(node) = overlay.before.get_node(id) else { continue };
        if !matches!(node.kind, NodeKind::Function | NodeKind::ApiRoute | NodeKind::TestCase) {
            continue;
        }
        let file_rel = overlay.before.normalize_file_path(&node.location.file);
        let enclosing_type = overlay
            .file_overlay(&file_rel)
            .and_then(|fo| fo.find_symbol_before(node))
            .and_then(|s| s.enclosing_type.clone())
            .or_else(|| infer_enclosing_type(&node.name, &node.qualified_name));
        out.push(DeletedSymbol {
            id: id.clone(),
            short_name: short_name(&node.name).to_string(),
            enclosing_type,
        });
    }
    out.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    out
}

fn run_dangling_calls_check(
    overlay: &ShadowGraphOverlay<'_>,
    deleted_syms: &[DeletedSymbol],
    report: &mut QualityGateReport,
) {
    let mode = report.mode;
    let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);

    // 4A-i: Incoming boundary edges (u not in T -> v in T) where target disappeared.
    for edge in &overlay.boundary_inbound {
        if !overlay.touched_node_ids_after.contains(&edge.to_id) {
            let caller = overlay.before.get_node(&edge.from_id);
            let target = overlay.before.get_node(&edge.to_id);
            let caller_file = caller
                .map(|n| overlay.before.normalize_file_path(&n.location.file))
                .unwrap_or_default();
            let caller_name = caller.map(|n| n.name.clone());
            let target_name = target.map_or(edge.to_id.0.as_str(), |n| n.name.as_str());
            report.push(QualityFinding::new(
                GateKind::Orphan,
                "dangling_call",
                sev,
                caller_file,
                caller_name,
                Some(edge.from_id.clone()),
                edge.call_site_lines.first().copied(),
                edge.call_site_lines.last().copied(),
                format!("Incoming call to deleted/renamed target '{target_name}' is now dangling"),
                Some(format!("Update caller or restore target '{target_name}'")),
            ));
        }
    }

    // 4A-ii: Outgoing calls from T that became Unresolved and match a deleted symbol.
    if deleted_syms.is_empty() {
        return;
    }
    let mut caller_owner: HashMap<NodeId, String> = HashMap::new();
    for file in &overlay.files {
        for n in &file.after_nodes {
            if let Some(owner) = file
                .find_symbol_after(n)
                .and_then(|s| s.enclosing_type.clone())
                .or_else(|| infer_enclosing_type(&n.name, &n.qualified_name))
            {
                caller_owner.insert(n.id.clone(), owner);
            }
        }
    }

    for p in &overlay.unresolved_after_calls {
        let cr = &p.call_ref;
        let callee_short = short_name(&cr.callee_name);
        let qual_owner = cr.qualifier.as_deref().and_then(|q| {
            let qt = q.trim();
            if qt == "self" || qt == "Self" || qt == "this" {
                caller_owner.get(&p.caller_id).map(String::as_str)
            } else {
                let last = qt.rsplit([':', '.']).next().unwrap_or(qt).trim();
                last.chars().next().is_some_and(|c| c.is_ascii_uppercase()).then_some(last)
            }
        });

        let matched = deleted_syms.iter().find(|ds| {
            if ds.short_name != callee_short {
                return false;
            }
            match qual_owner {
                Some(q_ty) => ds.enclosing_type.as_deref() == Some(q_ty),
                None => {
                    // Never falsely match bare `new`/`run`/`get` against a deleted method!
                    ds.enclosing_type.is_none()
                        && !matches!(callee_short, "new" | "run" | "get" | "set" | "call" | "default")
                }
            }
        });

        if let Some(ds) = matched {
            let caller_name = overlay.get_node_after(&p.caller_id).map(|n| n.name.clone());
            report.push(QualityFinding::new(
                GateKind::Orphan,
                "dangling_call",
                sev,
                &p.file_norm,
                caller_name,
                Some(p.caller_id.clone()),
                Some(cr.call_site_line),
                Some(cr.call_site_line),
                format!(
                    "Outgoing call '{}' at line {} matches deleted symbol '{}' and is now unresolved",
                    cr.callee_name, cr.call_site_line, ds.short_name
                ),
                Some(format!("Update or remove call to '{}' at line {}", cr.callee_name, cr.call_site_line)),
            ));
        }
    }
}

fn run_orphan_symbols_check(overlay: &ShadowGraphOverlay<'_>, report: &mut QualityGateReport) {
    let mode = report.mode;
    let mut incoming_after: HashMap<NodeId, usize> = HashMap::new();
    for e in &overlay.resolved_after_calls {
        if e.from_id != e.to_id {
            *incoming_after.entry(e.to_id.clone()).or_insert(0) += 1;
        }
    }
    for be in &overlay.boundary_inbound {
        if be.from_id != be.to_id && overlay.touched_node_ids_after.contains(&be.to_id) {
            *incoming_after.entry(be.to_id.clone()).or_insert(0) += 1;
        }
    }
    let mut exposed_targets: HashSet<NodeId> = HashSet::new();
    for f in &overlay.files {
        for (_, dst) in &f.after_exposes {
            exposed_targets.insert(dst.clone());
        }
    }

    for file in &overlay.files {
        if !file.is_supported {
            continue;
        }
        let Some(ref tree_after) = file.tree_after else { continue };
        for node in &file.after_nodes {
            if node.kind == NodeKind::File {
                continue;
            }
            // Point 5: non-callable types (Class / TypeDefinition) are informational only.
            if matches!(node.kind, NodeKind::Class | NodeKind::TypeDefinition) {
                let in_deg = incoming_after.get(&node.id).copied().unwrap_or(0);
                if in_deg == 0 && is_newly_unreferenced(overlay, node) {
                    report.push(QualityFinding::new(
                        GateKind::Orphan,
                        "orphan_type_info",
                        FindingSeverity::Info,
                        &file.file_rel,
                        Some(node.name.clone()),
                        Some(node.id.clone()),
                        Some(node.location.start_line),
                        Some(node.location.end_line),
                        format!("Non-callable type '{}' has no direct indexed references (informational)", node.name),
                        None,
                    ));
                }
                continue;
            }

            // Only evaluate newly unreferenced symbols (newly added or previously fan_in > 0).
            if !is_newly_unreferenced(overlay, node) {
                continue;
            }
            let in_deg = incoming_after.get(&node.id).copied().unwrap_or(0);
            if in_deg > 0 {
                continue;
            }

            let sym_span = file.find_symbol_after(node);
            let short = short_name(&node.name);

            // Check Before.pending_call_refs before flagging fan_in == 0.
            if overlay.has_pending_ref_for_short_name(short) {
                report.add_unknown(format!(
                    "Skipped orphan flag for '{short}': matching unresolved pending_call_ref exists in Before"
                ));
                continue;
            }

            // 5-Point Exclusion Filter
            if is_excluded_by_five_point_filter(
                overlay,
                file,
                tree_after.root_node(),
                node,
                sym_span,
                &exposed_targets,
                report,
            ) {
                continue;
            }

            let sev = mode_severity(mode, FindingSeverity::Warn, FindingSeverity::Block, FindingSeverity::Info);
            report.push(QualityFinding::new(
                GateKind::Orphan,
                "orphan_private_symbol",
                sev,
                &file.file_rel,
                Some(node.name.clone()),
                Some(node.id.clone()),
                Some(node.location.start_line),
                Some(node.location.end_line),
                format!("Newly unreferenced private symbol '{}' has 0 incoming references", node.name),
                Some(format!("Remove dead symbol '{}', call it, or export/annotate if intentional", node.name)),
            ));
        }
    }
}

fn is_newly_unreferenced(overlay: &ShadowGraphOverlay<'_>, node: &ChronosNode) -> bool {
    match overlay.get_node_before(&node.id) {
        None => true,
        Some(before_node) => before_node.heuristics.fan_in > 0,
    }
}

fn is_excluded_by_five_point_filter(
    overlay: &ShadowGraphOverlay<'_>,
    file: &StagedFileOverlay,
    root_after: Node<'_>,
    node: &ChronosNode,
    sym_span: Option<&FreshSymbolSpan>,
    exposed_targets: &HashSet<NodeId>,
    report: &mut QualityGateReport,
) -> bool {
    let short = short_name(&node.name);
    let src = file.after_source.as_str();
    let bytes = src.as_bytes();
    let full_text = sym_span.map(|s| s.full_symbol_span.slice(src)).unwrap_or("");
    let decl_node = find_decl_node(root_after, node, bytes);

    // Point 1: True external/crate visibility via classify_visibility_export.
    if let Some(decl) = decl_node {
        let vis_target = if matches!(decl.kind(), "arrow_function" | "function_expression") {
            decl.parent().filter(|p| p.kind() == "variable_declarator").unwrap_or(decl)
        } else {
            decl
        };
        match classify_visibility_export(vis_target, src, &node.name) {
            SymbolVisibility::ExternalPublic => return true,
            SymbolVisibility::CrateInternal => {
                report.add_unknown(format!(
                    "Symbol '{}' has crate/package-internal visibility; cross-file usage not flagged as dead",
                    node.name
                ));
                return true;
            }
            SymbolVisibility::Private => {}
        }
    } else if sym_span.is_some_and(|s| s.is_exported) {
        return true;
    }

    // Point 2: Entrypoints, routes, tests, attributes, serde callbacks, route decorators, Go/Py conventions.
    if matches!(node.kind, NodeKind::ApiRoute | NodeKind::TestCase)
        || short == "main"
        || (file.file_rel.ends_with(".go") && short == "init")
        || sym_span.is_some_and(|s| s.has_entrypoint_attr)
        || has_exempt_attribute_or_decorator(full_text, short, &file.file_rel)
        || is_serde_callback_referenced(src, short)
    {
        return true;
    }

    // Point 3: Polymorphic overrides (trait impl, interface impl, Python dunders, C++ virtual/override).
    if sym_span.is_some_and(|s| s.is_trait_impl || s.interface_impl_reason.is_some()) {
        return true;
    }
    if short.starts_with("__") && short.ends_with("__") && short.len() > 4 {
        return true;
    }
    if full_text.contains("virtual ") || full_text.contains(" override") {
        return true;
    }

    // Point 4: Value / callback / handler references (Exposes edges or non-comment/non-string CST identifier).
    if exposed_targets.contains(&node.id) {
        return true;
    }
    if let Some(before_ids_exposes) = overlay.before.get_node(&node.id) {
        let mut set = HashSet::new();
        set.insert(before_ids_exposes.id.clone());
        if overlay
            .before
            .incident_edges_for_ids(&set)
            .iter()
            .any(|(_, dst, e)| dst == &node.id && e.kind == crate::graph::schema::EdgeKind::Exposes)
        {
            return true;
        }
    }
    let own_span = sym_span
        .map(|s| (s.declaration_span.start_byte, s.declaration_span.end_byte))
        .unwrap_or((node.location.start_byte, node.location.end_byte));
    let is_method = sym_span.is_some_and(|s| s.enclosing_type.is_some());
    for other_file in &overlay.files {
        let Some(ref t) = other_file.tree_after else { continue };
        let exclude = (other_file.file_rel == file.file_rel).then_some(own_span);
        if has_non_literal_identifier_ref(t.root_node(), other_file.after_source.as_bytes(), short, exclude, is_method) {
            return true;
        }
    }

    false
}

fn has_exempt_attribute_or_decorator(full_text: &str, short: &str, file_rel: &str) -> bool {
    const ATTRS: &[&str] = &[
        "#[test]",
        "#[tokio::main]",
        "#[async_std::main]",
        "#[actix_web::main]",
        "#[rocket::main]",
        "#[no_mangle]",
        "#[wasm_bindgen",
        "#[pyfunction",
        "#[allow(dead_code)]",
        "#[allow(unused",
        "#[expect(dead_code)]",
        "#[cfg(",
        "#[get(",
        "#[post(",
        "#[put(",
        "#[delete(",
        "@app.",
        "@router.",
        "@Get(",
        "@Post(",
        "@Put(",
        "@Delete(",
        "@property",
        ".setter",
        "@Test",
        "@Override",
    ];
    if ATTRS.iter().any(|a| full_text.contains(a)) {
        return true;
    }
    file_rel.ends_with(".py")
        && (matches!(short, "setUp" | "tearDown" | "setUpClass" | "tearDownClass")
            || short.starts_with("pytest_"))
}

fn is_serde_callback_referenced(file_source: &str, short: &str) -> bool {
    if short.is_empty() || !file_source.contains("serde") {
        return false;
    }
    let patterns = [
        format!("default = \"{short}\""),
        format!("default=\"{short}\""),
        format!("deserialize_with = \"{short}\""),
        format!("deserialize_with=\"{short}\""),
        format!("serialize_with = \"{short}\""),
        format!("serialize_with=\"{short}\""),
    ];
    patterns.iter().any(|p| file_source.contains(p))
}

fn has_non_literal_identifier_ref(
    root: Node<'_>,
    bytes: &[u8],
    target_short: &str,
    exclude_span: Option<(usize, usize)>,
    include_member_idents: bool,
) -> bool {
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        let kind = n.kind();
        if matches!(
            kind,
            "line_comment" | "block_comment" | "comment" | "doc_comment"
                | "string_literal" | "raw_string_literal" | "string" | "string_content"
                | "template_string" | "char_literal"
        ) {
            continue;
        }
        let matches_kind = kind == "identifier"
            || (include_member_idents && matches!(kind, "field_identifier" | "property_identifier"));
        if matches_kind && n.utf8_text(bytes).ok() == Some(target_short) {
            let inside_self = exclude_span.is_some_and(|(s, e)| n.start_byte() >= s && n.end_byte() <= e);
            if !inside_self {
                return true;
            }
        }
        let mut cursor = n.walk();
        for ch in n.children(&mut cursor) {
            stack.push(ch);
        }
    }
    false
}

fn find_decl_node<'a>(root: Node<'a>, target: &ChronosNode, bytes: &[u8]) -> Option<Node<'a>> {
    let has_bytes = target.location.end_byte > target.location.start_byte && target.location.end_byte <= bytes.len();
    let leaf = short_name(&target.name);
    let mut stack = vec![root];
    let mut best: Option<(u8, Node<'a>)> = None;
    while let Some(n) = stack.pop() {
        let score = if has_bytes && n.start_byte() == target.location.start_byte && n.end_byte() == target.location.end_byte {
            if n.child_by_field_name("body").is_some() || n.child_by_field_name("parameters").is_some() { 3 } else { 1 }
        } else if !has_bytes
            && n.start_position().row + 1 == target.location.start_line
            && n.child_by_field_name("name").and_then(|nm| nm.utf8_text(bytes).ok()).is_some_and(|nm| nm == target.name || nm == leaf)
        {
            2
        } else {
            0
        };
        if score > 0 && best.is_none_or(|(b, _)| score > b) {
            best = Some((score, n));
            if score == 3 { break; }
        }
        let mut cursor = n.walk();
        for ch in n.children(&mut cursor) {
            if !has_bytes || (ch.start_byte() <= target.location.start_byte && ch.end_byte() >= target.location.end_byte) {
                stack.push(ch);
            }
        }
    }
    best.map(|(_, n)| n)
}

fn short_name(name: &str) -> &str {
    name.rsplit(['.', '/', ':']).next().unwrap_or(name)
}

fn infer_enclosing_type(name: &str, qualified_name: &str) -> Option<String> {
    if let Some((prefix, _)) = name.rsplit_once(['.', ':']) {
        let last = prefix.trim_end_matches(':').rsplit(['.', ':']).next().unwrap_or("");
        if last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return Some(last.to_string());
        }
    }
    let segs: Vec<&str> = qualified_name.split("::").collect();
    if segs.len() >= 3 {
        let owner = segs[segs.len() - 2];
        if owner.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return Some(owner.to_string());
        }
    }
    None
}

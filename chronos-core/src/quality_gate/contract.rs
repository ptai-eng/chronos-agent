//! # Gate 2 — Co-Edit-Aware Contract Break Delta
//!
//! Reuses `crate::contract::signature::ModuleSignature` to detect breaking changes on
//! exported, crate-internal, private (with callers), class/type, and `ApiRoute` symbols.
//! For every breaking change on `s in T`:
//! - Untouched callers `u not in T` -> `unupdated_caller` (BLOCK in Standard/Strict).
//! - Co-edited callers `u in T` -> CST call-site inspection (dangling call, arity range
//!   with Rust implicit `self` vs UFCS + defaults + variadics/spread, or call-site line ± 1
//!   hunk overlap when arity is unchanged).
//! - Emits explicit `residual_unknown` for matching `pending_call_refs` and post-SQLite-reload
//!   graphs (`unresolved_call_sites > 0 && pending_call_refs.is_empty()`).

use std::collections::{BTreeSet, HashMap, HashSet};

use tree_sitter::{Node, Tree};

use crate::ast::ts_parser::ParsedModule;
use crate::contract::signature::{FunctionSignature, ModuleSignature};
use crate::graph::schema::{rewrite_node_id_file, ChronosNode, EdgeKind, NodeId, NodeKind};

use super::overlay::{ShadowGraphOverlay, StagedFileOverlay};
use super::syntax::compute_after_hunks;
use super::{mode_severity, ChangeKind, FindingSeverity, GateKind, QualityFinding, QualityGateReport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ArityRange {
    min: usize,
    max: usize,
    has_implicit_self: bool,
}

#[derive(Debug, Clone)]
struct CallSiteInfo {
    line: usize,
    end_line: usize,
    arg_count: usize,
    is_method_syntax: bool,
    has_dynamic_args: bool,
    in_macro_tokens: bool,
}

#[derive(Debug, Clone)]
enum BreakKind {
    RemovedOrNarrowed,
    SignatureChanged { old_sig: String, new_sig: String },
}

/// Execute Gate 2 across all modified files in `T`.
pub(crate) fn run_contract_gate(overlay: &ShadowGraphOverlay<'_>, report: &mut QualityGateReport) {
    let mode = report.mode;
    let post_reload_unknown = overlay.before.unresolved_call_sites > 0
        && overlay.before.pending_call_refs.is_empty();
    let mut emitted_post_reload = false;

    for file in &overlay.files {
        if file.kind == ChangeKind::CreateFile || !file.is_supported {
            continue;
        }
        let (Some(before_src), Some(parsed_before)) = (&file.before_source, &file.parsed_before) else {
            continue;
        };

        let sig_before = ModuleSignature::from_parsed_module(parsed_before, before_src);
        let sig_after = ModuleSignature::from_parsed_module(&file.parsed_after, &file.after_source);
        let before_map = normalize_sig_map(&sig_before, &file.file_rel);
        let after_map = normalize_sig_map(&sig_after, &file.file_rel);

        // 1. Check API route removals / handler changes (blocks in Standard & Strict).
        check_api_route_breaks(file, &sig_before, &sig_after, report);

        // 2. Check all symbols (exported, crate-internal, AND private with callers!).
        let mut keys: Vec<&NodeId> = before_map.keys().collect();
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        for id in keys {
            let old_s = before_map[id];
            let new_opt = after_map.get(id).copied();

            let break_kind = match new_opt {
                None => BreakKind::RemovedOrNarrowed,
                Some(new_s) if old_s.is_exported && !new_s.is_exported => BreakKind::RemovedOrNarrowed,
                Some(new_s) if old_s.signature_hash != new_s.signature_hash => BreakKind::SignatureChanged {
                    old_sig: old_s.signature_text.clone(),
                    new_sig: new_s.signature_text.clone(),
                },
                _ => continue,
            };

            let short = short_name(&old_s.name);
            let callers = collect_before_callers(overlay, id);

            // Emit coverage residual_unknowns whenever unobserved callers could exist.
            if overlay.has_pending_ref_for_short_name(short) {
                report.add_unknown(format!(
                    "Unresolved pending_call_refs match '{short}' — additional dynamic or ambiguous callers may exist"
                ));
            }
            if post_reload_unknown && !emitted_post_reload {
                emitted_post_reload = true;
                report.add_unknown(format!(
                    "Graph reloaded without pending_call_refs (unresolved_call_sites={}); zero observed callers does not imply no unobserved callers",
                    overlay.before.unresolved_call_sites
                ));
            }

            if callers.is_empty() {
                if old_s.is_exported && !matches!(old_s.kind, NodeKind::TestCase) {
                    let sev = mode_severity(mode, FindingSeverity::Warn, FindingSeverity::Block, FindingSeverity::Info);
                    report.push(QualityFinding::new(
                        GateKind::Contract,
                        "public_contract_break_zero_callers",
                        sev,
                        &file.file_rel,
                        Some(old_s.name.clone()),
                        Some(id.clone()),
                        None,
                        None,
                        format!(
                            "Exported symbol '{}' changed/removed with 0 indexed callers (external consumers may break)",
                            old_s.name
                        ),
                        Some("Verify downstream crates/packages or suppress in non-Strict mode if internal".to_string()),
                    ));
                }
                continue;
            }

            let arity_before = match &break_kind {
                BreakKind::SignatureChanged { .. } => file
                    .tree_before
                    .as_ref()
                    .and_then(|t| find_decl_for_sig(t, old_s, before_src, file.parsed_before.as_ref()))
                    .and_then(|n| extract_arity_range(n, before_src.as_bytes())),
                BreakKind::RemovedOrNarrowed => None,
            };
            let arity_after = match (&break_kind, new_opt) {
                (BreakKind::SignatureChanged { .. }, Some(ns)) => file
                    .tree_after
                    .as_ref()
                    .and_then(|t| find_decl_for_sig(t, ns, &file.after_source, Some(&file.parsed_after)))
                    .and_then(|n| extract_arity_range(n, file.after_source.as_bytes())),
                _ => None,
            };
            let target_owner = extract_owner_from_sig(old_s);

            for caller in callers {
                if !overlay.touched_node_ids_before.contains(&caller.id) {
                    let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
                    let desc = match &break_kind {
                        BreakKind::RemovedOrNarrowed => format!(
                            "Untouched caller '{}' calls removed/narrowed symbol '{}'",
                            caller.name, old_s.name
                        ),
                        BreakKind::SignatureChanged { old_sig, new_sig } => format!(
                            "Untouched caller '{}' calls '{}' whose contract changed (`{old_sig}` -> `{new_sig}`)",
                            caller.name, old_s.name
                        ),
                    };
                    report.push(QualityFinding::new(
                        GateKind::Contract,
                        "unupdated_caller",
                        sev,
                        overlay.before.normalize_file_path(&caller.location.file),
                        Some(caller.name.clone()),
                        Some(caller.id.clone()),
                        Some(caller.location.start_line),
                        Some(caller.location.end_line),
                        desc,
                        Some(format!("Co-edit caller '{}' in the same plan or restore backward compatibility", caller.name)),
                    ));
                    continue;
                }

                // Caller u is co-edited in the same plan T: inspect After(u) CST call sites.
                inspect_co_edited_caller(
                    overlay,
                    caller,
                    old_s,
                    target_owner.as_deref(),
                    &break_kind,
                    arity_before,
                    arity_after,
                    report,
                );
            }
        }
    }
}

fn check_api_route_breaks(
    file: &StagedFileOverlay,
    sig_before: &ModuleSignature,
    sig_after: &ModuleSignature,
    report: &mut QualityGateReport,
) {
    let before_routes: HashMap<String, Option<&str>> = sig_before
        .api_routes
        .iter()
        .map(|r| (format!("{} {}", r.method, r.path), r.handler_name.as_deref()))
        .collect();
    let after_routes: HashMap<String, Option<&str>> = sig_after
        .api_routes
        .iter()
        .map(|r| (format!("{} {}", r.method, r.path), r.handler_name.as_deref()))
        .collect();
    let mut keys: BTreeSet<&String> = before_routes.keys().collect();
    keys.retain(|k| after_routes.get(*k) != before_routes.get(*k));
    for key in keys {
        let sev = mode_severity(report.mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
        let detail = match (before_routes.get(key), after_routes.get(key)) {
            (Some(_), None) => format!("API route '{key}' removed from '{}'", file.file_rel),
            (Some(old_h), Some(new_h)) => format!(
                "API route '{key}' handler changed in '{}' ({:?} -> {:?})",
                file.file_rel, old_h, new_h
            ),
            _ => continue,
        };
        report.push(QualityFinding::new(
            GateKind::Contract,
            "api_route_break",
            sev,
            &file.file_rel,
            Some(key.clone()),
            None,
            None,
            None,
            detail,
            Some("Keep route path/handler backward-compatible or update all stitched clients".to_string()),
        ));
    }
}

#[allow(clippy::too_many_arguments)]
fn inspect_co_edited_caller(
    overlay: &ShadowGraphOverlay<'_>,
    caller_before: &ChronosNode,
    callee_sig: &FunctionSignature,
    target_owner: Option<&str>,
    break_kind: &BreakKind,
    arity_before: Option<ArityRange>,
    arity_after: Option<ArityRange>,
    report: &mut QualityGateReport,
) {
    let mode = report.mode;
    let caller_file_rel = overlay.before.normalize_file_path(&caller_before.location.file);
    let Some(caller_file) = overlay.file_overlay(&caller_file_rel) else {
        return;
    };
    let Some(caller_after) = overlay.get_node_after(&caller_before.id) else {
        // Co-edited caller itself was deleted in After(T); edge no longer exists.
        report.push(QualityFinding::new(
            GateKind::Contract,
            "co_edit_resolved",
            FindingSeverity::Info,
            &caller_file_rel,
            Some(caller_before.name.clone()),
            Some(caller_before.id.clone()),
            None,
            None,
            format!("Co-edited caller '{}' deleted along with change to '{}'", caller_before.name, callee_sig.name),
            None,
        ));
        return;
    };
    let Some(tree_after) = caller_file.tree_after.as_ref() else {
        return;
    };
    let Some(caller_decl) = find_decl_by_byte_or_line(tree_after.root_node(), caller_after, caller_file.after_source.as_bytes()) else {
        return;
    };

    let short = short_name(&callee_sig.name);
    let sites = collect_matching_call_sites(
        caller_decl,
        caller_file.after_source.as_bytes(),
        short,
        target_owner,
    );
    let caller_uses_arguments = caller_uses_js_arguments(caller_decl, caller_file.after_source.as_bytes());

    match break_kind {
        BreakKind::RemovedOrNarrowed => {
            if sites.is_empty() {
                report.push(QualityFinding::new(
                    GateKind::Contract,
                    "co_edit_resolved",
                    FindingSeverity::Info,
                    &caller_file_rel,
                    Some(caller_after.name.clone()),
                    Some(caller_after.id.clone()),
                    Some(caller_after.location.start_line),
                    Some(caller_after.location.end_line),
                    format!("Co-edited caller '{}' no longer calls removed/narrowed '{}'", caller_after.name, callee_sig.name),
                    None,
                ));
            } else {
                let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
                for site in sites {
                    report.push(QualityFinding::new(
                        GateKind::Contract,
                        "co_edited_dangling_call",
                        sev,
                        &caller_file_rel,
                        Some(caller_after.name.clone()),
                        Some(caller_after.id.clone()),
                        Some(site.line),
                        Some(site.end_line),
                        format!(
                            "Co-edited caller '{}' still calls removed/narrowed '{}' at line {}",
                            caller_after.name, callee_sig.name, site.line
                        ),
                        Some(format!("Remove or update call to '{}' in '{}'", callee_sig.name, caller_after.name)),
                    ));
                }
            }
        }
        BreakKind::SignatureChanged { old_sig, new_sig } => {
            if sites.is_empty() {
                report.push(QualityFinding::new(
                    GateKind::Contract,
                    "co_edit_resolved",
                    FindingSeverity::Info,
                    &caller_file_rel,
                    Some(caller_after.name.clone()),
                    Some(caller_after.id.clone()),
                    None,
                    None,
                    format!("Co-edited caller '{}' removed call to '{}'", caller_after.name, callee_sig.name),
                    None,
                ));
                return;
            }

            let arity_changed = match (arity_before, arity_after) {
                (Some(ab), Some(aa)) => ab.min != aa.min || ab.max != aa.max,
                _ => false,
            };

            if arity_changed {
                let aa = arity_after.unwrap();
                for site in sites {
                    if site.has_dynamic_args || site.in_macro_tokens || caller_uses_arguments {
                        let reason = if site.in_macro_tokens {
                            "macro token_tree"
                        } else if caller_uses_arguments {
                            "JS `arguments` object"
                        } else {
                            "variadic/spread argument"
                        };
                        report.add_unknown(format!(
                            "Call to '{}' from '{}' at line {} uses {reason}; arity cannot be statically proven",
                            callee_sig.name, caller_after.name, site.line
                        ));
                        report.push(QualityFinding::new(
                            GateKind::Contract,
                            "co_edit_dynamic_args",
                            FindingSeverity::Warn,
                            &caller_file_rel,
                            Some(caller_after.name.clone()),
                            Some(caller_after.id.clone()),
                            Some(site.line),
                            Some(site.end_line),
                            format!(
                                "Dynamic argument forwarding ({reason}) at call to '{}' line {}; verify manually",
                                callee_sig.name, site.line
                            ),
                            None,
                        ));
                        continue;
                    }
                    let effective_args = if aa.has_implicit_self && !site.is_method_syntax {
                        site.arg_count.saturating_sub(1)
                    } else {
                        site.arg_count
                    };
                    if effective_args >= aa.min && effective_args <= aa.max {
                        report.add_unknown(format!(
                            "Call to '{}' in '{}' at line {} passed arity check ({effective_args} args in [{}, {}]); static parameter types were not verified",
                            callee_sig.name,
                            caller_after.name,
                            site.line,
                            aa.min,
                            if aa.max == usize::MAX { "∞".to_string() } else { aa.max.to_string() }
                        ));
                        report.push(QualityFinding::new(
                            GateKind::Contract,
                            "co_edit_arity_verified",
                            FindingSeverity::Info,
                            &caller_file_rel,
                            Some(caller_after.name.clone()),
                            Some(caller_after.id.clone()),
                            Some(site.line),
                            Some(site.end_line),
                            format!(
                                "Call to '{}' in '{}' line {} satisfies new arity ({effective_args} args)",
                                callee_sig.name, caller_after.name, site.line
                            ),
                            None,
                        ));
                    } else {
                        let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
                        let max_lbl = if aa.max == usize::MAX { "∞".to_string() } else { aa.max.to_string() };
                        report.push(QualityFinding::new(
                            GateKind::Contract,
                            "co_edited_arity_mismatch",
                            sev,
                            &caller_file_rel,
                            Some(caller_after.name.clone()),
                            Some(caller_after.id.clone()),
                            Some(site.line),
                            Some(site.end_line),
                            format!(
                                "Call to '{}' in '{}' line {} passes {effective_args} arg(s), expected {}..={} (`{new_sig}`)",
                                callee_sig.name, caller_after.name, site.line, aa.min, max_lbl
                            ),
                            Some(format!("Update call arguments at line {} to match `{new_sig}`", site.line)),
                        ));
                    }
                }
            } else {
                // Arity unchanged (type / async / return change): check modified hunk overlap at call-site line ± 1.
                let caller_before_src = caller_file.before_source.as_deref().unwrap_or("");
                let hunks = compute_after_hunks(caller_before_src, &caller_file.edits);
                for site in sites {
                    let touches_call_site = hunks.iter().any(|h| {
                        site.line <= h.end_line.saturating_add(1)
                            && site.end_line.saturating_add(1) >= h.start_line
                    });
                    if touches_call_site {
                        report.add_unknown(format!(
                            "Co-edited call site '{}' -> '{}' at line {} overlaps edited hunk; verify type/async compatibility (`{old_sig}` -> `{new_sig}`)",
                            caller_after.name, callee_sig.name, site.line
                        ));
                        report.push(QualityFinding::new(
                            GateKind::Contract,
                            "co_edit_call_site_touched",
                            FindingSeverity::Warn,
                            &caller_file_rel,
                            Some(caller_after.name.clone()),
                            Some(caller_after.id.clone()),
                            Some(site.line),
                            Some(site.end_line),
                            format!(
                                "Call site to '{}' in '{}' line {} was modified alongside contract change; static types unverified",
                                callee_sig.name, caller_after.name, site.line
                            ),
                            None,
                        ));
                    } else {
                        let sev = mode_severity(mode, FindingSeverity::Block, FindingSeverity::Block, FindingSeverity::Warn);
                        report.push(QualityFinding::new(
                            GateKind::Contract,
                            "unupdated_caller",
                            sev,
                            &caller_file_rel,
                            Some(caller_after.name.clone()),
                            Some(caller_after.id.clone()),
                            Some(site.line),
                            Some(site.end_line),
                            format!(
                                "Co-edited caller '{}' did not modify call site to '{}' at line {} after non-arity contract change (`{old_sig}` -> `{new_sig}`)",
                                caller_after.name, callee_sig.name, site.line
                            ),
                            Some(format!("Update call site at line {} or verify compatibility with `{new_sig}`", site.line)),
                        ));
                    }
                }
            }
        }
    }
}

fn normalize_sig_map<'a>(sig: &'a ModuleSignature, file_rel: &str) -> HashMap<NodeId, &'a FunctionSignature> {
    sig.exports
        .values()
        .map(|fs| (rewrite_node_id_file(&fs.node_id, &fs.kind, &fs.name, file_rel), fs))
        .collect()
}

fn collect_before_callers<'a>(overlay: &'a ShadowGraphOverlay<'_>, id: &NodeId) -> Vec<&'a ChronosNode> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for caller in overlay.before.callers_of(id) {
        if seen.insert(caller.id.clone()) {
            out.push(caller);
        }
    }
    let mut ids = HashSet::new();
    ids.insert(id.clone());
    for (src, dst, edge) in overlay.before.incident_edges_for_ids(&ids) {
        if &dst == id && matches!(edge.kind, EdgeKind::Tests | EdgeKind::Exposes) && seen.insert(src.clone()) {
            if let Some(n) = overlay.before.get_node(&src) {
                if matches!(n.kind, NodeKind::ApiRoute | NodeKind::TestCase | NodeKind::Function) {
                    out.push(n);
                }
            }
        }
    }
    out.sort_by(|a, b| a.id.0.cmp(&b.id.0));
    out
}

fn short_name(name: &str) -> &str {
    name.rsplit(['.', '/', ':']).next().unwrap_or(name)
}

fn extract_owner_from_sig(sig: &FunctionSignature) -> Option<String> {
    if let Some((prefix, _)) = sig.name.rsplit_once(['.', ':']) {
        let last = prefix.trim_end_matches(':').rsplit(['.', ':']).next().unwrap_or("");
        if last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return Some(last.to_string());
        }
    }
    let q_segs: Vec<&str> = sig.qualified_name.split("::").collect();
    if q_segs.len() >= 3 {
        let owner = q_segs[q_segs.len() - 2];
        if owner.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return Some(owner.to_string());
        }
    }
    None
}

fn find_decl_for_sig<'a>(
    tree: &'a Tree,
    sig: &FunctionSignature,
    source: &str,
    parsed: Option<&ParsedModule>,
) -> Option<Node<'a>> {
    let p = parsed?;
    let target = p
        .functions
        .iter()
        .chain(p.classes.iter())
        .find(|n| n.id == sig.node_id || (n.name == sig.name && n.kind == sig.kind))?;
    find_decl_by_byte_or_line(tree.root_node(), target, source.as_bytes())
}

fn find_decl_by_byte_or_line<'a>(root: Node<'a>, target: &ChronosNode, bytes: &[u8]) -> Option<Node<'a>> {
    let has_bytes = target.location.end_byte > target.location.start_byte && target.location.end_byte <= bytes.len();
    let leaf = short_name(&target.name);
    let mut stack = vec![root];
    let mut best: Option<(u8, Node<'a>)> = None;
    while let Some(n) = stack.pop() {
        let score = if has_bytes && n.start_byte() == target.location.start_byte && n.end_byte() == target.location.end_byte {
            if n.child_by_field_name("parameters").is_some() || n.child_by_field_name("body").is_some() { 3 } else { 1 }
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

fn extract_arity_range(decl: Node<'_>, bytes: &[u8]) -> Option<ArityRange> {
    let Some(params) = decl.child_by_field_name("parameters") else {
        // Handle JS/TS single unparenthesized arrow parameter `x => ...`.
        return decl
            .child_by_field_name("parameter")
            .map(|_| ArityRange { min: 1, max: 1, has_implicit_self: false });
    };
    let (mut min, mut max, mut has_implicit_self, mut variadic) = (0usize, 0usize, false, false);
    let mut cursor = params.walk();
    for (idx, child) in params.named_children(&mut cursor).enumerate() {
        let kind = child.kind();
        let text = child.utf8_text(bytes).unwrap_or("").trim();
        if matches!(
            kind,
            "comment" | "line_comment" | "block_comment" | "keyword_separator" | "positional_separator"
        ) || text == "*"
            || text == "/"
        {
            continue;
        }
        if idx == 0
            && (kind == "self_parameter"
                || text == "self"
                || text == "cls"
                || text.starts_with("self:")
                || text == "&self"
                || text == "&mut self")
        {
            has_implicit_self = true;
            continue;
        }
        if matches!(kind, "list_splat_pattern" | "dictionary_splat_pattern" | "variadic_parameter" | "rest_pattern" | "spread_parameter")
            || text.starts_with('*')
            || text.starts_with("...")
            || text.contains("...")
        {
            variadic = true;
            continue;
        }
        let is_optional = matches!(kind, "optional_parameter" | "default_parameter" | "typed_default_parameter")
            || child.child_by_field_name("default_value").is_some()
            || child.child_by_field_name("value").is_some()
            || (kind == "parameter_declaration" && text.contains('='));
        max = max.saturating_add(1);
        if !is_optional {
            min = min.saturating_add(1);
        }
    }
    if variadic {
        max = usize::MAX;
    }
    Some(ArityRange { min, max, has_implicit_self })
}

fn collect_matching_call_sites(
    caller_decl: Node<'_>,
    bytes: &[u8],
    target_short: &str,
    target_owner: Option<&str>,
) -> Vec<CallSiteInfo> {
    let mut out = Vec::new();
    let mut stack = vec![(caller_decl, false)];
    while let Some((node, in_macro)) = stack.pop() {
        let kind = node.kind();
        let now_macro = in_macro || kind == "macro_invocation" || kind == "token_tree";
        if matches!(kind, "call_expression" | "call" | "method_invocation") {
            if let Some(info) = match_call_node(node, bytes, target_short, target_owner, now_macro) {
                out.push(info);
            }
        }
        let mut cursor = node.walk();
        for ch in node.children(&mut cursor) {
            stack.push((ch, now_macro));
        }
    }
    out.sort_by_key(|c| (c.line, c.end_line));
    out
}

fn match_call_node(
    node: Node<'_>,
    bytes: &[u8],
    target_short: &str,
    target_owner: Option<&str>,
    in_macro_tokens: bool,
) -> Option<CallSiteInfo> {
    let (name, qualifier, is_method_syntax) = if node.kind() == "method_invocation" {
        let nm = node.child_by_field_name("name")?.utf8_text(bytes).ok()?;
        let obj = node.child_by_field_name("object").and_then(|o| o.utf8_text(bytes).ok()).map(str::to_string);
        let is_method = obj.is_some();
        (nm, obj, is_method)
    } else {
        let func = node.child_by_field_name("function")?;
        match func.kind() {
            "identifier" => (func.utf8_text(bytes).ok()?, None, false),
            "field_expression" | "member_expression" | "attribute" | "selector_expression" => {
                let fld = func
                    .child_by_field_name("field")
                    .or_else(|| func.child_by_field_name("property"))
                    .or_else(|| func.child_by_field_name("attribute"))?;
                let obj = func
                    .child_by_field_name("value")
                    .or_else(|| func.child_by_field_name("object"))
                    .or_else(|| func.child_by_field_name("operand"))
                    .and_then(|o| o.utf8_text(bytes).ok())
                    .map(str::to_string);
                (fld.utf8_text(bytes).ok()?, obj, true)
            }
            "scoped_identifier" => {
                let nm = func.child_by_field_name("name")?.utf8_text(bytes).ok()?;
                let path = func.child_by_field_name("path").and_then(|p| p.utf8_text(bytes).ok()).map(str::to_string);
                (nm, path, false)
            }
            _ => return None,
        }
    };

    if name != target_short {
        return None;
    }
    if let (Some(owner), Some(ref qual)) = (target_owner, &qualifier) {
        let q_last = qual.rsplit([':', '.']).next().unwrap_or(qual).trim();
        let is_self_or_var = q_last == "self" || q_last == "Self" || q_last == "this" || q_last.chars().next().is_some_and(|c| c.is_ascii_lowercase());
        if !is_self_or_var && q_last != owner {
            return None;
        }
    }

    let args_node = node.child_by_field_name("arguments");
    let (mut arg_count, mut has_dynamic_args) = (0usize, false);
    if let Some(args) = args_node {
        let mut cursor = args.walk();
        for ch in args.named_children(&mut cursor) {
            if matches!(ch.kind(), "comment" | "line_comment" | "block_comment") {
                continue;
            }
            let raw = ch.utf8_text(bytes).unwrap_or("").trim();
            if matches!(ch.kind(), "spread_element" | "list_splat" | "dictionary_splat")
                || raw.starts_with("...")
                || raw.ends_with("...")
                || (raw.starts_with('*') && !raw.starts_with("*mut ") && !raw.starts_with("*const ") && raw.len() > 1 && raw.as_bytes()[1].is_ascii_alphabetic())
            {
                has_dynamic_args = true;
            }
            arg_count = arg_count.saturating_add(1);
        }
    }

    Some(CallSiteInfo {
        line: node.start_position().row + 1,
        end_line: node.end_position().row + 1,
        arg_count,
        is_method_syntax,
        has_dynamic_args,
        in_macro_tokens,
    })
}

fn caller_uses_js_arguments(decl: Node<'_>, bytes: &[u8]) -> bool {
    let mut stack = vec![decl];
    while let Some(n) = stack.pop() {
        if n.kind() == "identifier" && n.utf8_text(bytes).ok() == Some("arguments") {
            return true;
        }
        let mut cursor = n.walk();
        for ch in n.children(&mut cursor) {
            stack.push(ch);
        }
    }
    false
}

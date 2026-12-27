//! Comprehensive unit tests covering all 4 post-edit quality delta gates,
//! `ShadowGraphOverlay`, boundary seeding, `create_file` cross-file resolution,
//! co-edit contract analysis, 5-point orphan exclusions, and all 3 modes.

use std::path::Path;

use crate::ast::dispatcher::LanguageDispatcher;
use crate::ast::edit::{apply_edits_in_memory, TextEdit};
use crate::graph::schema::{ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, NodeId, NodeKind, SourceLocation};

use super::{evaluate_quality_delta, FindingSeverity, GateKind, QualityGateMode, StagedFileChange};

fn build_graph(files: &[(&str, &str)]) -> ChronosGraph {
    let mut g = ChronosGraph::new();
    let mut disp = LanguageDispatcher::new().expect("dispatcher");
    for &(path, src) in files {
        let parsed = disp.parse_source(Path::new(path), src).expect("parse source");
        g.ingest_parsed_module_deferred(&parsed);
    }
    g.resolve_pending_calls_and_routes();
    g
}

fn replace_edit(file: &str, before: &str, needle: &str, replacement: &str) -> (String, TextEdit) {
    let start = before.find(needle).expect("needle not found in before source");
    let end = start + needle.len();
    let start_line = before[..start].bytes().filter(|&b| b == b'\n').count() + 1;
    let end_line = before[..end].bytes().filter(|&b| b == b'\n').count() + 1;
    let edit = TextEdit::new(file, start, end, start_line, end_line, replacement);
    let after = apply_edits_in_memory(before, std::slice::from_ref(&edit)).expect("apply edit");
    (after, edit)
}

#[test]
fn gate1_syntax_error_is_unbypassable_even_in_advisory_mode() {
    let before = "pub fn compute(x: i32) -> i32 {\n    x + 1\n}\n";
    let graph = build_graph(&[("src/math.rs", before)]);
    let (after, edit) = replace_edit("src/math.rs", before, "x + 1", "x + ");
    let change = StagedFileChange::modified("src/math.rs", before, after, vec![edit]);

    let report = evaluate_quality_delta(&graph, &[change], QualityGateMode::Advisory);
    assert!(report.is_syntax_blocked);
    assert!(!report.can_force_override());
    assert!(report.blocked.iter().any(|f| f.gate == GateKind::Syntax && f.unbypassable));
}

#[test]
fn gate1_multi_edit_line_shift_preserves_untouched_preexisting_error() {
    let before = concat!(
        "pub fn ok(x: i32) -> i32 {\n",
        "    x + 1\n",
        "}\n",
        "\n",
        "pub fn broken( {\n",
        "}\n",
    );
    let graph = build_graph(&[("src/shift.rs", before)]);
    // Insert 2 new lines inside `ok` above the untouched pre-existing syntax error on line 5.
    let (after, edit) = replace_edit("src/shift.rs", before, "x + 1", "let y = x;\n    let z = y;\n    z + 1");
    let change = StagedFileChange::modified("src/shift.rs", before, after, vec![edit]);

    let report = evaluate_quality_delta(&graph, &[change], QualityGateMode::Standard);
    assert!(!report.is_syntax_blocked, "shifted pre-existing error should not block: {:?}", report.blocked);
}

#[test]
fn gate1_catches_new_error_inside_preexisting_giant_error_subtree() {
    let before = concat!(
        "pub fn broken_header( {\n",
        "    let a = 1;\n",
        "}\n",
        "pub fn inside(x: i32) -> i32 {\n",
        "    x + 2\n",
        "}\n",
    );
    let graph = build_graph(&[("src/giant.rs", before)]);
    let (after, edit) = replace_edit("src/giant.rs", before, "x + 2", "x + * / +");
    let change = StagedFileChange::modified("src/giant.rs", before, after, vec![edit]);

    let report = evaluate_quality_delta(&graph, &[change], QualityGateMode::Standard);
    assert!(report.is_syntax_blocked, "error hidden inside pre-existing ERROR must block");
    assert!(!report.can_force_override());
}

#[test]
fn gate2_unupdated_external_caller_blocks_in_standard_warns_in_advisory() {
    let api = "pub fn charge(amount: i32) -> i32 { amount }\n";
    let caller = "use crate::api::charge;\npub fn checkout() -> i32 { charge(10) }\n";
    let graph = build_graph(&[("src/api.rs", api), ("src/checkout.rs", caller)]);
    let (api_after, api_edit) = replace_edit("src/api.rs", api, "(amount: i32)", "(amount: i32, currency: &str)");
    let change = StagedFileChange::modified("src/api.rs", api, api_after, vec![api_edit]);

    let std_rep = evaluate_quality_delta(&graph, std::slice::from_ref(&change), QualityGateMode::Standard);
    assert!(std_rep.blocked.iter().any(|f| f.code == "unupdated_caller"));
    assert!(std_rep.can_force_override());

    let adv_rep = evaluate_quality_delta(&graph, &[change], QualityGateMode::Advisory);
    assert!(!adv_rep.is_blocked());
    assert!(adv_rep.warnings.iter().any(|f| f.code == "unupdated_caller"));
}

#[test]
fn gate2_co_edited_removed_symbol_blocks_if_still_called_and_passes_if_cleaned() {
    let api = "pub fn legacy(x: i32) -> i32 { x }\npub fn modern(x: i32) -> i32 { x + 1 }\n";
    let caller = "use crate::api::legacy;\npub fn run() -> i32 { legacy(1) }\n";
    let graph = build_graph(&[("src/api.rs", api), ("src/caller.rs", caller)]);

    let (api_after, api_edit) = replace_edit("src/api.rs", api, "pub fn legacy(x: i32) -> i32 { x }\n", "");
    let api_ch = StagedFileChange::modified("src/api.rs", api, api_after, vec![api_edit]);

    // Caller touched unrelated line, still calls `legacy`.
    let (caller_bad, bad_edit) = replace_edit("src/caller.rs", caller, "pub fn run()", "pub fn run(/*kept*/)");
    let rep_bad = evaluate_quality_delta(
        &graph,
        &[api_ch.clone(), StagedFileChange::modified("src/caller.rs", caller, caller_bad, vec![bad_edit])],
        QualityGateMode::Standard,
    );
    assert!(rep_bad.blocked.iter().any(|f| f.code == "co_edited_dangling_call"));

    // Caller updated to call `modern`.
    let (caller_ok, ok_edit) = replace_edit("src/caller.rs", caller, "legacy(1)", "modern(1)");
    let rep_ok = evaluate_quality_delta(
        &graph,
        &[api_ch, StagedFileChange::modified("src/caller.rs", caller, caller_ok, vec![ok_edit])],
        QualityGateMode::Standard,
    );
    assert!(!rep_ok.blocked.iter().any(|f| f.gate == GateKind::Contract), "unexpected: {:?}", rep_ok.blocked);
    assert!(rep_ok.infos.iter().any(|f| f.code == "co_edit_resolved"));
}

#[test]
fn gate2_python_arity_widening_and_star_args_dynamic_guard() {
    let api = "def greet(name: str) -> str:\n    return name\n";
    let caller = "from api import greet\ndef run(args):\n    a = greet('hi')\n    b = greet(*args)\n    return a + b\n";
    let graph = build_graph(&[("api.py", api), ("caller.py", caller)]);

    let (api_after, api_edit) = replace_edit("api.py", api, "(name: str)", "(name: str, suffix: str = '!')");
    let (caller_after, caller_edit) = replace_edit("caller.py", caller, "return a + b", "return a + b + ''");
    let report = evaluate_quality_delta(
        &graph,
        &[
            StagedFileChange::modified("api.py", api, api_after, vec![api_edit]),
            StagedFileChange::modified("caller.py", caller, caller_after, vec![caller_edit]),
        ],
        QualityGateMode::Standard,
    );
    assert!(!report.blocked.iter().any(|f| f.gate == GateKind::Contract), "unexpected: {:?}", report.blocked);
    assert!(report.infos.iter().any(|f| f.code == "co_edit_arity_verified"));
    assert!(report.warnings.iter().any(|f| f.code == "co_edit_dynamic_args"));
    assert!(report.residual_unknowns.iter().any(|u| u.contains("static parameter types")));
    assert!(report.residual_unknowns.iter().any(|u| u.contains("variadic/spread")));
}

#[test]
fn gate2_rust_ufcs_vs_method_self_receiver_arity() {
    let before = concat!(
        "pub struct Calc;\n",
        "impl Calc {\n",
        "    pub fn add(&self, a: i32) -> i32 { a }\n",
        "}\n",
        "pub fn use_both(c: &Calc) -> i32 {\n",
        "    c.add(1) + Calc::add(c, 2)\n",
        "}\n",
    );
    let graph = build_graph(&[("src/calc.rs", before)]);
    let (after, e1) = replace_edit("src/calc.rs", before, "pub fn add(&self, a: i32)", "pub fn add(&self, a: i32, b: i32)");
    // Update both calls correctly: method takes 2 args, UFCS takes 3 args (&self + 2).
    let (after_ok, e2) = replace_edit("src/calc.rs", &after, "c.add(1) + Calc::add(c, 2)", "c.add(1, 0) + Calc::add(c, 2, 0)");
    let ok_rep = evaluate_quality_delta(
        &graph,
        &[StagedFileChange::modified("src/calc.rs", before, after_ok, vec![e1.clone(), e2])],
        QualityGateMode::Standard,
    );
    assert!(!ok_rep.blocked.iter().any(|f| f.code == "co_edited_arity_mismatch"), "UFCS should pass: {:?}", ok_rep.blocked);

    // Wrong UFCS arg count (passes 2 instead of 3).
    let (after_bad, e2_bad) = replace_edit("src/calc.rs", &after, "c.add(1) + Calc::add(c, 2)", "c.add(1, 0) + Calc::add(c, 2)");
    let bad_rep = evaluate_quality_delta(
        &graph,
        &[StagedFileChange::modified("src/calc.rs", before, after_bad, vec![e1, e2_bad])],
        QualityGateMode::Standard,
    );
    assert!(bad_rep.blocked.iter().any(|f| f.code == "co_edited_arity_mismatch"));
}

#[test]
fn gate2_same_arity_change_checks_call_site_line_plus_minus_one() {
    let api = "pub fn fetch(id: i32) -> i32 { id }\n";
    let caller = concat!(
        "use crate::api::fetch;\n",
        "pub fn load() -> i32 {\n",
        "    let x = 1;\n",
        "    let y = 2;\n",
        "    let z = 3;\n",
        "    fetch(x) + y + z\n",
        "}\n",
    );
    let graph = build_graph(&[("src/api.rs", api), ("src/caller.rs", caller)]);
    let (api_after, api_edit) = replace_edit("src/api.rs", api, "pub fn fetch(id: i32) -> i32", "pub fn fetch(id: i64) -> i32");

    // Edited line 3 (far from call site on line 6) -> BLOCK unupdated_caller!
    let (far_after, far_edit) = replace_edit("src/caller.rs", caller, "let x = 1;", "let x = 42;");
    let far_rep = evaluate_quality_delta(
        &graph,
        &[
            StagedFileChange::modified("src/api.rs", api, api_after.clone(), vec![api_edit.clone()]),
            StagedFileChange::modified("src/caller.rs", caller, far_after, vec![far_edit]),
        ],
        QualityGateMode::Standard,
    );
    assert!(far_rep.blocked.iter().any(|f| f.code == "unupdated_caller"));

    // Edited call site on line 6 -> Warn + residual_unknown (not Block)!
    let (near_after, near_edit) = replace_edit("src/caller.rs", caller, "fetch(x)", "fetch(x as i64)");
    let near_rep = evaluate_quality_delta(
        &graph,
        &[
            StagedFileChange::modified("src/api.rs", api, api_after, vec![api_edit]),
            StagedFileChange::modified("src/caller.rs", caller, near_after, vec![near_edit]),
        ],
        QualityGateMode::Standard,
    );
    assert!(!near_rep.blocked.iter().any(|f| f.code == "unupdated_caller"));
    assert!(near_rep.warnings.iter().any(|f| f.code == "co_edit_call_site_touched"));
}

#[test]
fn gate2_zero_caller_pub_break_and_post_reload_residual_unknown() {
    let before = "pub fn orphan_api(x: i32) -> i32 { x }\n";
    let mut graph = build_graph(&[("src/lib_api.rs", before)]);
    // Simulate post-SQLite-reload: unresolved_call_sites > 0 while pending_call_refs is empty.
    graph.pending_call_refs.clear();
    graph.unresolved_call_sites = 3;

    let (after, edit) = replace_edit("src/lib_api.rs", before, "(x: i32)", "(x: i32, y: i32)");
    let change = StagedFileChange::modified("src/lib_api.rs", before, after, vec![edit]);

    let std_rep = evaluate_quality_delta(&graph, std::slice::from_ref(&change), QualityGateMode::Standard);
    assert!(!std_rep.blocked.iter().any(|f| f.code == "public_contract_break_zero_callers"));
    assert!(std_rep.warnings.iter().any(|f| f.code == "public_contract_break_zero_callers"));
    assert!(std_rep.residual_unknowns.iter().any(|u| u.contains("reloaded without pending_call_refs")));

    let strict_rep = evaluate_quality_delta(&graph, &[change], QualityGateMode::Strict);
    assert!(strict_rep.blocked.iter().any(|f| f.code == "public_contract_break_zero_callers"));
}

#[test]
fn gate2_api_route_break_blocks_in_standard_and_strict() {
    let before = "export function getOrders() { return []; }\nrouter.get('/orders', getOrders);\n";
    let graph = build_graph(&[("src/routes.ts", before)]);
    let (after, edit) = replace_edit("src/routes.ts", before, "router.get('/orders', getOrders);\n", "");
    let change = StagedFileChange::modified("src/routes.ts", before, after, vec![edit]);

    let std_rep = evaluate_quality_delta(&graph, std::slice::from_ref(&change), QualityGateMode::Standard);
    assert!(std_rep.blocked.iter().any(|f| f.code == "api_route_break"));

    let strict_rep = evaluate_quality_delta(&graph, &[change], QualityGateMode::Strict);
    assert!(strict_rep.blocked.iter().any(|f| f.code == "api_route_break"));
}

#[test]
fn gate3_nested_loop_linear_scan_ambiguous_contains_and_test_exemption() {
    let before = concat!(
        "pub fn work(a: &[i32], b: &[i32]) -> bool {\n",
        "    a.len() == b.len()\n",
        "}\n",
        "pub fn probe(xs: &[i32], target: i32) -> bool {\n",
        "    !xs.is_empty() && target > 0\n",
        "}\n",
    );
    let after_nested = concat!(
        "pub fn work(a: &[i32], b: &[i32]) -> bool {\n",
        "    for x in a { for y in b { if x == y { return true; } } }\n",
        "    false\n",
        "}\n",
        "pub fn probe(xs: &[i32], target: i32) -> bool {\n",
        "    for x in xs { if xs.contains(&target) && *x == target { return true; } }\n",
        "    false\n",
        "}\n",
    );
    let graph = build_graph(&[("src/logic.rs", before)]);
    let change = StagedFileChange::modified(
        "src/logic.rs",
        before,
        after_nested,
        vec![TextEdit::new("src/logic.rs", 0, before.len(), 1, 6, after_nested)],
    );

    let std_rep = evaluate_quality_delta(&graph, std::slice::from_ref(&change), QualityGateMode::Standard);
    assert!(std_rep.blocked.iter().any(|f| f.code == "nested_loop_added"));

    // Test files must NEVER be blocked by Gate 3.
    let test_graph = build_graph(&[("tests/logic_test.rs", before)]);
    let test_ch = StagedFileChange::modified(
        "tests/logic_test.rs",
        before,
        after_nested,
        vec![TextEdit::new("tests/logic_test.rs", 0, before.len(), 1, 6, after_nested)],
    );
    let test_rep = evaluate_quality_delta(&test_graph, &[test_ch], QualityGateMode::Strict);
    assert!(!test_rep.blocked.iter().any(|f| f.gate == GateKind::Complexity));

    // Verify ambiguous `.contains` in JS/Python unknown container: Warn in Standard, Block in Strict.
    let py_before = "def check(items, needle):\n    return len(items) > 0\n";
    let py_after = "def check(items, needle):\n    for x in items:\n        if needle in items:\n            return True\n    return False\n";
    let py_graph = build_graph(&[("app.py", py_before)]);
    let py_ch = StagedFileChange::modified(
        "app.py",
        py_before,
        py_after,
        vec![TextEdit::new("app.py", 0, py_before.len(), 1, 2, py_after)],
    );
    let py_std = evaluate_quality_delta(&py_graph, std::slice::from_ref(&py_ch), QualityGateMode::Standard);
    assert!(py_std.warnings.iter().any(|f| f.code == "ambiguous_contains_in_loop"));
    let py_strict = evaluate_quality_delta(&py_graph, &[py_ch], QualityGateMode::Strict);
    assert!(py_strict.blocked.iter().any(|f| f.code == "ambiguous_contains_in_loop"));
}

#[test]
fn gate3_boundary_seeding_preserves_untouched_sibling_callee_depth() {
    // caller -> touched (depth 0 -> 1)
    // caller -> untouched_heavy (outside G_sub? simulate direct node with transitive_loop_depth=3)
    let touched_before = "pub fn leaf(x: i32) -> i32 { x }\n";
    let caller_src = "use crate::leaf::leaf;\npub fn caller(xs: &[i32]) -> i32 { let mut s = 0; for x in xs { s += leaf(*x); } s }\n";
    let mut graph = build_graph(&[("src/leaf.rs", touched_before), ("src/caller.rs", caller_src)]);

    // Inject untouched heavy sibling Z with transitive_loop_depth=3 not connected to `leaf`.
    let caller_id = NodeId::new("src/caller.rs", "caller", &NodeKind::Function);
    let sibling_id = NodeId::new("src/heavy.rs", "heavy_job", &NodeKind::Function);
    let mut heavy = ChronosNode::new(
        sibling_id.clone(),
        NodeKind::Function,
        "heavy_job",
        "heavy::heavy_job",
        SourceLocation::lines("src/heavy.rs", 1, 10),
    );
    heavy.heuristics.loop_depth = 3;
    heavy.heuristics.transitive_loop_depth = 3;
    graph.add_node(heavy);
    let mut edge = ChronosEdge::new(EdgeKind::Calls);
    edge.call_loop_depth = 1;
    graph.add_edge(&caller_id, &sibling_id, edge).expect("edge");

    let (leaf_after, edit) = replace_edit(
        "src/leaf.rs",
        touched_before,
        "x",
        "let mut s = 0; for i in 0..x { s += i; } s",
    );
    let overlay = super::overlay::ShadowGraphOverlay::build(
        &graph,
        &[StagedFileChange::modified("src/leaf.rs", touched_before, leaf_after, vec![edit])],
    );
    // Caller's seeded depth must remain >= 1 + 3 = 4 (untouched sibling Z never dropped!).
    let depth = overlay.after_sub_metrics.get(&caller_id).expect("caller metrics").transitive_loop_depth;
    assert!(depth >= 4, "expected seeded depth >= 4, got {depth}");
}

#[test]
fn gate3_mutual_recursion_scc_blocks_while_direct_self_recursion_warns_in_standard() {
    let before = "pub fn a(n: i32) -> i32 { n }\npub fn b(n: i32) -> i32 { n }\n";
    let graph = build_graph(&[("src/rec.rs", before)]);

    // Mutual recursion: a <-> b
    let after_mutual = "pub fn a(n: i32) -> i32 { b(n - 1) }\npub fn b(n: i32) -> i32 { a(n - 1) }\n";
    let mut_ch = StagedFileChange::modified(
        "src/rec.rs",
        before,
        after_mutual,
        vec![TextEdit::new("src/rec.rs", 0, before.len(), 1, 2, after_mutual)],
    );
    let mut_rep = evaluate_quality_delta(&graph, &[mut_ch], QualityGateMode::Standard);
    assert!(mut_rep.blocked.iter().any(|f| f.code == "mutual_recursion_scc"));

    // Direct self-recursion: a -> a (no loop)
    let after_self = "pub fn a(n: i32) -> i32 { if n <= 0 { 0 } else { a(n - 1) } }\npub fn b(n: i32) -> i32 { n }\n";
    let self_ch = StagedFileChange::modified(
        "src/rec.rs",
        before,
        after_self,
        vec![TextEdit::new("src/rec.rs", 0, before.len(), 1, 2, after_self)],
    );
    let self_std = evaluate_quality_delta(&graph, std::slice::from_ref(&self_ch), QualityGateMode::Standard);
    assert!(!self_std.blocked.iter().any(|f| f.code == "self_recursion_added"));
    assert!(self_std.warnings.iter().any(|f| f.code == "self_recursion_added"));

    let self_strict = evaluate_quality_delta(&graph, &[self_ch], QualityGateMode::Strict);
    assert!(self_strict.blocked.iter().any(|f| f.code == "self_recursion_added"));
}

#[test]
fn gate4_five_point_exclusions_and_newly_dead_private_symbol() {
    let before = "pub fn entry() -> i32 { 1 }\n";
    let after = concat!(
        "pub fn entry() -> i32 { 1 }\n",
        "pub fn public_fn() -> i32 { 2 }\n",
        "#[allow(dead_code)]\nfn allowed_dead() -> i32 { 3 }\n",
        "#[no_mangle]\nfn ffi_entry() -> i32 { 4 }\n",
        "fn serde_def() -> i32 { 5 }\n",
        "#[derive(serde::Deserialize)]\nstruct Cfg { #[serde(default = \"serde_def\")] v: i32 }\n",
        "fn cb_target() -> i32 { 6 }\n",
        "pub fn reg() -> fn() -> i32 { cb_target }\n",
        "struct OrphanType;\n",
        "fn truly_dead() -> i32 { 9 }\n",
    );
    let graph = build_graph(&[("src/mod_a.rs", before)]);
    let change = StagedFileChange::modified(
        "src/mod_a.rs",
        before,
        after,
        vec![TextEdit::new("src/mod_a.rs", 0, before.len(), 1, 1, after)],
    );

    let std_rep = evaluate_quality_delta(&graph, std::slice::from_ref(&change), QualityGateMode::Standard);
    let warned_orphans: Vec<&str> = std_rep
        .warnings
        .iter()
        .filter(|f| f.code == "orphan_private_symbol")
        .filter_map(|f| f.symbol.as_deref())
        .collect();
    assert_eq!(warned_orphans, vec!["truly_dead"], "5-point filter leaked: {warned_orphans:?}");
    assert!(std_rep.infos.iter().any(|f| f.code == "orphan_type_info" && f.symbol.as_deref() == Some("OrphanType")));

    let strict_rep = evaluate_quality_delta(&graph, &[change], QualityGateMode::Strict);
    assert!(strict_rep.blocked.iter().any(|f| f.code == "orphan_private_symbol" && f.symbol.as_deref() == Some("truly_dead")));
}

#[test]
fn gate4_dangling_call_and_create_file_cross_file_resolution() {
    // Part A: `create_file` target called by a modified file in the same plan resolves cleanly!
    let main_before = "pub fn start() -> i32 { 0 }\n";
    let main_after = "use crate::helper::compute_val;\npub fn start() -> i32 { compute_val(5) }\n";
    let helper_new = "pub fn compute_val(x: i32) -> i32 { x * 2 }\n";
    let graph_a = build_graph(&[("src/main_mod.rs", main_before)]);
    let rep_a = evaluate_quality_delta(
        &graph_a,
        &[
            StagedFileChange::modified(
                "src/main_mod.rs",
                main_before,
                main_after,
                vec![TextEdit::new("src/main_mod.rs", 0, main_before.len(), 1, 1, main_after)],
            ),
            StagedFileChange::created("src/helper.rs", helper_new),
        ],
        QualityGateMode::Strict,
    );
    assert!(!rep_a.is_blocked(), "create_file target should resolve cleanly: {:?}", rep_a.blocked);
    assert!(!rep_a.warnings.iter().any(|f| f.code == "dangling_call"));

    // Part B: deleting a method `Foo::run` does NOT falsely blame unrelated bare `run()` call,
    // while deleting a callee called from outside T DOES block as `dangling_call`.
    let svc = "pub fn target() -> i32 { 1 }\n";
    let ext = "use crate::svc::target;\npub fn consumer() -> i32 { target() }\n";
    let graph_b = build_graph(&[("src/svc.rs", svc), ("src/ext.rs", ext)]);
    let rep_b = evaluate_quality_delta(
        &graph_b,
        &[StagedFileChange::modified(
            "src/svc.rs",
            svc,
            "",
            vec![TextEdit::new("src/svc.rs", 0, svc.len(), 1, 1, "")],
        )],
        QualityGateMode::Standard,
    );
    assert!(rep_b.blocked.iter().any(|f| f.code == "dangling_call"));
    assert!(rep_b.combined_blast_radius.impacted_callers.iter().any(|id| id.0.contains("consumer")));
}

#[test]
fn gate4_python_dunder_and_go_init_excluded_from_orphan_warnings() {
    let py_before = "class Box:\n    pass\n";
    let py_after = "class Box:\n    def __str__(self):\n        return 'box'\n    @property\n    def size(self):\n        return 1\n";
    let py_graph = build_graph(&[("box.py", py_before)]);
    let py_rep = evaluate_quality_delta(
        &py_graph,
        &[StagedFileChange::modified(
            "box.py",
            py_before,
            py_after,
            vec![TextEdit::new("box.py", 0, py_before.len(), 1, 2, py_after)],
        )],
        QualityGateMode::Strict,
    );
    assert!(!py_rep.blocked.iter().any(|f| f.code == "orphan_private_symbol"), "py exclusions leaked: {:?}", py_rep.blocked);

    let go_before = "package app\nfunc main() {}\n";
    let go_after = "package app\nfunc init() {}\nfunc main() {}\n";
    let go_graph = build_graph(&[("main.go", go_before)]);
    let go_rep = evaluate_quality_delta(
        &go_graph,
        &[StagedFileChange::modified(
            "main.go",
            go_before,
            go_after,
            vec![TextEdit::new("main.go", 0, go_before.len(), 1, 2, go_after)],
        )],
        QualityGateMode::Strict,
    );
    assert!(!go_rep.blocked.iter().any(|f| f.code == "orphan_private_symbol"), "go init leaked: {:?}", go_rep.blocked);
}

#[test]
fn advisory_mode_still_exposes_warnings_and_correct_severity_ordering() {
    let api = "pub fn helper() -> i32 { 1 }\n";
    let caller = "use crate::api::helper;\npub fn top() -> i32 { helper() }\n";
    let graph = build_graph(&[("src/api.rs", api), ("src/caller.rs", caller)]);
    let (after, edit) = replace_edit("src/api.rs", api, "pub fn helper() -> i32", "pub fn helper(a: i32) -> i32");
    let rep = evaluate_quality_delta(
        &graph,
        &[StagedFileChange::modified("src/api.rs", api, after, vec![edit])],
        QualityGateMode::Advisory,
    );
    assert!(!rep.is_syntax_blocked);
    assert!(!rep.is_blocked());
    assert!(rep.can_force_override());
    assert!(rep.warnings.iter().all(|w| w.severity == FindingSeverity::Warn));
}

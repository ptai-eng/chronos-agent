//! Unit tests for `chronos-core::verify` (`git_scope`, `selector`, `runner`, status engine).

use super::*;
use crate::graph::schema::{
    ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, NodeId, NodeKind, SourceLocation,
};
use std::process::Command as StdCommand;
use tempfile::TempDir;

fn init_git_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    let run = |args: &[&str]| {
        let out = StdCommand::new("git")
            .args(args)
            .current_dir(dir.path())
            .output()
            .expect("git exec");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init"]);
    run(&["config", "user.email", "verify-test@example.com"]);
    run(&["config", "user.name", "Verify Test"]);
    dir
}

#[test]
fn test_git_ref_and_range_injection_rejection() {
    for bad in [
        "",
        "   ",
        "--output=/tmp/pwn",
        "-p",
        "HEAD --stat",
        "HEAD\n--stat",
        "HEAD\tmain",
        "HEAD\0main",
        "main..HEAD",
        "HEAD:src/main.rs",
    ] {
        assert!(validate_git_ref(bad).is_err(), "expected reject for {bad:?}");
    }

    assert!(parse_range("--evil...HEAD").is_err());
    assert!(parse_range("main...--evil").is_err());
    assert!(parse_range("--evil..HEAD").is_err());
    assert!(parse_range("main..--evil").is_err());
    assert!(parse_range("main...HEAD --exec=id").is_err());
    assert!(parse_range("main\0...HEAD").is_err());
    assert!(parse_range("a....b").is_err());
    assert!(parse_range("main...").is_err());
    assert!(parse_range("...HEAD").is_err());

    assert!(validate_git_rel_path("../secret").is_err());
    assert!(validate_git_rel_path("/etc/passwd").is_err());
    assert!(validate_git_rel_path("-rf").is_err());
    assert!(validate_git_rel_path("src/a\0b.rs").is_err());
    assert!(validate_git_rel_path("C:\\Windows\\win.ini").is_err());

    let (b, h, two_dot) = parse_range("origin/main...HEAD~1").expect("valid 3-dot");
    assert_eq!((b.as_str(), h.as_str(), two_dot), ("origin/main", "HEAD~1", false));
    let (b2, h2, two_dot2) = parse_range("v1.0..v2.0").expect("valid 2-dot");
    assert_eq!((b2.as_str(), h2.as_str(), two_dot2), ("v1.0", "v2.0", true));
}

#[test]
fn test_parse_diff_spaces_b_slash_c_quoted_and_zero_hunk_rename() {
    let diff = "\
diff --git a/dir b/file.rs b/dir b/file.rs
--- a/dir b/file.rs\t
+++ b/dir b/file.rs\t
@@ -1,2 +1,3 @@
 fn a() {}
+fn b() {}
diff --git \"a/tab\\tname\\\"q.rs\" \"b/tab\\tname\\\"q.rs\"
--- \"a/tab\\tname\\\"q.rs\"\t
+++ \"b/tab\\tname\\\"q.rs\"\t
@@ -1,1 +1,2 @@
 let x = 1;
+let y = 2;
diff --git a/src/old name.rs b/src/new name.rs
similarity index 100%
rename from src/old name.rs
rename to src/new name.rs
diff --git \"a/src/caf\\303\\251.rs\" \"b/src/caf\\303\\251.rs\"
similarity index 100%
rename from \"src/caf\\303\\251.rs\"
rename to \"src/caf\\303\\251.rs\"
";
    let files = parse_unified_diff_files(diff);
    assert_eq!(files.len(), 4);

    assert_eq!(files[0].old_path.as_deref(), Some("dir b/file.rs"));
    assert_eq!(files[0].new_path.as_deref(), Some("dir b/file.rs"));
    assert_eq!(files[0].added_lines, vec![2]);

    assert_eq!(files[1].new_path.as_deref(), Some("tab\tname\"q.rs"));
    assert_eq!(files[1].added_lines, vec![2]);

    assert!(files[2].is_rename);
    assert_eq!(files[2].old_path.as_deref(), Some("src/old name.rs"));
    assert_eq!(files[2].new_path.as_deref(), Some("src/new name.rs"));
    assert!(files[2].hunks.is_empty());
    assert!(files[2].touches_line_range(10, 20));

    assert!(files[3].is_rename);
    assert_eq!(files[3].new_path.as_deref(), Some("src/café.rs"));
}

#[test]
fn test_unborn_head_reports_untracked_source_files() {
    let repo = init_git_repo();
    std::fs::write(repo.path().join("lib.rs"), "pub fn hi() {}\n").expect("write");
    let res = collect_git_scope(repo.path(), &GitScope::Unstaged).expect("unstaged");
    assert!(res.unborn_head);
    assert!(res.untracked_files.contains(&"lib.rs".to_string()));
    assert!(res.files.iter().any(|f| f.primary_rel_path() == Some("lib.rs") && f.is_untracked));
    assert!(res.residual_unknowns.iter().any(|u| u.to_lowercase().contains("unborn")));
}

#[test]
fn test_shallow_clone_commit_head_emits_warning_instead_of_empty_tree_diff() {
    let upstream = init_git_repo();
    std::fs::write(upstream.path().join("a.rs"), "pub fn one() {}\n").expect("write a");
    let run_u = |args: &[&str]| {
        let out = StdCommand::new("git")
            .args(args)
            .current_dir(upstream.path())
            .output()
            .expect("git");
        assert!(out.status.success());
    };
    run_u(&["add", "."]);
    run_u(&["commit", "-m", "first"]);
    std::fs::write(upstream.path().join("b.rs"), "pub fn two() {}\n").expect("write b");
    run_u(&["add", "."]);
    run_u(&["commit", "-m", "second"]);

    let shallow_parent = TempDir::new().expect("parent");
    let shallow_dir = shallow_parent.path().join("clone");
    let url_path = upstream.path().to_string_lossy().replace('\\', "/");
    let file_url = if url_path.starts_with('/') {
        format!("file://{url_path}")
    } else {
        format!("file:///{url_path}")
    };
    let clone = StdCommand::new("git")
        .args(["clone", "--depth", "1", &file_url, &shallow_dir.to_string_lossy()])
        .output()
        .expect("clone");
    assert!(clone.status.success(), "{}", String::from_utf8_lossy(&clone.stderr));

    let res = collect_git_scope(&shallow_dir, &GitScope::Commit("HEAD".to_string()))
        .expect("commit HEAD");
    assert!(res.is_shallow);
    assert!(res.files.is_empty(), "must not silently diff EMPTY_TREE_SHA..HEAD");
    assert!(res.residual_unknowns.iter().any(|u| u.to_lowercase().contains("shallow")));
}

#[test]
fn test_selector_tier1_is_uncapped_above_eight_tests() {
    let mut graph = ChronosGraph::new();
    let fn_id = NodeId::new("src/core.rs", "compute", &NodeKind::Function);
    graph.add_node(ChronosNode::new(
        fn_id.clone(),
        NodeKind::Function,
        "compute",
        "core::compute",
        SourceLocation::lines("src/core.rs", 1, 20),
    ));

    for i in 0..12 {
        let name = format!("test_case_{i}");
        let tid = NodeId::new("tests/core_test.rs", &name, &NodeKind::TestCase);
        graph.add_node(ChronosNode::new(
            tid.clone(),
            NodeKind::TestCase,
            &name,
            format!("core_test::{name}"),
            SourceLocation::lines("tests/core_test.rs", i + 1, i + 2),
        ));
        graph.add_edge(&tid, &fn_id, ChronosEdge::new(EdgeKind::Calls)).expect("edge");
    }

    let sym = ChangedSymbolRef {
        node_id: fn_id,
        name: "compute".to_string(),
        qualified_name: "core::compute".to_string(),
        file: "src/core.rs".to_string(),
        start_line: 1,
        end_line: 20,
        kind: NodeKind::Function,
    };
    let plan = select_tests_for_symbols(&graph, &[sym], None);
    assert_eq!(plan.selected_tests.len(), 12, "Tier 1 must not truncate at 8");
    assert!(plan.selected_tests.iter().all(|t| t.tier == SelectionTier::GraphTraced));
    assert!(!plan.truncated);
}

#[test]
fn test_selector_fallback_tiers_inline_stem_cochange_and_unverified() {
    let mut graph = ChronosGraph::new();
    let inline_fn = NodeId::new("src/alpha.rs", "do_alpha", &NodeKind::Function);
    let inline_test = NodeId::new("src/alpha.rs", "test_alpha", &NodeKind::TestCase);
    graph.add_node(ChronosNode::new(inline_fn.clone(), NodeKind::Function, "do_alpha", "alpha::do_alpha", SourceLocation::lines("src/alpha.rs", 1, 5)));
    graph.add_node(ChronosNode::new(inline_test, NodeKind::TestCase, "test_alpha", "alpha::test_alpha", SourceLocation::lines("src/alpha.rs", 10, 15)));

    let stem_fn = NodeId::new("src/billing_engine.rs", "run_once", &NodeKind::Function);
    let stem_test = NodeId::new("tests/billing_engine_test.rs", "checks_invoice", &NodeKind::TestCase);
    graph.add_node(ChronosNode::new(stem_fn.clone(), NodeKind::Function, "run_once", "billing_engine::run_once", SourceLocation::lines("src/billing_engine.rs", 1, 5)));
    graph.add_node(ChronosNode::new(stem_test, NodeKind::TestCase, "checks_invoice", "billing_engine_test::checks_invoice", SourceLocation::lines("tests/billing_engine_test.rs", 1, 5)));

    let co_file = NodeId::new("src/ledger.rs", "src/ledger.rs", &NodeKind::File);
    let co_test_file = NodeId::new("tests/settlement_check.rs", "tests/settlement_check.rs", &NodeKind::File);
    let co_fn = NodeId::new("src/ledger.rs", "post_entry", &NodeKind::Function);
    let co_test = NodeId::new("tests/settlement_check.rs", "test_settles", &NodeKind::TestCase);
    graph.add_node(ChronosNode::new(co_file.clone(), NodeKind::File, "ledger.rs", "src/ledger.rs", SourceLocation::lines("src/ledger.rs", 1, 1)));
    graph.add_node(ChronosNode::new(co_test_file.clone(), NodeKind::File, "settlement_check.rs", "tests/settlement_check.rs", SourceLocation::lines("tests/settlement_check.rs", 1, 1)));
    graph.add_node(ChronosNode::new(co_fn.clone(), NodeKind::Function, "post_entry", "ledger::post_entry", SourceLocation::lines("src/ledger.rs", 2, 6)));
    graph.add_node(ChronosNode::new(co_test, NodeKind::TestCase, "test_settles", "settlement_check::test_settles", SourceLocation::lines("tests/settlement_check.rs", 2, 6)));
    let mut co_edge = ChronosEdge::new(EdgeKind::CoChangesWith);
    co_edge.call_site_line = Some(75);
    graph.add_edge(&co_file, &co_test_file, co_edge).expect("co edge");

    let ghost_fn = NodeId::new("src/orphan.rs", "lonely", &NodeKind::Function);
    graph.add_node(ChronosNode::new(ghost_fn.clone(), NodeKind::Function, "lonely", "orphan::lonely", SourceLocation::lines("src/orphan.rs", 1, 4)));

    let mk = |id: NodeId, name: &str, file: &str| ChangedSymbolRef {
        node_id: id,
        name: name.to_string(),
        qualified_name: name.to_string(),
        file: file.to_string(),
        start_line: 1,
        end_line: 6,
        kind: NodeKind::Function,
    };
    let plan = select_tests_for_symbols(
        &graph,
        &[
            mk(inline_fn, "do_alpha", "src/alpha.rs"),
            mk(stem_fn, "run_once", "src/billing_engine.rs"),
            mk(co_fn, "post_entry", "src/ledger.rs"),
            mk(ghost_fn, "lonely", "src/orphan.rs"),
        ],
        None,
    );

    assert!(plan.selected_tests.iter().any(|t| t.tier == SelectionTier::InlineTest && t.test_name == "test_alpha"));
    assert!(plan.selected_tests.iter().any(|t| t.tier == SelectionTier::FilenameFallback && t.test_name == "checks_invoice"));
    assert!(plan.selected_tests.iter().any(|t| t.tier == SelectionTier::CoChangeFallback && t.test_name == "test_settles"));
    assert_eq!(plan.unverified_symbols.len(), 1);
    assert_eq!(plan.unverified_symbols[0].name, "lonely");
}

#[test]
fn test_runner_zero_test_guards_python_node_and_js_escaping() {
    let rust_zero = parse_test_counts(
        "rust",
        "running 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 5 filtered out",
        "",
    );
    assert_eq!(rust_zero.executed, 0);
    assert!(rust_zero.zero_tests_explicit);

    let py_zero = parse_test_counts("python", "collected 0 items\nno tests ran in 0.01s", "");
    assert_eq!(py_zero.executed, 0);
    assert!(py_zero.zero_tests_explicit);

    let go_zero = parse_test_counts("go", "?   pkg/foo\t[no tests to run]", "");
    assert_eq!(go_zero.executed, 0);
    assert!(go_zero.zero_tests_explicit);

    let node_id = translate_python_test_node("tests/test_orders.py", "TestOrder.test_discount")
        .expect("python node id");
    assert_eq!(node_id, "tests/test_orders.py::TestOrder::test_discount");
    assert!(translate_python_test_node("tests/test_orders.py", "-k evil").is_err());

    let pat = escape_js_test_pattern(&[
        "it(should apply $10.00 (vip) discount + tax)".to_string(),
        "test(handles spaces & [brackets])".to_string(),
    ])
    .expect("escape pattern");
    assert!(pat.contains(r"\$10\.00 \(vip\) discount \+ tax"));
    assert_eq!(
        pat,
        format!(
            "(?:{}|{})",
            regex::escape("should apply $10.00 (vip) discount + tax"),
            regex::escape("handles spaces & [brackets]")
        )
    );
    assert!(validate_js_test_name("-flag").is_err());
    assert!(validate_js_test_name("bad\nline").is_err());
    assert!(validate_js_test_name("a\0b").is_err());
    assert!(validate_rust_package_name("chronos-core").is_ok());
    assert!(validate_rust_package_name("-bad").is_err());
    assert!(validate_rust_package_name("pkg;id").is_err());

    let (cut, did_cut) = utf8_safe_truncate_bytes("café".as_bytes(), 4);
    assert!(did_cut);
    assert_eq!(cut, "caf");
}

#[test]
fn test_all_five_verify_statuses_exit_codes_and_provenance() {
    assert_eq!(evaluate_verify_status(&StatusInputs::default()), VerifyStatus::NoChanges);
    assert_eq!(VerifyStatus::NoChanges.exit_code(true), 0);

    let failed = StatusInputs {
        changed_files_count: 1,
        changed_symbols_count: 1,
        executed_tests: 3,
        failed_tests: 1,
        ..Default::default()
    };
    assert_eq!(evaluate_verify_status(&failed), VerifyStatus::Failed);
    assert_eq!(VerifyStatus::Failed.exit_code(false), 1);

    let unverified = StatusInputs {
        changed_files_count: 1,
        changed_symbols_count: 1,
        executed_tests: 0,
        ..Default::default()
    };
    assert_eq!(evaluate_verify_status(&unverified), VerifyStatus::Unverified);
    assert_eq!(VerifyStatus::Unverified.exit_code(false), 0);
    assert_eq!(VerifyStatus::Unverified.exit_code(true), 2);

    let partial = StatusInputs {
        changed_files_count: 1,
        changed_symbols_count: 1,
        executed_tests: 2,
        unresolved_calls: 1,
        ..Default::default()
    };
    assert_eq!(evaluate_verify_status(&partial), VerifyStatus::PartialCoverage);
    assert_eq!(VerifyStatus::PartialCoverage.exit_code(false), 0);
    assert_eq!(VerifyStatus::PartialCoverage.exit_code(true), 2);

    // Strictly passed even without telemetry hydration when unresolved_calls == 0 & Tier-1 complete
    let passed = StatusInputs {
        changed_files_count: 1,
        changed_symbols_count: 1,
        executed_tests: 2,
        ..Default::default()
    };
    assert_eq!(evaluate_verify_status(&passed), VerifyStatus::Passed);
    assert_eq!(VerifyStatus::Passed.exit_code(true), 0);

    let graph = ChronosGraph::new();
    let empty_diff = GitScopeResult::default();
    let ws = TempDir::new().expect("ws");
    let report = build_verify_report_dry_run(ws.path(), &graph, &empty_diff, &VerifyConfig::default());
    let json = serde_json::to_value(&report).expect("json");
    assert_eq!(json["_meta"]["provenance"]["untrusted_content"], serde_json::json!(true));
    assert_eq!(json["_meta"]["provenance"]["source"], serde_json::json!("chronos-verify"));
    assert_eq!(report.status, VerifyStatus::NoChanges);
}

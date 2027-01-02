use std::path::PathBuf;

use crate::ast::ts_parser::ImportRef;
use crate::graph::schema::{
    ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, FileCoverageRecord,
    NodeCoverageSnapshot, NodeId, NodeKind, SourceLocation,
};
use crate::graph::store::compute_file_xxhash64;
use crate::quality_gate::{evaluate_quality_delta, GateKind, QualityGateMode, StagedFileChange};

use super::*;

fn add_file(g: &mut ChronosGraph, rel: &str, end_line: usize) -> NodeId {
    let id = NodeId::file(rel);
    g.add_node(ChronosNode::new(
        id.clone(),
        NodeKind::File,
        rel,
        rel,
        SourceLocation::lines(rel, 1, end_line),
    ));
    id
}

fn add_fn(g: &mut ChronosGraph, rel: &str, name: &str, line: usize) -> NodeId {
    let id = NodeId::new(rel, name, &NodeKind::Function);
    g.add_node(ChronosNode::new(
        id.clone(),
        NodeKind::Function,
        name,
        name,
        SourceLocation::lines(rel, line, line + 5),
    ));
    id
}

#[test]
fn config_missing_default_is_noop_and_missing_explicit_fails() {
    let dir = tempfile::tempdir().unwrap();
    let default_loaded = load_policy(dir.path(), None).unwrap();
    assert!(!default_loaded.policy_loaded);
    assert!(default_loaded.compiled.is_none());

    let explicit_err = load_policy(dir.path(), Some(Path::new("missing.toml")));
    assert!(explicit_err.is_err());
}

#[test]
fn config_rejects_unknown_fields_bad_schema_xor_refs_dups_and_caps() {
    // Unknown field
    assert!(parse_and_compile_toml("schema_version = 1\nbogus = true\n").is_err());
    // Wrong schema version
    assert!(parse_and_compile_toml("schema_version = 2\n").is_err());
    // Both allow_deps and deny_deps
    let both = r#"
schema_version = 1
[layers.a]
paths = ["src/a/**"]
allow_deps = []
deny_deps = []
"#;
    assert!(parse_and_compile_toml(both).is_err());
    // Unknown layer ref
    let bad_ref = r#"
schema_version = 1
[layers.a]
paths = ["src/a/**"]
allow_deps = ["ghost"]
"#;
    assert!(parse_and_compile_toml(bad_ref).is_err());
    // Duplicate forbidden_imports id
    let dup_id = r#"
schema_version = 1
[[forbidden_imports]]
id = "x"
from = ["src/**"]
deny = ["fs"]
[[forbidden_imports]]
id = "x"
from = ["src/**"]
deny = ["os"]
"#;
    assert!(parse_and_compile_toml(dup_id).is_err());
    // Overlap with equal priority fails; distinct priority succeeds
    let overlap_tie = r#"
schema_version = 1
[layers.core]
paths = ["src/**"]
[layers.api]
paths = ["src/api/**"]
"#;
    assert!(parse_and_compile_toml(overlap_tie).is_err());

    let overlap_same_prio = r#"
schema_version = 1
[layers.core]
paths = ["src/**"]
priority = 5
[layers.api]
paths = ["src/api/**"]
priority = 5
"#;
    assert!(parse_and_compile_toml(overlap_same_prio).is_err());

    let overlap_ok = r#"
schema_version = 1
[layers.core]
paths = ["src/**"]
priority = 1
[layers.api]
paths = ["src/api/**"]
priority = 10
allow_deps = ["core"]
"#;
    let compiled = parse_and_compile_toml(overlap_ok).unwrap();
    assert_eq!(compiled.resolve_layer("src/api/auth.ts").unwrap().unwrap().name, "api");
    assert_eq!(compiled.resolve_layer("src/util.ts").unwrap().unwrap().name, "core");

    // Layers cap (> 64)
    let mut too_many_layers = String::from("schema_version = 1\n");
    for i in 0..=MAX_LAYERS {
        too_many_layers.push_str(&format!("[layers.l{i}]\npaths = [\"src/l{i}/**\"]\n"));
    }
    assert!(parse_and_compile_toml(&too_many_layers).is_err());

    // Forbidden imports cap (> 128)
    let mut too_many_fi = String::from("schema_version = 1\n");
    for i in 0..=MAX_FORBIDDEN_IMPORTS {
        too_many_fi.push_str(&format!(
            "[[forbidden_imports]]\nid = \"f{i}\"\nfrom = [\"src/**\"]\ndeny = [\"pkg{i}\"]\n"
        ));
    }
    assert!(parse_and_compile_toml(&too_many_fi).is_err());

    // Threshold overrides cap (> 64)
    let mut too_many_ov = String::from("schema_version = 1\n");
    for i in 0..=MAX_THRESHOLD_OVERRIDES {
        too_many_ov.push_str(&format!(
            "[[thresholds.overrides]]\npaths = [\"src/o{i}/**\"]\nmax_cyclomatic = 10\n"
        ));
    }
    assert!(parse_and_compile_toml(&too_many_ov).is_err());

    // Invalid coverage pct
    assert!(parse_and_compile_toml("schema_version = 1\n[thresholds]\nmin_line_coverage_pct = 101.0\n").is_err());
}

#[test]
fn config_security_rejects_escape_and_oversized_file() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let evil = outside.path().join("evil.toml");
    std::fs::write(&evil, "schema_version = 1\n").unwrap();
    assert!(load_policy(dir.path(), Some(&evil)).is_err());

    let big = dir.path().join("chronos.toml");
    let mut text = String::from("schema_version = 1\n# ");
    text.push_str(&"a".repeat(MAX_POLICY_BYTES as usize));
    std::fs::write(&big, text).unwrap();
    assert!(load_policy(dir.path(), None).is_err());
}

#[cfg(unix)]
#[test]
fn config_security_rejects_symlink_config() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.toml");
    let link = dir.path().join("chronos.toml");
    std::fs::write(&real, "schema_version = 1\n").unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(load_policy(dir.path(), None).is_err());
}

#[test]
fn evaluator_layer_boundaries_imports_calls_scip_and_transitive_bfs() {
    let toml = r#"
schema_version = 1
[layers.ui]
paths = ["src/ui/**"]
allow_deps = ["service"]
allow_unlayered = false
transitive = true

[layers.service]
paths = ["src/service/**"]
allow_deps = ["repo"]

[layers.repo]
paths = ["src/repo/**"]
allow_deps = []
"#;
    let compiled = parse_and_compile_toml(toml).unwrap();
    let policy = LoadedPolicy {
        policy_loaded: true,
        path: None,
        compiled: Some(compiled),
    };

    let mut g = ChronosGraph::new();
    let ui_f = add_file(&mut g, "src/ui/page.ts", 20);
    let svc_f = add_file(&mut g, "src/service/order.ts", 20);
    let repo_f = add_file(&mut g, "src/repo/db.ts", 20);
    let helper_f = add_file(&mut g, "src/misc/helper.ts", 20);
    let ui_fn = add_fn(&mut g, "src/ui/page.ts", "render", 5);
    let repo_fn = add_fn(&mut g, "src/repo/db.ts", "query", 5);

    // Allowed direct import ui -> service, then service -> repo (transitive violation for ui!)
    let mut e1 = ChronosEdge::new(EdgeKind::Imports);
    e1.call_site_line = Some(1);
    g.add_edge(&ui_f, &svc_f, e1).unwrap();

    let mut e2 = ChronosEdge::new(EdgeKind::Imports);
    e2.call_site_line = Some(2);
    g.add_edge(&svc_f, &repo_f, e2).unwrap();

    // Direct SCIP call violation ui -> repo
    let mut e3 = ChronosEdge::new(EdgeKind::Calls);
    e3.call_site_line = Some(8);
    e3.provenance = EdgeProvenance::Scip;
    g.add_edge(&ui_fn, &repo_fn, e3).unwrap();

    // Direct unlayered import ui -> misc (blocked because allow_unlayered defaults false)
    let mut e4 = ChronosEdge::new(EdgeKind::Imports);
    e4.call_site_line = Some(3);
    g.add_edge(&ui_f, &helper_f, e4).unwrap();

    let rep = evaluate_policy(&g, &policy).unwrap();
    let layer_viols: Vec<&PolicyViolation> = rep
        .violations
        .iter()
        .filter(|v| v.sarif_rule_id == "CHRONOS007")
        .collect();
    assert!(layer_viols.iter().any(|v| {
        v.edge_path.as_ref().is_some_and(|p| {
            p.edge_kind == "CALLS"
                && p.provenance.as_deref() == Some("scip")
                && p.from_symbol.as_deref() == Some("render")
                && p.to_symbol.as_deref() == Some("query")
                && p.from_layer.as_deref() == Some("ui")
                && p.to_layer.as_deref() == Some("repo")
        })
    }));
    assert!(layer_viols.iter().any(|v| {
        v.edge_path
            .as_ref()
            .is_some_and(|p| p.edge_kind == "IMPORTS" && p.to_layer.is_none())
    }));

    // Without the direct SCIP call ui -> repo, transitive BFS ui -> service -> repo MUST fire!
    let mut g_trans = ChronosGraph::new();
    let ui_f2 = add_file(&mut g_trans, "src/ui/page.ts", 20);
    let svc_f2 = add_file(&mut g_trans, "src/service/order.ts", 20);
    let repo_f2 = add_file(&mut g_trans, "src/repo/db.ts", 20);
    let mut t1 = ChronosEdge::new(EdgeKind::Imports);
    t1.call_site_line = Some(1);
    g_trans.add_edge(&ui_f2, &svc_f2, t1).unwrap();
    let mut t2 = ChronosEdge::new(EdgeKind::Imports);
    t2.call_site_line = Some(2);
    g_trans.add_edge(&svc_f2, &repo_f2, t2).unwrap();

    let trep = evaluate_policy(&g_trans, &policy).unwrap();
    assert_eq!(trep.violations.len(), 1);
    let path = trep.violations[0].edge_path.as_ref().unwrap();
    assert_eq!(
        path.path_hops,
        vec![
            "src/ui/page.ts".to_string(),
            "src/service/order.ts".to_string(),
            "src/repo/db.ts".to_string()
        ]
    );
}

#[test]
fn evaluator_forbidden_imports_raw_and_resolved_with_allow_carveout() {
    let toml = r#"
schema_version = 1
[[forbidden_imports]]
id = "no-fs-or-db"
from = ["src/ui/**"]
deny = ["std::fs", "std::fs::*", "src/db/**"]
allow = ["std::fs::File", "src/db/types.ts"]
"#;
    let compiled = parse_and_compile_toml(toml).unwrap();
    let policy = LoadedPolicy {
        policy_loaded: true,
        path: None,
        compiled: Some(compiled),
    };

    let mut g = ChronosGraph::new();
    let ui_f = add_file(&mut g, "src/ui/app.ts", 20);
    let db_types = add_file(&mut g, "src/db/types.ts", 20);
    let db_pool = add_file(&mut g, "src/db/pool.ts", 20);

    let mut ok_edge = ChronosEdge::new(EdgeKind::Imports);
    ok_edge.call_site_line = Some(1);
    g.add_edge(&ui_f, &db_types, ok_edge).unwrap();

    let mut bad_edge = ChronosEdge::new(EdgeKind::Imports);
    bad_edge.call_site_line = Some(2);
    g.add_edge(&ui_f, &db_pool, bad_edge).unwrap();

    g.file_imports.insert(
        "src/ui/app.ts".to_string(),
        vec![
            ImportRef {
                from_file: PathBuf::from("src/ui/app.ts"),
                imported_names: vec!["File".to_string()],
                source_module: "std::fs".to_string(),
                line: 3,
            },
            ImportRef {
                from_file: PathBuf::from("src/ui/app.ts"),
                imported_names: vec!["read_to_string".to_string()],
                source_module: "std::fs".to_string(),
                line: 4,
            },
        ],
    );

    let rep = evaluate_policy(&g, &policy).unwrap();
    assert_eq!(rep.violations.len(), 2, "unexpected: {:?}", rep.violations);
    assert!(rep.violations.iter().any(|v| {
        v.sarif_rule_id == "CHRONOS008"
            && v.edge_path
                .as_ref()
                .is_some_and(|p| p.edge_kind == "IMPORTS" && p.to_file.as_deref() == Some("src/db/pool.ts"))
    }));
    assert!(rep.violations.iter().any(|v| {
        v.sarif_rule_id == "CHRONOS008"
            && v.edge_path
                .as_ref()
                .is_some_and(|p| p.edge_kind == "RAW_IMPORT" && p.line == Some(4))
    }));
}

#[test]
fn evaluator_threshold_coverage_freshness_guard() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src").join("svc.rs");
    std::fs::create_dir_all(src.parent().unwrap()).unwrap();
    std::fs::write(&src, "pub fn work() {}\n").unwrap();
    let live_hash = compute_file_xxhash64(&src).unwrap();

    let toml = r#"
schema_version = 1
[thresholds]
min_line_coverage_pct = 80.0
max_cyclomatic = 5
skip_tests = true
severity = "warning"

[[thresholds.overrides]]
paths = ["src/svc.rs"]
severity = "error"
"#;
    std::fs::write(dir.path().join("chronos.toml"), toml).unwrap();
    let policy = load_policy(dir.path(), None).unwrap();

    let mut g = ChronosGraph::with_workspace_root(dir.path().to_path_buf());
    add_file(&mut g, "src/svc.rs", 1);
    let fn_id = add_fn(&mut g, "src/svc.rs", "work", 1);
    g.get_node_mut(&fn_id).unwrap().coverage = Some(NodeCoverageSnapshot {
        line_coverage_pct: Some(40.0),
        covered_lines: 2,
        coverable_lines: 5,
        branch_coverage_pct: None,
    });

    // 1. Unhydrated (no file_coverage_record) => NO violation, residual_unknown recorded
    let unhyd = evaluate_policy(&g, &policy).unwrap();
    assert!(unhyd.violations.is_empty());
    assert!(!unhyd.residual_unknowns.is_empty());

    // 2. Stale content_hash => NO violation, residual_unknown recorded
    g.set_file_coverage(FileCoverageRecord {
        file: "src/svc.rs".to_string(),
        format: "lcov".to_string(),
        content_hash: "deadbeefdeadbeef".to_string(),
        lines_found: 5,
        lines_hit: 2,
        ..Default::default()
    });
    let stale = evaluate_policy(&g, &policy).unwrap();
    assert!(stale.violations.is_empty());
    assert!(stale.residual_unknowns.iter().any(|u| u.contains("content hash mismatch")));

    // 3. Fresh matching content_hash => emits CHRONOS009 with escalated Error severity!
    g.set_file_coverage(FileCoverageRecord {
        file: "src/svc.rs".to_string(),
        format: "lcov".to_string(),
        content_hash: live_hash,
        lines_found: 5,
        lines_hit: 2,
        ..Default::default()
    });
    let fresh = evaluate_policy(&g, &policy).unwrap();
    assert_eq!(fresh.violations.len(), 1);
    assert_eq!(fresh.violations[0].sarif_rule_id, "CHRONOS009");
    assert_eq!(fresh.violations[0].severity, PolicySeverity::Error);
    assert_eq!(fresh.violations[0].metric.as_deref(), Some("line_coverage_pct"));
}

#[test]
fn delta_line_shift_invariance_new_violation_and_one_hop_fan_in() {
    let dir = tempfile::tempdir().unwrap();
    let ui_path = dir.path().join("src").join("ui").join("view.ts");
    let db_path = dir.path().join("src").join("db").join("client.ts");
    std::fs::create_dir_all(ui_path.parent().unwrap()).unwrap();
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();

    let ui_before = "import { query } from '../db/client';\nexport function view() { return query(); }\n";
    let ui_shifted = "// header\n\n// comment\nimport { query } from '../db/client';\nexport function view() { return query(); }\n";
    let ui_new_viol = "import { query } from '../db/client';\nimport 'evil-pkg';\nexport function view() { return query(); }\n";
    let db_src = "export function query() { return 1; }\n";
    std::fs::write(&ui_path, ui_before).unwrap();
    std::fs::write(&db_path, db_src).unwrap();

    let toml = r#"
schema_version = 1
[layers.ui]
paths = ["src/ui/**"]
allow_deps = []
severity = "error"

[layers.db]
paths = ["src/db/**"]
allow_deps = []

[[forbidden_imports]]
id = "no-evil"
from = ["src/ui/**"]
deny = ["evil-pkg"]
severity = "error"

[thresholds]
max_fan_in = 1
severity = "error"
"#;
    std::fs::write(dir.path().join("chronos.toml"), toml).unwrap();

    let mut g = ChronosGraph::with_workspace_root(dir.path().to_path_buf());
    let mut disp = crate::ast::dispatcher::LanguageDispatcher::new().unwrap();
    for (rel, src) in [("src/ui/view.ts", ui_before), ("src/db/client.ts", db_src)] {
        let mut parsed = disp.parse_source(&dir.path().join(rel), src).unwrap();
        parsed.file_path = dir.path().join(rel);
        g.ingest_parsed_module(&parsed);
    }
    g.resolve_pending_calls_and_routes();

    // 1. Shifting existing violating import down 3 lines => 0 false blocks!
    let mut shift_change = StagedFileChange::modified(&ui_path, ui_before, ui_shifted, vec![]);
    shift_change.file_rel = "src/ui/view.ts".to_string();
    let shift_rep = evaluate_quality_delta(&g, &[shift_change], QualityGateMode::Standard);
    assert!(
        !shift_rep.blocked.iter().any(|f| f.gate == GateKind::Policy),
        "line shift falsely blocked: {:?}",
        shift_rep.blocked
    );

    // 2. Adding new forbidden import `evil-pkg` => Block (bypassable!) in Standard, Warn in Advisory!
    let mut bad_change = StagedFileChange::modified(&ui_path, ui_before, ui_new_viol, vec![]);
    bad_change.file_rel = "src/ui/view.ts".to_string();
    let std_rep = evaluate_quality_delta(&g, std::slice::from_ref(&bad_change), QualityGateMode::Standard);
    assert!(std_rep.blocked.iter().any(|f| f.gate == GateKind::Policy && f.code == "CHRONOS008" && !f.unbypassable));
    assert!(std_rep.can_force_override());

    let adv_rep = evaluate_quality_delta(&g, &[bad_change], QualityGateMode::Advisory);
    assert!(!adv_rep.blocked.iter().any(|f| f.gate == GateKind::Policy));
    assert!(adv_rep.warnings.iter().any(|f| f.gate == GateKind::Policy && f.code == "CHRONOS008"));

    // 3. 1-hop untouched callee `query` (fan_in 1 -> 2 > max_fan_in 1) caught!
    let caller2_path = dir.path().join("src").join("service").join("extra.ts");
    std::fs::create_dir_all(caller2_path.parent().unwrap()).unwrap();
    let extra_after = "import { query } from '../db/client';\nexport function extra() { return query(); }\n";
    let mut extra_change = StagedFileChange::created(&caller2_path, extra_after);
    extra_change.file_rel = "src/service/extra.ts".to_string();
    let fan_rep = evaluate_quality_delta(&g, &[extra_change], QualityGateMode::Standard);
    assert!(
        fan_rep.blocked.iter().any(|f| f.gate == GateKind::Policy && f.code == "CHRONOS009" && f.message.contains("fan_in")),
        "expected 1-hop fan_in block, got: {:?}",
        fan_rep.blocked
    );
}

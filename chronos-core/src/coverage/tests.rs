//! Golden unit tests for T3 coverage parsers, XXE/size guards, path matching,
//! `content_hash` freshness checks, and lossless SQLite `v4` reload parity.

use std::fs;
use std::path::Path;
use tempfile::TempDir;

use super::{
    compute_live_file_hash, detect_coverage_format, detect_coverage_format_file,
    fresh_file_coverage_record, is_file_coverage_fresh, parse_coverage_file, parse_coverage_str,
    CoverageFormat, MatchOutcome, PathMatcher, MAX_COVERAGE_FILE_BYTES,
};
use crate::graph::schema::{ChronosGraph, ChronosNode, NodeId, NodeKind, SourceLocation};
use crate::graph::store::{compute_file_xxhash64, GraphPersistBatch, GraphStore, SqliteGraphStore};
use crate::session::WorkspaceSession;

#[test]
fn lcov_merges_multi_tn_sections_crlf_and_windows_paths() {
    let lcov = concat!(
        "TN:unit\r\n",
        "SF:C:\\repo\\src\\lib.rs\r\n",
        "DA:10,2\r\n",
        "DA:11,0\r\n",
        "BRDA:10,0,0,1\r\n",
        "BRDA:10,0,1,-\r\n",
        "LF:2\r\n",
        "LH:1\r\n",
        "BRF:2\r\n",
        "BRH:1\r\n",
        "end_of_record\r\n",
        "TN:integration\r\n",
        "SF:C:\\repo\\src\\lib.rs\r\n",
        "DA:10,3\r\n",
        "DA:11,4\r\n",
        "BRDA:10,0,0,0\r\n",
        "BRDA:10,0,1,2\r\n",
        "LF:2\r\n",
        "LH:2\r\n",
        "BRF:2\r\n",
        "BRH:1\r\n",
        "end_of_record\r\n",
    );

    assert_eq!(detect_coverage_format(lcov), Some(CoverageFormat::Lcov));
    let (fmt, files) = parse_coverage_str(lcov, None).expect("parse lcov");
    assert_eq!(fmt, CoverageFormat::Lcov);
    assert_eq!(files.len(), 1);
    let f = &files[0];
    assert_eq!(f.raw_path, r"C:\repo\src\lib.rs");
    assert_eq!(f.line_hits.get(&10), Some(&5));
    assert_eq!(f.line_hits.get(&11), Some(&4));
    assert_eq!(f.branches_found, 2);
    assert_eq!(f.branches_hit, 2);
}

#[test]
fn lcov_falls_back_to_brf_brh_when_brda_absent() {
    let lcov = "TN:\nSF:src/a.rs\nDA:1,1\nBRF:4\nBRH:3\nend_of_record\n";
    let (_, files) = parse_coverage_str(lcov, None).expect("parse lcov");
    assert_eq!(files[0].branches_found, 4);
    assert_eq!(files[0].branches_hit, 3);
}

#[test]
fn llvm_cov_walks_segments_ignores_gaps_and_reads_branches() {
    let llvm = r#"{
        "data": [{
            "files": [{
                "filename": "/ci/work/src/calc.rs",
                "segments": [
                    [10, 1, 3, true, true, false],
                    [11, 5, 99, true, true, true],
                    [13, 1, 0, true, true, false],
                    [14, 1, 0, false, false, false],
                    [16, 1, 7, true, true]
                ],
                "summary": {
                    "branches": { "count": 4, "covered": 3 }
                }
            }]
        }],
        "type": "llvm.coverage.json.export",
        "version": "2.0.1"
    }"#;

    assert_eq!(detect_coverage_format(llvm), Some(CoverageFormat::LlvmCov));
    let (fmt, files) = parse_coverage_str(llvm, None).expect("parse llvm-cov");
    assert_eq!(fmt, CoverageFormat::LlvmCov);
    assert_eq!(files.len(), 1);
    let f = &files[0];
    assert_eq!(f.line_hits.get(&10), Some(&3));
    assert_eq!(f.line_hits.get(&11), Some(&3)); // gap count 99 ignored; active 3 covered line 11
    assert_eq!(f.line_hits.get(&12), None); // inside gap region
    assert_eq!(f.line_hits.get(&13), Some(&0)); // executable uncovered region
    assert_eq!(f.line_hits.get(&14), None); // has_count = false
    assert_eq!(f.line_hits.get(&16), Some(&7)); // 5-element segment without gap flag
    assert_eq!(f.branches_found, 4);
    assert_eq!(f.branches_hit, 3);
}

#[test]
fn cobertura_merges_duplicate_classes_sources_and_condition_coverage() {
    let xml = r#"<?xml version="1.0" ?>
    <!-- header comment -->
    <coverage version="5.5">
        <sources>
            <source>/ci/build/repo</source>
        </sources>
        <packages>
            <package name="pkg">
                <classes>
                    <class name="Widget" filename="src/widget.py">
                        <lines>
                            <line number="5" hits="1" branch="true" condition-coverage="50% (1/2)"/>
                            <line number="6" hits="0"/>
                        </lines>
                    </class>
                    <class name="WidgetInner" filename="src/widget.py">
                        <lines>
                            <line number="5" hits="4" branch="true" condition-coverage="100% (2/2)"/>
                            <line number="7" hits="2" branch="true" condition-coverage="50% (1/2)"/>
                        </lines>
                    </class>
                </classes>
            </package>
        </packages>
    </coverage>"#;

    assert_eq!(detect_coverage_format(xml), Some(CoverageFormat::Cobertura));
    let (fmt, files) = parse_coverage_str(xml, None).expect("parse cobertura");
    assert_eq!(fmt, CoverageFormat::Cobertura);
    assert_eq!(files.len(), 1);
    let f = &files[0];
    assert_eq!(f.source_hints, vec!["/ci/build/repo".to_string()]);
    assert_eq!(f.line_hits.get(&5), Some(&4));
    assert_eq!(f.line_hits.get(&6), Some(&0));
    assert_eq!(f.line_hits.get(&7), Some(&2));
    assert_eq!(f.branches_found, 4);
    assert_eq!(f.branches_hit, 3);
}

#[test]
fn cobertura_rejects_doctype_entity_and_unknown_entities() {
    let doctype_xml = r#"<?xml version="1.0"?>
    <!DOCTYPE coverage SYSTEM "http://evil.example/xxe.dtd">
    <coverage><packages><package><classes><class filename="a.py"><lines/></class></classes></package></packages></coverage>"#;
    let err = parse_coverage_str(doctype_xml, Some(CoverageFormat::Cobertura))
        .expect_err("DOCTYPE must be rejected");
    assert!(err.to_string().contains("DOCTYPE"), "unexpected error: {err}");

    let entity_lower = r#"<coverage><!entity xxe "boom"><packages><package><classes><class filename="a.py"><lines/></class></classes></package></packages></coverage>"#;
    let err = parse_coverage_str(entity_lower, Some(CoverageFormat::Cobertura))
        .expect_err("lowercase entity must be rejected");
    assert!(err.to_string().contains("ENTITY"), "unexpected error: {err}");

    let custom_ent = r#"<coverage><packages><package><classes><class filename="src/&secret;.py"><lines><line number="1" hits="1"/></lines></class></classes></package></packages></coverage>"#;
    let err = parse_coverage_str(custom_ent, Some(CoverageFormat::Cobertura))
        .expect_err("unknown entity must be rejected");
    assert!(err.to_string().contains("entity"), "unexpected error: {err}");
}

#[test]
fn istanbul_maps_statement_map_and_branches_and_guides_summary_json() {
    let istanbul = r#"{
        "C:\\app\\src\\order.ts": {
            "path": "C:\\app\\src\\order.ts",
            "statementMap": {
                "0": { "start": { "line": 10, "column": 0 }, "end": { "line": 12, "column": 1 } },
                "1": { "start": { "line": 11, "column": 2 }, "end": { "line": 11, "column": 10 } },
                "2": { "start": { "line": 15, "column": 0 }, "end": { "line": 15, "column": 5 } }
            },
            "s": { "0": 1, "1": 5, "2": 0 },
            "branchMap": {},
            "b": { "0": [2, 0, 1] }
        }
    }"#;

    assert_eq!(detect_coverage_format(istanbul), Some(CoverageFormat::Istanbul));
    let (fmt, files) = parse_coverage_str(istanbul, None).expect("parse istanbul");
    assert_eq!(fmt, CoverageFormat::Istanbul);
    assert_eq!(files.len(), 1);
    let f = &files[0];
    assert_eq!(f.line_hits.get(&10), Some(&1));
    assert_eq!(f.line_hits.get(&11), Some(&5));
    assert_eq!(f.line_hits.get(&12), Some(&1));
    assert_eq!(f.line_hits.get(&15), Some(&0));
    assert_eq!(f.branches_found, 3);
    assert_eq!(f.branches_hit, 2);

    let summary = r#"{
        "total": {
            "lines": { "total": 10, "covered": 8, "skipped": 0, "pct": 80 },
            "statements": { "total": 10, "covered": 8, "skipped": 0, "pct": 80 }
        }
    }"#;
    assert_eq!(detect_coverage_format(summary), None);
    let err = parse_coverage_str(summary, Some(CoverageFormat::Istanbul))
        .expect_err("coverage-summary.json must fail with guidance");
    let msg = err.to_string();
    assert!(msg.contains("coverage-summary.json"), "unexpected: {msg}");
    assert!(msg.contains("coverage-final.json"), "unexpected: {msg}");
}

#[test]
fn oversize_coverage_file_over_64_mib_is_rejected() {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().join("huge.info");
    let f = fs::File::create(&path).expect("create");
    f.set_len(MAX_COVERAGE_FILE_BYTES + 1).expect("set_len");

    let err = parse_coverage_file(&path, None).expect_err("must reject > 64 MiB");
    assert!(err.to_string().contains("64 MiB"), "unexpected: {err}");

    let err_det = detect_coverage_format_file(&path).expect_err("detect must reject > 64 MiB");
    assert!(err_det.to_string().contains("64 MiB"), "unexpected: {err_det}");
}

#[test]
fn path_matcher_four_tiers_and_ambiguous_suffix() {
    let indexed = vec![
        "src/lib.rs",
        "pkg-a/src/util.rs",
        "pkg-b/src/util.rs",
        "services/api/handler.py",
    ];
    let root = Path::new("/work/repo");
    let matcher = PathMatcher::new(indexed.clone(), Some(root), None);

    // Tier 1: exact POSIX with workspace_root + backslashes + ./
    assert!(matches!(
        matcher.match_path(r"/work/repo\./src\lib.rs", &[]),
        MatchOutcome::Matched { ref rel_path, .. } if rel_path == "src/lib.rs"
    ));

    // Tier 2: Cobertura <source> prefix join
    assert!(matches!(
        matcher.match_path("api/handler.py", &["/ci/runner/services".to_string()]),
        MatchOutcome::Matched { ref rel_path, .. } if rel_path == "services/api/handler.py"
    ));

    // Tier 3: unique suffix match from foreign CI root
    assert!(matches!(
        matcher.match_path("/home/runner/work/x/pkg-a/src/util.rs", &[]),
        MatchOutcome::Matched { ref rel_path, .. } if rel_path == "pkg-a/src/util.rs"
    ));

    // Tier 3 ambiguity: must NEVER guess between pkg-a and pkg-b
    match matcher.match_path("src/util.rs", &[]) {
        MatchOutcome::Ambiguous { candidates, .. } => {
            assert_eq!(candidates, vec!["pkg-a/src/util.rs", "pkg-b/src/util.rs"]);
        }
        other => panic!("expected Ambiguous, got {other:?}"),
    }

    // Tier 4: explicit --strip-prefix disambiguates
    let matcher_strip = PathMatcher::new(indexed, Some(root), Some("/ci/monorepo/pkg-b"));
    assert!(matches!(
        matcher_strip.match_path("/ci/monorepo/pkg-b/src/util.rs", &[]),
        MatchOutcome::Matched { ref rel_path, .. } if rel_path == "pkg-b/src/util.rs"
    ));

    // Unmatched
    assert!(matches!(
        matcher.match_path("does/not/exist.rs", &[]),
        MatchOutcome::Unmatched { .. }
    ));
}

#[test]
fn hydrate_coverage_sqlite_v4_reload_and_content_hash_freshness() {
    let dir = TempDir::new().expect("tempdir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("mkdir src");
    let lib_rs = src_dir.join("lib.rs");
    fs::write(&lib_rs, "pub fn alpha() -> i32 {\n    1\n}\npub fn empty() {}\n").expect("write");
    let live_hash = compute_file_xxhash64(&lib_rs).expect("hash");

    // Seed workspace session with indexed file + two non-file nodes + one file node
    let mut session = WorkspaceSession::open(dir.path().to_path_buf(), false).expect("session");
    let file_node = ChronosNode::new(
        NodeId::file("src/lib.rs"),
        NodeKind::File,
        "lib.rs",
        "src/lib.rs",
        SourceLocation::lines("src/lib.rs", 1, 4),
    );
    let fn_alpha = ChronosNode::new(
        NodeId::new("src/lib.rs", "alpha", &NodeKind::Function),
        NodeKind::Function,
        "alpha",
        "alpha",
        SourceLocation::lines("src/lib.rs", 1, 3),
    );
    let fn_empty = ChronosNode::new(
        NodeId::new("src/lib.rs", "empty", &NodeKind::Function),
        NodeKind::Function,
        "empty",
        "empty",
        SourceLocation::lines("src/lib.rs", 4, 4),
    );
    let alpha_id = fn_alpha.id.clone();
    let empty_id = fn_empty.id.clone();
    session.graph.add_node(file_node);
    session.graph.add_node(fn_alpha);
    session.graph.add_node(fn_empty);
    session.mark_dirty();
    {
        let store = session.store.as_ref().expect("writable store");
        let batch = GraphPersistBatch {
            graph: &session.graph,
            file_hashes: &[],
            co_changes: None,
            cochange_head_sha: None,
            scip_ingest_meta: None,
        };
        store.replace_all(&batch).expect("persist graph");
        session.mark_persisted();
    }

    let lcov_path = dir.path().join("lcov.info");
    fs::write(
        &lcov_path,
        "TN:\nSF:src/lib.rs\nDA:1,2\nDA:2,0\nBRDA:1,0,0,1\nBRDA:1,0,1,-\nend_of_record\nSF:src/missing.rs\nDA:1,1\nend_of_record\n",
    )
    .expect("write lcov");

    assert_eq!(
        detect_coverage_format_file(&lcov_path).expect("detect file"),
        Some(CoverageFormat::Lcov)
    );
    let report = session
        .hydrate_coverage(&lcov_path, None, None)
        .expect("hydrate");
    assert_eq!(report.format, CoverageFormat::Lcov);
    assert_eq!(report.files_in_report, 2);
    assert_eq!(report.files_matched, 1);
    assert_eq!(report.files_unmatched, 1);
    assert!(report.persisted_to_store);
    assert_eq!(report.coverage_completeness, "partial");

    // Cold reload from SQLite v4
    let (reloaded_store, _) = SqliteGraphStore::open(dir.path(), true).expect("reopen readonly");
    let mut reloaded = ChronosGraph::with_workspace_root(dir.path().to_path_buf());
    reloaded_store.load_into_graph(&mut reloaded).expect("load");

    let rec = reloaded
        .file_coverage_record("src/lib.rs")
        .expect("file_coverage persisted");
    assert_eq!(rec.content_hash, live_hash);
    assert_eq!(rec.covered_lines, vec![1]);
    assert_eq!(rec.uncovered_lines, vec![2]);
    assert_eq!(rec.branches_found, 2);
    assert_eq!(rec.branches_hit, 1);

    let alpha_cov = reloaded
        .get_node(&alpha_id)
        .and_then(|n| n.coverage.as_ref())
        .expect("alpha coverage");
    assert_eq!(alpha_cov.coverable_lines, 2);
    assert_eq!(alpha_cov.covered_lines, 1);
    assert_eq!(alpha_cov.line_coverage_pct, Some(50.0));
    assert_eq!(alpha_cov.branch_coverage_pct, Some(50.0));

    let empty_cov = reloaded
        .get_node(&empty_id)
        .and_then(|n| n.coverage.as_ref())
        .expect("empty coverage");
    assert_eq!(empty_cov.coverable_lines, 0);
    assert_eq!(empty_cov.line_coverage_pct, None);
    assert_eq!(empty_cov.branch_coverage_pct, None);

    // File node stays None
    assert!(reloaded
        .get_node(&NodeId::file("src/lib.rs"))
        .and_then(|n| n.coverage.as_ref())
        .is_none());

    // Freshness check: true before edit, false after edit
    let disk_hash = compute_live_file_hash(dir.path(), "src/lib.rs").expect("live hash");
    assert!(is_file_coverage_fresh(rec, &disk_hash));
    assert!(fresh_file_coverage_record(&reloaded, dir.path(), "src/lib.rs").is_some());

    fs::write(&lib_rs, "pub fn alpha() -> i32 {\n    42\n}\n").expect("modify file");
    let edited_hash = compute_live_file_hash(dir.path(), "src/lib.rs").expect("edited hash");
    assert!(!is_file_coverage_fresh(rec, &edited_hash));
    assert!(fresh_file_coverage_record(&reloaded, dir.path(), "src/lib.rs").is_none());
}

#[test]
fn readonly_hydrate_coverage_updates_memory_without_persisting() {
    let dir = TempDir::new().expect("tempdir");
    let src_dir = dir.path().join("src");
    fs::create_dir_all(&src_dir).expect("mkdir");
    fs::write(src_dir.join("app.rs"), "pub fn run() {}\n").expect("write");

    let mut session = WorkspaceSession::open_in_memory(dir.path().to_path_buf(), true);
    session.graph.add_node(ChronosNode::new(
        NodeId::file("src/app.rs"),
        NodeKind::File,
        "app.rs",
        "src/app.rs",
        SourceLocation::lines("src/app.rs", 1, 1),
    ));
    session.graph.add_node(ChronosNode::new(
        NodeId::new("src/app.rs", "run", &NodeKind::Function),
        NodeKind::Function,
        "run",
        "run",
        SourceLocation::lines("src/app.rs", 1, 1),
    ));

    let lcov_path = dir.path().join("ro.info");
    fs::write(&lcov_path, "SF:src/app.rs\nDA:1,3\nend_of_record\n").expect("write lcov");

    let report = session
        .hydrate_coverage(&lcov_path, None, None)
        .expect("readonly hydrate");
    assert!(!report.persisted_to_store);
    assert!(report
        .residual_unknowns
        .iter()
        .any(|u| u.contains("--readonly")));
    assert_eq!(report.files_matched, 1);
    assert!(session.graph.file_coverage_record("src/app.rs").is_some());
}

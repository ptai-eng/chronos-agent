//! `chronos index` — Streaming parallel 5D workspace indexer & SCIP overlay entrypoint.

use anyhow::Result;
use chronos_core::{
    indexer::{IndexOptions, IndexReport},
    session::WorkspaceSession,
};
use serde_json::{json, Value};
use std::path::PathBuf;

#[cfg(feature = "scip")]
use chronos_core::{
    indexer::current_peak_rss_bytes,
    scip::ingest::{ingest_scip_files, ScipIngestOptions, ScipIngestReport},
};
#[cfg(feature = "scip")]
use std::path::Path;

struct IndexRunOutcome {
    workspace_root: PathBuf,
    report: IndexReport,
    residual_unknowns: Vec<String>,
    #[cfg(feature = "scip")]
    scip_report: Option<ScipIngestReport>,
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    workspace: PathBuf,
    scip: Vec<PathBuf>,
    project_root_prefix: Option<String>,
    force: bool,
    max_files: usize,
    max_file_bytes: u64,
    threads: Option<usize>,
    no_git: bool,
    json_out: bool,
) -> Result<()> {
    let outcome = execute(
        workspace,
        scip,
        project_root_prefix,
        force,
        max_files,
        max_file_bytes,
        threads,
        no_git,
    )?;
    if json_out {
        println!("{}", serde_json::to_string_pretty(&build_json_payload(&outcome)?)?);
    } else {
        print_human_summary(&outcome);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute(
    workspace: PathBuf,
    scip: Vec<PathBuf>,
    project_root_prefix: Option<String>,
    force: bool,
    max_files: usize,
    max_file_bytes: u64,
    threads: Option<usize>,
    no_git: bool,
) -> Result<IndexRunOutcome> {
    let mut session = WorkspaceSession::open(workspace, false)?;
    let opts = IndexOptions {
        scope: None,
        explicit_files: Vec::new(),
        force,
        max_files,
        max_file_bytes,
        threads,
        no_git,
    };
    #[cfg_attr(not(feature = "scip"), allow(unused_mut))]
    let mut report = session.index_workspace(&opts)?;
    #[cfg_attr(not(feature = "scip"), allow(unused_mut))]
    let mut residual_unknowns = report.residual_unknowns.clone();

    #[cfg(feature = "scip")]
    let scip_report = if !scip.is_empty() {
        let resolved = resolve_scip_paths(&session.workspace_root, &scip);
        let scip_rep = apply_scip_overlay(&mut session, &resolved, project_root_prefix)?;
        residual_unknowns.extend(scip_rep.residual_unknowns.iter().cloned());
        report.total_nodes = session.graph.node_count();
        report.total_edges = session.graph.edge_count();
        report.peak_rss_bytes = report.peak_rss_bytes.max(current_peak_rss_bytes());
        Some(scip_rep)
    } else {
        None
    };

    #[cfg(not(feature = "scip"))]
    {
        let _ = project_root_prefix;
        if !scip.is_empty() {
            apply_scip_overlay_stub(&scip)?;
        }
    }

    Ok(IndexRunOutcome {
        workspace_root: session.workspace_root,
        report,
        residual_unknowns,
        #[cfg(feature = "scip")]
        scip_report,
    })
}

fn build_json_payload(outcome: &IndexRunOutcome) -> Result<Value> {
    let r = &outcome.report;
    #[cfg_attr(not(feature = "scip"), allow(unused_mut))]
    let mut payload = json!({
        "status": "ok",
        "workspace": outcome.workspace_root.display().to_string(),
        "files_scanned": r.files_scanned,
        "files_reparsed": r.files_reparsed,
        "unchanged_files": r.unchanged_files,
        "files_deleted": r.files_deleted,
        "files_skipped_oversized": r.files_skipped_oversized,
        "total_nodes": r.total_nodes,
        "total_edges": r.total_edges,
        "git_co_change_edges": r.git_co_change_edges,
        "git_cochange_skipped_cached": r.git_cochange_skipped_cached,
        "peak_rss_bytes": r.peak_rss_bytes,
        "timings": r.timings,
        "residual_unknowns": outcome.residual_unknowns,
    });
    #[cfg(feature = "scip")]
    if let Some(ref scip_rep) = outcome.scip_report {
        payload["scip"] = serde_json::to_value(scip_rep)?;
    }
    Ok(payload)
}

fn print_human_summary(outcome: &IndexRunOutcome) {
    let r = &outcome.report;
    let peak_mb = r.peak_rss_bytes as f64 / (1024.0 * 1024.0);
    println!(
        "CHRONOS Index complete ({} ms) — {} files ({} reparsed, {} cached, {} deleted, {} oversized skipped)",
        r.timings.total_ms,
        r.files_scanned,
        r.files_reparsed,
        r.unchanged_files,
        r.files_deleted,
        r.files_skipped_oversized,
    );
    println!(
        "  Graph: {} nodes, {} edges, {} git co-change edges (git cache hit: {})",
        r.total_nodes, r.total_edges, r.git_co_change_edges, r.git_cochange_skipped_cached,
    );
    println!(
        "  Stages: discovery={}ms stat={}ms parse={}ms resolve={}ms git={}ms persist={}ms | Peak RSS: {:.1} MiB ({} bytes)",
        r.timings.discovery_ms,
        r.timings.stat_filter_ms,
        r.timings.parse_ms,
        r.timings.resolve_ms,
        r.timings.git_cochange_ms,
        r.timings.persist_ms,
        peak_mb,
        r.peak_rss_bytes,
    );
    #[cfg(feature = "scip")]
    if let Some(ref s) = outcome.scip_report {
        println!(
            "  SCIP overlay ({} ms): {} file(s), {} docs ({} stale, {} rejected paths), {} nodes annotated, {} SCIP edges upserted, {} AST homonym edges pruned ({} call sites), {} unmatched defs, {} unmatched calls",
            s.elapsed_ms,
            s.scip_files_processed,
            s.documents_processed,
            s.stale_documents,
            s.rejected_paths,
            s.nodes_annotated,
            s.scip_edges_upserted,
            s.ast_homonym_edges_pruned,
            s.ast_homonym_call_sites_pruned,
            s.unmatched_definitions,
            s.unmatched_calls,
        );
    }
    if !outcome.residual_unknowns.is_empty() {
        println!("  Residual unknowns ({}):", outcome.residual_unknowns.len());
        for item in &outcome.residual_unknowns {
            println!("    - {item}");
        }
    }
}

#[cfg(feature = "scip")]
fn resolve_scip_paths(workspace_root: &Path, scip_files: &[PathBuf]) -> Vec<PathBuf> {
    scip_files
        .iter()
        .map(|p| {
            if p.is_absolute() || p.exists() {
                p.clone()
            } else {
                let candidate = workspace_root.join(p);
                if candidate.exists() { candidate } else { p.clone() }
            }
        })
        .collect()
}

#[cfg(feature = "scip")]
fn apply_scip_overlay(
    session: &mut WorkspaceSession,
    scip_files: &[PathBuf],
    project_root_prefix: Option<String>,
) -> Result<ScipIngestReport> {
    let options = ScipIngestOptions { project_root_prefix, ..Default::default() };
    let store_ref = session.store.as_deref();
    let report = ingest_scip_files(
        &mut session.graph,
        store_ref,
        &session.workspace_root,
        scip_files,
        &options,
    )?;
    session.mark_persisted();
    Ok(report)
}

#[cfg(not(feature = "scip"))]
fn apply_scip_overlay_stub(scip_files: &[PathBuf]) -> Result<()> {
    anyhow::bail!(
        "SCIP overlay ingest (`--scip`, {} file(s)) requires the `scip` feature \
         (rebuild with `--features scip`).",
        scip_files.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use chronos_core::indexer::{DEFAULT_MAX_FILES, DEFAULT_MAX_FILE_BYTES};

    #[cfg(feature = "scip")]
    mod scip_e2e {
        use super::*;
        use chronos_core::graph::schema::{EdgeKind, EdgeProvenance};

        fn pb_varint(buf: &mut Vec<u8>, mut v: u64) {
            loop {
                let b = (v & 0x7f) as u8;
                v >>= 7;
                buf.push(if v != 0 { b | 0x80 } else { b });
                if v == 0 {
                    break;
                }
            }
        }

        fn pb_bytes(buf: &mut Vec<u8>, field: u32, data: &[u8]) {
            pb_varint(buf, ((field as u64) << 3) | 2);
            pb_varint(buf, data.len() as u64);
            buf.extend_from_slice(data);
        }

        fn pb_u64(buf: &mut Vec<u8>, field: u32, val: u64) {
            pb_varint(buf, (field as u64) << 3);
            pb_varint(buf, val);
        }

        fn enc_occ(sym: &str, line0: u64, c0: u64, c1: u64, roles: u64) -> Vec<u8> {
            let mut rng = Vec::new();
            for v in [line0, c0, c1] {
                pb_varint(&mut rng, v);
            }
            let mut out = Vec::new();
            pb_bytes(&mut out, 1, &rng);
            pb_bytes(&mut out, 2, sym.as_bytes());
            if roles != 0 {
                pb_u64(&mut out, 3, roles);
            }
            out
        }

        fn enc_doc(path: &str, lang: &str, occs: &[Vec<u8>], syms: &[(&str, u64)]) -> Vec<u8> {
            let mut out = Vec::new();
            pb_bytes(&mut out, 1, path.as_bytes());
            for o in occs {
                pb_bytes(&mut out, 2, o);
            }
            for (s, kind) in syms {
                let mut si = Vec::new();
                pb_bytes(&mut si, 1, s.as_bytes());
                pb_u64(&mut si, 7, *kind);
                pb_bytes(&mut out, 3, &si);
            }
            pb_bytes(&mut out, 4, lang.as_bytes());
            out
        }

        fn enc_index(tool: &str, docs: &[Vec<u8>]) -> Vec<u8> {
            let (mut ti, mut meta, mut idx) = (Vec::new(), Vec::new(), Vec::new());
            pb_bytes(&mut ti, 1, tool.as_bytes());
            pb_bytes(&mut meta, 2, &ti);
            pb_bytes(&mut idx, 1, &meta);
            for d in docs {
                pb_bytes(&mut idx, 2, d);
            }
            idx
        }

        #[test]
        fn test_index_scip_overlay_end_to_end_persists_and_surfaces_unknowns() {
            let ws_dir = tempfile::tempdir().unwrap();
            let scip_dir = tempfile::tempdir().unwrap();
            let pkg_src = ws_dir.path().join("packages").join("api").join("src");
            std::fs::create_dir_all(&pkg_src).unwrap();

            std::fs::write(
                pkg_src.join("real.rs"),
                "pub fn compute_price(v: i32) -> i32 {\n    v + 1\n}\n",
            )
            .unwrap();
            std::fs::write(
                pkg_src.join("caller.rs"),
                "use crate::real::compute_price;\npub fn checkout() -> i32 {\n    compute_price(41)\n}\n",
            )
            .unwrap();

            let real_sym = "rust-analyzer cargo demo 0.1.0 real/compute_price().";
            let caller_sym = "rust-analyzer cargo demo 0.1.0 caller/checkout().";
            let doc_real = enc_doc("src/real.rs", "rust", &[enc_occ(real_sym, 0, 7, 20, 1)], &[(real_sym, 17)]);
            let doc_caller = enc_doc(
                "src/caller.rs",
                "rust",
                &[enc_occ(caller_sym, 1, 7, 15, 1), enc_occ(real_sym, 2, 4, 17, 0)],
                &[(caller_sym, 17)],
            );
            let doc_evil = enc_doc("../escape.rs", "rust", &[], &[]);

            let scip_path = scip_dir.path().join("demo.scip");
            std::fs::write(&scip_path, enc_index("rust-analyzer", &[doc_real, doc_caller, doc_evil])).unwrap();

            let outcome = execute(
                ws_dir.path().to_path_buf(),
                vec![scip_path],
                Some("packages/api".to_string()),
                true,
                DEFAULT_MAX_FILES,
                DEFAULT_MAX_FILE_BYTES,
                Some(2),
                true,
            )
            .expect("chronos index --scip should succeed");

            let scip_rep = outcome.scip_report.as_ref().expect("scip report present");
            assert_eq!(scip_rep.scip_files_processed, 1);
            assert_eq!(scip_rep.documents_processed, 2);
            assert_eq!(scip_rep.rejected_paths, 1);
            assert_eq!(scip_rep.nodes_annotated, 2);
            assert_eq!(scip_rep.scip_edges_upserted, 1);
            assert!(outcome.residual_unknowns.iter().any(|u| u.contains("escape.rs")));

            let payload = build_json_payload(&outcome).unwrap();
            assert_eq!(payload["status"], "ok");
            assert_eq!(payload["scip"]["scip_edges_upserted"], 1);
            assert_eq!(payload["scip"]["_meta"]["provenance"]["untrusted_content"], true);

            let reopened = WorkspaceSession::open(ws_dir.path().to_path_buf(), true).unwrap();
            let annotated = reopened.graph.all_nodes().into_iter().filter(|n| n.scip_symbol.is_some()).count();
            assert_eq!(annotated, 2, "persisted nodes should retain scip_symbol");
            let has_scip = reopened
                .graph
                .all_edges()
                .into_iter()
                .any(|(_, _, e)| e.kind == EdgeKind::Calls && e.provenance == EdgeProvenance::Scip);
            assert!(has_scip, "persisted SQLite graph should contain SCIP CALLS edge");
        }
    }

    #[cfg(not(feature = "scip"))]
    #[test]
    fn test_index_scip_returns_feature_stub_error() {
        let ws_dir = tempfile::tempdir().unwrap();
        let err = execute(
            ws_dir.path().to_path_buf(),
            vec![PathBuf::from("index.scip")],
            None,
            true,
            DEFAULT_MAX_FILES,
            DEFAULT_MAX_FILE_BYTES,
            Some(1),
            true,
        )
        .err()
        .expect("should error when scip feature is disabled");
        assert!(err.to_string().contains("requires the `scip` feature"));
    }
}

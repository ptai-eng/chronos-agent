use chronos_core::graph::schema::NodeKind;
use chronos_core::session::WorkspaceSession;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("chronos-core must live inside workspace root")
        .to_path_buf()
}

#[test]
fn dogfood_real_files_produce_zero_false_positive_api_routes() {
    let root = repo_root();
    let mut session = WorkspaceSession::open_in_memory(root.clone(), true);

    let targets = vec![
        root.join("chronos-vscode/src/extension.ts"),
        root.join("chronos-core/src/ast/ts_parser.rs"),
        root.join("chronos-core/src/contract/signature.rs"),
    ];
    for p in &targets {
        assert!(p.exists(), "Expected dogfood target to exist: {}", p.display());
    }

    session
        .ensure_indexed_files(&targets, 32)
        .expect("Failed to index dogfood files");

    let routes: Vec<String> = session
        .graph()
        .all_nodes()
        .into_iter()
        .filter(|n| n.kind == NodeKind::ApiRoute)
        .map(|n| format!("{} ({}:{})", n.name, n.location.file.display(), n.location.start_line))
        .collect();

    assert!(
        routes.is_empty(),
        "Expected 0 false-positive ApiRoute nodes in dogfood files, found: {:#?}",
        routes
    );
}

#[test]
fn express_fixture_still_extracts_real_api_routes() {
    let root = repo_root();
    let mut session = WorkspaceSession::open_in_memory(root.clone(), true);
    let fixture = root.join("fixtures/ts-express-api/src/orderService.ts");
    assert!(fixture.exists(), "Expected Express fixture at {}", fixture.display());

    session
        .ensure_indexed_files(&[fixture], 8)
        .expect("Failed to index Express fixture");

    let route_names: Vec<String> = session
        .graph()
        .all_nodes()
        .into_iter()
        .filter(|n| n.kind == NodeKind::ApiRoute)
        .map(|n| n.name.clone())
        .collect();

    for expected in ["GET /orders", "GET /orders/:id", "POST /orders/:id/discount"] {
        assert!(
            route_names.iter().any(|r| r == expected),
            "Expected Express route '{}' in {:?}",
            expected,
            route_names
        );
    }
}

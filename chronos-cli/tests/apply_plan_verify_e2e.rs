//! # End-to-End CLI Tests for `chronos apply-plan` and `chronos verify` (`G4`, `G7`)

use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn chronos_bin() -> &'static str {
    env!("CARGO_BIN_EXE_chronos")
}

fn run_chronos(workspace: &Path, args: &[&str]) -> Output {
    Command::new(chronos_bin())
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .output()
        .expect("chronos binary must execute")
}

fn run_chronos_with_stdin(workspace: &Path, args: &[&str], stdin_bytes: &[u8]) -> Output {
    let mut child = Command::new(chronos_bin())
        .arg("--workspace")
        .arg(workspace)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("chronos binary must spawn");
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(stdin_bytes);
    }
    child.wait_with_output().expect("chronos child must finish")
}

fn parse_json_stdout(out: &Output) -> Value {
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text).unwrap_or_else(|e| {
        panic!(
            "Invalid JSON stdout ({e}). exit={:?}\nstdout={text}\nstderr={}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn git_ok(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must execute");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn build_apply_plan_fixture() -> TempDir {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(
        src.join("math.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a + b\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("app.rs"),
        "pub fn run_app(x: i32) -> i32 {\n    x * 2\n}\n",
    )
    .unwrap();
    dir
}

fn build_verify_fixture_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    git_ok(dir.path(), &["init", "-b", "main"]);
    git_ok(dir.path(), &["config", "user.name", "CHRONOS Verify E2E"]);
    git_ok(dir.path(), &["config", "user.email", "verify-e2e@chronos.dev"]);

    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(dir.path().join(".gitignore"), "/target\n/.chronos\n/Cargo.lock\n").unwrap();
    std::fs::write(
        dir.path().join("Cargo.toml"),
        "[package]\nname = \"verify_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("NOTES.md"), "baseline notes\n").unwrap();
    std::fs::write(
        src.join("orphan.rs"),
        "pub fn orphan_calc(x: i32) -> i32 {\n    x * 2\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("lib.rs"),
        "pub mod orphan;\n\n\
         pub fn compute(a: i32, b: i32) -> i32 {\n    a + b\n}\n\n\
         #[cfg(test)]\nmod tests {\n    use super::*;\n\n    \
         #[test]\n    fn test_compute_adds() {\n        \
         let got = compute(2, 3);\n        assert_eq!(got, 5);\n    }\n}\n",
    )
    .unwrap();

    git_ok(dir.path(), &["add", "."]);
    git_ok(dir.path(), &["commit", "-m", "initial fixture"]);
    dir
}

#[test]
fn test_apply_plan_preview_apply_stdin_and_guards() {
    let repo = build_apply_plan_fixture();
    let math_path = repo.path().join("src/math.rs");
    let app_path = repo.path().join("src/app.rs");
    let orig_math = std::fs::read_to_string(&math_path).unwrap();
    let orig_app = std::fs::read_to_string(&app_path).unwrap();

    let preview_plan_path = repo.path().join("preview_plan.json");
    let preview_plan = json!({
        "dry_run": false,
        "operations": [
            {
                "file": "src/math.rs",
                "operation": "replace_body",
                "symbol": "add",
                "new_code": "pub fn add(a: i32, b: i32) -> i32 {\n    a + b + 10\n}"
            },
            {
                "file": "src/app.rs",
                "operation": "replace_body",
                "symbol": "run_app",
                "new_code": "pub fn run_app(x: i32) -> i32 {\n    x * 3\n}"
            }
        ]
    });
    std::fs::write(&preview_plan_path, serde_json::to_vec(&preview_plan).unwrap()).unwrap();

    // 1. Default dry-run preview writes 0 bytes to disk (no source edits, no .chronos dir)
    let preview = run_chronos(
        repo.path(),
        &[
            "apply-plan",
            "--plan",
            preview_plan_path.to_str().unwrap(),
            "--json",
        ],
    );
    assert_eq!(
        preview.status.code(),
        Some(0),
        "preview failed: {}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let preview_json = parse_json_stdout(&preview);
    assert_eq!(preview_json["status"].as_str(), Some("preview"));
    assert_eq!(preview_json["dry_run"].as_bool(), Some(true));
    assert_eq!(preview_json["is_error"].as_bool(), Some(false));
    assert_eq!(preview_json["operations_applied"].as_u64(), Some(2));
    assert_eq!(preview_json["unified_diffs"].as_array().map(Vec::len), Some(2));
    assert_eq!(std::fs::read_to_string(&math_path).unwrap(), orig_math);
    assert_eq!(std::fs::read_to_string(&app_path).unwrap(), orig_app);
    assert!(
        !repo.path().join(".chronos").exists(),
        "dry-run preview must not create .chronos on disk"
    );

    // 2. Fetch real symbol_hash from `chronos snippet` and apply 2-file coordinated plan via stdin
    let snip_math = run_chronos(repo.path(), &["snippet", "add", "--file", "src/math.rs"]);
    assert!(snip_math.status.success());
    let add_hash = parse_json_stdout(&snip_math)["symbol_hash"]
        .as_str()
        .expect("snippet must return symbol_hash")
        .to_string();

    let snip_app = run_chronos(repo.path(), &["snippet", "run_app", "--file", "src/app.rs"]);
    assert!(snip_app.status.success());
    let app_hash = parse_json_stdout(&snip_app)["symbol_hash"]
        .as_str()
        .expect("snippet must return symbol_hash")
        .to_string();

    let apply_plan = json!({
        "operations": [
            {
                "file": "src/math.rs",
                "operation": "replace_body",
                "symbol": "add",
                "new_code": "pub fn add(a: i32, b: i32) -> i32 {\n    a + b + 10\n}",
                "verify_hash": add_hash
            },
            {
                "file": "src/app.rs",
                "operation": "replace_body",
                "symbol": "run_app",
                "new_code": "pub fn run_app(x: i32) -> i32 {\n    x * 3\n}",
                "verify_hash": app_hash
            }
        ]
    });
    let applied = run_chronos_with_stdin(
        repo.path(),
        &["apply-plan", "--plan", "-", "--apply", "--json"],
        &serde_json::to_vec(&apply_plan).unwrap(),
    );
    assert_eq!(
        applied.status.code(),
        Some(0),
        "apply failed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&applied.stdout),
        String::from_utf8_lossy(&applied.stderr)
    );
    let applied_json = parse_json_stdout(&applied);
    assert_eq!(applied_json["status"].as_str(), Some("applied"));
    assert_eq!(applied_json["is_error"].as_bool(), Some(false));
    assert_eq!(applied_json["operations_applied"].as_u64(), Some(2));
    let persisted_math = std::fs::read_to_string(&math_path).unwrap();
    let persisted_app = std::fs::read_to_string(&app_path).unwrap();
    assert!(persisted_math.contains("a + b + 10"));
    assert!(persisted_app.contains("x * 3"));

    // 3. Syntax error rejected even with --force --quality-gate advisory; disk unchanged
    let broken_plan = json!({
        "operations": [
            {
                "file": "src/math.rs",
                "operation": "replace_body",
                "symbol": "add",
                "new_code": "pub fn add(a: i32, b: i32) -> i32 {\n    a + (\n}"
            }
        ]
    });
    let syntax_rejected = run_chronos_with_stdin(
        repo.path(),
        &[
            "apply-plan",
            "--plan",
            "-",
            "--apply",
            "--force",
            "--quality-gate",
            "advisory",
            "--json",
        ],
        &serde_json::to_vec(&broken_plan).unwrap(),
    );
    assert_eq!(syntax_rejected.status.code(), Some(1));
    let syntax_json = parse_json_stdout(&syntax_rejected);
    assert_eq!(syntax_json["status"].as_str(), Some("rejected"));
    assert_eq!(syntax_json["is_error"].as_bool(), Some(true));
    assert_eq!(
        syntax_json["quality_report"]["is_syntax_blocked"].as_bool(),
        Some(true)
    );
    assert_eq!(std::fs::read_to_string(&math_path).unwrap(), persisted_math);

    // 4. Stale verify_hash rejected cleanly; disk unchanged
    let stale_plan = json!({
        "operations": [
            {
                "file": "src/math.rs",
                "operation": "replace_body",
                "symbol": "add",
                "new_code": "pub fn add(a: i32, b: i32) -> i32 {\n    a + b + 99\n}",
                "verify_hash": add_hash
            }
        ]
    });
    let stale_rejected = run_chronos_with_stdin(
        repo.path(),
        &["apply-plan", "--plan", "-", "--apply", "--json"],
        &serde_json::to_vec(&stale_plan).unwrap(),
    );
    assert_eq!(stale_rejected.status.code(), Some(1));
    let stale_json = parse_json_stdout(&stale_rejected);
    assert_eq!(stale_json["status"].as_str(), Some("rejected"));
    assert_eq!(stale_json["is_error"].as_bool(), Some(true));
    assert!(
        !stale_json["hash_mismatches"].as_array().unwrap().is_empty(),
        "stale verify_hash must populate hash_mismatches"
    );
    assert_eq!(std::fs::read_to_string(&math_path).unwrap(), persisted_math);

    // 5. Oversized stdin (> 2 MiB) fails cleanly with exit code 1
    let oversized = vec![b' '; 2 * 1024 * 1024 + 1];
    let too_big = run_chronos_with_stdin(repo.path(), &["apply-plan", "--plan", "-"], &oversized);
    assert_eq!(too_big.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&too_big.stderr).contains("2 MiB"));
}

#[test]
fn test_verify_changed_all_five_outcomes_and_security() {
    let repo = build_verify_fixture_repo();
    let lib_path = repo.path().join("src/lib.rs");
    let orphan_path = repo.path().join("src/orphan.rs");
    let notes_path = repo.path().join("NOTES.md");
    let orig_lib = std::fs::read_to_string(&lib_path).unwrap();

    // 1. no_changes (clean repo -> exit 0)
    let clean = run_chronos(repo.path(), &["verify", "--changed", "--json"]);
    assert_eq!(
        clean.status.code(),
        Some(0),
        "clean verify failed: {}",
        String::from_utf8_lossy(&clean.stderr)
    );
    let clean_json = parse_json_stdout(&clean);
    assert_eq!(clean_json["status"].as_str(), Some("no_changes"));
    assert_eq!(
        clean_json["_meta"]["provenance"]["untrusted_content"].as_bool(),
        Some(true)
    );

    // 2. unverified (symbol with no covering tests -> exit 0 default, exit 2 strict)
    std::fs::write(
        &orphan_path,
        "pub fn orphan_calc(x: i32) -> i32 {\n    x * 3\n}\n",
    )
    .unwrap();
    let unv_default = run_chronos(repo.path(), &["verify", "--changed", "--json"]);
    assert_eq!(unv_default.status.code(), Some(0));
    let unv_json = parse_json_stdout(&unv_default);
    assert_eq!(unv_json["status"].as_str(), Some("unverified"));
    assert!(!unv_json["unverified_symbols"].as_array().unwrap().is_empty());
    assert!(!unv_json["fallback_commands"].as_array().unwrap().is_empty());
    assert!(!unv_json["residual_unknowns"].as_array().unwrap().is_empty());

    let unv_strict = run_chronos(
        repo.path(),
        &["verify", "--changed", "--fail-on-unverified", "--json"],
    );
    assert_eq!(unv_strict.status.code(), Some(2));
    assert_eq!(parse_json_stdout(&unv_strict)["status"].as_str(), Some("unverified"));

    // 3. partial_coverage (passing Tier-1 test + modified non-AST NOTES.md -> exit 0 / 2)
    git_ok(repo.path(), &["checkout", "--", "src/orphan.rs"]);
    std::fs::write(&lib_path, orig_lib.replace("a + b", "a + b + 0")).unwrap();
    std::fs::write(&notes_path, "updated notes\n").unwrap();

    let partial_default = run_chronos(repo.path(), &["verify", "--changed", "--json"]);
    assert_eq!(
        partial_default.status.code(),
        Some(0),
        "partial verify failed: {}",
        String::from_utf8_lossy(&partial_default.stderr)
    );
    let partial_json = parse_json_stdout(&partial_default);
    assert_eq!(partial_json["status"].as_str(), Some("partial_coverage"));
    assert!(partial_json["executed_tests"].as_u64().unwrap_or(0) >= 1);
    assert!(
        partial_json["unverified_files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v.as_str() == Some("NOTES.md"))
    );

    let partial_strict = run_chronos(
        repo.path(),
        &["verify", "--changed", "--fail-on-unverified", "--json"],
    );
    assert_eq!(partial_strict.status.code(), Some(2));
    assert_eq!(
        parse_json_stdout(&partial_strict)["status"].as_str(),
        Some("partial_coverage")
    );

    // 4. dry-run provenance check + passed (Tier-1 graph_traced, 0 unresolved calls -> exit 0)
    git_ok(repo.path(), &["checkout", "--", "NOTES.md"]);
    let dry = run_chronos(repo.path(), &["verify", "--changed", "--dry-run", "--json"]);
    assert_eq!(dry.status.code(), Some(0));
    let dry_json = parse_json_stdout(&dry);
    assert_eq!(dry_json["dry_run"].as_bool(), Some(true));
    assert_eq!(dry_json["executed_tests"].as_u64(), Some(0));
    assert!(!dry_json["planned_commands"].as_array().unwrap().is_empty());
    assert_eq!(
        dry_json["_meta"]["provenance"]["untrusted_content"].as_bool(),
        Some(true)
    );

    let passed = run_chronos(repo.path(), &["verify", "--changed", "--json"]);
    assert_eq!(
        passed.status.code(),
        Some(0),
        "passed verify failed: {}",
        String::from_utf8_lossy(&passed.stderr)
    );
    let passed_json = parse_json_stdout(&passed);
    assert_eq!(
        passed_json["status"].as_str(),
        Some("passed"),
        "expected passed report, got: {passed_json}"
    );
    assert!(passed_json["executed_tests"].as_u64().unwrap_or(0) >= 1);
    assert!(passed_json["passed_tests"].as_u64().unwrap_or(0) >= 1);
    assert_eq!(passed_json["failed_tests"].as_u64(), Some(0));
    assert_eq!(passed_json["coverage"]["unresolved_calls"].as_u64(), Some(0));
    assert!(
        passed_json["selected_tests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["tier"].as_str() == Some("graph_traced"))
    );

    // 5. failed (real failing assertion in Tier-1 covered test -> exit 1)
    std::fs::write(&lib_path, orig_lib.replace("a + b", "a + b + 1")).unwrap();
    let failed = run_chronos(repo.path(), &["verify", "--changed", "--json"]);
    assert_eq!(
        failed.status.code(),
        Some(1),
        "expected exit 1 on failing test: {}",
        String::from_utf8_lossy(&failed.stdout)
    );
    let failed_json = parse_json_stdout(&failed);
    assert_eq!(failed_json["status"].as_str(), Some("failed"));
    assert!(failed_json["failed_tests"].as_u64().unwrap_or(0) >= 1);

    // 6. Ref injection rejected cleanly (non-zero exit)
    let bad_range = run_chronos(repo.path(), &["verify", "--range", "main...--all"]);
    assert!(!bad_range.status.success(), "range ref injection must fail");
    let bad_commit = run_chronos(repo.path(), &["verify", "--commit", "-p"]);
    assert!(!bad_commit.status.success(), "commit flag injection must fail");
}

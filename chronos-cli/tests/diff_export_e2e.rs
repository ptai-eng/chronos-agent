//! # End-to-End CLI Tests for Single-Pass `chronos diff`, `chronos export --html`, and ADR Gates (`T5`)

use serde_json::Value;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;

fn chronos_bin() -> &'static str {
    env!("CARGO_BIN_EXE_chronos")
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

fn build_pr_fixture_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    git_ok(dir.path(), &["init", "-b", "main"]);
    git_ok(dir.path(), &["config", "user.name", "CHRONOS Test"]);
    git_ok(dir.path(), &["config", "user.email", "test@chronos.dev"]);

    let src = dir.path().join("src");
    std::fs::create_dir_all(&src).unwrap();

    std::fs::write(
        src.join("pricing.ts"),
        "export function calcDiscount(price: number): number {\n  return price * 0.9;\n}\n",
    )
    .unwrap();
    std::fs::write(
        src.join("checkout.ts"),
        "import { calcDiscount } from './pricing';\nexport function runCheckout(p: number): number {\n  return calcDiscount(p);\n}\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("pricing.json"), "{\"discount\": 0.1}\n").unwrap();
    git_ok(dir.path(), &["add", "."]);
    git_ok(dir.path(), &["commit", "-m", "init"]);

    for step in 2..=3 {
        std::fs::write(
            src.join("pricing.ts"),
            format!(
                "export function calcDiscount(price: number): number {{\n  return price * 0.{};\n}}\n",
                10 - step
            ),
        )
        .unwrap();
        std::fs::write(
            dir.path().join("pricing.json"),
            format!("{{\"discount\": 0.{}}}\n", step),
        )
        .unwrap();
        git_ok(dir.path(), &["add", "."]);
        git_ok(dir.path(), &["commit", "-m", &format!("co-change {step}")]);
    }

    git_ok(dir.path(), &["checkout", "-b", "pr/break-pricing"]);
    std::fs::write(
        src.join("pricing.ts"),
        "export function calcDiscount(price: number, currency: string): number {\n  return price * 0.7;\n}\n",
    )
    .unwrap();
    git_ok(dir.path(), &["add", "."]);
    git_ok(dir.path(), &["commit", "-m", "breaking signature change"]);
    dir
}

#[test]
fn test_single_pass_diff_emits_json_markdown_sarif_html_and_exit_codes() {
    let repo = build_pr_fixture_repo();
    let out_dir = repo.path().join(".out");
    let json_path = out_dir.join("diff.json");
    let md_path = out_dir.join("diff.md");
    let sarif_path = out_dir.join("diff.sarif");
    let html_path = out_dir.join("diff.html");

    // Pass 1: Strict CI gate (--fail-on high) -> exit code 1 + all 4 files generated in ONE call
    let blocked = Command::new(chronos_bin())
        .args([
            "--workspace",
            repo.path().to_str().unwrap(),
            "diff",
            "--base",
            "main",
            "--head",
            "HEAD",
            "--format",
            "text",
            "--json-out",
            json_path.to_str().unwrap(),
            "--markdown-out",
            md_path.to_str().unwrap(),
            "--sarif-out",
            sarif_path.to_str().unwrap(),
            "--html-out",
            html_path.to_str().unwrap(),
            "--ci",
            "--fail-on",
            "high",
            "--min-cochange",
            "60",
        ])
        .output()
        .expect("chronos diff should run");

    assert_eq!(
        blocked.status.code(),
        Some(1),
        "Expected exit code 1 for blocked CI gate; stderr={}",
        String::from_utf8_lossy(&blocked.stderr)
    );

    // 1. Validate JSON output
    let json_raw = std::fs::read_to_string(&json_path).unwrap();
    let json_doc: Value = serde_json::from_str(&json_raw).unwrap();
    assert_eq!(json_doc["summary"]["gate_blocked"].as_bool(), Some(true));
    assert_eq!(json_doc["summary"]["contract_breaking"].as_bool(), Some(true));
    assert!(
        !json_doc["missing_co_changes"].as_array().unwrap().is_empty(),
        "Should detect missing pricing.json co-change"
    );

    // 2. Validate Markdown output
    let md_raw = std::fs::read_to_string(&md_path).unwrap();
    assert!(md_raw.contains("calcDiscount"));
    assert!(md_raw.contains("pricing.json"));
    assert!(!md_raw.contains("AMBER"), "AMBER must be replaced by MEDIUM");

    // 3. Validate SARIF 2.1.0 output
    let sarif_raw = std::fs::read_to_string(&sarif_path).unwrap();
    let sarif_doc: Value = serde_json::from_str(&sarif_raw).unwrap();
    assert_eq!(sarif_doc["version"].as_str(), Some("2.1.0"));
    let results = sarif_doc["runs"][0]["results"].as_array().unwrap();
    assert!(results.iter().any(|r| r["ruleId"].as_str() == Some("CHRONOS001")));
    assert!(results.iter().any(|r| r["ruleId"].as_str() == Some("CHRONOS003")));

    // 4. Validate Offline HTML output
    let html_raw = std::fs::read_to_string(&html_path).unwrap();
    assert!(html_raw.starts_with("<!DOCTYPE html>"));
    assert!(html_raw.contains("Content-Security-Policy"));
    assert!(!html_raw.contains("innerHTML"));
    assert!(!html_raw.contains("https://"));
    assert!(html_raw.len() < 2 * 1024 * 1024);

    // Pass 2: Advisory mode (--fail-on none) -> exit code 0
    let advisory = Command::new(chronos_bin())
        .args([
            "--workspace",
            repo.path().to_str().unwrap(),
            "diff",
            "--base",
            "main",
            "--head",
            "HEAD",
            "--format",
            "json",
            "--ci",
            "--fail-on",
            "none",
        ])
        .output()
        .expect("advisory diff should run");
    assert_eq!(advisory.status.code(), Some(0));

    // Pass 3: Invalid usage -> exit code 2
    let usage_err = Command::new(chronos_bin())
        .args([
            "--workspace",
            repo.path().to_str().unwrap(),
            "diff",
            "--format",
            "invalid-fmt",
        ])
        .output()
        .expect("usage err diff should run");
    assert_eq!(usage_err.status.code(), Some(2));
}

#[test]
fn test_export_html_dogfood_chronos_workspace_under_2mb_and_adr004_15_tools() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root");
    let tmp = TempDir::new().unwrap();
    let html_out = tmp.path().join("chronos-arch.html");

    let exp = Command::new(chronos_bin())
        .args([
            "--workspace",
            repo_root.to_str().unwrap(),
            "export",
            "--html",
            "-o",
            html_out.to_str().unwrap(),
            "--max-files",
            "2000",
        ])
        .output()
        .expect("chronos export --html should run");

    assert!(
        exp.status.success(),
        "chronos export --html failed: {}",
        String::from_utf8_lossy(&exp.stderr)
    );

    let html = std::fs::read_to_string(&html_out).unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("Content-Security-Policy"));
    assert!(!html.contains("innerHTML"));
    assert!(!html.contains("<script src"));
    assert!(!html.contains("<link "));
    let without_svg_ns = html.replace("http://www.w3.org/2000/svg", "");
    assert!(!without_svg_ns.contains("http://"));
    assert!(!without_svg_ns.contains("https://"));
    assert!(
        html.len() < 2 * 1024 * 1024,
        "CHRONOS-AGENT HTML export must be < 2 MB, got {} bytes",
        html.len()
    );

    // ADR-004 gate: canonical MCP tool count must stay strictly at 15 (12 --readonly)
    assert_eq!(
        chronos_core::registry::ToolRegistry::specs(true).len(),
        15,
        "ADR-004 violation: canonical MCP tool count drifted from 15"
    );
    assert_eq!(
        chronos_core::registry::ToolRegistry::specs(false).len(),
        12,
        "ADR-004 violation: readonly MCP tool count drifted from 12"
    );
}

//! # Zero-Shell-Injection Polyglot Verification Runner
//!
//! Translates `SelectedTest` entries into minimal, strictly argv-separated
//! `tokio::process::Command` invocations (NEVER `sh -c`, `cmd /C`, or `split_whitespace()`).
//!
//! Guarantees `kill_on_drop(true)`, bounded timeout (`1..=1800s`), UTF-8-safe streaming
//! output cap (`64 KiB` default), and zero-test false-pass guards.
//! **Grandchild cleanup limitation:** `kill_on_drop(true)` / `child.kill()` terminates only
//! the direct test-runner PID; detached grandchildren may outlive timeout on platforms
//! without process-group or Job Object teardown.

use crate::verify::selector::SelectedTest;
use anyhow::{bail, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;
use tokio::time::timeout;

pub const DEFAULT_TIMEOUT_SECS: u64 = 120;
pub const MAX_TIMEOUT_SECS: u64 = 1800;
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;
const MAX_TEST_NAME_LEN: usize = 200;

/// Argv-only planned verification command (never passed through a shell).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedCommand {
    pub language: String,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: String,
    pub tests: Vec<String>,
}

/// Parsed test execution counts across polyglot runners.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedTestCounts {
    pub executed: usize,
    pub passed: usize,
    pub failed: usize,
    pub skipped: usize,
    pub zero_tests_explicit: bool,
}

/// Result of executing a single `PlannedCommand`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandExecutionResult {
    pub command: PlannedCommand,
    pub exit_code: Option<i32>,
    pub duration_ms: u64,
    pub timed_out: bool,
    pub spawn_error: Option<String>,
    pub output_truncated: bool,
    pub stdout: String,
    pub stderr: String,
    pub counts: ParsedTestCounts,
}

impl CommandExecutionResult {
    pub fn succeeded(&self) -> bool {
        !self.timed_out && self.spawn_error.is_none() && self.exit_code == Some(0) && self.counts.failed == 0
    }

    fn failed_early(cmd: &PlannedCommand, start: Instant, timed_out: bool, spawn_error: Option<String>, stderr: String) -> Self {
        Self {
            command: cmd.clone(), exit_code: None, duration_ms: start.elapsed().as_millis() as u64,
            timed_out, spawn_error, output_truncated: false, stdout: String::new(), stderr,
            counts: ParsedTestCounts::default(),
        }
    }
}

/// Validate a Rust Cargo package name (`^[A-Za-z0-9][A-Za-z0-9_-]*$`).
pub fn validate_rust_package_name(name: &str) -> Result<()> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]*$").expect("re"));
    if name.len() > 128 || !re.is_match(name) { bail!("Invalid Rust package name '{name}'"); }
    Ok(())
}

/// Validate a printable Jest/Vitest test name (allows spaces/punctuation; rejects controls, leading `-`, `> 200` bytes).
pub fn validate_js_test_name(name: &str) -> Result<()> {
    validate_safe_arg(name, "JS/TS test name")
}

fn validate_safe_arg(arg: &str, label: &str) -> Result<()> {
    if arg.is_empty() || arg.len() > MAX_TEST_NAME_LEN { bail!("{label} must be 1..={MAX_TEST_NAME_LEN} bytes"); }
    if arg.starts_with('-') { bail!("{label} '{arg}' cannot start with '-'"); }
    if arg.chars().any(|c| c.is_control() || matches!(c, '\0' | '\r' | '\n')) {
        bail!("{label} contains disallowed control characters");
    }
    Ok(())
}

/// Translate `py_parser.rs` `Class.test_x` dot notation into pytest `file.py::Class::test_x`.
pub fn translate_python_test_node(rel_file: &str, test_name: &str) -> Result<String> {
    let clean_file = rel_file.replace('\\', "/");
    if clean_file.is_empty() || clean_file.starts_with('-')
        || clean_file.chars().any(|c| c.is_control() || matches!(c, '\0' | '\r' | '\n'))
        || clean_file.split('/').any(|s| s == "..")
    {
        bail!("Invalid Python test file path '{rel_file}'");
    }
    if test_name.is_empty() { return Ok(clean_file); }
    validate_safe_arg(test_name, "Python test name")?;
    Ok(format!("{clean_file}::{}", test_name.replace('.', "::")))
}

/// Strip outer `it(...)` / `test(...)` / `describe(...)` wrapper produced by `ts_parser.rs`.
pub fn unwrap_js_test_label(label: &str) -> &str {
    ["it(", "test(", "describe("].into_iter()
        .find_map(|pfx| label.strip_prefix(pfx).and_then(|r| r.strip_suffix(')')))
        .unwrap_or(label)
}

/// Build an escaped regex `-t` pattern for Jest/Vitest (safe against spaces and metacharacters).
pub fn escape_js_test_pattern(names: &[String]) -> Result<String> {
    let mut parts = Vec::with_capacity(names.len());
    for raw in names {
        let inner = unwrap_js_test_label(raw);
        validate_js_test_name(inner)?;
        parts.push(regex::escape(inner));
    }
    Ok(format!("(?:{})", parts.join("|")))
}

fn strip_windows_verbatim(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") { return PathBuf::from(format!(r"\\{rest}")); }
        if let Some(rest) = s.strip_prefix(r"\\?\") { return PathBuf::from(rest); }
    }
    path
}

fn canonical_inside(canon_root: &Path, candidate: &Path) -> Option<PathBuf> {
    let canon_cand = std::fs::canonicalize(candidate).ok()?;
    canon_cand.starts_with(canon_root).then(|| strip_windows_verbatim(canon_cand))
}

fn read_pkg_bin_entry(pkg_dir: &Path, bin_name: &str) -> Option<PathBuf> {
    let val: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(pkg_dir.join("package.json")).ok()?).ok()?;
    let bin = val.get("bin")?;
    let rel = bin.as_str().or_else(|| bin.get(bin_name)?.as_str())?;
    (!rel.starts_with('-') && !rel.contains('\0')).then(|| pkg_dir.join(rel))
}

/// Walk up from `test_file`'s nearest `package.json` to `workspace_root` to find a hoisted
/// Vitest/Jest JS entrypoint (`node_modules/...`), allowing pnpm symlinks inside `workspace_root`.
pub fn resolve_js_test_runner(workspace_root: &Path, test_file: &Path) -> Result<(String, PathBuf)> {
    let canon_ws = std::fs::canonicalize(workspace_root).unwrap_or_else(|_| workspace_root.to_path_buf());
    let start_dir = if test_file.is_absolute() {
        test_file.parent().unwrap_or(workspace_root).to_path_buf()
    } else {
        workspace_root.join(test_file).parent().unwrap_or(workspace_root).to_path_buf()
    };
    let mut walk = find_up_marker(&start_dir, workspace_root, &canon_ws, "package.json")
        .unwrap_or_else(|| workspace_root.to_path_buf());
    loop {
        let nm = walk.join("node_modules");
        if nm.is_dir() {
            for (name, entry, pkg) in [
                ("vitest", nm.join("vitest/vitest.mjs"), nm.join("vitest")),
                ("jest", nm.join("jest/bin/jest.js"), nm.join("jest")),
            ] {
                if entry.is_file() {
                    if let Some(safe) = canonical_inside(&canon_ws, &entry) { return Ok((name.to_string(), safe)); }
                }
                if let Some(bin) = read_pkg_bin_entry(&pkg, name).filter(|p| p.is_file()) {
                    if let Some(safe) = canonical_inside(&canon_ws, &bin) { return Ok((name.to_string(), safe)); }
                }
            }
        }
        if walk == workspace_root || walk == canon_ws { break; }
        match walk.parent() { Some(p) => walk = p.to_path_buf(), None => break }
    }
    bail!("No workspace-confined vitest/jest JS entrypoint found inside node_modules")
}

fn find_up_marker(start: &Path, ws: &Path, canon_ws: &Path, marker: &str) -> Option<PathBuf> {
    let mut cur = start;
    loop {
        if cur.join(marker).is_file() { return Some(cur.to_path_buf()); }
        if cur == ws || cur == canon_ws { break; }
        cur = cur.parent()?;
    }
    None
}

fn find_nearest_file(ws: &Path, rel_file: &str, marker: &str) -> Option<PathBuf> {
    let full = ws.join(rel_file);
    let canon = std::fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
    find_up_marker(full.parent().unwrap_or(ws), ws, &canon, marker)
        .or_else(|| ws.join(marker).is_file().then(|| ws.to_path_buf()))
}

fn parse_cargo_package_name(cargo_toml: &Path) -> Option<String> {
    let text = std::fs::read_to_string(cargo_toml).ok()?;
    let mut in_pkg = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') && line.ends_with(']') { in_pkg = line == "[package]"; continue; }
        if in_pkg {
            if let Some((k, v)) = line.split_once('=') {
                let val = v.trim().trim_matches(['"', '\'']);
                if k.trim() == "name" && validate_rust_package_name(val).is_ok() { return Some(val.to_string()); }
            }
        }
    }
    None
}

fn which_binary(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else { return false; };
    std::env::split_paths(&path_var).any(|dir| {
        #[cfg(windows)]
        {
            dir.join(name).is_file() || dir.join(format!("{name}.exe")).is_file()
        }
        #[cfg(not(windows))]
        {
            dir.join(name).is_file()
        }
    })
}

fn lang_for_test_file(rel_file: &str) -> &'static str {
    match Path::new(rel_file).extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("rs") => "rust",
        Some("py") => "python",
        Some("ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs") => "js",
        Some("go") => "go",
        Some("java") => "java",
        Some("c" | "cc" | "cpp" | "cxx") => "cpp",
        _ => "unknown",
    }
}

type RustTargetGroup = (PathBuf, Option<String>, &'static str, Option<String>);

fn plan_rust(ws: &Path, tests: &[&SelectedTest], out: &mut Vec<PlannedCommand>) {
    let mut groups: BTreeMap<RustTargetGroup, BTreeSet<String>> = BTreeMap::new();
    for t in tests {
        let crate_dir = find_nearest_file(ws, &t.test_file, "Cargo.toml").unwrap_or_else(|| ws.to_path_buf());
        let pkg = parse_cargo_package_name(&crate_dir.join("Cargo.toml"));
        let rel = ws.join(&t.test_file).strip_prefix(&crate_dir)
            .map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_else(|_| t.test_file.replace('\\', "/"));
        let (flag, target) = if let Some(rest) = rel.strip_prefix("tests/") {
            let stem = Path::new(rest).file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if validate_rust_package_name(stem).is_ok() { ("--test", Some(stem.to_string())) } else { ("--all-targets", None) }
        } else if rel == "src/main.rs" {
            pkg.clone().map_or(("--all-targets", None), |p| ("--bin", Some(p)))
        } else if let Some(rest) = rel.strip_prefix("src/bin/") {
            let stem = Path::new(rest).file_stem().and_then(|s| s.to_str()).unwrap_or("");
            if validate_rust_package_name(stem).is_ok() { ("--bin", Some(stem.to_string())) } else { ("--all-targets", None) }
        } else if crate_dir.join("src/lib.rs").is_file() { ("--lib", None) } else { ("--all-targets", None) };
        let entry = groups.entry((crate_dir, pkg, flag, target)).or_default();
        if !t.is_file_level && !t.test_name.is_empty() && validate_safe_arg(&t.test_name, "Rust test").is_ok() {
            entry.insert(t.test_name.clone());
        }
    }
    for ((crate_dir, pkg, flag, target), filters) in groups {
        let mut args = vec!["test".to_string()];
        if let Some(p) = pkg { args.extend(["-p".to_string(), p]); }
        args.push(flag.to_string());
        if let Some(t) = target { args.push(t); }
        if !filters.is_empty() { args.push("--".to_string()); args.extend(filters.iter().cloned()); }
        out.push(PlannedCommand {
            language: "rust".into(), program: "cargo".into(), args,
            cwd: crate_dir.to_string_lossy().to_string(), tests: filters.into_iter().collect(),
        });
    }
}

fn plan_python(ws: &Path, tests: &[&SelectedTest], out: &mut Vec<PlannedCommand>, unknowns: &mut Vec<String>) {
    let mut node_ids = BTreeSet::new();
    for t in tests {
        let name = if t.is_file_level { "" } else { t.test_name.as_str() };
        match translate_python_test_node(&t.test_file, name) {
            Ok(id) => { node_ids.insert(id); }
            Err(e) => unknowns.push(format!("Skipped unsafe Python test target: {e}")),
        }
    }
    if !node_ids.is_empty() {
        let (program, mut args) = if ws.join("uv.lock").is_file() && which_binary("uv") {
            ("uv", vec!["run".into(), "pytest".into()])
        } else { ("pytest", Vec::new()) };
        args.push("--".into());
        args.extend(node_ids.iter().cloned());
        out.push(PlannedCommand {
            language: "python".into(), program: program.into(), args,
            cwd: ws.to_string_lossy().to_string(), tests: node_ids.into_iter().collect(),
        });
    }
}

fn plan_js(ws: &Path, tests: &[&SelectedTest], out: &mut Vec<PlannedCommand>, fallbacks: &mut Vec<String>, unknowns: &mut Vec<String>) {
    let (mut files, mut names, mut sample) = (BTreeSet::new(), BTreeSet::new(), None);
    for t in tests {
        if validate_safe_arg(&t.test_file, "JS/TS test file").is_ok() {
            sample.get_or_insert_with(|| PathBuf::from(&t.test_file));
            files.insert(t.test_file.clone());
        }
        if !t.is_file_level && !t.test_name.is_empty() { names.insert(t.test_name.clone()); }
    }
    if let Some(sample_file) = sample {
        match resolve_js_test_runner(ws, &sample_file) {
            Ok((kind, entry)) => {
                let mut args = vec![entry.to_string_lossy().to_string(), if kind == "vitest" { "run" } else { "--runInBand" }.into()];
                let name_vec: Vec<String> = names.into_iter().collect();
                if !name_vec.is_empty() {
                    match escape_js_test_pattern(&name_vec) {
                        Ok(pat) => args.extend(["-t".into(), pat]),
                        Err(e) => unknowns.push(format!("Dropped unsafe JS/TS -t filter: {e}")),
                    }
                }
                if kind == "jest" { args.push("--".into()); }
                args.extend(files.iter().cloned());
                out.push(PlannedCommand {
                    language: kind, program: "node".into(), args,
                    cwd: ws.to_string_lossy().to_string(),
                    tests: if name_vec.is_empty() { files.into_iter().collect() } else { name_vec },
                });
            }
            Err(e) => { unknowns.push(e.to_string()); fallbacks.push("npm test".into()); }
        }
    }
}

fn plan_go_java_cpp(ws: &Path, lang: &str, tests: &[&SelectedTest], out: &mut Vec<PlannedCommand>, unknowns: &mut Vec<String>) {
    static GO_RE: OnceLock<Regex> = OnceLock::new();
    static JAVA_RE: OnceLock<Regex> = OnceLock::new();
    match lang {
        "go" => {
            let re = GO_RE.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("re"));
            let mut pkgs: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
            for t in tests {
                if validate_safe_arg(&t.test_file, "Go test file").is_err() || t.test_file.split(['/', '\\']).any(|s| s == "..") {
                    unknowns.push(format!("Skipped unsafe Go test file '{}'", t.test_file)); continue;
                }
                let parent = Path::new(&t.test_file).parent().map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                let entry = pkgs.entry(if parent.is_empty() { ".".into() } else { format!("./{parent}") }).or_default();
                if !t.is_file_level && re.is_match(&t.test_name) { entry.insert(regex::escape(&t.test_name)); }
            }
            for (pkg, names) in pkgs {
                let list: Vec<String> = names.into_iter().collect();
                let mut args = vec!["test".into(), pkg];
                if !list.is_empty() { args.extend(["-run".into(), format!("^({})$", list.join("|"))]); }
                out.push(PlannedCommand { language: "go".into(), program: "go".into(), args, cwd: ws.to_string_lossy().to_string(), tests: list });
            }
        }
        "java" => {
            let re = JAVA_RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_.$#]+$").expect("re"));
            let mut sels = BTreeSet::new();
            for t in tests {
                if validate_safe_arg(&t.test_file, "Java test file").is_err() || t.test_file.split(['/', '\\']).any(|s| s == "..") {
                    unknowns.push(format!("Skipped unsafe Java test file '{}'", t.test_file)); continue;
                }
                let stem = Path::new(&t.test_file).file_stem().and_then(|s| s.to_str()).unwrap_or("");
                let sel = if !t.is_file_level && re.is_match(&t.test_name) && !stem.is_empty() { format!("{stem}#{}", t.test_name) } else { stem.to_string() };
                if !sel.is_empty() && re.is_match(&sel) { sels.insert(sel); }
            }
            if sels.is_empty() { return; }
            let list: Vec<String> = sels.into_iter().collect();
            if ws.join("mvnw").is_file() || ws.join("pom.xml").is_file() {
                let prog = if cfg!(not(windows)) && ws.join("mvnw").is_file() { "./mvnw" } else { "mvn" };
                out.push(PlannedCommand { language: "java".into(), program: prog.into(), args: vec!["test".into(), format!("-Dtest={}", list.join(","))], cwd: ws.to_string_lossy().to_string(), tests: list });
            } else if ws.join("gradlew").is_file() || ws.join("build.gradle").is_file() || ws.join("build.gradle.kts").is_file() {
                let prog = if cfg!(not(windows)) && ws.join("gradlew").is_file() { "./gradlew" } else { "gradle" };
                let mut args = vec!["test".into()];
                for s in &list { args.extend(["--tests".into(), s.replace('#', ".")]); }
                out.push(PlannedCommand { language: "java".into(), program: prog.into(), args, cwd: ws.to_string_lossy().to_string(), tests: list });
            } else {
                unknowns.push("Java tests selected but no pom.xml or build.gradle found".into());
            }
        }
        _ => {
            let names: BTreeSet<String> = tests.iter().filter(|t| !t.is_file_level && validate_safe_arg(&t.test_name, "CTest").is_ok())
                .map(|t| regex::escape(&t.test_name)).collect();
            let list: Vec<String> = names.into_iter().collect();
            let mut args = vec!["--output-on-failure".into()];
            if !list.is_empty() { args.extend(["-R".into(), format!("^(?:{})$", list.join("|"))]); }
            out.push(PlannedCommand { language: "cpp".into(), program: "ctest".into(), args, cwd: ws.to_string_lossy().to_string(), tests: list });
        }
    }
}

/// Build strictly argv-separated `PlannedCommand`s grouped per language/package/target.
pub fn plan_commands(workspace_root: &Path, selected: &[SelectedTest]) -> (Vec<PlannedCommand>, Vec<String>, Vec<String>) {
    let (mut commands, mut fallbacks, mut unknowns) = (Vec::new(), Vec::new(), Vec::new());
    let mut by_lang: BTreeMap<&'static str, Vec<&SelectedTest>> = BTreeMap::new();
    for t in selected { by_lang.entry(lang_for_test_file(&t.test_file)).or_default().push(t); }
    for (lang, tests) in by_lang {
        match lang {
            "rust" => plan_rust(workspace_root, &tests, &mut commands),
            "python" => plan_python(workspace_root, &tests, &mut commands, &mut unknowns),
            "js" => plan_js(workspace_root, &tests, &mut commands, &mut fallbacks, &mut unknowns),
            "go" | "java" | "cpp" => plan_go_java_cpp(workspace_root, lang, &tests, &mut commands, &mut unknowns),
            _ => unknowns.push("One or more selected tests use an unsupported runner extension".into()),
        }
    }
    (commands, fallbacks, unknowns)
}

/// Strip ANSI CSI escape codes so test summary regexes match colored runner output.
pub fn strip_ansi(input: &str) -> String {
    static ANSI_RE: OnceLock<Regex> = OnceLock::new();
    ANSI_RE.get_or_init(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").expect("re")).replace_all(input, "").to_string()
}

/// Truncate raw bytes at a UTF-8 codepoint boundary without exceeding `max_bytes`.
pub fn utf8_safe_truncate_bytes(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    if bytes.len() <= max_bytes { return (String::from_utf8_lossy(bytes).to_string(), false); }
    let slice = &bytes[..max_bytes];
    let text = match std::str::from_utf8(slice) {
        Ok(s) => s.to_string(),
        Err(e) if e.error_len().is_none() => String::from_utf8_lossy(&slice[..e.valid_up_to()]).to_string(),
        Err(_) => String::from_utf8_lossy(slice).to_string(),
    };
    (text, true)
}

/// Parse executed/passed/failed/skipped counts; `0 executed` never counts as passing.
pub fn parse_test_counts(language: &str, stdout: &str, stderr: &str) -> ParsedTestCounts {
    let clean = strip_ansi(&format!("{stdout}\n{stderr}"));
    let mut c = ParsedTestCounts::default();
    match language {
        "rust" => {
            static RE_RUN: OnceLock<Regex> = OnceLock::new();
            static RE_RES: OnceLock<Regex> = OnceLock::new();
            let running: usize = RE_RUN.get_or_init(|| Regex::new(r"running\s+(\d+)\s+tests?").expect("re"))
                .captures_iter(&clean).map(|cap| cap[1].parse::<usize>().unwrap_or(0)).sum();
            for cap in RE_RES.get_or_init(|| Regex::new(r"test result:\s+\w+\.\s+(\d+)\s+passed;\s+(\d+)\s+failed;\s+(\d+)\s+ignored").expect("re")).captures_iter(&clean) {
                c.passed += cap[1].parse::<usize>().unwrap_or(0);
                c.failed += cap[2].parse::<usize>().unwrap_or(0);
                c.skipped += cap[3].parse::<usize>().unwrap_or(0);
            }
            c.executed = c.passed + c.failed;
            c.zero_tests_explicit = running == 0 && c.executed == 0;
        }
        "python" => {
            static RE_PY: OnceLock<Regex> = OnceLock::new();
            for cap in RE_PY.get_or_init(|| Regex::new(r"(\d+)\s+(passed|failed|errors?|skipped|xfailed|xpassed)\b").expect("re")).captures_iter(&clean) {
                let n = cap[1].parse::<usize>().unwrap_or(0);
                match &cap[2] { "passed" | "xfailed" | "xpassed" => c.passed += n, "failed" | "error" | "errors" => c.failed += n, _ => c.skipped += n }
            }
            c.executed = c.passed + c.failed;
            c.zero_tests_explicit = c.executed == 0 || clean.contains("no tests ran") || clean.contains("collected 0 items");
        }
        "vitest" | "jest" => {
            static RE_LINE: OnceLock<Regex> = OnceLock::new();
            static RE_CNT: OnceLock<Regex> = OnceLock::new();
            let re_cnt = RE_CNT.get_or_init(|| Regex::new(r"(\d+)\s+(passed|failed|skipped)\b").expect("re"));
            for m in RE_LINE.get_or_init(|| Regex::new(r"(?m)^\s*Tests:?\s+.*$").expect("re")).find_iter(&clean) {
                for cap in re_cnt.captures_iter(m.as_str()) {
                    let n = cap[1].parse::<usize>().unwrap_or(0);
                    match &cap[2] { "passed" => c.passed += n, "failed" => c.failed += n, _ => c.skipped += n }
                }
            }
            c.executed = c.passed + c.failed;
            c.zero_tests_explicit = c.executed == 0 || clean.contains("No tests found");
        }
        "go" => {
            c.passed = clean.matches("--- PASS:").count();
            c.failed = clean.matches("--- FAIL:").count();
            c.skipped = clean.matches("--- SKIP:").count();
            c.executed = c.passed + c.failed;
            c.zero_tests_explicit = c.executed == 0 || clean.contains("[no tests to run]");
        }
        "java" => {
            static RE_MVN: OnceLock<Regex> = OnceLock::new();
            static RE_GRADLE: OnceLock<Regex> = OnceLock::new();
            for cap in RE_MVN.get_or_init(|| Regex::new(r"Tests run:\s*(\d+),\s*Failures:\s*(\d+),\s*Errors:\s*(\d+),\s*Skipped:\s*(\d+)").expect("re")).captures_iter(&clean) {
                let (tot, f, s) = (cap[1].parse::<usize>().unwrap_or(0), cap[2].parse::<usize>().unwrap_or(0) + cap[3].parse::<usize>().unwrap_or(0), cap[4].parse::<usize>().unwrap_or(0));
                c.failed += f; c.skipped += s; c.passed += tot.saturating_sub(f + s);
            }
            if c.passed == 0 && c.failed == 0 {
                for cap in RE_GRADLE.get_or_init(|| Regex::new(r"(\d+)\s+tests?\s+completed(?:,\s*(\d+)\s+failed)?").expect("re")).captures_iter(&clean) {
                    let (tot, f) = (cap[1].parse::<usize>().unwrap_or(0), cap.get(2).and_then(|m| m.as_str().parse::<usize>().ok()).unwrap_or(0));
                    c.failed += f; c.passed += tot.saturating_sub(f);
                }
            }
            c.executed = c.passed + c.failed;
            c.zero_tests_explicit = c.executed == 0;
        }
        "cpp" => {
            static RE_CTEST: OnceLock<Regex> = OnceLock::new();
            if let Some(cap) = RE_CTEST.get_or_init(|| Regex::new(r"(\d+)%\s+tests passed,\s*(\d+)\s+tests?\s+failed out of\s+(\d+)").expect("re")).captures(&clean) {
                let (f, tot) = (cap[2].parse::<usize>().unwrap_or(0), cap[3].parse::<usize>().unwrap_or(0));
                c.failed = f; c.passed = tot.saturating_sub(f);
            }
            c.executed = c.passed + c.failed;
            c.zero_tests_explicit = c.executed == 0 || clean.contains("No tests were found");
        }
        _ => {}
    }
    c
}

async fn drain_capped<R: AsyncRead + Unpin>(mut reader: R, cap: usize) -> (String, bool) {
    let (mut kept, mut buf, mut truncated) = (Vec::new(), [0u8; 4096], false);
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 { break; }
        if kept.len() < cap {
            let take = n.min(cap - kept.len());
            kept.extend_from_slice(&buf[..take]);
            truncated |= take < n;
        } else { truncated = true; }
    }
    let (text, cut) = utf8_safe_truncate_bytes(&kept, cap);
    (text, truncated || cut)
}

/// Execute all `PlannedCommand`s sequentially with `kill_on_drop(true)`, timeout, and UTF-8 capped output.
pub async fn execute_commands(commands: &[PlannedCommand], timeout_secs: u64, max_output_bytes: usize) -> (Vec<CommandExecutionResult>, Vec<String>) {
    let (eff_timeout, eff_cap) = (timeout_secs.clamp(1, MAX_TIMEOUT_SECS), max_output_bytes.clamp(1024, MAX_OUTPUT_BYTES));
    let (mut results, mut notes) = (Vec::with_capacity(commands.len()), Vec::new());
    for cmd_spec in commands {
        let start = Instant::now();
        let mut cmd = Command::new(&cmd_spec.program);
        cmd.args(&cmd_spec.args).current_dir(&cmd_spec.cwd)
            .stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => { results.push(CommandExecutionResult::failed_early(cmd_spec, start, false, Some(format!("Failed to spawn '{}': {e}", cmd_spec.program)), String::new())); continue; }
        };
        let (out_pipe, err_pipe) = (child.stdout.take(), child.stderr.take());
        let run_fut = async {
            let out_f = async { match out_pipe { Some(p) => drain_capped(p, eff_cap).await, None => (String::new(), false) } };
            let err_f = async { match err_pipe { Some(p) => drain_capped(p, eff_cap).await, None => (String::new(), false) } };
            tokio::join!(out_f, err_f, child.wait())
        };
        match timeout(Duration::from_secs(eff_timeout), run_fut).await {
            Ok(((stdout, ot), (stderr, et), Ok(status))) => {
                let counts = parse_test_counts(&cmd_spec.language, &stdout, &stderr);
                results.push(CommandExecutionResult {
                    command: cmd_spec.clone(), exit_code: status.code(), duration_ms: start.elapsed().as_millis() as u64,
                    timed_out: false, spawn_error: None, output_truncated: ot || et, stdout, stderr, counts,
                });
            }
            Ok((_, _, Err(e))) => results.push(CommandExecutionResult::failed_early(cmd_spec, start, false, Some(format!("Process wait error: {e}")), String::new())),
            Err(_) => {
                let _ = child.kill().await;
                notes.push(format!("Command '{}' timed out after {eff_timeout}s; direct PID killed via kill_on_drop/kill (detached grandchildren may outlive termination without job-object/process-group teardown).", cmd_spec.program));
                results.push(CommandExecutionResult::failed_early(cmd_spec, start, true, None, format!("TIMEOUT after {eff_timeout}s")));
            }
        }
    }
    (results, notes)
}

//! # Hardened Git Diff Scoping & Unified Diff Parser
//!
//! Shared git diff execution, ref/path validation, and unified diff parsing for both
//! `chronos diff` (`git_diff.rs`) and `chronos verify` (`verify::selector`).
//!
//! Security invariants:
//! - Never invokes shell wrappers (`sh -c`, `cmd /C`); always calls `Command::new("git").args(...)`.
//! - Rejects leading `-`, ASCII whitespace/control chars (incl. `\0`), `:`, and `..` on single
//!   git refs (`--base`, `--head`, `--commit`, both halves of `--range`, and `git_show_file`).
//! - Passes `--no-ext-diff --no-textconv` and `--` separators to block option/diff-driver injection.
//! - Parses `diff --git`, `---`/`+++`, and `rename from`/`rename to` safely on paths containing
//!   `" b/"`, trailing `\t` on spaced paths, and Git C-quoted escapes (incl. octal UTF-8).

use crate::blast_radius::diff_report::DiffChangeType;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

pub const EMPTY_TREE_SHA: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
const MAX_UNTRACKED_SCAN_BYTES: u64 = 2 * 1024 * 1024;
const DIFF_HARDEN_FLAGS: [&str; 3] = ["--no-ext-diff", "--no-textconv", "--unified=3"];

/// Resolved git comparison scope for `chronos diff` and `chronos verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GitScope {
    Unstaged,
    Staged,
    Commit(String),
    Range { base: String, head: String, two_dot: bool },
}

impl GitScope {
    pub fn three_dot(base: impl Into<String>, head: impl Into<String>) -> Result<Self> {
        Ok(Self::Range { base: validate_git_ref(&base.into())?, head: validate_git_ref(&head.into())?, two_dot: false })
    }

    pub fn two_dot(base: impl Into<String>, head: impl Into<String>) -> Result<Self> {
        Ok(Self::Range { base: validate_git_ref(&base.into())?, head: validate_git_ref(&head.into())?, two_dot: true })
    }

    /// Resolve CLI scope flags into a validated `GitScope`.
    pub fn resolve_cli(
        staged: bool,
        commit: Option<String>,
        range: Option<String>,
        base: Option<String>,
        head: Option<String>,
    ) -> Result<Self> {
        if let Some(sha) = commit {
            return Ok(Self::Commit(validate_git_ref(&sha).context("Invalid --commit ref")?));
        }
        if let Some(b) = base {
            let valid_b = validate_git_ref(&b).context("Invalid --base ref")?;
            let valid_h = match head {
                Some(h) if !h.trim().is_empty() => validate_git_ref(&h).context("Invalid --head ref")?,
                _ => "HEAD".to_string(),
            };
            return Ok(Self::Range { base: valid_b, head: valid_h, two_dot: false });
        }
        if let Some(r) = range {
            let (valid_b, valid_h, two_dot) = parse_range(&r)?;
            return Ok(Self::Range { base: valid_b, head: valid_h, two_dot });
        }
        Ok(if staged { Self::Staged } else { Self::Unstaged })
    }
}

/// A single unified diff hunk header (`@@ -old_start,old_count +new_start,new_count @@`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedHunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
}

/// Per-file parsed diff metadata (AST and non-AST files, incl. 0-hunk renames and untracked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub change_type: DiffChangeType,
    pub is_rename: bool,
    pub is_untracked: bool,
    pub hunks: Vec<ChangedHunk>,
    pub added_lines: Vec<usize>,
    pub deleted_lines: Vec<usize>,
    /// 1-based line positions in the new file where deletions occurred (for deletion-only hunks).
    pub deletion_anchors: Vec<usize>,
}

impl ChangedFile {
    pub fn primary_rel_path(&self) -> Option<&str> {
        self.new_path.as_deref().or(self.old_path.as_deref())
    }

    /// True if this change overlaps inclusive 1-based span `[start_line, end_line]`.
    pub fn touches_line_range(&self, start_line: usize, end_line: usize) -> bool {
        if (self.is_rename && self.added_lines.is_empty() && self.deletion_anchors.is_empty())
            || (self.is_untracked && self.added_lines.is_empty())
        {
            return true;
        }
        let end = end_line.max(start_line);
        self.added_lines.iter().any(|&ln| ln >= start_line && ln <= end)
            || self.deletion_anchors.iter().any(|&ln| ln >= start_line && ln <= end)
    }
}

/// Output of collecting a scoped git diff, including resolved refs and epistemic warnings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GitScopeResult {
    pub diff_text: String,
    pub diff_spec: String,
    pub base_ref: String,
    pub head_ref: Option<String>,
    pub merge_base: Option<String>,
    pub files: Vec<ChangedFile>,
    pub untracked_files: Vec<String>,
    pub warnings: Vec<String>,
    pub residual_unknowns: Vec<String>,
    pub is_shallow: bool,
    pub unborn_head: bool,
}

impl GitScopeResult {
    #[allow(clippy::too_many_arguments)]
    fn from_diff(
        diff_text: String,
        diff_spec: String,
        base_ref: String,
        head_ref: Option<String>,
        merge_base: Option<String>,
        warnings: Vec<String>,
        residual_unknowns: Vec<String>,
        is_shallow: bool,
        unborn_head: bool,
    ) -> Self {
        let files = parse_unified_diff_files(&diff_text);
        Self {
            diff_text,
            diff_spec,
            base_ref,
            head_ref,
            merge_base,
            files,
            untracked_files: Vec::new(),
            warnings,
            residual_unknowns,
            is_shallow,
            unborn_head,
        }
    }
}

/// Validate a single git ref/SHA token against option, whitespace, control, and range injection.
pub fn validate_git_ref(raw: &str) -> Result<String> {
    if raw.is_empty() { bail!("Git ref cannot be empty"); }
    if raw.chars().any(|c| c.is_ascii_whitespace() || c.is_ascii_control()) {
        bail!("Git ref contains disallowed whitespace or control characters");
    }
    if raw.starts_with('-') { bail!("Git ref '{}' cannot start with '-'", raw); }
    if raw.contains("..") { bail!("Git ref '{}' cannot contain '..' range sequence", raw); }
    if raw.starts_with('.') || raw.ends_with('.') {
        bail!("Git ref '{}' cannot start or end with '.'", raw);
    }
    if raw.contains(':') { bail!("Git ref '{}' cannot contain ':'", raw); }
    Ok(raw.to_string())
}

/// Validate a relative repository path passed to `git show` or confined workspace reads.
pub fn validate_git_rel_path(raw: &str) -> Result<String> {
    if raw.is_empty() { bail!("Git relative path cannot be empty"); }
    if raw.starts_with('-') { bail!("Git relative path '{}' cannot start with '-'", raw); }
    if raw.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        bail!("Git relative path contains disallowed NUL or newline characters");
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        bail!("Git relative path '{}' must not be absolute", raw);
    }
    let b = raw.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        bail!("Git relative path '{}' must not contain a drive prefix", raw);
    }
    let normalized = raw.replace('\\', "/");
    if normalized.split('/').any(|seg| seg == "..") {
        bail!("Git relative path '{}' must not contain '..' traversal", raw);
    }
    Ok(normalized)
}

/// Parse and strictly validate a `<base>...<head>` or `<base>..<head>` range string.
pub fn parse_range(range: &str) -> Result<(String, String, bool)> {
    if range.chars().any(|c| c.is_ascii_whitespace() || c.is_ascii_control()) {
        bail!("Invalid --range: contains disallowed whitespace or control characters");
    }
    for (sep, two_dot, kind) in [("...", false, "3-dot"), ("..", true, "2-dot")] {
        if let Some((b, h)) = range.split_once(sep) {
            if b.is_empty() || h.is_empty() {
                bail!("Invalid {kind} --range '{range}'; expected <base>{sep}<head>");
            }
            let vb = validate_git_ref(b).with_context(|| format!("Invalid base half in {kind} --range"))?;
            let vh = validate_git_ref(h).with_context(|| format!("Invalid head half in {kind} --range"))?;
            return Ok((vb, vh, two_dot));
        }
    }
    bail!("Invalid --range '{}'; expected '<base>...<head>' or '<base>..<head>'", range);
}

pub fn run_git(workspace: &Path, args: &[&str]) -> Result<std::process::Output> {
    let mut full_args = Vec::with_capacity(args.len() + 2);
    full_args.extend(["-c", "core.quotepath=false"]);
    full_args.extend_from_slice(args);
    Command::new("git")
        .args(&full_args)
        .current_dir(workspace)
        .output()
        .context("Failed to execute git — is git installed and this a git repository?")
}

fn run_git_diff_spec(workspace: &Path, cached: bool, spec: Option<&str>, ctx: &str) -> Result<String> {
    let mut args = vec!["diff", DIFF_HARDEN_FLAGS[0], DIFF_HARDEN_FLAGS[1], DIFF_HARDEN_FLAGS[2]];
    if cached { args.push("--cached"); }
    if let Some(s) = spec { args.push(s); }
    args.push("--");
    let out = run_git(workspace, &args)?;
    if !out.status.success() {
        bail!("{ctx}: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn git_ok(workspace: &Path, args: &[&str]) -> bool {
    run_git(workspace, args).map(|o| o.status.success()).unwrap_or(false)
}

fn is_shallow_repo(workspace: &Path) -> bool {
    run_git(workspace, &["rev-parse", "--is-shallow-repository"])
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == "true")
        .unwrap_or(false)
}

fn list_untracked_files(workspace: &Path) -> Result<Vec<String>> {
    let out = run_git(workspace, &["ls-files", "--others", "--exclude-standard", "-z"])?;
    if !out.status.success() {
        return Ok(Vec::new());
    }
    Ok(out
        .stdout
        .split(|&b| b == 0)
        .filter(|raw| !raw.is_empty())
        .map(|raw| String::from_utf8_lossy(raw).replace('\\', "/"))
        .filter(|s| !s.is_empty())
        .collect())
}

fn build_untracked_changed_file(workspace: &Path, rel_path: &str) -> (ChangedFile, Option<String>) {
    let mut warning = None;
    let mut added_lines = Vec::new();
    if let Ok(full_path) = validate_git_rel_path(rel_path).map(|p| workspace.join(p)) {
        if let Ok(meta) = std::fs::metadata(&full_path) {
            if meta.len() <= MAX_UNTRACKED_SCAN_BYTES {
                match std::fs::read_to_string(&full_path) {
                    Ok(content) => added_lines = (1..=content.lines().count()).collect(),
                    Err(_) => warning = Some(format!(
                        "Untracked file '{}' is non-UTF-8 or unreadable; line-level symbol mapping unavailable",
                        rel_path
                    )),
                }
            } else {
                warning = Some(format!(
                    "Untracked file '{}' exceeds {} bytes; skipped full line scan",
                    rel_path, MAX_UNTRACKED_SCAN_BYTES
                ));
            }
        }
    }
    let cf = ChangedFile {
        old_path: None,
        new_path: Some(rel_path.to_string()),
        change_type: DiffChangeType::Added,
        is_rename: false,
        is_untracked: true,
        hunks: Vec::new(),
        added_lines,
        deleted_lines: Vec::new(),
        deletion_anchors: Vec::new(),
    };
    (cf, warning)
}

fn push_warn(warnings: &mut Vec<String>, residual: &mut Vec<String>, msg: String) {
    warnings.push(msg.clone());
    residual.push(msg);
}

/// Execute git diff for `scope` and return parsed `ChangedFile` entries plus epistemic warnings.
pub fn collect_git_scope(workspace: &Path, scope: &GitScope) -> Result<GitScopeResult> {
    let mut warnings = Vec::new();
    let mut residual = Vec::new();
    let is_shallow = is_shallow_repo(workspace);
    let unborn_head = !git_ok(workspace, &["rev-parse", "--verify", "--quiet", "HEAD"]);

    match scope {
        GitScope::Unstaged => {
            let (diff_text, base_ref) = if unborn_head {
                push_warn(&mut warnings, &mut residual, "Unborn HEAD (no commits yet): inspecting staged index plus untracked workspace files".to_string());
                (run_git_diff_spec(workspace, true, None, "git diff --cached failed on unborn HEAD")?, EMPTY_TREE_SHA.to_string())
            } else {
                (run_git_diff_spec(workspace, false, Some("HEAD"), "git diff HEAD failed")?, "HEAD".to_string())
            };
            let mut result = GitScopeResult::from_diff(diff_text, "unstaged".into(), base_ref, None, None, warnings, residual, is_shallow, unborn_head);
            let mut seen: HashSet<String> = result.files.iter().filter_map(|f| f.primary_rel_path().map(str::to_string)).collect();
            result.untracked_files = list_untracked_files(workspace)?;
            for rel in &result.untracked_files {
                if seen.insert(rel.clone()) {
                    let (cf, warn) = build_untracked_changed_file(workspace, rel);
                    if let Some(w) = warn { result.residual_unknowns.push(w); }
                    result.files.push(cf);
                }
            }
            Ok(result)
        }
        GitScope::Staged => {
            let (diff_text, base_ref) = if unborn_head {
                push_warn(&mut warnings, &mut residual, "Unborn HEAD (no commits yet): staged diff compared against empty tree".to_string());
                (run_git_diff_spec(workspace, true, None, "git diff --cached failed")?, EMPTY_TREE_SHA.to_string())
            } else {
                (run_git_diff_spec(workspace, true, Some("HEAD"), "git diff --cached HEAD failed")?, "HEAD".to_string())
            };
            Ok(GitScopeResult::from_diff(diff_text, "staged".into(), base_ref, Some(":INDEX".into()), None, warnings, residual, is_shallow, unborn_head))
        }
        GitScope::Commit(raw_sha) => {
            let sha = validate_git_ref(raw_sha)?;
            let parent = format!("{sha}^");
            if git_ok(workspace, &["rev-parse", "--verify", "--quiet", &parent]) {
                let spec = format!("{parent}..{sha}");
                let diff_text = run_git_diff_spec(workspace, false, Some(&spec), &format!("git diff for commit '{sha}' failed"))?;
                return Ok(GitScopeResult::from_diff(diff_text, format!("commit:{sha}"), parent, Some(sha), None, warnings, residual, is_shallow, unborn_head));
            }
            if is_shallow {
                push_warn(&mut warnings, &mut residual, format!(
                    "Shallow git clone detected: parent commit for '{sha}' is unavailable; refusing to diff EMPTY_TREE_SHA..{sha} to avoid false full-repo diff"
                ));
                return Ok(GitScopeResult::from_diff(String::new(), format!("commit:{sha}"), sha.clone(), Some(sha), None, warnings, residual, true, unborn_head));
            }
            let root_spec = format!("{EMPTY_TREE_SHA}..{sha}");
            let diff_text = run_git_diff_spec(workspace, false, Some(&root_spec), &format!("git diff for root commit '{sha}' failed"))?;
            Ok(GitScopeResult::from_diff(diff_text, format!("commit:{sha}"), EMPTY_TREE_SHA.into(), Some(sha), None, warnings, residual, false, unborn_head))
        }
        GitScope::Range { base: raw_base, head: raw_head, two_dot } => {
            let base = validate_git_ref(raw_base)?;
            let head = validate_git_ref(raw_head)?;
            if *two_dot {
                let spec = format!("{base}..{head}");
                let diff_text = run_git_diff_spec(workspace, false, Some(&spec), &format!("git diff {spec} failed"))?;
                return Ok(GitScopeResult::from_diff(diff_text, spec, base, Some(head), None, warnings, residual, is_shallow, unborn_head));
            }
            let mb_out = run_git(workspace, &["merge-base", "--", &base, &head])?;
            let merge_base = mb_out.status.success()
                .then(|| String::from_utf8_lossy(&mb_out.stdout).trim().to_string())
                .filter(|s| !s.is_empty());
            if let Some(ref mb) = merge_base {
                let three_spec = format!("{base}...{head}");
                if let Ok(diff_text) = run_git_diff_spec(workspace, false, Some(&three_spec), "3-dot failed") {
                    return Ok(GitScopeResult::from_diff(diff_text, three_spec, mb.clone(), Some(head), merge_base, warnings, residual, is_shallow, unborn_head));
                }
            }
            let two_spec = format!("{base}..{head}");
            let diff_text = run_git_diff_spec(workspace, false, Some(&two_spec), &format!("git diff failed for {base}...{head} and {two_spec}"))?;
            push_warn(&mut warnings, &mut residual, format!(
                "Shallow git history: merge-base between '{base}' and '{head}' unavailable; fell back to 2-dot diff ({two_spec})"
            ));
            Ok(GitScopeResult::from_diff(diff_text, two_spec, base, Some(head), None, warnings, residual, is_shallow, unborn_head))
        }
    }
}

/// Decode a Git C-quoted path (handles `\t`, `\n`, `\"`, `\\`, and 3-digit octal UTF-8 escapes).
pub fn decode_git_c_quoted(raw: &str) -> String {
    if !(raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"')) {
        return raw.to_string();
    }
    let bytes = &raw.as_bytes()[1..raw.len() - 1];
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            match bytes[i + 1] {
                b'a' => { out.push(0x07); i += 2; }
                b'b' => { out.push(0x08); i += 2; }
                b'f' => { out.push(0x0c); i += 2; }
                b'n' => { out.push(b'\n'); i += 2; }
                b'r' => { out.push(b'\r'); i += 2; }
                b't' => { out.push(b'\t'); i += 2; }
                b'v' => { out.push(0x0b); i += 2; }
                b'\\' => { out.push(b'\\'); i += 2; }
                b'"' => { out.push(b'"'); i += 2; }
                b'0'..=b'7' if i + 3 < bytes.len() && (b'0'..=b'7').contains(&bytes[i + 2]) && (b'0'..=b'7').contains(&bytes[i + 3]) => {
                    let val = ((bytes[i + 1] - b'0') as u16) * 64 + ((bytes[i + 2] - b'0') as u16) * 8 + ((bytes[i + 3] - b'0') as u16);
                    if val <= 0xff { out.push(val as u8); }
                    i += 4;
                }
                other => { out.push(other); i += 2; }
            }
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn find_closing_quote(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.first() != Some(&b'"') { return None; }
    let mut i = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\\' { i += 2; continue; }
        if bytes[i] == b'"' { return Some(i + 1); }
        i += 1;
    }
    None
}

fn unquote_git_path(raw: &str, strip_prefix: Option<&str>) -> String {
    let candidate = if raw.starts_with('"') {
        decode_git_c_quoted(&raw[..find_closing_quote(raw).unwrap_or(raw.len())])
    } else {
        raw.strip_suffix('\t').unwrap_or(raw).to_string()
    };
    strip_prefix.and_then(|pfx| candidate.strip_prefix(pfx)).unwrap_or(&candidate).replace('\\', "/")
}

fn parse_git_header_paths(line: &str) -> (Option<String>, Option<String>) {
    let Some(rest) = line.strip_prefix("diff --git ") else { return (None, None); };
    if rest.starts_with('"') {
        if let Some(end_a) = find_closing_quote(rest) {
            let old = Some(unquote_git_path(&rest[..end_a], Some("a/")));
            let b_raw = rest[end_a..].strip_prefix(' ').unwrap_or(&rest[end_a..]);
            return (old, (!b_raw.is_empty()).then(|| unquote_git_path(b_raw, Some("b/"))));
        }
    }
    if let Some(a_body) = rest.strip_prefix("a/") {
        for (idx, _) in a_body.match_indices(" \"b/") {
            let b_raw = &a_body[idx + 1..];
            if b_raw.ends_with('"') {
                return (Some(a_body[..idx].replace('\\', "/")), Some(unquote_git_path(b_raw, Some("b/"))));
            }
        }
        for (idx, _) in a_body.match_indices(" b/") {
            if a_body[..idx] == a_body[idx + 3..] {
                let p = a_body[..idx].replace('\\', "/");
                return (Some(p.clone()), Some(p));
            }
        }
        if let Some((a_part, b_part)) = a_body.split_once(" b/") {
            return (Some(a_part.replace('\\', "/")), Some(b_part.replace('\\', "/")));
        }
    }
    (None, None)
}

fn parse_hunk_range(tok: &str) -> Option<(usize, usize)> {
    tok.split_once(',').map_or_else(|| Some((tok.parse().ok()?, 1)), |(s, c)| Some((s.parse().ok()?, c.parse().ok()?)))
}

fn parse_hunk_header(line: &str) -> Option<ChangedHunk> {
    let mut parts = line.strip_prefix("@@ ")?.split_whitespace();
    let (old_start, old_count) = parse_hunk_range(parts.next()?.strip_prefix('-')?)?;
    let (new_start, new_count) = parse_hunk_range(parts.next()?.strip_prefix('+')?)?;
    Some(ChangedHunk { old_start, old_count, new_start, new_count })
}

/// Parse unified git diff text into `ChangedFile` entries (supports 0-hunk renames,
/// C-quoted paths, trailing `\t` spaced paths, and `" b/"` segments).
pub fn parse_unified_diff_files(diff_text: &str) -> Vec<ChangedFile> {
    let (mut files, mut current, mut old_line, mut new_line, mut in_hunk) = (Vec::new(), None, 0usize, 0usize, false);
    for raw_line in diff_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("diff --git ") {
            if let Some(prev) = current.take() { files.push(prev); }
            let (old_path, new_path) = parse_git_header_paths(line);
            current = Some(ChangedFile {
                old_path, new_path, change_type: DiffChangeType::Modified,
                is_rename: false, is_untracked: false,
                hunks: Vec::new(), added_lines: Vec::new(), deleted_lines: Vec::new(), deletion_anchors: Vec::new(),
            });
            (old_line, new_line, in_hunk) = (0, 0, false);
            continue;
        }
        let Some(ref mut cur) = current else { continue; };
        if let Some(rest) = line.strip_prefix("rename from ") {
            in_hunk = false; cur.is_rename = true; cur.old_path = Some(unquote_git_path(rest, None));
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            in_hunk = false; cur.is_rename = true; cur.new_path = Some(unquote_git_path(rest, None));
        } else if line.starts_with("new file mode ") {
            cur.change_type = DiffChangeType::Added;
        } else if line.starts_with("deleted file mode ") {
            cur.change_type = DiffChangeType::Deleted;
        } else if let Some(rest) = line.strip_prefix("--- ") {
            in_hunk = false;
            if rest == "/dev/null" { cur.old_path = None; cur.change_type = DiffChangeType::Added; }
            else { cur.old_path = Some(unquote_git_path(rest, Some("a/"))); }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            in_hunk = false;
            if rest == "/dev/null" { cur.new_path = None; cur.change_type = DiffChangeType::Deleted; }
            else { cur.new_path = Some(unquote_git_path(rest, Some("b/"))); }
        } else if line.starts_with("@@ ") {
            if let Some(hunk) = parse_hunk_header(line) {
                (old_line, new_line, in_hunk) = (hunk.old_start, hunk.new_start, true);
                cur.hunks.push(hunk);
            }
        } else if in_hunk {
            if line.starts_with('+') && !line.starts_with("+++") {
                if cur.new_path.is_some() { cur.added_lines.push(new_line.max(1)); }
                new_line += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                if cur.old_path.is_some() { cur.deleted_lines.push(old_line.max(1)); }
                if cur.new_path.is_some() { cur.deletion_anchors.push(new_line.max(1)); }
                old_line += 1;
            } else if !line.starts_with('\\') {
                old_line += 1;
                new_line += 1;
            }
        }
    }
    if let Some(last) = current.take() { files.push(last); }
    files
}

/// Safely fetch a file at `git_ref` (`:INDEX` or validated ref) using `git show <spec> --`.
pub fn git_show_file(workspace: &Path, git_ref: &str, rel_path: &str) -> Option<String> {
    if git_ref == EMPTY_TREE_SHA { return None; }
    let clean_path = validate_git_rel_path(rel_path).ok()?;
    let spec = if git_ref == ":INDEX" { format!(":{clean_path}") } else { format!("{}:{clean_path}", validate_git_ref(git_ref).ok()?) };
    let out = run_git(workspace, &["show", &spec, "--"]).ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// Read source contents for `rel_path` from `head_ref` or a workspace-confined disk path.
pub fn read_head_source(workspace: &Path, head_ref: Option<&str>, rel_path: &str) -> Option<String> {
    let clean_path = validate_git_rel_path(rel_path).ok()?;
    if let Some(href) = head_ref.filter(|&h| h != "HEAD") {
        if let Some(s) = git_show_file(workspace, href, &clean_path) { return Some(s); }
    }
    if let (Ok(canon_ws), Ok(canon_file)) = (std::fs::canonicalize(workspace), std::fs::canonicalize(workspace.join(&clean_path))) {
        if canon_file.starts_with(&canon_ws) {
            if let Ok(s) = std::fs::read_to_string(&canon_file) { return Some(s); }
        }
    }
    head_ref.and_then(|href| git_show_file(workspace, href, &clean_path))
}

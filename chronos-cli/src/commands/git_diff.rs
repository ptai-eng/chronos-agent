//! # Git Diff Runner & Unified Diff Parser
//!
//! Handles `base...head` merge-base diffs with automatic shallow-clone 2-dot fallback,
//! `-c core.quotepath=false`, deletion-only hunks, `+++ /dev/null` file isolation,
//! and non-AST changed file preservation.

use anyhow::{Context, Result};
use chronos_core::blast_radius::diff_report::DiffChangeType;
use std::path::Path;
use std::process::Command;

pub const EMPTY_TREE_SHA: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Resolved git comparison mode for `chronos diff`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffMode {
    Unstaged,
    Staged,
    Commit(String),
    TwoDot(String, String),
    ThreeDot(String, String),
}

/// Per-file parsed diff metadata (supports both AST and non-AST files).
#[derive(Debug, Clone)]
pub struct ParsedFileDiff {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub change_type: DiffChangeType,
    pub added_lines: Vec<usize>,
    pub deleted_lines: Vec<usize>,
    /// 1-based line positions in the new file where deletions occurred (for deletion-only hunks).
    pub deletion_anchors: Vec<usize>,
}

impl ParsedFileDiff {
    pub fn primary_rel_path(&self) -> Option<&str> {
        self.new_path.as_deref().or(self.old_path.as_deref())
    }
}

/// Output of running `git diff` including resolved refs and shallow-clone warnings.
pub struct GitDiffResult {
    pub diff_text: String,
    pub diff_spec: String,
    pub base_ref: String,
    pub head_ref: Option<String>,
    pub merge_base: Option<String>,
    pub warnings: Vec<String>,
}

/// Resolve CLI scope flags into a concrete `DiffMode`.
pub fn resolve_diff_mode(
    staged: bool,
    commit: Option<String>,
    range: Option<String>,
    base: Option<String>,
    head: Option<String>,
) -> Result<DiffMode> {
    if let Some(sha) = commit {
        let s = sha.trim().to_string();
        if s.is_empty() {
            anyhow::bail!("--commit SHA cannot be empty");
        }
        return Ok(DiffMode::Commit(s));
    }
    if let Some(b) = base {
        let b = b.trim().to_string();
        if b.is_empty() {
            anyhow::bail!("--base ref cannot be empty");
        }
        let h = head
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .unwrap_or_else(|| "HEAD".to_string());
        return Ok(DiffMode::ThreeDot(b, h));
    }
    if let Some(r) = range {
        let trimmed = r.trim();
        if let Some((b, h)) = trimmed.split_once("...") {
            if b.is_empty() || h.is_empty() {
                anyhow::bail!("Invalid 3-dot --range '{}'; expected <base>...<head>", r);
            }
            return Ok(DiffMode::ThreeDot(b.to_string(), h.to_string()));
        }
        if let Some((b, h)) = trimmed.split_once("..") {
            if b.is_empty() || h.is_empty() {
                anyhow::bail!("Invalid 2-dot --range '{}'; expected <base>..<head>", r);
            }
            return Ok(DiffMode::TwoDot(b.to_string(), h.to_string()));
        }
        anyhow::bail!(
            "Invalid --range '{}'; expected '<base>...<head>' or '<base>..<head>'",
            r
        );
    }
    if staged {
        Ok(DiffMode::Staged)
    } else {
        Ok(DiffMode::Unstaged)
    }
}

pub fn run_git(workspace: &Path, args: &[&str]) -> Result<std::process::Output> {
    let mut full_args = vec!["-c", "core.quotepath=false"];
    full_args.extend_from_slice(args);
    Command::new("git")
        .args(&full_args)
        .current_dir(workspace)
        .output()
        .context("Failed to execute git — is git installed and this a git repository?")
}

pub fn fetch_git_diff(workspace: &Path, mode: &DiffMode) -> Result<GitDiffResult> {
    let mut warnings = Vec::new();
    match mode {
        DiffMode::Unstaged => {
            let out = run_git(workspace, &["diff", "HEAD", "--unified=3"])?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                anyhow::bail!("git diff HEAD failed: {}", stderr.trim());
            }
            Ok(GitDiffResult {
                diff_text: String::from_utf8_lossy(&out.stdout).to_string(),
                diff_spec: "unstaged".to_string(),
                base_ref: "HEAD".to_string(),
                head_ref: None,
                merge_base: None,
                warnings,
            })
        }
        DiffMode::Staged => {
            let out = run_git(workspace, &["diff", "--cached", "HEAD", "--unified=3"])?;
            let (diff_text, base_ref) = if out.status.success() {
                (
                    String::from_utf8_lossy(&out.stdout).to_string(),
                    "HEAD".to_string(),
                )
            } else {
                let fallback = run_git(workspace, &["diff", "--cached", "--unified=3"])?;
                if !fallback.status.success() {
                    let stderr = String::from_utf8_lossy(&fallback.stderr);
                    anyhow::bail!("git diff --cached failed: {}", stderr.trim());
                }
                (
                    String::from_utf8_lossy(&fallback.stdout).to_string(),
                    EMPTY_TREE_SHA.to_string(),
                )
            };
            Ok(GitDiffResult {
                diff_text,
                diff_spec: "staged".to_string(),
                base_ref,
                head_ref: Some(":INDEX".to_string()),
                merge_base: None,
                warnings,
            })
        }
        DiffMode::Commit(sha) => {
            let parent = format!("{sha}^");
            let spec = format!("{parent}..{sha}");
            let out = run_git(workspace, &["diff", &spec, "--unified=3"])?;
            if out.status.success() {
                return Ok(GitDiffResult {
                    diff_text: String::from_utf8_lossy(&out.stdout).to_string(),
                    diff_spec: format!("commit:{sha}"),
                    base_ref: parent,
                    head_ref: Some(sha.clone()),
                    merge_base: None,
                    warnings,
                });
            }
            let root_spec = format!("{EMPTY_TREE_SHA}..{sha}");
            let root_out = run_git(workspace, &["diff", &root_spec, "--unified=3"])?;
            if !root_out.status.success() {
                let stderr = String::from_utf8_lossy(&root_out.stderr);
                anyhow::bail!("git diff for commit '{}' failed: {}", sha, stderr.trim());
            }
            Ok(GitDiffResult {
                diff_text: String::from_utf8_lossy(&root_out.stdout).to_string(),
                diff_spec: format!("commit:{sha}"),
                base_ref: EMPTY_TREE_SHA.to_string(),
                head_ref: Some(sha.clone()),
                merge_base: None,
                warnings,
            })
        }
        DiffMode::TwoDot(base, head) => {
            let spec = format!("{base}..{head}");
            let out = run_git(workspace, &["diff", &spec, "--unified=3"])?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                anyhow::bail!("git diff {} failed: {}", spec, stderr.trim());
            }
            Ok(GitDiffResult {
                diff_text: String::from_utf8_lossy(&out.stdout).to_string(),
                diff_spec: spec,
                base_ref: base.clone(),
                head_ref: Some(head.clone()),
                merge_base: None,
                warnings,
            })
        }
        DiffMode::ThreeDot(base, head) => {
            let mb_out = run_git(workspace, &["merge-base", base, head])?;
            let merge_base = if mb_out.status.success() {
                let sha = String::from_utf8_lossy(&mb_out.stdout).trim().to_string();
                if sha.is_empty() { None } else { Some(sha) }
            } else {
                None
            };

            if let Some(ref mb) = merge_base {
                let three_spec = format!("{base}...{head}");
                let out = run_git(workspace, &["diff", &three_spec, "--unified=3"])?;
                if out.status.success() {
                    return Ok(GitDiffResult {
                        diff_text: String::from_utf8_lossy(&out.stdout).to_string(),
                        diff_spec: three_spec,
                        base_ref: mb.clone(),
                        head_ref: Some(head.clone()),
                        merge_base,
                        warnings,
                    });
                }
            }

            let two_spec = format!("{base}..{head}");
            let out = run_git(workspace, &["diff", &two_spec, "--unified=3"])?;
            if !out.status.success() {
                let stderr = String::from_utf8_lossy(&out.stderr);
                anyhow::bail!(
                    "git diff failed for both {}...{} and {}: {}",
                    base,
                    head,
                    two_spec,
                    stderr.trim()
                );
            }
            warnings.push(format!(
                "Shallow git history: merge-base between '{}' and '{}' unavailable; fell back to 2-dot diff ({})",
                base, head, two_spec
            ));
            Ok(GitDiffResult {
                diff_text: String::from_utf8_lossy(&out.stdout).to_string(),
                diff_spec: two_spec,
                base_ref: base.clone(),
                head_ref: Some(head.clone()),
                merge_base: None,
                warnings,
            })
        }
    }
}

fn parse_git_header_paths(line: &str) -> (Option<String>, Option<String>) {
    let rest = match line.strip_prefix("diff --git ") {
        Some(r) => r,
        None => return (None, None),
    };
    if let Some((a_part, b_part)) = rest.split_once(" b/") {
        let old = a_part.strip_prefix("a/").map(|s| s.replace('\\', "/"));
        let new = Some(b_part.replace('\\', "/"));
        return (old, new);
    }
    (None, None)
}

fn parse_hunk_starts(line: &str) -> Option<(usize, usize)> {
    let after_at = line.strip_prefix("@@ ")?;
    let mut parts = after_at.split_whitespace();
    let old_tok = parts.next()?.strip_prefix('-')?;
    let new_tok = parts.next()?.strip_prefix('+')?;
    let old_start = old_tok.split(',').next()?.parse::<usize>().ok()?;
    let new_start = new_tok.split(',').next()?.parse::<usize>().ok()?;
    Some((old_start, new_start))
}

pub fn parse_unified_diff_files(diff_text: &str) -> Vec<ParsedFileDiff> {
    let mut files: Vec<ParsedFileDiff> = Vec::new();
    let mut current: Option<ParsedFileDiff> = None;
    let mut old_line: usize = 0;
    let mut new_line: usize = 0;
    let mut in_hunk = false;

    for raw_line in diff_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.starts_with("diff --git ") {
            if let Some(prev) = current.take() {
                files.push(prev);
            }
            let (old_p, new_p) = parse_git_header_paths(line);
            current = Some(ParsedFileDiff {
                old_path: old_p,
                new_path: new_p,
                change_type: DiffChangeType::Modified,
                added_lines: Vec::new(),
                deleted_lines: Vec::new(),
                deletion_anchors: Vec::new(),
            });
            in_hunk = false;
            old_line = 0;
            new_line = 0;
            continue;
        }

        let Some(ref mut cur) = current else {
            continue;
        };

        if let Some(rest) = line.strip_prefix("--- ") {
            in_hunk = false;
            if rest == "/dev/null" {
                cur.old_path = None;
                cur.change_type = DiffChangeType::Added;
            } else {
                let p = rest.strip_prefix("a/").unwrap_or(rest).replace('\\', "/");
                cur.old_path = Some(p);
            }
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            in_hunk = false;
            if rest == "/dev/null" {
                cur.new_path = None;
                cur.change_type = DiffChangeType::Deleted;
            } else {
                let p = rest.strip_prefix("b/").unwrap_or(rest).replace('\\', "/");
                cur.new_path = Some(p);
            }
        } else if line.starts_with("@@ ") {
            if let Some((o, n)) = parse_hunk_starts(line) {
                old_line = o;
                new_line = n;
                in_hunk = true;
            }
        } else if in_hunk {
            if line.starts_with('+') && !line.starts_with("+++") {
                if cur.new_path.is_some() {
                    cur.added_lines.push(new_line.max(1));
                }
                new_line += 1;
            } else if line.starts_with('-') && !line.starts_with("---") {
                if cur.old_path.is_some() {
                    cur.deleted_lines.push(old_line.max(1));
                }
                if cur.new_path.is_some() {
                    cur.deletion_anchors.push(new_line.max(1));
                }
                old_line += 1;
            } else if line.starts_with('\\') {
                // `\ No newline at end of file`
            } else {
                old_line += 1;
                new_line += 1;
            }
        }
    }

    if let Some(last) = current.take() {
        files.push(last);
    }
    files
}

pub fn git_show_file(workspace: &Path, git_ref: &str, rel_path: &str) -> Option<String> {
    if git_ref == EMPTY_TREE_SHA {
        return None;
    }
    let spec = if git_ref == ":INDEX" {
        format!(":{rel_path}")
    } else {
        format!("{git_ref}:{rel_path}")
    };
    let out = run_git(workspace, &["show", &spec]).ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn read_head_source(workspace: &Path, head_ref: Option<&str>, rel_path: &str) -> Option<String> {
    if let Some(href) = head_ref {
        if href != "HEAD" {
            if let Some(s) = git_show_file(workspace, href, rel_path) {
                return Some(s);
            }
        }
    }
    let disk_path = workspace.join(rel_path);
    if disk_path.exists() {
        if let Ok(s) = std::fs::read_to_string(&disk_path) {
            return Some(s);
        }
    }
    if let Some(href) = head_ref {
        return git_show_file(workspace, href, rel_path);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_resolve_diff_mode_three_dot_vs_two_dot() {
        let m3 =
            resolve_diff_mode(false, None, Some("main...HEAD".to_string()), None, None).unwrap();
        assert_eq!(m3, DiffMode::ThreeDot("main".to_string(), "HEAD".to_string()));

        let m2 =
            resolve_diff_mode(false, None, Some("main..HEAD".to_string()), None, None).unwrap();
        assert_eq!(m2, DiffMode::TwoDot("main".to_string(), "HEAD".to_string()));

        let mb =
            resolve_diff_mode(false, None, None, Some("origin/main".to_string()), None).unwrap();
        assert_eq!(
            mb,
            DiffMode::ThreeDot("origin/main".to_string(), "HEAD".to_string())
        );

        assert!(
            resolve_diff_mode(false, None, Some("invalid_range".to_string()), None, None).is_err()
        );
    }

    #[test]
    fn test_parse_unified_diff_deletions_and_dev_null_isolation() {
        let diff = "\
diff --git a/src/old.ts b/src/old.ts
deleted file mode 100644
--- a/src/old.ts
+++ /dev/null
@@ -1,3 +0,0 @@
-export function deadFn() {
-  return 1;
-}
diff --git a/src/live.ts b/src/live.ts
--- a/src/live.ts
+++ b/src/live.ts
@@ -4,4 +4,2 @@ export function keepFn() {
   const a = 1;
-  const b = 2;
-  const c = 3;
   return a;
 }
diff --git a/schema.sql b/schema.sql
--- a/schema.sql
+++ b/schema.sql
@@ -1,1 +1,2 @@
 CREATE TABLE users (id INT);
+ALTER TABLE users ADD COLUMN role TEXT;
";
        let files = parse_unified_diff_files(diff);
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].change_type, DiffChangeType::Deleted);
        assert!(files[0].new_path.is_none());
        assert_eq!(files[0].deleted_lines, vec![1, 2, 3]);

        assert_eq!(files[1].change_type, DiffChangeType::Modified);
        assert_eq!(files[1].new_path.as_deref(), Some("src/live.ts"));
        assert!(files[1].added_lines.is_empty());
        assert_eq!(files[1].deletion_anchors, vec![5, 5]);

        assert_eq!(files[2].new_path.as_deref(), Some("schema.sql"));
        assert_eq!(files[2].added_lines, vec![2]);
    }
}

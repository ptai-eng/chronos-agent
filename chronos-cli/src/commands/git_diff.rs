//! # Git Diff Runner & Unified Diff Parser (Delegated to `chronos_core::verify::git_scope`)
//!
//! Thin CLI adapter delegating ref/path validation, hardened git execution
//! (`--no-ext-diff --no-textconv`, `--` separators, zero shell wrappers), C-quoted/spaced/renamed
//! unified diff parsing, unborn `HEAD`, and shallow-clone protection to `chronos-core`.

use anyhow::Result;
use std::path::Path;

pub use chronos_core::verify::git_scope::{
    collect_git_scope, git_show_file, parse_unified_diff_files, read_head_source,
    GitScope as DiffMode, GitScopeResult as GitDiffResult,
};

/// Resolve CLI scope flags into a validated `DiffMode` (`GitScope`).
pub fn resolve_diff_mode(
    staged: bool,
    commit: Option<String>,
    range: Option<String>,
    base: Option<String>,
    head: Option<String>,
) -> Result<DiffMode> {
    DiffMode::resolve_cli(staged, commit, range, base, head)
}

/// Fetch and parse a scoped git diff via the shared hardened `chronos-core` engine.
pub fn fetch_git_diff(workspace: &Path, mode: &DiffMode) -> Result<GitDiffResult> {
    collect_git_scope(workspace, mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chronos_core::blast_radius::diff_report::DiffChangeType;

    #[test]
    fn test_resolve_diff_mode_three_dot_vs_two_dot() {
        let m3 =
            resolve_diff_mode(false, None, Some("main...HEAD".to_string()), None, None).unwrap();
        assert_eq!(
            m3,
            DiffMode::Range {
                base: "main".to_string(),
                head: "HEAD".to_string(),
                two_dot: false,
            }
        );

        let m2 =
            resolve_diff_mode(false, None, Some("main..HEAD".to_string()), None, None).unwrap();
        assert_eq!(
            m2,
            DiffMode::Range {
                base: "main".to_string(),
                head: "HEAD".to_string(),
                two_dot: true,
            }
        );

        let mb =
            resolve_diff_mode(false, None, None, Some("origin/main".to_string()), None).unwrap();
        assert_eq!(
            mb,
            DiffMode::Range {
                base: "origin/main".to_string(),
                head: "HEAD".to_string(),
                two_dot: false,
            }
        );

        assert!(
            resolve_diff_mode(false, None, Some("invalid_range".to_string()), None, None).is_err()
        );
        assert!(
            resolve_diff_mode(false, None, Some("--evil...HEAD".to_string()), None, None).is_err()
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

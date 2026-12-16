use std::path::Path;

/// Normalize a file path into a workspace-relative POSIX path (`/` separators, no leading `./`).
pub fn normalize_rel_path(workspace_root: &Path, path: &Path) -> String {
    let root_str = strip_verbatim(&workspace_root.to_string_lossy()).replace('\\', "/");
    let root_trimmed = root_str.trim_end_matches('/');

    let raw = strip_verbatim(&path.to_string_lossy()).replace('\\', "/");

    let rel = if !root_trimmed.is_empty() {
        let prefix = format!("{root_trimmed}/");
        if let Some(rest) = raw.strip_prefix(&prefix) {
            rest.to_string()
        } else if (cfg!(windows) || (is_windows_drive_path(&prefix) && is_windows_drive_path(&raw)))
            && raw.len() >= prefix.len()
            && raw.is_char_boundary(prefix.len())
            && raw[..prefix.len()].eq_ignore_ascii_case(&prefix)
        {
            raw[prefix.len()..].to_string()
        } else {
            raw
        }
    } else {
        raw
    };

    let mut cleaned = rel.as_str();
    while let Some(stripped) = cleaned.strip_prefix("./") {
        cleaned = stripped;
    }
    cleaned.trim_start_matches('/').to_string()
}

/// Normalize an already-relative SCIP document path into canonical POSIX form.
pub fn normalize_scip_rel_path(relative_path: &str) -> String {
    let replaced = relative_path.replace('\\', "/");
    let mut cleaned = replaced.as_str();
    while let Some(stripped) = cleaned.strip_prefix("./") {
        cleaned = stripped;
    }
    cleaned.trim_start_matches('/').to_string()
}

/// Extract the trailing identifier segment from a symbol name (`A::B::new` / `A.new` -> `new`).
pub fn short_symbol_name(name: &str) -> String {
    name.rsplit([':', '.', '/'])
        .next()
        .unwrap_or(name)
        .trim_matches('`')
        .to_string()
}

fn is_windows_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'/'
}

fn strip_verbatim(s: &str) -> &str {
    s.strip_prefix(r"\\?\")
        .or_else(|| s.strip_prefix("//?/"))
        .unwrap_or(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_windows_and_relative_paths() {
        let root = Path::new(r"\\?\C:\Project\CHRONOS-AGENT");
        let file = Path::new(r"c:\Project\CHRONOS-AGENT\chronos-core\src\lib.rs");
        assert_eq!(normalize_rel_path(root, file), "chronos-core/src/lib.rs");
        assert_eq!(
            normalize_rel_path(
                Path::new("/home/runner/work/chronos-agent"),
                Path::new("/home/runner/work/chronos-agent/chronos-core/src/lib.rs"),
            ),
            "chronos-core/src/lib.rs"
        );
        assert_eq!(
            normalize_scip_rel_path(r".\chronos-core\src\lib.rs"),
            "chronos-core/src/lib.rs"
        );
    }

    #[test]
    fn extracts_short_symbol_name() {
        assert_eq!(short_symbol_name("ChronosGraph::new"), "new");
        assert_eq!(short_symbol_name("orderService.getOrder"), "getOrder");
        assert_eq!(short_symbol_name("plain_fn"), "plain_fn");
    }
}

//! # Overlay Import Target Resolver (`After(T) U (Before \ T)`)
//!
//! Lightweight relative/crate-local import resolver used by line-free policy delta mode
//! to resolve staged `overlay.overlay_imports` against overlaid workspace files without
//! cloning `ChronosGraph` or mutating `graph::import_resolver`.

use std::collections::HashSet;
use std::path::Path;

use crate::ast::ts_parser::ImportRef;

pub(super) fn resolve_overlay_import_target(
    from_file: &str,
    imp: &ImportRef,
    all_files: &HashSet<String>,
    ws_root: Option<&Path>,
) -> Option<String> {
    let spec = imp.source_module.trim();
    let ext = Path::new(from_file)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let base_dir = from_file.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
    match ext.as_str() {
        "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
            if !(spec.starts_with("./") || spec.starts_with("../")) {
                return None;
            }
            let norm = join_posix(base_dir, spec)?;
            probe_js_ts(&norm, all_files)
        }
        "rs" => resolve_overlay_rust(from_file, spec, all_files, ws_root),
        "py" => resolve_overlay_python(base_dir, spec, &imp.imported_names, all_files),
        _ => None,
    }
}

fn probe_js_ts(norm: &str, files: &HashSet<String>) -> Option<String> {
    const EXTS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"];
    if files.contains(norm) {
        return Some(norm.to_string());
    }
    if let Some((stem, e)) = norm.rsplit_once('.') {
        if matches!(e, "js" | "jsx" | "mjs" | "cjs") {
            for candidate_ext in ["ts", "tsx", "mts", "cts"] {
                let cand = format!("{stem}.{candidate_ext}");
                if files.contains(&cand) {
                    return Some(cand);
                }
            }
        }
    }
    for e in EXTS {
        let cand = format!("{norm}.{e}");
        if files.contains(&cand) {
            return Some(cand);
        }
    }
    for e in EXTS {
        let cand = format!("{norm}/index.{e}");
        if files.contains(&cand) {
            return Some(cand);
        }
    }
    None
}

fn resolve_overlay_rust(
    from_file: &str,
    spec: &str,
    files: &HashSet<String>,
    ws_root: Option<&Path>,
) -> Option<String> {
    let src_root = if let Some(root) = ws_root {
        let mut cur = root.join(from_file).parent()?.to_path_buf();
        let mut found = None;
        while cur.starts_with(root) {
            if cur.join("Cargo.toml").is_file() {
                let rel = cur.strip_prefix(root).ok()?;
                let candidate = if cur.join("src").is_dir() {
                    rel.join("src")
                } else {
                    rel.to_path_buf()
                };
                found = Some(
                    candidate
                        .to_string_lossy()
                        .replace('\\', "/")
                        .trim_matches('/')
                        .to_string(),
                );
                break;
            }
            if !cur.pop() {
                break;
            }
        }
        found
    } else {
        None
    }
    .unwrap_or_else(|| {
        if let Some(pos) = from_file.find("/src/") {
            from_file[..pos + 4].to_string()
        } else if from_file.starts_with("src/") {
            "src".to_string()
        } else {
            from_file.rsplit_once('/').map(|(p, _)| p).unwrap_or("").to_string()
        }
    });

    let rest = if let Some(r) = spec.strip_prefix("crate::") {
        r
    } else if let Some(r) = spec.strip_prefix("super::") {
        let parent_dir = from_file.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        let base = if from_file.ends_with("/mod.rs") {
            parent_dir.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
        } else {
            parent_dir
        };
        return probe_rust(&format!("{base}/{}", r.replace("::", "/")), files);
    } else {
        let r = spec.strip_prefix("self::")?;
        let base = from_file.rsplit_once('/').map(|(p, _)| p).unwrap_or("");
        return probe_rust(&format!("{base}/{}", r.replace("::", "/")), files);
    };

    let joined = if src_root.is_empty() {
        rest.replace("::", "/")
    } else {
        format!("{src_root}/{}", rest.replace("::", "/"))
    };
    probe_rust(&joined, files)
}

fn probe_rust(path_no_ext: &str, files: &HashSet<String>) -> Option<String> {
    let trimmed = path_no_ext.trim_matches('/');
    let mut parts: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    while !parts.is_empty() {
        let stem = parts.join("/");
        let direct = format!("{stem}.rs");
        if files.contains(&direct) {
            return Some(direct);
        }
        let mod_file = format!("{stem}/mod.rs");
        if files.contains(&mod_file) {
            return Some(mod_file);
        }
        parts.pop();
    }
    None
}

fn resolve_overlay_python(
    base_dir: &str,
    spec: &str,
    imported_names: &[String],
    files: &HashSet<String>,
) -> Option<String> {
    let dots = spec.bytes().take_while(|&b| b == b'.').count();
    let tail = spec[dots..].replace('.', "/");
    let root = if dots > 0 {
        let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
        for _ in 1..dots {
            parts.pop();
        }
        parts.join("/")
    } else {
        String::new()
    };
    let stem = if root.is_empty() {
        tail
    } else if tail.is_empty() {
        root
    } else {
        format!("{root}/{tail}")
    };
    if !stem.is_empty() {
        let direct = format!("{stem}.py");
        if files.contains(&direct) {
            return Some(direct);
        }
        let init = format!("{stem}/__init__.py");
        if files.contains(&init) {
            return Some(init);
        }
    }
    if dots > 0 {
        for name in imported_names {
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed == "*" {
                continue;
            }
            let cand_stem = if stem.is_empty() {
                trimmed.to_string()
            } else {
                format!("{stem}/{trimmed}")
            };
            let direct = format!("{cand_stem}.py");
            if files.contains(&direct) {
                return Some(direct);
            }
            let init = format!("{cand_stem}/__init__.py");
            if files.contains(&init) {
                return Some(init);
            }
        }
    }
    None
}

fn join_posix(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    let normalized_rel = rel.replace('\\', "/");
    for seg in normalized_rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

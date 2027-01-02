//! # Workspace File-Import Resolver (`EdgeKind::Imports` + `pending_import_refs`)
//!
//! Resolves AST `ImportRef` declarations into directed `File -> File` `EdgeKind::Imports`
//! edges across TS/JS/CJS, Rust, Python, Go, Java, and C/C++, retains unresolved references
//! in `ChronosGraph::pending_import_refs`, and retries untouched importers whenever a target
//! file is added or recreated.

use std::collections::{HashMap, HashSet};
use std::path::Path;

use petgraph::visit::EdgeRef;

use crate::ast::ts_parser::ImportRef;
use crate::graph::schema::{
    ChronosEdge, ChronosGraph, EdgeKind, EdgeProvenance, NodeId, NodeKind,
};

const JS_TS_EXTS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"];

/// Lookup index built once per import-resolution pass.
pub struct ImportTargetIndex {
    files: HashSet<String>,
    /// Rust crate root directories (normalized relative path, `""` for workspace root).
    rust_src_roots: Vec<String>,
    /// Normalized file paths grouped by their parent directory (for Go packages).
    go_dir_files: HashMap<String, Vec<String>>,
    /// Unique suffix map for Java/C++ lookups (`suffix -> matching file paths`).
    suffix_matches: HashMap<String, Vec<String>>,
}

impl ImportTargetIndex {
    pub fn from_graph(graph: &ChronosGraph) -> Self {
        let mut files = HashSet::new();
        let mut rust_src_set = HashSet::new();
        let mut go_dir_files: HashMap<String, Vec<String>> = HashMap::new();
        let mut suffix_matches: HashMap<String, Vec<String>> = HashMap::new();

        for node in graph.nodes_by_kind(&NodeKind::File) {
            let rel = graph.normalize_file_path(&node.location.file);
            if rel.is_empty() {
                continue;
            }
            if rel.ends_with(".rs") {
                if let Some(src_root) = infer_rust_src_root(&rel, graph.workspace_root.as_deref()) {
                    rust_src_set.insert(src_root);
                }
            }
            if rel.ends_with(".go") {
                let dir = parent_posix(&rel).to_string();
                go_dir_files.entry(dir).or_default().push(rel.clone());
            }
            if rel.ends_with(".java") || is_c_like_path(&rel) {
                register_path_suffixes(&rel, &mut suffix_matches);
            }
            files.insert(rel);
        }
        for list in go_dir_files.values_mut() {
            list.sort_unstable();
        }
        let mut rust_src_roots: Vec<String> = rust_src_set.into_iter().collect();
        rust_src_roots.sort_by_key(|s| std::cmp::Reverse(s.len()));

        Self {
            files,
            rust_src_roots,
            go_dir_files,
            suffix_matches,
        }
    }

    pub fn resolve(&self, from_file_rel: &str, imp: &ImportRef) -> Option<String> {
        let spec = imp.source_module.trim();
        let ext = ext_lower(from_file_rel);
        match ext.as_str() {
            "ts" | "tsx" | "js" | "jsx" | "mjs" | "cjs" | "mts" | "cts" => {
                self.resolve_js_ts(from_file_rel, spec)
            }
            "rs" => self.resolve_rust(from_file_rel, spec),
            "py" => self.resolve_python(from_file_rel, spec, &imp.imported_names),
            "go" => self.resolve_go(spec),
            "java" => self.resolve_java(spec),
            "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" => self.resolve_c_cpp(from_file_rel, spec),
            _ => None,
        }
    }

    fn resolve_js_ts(&self, from_file: &str, spec: &str) -> Option<String> {
        if !(spec.starts_with("./") || spec.starts_with("../")) {
            return None;
        }
        let base_dir = parent_posix(from_file);
        let norm = normalize_posix_join(base_dir, spec)?;
        self.probe_js_ts_candidates(&norm)
    }

    fn probe_js_ts_candidates(&self, norm: &str) -> Option<String> {
        if self.files.contains(norm) {
            return Some(norm.to_string());
        }
        // TypeScript ESM imports often write `./foo.js` for `./foo.ts`.
        for (src_ext, alt_exts) in [
            (".js", &["ts", "tsx"][..]),
            (".jsx", &["tsx"][..]),
            (".mjs", &["mts"][..]),
            (".cjs", &["cts"][..]),
        ] {
            if let Some(stem) = norm.strip_suffix(src_ext) {
                for alt in alt_exts {
                    let cand = format!("{stem}.{alt}");
                    if self.files.contains(&cand) {
                        return Some(cand);
                    }
                }
            }
        }
        for ext in JS_TS_EXTS {
            let cand = format!("{norm}.{ext}");
            if self.files.contains(&cand) {
                return Some(cand);
            }
        }
        for ext in JS_TS_EXTS {
            let cand = format!("{norm}/index.{ext}");
            if self.files.contains(&cand) {
                return Some(cand);
            }
        }
        None
    }

    fn resolve_rust(&self, from_file: &str, spec: &str) -> Option<String> {
        if spec.is_empty() {
            return None;
        }
        let src_root = self.matching_rust_src_root(from_file);
        let (base_parts, rest) = if let Some(tail) = spec.strip_prefix("crate::") {
            let root_parts = split_posix(src_root);
            (root_parts, tail)
        } else if spec.starts_with("super::") || spec == "super" {
            let mut dir_parts = rust_module_dir_parts(from_file, src_root);
            let mut remaining = spec;
            while let Some(next) = remaining.strip_prefix("super::") {
                if !dir_parts.is_empty() && dir_parts.len() > split_posix(src_root).len() {
                    dir_parts.pop();
                }
                remaining = next;
            }
            if remaining == "super" {
                if !dir_parts.is_empty() && dir_parts.len() > split_posix(src_root).len() {
                    dir_parts.pop();
                }
                remaining = "";
            }
            (dir_parts, remaining)
        } else {
            let tail = spec.strip_prefix("self::")?;
            (rust_module_dir_parts(from_file, src_root), tail)
        };

        let segs: Vec<&str> = rest
            .split("::")
            .filter(|s| !s.is_empty() && *s != "*")
            .collect();
        // Try longest matching module prefix first (`crate::a::b::Item` -> `a/b.rs` or `a/b/mod.rs`).
        for len in (0..=segs.len()).rev() {
            let mut parts = base_parts.clone();
            for s in &segs[..len] {
                parts.push((*s).to_string());
            }
            if parts.is_empty() {
                continue;
            }
            let joined = parts.join("/");
            for cand in [format!("{joined}.rs"), format!("{joined}/mod.rs")] {
                if self.files.contains(&cand) {
                    return Some(cand);
                }
            }
        }
        // Fallback: crate root `lib.rs` / `main.rs` when `use crate::foo` refers to root item.
        if spec.starts_with("crate::") {
            let prefix = if src_root.is_empty() {
                String::new()
            } else {
                format!("{src_root}/")
            };
            for root_file in ["lib.rs", "main.rs"] {
                let cand = format!("{prefix}{root_file}");
                if self.files.contains(&cand) {
                    return Some(cand);
                }
            }
        }
        None
    }

    fn matching_rust_src_root<'a>(&'a self, from_file: &'a str) -> &'a str {
        for root in &self.rust_src_roots {
            if root.is_empty() || from_file.starts_with(&format!("{root}/")) {
                return root.as_str();
            }
        }
        if let Some(pos) = from_file.find("/src/") {
            return &from_file[..pos + 4];
        }
        if from_file.starts_with("src/") {
            return "src";
        }
        parent_posix(from_file)
    }

    fn resolve_python(&self, from_file: &str, spec: &str, imported_names: &[String]) -> Option<String> {
        let base_dir = parent_posix(from_file);
        if spec.starts_with('.') {
            let dot_count = spec.bytes().take_while(|&b| b == b'.').count();
            let tail = &spec[dot_count..];
            let mut parts = split_posix(base_dir);
            for _ in 1..dot_count {
                if !parts.is_empty() {
                    parts.pop();
                }
            }
            if !tail.is_empty() {
                for seg in tail.split('.').filter(|s| !s.is_empty()) {
                    parts.push(seg.to_string());
                }
            }
            let norm = parts.join("/");
            if let Some(hit) = self.probe_py_candidates(&norm) {
                return Some(hit);
            }
            // `from . import helper_mod` where `helper_mod.py` lives next to caller.
            if tail.is_empty() {
                for name in imported_names {
                    let cand_base = if norm.is_empty() {
                        name.clone()
                    } else {
                        format!("{norm}/{name}")
                    };
                    if let Some(hit) = self.probe_py_candidates(&cand_base) {
                        return Some(hit);
                    }
                }
            }
            return None;
        }
        if spec.is_empty() {
            // `from . import name` when parser stripped the single dot.
            for name in imported_names {
                let cand_base = if base_dir.is_empty() {
                    name.clone()
                } else {
                    format!("{base_dir}/{name}")
                };
                if let Some(hit) = self.probe_py_candidates(&cand_base) {
                    return Some(hit);
                }
            }
            return None;
        }
        let mod_path = spec.replace('.', "/");
        if let Some(hit) = self.probe_py_candidates(&mod_path) {
            return Some(hit);
        }
        let src_prefixed = format!("src/{mod_path}");
        if let Some(hit) = self.probe_py_candidates(&src_prefixed) {
            return Some(hit);
        }
        // Try sibling module lookup up to enclosing package roots.
        let mut dir_parts = split_posix(base_dir);
        while !dir_parts.is_empty() {
            let cand = format!("{}/{mod_path}", dir_parts.join("/"));
            if let Some(hit) = self.probe_py_candidates(&cand) {
                return Some(hit);
            }
            dir_parts.pop();
        }
        None
    }

    fn probe_py_candidates(&self, norm: &str) -> Option<String> {
        if norm.is_empty() {
            return None;
        }
        [format!("{norm}.py"), format!("{norm}/__init__.py")]
            .into_iter()
            .find(|cand| self.files.contains(cand))
    }

    fn resolve_go(&self, spec: &str) -> Option<String> {
        let spec_norm = spec.trim_matches('/').replace('\\', "/");
        if spec_norm.is_empty() {
            return None;
        }
        let mut matched_dirs: Vec<&String> = self
            .go_dir_files
            .keys()
            .filter(|dir| {
                dir.as_str() == spec_norm || dir.ends_with(&format!("/{spec_norm}"))
            })
            .collect();
        if matched_dirs.len() != 1 {
            return None;
        }
        let dir = matched_dirs.pop()?;
        let files = self.go_dir_files.get(dir)?;
        files
            .iter()
            .find(|f| !f.ends_with("_test.go"))
            .or_else(|| files.first())
            .cloned()
    }

    fn resolve_java(&self, spec: &str) -> Option<String> {
        if spec.is_empty() || spec.ends_with(".*") {
            return None;
        }
        let suffix = format!("{}.java", spec.replace('.', "/"));
        self.unique_suffix_match(&suffix)
    }

    fn resolve_c_cpp(&self, from_file: &str, spec: &str) -> Option<String> {
        let clean = spec.replace('\\', "/");
        if clean.is_empty() {
            return None;
        }
        if let Some(rel) = normalize_posix_join(parent_posix(from_file), &clean) {
            if self.files.contains(&rel) {
                return Some(rel);
            }
        }
        if self.files.contains(&clean) {
            return Some(clean);
        }
        self.unique_suffix_match(&clean)
    }

    fn unique_suffix_match(&self, suffix: &str) -> Option<String> {
        let matches = self.suffix_matches.get(suffix)?;
        if matches.len() == 1 {
            Some(matches[0].clone())
        } else {
            None
        }
    }
}

/// Resolve `file_imports` (and/or `pending_import_refs`) into `EdgeKind::Imports` `File -> File`
/// edges. When `target_files` is `None`, resolves all files in `graph.file_imports`.
/// When `target_files` is `Some(T)`, resolves all imports of `T` AND retries every file in
/// `graph.pending_import_refs`, returning the number of `Imports` edges added/updated.
pub fn resolve_file_imports(
    graph: &mut ChronosGraph,
    target_files: Option<&HashSet<String>>,
) -> usize {
    let index = ImportTargetIndex::from_graph(graph);
    let candidate_files: Vec<String> = match target_files {
        None => {
            let mut keys: Vec<String> = graph.file_imports.keys().cloned().collect();
            keys.sort_unstable();
            keys
        }
        Some(touched) => {
            let mut set: HashSet<String> = touched.iter().cloned().collect();
            for pending_file in graph.pending_import_refs.keys() {
                set.insert(pending_file.clone());
            }
            let mut keys: Vec<String> = set.into_iter().collect();
            keys.sort_unstable();
            keys
        }
    };

    let mut edges_to_add: Vec<(NodeId, NodeId, ChronosEdge)> = Vec::new();
    let mut new_pending_updates: Vec<(String, Vec<ImportRef>)> = Vec::new();

    for from_file in candidate_files {
        let source_imps = match target_files {
            None => graph.file_imports.get(&from_file),
            Some(touched) if touched.contains(&from_file) => graph.file_imports.get(&from_file),
            Some(_) => graph.pending_import_refs.get(&from_file),
        };
        let Some(imps) = source_imps else {
            continue;
        };
        let from_id = NodeId::file(&from_file);
        if !graph.node_index.contains_key(&from_id) {
            // Keep imports pending until the source File node exists.
            new_pending_updates.push((from_file, imps.clone()));
            continue;
        }
        let is_touched_source = target_files.is_none_or(|touched| touched.contains(&from_file));
        let mut still_pending: Vec<ImportRef> = Vec::new();
        for imp in imps {
            if let Some(target_rel) = index.resolve(&from_file, imp) {
                if target_rel == from_file {
                    continue;
                }
                // For delta passes (`target_files = Some(touched)`), untouched pending importers
                // may only attach edges targeting a file in `touched` so rollback & FileDelta stay exact.
                let target_in_scope =
                    is_touched_source || target_files.is_none_or(|touched| touched.contains(&target_rel));
                let to_id = NodeId::file(&target_rel);
                if target_in_scope && graph.node_index.contains_key(&to_id) {
                    let lines = if imp.line > 0 { vec![imp.line] } else { Vec::new() };
                    let edge = ChronosEdge {
                        kind: EdgeKind::Imports,
                        call_site_line: lines.first().copied(),
                        call_site_lines: lines,
                        call_loop_depth: 0,
                        coverage_traced: false,
                        provenance: EdgeProvenance::Ast,
                    };
                    edges_to_add.push((from_id.clone(), to_id, edge));
                    continue;
                }
            }
            still_pending.push(imp.clone());
        }
        dedup_imports(&mut still_pending);
        new_pending_updates.push((from_file, still_pending));
    }

    let mut edges_added = 0usize;
    for (src, dst, edge) in edges_to_add {
        let is_new_or_expanded = match graph.get_edge(&src, &dst, &EdgeKind::Imports) {
            None => true,
            Some(existing) => {
                let existing_lines = existing.all_call_site_lines();
                edge.call_site_lines
                    .iter()
                    .any(|line| !existing_lines.contains(line))
            }
        };
        if graph.add_edge(&src, &dst, edge).is_ok() && is_new_or_expanded {
            edges_added += 1;
        }
    }
    for (file_rel, pending) in new_pending_updates {
        if pending.is_empty() {
            graph.pending_import_refs.remove(&file_rel);
        } else {
            graph.pending_import_refs.insert(file_rel, pending);
        }
    }
    edges_added
}

/// Reconstruct `graph.pending_import_refs` from `graph.file_imports` after cold SQLite reload
/// by keeping every import that lacks a matching `EdgeKind::Imports` edge to its resolved target.
pub fn reconstruct_pending_imports(graph: &mut ChronosGraph) {
    let index = ImportTargetIndex::from_graph(graph);
    let mut pending_map: HashMap<String, Vec<ImportRef>> = HashMap::new();
    for (from_file, imps) in &graph.file_imports {
        let from_id = NodeId::file(from_file);
        let existing_targets: HashSet<String> = graph
            .node_index
            .get(&from_id)
            .map(|&idx| {
                graph
                    .graph
                    .edges_directed(idx, petgraph::Direction::Outgoing)
                    .filter(|e| e.weight().kind == EdgeKind::Imports)
                    .map(|e| graph.normalize_file_path(&graph.graph[e.target()].location.file))
                    .collect()
            })
            .unwrap_or_default();
        let mut unresolved = Vec::new();
        for imp in imps {
            let resolved_present = index
                .resolve(from_file, imp)
                .is_some_and(|t| t == *from_file || existing_targets.contains(&t));
            if !resolved_present {
                unresolved.push(imp.clone());
            }
        }
        dedup_imports(&mut unresolved);
        if !unresolved.is_empty() {
            pending_map.insert(from_file.clone(), unresolved);
        }
    }
    graph.pending_import_refs = pending_map;
}

fn dedup_imports(imps: &mut Vec<ImportRef>) {
    let mut seen: HashSet<(String, usize)> = HashSet::new();
    imps.retain(|i| seen.insert((i.source_module.clone(), i.line)));
}

fn infer_rust_src_root(rel: &str, workspace_root: Option<&Path>) -> Option<String> {
    if let Some(root) = workspace_root {
        let mut cur = root.join(rel).parent()?.to_path_buf();
        while cur.starts_with(root) {
            if cur.join("Cargo.toml").is_file() {
                let src = cur.join("src");
                let crate_dir = cur.strip_prefix(root).ok()?;
                if src.is_dir() {
                    let s = crate_dir.join("src").to_string_lossy().replace('\\', "/");
                    return Some(s.trim_matches('/').to_string());
                }
                let s = crate_dir.to_string_lossy().replace('\\', "/");
                return Some(s.trim_matches('/').to_string());
            }
            if !cur.pop() {
                break;
            }
        }
    }
    if let Some(pos) = rel.find("/src/") {
        return Some(rel[..pos + 4].to_string());
    }
    if rel.starts_with("src/") {
        return Some("src".to_string());
    }
    Some(parent_posix(rel).to_string())
}

fn rust_module_dir_parts(from_file: &str, src_root: &str) -> Vec<String> {
    let trimmed = if src_root.is_empty() {
        from_file
    } else if let Some(rest) = from_file.strip_prefix(&format!("{src_root}/")) {
        rest
    } else {
        from_file
    };
    let mut parts = split_posix(src_root);
    if matches!(trimmed, "lib.rs" | "main.rs") {
        return parts;
    }
    if let Some(mod_dir) = trimmed.strip_suffix("/mod.rs") {
        parts.extend(split_posix(mod_dir));
    } else if let Some(stem) = trimmed.strip_suffix(".rs") {
        parts.extend(split_posix(stem));
    }
    parts
}

fn register_path_suffixes(rel: &str, out: &mut HashMap<String, Vec<String>>) {
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    for start in 0..segs.len() {
        let suffix = segs[start..].join("/");
        out.entry(suffix).or_default().push(rel.to_string());
    }
}

fn normalize_posix_join(base_dir: &str, rel: &str) -> Option<String> {
    let mut parts = split_posix(base_dir);
    for seg in rel.replace('\\', "/").split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other.to_string()),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

fn split_posix(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn parent_posix(path: &str) -> &str {
    path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

fn ext_lower(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default()
}

fn is_c_like_path(path: &str) -> bool {
    matches!(
        ext_lower(path).as_str(),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp"
    )
}

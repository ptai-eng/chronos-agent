//! # External Call Classification & Fluent Receiver Chain Extraction
//!
//! Keeps stdlib / third-party crate classification tables and receiver-chain parsing
//! cleanly separated from `resolver.rs` so both modules stay concise and testable.

use std::collections::HashSet;
use std::path::Path;

use super::schema::ChronosGraph;

/// Root receiver extracted from a chained method expression such as
/// `Builder::new().with_x(1).build()`, `self.field.a().b()`, or `var.a().b()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ChainRoot {
    /// Known external crate/module root (e.g., `std::fs::File::open(...).read()`).
    ExternalRoot(String),
    /// Workspace or external type constructor root (`Builder::new().with_x(1)`).
    Type {
        type_name: String,
        module_prefix: Option<String>,
    },
    /// `self.a().b()` or `this.a().b()` or `Self::new().a()`.
    SelfRef,
    /// `self.field.a().b()` or `this.field.a().b()`.
    SelfField(String),
    /// `var.a().b()`.
    LocalVar(String),
}

/// Dynamically derive workspace crate/package roots from indexed file paths and nearby `Cargo.toml`
/// manifests so workspace crates (e.g. `chronos_core`, `grep_searcher`, `globset`, `ignore`)
/// are never misclassified as external crates.
pub(super) fn extract_workspace_crate_roots(graph: &ChronosGraph) -> HashSet<String> {
    let mut roots: HashSet<String> = HashSet::new();
    let mut visited_src_parents: HashSet<std::path::PathBuf> = HashSet::new();

    if let Some(ws_root) = &graph.workspace_root {
        if let Some(name) = ws_root.file_name().and_then(|n| n.to_str()) {
            if !name.is_empty() && name != "." {
                roots.insert(name.to_string());
                roots.insert(name.replace('-', "_"));
            }
        }
        if visited_src_parents.insert(ws_root.clone()) {
            if let Some(pkg_name) = read_cargo_package_name(ws_root) {
                roots.insert(pkg_name.clone());
                roots.insert(pkg_name.replace('-', "_"));
            }
        }
    }

    for node in graph.all_nodes() {
        let path = &node.location.file;
        let disk_path = graph.resolve_disk_path(path);
        let norm = path.to_string_lossy().replace('\\', "/");

        if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
            if !stem.is_empty() && stem != "mod" && stem != "lib" && stem != "main" {
                roots.insert(stem.to_string());
            }
        }

        // Look for `<crate_dir>/src/...` patterns (both relative and resolved disk paths)
        let parts: Vec<&str> = norm.split('/').collect();
        for (i, seg) in parts.iter().enumerate() {
            if *seg == "src" {
                if i > 0 {
                    let crate_dir_name = parts[i - 1];
                    if !crate_dir_name.is_empty() && crate_dir_name != "." {
                        roots.insert(crate_dir_name.to_string());
                        roots.insert(crate_dir_name.replace('-', "_"));
                    }
                }
                // Walk resolved on-disk ancestors to read `[package] name` from Cargo.toml once
                let mut cur = disk_path.as_path();
                while let Some(parent) = cur.parent() {
                    if parent.file_name().and_then(|n| n.to_str()) == Some("src") {
                        if let Some(crate_root) = parent.parent() {
                            if visited_src_parents.insert(crate_root.to_path_buf()) {
                                if let Some(pkg_name) = read_cargo_package_name(crate_root) {
                                    roots.insert(pkg_name.clone());
                                    roots.insert(pkg_name.replace('-', "_"));
                                }
                            }
                        }
                        break;
                    }
                    cur = parent;
                }
            }
        }
    }

    roots
}

fn read_cargo_package_name(crate_dir: &Path) -> Option<String> {
    let manifest = crate_dir.join("Cargo.toml");
    let content = std::fs::read_to_string(manifest).ok()?;
    let mut in_package = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_package = trimmed == "[package]";
            continue;
        }
        if in_package {
            if let Some(rest) = trimmed.strip_prefix("name") {
                let rest = rest.trim();
                if let Some(val) = rest.strip_prefix('=') {
                    let name = val.trim().trim_matches(['"', '\'']);
                    if !name.is_empty() {
                        return Some(name.to_string());
                    }
                }
            }
        }
    }
    None
}

/// Returns true if `root` is a known stdlib or third-party crate/module prefix AND not a workspace crate.
pub(super) fn is_external_crate_or_module_root(
    root: &str,
    workspace_crate_roots: &HashSet<String>,
) -> bool {
    if workspace_crate_roots.contains(root) {
        return false;
    }
    matches!(
        root,
        // Rust stdlib & core/alloc
        "std" | "core" | "alloc" | "proc_macro" | "test"
            | "fs" | "io" | "path" | "collections" | "env" | "fmt" | "cmp" | "mem" | "ptr"
            | "slice" | "str" | "sync" | "thread" | "time" | "ffi" | "os" | "process" | "net"
            | "ops" | "iter" | "num" | "cell" | "rc" | "borrow" | "convert" | "marker" | "pin"
            | "task" | "future" | "hint" | "panic" | "char" | "f32" | "f64" | "i8" | "i16"
            | "i32" | "i64" | "i128" | "isize" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize"
            | "bool"
            // Common Rust third-party crates
            | "serde" | "serde_json" | "anyhow" | "thiserror" | "tracing" | "tracing_subscriber"
            | "log" | "petgraph" | "kuzu" | "tree_sitter" | "tree_sitter_rust"
            | "tree_sitter_typescript" | "tree_sitter_python" | "tree_sitter_go"
            | "tree_sitter_c" | "tree_sitter_cpp" | "tree_sitter_java" | "tokio" | "futures"
            | "clap" | "regex" | "regex_automata" | "regex_syntax" | "bstr" | "memchr"
            | "aho_corasick" | "chrono" | "reqwest" | "rayon" | "walkdir" | "same_file"
            | "crossbeam" | "crossbeam_channel" | "crossbeam_deque" | "termcolor"
            | "encoding_rs" | "encoding_rs_io" | "lexopt" | "libc" | "winapi" | "windows_sys"
            | "tempfile" | "xxhash_rust" | "ratatui" | "crossterm" | "scip" | "protobuf"
            | "git2" | "notify" | "once_cell" | "lazy_static" | "itertools" | "smallvec"
            | "bytes" | "http" | "hyper" | "url" | "uuid" | "rand" | "hashbrown" | "indexmap"
            | "num_cpus"
            // JS / TS / Python / Go / Java stdlib roots
            | "console" | "Math" | "JSON" | "Object" | "Array" | "String" | "Number" | "Date"
            | "Promise" | "RegExp" | "Map" | "Set" | "Error" | "Buffer"
            | "sys" | "re" | "json" | "math" | "datetime" | "typing" | "functools"
            | "pathlib" | "subprocess" | "logging" | "unittest" | "pytest" | "asyncio"
            | "urllib" | "strings" | "strconv" | "errors" | "context" | "System"
            | "Collections" | "Arrays" | "Objects"
    )
}

/// Returns true if `ty` is a known stdlib or common external crate type name.
pub(super) fn is_stdlib_type_name(ty: &str) -> bool {
    matches!(
        ty,
        "Vec" | "VecDeque" | "LinkedList" | "HashMap" | "BTreeMap" | "HashSet" | "BTreeSet"
            | "BinaryHeap" | "String" | "str" | "OsString" | "OsStr" | "CString" | "CStr"
            | "PathBuf" | "Path" | "File" | "OpenOptions" | "BufReader" | "BufWriter"
            | "BufRead" | "Read" | "Write" | "Seek" | "Cursor" | "Stdin" | "Stdout" | "Stderr"
            | "Option" | "Result" | "Box" | "Arc" | "Rc" | "Weak" | "Cow" | "Cell" | "RefCell"
            | "OnceCell" | "OnceLock" | "LazyLock" | "Mutex" | "RwLock" | "Condvar" | "Barrier"
            | "AtomicBool" | "AtomicUsize" | "AtomicIsize" | "AtomicU8" | "AtomicU32"
            | "AtomicU64" | "Pin" | "PhantomData" | "Duration" | "Instant" | "SystemTime"
            | "Command" | "Stdio" | "Child" | "Thread" | "JoinHandle" | "IpAddr" | "Ipv4Addr"
            | "Ipv6Addr" | "SocketAddr" | "TcpStream" | "TcpListener" | "UdpSocket" | "Regex"
            | "RegexBuilder" | "RegexSet" | "Capture" | "Captures" | "Match" | "Value" | "Map"
            | "Error" | "Context" | "DateTime" | "Utc" | "NaiveDateTime" | "DiGraph" | "Graph"
            | "NodeIndex" | "EdgeIndex" | "Direction" | "Database" | "Connection"
            | "SystemConfig" | "Parser" | "Tree" | "Node" | "Language" | "BStr" | "BString"
            | "ByteSlice" | "ByteVec" | "StandardStream" | "ColorChoice" | "ColorSpec"
            | "TempDir" | "NamedTempFile" | "Ordering" | "Formatter" | "Range"
            | "RangeInclusive" | "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "u8" | "u16"
            | "u32" | "u64" | "u128" | "usize" | "f32" | "f64" | "bool" | "char"
            | "Promise" | "Array" | "Set" | "RegExp" | "Date" | "Buffer" | "JSON" | "Math"
            | "Object" | "Number" | "Boolean" | "dict" | "list" | "set" | "tuple" | "bytes"
            | "bytearray" | "int" | "float"
    )
}

/// Returns true if `name` is a ubiquitous stdlib / trait method name that should be classified as
/// `external_calls` when invoked on an untyped or non-workspace receiver (preventing homonym
/// hijacking of workspace methods like `len`, `as_bytes`, `ok`, `lines`, `new`, `as_str`).
pub(super) fn is_ubiquitous_stdlib_method(name: &str) -> bool {
    matches!(
        name,
        "new" | "with_capacity" | "default" | "clone" | "clone_from" | "from" | "try_from"
            | "into" | "try_into" | "as_ref" | "as_mut" | "as_str" | "as_bytes" | "as_slice"
            | "as_mut_slice" | "as_ptr" | "as_mut_ptr" | "as_os_str" | "as_path" | "to_string"
            | "to_owned" | "to_vec" | "to_path_buf" | "to_str" | "to_string_lossy"
            | "to_lowercase" | "to_uppercase" | "to_ascii_lowercase" | "to_ascii_uppercase"
            | "to_bits" | "from_bits" | "to_le_bytes" | "to_be_bytes" | "from_le_bytes"
            | "from_be_bytes" | "len" | "is_empty" | "capacity" | "reserve" | "shrink_to_fit"
            | "clear" | "truncate" | "resize" | "push" | "push_str" | "push_back" | "push_front"
            | "pop" | "pop_back" | "pop_front" | "extend" | "extend_from_slice" | "append"
            | "insert" | "remove" | "swap_remove" | "retain" | "drain" | "split_off"
            | "contains" | "contains_key" | "get" | "get_mut" | "get_unchecked" | "entry"
            | "or_insert" | "or_insert_with" | "or_default" | "and_modify" | "keys" | "values"
            | "values_mut" | "iter" | "iter_mut" | "into_iter" | "into_values" | "into_keys"
            | "map" | "flat_map" | "filter" | "filter_map" | "fold" | "try_fold" | "reduce"
            | "for_each" | "try_for_each" | "collect" | "any" | "all" | "find" | "find_map"
            | "position" | "rposition" | "enumerate" | "zip" | "chain" | "take" | "take_while"
            | "skip" | "skip_while" | "rev" | "cloned" | "copied" | "count" | "sum" | "product"
            | "max" | "min" | "max_by" | "min_by" | "max_by_key" | "min_by_key" | "cmp"
            | "partial_cmp" | "total_cmp" | "clamp" | "abs" | "pow" | "powi" | "powf" | "sqrt"
            | "ln" | "log2" | "log10" | "floor" | "ceil" | "round" | "is_finite" | "is_nan"
            | "saturating_add" | "saturating_sub" | "saturating_mul" | "checked_add"
            | "checked_sub" | "checked_mul" | "checked_div" | "wrapping_add" | "wrapping_sub"
            | "sort" | "sort_unstable" | "sort_by" | "sort_by_key" | "sort_unstable_by"
            | "sort_unstable_by_key" | "dedup" | "dedup_by" | "reverse" | "swap"
            | "binary_search" | "binary_search_by" | "first" | "last" | "first_mut"
            | "last_mut" | "split" | "rsplit" | "split_once" | "rsplit_once" | "splitn"
            | "rsplitn" | "split_whitespace" | "lines" | "bytes" | "chars" | "char_indices"
            | "trim" | "trim_start" | "trim_end" | "trim_matches" | "trim_start_matches"
            | "trim_end_matches" | "starts_with" | "ends_with" | "strip_prefix" | "strip_suffix"
            | "replace" | "replacen" | "repeat" | "join" | "concat" | "parse" | "ok" | "err"
            | "is_ok" | "is_err" | "is_some" | "is_none" | "is_some_and" | "is_none_or"
            | "unwrap" | "unwrap_or" | "unwrap_or_else" | "unwrap_or_default"
            | "unwrap_unchecked" | "expect" | "map_or" | "map_or_else" | "map_err" | "and"
            | "and_then" | "or" | "or_else" | "ok_or" | "ok_or_else" | "transpose" | "flatten"
            | "as_deref" | "as_deref_mut" | "fmt" | "eq" | "ne" | "hash" | "drop" | "deref"
            | "deref_mut" | "borrow" | "borrow_mut" | "lock" | "try_lock" | "read" | "write"
            | "read_to_end" | "read_to_string" | "read_line" | "read_exact" | "write_all"
            | "write_fmt" | "flush" | "seek" | "open" | "create" | "exists" | "is_file"
            | "is_dir" | "is_symlink" | "is_absolute" | "is_relative" | "parent" | "file_name"
            | "file_stem" | "extension" | "with_extension" | "with_file_name" | "canonicalize"
            | "metadata" | "display" | "components" | "ancestors" | "next" | "next_back"
            | "peek" | "size_hint" | "is_ascii" | "is_ascii_digit" | "is_ascii_alphabetic"
            | "is_ascii_alphanumeric" | "is_ascii_uppercase" | "is_ascii_lowercase"
            | "is_ascii_whitespace" | "is_alphabetic" | "is_alphanumeric" | "is_numeric"
            | "is_uppercase" | "is_lowercase" | "is_whitespace" | "to_digit"
            // JS / TS / Python / common library methods
            | "slice" | "splice" | "indexOf" | "lastIndexOf" | "includes" | "forEach" | "some"
            | "every" | "startsWith" | "endsWith" | "toLowerCase" | "toUpperCase" | "substring"
            | "substr" | "match" | "replaceAll" | "has" | "add" | "delete" | "set" | "entries"
            | "stringify" | "log" | "info" | "warn" | "error" | "debug" | "trace" | "print"
            | "println" | "format" | "dumps" | "loads" | "strip" | "lstrip" | "rstrip" | "lower"
            | "upper" | "startswith" | "endswith" | "items" | "update" | "setdefault"
            | "decode" | "encode" | "toBeDefined" | "toBe" | "toEqual" | "describe" | "it"
            | "test" | "assert" | "assert_eq" | "json" | "status" | "into_inner" | "get_ref"
            | "index" | "id" | "source" | "target" | "weight" | "context" | "with_context"
            | "utf8_text" | "kind" | "child_by_field_name" | "named_child" | "named_children"
            | "children" | "walk" | "start_position" | "end_position" | "start_byte"
            | "end_byte"
    )
}

/// Returns true if a free-function name is a known language builtin / enum variant constructor.
pub(super) fn is_common_free_builtin(name: &str) -> bool {
    matches!(
        name,
        "Some" | "None" | "Ok" | "Err" | "Box" | "Vec" | "String" | "len" | "print" | "println"
            | "format" | "range" | "int" | "str" | "float" | "bool" | "list" | "dict" | "set"
            | "tuple" | "isinstance" | "issubclass" | "hasattr" | "getattr" | "setattr"
            | "enumerate" | "zip" | "map" | "filter" | "sorted" | "reversed" | "sum" | "min"
            | "max" | "abs" | "any" | "all" | "open" | "type" | "super" | "iter" | "next"
            | "parseInt" | "parseFloat" | "isNaN" | "Number" | "Boolean" | "Object" | "Array"
            | "Error" | "Promise" | "setTimeout" | "clearTimeout" | "require" | "describe"
            | "it" | "test" | "expect" | "assert" | "assert_eq" | "Router" | "Flask" | "make"
            | "append" | "cap" | "close" | "delete" | "copy" | "panic" | "recover" | "new"
    )
}

/// Split a chained receiver qualifier (e.g. `Builder::new(1).with_x(2)` or `self.field.a()`)
/// into top-level `.` segments (ignoring `.` inside `(...)`, `[...]`, `{...}`, `<...>`).
fn split_top_level_dots(input: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_paren = 0usize;
    let mut depth_bracket = 0usize;
    let mut depth_brace = 0usize;
    let mut depth_angle = 0usize;
    let mut start = 0usize;

    for (idx, ch) in input.char_indices() {
        match ch {
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            '[' => depth_bracket += 1,
            ']' => depth_bracket = depth_bracket.saturating_sub(1),
            '{' => depth_brace += 1,
            '}' => depth_brace = depth_brace.saturating_sub(1),
            '<' => depth_angle += 1,
            '>' => depth_angle = depth_angle.saturating_sub(1),
            '.' if depth_paren == 0
                && depth_bracket == 0
                && depth_brace == 0
                && depth_angle == 0 =>
            {
                parts.push(input[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = input[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

/// Extract the root receiver of a fluent builder or method chain qualifier.
pub(super) fn extract_fluent_chain_root(
    qualifier: &str,
    workspace_crate_roots: &HashSet<String>,
) -> Option<ChainRoot> {
    let trimmed = qualifier
        .trim()
        .trim_start_matches(['&', '*', '('])
        .trim_end_matches(['?', ')'])
        .trim();
    if trimmed.is_empty() {
        return None;
    }

    let segments = split_top_level_dots(trimmed);
    let first = *segments.first()?;
    let first_clean = first.trim_end_matches('?').trim();

    if first_clean.contains("::") {
        let before_call = first_clean.split('(').next().unwrap_or(first_clean).trim();
        let path_segs: Vec<&str> = before_call
            .split("::")
            .map(|s| s.split('<').next().unwrap_or(s).trim())
            .filter(|s| !s.is_empty())
            .collect();
        if path_segs.is_empty() {
            return None;
        }
        if is_external_crate_or_module_root(path_segs[0], workspace_crate_roots) {
            return Some(ChainRoot::ExternalRoot(path_segs[0].to_string()));
        }
        if path_segs[0] == "Self" {
            return Some(ChainRoot::SelfRef);
        }
        // In `Builder::new` or `crate::foo::Builder::from_config`, pick the last Uppercase segment
        for (i, &seg) in path_segs.iter().enumerate().rev() {
            if seg.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                let prefix = if i > 0 {
                    Some(path_segs[..i].join("::"))
                } else {
                    None
                };
                return Some(ChainRoot::Type {
                    type_name: seg.to_string(),
                    module_prefix: prefix,
                });
            }
        }
        return None;
    }

    if first_clean == "self" || first_clean == "this" {
        if let Some(&second) = segments.get(1) {
            let second_clean = second.trim_end_matches('?').trim();
            if !second_clean.contains('(')
                && second_clean
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !second_clean.is_empty()
            {
                return Some(ChainRoot::SelfField(second_clean.to_string()));
            }
        }
        return Some(ChainRoot::SelfRef);
    }

    if let Some(ctor) = first_clean.strip_suffix(')') {
        let callee = ctor.split('(').next().unwrap_or("").trim();
        let callee = callee.split('<').next().unwrap_or(callee).trim();
        if callee.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return Some(ChainRoot::Type {
                type_name: callee.to_string(),
                module_prefix: None,
            });
        }
        return None;
    }

    if first_clean
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        if is_external_crate_or_module_root(first_clean, workspace_crate_roots) {
            return Some(ChainRoot::ExternalRoot(first_clean.to_string()));
        }
        return Some(ChainRoot::LocalVar(first_clean.to_string()));
    }

    None
}

pub(super) fn detect_owner_type(
    node: &super::schema::ChronosNode,
    local_type_map: &std::collections::HashMap<(super::schema::NodeId, String), String>,
) -> Option<String> {
    for key in ["Self", "self", "this"] {
        if let Some(ty) = local_type_map.get(&(node.id.clone(), key.to_string())) {
            return Some(ty.clone());
        }
    }
    if let Some((prefix, _)) = node.name.rsplit_once(['.', ':']) {
        let last = prefix
            .trim_end_matches(':')
            .rsplit(['.', ':'])
            .next()
            .unwrap_or("");
        if last.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return Some(last.to_string());
        }
    }
    let q_segs: Vec<&str> = node.qualified_name.split("::").collect();
    if q_segs.len() >= 3 {
        let owner = q_segs[q_segs.len() - 2];
        if owner.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            return Some(owner.to_string());
        }
    }
    None
}

fn strip_file_extension(file_norm: &str) -> String {
    let base = file_norm
        .rsplit_once('.')
        .map(|(stem, _)| stem)
        .unwrap_or(file_norm);
    for suffix in ["/mod", "/lib", "/index", "/__init__"] {
        if let Some(stripped) = base.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    base.to_string()
}

pub(super) fn module_path_matches_file(
    module_path: &str,
    candidate_file: &str,
    workspace_crate_roots: &HashSet<String>,
) -> bool {
    let mut norm = module_path.trim().replace("::", "/");
    while let Some(rest) = norm
        .strip_prefix("crate/")
        .or_else(|| norm.strip_prefix("super/"))
        .or_else(|| norm.strip_prefix("self/"))
        .or_else(|| norm.strip_prefix("./"))
        .or_else(|| norm.strip_prefix("../"))
    {
        norm = rest.to_string();
    }
    if norm.contains('.') && !norm.contains('/') {
        norm = norm.replace('.', "/");
    }
    norm = strip_file_extension(&norm);
    if norm.is_empty() {
        return false;
    }

    let cand_stem = strip_file_extension(candidate_file);
    if path_ends_with_segments(&cand_stem, &norm) {
        return true;
    }

    if let Some((first, rest)) = norm.split_once('/') {
        if workspace_crate_roots.contains(first) && path_ends_with_segments(&cand_stem, rest) {
            return true;
        }
    }
    false
}

fn path_ends_with_segments(full: &str, suffix: &str) -> bool {
    if full == suffix {
        return true;
    }
    full.strip_suffix(suffix)
        .is_some_and(|prefix| prefix.ends_with('/'))
}

pub(super) fn is_parent_module_file(caller_file: &str, candidate_file: &str) -> bool {
    let Some((caller_dir, _)) = caller_file.rsplit_once('/') else {
        return false;
    };
    let cand_stem = strip_file_extension(candidate_file);
    if cand_stem == caller_dir {
        return true;
    }
    if let Some((grandparent, _)) = caller_dir.rsplit_once('/') {
        return cand_stem == grandparent || candidate_file.starts_with(&format!("{grandparent}/"));
    }
    false
}

/// Normalize an HTTP route or client URL into a canonical path pattern for cross-boundary stitching.
/// Examples:
/// - `"GET /api/orders/:id"` -> `Some("/api/orders/{*}")`
/// - `"ROUTE::/api/orders/${orderId}?expand=1"` -> `Some("/api/orders/{*}")`
/// - `"http://localhost:8000/api/orders/42"` -> `Some("/api/orders/{*}")`
/// - `"/api/orders/{order_id}"` -> `Some("/api/orders/{*}")`
pub fn normalize_http_route(raw: &str) -> Option<String> {
    let mut s = raw.trim().trim_matches(['"', '\'', '`']);
    if let Some(rest) = s.strip_prefix("ROUTE::") {
        s = rest.trim();
    }
    for method in ["GET ", "POST ", "PUT ", "DELETE ", "PATCH ", "HEAD ", "OPTIONS "] {
        if let Some(rest) = s.strip_prefix(method) {
            s = rest.trim();
            break;
        }
    }
    if let Some(after_scheme) = s
        .strip_prefix("http://")
        .or_else(|| s.strip_prefix("https://"))
    {
        let slash_pos = after_scheme.find('/')?;
        s = &after_scheme[slash_pos..];
    }
    if !s.starts_with('/') {
        return None;
    }
    if let Some(q_pos) = s.find(['?', '#']) {
        s = &s[..q_pos];
    }
    let mut parts: Vec<String> = Vec::new();
    for seg in s.split('/') {
        let seg = seg.trim();
        if seg.is_empty() {
            continue;
        }
        let is_param = seg.starts_with(':')
            || seg.starts_with('{')
            || seg.starts_with('$')
            || seg.starts_with('<')
            || seg.contains("${")
            || seg.contains('{')
            || seg.chars().all(|c| c.is_ascii_digit());
        if is_param {
            parts.push("{*}".to_string());
        } else {
            parts.push(seg.to_lowercase());
        }
    }
    if parts.is_empty() {
        Some("/".to_string())
    } else {
        Some(format!("/{}", parts.join("/")))
    }
}

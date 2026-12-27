//! # Polyglot SCIP Indexer Dialects
//!
//! Normalizes symbol-kind classification, short-name extraction, and call-site syntax
//! across `rust-analyzer`, `scip-typescript`, `scip-python`, and generic SCIP indexers.

use super::sanitize::strip_bidi_controls;
use scip::types::{descriptor::Suffix, symbol_information::Kind as SymbolKind, PositionEncoding};
use serde::{Deserialize, Serialize};

/// Supported SCIP producer dialects with language-specific symbol & call-site semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum ScipDialect {
    RustAnalyzer,
    ScipTypeScript,
    ScipPython,
    #[default]
    Generic,
}

impl ScipDialect {
    /// Detect the SCIP dialect from `Metadata.tool_info.name`, `Document.language`, or symbol scheme.
    pub fn detect(tool_name: &str, doc_language: &str, symbol: &str) -> Self {
        let tool = tool_name.to_ascii_lowercase();
        if tool.contains("rust-analyzer") || tool == "rust" {
            return Self::RustAnalyzer;
        }
        if tool.contains("scip-typescript")
            || tool.contains("typescript")
            || tool.contains("javascript")
        {
            return Self::ScipTypeScript;
        }
        if tool.contains("scip-python") || tool.contains("python") || tool.contains("pyright") {
            return Self::ScipPython;
        }
        match doc_language.to_ascii_lowercase().as_str() {
            "rust" | "rs" => return Self::RustAnalyzer,
            "typescript" | "typescriptreact" | "javascript" | "javascriptreact" | "tsx" | "jsx" => {
                return Self::ScipTypeScript;
            }
            "python" | "py" => return Self::ScipPython,
            _ => {}
        }
        if symbol.starts_with("rust-analyzer ") {
            Self::RustAnalyzer
        } else if symbol.starts_with("scip-typescript ") {
            Self::ScipTypeScript
        } else if symbol.starts_with("scip-python ") {
            Self::ScipPython
        } else {
            Self::Generic
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RustAnalyzer => "rust-analyzer",
            Self::ScipTypeScript => "scip-typescript",
            Self::ScipPython => "scip-python",
            Self::Generic => "generic",
        }
    }

    /// Determine whether a SCIP symbol represents a callable function, method, constructor,
    /// arrow/CJS function binding (`Suffix::Term`), or macro in this dialect.
    pub fn is_callable_symbol(
        self,
        symbol: &str,
        sym_kind: Option<SymbolKind>,
        def_window_lines: Option<&[&str]>,
    ) -> bool {
        if symbol.is_empty() || symbol.starts_with("local ") {
            return false;
        }
        if let Some(kind) = sym_kind {
            if is_explicit_callable_kind(kind) {
                return true;
            }
            if is_explicit_non_callable_kind(kind) {
                return false;
            }
        }
        if let Ok(parsed) = scip::symbol::parse_symbol(symbol) {
            if let Some(last) = parsed.descriptors.last() {
                if let Ok(suffix) = last.suffix.enum_value() {
                    return match suffix {
                        Suffix::Method | Suffix::Macro => true,
                        Suffix::Term => self.is_callable_term(def_window_lines),
                        _ => false,
                    };
                }
            }
        }
        if let Some(before) = symbol.strip_suffix(").") {
            if let Some(open) = before.rfind('(') {
                return before[open + 1..]
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '_'));
            }
        }
        if symbol.ends_with("<constructor>()") || symbol.ends_with("<constructor>().") {
            return true;
        }
        matches!(self, Self::ScipTypeScript)
            && symbol.ends_with('.')
            && !symbol.ends_with("#.")
            && !symbol.ends_with("/.")
            && self.is_callable_term(def_window_lines)
    }

    fn is_callable_term(self, def_window_lines: Option<&[&str]>) -> bool {
        match self {
            Self::RustAnalyzer => false,
            Self::ScipTypeScript => def_window_lines
                .filter(|l| !l.is_empty())
                .is_none_or(looks_like_ts_callable_def),
            Self::ScipPython => def_window_lines
                .filter(|l| !l.is_empty())
                .is_none_or(looks_like_py_callable_def),
            Self::Generic => def_window_lines.filter(|l| !l.is_empty()).is_some_and(|l| {
                looks_like_ts_callable_def(l) || looks_like_py_callable_def(l)
            }),
        }
    }

    /// Extract `(short_name, owner_type)` from a SCIP symbol, stripping backticks and BiDi chars.
    pub fn extract_short_name_and_owner(self, symbol: &str) -> (String, Option<String>) {
        let mut owner: Option<String> = None;
        let mut raw_name: Option<String> = None;

        if let Ok(parsed) = scip::symbol::parse_symbol(symbol) {
            if let Some(last) = parsed.descriptors.last().filter(|d| !d.name.is_empty()) {
                raw_name = Some(last.name.clone());
            }
            if parsed.descriptors.len() >= 2 {
                let prev = &parsed.descriptors[parsed.descriptors.len() - 2];
                if matches!(prev.suffix.enum_value(), Ok(Suffix::Type)) && !prev.name.is_empty() {
                    owner = Some(normalize_owner_name(&prev.name));
                }
            }
        }

        let name_str = raw_name.unwrap_or_else(|| fallback_extract_name(symbol));
        let cleaned = strip_bidi_controls(&name_str).trim_matches('`').to_string();
        if cleaned == "<constructor>" || cleaned == "constructor" {
            return ("constructor".to_string(), owner);
        }
        if let Some((left, right)) = cleaned.rsplit_once('.') {
            if !right.is_empty() {
                if owner.is_none() && !left.is_empty() {
                    owner = Some(normalize_owner_name(left));
                }
                return (right.trim_matches('`').to_string(), owner);
            }
        }
        if owner.is_none() {
            if let Some(start) = symbol.rfind("impl#[") {
                if let Some(end) = symbol[start + 6..].find(']') {
                    let ty = normalize_owner_name(&symbol[start + 6..start + 6 + end]);
                    if !ty.is_empty() {
                        owner = Some(ty);
                    }
                }
            }
        }
        (cleaned, owner)
    }

    pub fn extract_short_name(self, symbol: &str) -> String {
        self.extract_short_name_and_owner(symbol).0
    }

    /// Verify whether a SCIP reference occurrence appears in call position for this dialect.
    pub fn looks_like_call_site(
        self,
        lines: &[&str],
        start_line: usize,
        start_char: usize,
        end_line: usize,
        end_char: usize,
        encoding: PositionEncoding,
    ) -> bool {
        let Some(end_text) = lines.get(end_line) else {
            return false;
        };
        let tail = slice_from_column(end_text, end_char, encoding).trim_start();
        if self.starts_with_call_opener(tail) {
            return true;
        }
        if matches!(self, Self::ScipPython | Self::Generic) && start_line == end_line {
            if let Some(start_text) = lines.get(start_line) {
                let prefix = slice_to_column(start_text, start_char, encoding).trim_start();
                if prefix.starts_with('@')
                    && (tail.is_empty() || tail.starts_with('#') || tail.starts_with('('))
                {
                    return true;
                }
            }
        }
        let is_comment = tail.is_empty()
            || tail.starts_with("//")
            || (matches!(self, Self::ScipPython | Self::Generic) && tail.starts_with('#'));
        if is_comment {
            if let Some(next_line) = lines.get(end_line + 1) {
                return self.starts_with_call_opener(next_line.trim_start());
            }
        }
        false
    }

    fn starts_with_call_opener(self, trimmed: &str) -> bool {
        if trimmed.starts_with('(') {
            return true;
        }
        match self {
            Self::RustAnalyzer => trimmed.starts_with("::<"),
            Self::ScipTypeScript => {
                trimmed.starts_with("?.(")
                    || starts_with_generic_call(trimmed)
                    || trimmed.strip_prefix("?.").is_some_and(starts_with_generic_call)
            }
            Self::ScipPython => false,
            Self::Generic => {
                trimmed.starts_with("::<")
                    || trimmed.starts_with("?.(")
                    || starts_with_generic_call(trimmed)
            }
        }
    }
}

fn is_explicit_callable_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Function
            | SymbolKind::Method
            | SymbolKind::Constructor
            | SymbolKind::AbstractMethod
            | SymbolKind::MethodAlias
            | SymbolKind::MethodSpecification
            | SymbolKind::Macro
    )
}

fn is_explicit_non_callable_kind(kind: SymbolKind) -> bool {
    matches!(
        kind,
        SymbolKind::Class | SymbolKind::Interface | SymbolKind::Enum | SymbolKind::EnumMember
            | SymbolKind::Module | SymbolKind::Namespace | SymbolKind::Type
            | SymbolKind::TypeAlias | SymbolKind::TypeParameter | SymbolKind::Parameter
            | SymbolKind::Boolean | SymbolKind::Number | SymbolKind::String
            | SymbolKind::Array | SymbolKind::Struct | SymbolKind::Trait
    )
}

fn looks_like_ts_callable_def(window: &[&str]) -> bool {
    let joined = window.join("\n");
    joined.contains("=>")
        || joined.contains("function")
        || joined.contains("exports.")
        || joined.contains("module.exports")
        || joined.contains("async ")
        || window
            .first()
            .is_some_and(|f| f.contains('(') && !f.trim_start().starts_with("if"))
}

fn looks_like_py_callable_def(window: &[&str]) -> bool {
    window.iter().any(|l| {
        let t = l.trim_start();
        t.starts_with("def ") || t.starts_with("async def ") || t.starts_with('@') || t.contains("lambda ")
    })
}

fn normalize_owner_name(raw: &str) -> String {
    let stripped = strip_bidi_controls(raw);
    let clean = stripped.trim_matches('`');
    clean.rsplit(['/', ':', '.']).next().unwrap_or(clean).trim_matches('`').to_string()
}

fn fallback_extract_name(symbol: &str) -> String {
    let before_suffix = symbol.strip_suffix(").").or_else(|| symbol.strip_suffix('.')).unwrap_or(symbol);
    let before_paren = before_suffix.rfind('(').map_or(before_suffix, |i| &before_suffix[..i]);
    before_paren.rsplit(['/', '#', ' ', ':', ']']).next().unwrap_or(before_paren).trim_matches('`').to_string()
}

/// Detect TypeScript/Java generic call syntax `fn<T, U>(...)` without matching comparisons (`a < b`).
fn starts_with_generic_call(trimmed: &str) -> bool {
    if !trimmed.starts_with('<') {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let max_scan = bytes.len().min(256);
    let (mut depth, mut i) = (0usize, 0usize);
    while i < max_scan {
        match bytes[i] {
            b'<' => {
                depth += 1;
                if depth > 8 {
                    return false;
                }
            }
            b'>' => {
                if i > 0 && bytes[i - 1] == b'=' {
                    i += 1;
                    continue;
                }
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    let rest = trimmed[i + 1..].trim_start();
                    return rest.starts_with('(') || rest.starts_with("?.(");
                }
            }
            b';' | b'{' | b'}' => return false,
            b'&' if i + 1 < max_scan && bytes[i + 1] == b'&' => return false,
            b'|' if i + 1 < max_scan && bytes[i + 1] == b'|' => return false,
            _ => {}
        }
        i += 1;
    }
    false
}

fn slice_from_column(line: &str, col: usize, encoding: PositionEncoding) -> &str {
    &line[column_to_byte_offset(line, col, encoding)..]
}

fn slice_to_column(line: &str, col: usize, encoding: PositionEncoding) -> &str {
    &line[..column_to_byte_offset(line, col, encoding)]
}

fn column_to_byte_offset(line: &str, col: usize, encoding: PositionEncoding) -> usize {
    match encoding {
        PositionEncoding::UTF16CodeUnitOffsetFromLineStart => {
            let mut pos = 0usize;
            for (byte_idx, ch) in line.char_indices() {
                if pos >= col {
                    return byte_idx;
                }
                pos += ch.len_utf16();
            }
            line.len()
        }
        PositionEncoding::UTF32CodeUnitOffsetFromLineStart => line
            .char_indices()
            .nth(col)
            .map_or(line.len(), |(idx, _)| idx),
        _ => {
            let mut idx = col.min(line.len());
            while idx < line.len() && !line.is_char_boundary(idx) {
                idx += 1;
            }
            idx
        }
    }
}

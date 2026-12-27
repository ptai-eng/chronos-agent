//! SCIP ground-truth oracle backed by the hardened, polyglot `chronos_core::scip` engine.

use anyhow::{Context, Result};
use chronos_core::scip::{
    decoder::{
        decode_scip_file, decode_scip_index, extract_occurrence_range as core_extract_range,
        DecodedScipIndex, ScipDecodeLimits, ScipDecodeOptions,
    },
    dialect::ScipDialect,
};
use scip::types::{Index, Occurrence, PositionEncoding};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// Internal function/method definition indexed by SCIP (1-based line).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OracleDef {
    pub file: String,
    pub line: usize,
    pub symbol: String,
    pub short_name: String,
}

/// Ground-truth internal function/method call occurrence extracted from SCIP (1-based lines).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OracleCall {
    pub file: String,
    pub line: usize,
    pub def_file: String,
    pub def_line: usize,
    pub symbol: String,
    pub short_name: String,
}

/// Summary of all internal function calls and coverage metadata extracted from an `index.scip`.
#[derive(Debug, Clone, Default)]
pub struct ScipOracleReport {
    pub calls: Vec<OracleCall>,
    pub internal_fn_defs: usize,
    pub oracle_files: BTreeSet<String>,
    pub dialect: ScipDialect,
    pub rejected_paths: usize,
    pub skipped_import_or_non_call_refs: usize,
    pub skipped_external_refs: usize,
    pub unreadable_source_files: usize,
    pub residual_unknowns: Vec<String>,
}

/// Read and parse a binary `index.scip` file using Gate G4 bounds, then extract ground-truth calls.
pub fn load_oracle_from_scip_file(
    scip_path: &Path,
    workspace_root: &Path,
) -> Result<ScipOracleReport> {
    load_oracle_from_scip_file_with_prefix(scip_path, workspace_root, None)
}

/// Read and parse a binary `index.scip` file with an optional monorepo `project_root_prefix`.
pub fn load_oracle_from_scip_file_with_prefix(
    scip_path: &Path,
    workspace_root: &Path,
    project_root_prefix: Option<&str>,
) -> Result<ScipOracleReport> {
    let opts = ScipDecodeOptions {
        workspace_root: Some(workspace_root),
        project_root_prefix,
        limits: ScipDecodeLimits::default(),
    };
    let decoded = decode_scip_file(scip_path, &opts)
        .with_context(|| format!("Failed to decode SCIP index at {}", scip_path.display()))?;
    Ok(from_decoded(decoded))
}

/// Extract internal function/method calls from an in-memory `scip::types::Index`.
pub fn extract_oracle_from_index(
    index: &Index,
    workspace_root: Option<&Path>,
) -> ScipOracleReport {
    let opts = ScipDecodeOptions {
        workspace_root,
        project_root_prefix: None,
        limits: ScipDecodeLimits::default(),
    };
    match decode_scip_index(index, &opts) {
        Ok(decoded) => from_decoded(decoded),
        Err(e) => ScipOracleReport {
            residual_unknowns: vec![format!("SCIP decode failed: {e}")],
            ..Default::default()
        },
    }
}

fn from_decoded(decoded: DecodedScipIndex) -> ScipOracleReport {
    let calls = decoded
        .calls
        .into_iter()
        .map(|c| OracleCall {
            file: c.file,
            line: c.line,
            def_file: c.def_file,
            def_line: c.def_line,
            symbol: c.symbol,
            short_name: c.short_name,
        })
        .collect();
    ScipOracleReport {
        calls,
        internal_fn_defs: decoded.definitions.len(),
        oracle_files: decoded.indexed_files,
        dialect: decoded.dialect,
        rejected_paths: decoded.rejected_paths,
        skipped_import_or_non_call_refs: decoded.skipped_import_or_non_call_refs,
        skipped_external_refs: decoded.skipped_external_refs,
        unreadable_source_files: decoded.unreadable_source_files,
        residual_unknowns: decoded.residual_unknowns,
    }
}

/// Returns true if a SCIP symbol string denotes a callable function/method descriptor.
pub fn is_function_or_method_symbol(symbol: &str) -> bool {
    let dialect = ScipDialect::detect("", "", symbol);
    dialect.is_callable_symbol(symbol, None, None)
}

/// Extract the bare function/method identifier from a SCIP symbol string.
pub fn extract_scip_method_short_name(symbol: &str) -> String {
    let dialect = ScipDialect::detect("", "", symbol);
    dialect.extract_short_name(symbol)
}

/// Decode a SCIP occurrence range into 0-based `(start_line, start_char, end_line, end_char)`.
pub fn extract_occurrence_range(occ: &Occurrence) -> Option<(usize, usize, usize, usize)> {
    core_extract_range(occ)
}

/// Check whether `(end_line, end_char)` in `lines` is immediately followed by a call opener.
pub fn looks_like_call_site(
    lines: &[&str],
    end_line: usize,
    end_char: usize,
    encoding: PositionEncoding,
) -> bool {
    ScipDialect::Generic.looks_like_call_site(lines, end_line, 0, end_line, end_char, encoding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use scip::types::{Document, SingleLineRange, SymbolRole};

    fn make_occ(symbol: &str, line0: i32, start_c: i32, end_c: i32, roles: i32) -> Occurrence {
        let mut occ = Occurrence::new();
        occ.symbol = symbol.to_string();
        occ.range = vec![line0, start_c, end_c];
        occ.symbol_roles = roles;
        occ
    }

    #[test]
    fn filters_imports_and_converts_zero_based_lines_to_one_based() {
        let sym_helper = "rust-analyzer cargo demo 0.1.0 util/helper().";
        let sym_ext = "rust-analyzer cargo std 1.0.0 println().";

        let mut def_doc = Document::new();
        def_doc.relative_path = "src/util.rs".to_string();
        def_doc.text = "pub fn helper(x: i32) -> i32 { x + 1 }\n".to_string();
        def_doc.occurrences.push(make_occ(
            sym_helper,
            0,
            7,
            13,
            SymbolRole::Definition as i32,
        ));

        let mut caller_doc = Document::new();
        caller_doc.relative_path = r"src\main.rs".to_string();
        caller_doc.text = concat!(
            "use crate::util::helper;\n",
            "fn run() {\n",
            "    let f = helper;\n",
            "    let a = helper(42);\n",
            "    let b = helper::<i32>(7);\n",
            "    println!(\"{a} {b}\");\n",
            "}\n",
        )
        .to_string();

        caller_doc
            .occurrences
            .push(make_occ(sym_helper, 0, 17, 23, 0));
        caller_doc
            .occurrences
            .push(make_occ(sym_helper, 2, 12, 18, 0));
        caller_doc
            .occurrences
            .push(make_occ(sym_helper, 3, 12, 18, 0));

        let mut turbo = Occurrence::new();
        turbo.symbol = sym_helper.to_string();
        let mut slr = SingleLineRange::new();
        slr.line = 4;
        slr.start_character = 12;
        slr.end_character = 18;
        turbo.set_single_line_range(slr);
        caller_doc.occurrences.push(turbo);

        caller_doc
            .occurrences
            .push(make_occ(sym_ext, 5, 4, 11, 0));

        let mut index = Index::new();
        index.documents.push(def_doc);
        index.documents.push(caller_doc);

        let report = extract_oracle_from_index(&index, None);
        assert_eq!(report.internal_fn_defs, 1);
        assert_eq!(report.skipped_import_or_non_call_refs, 2);
        assert_eq!(report.skipped_external_refs, 1);
        assert_eq!(report.calls.len(), 2);

        assert_eq!(
            report.calls[0],
            OracleCall {
                file: "src/main.rs".to_string(),
                line: 4,
                def_file: "src/util.rs".to_string(),
                def_line: 1,
                symbol: sym_helper.to_string(),
                short_name: "helper".to_string(),
            }
        );
        assert_eq!(report.calls[1].line, 5);
        assert_eq!(report.calls[1].def_line, 1);
    }

    #[test]
    fn handles_polyglot_typescript_python_and_rust_symbols() {
        assert!(is_function_or_method_symbol(
            "rust-analyzer cargo demo 0.1.0 Foo#new(+1)."
        ));
        assert!(!is_function_or_method_symbol("local 42"));
        assert!(!is_function_or_method_symbol(
            "rust-analyzer cargo demo 0.1.0 Foo#"
        ));
        assert_eq!(
            extract_scip_method_short_name("rust-analyzer cargo demo 0.1.0 Foo#new(+1)."),
            "new"
        );
        assert!(is_function_or_method_symbol(
            "rust-analyzer cargo chronos-core 2.0.0 graph/schema/impl#[ChronosGraph]new()."
        ));
        assert_eq!(
            extract_scip_method_short_name(
                "rust-analyzer cargo chronos-core 2.0.0 graph/schema/impl#[ChronosGraph]new()."
            ),
            "new"
        );
        // TypeScript arrow/CJS `Suffix::Term` + `<constructor>`
        assert!(is_function_or_method_symbol(
            "scip-typescript npm demo 1.0.0 src/`app.ts`/handleOrder."
        ));
        assert_eq!(
            extract_scip_method_short_name(
                "scip-typescript npm demo 1.0.0 src/`app.ts`/OrderService#`<constructor>`()."
            ),
            "constructor"
        );
        // Python class method `#`
        assert!(is_function_or_method_symbol(
            "scip-python python demo 1.0.0 `api.routes`/UserService#get_user()."
        ));
        assert_eq!(
            extract_scip_method_short_name(
                "scip-python python demo 1.0.0 `api.routes`/UserService#get_user()."
            ),
            "get_user"
        );

        let lines = vec!["/* → */ foo(1);", "cb?.(x);", "fetchData<User>(id);"];
        let end_byte = lines[0].find('(').unwrap();
        assert!(looks_like_call_site(
            &lines,
            0,
            end_byte,
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart
        ));
        assert!(ScipDialect::ScipTypeScript.looks_like_call_site(
            &lines,
            1,
            0,
            1,
            2,
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart
        ));
        assert!(ScipDialect::ScipTypeScript.looks_like_call_site(
            &lines,
            2,
            0,
            2,
            9,
            PositionEncoding::UTF8CodeUnitOffsetFromLineStart
        ));
    }
}

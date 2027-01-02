use super::*;
use crate::ast::dispatcher::LanguageDispatcher;
use std::path::Path;

const SAMPLE_TS: &str = r#"
export async function validateAge(age: number): Promise<boolean> {
    if (age >= 18) {
        return true;
    }
    return false;
}

export async function getItem(items: string[], index: number): Promise<string | null> {
    if (index >= 0 && index < items.length) {
        return items[index];
    }
    return null;
}

export async function createOrder(data: OrderData): Promise<Order> {
    const order = await db.create(data);
    return order;
}

export function iterateItems(items: string[]): void {
    for (let i = 0; i < items.length; i++) {
        process(items[i]);
    }
}
"#;

#[test]
fn test_generates_condition_flip_and_return_null_mutants_ts() {
    let mutants = generate_mutants(SAMPLE_TS, "src/service.ts");
    assert!(
        mutants.iter().any(|m| matches!(m.kind, MutantKind::ConditionFlip { .. })),
        "Should generate TS condition flip mutants"
    );
    assert!(
        mutants.iter().any(|m| matches!(m.kind, MutantKind::ReturnNull { .. })),
        "Should generate TS return null mutants"
    );
    for m in &mutants {
        assert_ne!(m.id, 0, "Mutant ID 0 is reserved for baseline");
        assert_ne!(m.mutated_source, SAMPLE_TS);
        assert!(m.expr_start_byte.is_some() && m.expr_end_byte.is_some());
    }
}

#[test]
fn test_loop_conditions_not_mutated_across_languages() {
    let ts_loop = "export function f(items: number[]) { for (let i = 0; i < items.length; i++) { const x = i; } }";
    let ts_muts = generate_mutants(ts_loop, "src/loop.ts");
    assert!(
        ts_muts.iter().all(|m| !matches!(m.kind, MutantKind::ConditionFlip { .. })),
        "Must NOT mutate TS for-loop condition: {ts_muts:?}"
    );

    let rs_loop = "pub fn f(mut i: usize) { while i < 10 { i += 1; } }\n";
    let rs_muts = generate_mutants(rs_loop, "src/loop.rs");
    assert!(rs_muts.is_empty(), "Must NOT mutate Rust while condition: {rs_muts:?}");

    let py_loop = "def f(i: int):\n    while i < 10:\n        pass\n";
    let py_muts = generate_mutants(py_loop, "src/loop.py");
    assert!(py_muts.is_empty(), "Must NOT mutate Python while condition: {py_muts:?}");
}

#[test]
fn test_exclusions_patterns_types_const_fn_strings_comments_and_tests() {
    let rs_src = r#"
const LIMIT: i32 = 1 + 2;
static FLAG: bool = true;

pub const fn const_add(a: i32, b: i32) -> i32 {
    a + 1
}

pub fn check(val: Option<i32>, s: String) -> bool {
    // comment: x >= 10 && true
    let _msg = "a >= b && true + 1";
    let _t = s + "suffix";
    let _ok = match val {
        Some(x) if x > 0 => true,
        None => false,
    };
    unsafe { val.is_some() }
}

#[test]
fn test_ignored_span() {
    assert!(1 + 2 == 3);
}
"#;
    let mut disp = LanguageDispatcher::new().unwrap();
    let parsed = disp.parse_source(Path::new("src/lib.rs"), rs_src).unwrap();
    let muts = generate_mutants_with_types(rs_src, "src/lib.rs", None, &parsed);

    for m in &muts {
        let line_text = rs_src.lines().nth(m.target_line - 1).unwrap_or("");
        assert!(!line_text.contains("const LIMIT"), "const_item mutated: {m:?}");
        assert!(!line_text.contains("static FLAG"), "static_item mutated: {m:?}");
        assert!(!line_text.contains("a + 1"), "const fn body mutated: {m:?}");
        assert!(!line_text.contains("// comment"), "comment mutated: {m:?}");
        assert!(!line_text.contains("_msg"), "string literal mutated: {m:?}");
        assert!(!line_text.contains("s + \"suffix\""), "non-numeric String + mutated: {m:?}");
        assert!(!line_text.contains("unsafe"), "unsafe_block mutated: {m:?}");
        assert!(!line_text.contains("assert!"), "test fn / macro mutated: {m:?}");
        assert!(!m.mutated_source.contains("return null;"), "NEVER emit return null in Rust!");
    }
    assert!(
        muts.iter().any(|m| m.kind == MutantKind::ConditionFlip { original: ">".into(), mutated: ">=".into() }),
        "Expected match arm guard `x > 0` to be mutated"
    );
}

#[test]
fn test_numeric_guarded_arithmetic_and_http_status_and_option() {
    let rs_src = r#"
pub fn add_num(a: i32, b: i32) -> i32 {
    a + b
}

pub fn concat_str(a: String, b: &str) -> String {
    a + b
}

pub fn maybe_pos(n: i32) -> Option<i32> {
    if n >= 0 {
        return Some(n);
    }
    None
}

pub fn status_code() -> u16 {
    return 200;
}
"#;
    let mut disp = LanguageDispatcher::new().unwrap();
    let parsed = disp.parse_source(Path::new("src/math.rs"), rs_src).unwrap();
    let muts = generate_mutants_with_types(rs_src, "src/math.rs", None, &parsed);

    assert!(muts.iter().any(|m| matches!(m.kind, MutantKind::BoundaryShift { .. }) && m.target_line == 3));
    assert!(!muts.iter().any(|m| matches!(m.kind, MutantKind::BoundaryShift { .. }) && m.target_line == 7));
    assert!(muts.iter().any(|m| matches!(m.kind, MutantKind::ReturnNull { .. }) && m.mutated_expr.as_deref() == Some("None")));
    assert!(muts.iter().any(|m| matches!(m.kind, MutantKind::HttpStatusSwap { original_status: 200, mutated_status: 500 })));
}

#[test]
fn test_ts_type_positions_and_python_safety() {
    let ts_src = r#"
export type Status = "ok" | "err";
export interface Foo { flag: true; }
export function greet(name: string): string {
    const out = name + "!";
    const label = out as string;
    return label;
}
"#;
    let ts_muts = generate_mutants(ts_src, "src/greet.ts");
    assert!(!ts_muts.iter().any(|m| matches!(m.kind, MutantKind::BoundaryShift { .. })), "string + must not mutate");
    assert!(!ts_muts.iter().any(|m| matches!(m.kind, MutantKind::LogicalFlip { .. })), "TS literal type true must not mutate");
    assert!(ts_muts.iter().any(|m| matches!(m.kind, MutantKind::ReturnNull { .. })));

    let py_src = r#"
@decorator(flag=True)
def check(a: int, b: int) -> bool:
    # a >= b and True
    if a >= b and True:
        return a + b
    return None

def test_skip():
    assert check(2, 1) == 3
"#;
    let py_muts = generate_mutants(py_src, "src/check.py");
    assert!(!py_muts.is_empty());
    for m in &py_muts {
        assert!(!m.mutated_source.contains("return null"), "NEVER emit return null in Python");
        assert!(m.target_line != 2, "decorator must not mutate");
        assert!(m.target_line != 4, "comment must not mutate");
        assert!(m.target_line < 9, "test_ function must not mutate");
    }
    assert!(py_muts.iter().any(|m| matches!(m.kind, MutantKind::LogicalFlip { .. })));
    assert!(py_muts.iter().any(|m| matches!(m.kind, MutantKind::ReturnNull { .. }) && m.mutated_expr.as_deref() == Some("None")));
}

#[test]
fn test_super_mutant_oncelock_rust_and_overlapping_waves() {
    let rs_source = "pub fn is_adult(age: u32) -> bool {\n    if age >= 18 && true {\n        return true;\n    }\n    return false;\n}\n";
    let rs_mutants = generate_mutants(rs_source, "src/lib.rs");
    assert!(rs_mutants.len() >= 3);

    let waves = build_super_mutant_waves(rs_source, &rs_mutants, "rs");
    assert!(waves.len() >= 2, "overlapping mutants on `age >= 18 && true` must spill into >= 2 waves");
    let total_placed: usize = waves.iter().map(|(_, idxs)| idxs.len()).sum();
    assert_eq!(total_placed, rs_mutants.len(), "every mutant must be placed in some wave");

    let super_rs = &waves[0].0;
    assert!(super_rs.contains("::std::sync::OnceLock<Option<String>>"));
    assert!(!super_rs.contains("CHRONOS_MUTANT:"), "legacy no-op comment must be gone");

    let ts_muts = generate_mutants(SAMPLE_TS, "src/service.ts");
    let super_ts = build_super_mutant_source(SAMPLE_TS, &ts_muts, "ts");
    assert!(super_ts.contains("process.env.CHRONOS_MUTANT_ID ==="));

    let py_src = "def f(x: int):\n    if x >= 1:\n        return x\n    return 0\n";
    let py_muts = generate_mutants(py_src, "src/f.py");
    let super_py = build_super_mutant_source(py_src, &py_muts, "py");
    assert!(super_py.contains("__import__(\"os\").environ.get(\"CHRONOS_MUTANT_ID\") =="));
}

#[test]
fn test_target_range_filter_and_dedup() {
    let rs = "pub fn a(x: i32) -> bool { x > 0 }\npub fn b(x: i32) -> bool { x < 10 }\n";
    let scoped = generate_mutants_for_ranges(rs, "src/r.rs", Some(&[(2, 2)]), None);
    assert!(!scoped.is_empty());
    assert!(scoped.iter().all(|m| m.target_line == 2));

    let all = generate_mutants(SAMPLE_TS, "src/service.ts");
    let unique: std::collections::HashSet<u64> = all.iter().map(|m| m.id).collect();
    assert_eq!(all.len(), unique.len());
}

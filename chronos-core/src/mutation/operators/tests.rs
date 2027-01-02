use super::*;

const SAMPLE_SOURCE: &str = r#"
async function validateAge(age: number): Promise<boolean> {
    if (age >= 18) {
        return true;
    }
    return false;
}

async function getItem(items: string[], index: number): Promise<string> {
    if (index >= 0 && index < items.length) {
        return items[index];
    }
    return null;
}

async function createOrder(data: OrderData): Promise<Order> {
    const order = await db.create(data);
    return order;
}

// This loop should NOT be mutated (safety rule)
for (let i = 0; i < items.length; i++) {
    process(items[i]);
}
"#;

#[test]
fn test_generates_condition_flip_mutants() {
    let mutants = generate_mutants(SAMPLE_SOURCE, "src/service.ts");
    
    let condition_flips: Vec<_> = mutants.iter()
        .filter(|m| matches!(m.kind, MutantKind::ConditionFlip { .. }))
        .collect();
    
    println!("Condition flip mutants: {}", condition_flips.len());
    assert!(!condition_flips.is_empty(), "Should generate condition flip mutants");
    
    // Verify mutated source is different from original
    for m in &condition_flips {
        assert_ne!(m.mutated_source, SAMPLE_SOURCE, "Mutant source should differ from original");
    }
}

#[test]
fn test_generates_return_null_mutants() {
    let mutants = generate_mutants(SAMPLE_SOURCE, "src/service.ts");
    
    let return_nulls: Vec<_> = mutants.iter()
        .filter(|m| matches!(m.kind, MutantKind::ReturnNull { .. }))
        .collect();
    
    println!("Return null mutants: {}", return_nulls.len());
    // At least the createOrder function should generate a return null mutant
    assert!(!return_nulls.is_empty(), "Should generate return null mutants");
}

#[test]
fn test_loop_lines_not_mutated() {
    // The for loop at the end should not produce any condition-flip mutants
    let loop_source = "for (let i = 0; i < items.length; i++) { process(i); }";
    let mutants = generate_mutants(loop_source, "src/test.ts");
    
    let loop_flips: Vec<_> = mutants.iter()
        .filter(|m| matches!(m.kind, MutantKind::ConditionFlip { .. }))
        .collect();
    
    // Should be empty because we skip loop lines
    assert!(loop_flips.is_empty(), 
        "Should NOT mutate loop condition, but got: {:?}", 
        loop_flips.iter().map(|m| &m.kind).collect::<Vec<_>>()
    );
}

#[test]
fn test_mutants_are_deduplicated() {
    let mutants = generate_mutants(SAMPLE_SOURCE, "src/service.ts");
    let ids: Vec<u64> = mutants.iter().map(|m| m.id).collect();
    let unique_ids: std::collections::HashSet<u64> = ids.iter().copied().collect();
    assert_eq!(ids.len(), unique_ids.len(), "All mutant IDs should be unique");
}

#[test]
fn test_mutant_kill_tracking() {
    let mut mutant = Mutant::new(
        "src/test.ts",
        5,
        MutantKind::ConditionFlip { original: ">".to_string(), mutated: "<=".to_string() },
        SAMPLE_SOURCE,
        SAMPLE_SOURCE.replace(" >= ", " < "),
    );
    assert!(!mutant.killed);
    
    mutant.kill("test should validate age correctly");
    assert!(mutant.killed);
    assert_eq!(mutant.killed_by.as_deref(), Some("test should validate age correctly"));
}

#[test]
fn test_mutant_description_readable() {
    let kind = MutantKind::ConditionFlip {
        original: " >= ".to_string(),
        mutated: " < ".to_string(),
    };
    let desc = kind.description();
    assert!(desc.contains(">="), "Description should mention original operator");
    assert!(desc.contains("<"), "Description should mention mutated operator");
}

#[test]
fn test_build_super_mutant_source_polyglot() {
    let ts_mutants = generate_mutants(SAMPLE_SOURCE, "src/service.ts");
    let super_ts = build_super_mutant_source(SAMPLE_SOURCE, &ts_mutants, "ts");
    assert!(
        super_ts.contains("process.env.CHRONOS_MUTANT_ID"),
        "TypeScript super-mutant source should contain process.env.CHRONOS_MUTANT_ID guard"
    );

    let rs_source = "pub fn is_adult(age: u32) -> bool {\n    if age >= 18 {\n        return true;\n    }\n    return false;\n}\n";
    let rs_mutants = generate_mutants(rs_source, "src/lib.rs");
    assert!(!rs_mutants.is_empty(), "Should generate Rust condition flip mutants");
    let super_rs = build_super_mutant_source(rs_source, &rs_mutants, "rs");
    assert!(
        super_rs.contains("std::env::var(\"CHRONOS_MUTANT_ID\")"),
        "Rust super-mutant source should contain std::env::var(\"CHRONOS_MUTANT_ID\") guard"
    );
}

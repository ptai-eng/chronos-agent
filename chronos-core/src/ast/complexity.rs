//! # Universal AST Complexity & Enclosing Loop Analyzer
//!
//! Computes AST complexity and hidden $O(N^2)$ signals (`cyclomatic_complexity`,
//! `loop_count`, `loop_depth`, `linear_scan_in_loop`, `alloc_in_loop`, `is_recursive`)
//! in a single Tree-sitter pass, and provides `enclosing_loop_depth` for accurate
//! call-site loop-depth attribution across all 7 supported Tree-sitter grammars.

use crate::graph::schema::StaticHeuristics;
use tree_sitter::Node;

/// Universal AST complexity & hidden-bottleneck walker.
///
/// Walks any function/method AST subtree and populates:
/// - `cyclomatic_complexity`
/// - `loop_count` & `loop_depth` (max nested loops — polynomial degree proxy $O(N^k)$)
/// - `linear_scan_in_loop` (`.find`, `.contains`, `.indexOf`, `.includes`, `std::find`, `slices.Contains` inside a loop)
/// - `alloc_in_loop` (`.push`, `.append`, `new`, `vec!`, `make`, `malloc` inside a loop)
/// - `is_recursive` (direct self-call inside the body)
pub fn populate_ast_complexity_metrics(
    node: Node,
    source: &[u8],
    fn_name: &str,
    heuristics: &mut StaticHeuristics,
) {
    let mut acc = ComplexityAccumulator {
        branch_count: 1,
        loop_count: 0,
        max_loop_depth: 0,
        linear_scan_in_loop: 0,
        alloc_in_loop: 0,
        is_recursive: false,
    };

    let short_fn_name = fn_name
        .rsplit(['.', ':'])
        .next()
        .unwrap_or(fn_name);

    walk_complexity(node, source, short_fn_name, 0, &mut acc);

    heuristics.cyclomatic_complexity = heuristics.cyclomatic_complexity.max(acc.branch_count);
    heuristics.loop_count = acc.loop_count;
    heuristics.loop_depth = acc.max_loop_depth;
    heuristics.transitive_loop_depth = heuristics.transitive_loop_depth.max(acc.max_loop_depth);
    heuristics.linear_scan_in_loop = acc.linear_scan_in_loop;
    heuristics.alloc_in_loop = acc.alloc_in_loop;
    if acc.is_recursive {
        heuristics.is_recursive = true;
    }
    heuristics.compute_cognitive_load();
}

/// Counts the number of enclosing loop constructs around `node` by walking
/// `node.parent()` upward across all 7 supported Tree-sitter grammars
/// (Rust, TypeScript/JS, Python, Go, C/C++, Java).
///
/// Traversal stops immediately when crossing an enclosing function, method,
/// closure, or lambda boundary so that a call inside a closure or nested
/// function defined inside a loop is NOT falsely attributed to the outer loop.
pub fn enclosing_loop_depth(node: Node) -> u32 {
    let mut depth = 0u32;
    let mut current = node.parent();

    while let Some(parent) = current {
        let kind = parent.kind();
        if is_function_boundary_kind(kind) {
            break;
        }
        if is_enclosing_loop_kind(kind) {
            depth += 1;
        }
        current = parent.parent();
    }

    depth
}

struct ComplexityAccumulator {
    branch_count: u32,
    loop_count: u32,
    max_loop_depth: u32,
    linear_scan_in_loop: u32,
    alloc_in_loop: u32,
    is_recursive: bool,
}

fn is_imperative_loop_kind(kind: &str) -> bool {
    matches!(
        kind,
        "for_statement"
            | "for_in_statement"
            | "for_range_loop"
            | "enhanced_for_statement"
            | "for_expression"
            | "while_statement"
            | "while_expression"
            | "do_statement"
            | "loop_expression"
    )
}

fn is_enclosing_loop_kind(kind: &str) -> bool {
    is_imperative_loop_kind(kind)
        || matches!(
            kind,
            "list_comprehension"
                | "dictionary_comprehension"
                | "set_comprehension"
                | "generator_expression"
        )
}

fn is_function_boundary_kind(kind: &str) -> bool {
    matches!(
        kind,
        // Rust
        "function_item"
            | "function_signature_item"
            | "closure_expression"
            // TypeScript / JavaScript
            | "function_declaration"
            | "generator_function_declaration"
            | "function_expression"
            | "function"
            | "generator_function"
            | "arrow_function"
            | "method_definition"
            // Python & C / C++
            | "function_definition"
            | "lambda"
            // Go & Java
            | "method_declaration"
            | "func_literal"
            | "constructor_declaration"
            | "compact_constructor_declaration"
            // C++ & Java
            | "lambda_expression"
    )
}

fn walk_complexity(
    node: Node,
    source: &[u8],
    short_fn_name: &str,
    current_loop_depth: u32,
    acc: &mut ComplexityAccumulator,
) {
    let kind = node.kind();
    let is_loop = is_imperative_loop_kind(kind);

    let next_loop_depth = if is_loop {
        acc.loop_count += 1;
        acc.branch_count += 1;
        let d = current_loop_depth + 1;
        if d > acc.max_loop_depth {
            acc.max_loop_depth = d;
        }
        d
    } else {
        current_loop_depth
    };

    if !is_loop
        && matches!(
            kind,
            "if_statement"
                | "if_expression"
                | "elif_clause"
                | "switch_case"
                | "case_statement"
                | "match_arm"
                | "conditional_expression"
                | "ternary_expression"
                | "catch_clause"
                | "except_clause"
                | "&&"
                | "||"
        )
    {
        acc.branch_count += 1;
    }

    // Detect Python `x in collection` inside a loop (comparison_operator with `in`)
    if next_loop_depth > 0 && kind == "comparison_operator" {
        let text = node_text(node, source);
        if text.contains(" in ") {
            acc.linear_scan_in_loop += 1;
        }
    }

    // Detect heap allocations via `new Foo()` inside a loop
    if next_loop_depth > 0 && matches!(kind, "new_expression" | "object_creation_expression") {
        acc.alloc_in_loop += 1;
    }

    // Inspect call expressions / method invocations / macros
    if matches!(
        kind,
        "call_expression" | "call" | "method_invocation" | "macro_invocation"
    ) {
        let call_text = node_text(node, source);
        let head = call_text.split('(').next().unwrap_or(&call_text).trim();
        let callee_short = head
            .rsplit(['.', ':'])
            .next()
            .unwrap_or(head)
            .trim_end_matches('!');

        if !short_fn_name.is_empty() && callee_short == short_fn_name {
            acc.is_recursive = true;
        }

        if next_loop_depth > 0 {
            if matches!(
                callee_short,
                "find"
                    | "findIndex"
                    | "includes"
                    | "indexOf"
                    | "lastIndexOf"
                    | "contains"
                    | "Contains"
                    | "Index"
                    | "linear_search"
            ) {
                acc.linear_scan_in_loop += 1;
            }
            if matches!(
                callee_short,
                "push"
                    | "append"
                    | "extend"
                    | "insert"
                    | "add"
                    | "put"
                    | "vec"
                    | "make"
                    | "malloc"
                    | "calloc"
                    | "realloc"
                    | "clone"
            ) {
                acc.alloc_in_loop += 1;
            }
        }
    }

    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        walk_complexity(child, source, short_fn_name, next_loop_depth, acc);
    }
}

fn node_text(node: Node, source: &[u8]) -> String {
    node.utf8_text(source).unwrap_or("").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_with(lang: tree_sitter::Language, source: &str) -> tree_sitter::Tree {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&lang).expect("set tree-sitter language");
        parser.parse(source, None).expect("parse source")
    }

    fn find_call_node<'a>(root: Node<'a>, source: &[u8], prefix: &str) -> Node<'a> {
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            if matches!(node.kind(), "call_expression" | "call" | "method_invocation") {
                let text = node.utf8_text(source).unwrap_or("").trim();
                if text.starts_with(prefix) {
                    return node;
                }
            }
            let mut cursor = node.walk();
            for child in node.children(&mut cursor) {
                stack.push(child);
            }
        }
        panic!("call node starting with `{prefix}` not found in AST");
    }

    #[test]
    fn test_enclosing_loop_depth_rust_nested_and_boundaries() {
        let src = r#"
fn driver(items: &[i32]) {
    call_outside();
    for x in items {
        call_depth1(x);
        let cb = || {
            call_in_closure();
            while true {
                call_in_closure_loop();
                break;
            }
        };
        fn inner_helper() {
            call_in_nested_fn();
        }
        while *x > 0 {
            loop {
                call_depth3();
                break;
            }
            break;
        }
        cb();
        inner_helper();
    }
}
"#;
        let tree = parse_with(tree_sitter_rust::language(), src);
        let bytes = src.as_bytes();

        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_outside(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_depth1(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_depth3(")), 3);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_in_closure(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_in_closure_loop(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_in_nested_fn(")), 0);
    }

    #[test]
    fn test_enclosing_loop_depth_typescript_nested_and_boundaries() {
        let src = r#"
function processBatch(items: number[], flag: boolean) {
    callOutside();
    for (let i = 0; i < items.length; i++) {
        callDepth1();
        const arrow = (x: number) => callInArrow(x);
        const arrowWithLoop = () => {
            while (flag) {
                callInArrowLoop();
                break;
            }
        };
        const fnExpr = function () {
            callInFnExpr();
        };
        function nestedDecl() {
            callInNestedDecl();
        }
        class LocalWorker {
            run() {
                callInMethod();
            }
        }
        for (const x of items) {
            while (flag) {
                do {
                    callDepth4(x);
                } while (false);
                break;
            }
        }
        arrow(i);
        arrowWithLoop();
        fnExpr();
        nestedDecl();
        new LocalWorker().run();
    }
}
"#;
        let tree = parse_with(tree_sitter_typescript::language_typescript(), src);
        let bytes = src.as_bytes();

        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callOutside(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callDepth1(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callDepth4(")), 4);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callInArrow(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callInArrowLoop(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callInFnExpr(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callInNestedDecl(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "callInMethod(")), 0);
    }

    #[test]
    fn test_enclosing_loop_depth_python_comprehensions_and_boundaries() {
        let src = r#"
def pipeline(rows, cond):
    call_outside()
    flat = [call_list_comp(r) for r in rows]
    mapping = {r: call_dict_comp(r) for r in rows}
    unique = {call_set_comp(r) for r in rows}
    gen = (call_gen_expr(r) for r in rows)
    for r in rows:
        while cond:
            call_nested_loop(r)
            break
        nested_comp = [call_for_and_comp(x) for x in r]
        fn_lambda = lambda x: call_in_lambda(x)
        fn_lambda_comp = lambda xs: [call_in_lambda_comp(x) for x in xs]
        def nested_def():
            call_in_nested_def()
        fn_lambda(r)
        fn_lambda_comp(r)
        nested_def()
    return flat, mapping, unique, gen
"#;
        let tree = parse_with(tree_sitter_python::language(), src);
        let bytes = src.as_bytes();

        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_outside(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_list_comp(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_dict_comp(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_set_comp(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_gen_expr(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_nested_loop(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_for_and_comp(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_in_lambda(")), 0);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_in_lambda_comp(")), 1);
        assert_eq!(enclosing_loop_depth(find_call_node(tree.root_node(), bytes, "call_in_nested_def(")), 0);
    }

    #[test]
    fn test_enclosing_loop_depth_go_cpp_java() {
        let go_src = r#"
package main
func run(xs []int) {
    for _, x := range xs {
        for i := 0; i < x; i++ {
            goNested()
        }
        fn := func() { goInLiteral() }
        fn()
    }
}
"#;
        let go_tree = parse_with(tree_sitter_go::language(), go_src);
        assert_eq!(enclosing_loop_depth(find_call_node(go_tree.root_node(), go_src.as_bytes(), "goNested(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(go_tree.root_node(), go_src.as_bytes(), "goInLiteral(")), 0);

        let cpp_src = r#"
void run(int* xs) {
    for (auto x : xs) {
        while (x > 0) {
            cppNested();
            break;
        }
        auto cb = [&]() { cppInLambda(); };
        cb();
    }
}
"#;
        let cpp_tree = parse_with(tree_sitter_cpp::language(), cpp_src);
        assert_eq!(enclosing_loop_depth(find_call_node(cpp_tree.root_node(), cpp_src.as_bytes(), "cppNested(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(cpp_tree.root_node(), cpp_src.as_bytes(), "cppInLambda(")), 0);

        let java_src = r#"
class Worker {
    void run(java.util.List<String> xs) {
        for (String s : xs) {
            do {
                javaNested();
            } while (false);
            Runnable r = () -> javaInLambda();
            r.run();
        }
    }
}
"#;
        let java_tree = parse_with(tree_sitter_java::language(), java_src);
        assert_eq!(enclosing_loop_depth(find_call_node(java_tree.root_node(), java_src.as_bytes(), "javaNested(")), 2);
        assert_eq!(enclosing_loop_depth(find_call_node(java_tree.root_node(), java_src.as_bytes(), "javaInLambda(")), 0);
    }
}

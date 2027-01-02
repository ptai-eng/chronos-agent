//! # Graph-Guided Test Selector (Delegating to `verify::selector`)
//!
//! Preserves the `select_covering_tests` API while reusing `v2.1.0`'s hardened
//! multi-tier `verify::selector::select_tests_for_symbols` (uncapped Tier 1
//! `graph_traced`, Tier 2a `inline_test`, Tier 2b file-stem `filename_fallback`,
//! and Tier 2c `co_change_fallback`).

use crate::graph::schema::{ChronosGraph, NodeId};
use crate::verify::selector::{select_tests_for_symbols, ChangedSymbolRef, SelectionTier};
use tracing::debug;

/// Result of test selection for a specific mutant target.
#[derive(Debug)]
pub struct TestSelection {
    pub target_node_id: NodeId,
    pub selected_tests: Vec<SelectedTest>,
    pub selection_strategy: SelectionStrategy,
}

#[derive(Debug)]
pub struct SelectedTest {
    pub test_name: String,
    pub test_file: String,
    pub test_line: usize,
    pub coverage_confidence: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SelectionStrategy {
    /// Found tests via 4D graph traversal (precise).
    GraphTraced,
    /// Fell back to inline test, file-stem match, or co-change partner.
    FilenameFallback,
    /// No covering tests discovered.
    RunAll,
}

/// Select the minimal set of test cases that cover a target symbol using `verify::selector`.
pub fn select_covering_tests(
    graph: &ChronosGraph,
    target_id: &NodeId,
    max_tests: usize,
) -> TestSelection {
    let Some(node) = graph.get_node(target_id) else {
        return TestSelection {
            target_node_id: target_id.clone(),
            selected_tests: Vec::new(),
            selection_strategy: SelectionStrategy::RunAll,
        };
    };

    let sym = ChangedSymbolRef {
        node_id: node.id.clone(),
        name: node.name.clone(),
        qualified_name: node.qualified_name.clone(),
        file: node.location.file.to_string_lossy().replace('\\', "/"),
        start_line: node.location.start_line,
        end_line: node.location.end_line,
        kind: node.kind.clone(),
    };

    let plan = select_tests_for_symbols(graph, &[sym], Some(max_tests));
    if plan.selected_tests.is_empty() {
        debug!("No coverage found for {:?} — RunAll", target_id);
        return TestSelection {
            target_node_id: target_id.clone(),
            selected_tests: Vec::new(),
            selection_strategy: SelectionStrategy::RunAll,
        };
    }

    let has_tier1 = plan.selected_tests.iter().any(|t| t.tier == SelectionTier::GraphTraced);
    let strategy = if has_tier1 {
        SelectionStrategy::GraphTraced
    } else {
        SelectionStrategy::FilenameFallback
    };

    let selected: Vec<SelectedTest> = plan
        .selected_tests
        .into_iter()
        .map(|t| SelectedTest {
            test_name: t.test_name,
            test_file: t.test_file,
            test_line: t.test_line,
            coverage_confidence: t.confidence,
        })
        .collect();

    debug!(
        "Selected {} tests ({:?}) for {:?}",
        selected.len(),
        strategy,
        target_id
    );

    TestSelection {
        target_node_id: target_id.clone(),
        selected_tests: selected,
        selection_strategy: strategy,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::schema::*;

    fn make_graph_with_test_coverage() -> (ChronosGraph, NodeId) {
        let mut graph = ChronosGraph::new();

        let fn_id = NodeId::new("src/user.ts", "getUser", &NodeKind::Function);
        let fn_node = ChronosNode::new(
            fn_id.clone(),
            NodeKind::Function,
            "getUser",
            "UserService::getUser",
            SourceLocation::lines("src/user.ts", 5, 10),
        );
        graph.add_node(fn_node);

        let test_id = NodeId::new(
            "tests/user.test.ts",
            "it(should return user by id)",
            &NodeKind::TestCase,
        );
        let test_node = ChronosNode::new(
            test_id.clone(),
            NodeKind::TestCase,
            "it(should return user by id)",
            "tests/user.test.ts::it(should return user by id)",
            SourceLocation::lines("tests/user.test.ts", 5, 12),
        );
        graph.add_node(test_node);

        graph.add_edge(&test_id, &fn_id, ChronosEdge::new(EdgeKind::Tests)).ok();
        (graph, fn_id)
    }

    #[test]
    fn test_graph_guided_selection() {
        let (graph, fn_id) = make_graph_with_test_coverage();
        let selection = select_covering_tests(&graph, &fn_id, 10);

        assert_eq!(selection.selection_strategy, SelectionStrategy::GraphTraced);
        assert!(!selection.selected_tests.is_empty());
        assert!(selection.selected_tests[0].coverage_confidence > 0.8);
    }

    #[test]
    fn test_fallback_to_run_all_when_no_tests() {
        let mut graph = ChronosGraph::new();
        let fn_id = NodeId::new("src/obscure.ts", "weirdFunction", &NodeKind::Function);
        let fn_node = ChronosNode::new(
            fn_id.clone(),
            NodeKind::Function,
            "weirdFunction",
            "obscure::weirdFunction",
            SourceLocation::lines("src/obscure.ts", 1, 5),
        );
        graph.add_node(fn_node);

        let selection = select_covering_tests(&graph, &fn_id, 10);
        assert_eq!(selection.selection_strategy, SelectionStrategy::RunAll);
    }
}

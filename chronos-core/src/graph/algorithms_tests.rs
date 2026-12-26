use super::super::schema::{
    ChronosEdge, ChronosGraph, ChronosNode, EdgeKind, EdgeProvenance, NodeId, NodeKind,
    SourceLocation,
};

fn add_fn_with_loop_depth(graph: &mut ChronosGraph, name: &str, own_loop_depth: u32) -> NodeId {
    let id = NodeId::new("src/scc_test.rs", name, &NodeKind::Function);
    let mut node = ChronosNode::new(
        id.clone(),
        NodeKind::Function,
        name,
        format!("scc_test::{name}"),
        SourceLocation::lines("src/scc_test.rs", 1, 10),
    );
    node.heuristics.loop_depth = own_loop_depth;
    node.heuristics.transitive_loop_depth = own_loop_depth;
    graph.add_node(node);
    id
}

fn add_call_edge(graph: &mut ChronosGraph, from: &NodeId, to: &NodeId, call_loop_depth: u32) {
    graph
        .add_edge(
            from,
            to,
            ChronosEdge {
                kind: EdgeKind::Calls,
                call_site_line: Some(10),
                call_site_lines: vec![10],
                call_loop_depth,
                coverage_traced: false,
                provenance: EdgeProvenance::Ast,
            },
        )
        .expect("call edge insertion should succeed");
}

#[test]
fn test_scc_non_loop_call_does_not_add_caller_own_depth() {
    let mut graph = ChronosGraph::new();
    let caller = add_fn_with_loop_depth(&mut graph, "caller", 2);
    let callee = add_fn_with_loop_depth(&mut graph, "callee", 1);
    add_call_edge(&mut graph, &caller, &callee, 0);

    graph.recompute_transitive_loop_depths_scc();

    let caller_node = graph.get_node(&caller).unwrap();
    let callee_node = graph.get_node(&callee).unwrap();
    assert_eq!(caller_node.heuristics.transitive_loop_depth, 2);
    assert_eq!(callee_node.heuristics.transitive_loop_depth, 1);
    assert!(!caller_node.heuristics.is_recursive);
    assert!(!callee_node.heuristics.is_recursive);
}

#[test]
fn test_scc_in_loop_call_and_three_level_nested_chain() {
    let mut graph = ChronosGraph::new();
    let a = add_fn_with_loop_depth(&mut graph, "level_a", 1);
    let b = add_fn_with_loop_depth(&mut graph, "level_b", 1);
    let c = add_fn_with_loop_depth(&mut graph, "level_c", 1);
    add_call_edge(&mut graph, &a, &b, 1);
    add_call_edge(&mut graph, &b, &c, 1);

    graph.recompute_transitive_loop_depths_scc();

    assert_eq!(graph.get_node(&c).unwrap().heuristics.transitive_loop_depth, 1);
    assert_eq!(graph.get_node(&b).unwrap().heuristics.transitive_loop_depth, 2);
    assert_eq!(graph.get_node(&a).unwrap().heuristics.transitive_loop_depth, 3);
    assert!(!graph.get_node(&a).unwrap().heuristics.is_recursive);
}

#[test]
fn test_scc_direct_self_recursion_no_explosion_and_in_loop_bonus() {
    let mut graph = ChronosGraph::new();
    let plain_rec = add_fn_with_loop_depth(&mut graph, "plain_rec", 0);
    let loop_rec = add_fn_with_loop_depth(&mut graph, "loop_rec", 0);
    add_call_edge(&mut graph, &plain_rec, &plain_rec, 0);
    add_call_edge(&mut graph, &loop_rec, &loop_rec, 1);

    graph.recompute_transitive_loop_depths_scc();

    let p = graph.get_node(&plain_rec).unwrap();
    assert!(p.heuristics.is_recursive);
    assert_eq!(p.heuristics.transitive_loop_depth, 0);

    let l = graph.get_node(&loop_rec).unwrap();
    assert!(l.heuristics.is_recursive);
    assert_eq!(l.heuristics.transitive_loop_depth, 1);
}

#[test]
fn test_scc_mutual_two_and_three_cycles_with_and_without_intra_loop() {
    // 2-cycle with no intra-SCC loop call
    let mut g2 = ChronosGraph::new();
    let x = add_fn_with_loop_depth(&mut g2, "x", 1);
    let y = add_fn_with_loop_depth(&mut g2, "y", 0);
    add_call_edge(&mut g2, &x, &y, 0);
    add_call_edge(&mut g2, &y, &x, 0);
    g2.recompute_transitive_loop_depths_scc();
    for id in [&x, &y] {
        let n = g2.get_node(id).unwrap();
        assert!(n.heuristics.is_recursive);
        assert_eq!(n.heuristics.transitive_loop_depth, 1);
    }

    // 3-cycle without intra-SCC loop call: trans = 1 (not 10!)
    let mut g3 = ChronosGraph::new();
    let a = add_fn_with_loop_depth(&mut g3, "a", 1);
    let b = add_fn_with_loop_depth(&mut g3, "b", 1);
    let c = add_fn_with_loop_depth(&mut g3, "c", 1);
    add_call_edge(&mut g3, &a, &b, 0);
    add_call_edge(&mut g3, &b, &c, 0);
    add_call_edge(&mut g3, &c, &a, 0);
    g3.recompute_transitive_loop_depths_scc();
    for id in [&a, &b, &c] {
        let n = g3.get_node(id).unwrap();
        assert!(n.heuristics.is_recursive);
        assert_eq!(n.heuristics.transitive_loop_depth, 1);
    }

    // 3-cycle with one intra-SCC call inside a loop: trans = 2 (base 1 + bonus 1)
    let mut g3_loop = ChronosGraph::new();
    let a2 = add_fn_with_loop_depth(&mut g3_loop, "a2", 1);
    let b2 = add_fn_with_loop_depth(&mut g3_loop, "b2", 1);
    let c2 = add_fn_with_loop_depth(&mut g3_loop, "c2", 1);
    add_call_edge(&mut g3_loop, &a2, &b2, 0);
    add_call_edge(&mut g3_loop, &b2, &c2, 1);
    add_call_edge(&mut g3_loop, &c2, &a2, 0);
    g3_loop.recompute_transitive_loop_depths_scc();
    for id in [&a2, &b2, &c2] {
        let n = g3_loop.get_node(id).unwrap();
        assert!(n.heuristics.is_recursive);
        assert_eq!(n.heuristics.transitive_loop_depth, 2);
    }
}

/// Independent brute-force exhaustive path enumerator on a DAG.
fn brute_force_dag_oracle(own: &[u32], edges: &[(usize, usize, u32)], start: usize) -> u32 {
    let mut best = own[start];
    let mut stack: Vec<(usize, u32)> = vec![(start, 0)];
    while let Some((u, acc_call_depth)) = stack.pop() {
        best = best.max(acc_call_depth + own[u]);
        for &(src, dst, d) in edges {
            if src == u {
                stack.push((dst, acc_call_depth + d));
            }
        }
    }
    best.min(10)
}

#[test]
fn test_scc_matches_differential_brute_force_oracle_on_10_node_dag() {
    // 10-node DAG with mixed own_loop_depth in 0..=2 and call_loop_depth in 0..=2.
    let own = [0u32, 2, 1, 0, 2, 1, 0, 2, 1, 0];
    let edges: &[(usize, usize, u32)] = &[
        (0, 1, 0),
        (0, 2, 1),
        (1, 3, 2),
        (1, 4, 0),
        (2, 4, 1),
        (2, 5, 2),
        (3, 6, 1),
        (3, 7, 0),
        (4, 7, 1),
        (4, 8, 2),
        (5, 8, 0),
        (5, 9, 1),
        (6, 9, 2),
        (7, 9, 1),
        (8, 9, 2),
    ];

    let mut graph = ChronosGraph::new();
    let ids: Vec<NodeId> = own
        .iter()
        .enumerate()
        .map(|(i, &d)| add_fn_with_loop_depth(&mut graph, &format!("n{i}"), d))
        .collect();

    for &(u, v, d) in edges {
        add_call_edge(&mut graph, &ids[u], &ids[v], d);
    }

    graph.recompute_transitive_loop_depths_scc();

    for (i, id) in ids.iter().enumerate() {
        let expected = brute_force_dag_oracle(&own, edges, i);
        let node = graph.get_node(id).unwrap();
        assert_eq!(
            node.heuristics.transitive_loop_depth, expected,
            "node n{i} mismatch vs exhaustive DAG oracle"
        );
        assert!(!node.heuristics.is_recursive, "DAG node n{i} must not be recursive");
    }
}

#[test]
fn test_pagerank_ignores_self_loop_sink_trap() {
    use super::PprDirection;

    let mut graph = ChronosGraph::new();
    let hub = add_fn_with_loop_depth(&mut graph, "core_hub", 0);
    let rec_leaf = add_fn_with_loop_depth(&mut graph, "rec_leaf", 0);
    let callers: Vec<NodeId> = (0..4)
        .map(|i| add_fn_with_loop_depth(&mut graph, &format!("caller_{i}"), 0))
        .collect();

    for c in &callers {
        add_call_edge(&mut graph, c, &hub, 0);
    }
    add_call_edge(&mut graph, &callers[0], &rec_leaf, 0);
    // Self-loop kept in graph for SCIP recall & Tarjan SCC, but must NOT trap PageRank mass.
    add_call_edge(&mut graph, &rec_leaf, &rec_leaf, 0);

    let pr = graph.compute_pagerank(20, 0.85);
    assert!(
        pr[&hub] > pr[&rec_leaf],
        "Multi-caller hub ({:.6}) must outrank fan_out=1 self-recursive leaf ({:.6})",
        pr[&hub],
        pr[&rec_leaf]
    );

    let ppr = graph.compute_personalized_pagerank(&[(rec_leaf.clone(), 1.0)], PprDirection::Reverse, 20, 0.85);
    let ppr_sum: f64 = ppr.values().sum();
    assert!(
        (ppr_sum - 1.0).abs() < 1e-5,
        "PPR with self-loop must conserve mass (~1.0), got {ppr_sum}"
    );
    assert!(
        ppr[&callers[0]] > 0.0,
        "Reverse PPR from self-recursive leaf must propagate to its caller"
    );
}

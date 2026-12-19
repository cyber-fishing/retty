//! Reusable zero-dependency `graph-harness` verification toolkit for Retty crates.
//!
//! Provides:
//! 1. Deterministic `Rng` (SplitMix64) + env overrides (`RETTY_WALK_SEED`, `RETTY_WALK_STEPS`).
//! 2. Declarative `GraphSpec` with per-node Store write permissions, Tarjan `SCC == 1`
//!    dead-end checking, and deterministic Mermaid `stateDiagram-v2` export for zero-drift docs.
//! 3. Novelty-weighted `CoverageWalker` (90% legal/fault edges + 10% illegal probes) asserting
//!    coverage of BOTH legal and illegal edges plus optional precondition state fingerprints.
//! 4. Multi-pass fixed-point `shrink_minimal` (`ddmin`) producing strictly 1-minimal reproducers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Debug;
use std::hash::Hash;

/// Authoritative stores / external effect targets across Retty's 5-node topology.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StoreKind {
    LocalUi,
    DeskConfig,
    DeskScratchpadArchive,
    DeskInbox,
    DaemonRegistry,
    DaemonPrefs,
    DaemonNotes,
    DaemonOutbox,
    PtyBytes,
    RemoteNetwork,
}

/// Deterministic SplitMix64 PRNG (zero dependencies, bit-identical across OS/arch).
#[derive(Clone, Debug)]
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn gen_range(&mut self, upper: usize) -> usize {
        assert!(upper > 0, "gen_range upper bound must be > 0");
        (self.next_u64() as usize) % upper
    }

    pub fn chance_percent(&mut self, percent: u64) -> bool {
        (self.next_u64() % 100) < percent
    }

    pub fn bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }
}

/// Resolve deterministic seeds from `RETTY_WALK_SEED` / `RETTY_WALK_SEEDS` env vars.
pub fn walk_seeds(default_base_seed: u64, default_count: usize) -> Vec<u64> {
    if let Ok(raw) = std::env::var("RETTY_WALK_SEED")
        && let Ok(seed) = raw.parse::<u64>()
    {
        return vec![seed];
    }
    let count = std::env::var("RETTY_WALK_SEEDS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default_count);
    (0..count)
        .map(|i| default_base_seed.wrapping_add((i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)))
        .collect()
}

/// Resolve walk step count from `RETTY_WALK_STEPS` env var.
pub fn walk_steps(default_steps: usize) -> usize {
    std::env::var("RETTY_WALK_STEPS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(default_steps)
}

/// One macroscopic state node with explicit allowed/forbidden Store write declarations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NodeSpec<N> {
    pub node: N,
    pub label: &'static str,
    pub allowed_writes: &'static [StoreKind],
    pub forbidden_writes: &'static [StoreKind],
}

/// One legal or fault directed transition in a declarative program graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeSpec<N, E> {
    pub from: N,
    pub edge: E,
    pub label: &'static str,
    pub to: N,
    pub is_fault: bool,
}

/// Declarative macroscopic program graph for one high-risk core.
#[derive(Clone, Debug)]
pub struct GraphSpec<N, E> {
    pub name: &'static str,
    pub nodes: Vec<NodeSpec<N>>,
    pub edges: Vec<EdgeSpec<N, E>>,
}

impl<N, E> GraphSpec<N, E>
where
    N: Copy + Eq + Hash + Debug,
    E: Copy + Eq + Hash + Debug,
{
    pub fn node_spec(&self, node: N) -> Option<&NodeSpec<N>> {
        self.nodes.iter().find(|n| n.node == node)
    }

    pub fn outgoing(&self, from: N) -> Vec<EdgeSpec<N, E>> {
        self.edges
            .iter()
            .copied()
            .filter(|e| e.from == from)
            .collect()
    }

    pub fn expected_target(&self, from: N, edge: E) -> Option<N> {
        self.edges
            .iter()
            .find(|e| e.from == from && e.edge == edge)
            .map(|e| e.to)
    }

    /// Enforce per-node Store write permissions with 3-part AI-legible remediation output.
    pub fn check_write(&self, node: N, store: StoreKind, context: &str) -> Result<(), String> {
        let Some(spec) = self.node_spec(node) else {
            return Err(format!(
                "[GRAPH-STORE FAIL] {} ({context})\n\
                 - 实测状态: 未在图节点表中声明的节点 {:?}\n\
                 - 修复指引: 在 GraphSpec::nodes 中登记该节点及其允许/禁止写入的 Store。",
                self.name, node
            ));
        };
        if spec.forbidden_writes.contains(&store) || !spec.allowed_writes.contains(&store) {
            return Err(format!(
                "[GRAPH-STORE FAIL] {} ({context})\n\
                 - 节点 {:?} ({}) 越权写入 {:?} (允许写入: {:?}, 明确禁止: {:?})\n\
                 - 修复指引: 检查是否缺少状态守卫导致旁路写盘/写 PTY；若确属合法新能力，请人工评审后更新节点 Store 权限表。",
                self.name, node, spec.label, store, spec.allowed_writes, spec.forbidden_writes
            ));
        }
        Ok(())
    }

    /// Render a deterministic `stateDiagram-v2` Mermaid block for zero-drift documentation.
    pub fn to_mermaid(&self) -> String {
        let mut out = String::from("```mermaid\nstateDiagram-v2\n");
        if let Some(first) = self.nodes.first() {
            out.push_str(&format!("  [*] --> {}\n", first.label));
        }
        for edge in &self.edges {
            let from_label = self
                .node_spec(edge.from)
                .map(|n| n.label)
                .unwrap_or("Unknown");
            let to_label = self
                .node_spec(edge.to)
                .map(|n| n.label)
                .unwrap_or("Unknown");
            if edge.is_fault {
                out.push_str(&format!(
                    "  {} --> {}: [fault] {}\n",
                    from_label, to_label, edge.label
                ));
            } else {
                out.push_str(&format!(
                    "  {} --> {}: {}\n",
                    from_label, to_label, edge.label
                ));
            }
        }
        out.push_str("```");
        out
    }
}

/// Tarjan's strongly connected components check: verifies `SCC == 1` (zero dead ends or islands).
pub fn check_no_dead_ends<N, E>(graph: &GraphSpec<N, E>) -> Result<(), String>
where
    N: Copy + Eq + Hash + Debug,
    E: Copy + Eq + Hash + Debug,
{
    let n = graph.nodes.len();
    if n == 0 {
        return Err(format!(
            "[GRAPH-SCC FAIL] {}\n\
             - 节点数为 0\n\
             - 修复指引: 为程序图声明至少 1 个宏观状态节点。",
            graph.name
        ));
    }

    // Verify no node lists the same Store in both allowed_writes and forbidden_writes.
    for spec in &graph.nodes {
        for store in spec.allowed_writes {
            if spec.forbidden_writes.contains(store) {
                return Err(format!(
                    "[GRAPH-STORE FAIL] {}\n\
                     - 节点 {:?} 同时把 {:?} 放在 allowed_writes 与 forbidden_writes\n\
                     - 修复指引: 明确该状态是否允许写入 {:?}，消除矛盾声明。",
                    graph.name, spec.node, store, store
                ));
            }
        }
    }

    let idx_of: HashMap<N, usize> = graph
        .nodes
        .iter()
        .enumerate()
        .map(|(i, spec)| (spec.node, i))
        .collect();

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for e in &graph.edges {
        let Some(&u) = idx_of.get(&e.from) else {
            return Err(format!(
                "[GRAPH-SCC FAIL] {}\n\
                 - 边起点 {:?} 未在 nodes 列表中声明\n\
                 - 修复指引: 在 nodes 中补充该节点或修正边起点。",
                graph.name, e.from
            ));
        };
        let Some(&v) = idx_of.get(&e.to) else {
            return Err(format!(
                "[GRAPH-SCC FAIL] {}\n\
                 - 边终点 {:?} 未在 nodes 列表中声明\n\
                 - 修复指引: 在 nodes 中补充该节点或修正边终点。",
                graph.name, e.to
            ));
        };
        adj[u].push(v);
    }

    struct Tarjan<'a> {
        adj: &'a [Vec<usize>],
        index: usize,
        indices: Vec<Option<usize>>,
        lowlink: Vec<usize>,
        stack: Vec<usize>,
        on_stack: Vec<bool>,
        sccs: Vec<Vec<usize>>,
    }

    impl Tarjan<'_> {
        fn dfs(&mut self, v: usize) {
            self.indices[v] = Some(self.index);
            self.lowlink[v] = self.index;
            self.index += 1;
            self.stack.push(v);
            self.on_stack[v] = true;

            for &w in &self.adj[v] {
                if self.indices[w].is_none() {
                    self.dfs(w);
                    self.lowlink[v] = self.lowlink[v].min(self.lowlink[w]);
                } else if self.on_stack[w] {
                    self.lowlink[v] = self.lowlink[v].min(self.indices[w].unwrap());
                }
            }

            if Some(self.lowlink[v]) == self.indices[v] {
                let mut component = Vec::new();
                while let Some(w) = self.stack.pop() {
                    self.on_stack[w] = false;
                    component.push(w);
                    if w == v {
                        break;
                    }
                }
                self.sccs.push(component);
            }
        }
    }

    let mut tarjan = Tarjan {
        adj: &adj,
        index: 0,
        indices: vec![None; n],
        lowlink: vec![0; n],
        stack: Vec::new(),
        on_stack: vec![false; n],
        sccs: Vec::new(),
    };
    for v in 0..n {
        if tarjan.indices[v].is_none() {
            tarjan.dfs(v);
        }
    }

    if tarjan.sccs.len() == 1 {
        Ok(())
    } else {
        let groups: Vec<Vec<N>> = tarjan
            .sccs
            .iter()
            .map(|comp| comp.iter().map(|&i| graph.nodes[i].node).collect())
            .collect();
        Err(format!(
            "[GRAPH-SCC FAIL] {}\n\
             - 强连通分量数 = {} (期望 1), 分量列表 = {:?}\n\
             - 修复指引: 为困在死胡同里的节点补充退出/取消/复位边，确保任意节点之间都能互达。",
            graph.name,
            groups.len(),
            groups
        ))
    }
}

/// Choice made by `CoverageWalker` at one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkChoice<N, E> {
    Legal {
        edge: E,
        expected_to: N,
        is_fault: bool,
    },
    Illegal {
        edge: E,
    },
}

/// Novelty-weighted graph walker (default: 90% legal/fault edges, 10% illegal probes).
/// Supports precondition state fingerprints to avoid spinning in multi-subgraph spaces.
#[derive(Clone, Debug)]
pub struct CoverageWalker<N, E> {
    legal_hits: BTreeMap<(N, E), usize>,
    illegal_hits: BTreeMap<(N, E), usize>,
    fingerprints: HashSet<u64>,
    illegal_probe_percent: u64,
}

impl<N, E> CoverageWalker<N, E>
where
    N: Copy + Ord + Eq + Hash + Debug,
    E: Copy + Ord + Eq + Hash + Debug,
{
    pub fn new(illegal_probe_percent: u64) -> Self {
        Self {
            legal_hits: BTreeMap::new(),
            illegal_hits: BTreeMap::new(),
            fingerprints: HashSet::new(),
            illegal_probe_percent,
        }
    }

    pub fn record_fingerprint(&mut self, fingerprint: u64) -> bool {
        self.fingerprints.insert(fingerprint)
    }

    pub fn unique_fingerprints(&self) -> usize {
        self.fingerprints.len()
    }

    fn novelty_weight(hits: usize) -> usize {
        match hits {
            0 => 64,
            1 => 24,
            2 => 10,
            3..=5 => 4,
            _ => 1,
        }
    }

    pub fn pick_next(
        &mut self,
        graph: &GraphSpec<N, E>,
        all_edges: &[E],
        current: N,
        rng: &mut Rng,
    ) -> WalkChoice<N, E> {
        let legal = graph.outgoing(current);
        let illegal: Vec<E> = all_edges
            .iter()
            .copied()
            .filter(|e| !legal.iter().any(|le| le.edge == *e))
            .collect();

        let try_illegal = !illegal.is_empty() && rng.chance_percent(self.illegal_probe_percent);
        if try_illegal {
            let weights: Vec<usize> = illegal
                .iter()
                .map(|&e| Self::novelty_weight(*self.illegal_hits.get(&(current, e)).unwrap_or(&0)))
                .collect();
            let chosen = illegal[weighted_pick(&weights, rng)];
            *self.illegal_hits.entry((current, chosen)).or_insert(0) += 1;
            WalkChoice::Illegal { edge: chosen }
        } else {
            assert!(
                !legal.is_empty(),
                "[GRAPH-WALK FAIL] {}: 节点 {:?} 没有合法出边，请先执行 check_no_dead_ends",
                graph.name,
                current
            );
            let weights: Vec<usize> = legal
                .iter()
                .map(|le| {
                    Self::novelty_weight(*self.legal_hits.get(&(current, le.edge)).unwrap_or(&0))
                })
                .collect();
            let chosen = legal[weighted_pick(&weights, rng)];
            *self.legal_hits.entry((current, chosen.edge)).or_insert(0) += 1;
            WalkChoice::Legal {
                edge: chosen.edge,
                expected_to: chosen.to,
                is_fault: chosen.is_fault,
            }
        }
    }

    pub fn uncovered_legal_edges(&self, graph: &GraphSpec<N, E>) -> Vec<(N, E)> {
        graph
            .edges
            .iter()
            .filter(|e| self.legal_hits.get(&(e.from, e.edge)).copied().unwrap_or(0) == 0)
            .map(|e| (e.from, e.edge))
            .collect()
    }

    pub fn uncovered_illegal_edges(&self, graph: &GraphSpec<N, E>, all_edges: &[E]) -> Vec<(N, E)> {
        let mut missing = Vec::new();
        for node_spec in &graph.nodes {
            let legal = graph.outgoing(node_spec.node);
            for &edge in all_edges {
                if !legal.iter().any(|le| le.edge == edge)
                    && self
                        .illegal_hits
                        .get(&(node_spec.node, edge))
                        .copied()
                        .unwrap_or(0)
                        == 0
                {
                    missing.push((node_spec.node, edge));
                }
            }
        }
        missing
    }

    /// Enforce 100% coverage of BOTH legal/fault edges AND illegal edge probes.
    pub fn assert_full_coverage(&self, graph: &GraphSpec<N, E>, all_edges: &[E]) {
        let missing_legal = self.uncovered_legal_edges(graph);
        let missing_illegal = self.uncovered_illegal_edges(graph, all_edges);
        if !missing_legal.is_empty() || !missing_illegal.is_empty() {
            panic!(
                "[GRAPH-COVERAGE FAIL] {}\n\
                 - 未覆盖合法/故障边 ({}): {:?}\n\
                 - 未覆盖非法试探边 ({}): {:?}\n\
                 - 修复指引: 增加行走步数、调整非法边配比，或检查是否存在不可达前驱条件/需加入状态指纹。",
                graph.name,
                missing_legal.len(),
                missing_legal,
                missing_illegal.len(),
                missing_illegal
            );
        }
    }

    pub fn total_legal_hits(&self) -> usize {
        self.legal_hits.values().sum()
    }

    pub fn total_illegal_hits(&self) -> usize {
        self.illegal_hits.values().sum()
    }
}

fn weighted_pick(weights: &[usize], rng: &mut Rng) -> usize {
    let total: usize = weights.iter().sum();
    let mut ticket = rng.gen_range(total);
    for (idx, &w) in weights.iter().enumerate() {
        if ticket < w {
            return idx;
        }
        ticket -= w;
    }
    weights.len() - 1
}

/// Shrink a failing operation sequence to a strictly 1-minimal reproducer via:
/// 1) prefix bisection, 2) `ddmin` chunk deletion, 3) multi-pass fixed-point 1-minimal sweep.
pub fn shrink_minimal<Op: Clone>(
    ops: &[Op],
    max_probes: usize,
    fails: impl FnMut(&[Op]) -> bool,
) -> Vec<Op> {
    struct ProbeBudget<F> {
        used: usize,
        max: usize,
        fails: F,
    }

    impl<F> ProbeBudget<F> {
        fn exhausted(&self) -> bool {
            self.used >= self.max
        }

        fn check<Op>(&mut self, candidate: &[Op]) -> bool
        where
            F: FnMut(&[Op]) -> bool,
        {
            if self.exhausted() {
                return false;
            }
            self.used += 1;
            (self.fails)(candidate)
        }
    }

    let mut budget = ProbeBudget {
        used: 0,
        max: max_probes,
        fails,
    };

    if ops.is_empty() || !budget.check(ops) {
        return ops.to_vec();
    }

    // 1. Prefix bisection: find shortest failing prefix quickly.
    let mut lo = 1usize;
    let mut hi = ops.len();
    while lo < hi && !budget.exhausted() {
        let mid = lo + (hi - lo) / 2;
        if budget.check(&ops[..mid]) {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    let mut current = ops[..hi].to_vec();

    // 2. Classic ddmin chunk removal.
    let mut granularity = 2usize;
    while current.len() >= 2 && !budget.exhausted() {
        let chunk_size = current.len().div_ceil(granularity);
        let mut reduced = false;
        let mut start = 0usize;
        while start < current.len() && !budget.exhausted() {
            let end = (start + chunk_size).min(current.len());
            let mut candidate = Vec::with_capacity(current.len() - (end - start));
            candidate.extend_from_slice(&current[..start]);
            candidate.extend_from_slice(&current[end..]);
            if !candidate.is_empty() && budget.check(&candidate) {
                current = candidate;
                granularity = granularity.saturating_sub(1).max(2);
                reduced = true;
                break;
            }
            start = end;
        }
        if !reduced {
            if granularity >= current.len() {
                break;
            }
            granularity = (granularity * 2).min(current.len());
        }
    }

    // 3. Multi-pass fixed-point backward sweep: guarantees strict 1-minimality.
    loop {
        let mut removed_any = false;
        let mut i = current.len();
        while i > 0 && !budget.exhausted() {
            i -= 1;
            if current.len() <= 1 {
                break;
            }
            let mut candidate = Vec::with_capacity(current.len() - 1);
            candidate.extend_from_slice(&current[..i]);
            candidate.extend_from_slice(&current[i + 1..]);
            if budget.check(&candidate) {
                current = candidate;
                removed_any = true;
            }
        }
        if !removed_any || current.len() <= 1 || budget.exhausted() {
            break;
        }
    }

    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    enum N {
        A,
        B,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    enum E {
        GoB,
        GoA,
    }

    #[test]
    fn tarjan_scc_accepts_strongly_connected_and_rejects_sink_with_three_part_error() {
        let ok_graph = GraphSpec {
            name: "demo",
            nodes: vec![
                NodeSpec {
                    node: N::A,
                    label: "A",
                    allowed_writes: &[StoreKind::LocalUi],
                    forbidden_writes: &[StoreKind::PtyBytes],
                },
                NodeSpec {
                    node: N::B,
                    label: "B",
                    allowed_writes: &[StoreKind::LocalUi, StoreKind::PtyBytes],
                    forbidden_writes: &[],
                },
            ],
            edges: vec![
                EdgeSpec {
                    from: N::A,
                    edge: E::GoB,
                    label: "GoB",
                    to: N::B,
                    is_fault: false,
                },
                EdgeSpec {
                    from: N::B,
                    edge: E::GoA,
                    label: "GoA",
                    to: N::A,
                    is_fault: true,
                },
            ],
        };
        check_no_dead_ends(&ok_graph).unwrap();
        assert!(
            ok_graph
                .check_write(N::A, StoreKind::PtyBytes, "test")
                .is_err()
        );
        assert!(
            ok_graph
                .check_write(N::B, StoreKind::PtyBytes, "test")
                .is_ok()
        );

        let sink_graph = GraphSpec {
            name: "sink-demo",
            nodes: ok_graph.nodes.clone(),
            edges: vec![ok_graph.edges[0]],
        };
        let err = check_no_dead_ends(&sink_graph).unwrap_err();
        assert!(err.contains("[GRAPH-SCC FAIL]"));
        assert!(err.contains("修复指引"));
    }

    #[test]
    fn multi_pass_ddmin_shrinks_non_monotonic_order_to_strict_1_minimal() {
        // Fails iff sequence contains `[2, 5, 9]` as a subsequence; multi-pass ensures
        // every redundant element around it is stripped to strict 1-minimality.
        let mut trace: Vec<usize> = (0..120).collect();
        trace[17] = 2;
        trace[63] = 5;
        trace[109] = 9;
        let fails = |seq: &[usize]| {
            let mut stage = 0usize;
            for &v in seq {
                match (stage, v) {
                    (0, 2) => stage = 1,
                    (1, 5) => stage = 2,
                    (2, 9) => return true,
                    _ => {}
                }
            }
            false
        };
        let min = shrink_minimal(&trace, 1_000, fails);
        assert_eq!(min, vec![2, 5, 9]);
        // Prove strict 1-minimality.
        for drop_idx in 0..min.len() {
            let mut shorter = min.clone();
            shorter.remove(drop_idx);
            assert!(!fails(&shorter));
        }
    }
}

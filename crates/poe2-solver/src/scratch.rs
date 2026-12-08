use crate::desecration::DesecrationScratch;
use crate::graph::{ACTION_NONE, CraftGraph};

/// Explicit DFS frame for iterative Tarjan SCC (zero recursion, zero heap allocations).
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct TarjanFrame {
    pub node: u32,
    pub action_idx: u32,
    pub outcome_idx: u32,
    pub salvage_done: bool,
}

/// Pre-allocated reusable workspace shared across SSP, Breakdown, Pareto, and Budget-Risk solves.
///
/// Allocate once for a [`CraftGraph`] (and optional budget bucket count) and reuse across
/// arbitrarily many solves with **0 heap allocations**.
#[derive(Clone, Debug)]
pub struct SolverScratch {
    pub(crate) values: Vec<f64>,
    pub(crate) prev_values: Vec<f64>,
    pub(crate) policy: Vec<u32>,
    pub(crate) safe: Vec<bool>,
    pub(crate) dist: Vec<u32>,

    // Iterative Tarjan SCC arrays.
    pub(crate) tarjan_index: Vec<u32>,
    pub(crate) tarjan_lowlink: Vec<u32>,
    pub(crate) tarjan_on_stack: Vec<bool>,
    pub(crate) tarjan_stack: Vec<u32>,
    pub(crate) tarjan_frames: Vec<TarjanFrame>,
    pub(crate) scc_nodes: Vec<u32>,
    pub(crate) scc_offsets: Vec<u32>,

    // Proper-policy reachability BFS buffers.
    pub(crate) reachable: Vec<bool>,
    pub(crate) can_hit_goal: Vec<bool>,
    pub(crate) bfs_queue: Vec<u32>,

    // Forward-push visit-count solver buffers.
    pub(crate) visits: Vec<f64>,
    pub(crate) residual: Vec<f64>,
    pub(crate) next_residual: Vec<f64>,

    // BiCGSTAB linear-solver workspace for multi-hub/multi-cycle fixed policies (0 hot allocs).
    pub(crate) bicg_r0: Vec<f64>,
    pub(crate) bicg_p: Vec<f64>,
    pub(crate) bicg_v: Vec<f64>,
    pub(crate) bicg_t: Vec<f64>,
    pub(crate) bicg_rhs: Vec<f64>,
    pub(crate) bicg_x: Vec<f64>,
    // Cached DesecrationChoose3 winner probabilities for the current fixed policy (0 hot allocs).
    pub(crate) policy_desec_offsets: Vec<u32>,
    pub(crate) policy_desec_probs: Vec<f64>,
    // Fixed-policy Tarjan SCC arrays (separate from outer graph `scc_nodes`/`scc_offsets`).
    pub(crate) policy_scc_nodes: Vec<u32>,
    pub(crate) policy_scc_offsets: Vec<u32>,

    // Reusable currency totals buffer (eliminates allocation in Pareto sweeps).
    pub(crate) currency_totals: Vec<f64>,

    // Budget-risk DP flat buffer: `(buckets + 1) * num_states`.
    pub(crate) budget_dp: Vec<f64>,

    // Desecration O(M^2) scratch.
    pub(crate) desecration: DesecrationScratch,

    num_states: usize,
    max_budget_buckets: usize,
}

impl SolverScratch {
    /// Pre-allocates all solver buffers for `graph` and up to `max_budget_buckets` budget steps.
    #[must_use]
    pub fn for_graph(graph: &CraftGraph, max_budget_buckets: usize) -> Self {
        let n = graph.num_states();
        let max_out = graph.max_outcomes_per_action();
        let dp_len = (max_budget_buckets + 1).saturating_mul(n);
        let mut desec_cap = 0usize;
        for s in 0..n {
            let mut max_s_desec = 0usize;
            for a in graph.state_actions(s) {
                if a.kind == crate::graph::ActionKind::DesecrationChoose3 {
                    let len = (a.outcome_end.saturating_sub(a.outcome_start)) as usize;
                    if len > max_s_desec {
                        max_s_desec = len;
                    }
                }
            }
            desec_cap = desec_cap.saturating_add(max_s_desec);
        }

        Self {
            values: vec![0.0; n],
            prev_values: vec![0.0; n],
            policy: vec![ACTION_NONE; n],
            safe: vec![false; n],
            dist: vec![u32::MAX; n],
            tarjan_index: vec![u32::MAX; n],
            tarjan_lowlink: vec![0; n],
            tarjan_on_stack: vec![false; n],
            tarjan_stack: vec![0; n],
            tarjan_frames: vec![TarjanFrame::default(); n],
            scc_nodes: vec![0; n],
            scc_offsets: vec![0; n + 1],
            reachable: vec![false; n],
            can_hit_goal: vec![false; n],
            bfs_queue: vec![0; n],
            visits: vec![0.0; n],
            residual: vec![0.0; n],
            next_residual: vec![0.0; n],
            bicg_r0: vec![0.0; n],
            bicg_p: vec![0.0; n],
            bicg_v: vec![0.0; n],
            bicg_t: vec![0.0; n],
            bicg_rhs: vec![0.0; n],
            bicg_x: vec![0.0; n],
            policy_desec_offsets: vec![u32::MAX; n],
            policy_desec_probs: vec![0.0; desec_cap],
            policy_scc_nodes: vec![0; n],
            policy_scc_offsets: vec![0; n + 1],
            currency_totals: vec![0.0; graph.num_currencies()],
            budget_dp: vec![0.0; dp_len],
            desecration: DesecrationScratch::with_capacity(max_out),
            num_states: n,
            max_budget_buckets,
        }
    }

    #[must_use]
    pub fn can_fit_graph(&self, graph: &CraftGraph) -> bool {
        self.num_states >= graph.num_states()
            && self.desecration.capacity() >= graph.max_outcomes_per_action()
    }

    #[must_use]
    pub fn can_fit_currencies(&self, graph: &CraftGraph) -> bool {
        self.currency_totals.len() >= graph.num_currencies()
    }

    #[must_use]
    pub fn can_fit_budget(&self, graph: &CraftGraph, buckets: usize) -> bool {
        self.can_fit_graph(graph)
            && self.max_budget_buckets >= buckets
            && self.budget_dp.len() >= (buckets + 1).saturating_mul(graph.num_states())
    }

    /// Optimal state values populated by the most recent `solve_ssp`.
    #[must_use]
    pub fn values(&self, num_states: usize) -> &[f64] {
        &self.values[..num_states]
    }

    /// Optimal policy actions populated by the most recent `solve_ssp`.
    #[must_use]
    pub fn policy(&self, num_states: usize) -> &[u32] {
        &self.policy[..num_states]
    }

    /// Shortest hop distances to `GOAL` populated by the most recent `solve_ssp`
    /// (used for consistent Desecration tie-breaking).
    #[must_use]
    pub fn dist(&self, num_states: usize) -> &[u32] {
        &self.dist[..num_states]
    }

    /// Expected visit counts populated by the most recent `compute_currency_breakdown`.
    #[must_use]
    pub fn visits(&self, num_states: usize) -> &[f64] {
        &self.visits[..num_states]
    }

    /// Copies the current policy slice into a caller-owned buffer (0 heap allocations).
    pub fn copy_policy_into(&self, dst: &mut [u32]) {
        dst.copy_from_slice(&self.policy[..dst.len()]);
    }

    /// Copies the current value slice into a caller-owned buffer (0 heap allocations).
    pub fn copy_values_into(&self, dst: &mut [f64]) {
        dst.copy_from_slice(&self.values[..dst.len()]);
    }

    /// Copies the current hop-distance tie ranks into a caller-owned buffer (0 heap allocations).
    pub fn copy_dist_into(&self, dst: &mut [u32]) {
        dst.copy_from_slice(&self.dist[..dst.len()]);
    }
}

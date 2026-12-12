use crate::desecration::DesecrationScratch;
use crate::graph::{ACTION_NONE, CraftGraph};

/// Minimum SCC state count and total graph outcomes to engage parallel zero-alloc Howard
/// policy-improvement sweeps (keeps small/medium graphs on the zero-overhead single-thread path).
pub(crate) const PAR_IMPROVE_MIN_SCC: usize = 2_048;
pub(crate) const PAR_IMPROVE_MIN_OUTCOMES: usize = 100_000;
const MAX_PAR_IMPROVE_WORKERS: usize = 16;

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

    // Pre-allocated parallel Howard policy-improvement buffers (allocated lazily for large graphs).
    pub(crate) par_best_q: Vec<f64>,
    pub(crate) par_best_act: Vec<u32>,
    pub(crate) par_desec_changed: Vec<bool>,
    pub(crate) par_desec_scratches: Vec<DesecrationScratch>,

    num_states: usize,
    max_budget_buckets: usize,
}

impl Default for SolverScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl SolverScratch {
    /// Creates an empty reusable workspace with zero heap allocations (`budget_dp` is lazy).
    #[must_use]
    pub fn new() -> Self {
        Self {
            values: Vec::new(),
            prev_values: Vec::new(),
            policy: Vec::new(),
            safe: Vec::new(),
            dist: Vec::new(),
            tarjan_index: Vec::new(),
            tarjan_lowlink: Vec::new(),
            tarjan_on_stack: Vec::new(),
            tarjan_stack: Vec::new(),
            tarjan_frames: Vec::new(),
            scc_nodes: Vec::new(),
            scc_offsets: Vec::new(),
            reachable: Vec::new(),
            can_hit_goal: Vec::new(),
            bfs_queue: Vec::new(),
            visits: Vec::new(),
            residual: Vec::new(),
            next_residual: Vec::new(),
            bicg_r0: Vec::new(),
            bicg_p: Vec::new(),
            bicg_v: Vec::new(),
            bicg_t: Vec::new(),
            bicg_rhs: Vec::new(),
            bicg_x: Vec::new(),
            policy_desec_offsets: Vec::new(),
            policy_desec_probs: Vec::new(),
            policy_scc_nodes: Vec::new(),
            policy_scc_offsets: Vec::new(),
            currency_totals: Vec::new(),
            budget_dp: Vec::new(),
            desecration: DesecrationScratch::default(),
            par_best_q: Vec::new(),
            par_best_act: Vec::new(),
            par_desec_changed: Vec::new(),
            par_desec_scratches: Vec::new(),
            num_states: 0,
            max_budget_buckets: 0,
        }
    }

    /// Resets logical state counts while retaining SSP buffer capacities; releases lazy `budget_dp`.
    pub fn reset(&mut self) {
        self.budget_dp = Vec::new();
        self.max_budget_buckets = 0;
    }

    /// Computes total fixed-policy Desecration winner-probability cache slots needed for `graph`.
    #[must_use]
    fn required_policy_desec_cap(graph: &CraftGraph) -> usize {
        let n = graph.num_states();
        let mut desec_cap = 0usize;
        for s in 0..n {
            let mut max_s_desec = 0usize;
            for a in graph.state_actions(s) {
                if a.kind.is_desecration() {
                    let len = (a.outcome_end.saturating_sub(a.outcome_start)) as usize;
                    if len > max_s_desec {
                        max_s_desec = len;
                    }
                }
            }
            desec_cap = desec_cap.saturating_add(max_s_desec);
        }
        desec_cap
    }

    /// Ensures SSP, Breakdown, Risk, and Desecration buffers fit `graph`, reusing existing
    /// capacities across growing LAO* graphs while keeping `budget_dp` lazy (0 bytes allocated).
    pub fn prepare_for_graph(&mut self, graph: &CraftGraph) {
        let n = graph.num_states();
        let max_desec = graph.max_desecration_outcomes();
        let desec_cap = Self::required_policy_desec_cap(graph);
        let num_cur = graph.num_currencies();

        if self.num_states < n {
            self.values.resize(n, 0.0);
            self.prev_values.resize(n, 0.0);
            self.policy.resize(n, ACTION_NONE);
            self.safe.resize(n, false);
            self.dist.resize(n, u32::MAX);
            self.tarjan_index.resize(n, u32::MAX);
            self.tarjan_lowlink.resize(n, 0);
            self.tarjan_on_stack.resize(n, false);
            self.tarjan_stack.resize(n, 0);
            self.tarjan_frames.resize(n, TarjanFrame::default());
            self.scc_nodes.resize(n, 0);
            self.scc_offsets.resize(n + 1, 0);
            self.reachable.resize(n, false);
            self.can_hit_goal.resize(n, false);
            self.bfs_queue.resize(n, 0);
            self.visits.resize(n, 0.0);
            self.residual.resize(n, 0.0);
            self.next_residual.resize(n, 0.0);
            self.bicg_r0.resize(n, 0.0);
            self.bicg_p.resize(n, 0.0);
            self.bicg_v.resize(n, 0.0);
            self.bicg_t.resize(n, 0.0);
            self.bicg_rhs.resize(n, 0.0);
            self.bicg_x.resize(n, 0.0);
            self.policy_desec_offsets.resize(n, u32::MAX);
            self.policy_scc_nodes.resize(n, 0);
            self.policy_scc_offsets.resize(n + 1, 0);
            self.num_states = n;
        }
        if self.policy_desec_probs.len() < desec_cap {
            self.policy_desec_probs.resize(desec_cap, 0.0);
        }
        if self.currency_totals.len() < num_cur {
            self.currency_totals.resize(num_cur, 0.0);
        }
        self.desecration.ensure_capacity(max_desec);
        if n >= PAR_IMPROVE_MIN_SCC && graph.outcomes.len() >= PAR_IMPROVE_MIN_OUTCOMES {
            if self.par_best_q.len() < n {
                self.par_best_q.resize(n, 0.0);
                self.par_best_act.resize(n, ACTION_NONE);
                self.par_desec_changed.resize(n, false);
            }
            let workers = std::thread::available_parallelism()
                .map_or(1, std::num::NonZeroUsize::get)
                .clamp(1, MAX_PAR_IMPROVE_WORKERS);
            if workers >= 2 && self.par_desec_scratches.len() < workers {
                self.par_desec_scratches
                    .resize_with(workers, || DesecrationScratch::with_capacity(max_desec));
            }
        }
        // Always keep any previously allocated worker Desecration scratches sized to `max_desec`
        // so alternating large and smaller-but-wider-Desecration graphs never fails `can_fit_graph`.
        for ds in &mut self.par_desec_scratches {
            ds.ensure_capacity(max_desec);
        }
    }

    /// Lazily ensures `budget_dp` has capacity for `(buckets + 1) * num_states` entries.
    /// Zero allocations when already sized sufficiently.
    pub fn ensure_budget_dp_capacity(&mut self, num_states: usize, buckets: usize) {
        let required = buckets.saturating_add(1).saturating_mul(num_states);
        if self.budget_dp.len() < required {
            self.budget_dp.resize(required, 0.0);
        }
        if self.max_budget_buckets < buckets {
            self.max_budget_buckets = buckets;
        }
    }

    /// Pre-allocates solver buffers for `graph` and optional `max_budget_buckets` budget steps.
    /// Passing `max_budget_buckets == 0` keeps `budget_dp` completely lazy (0 bytes allocated).
    #[must_use]
    pub fn for_graph(graph: &CraftGraph, max_budget_buckets: usize) -> Self {
        let mut scratch = Self::new();
        scratch.prepare_for_graph(graph);
        if max_budget_buckets > 0 {
            scratch.ensure_budget_dp_capacity(graph.num_states(), max_budget_buckets);
        }
        scratch
    }

    #[must_use]
    pub fn can_fit_graph(&self, graph: &CraftGraph) -> bool {
        let n = graph.num_states();
        let max_desec = graph.max_desecration_outcomes();
        let needs_par = n >= PAR_IMPROVE_MIN_SCC
            && graph.outcomes.len() >= PAR_IMPROVE_MIN_OUTCOMES
            && !self.par_desec_scratches.is_empty();
        self.num_states >= n
            && self.desecration.capacity() >= max_desec
            && (!needs_par
                || (self.par_best_q.len() >= n
                    && self
                        .par_desec_scratches
                        .iter()
                        .all(|ds| ds.capacity() >= max_desec)))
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

    /// Allocated length of the lazy `budget_dp` table (0 until `solve_budget_risk` or
    /// `for_graph(..., buckets > 0)`).
    #[must_use]
    pub fn budget_dp_len(&self) -> usize {
        self.budget_dp.len()
    }

    /// Allocated capacity of the internal Desecration scratch workspace.
    #[must_use]
    pub fn desecration_capacity(&self) -> usize {
        self.desecration.capacity()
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

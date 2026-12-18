use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::wand_craft::SolveProgressShared;

use crate::desecration::{
    DesecrationScratch, desecration_action_entropic_probs_ranked,
    desecration_lich_winner_probs_ranked, desecration_winner_probs_ranked, is_better_min_ranked,
};
use crate::graph::{ACTION_NONE, ACTION_SALVAGE, ActionKind, CraftGraph, Outcome};

const BATCH: usize = 128;
const MIN_SAMPLES: usize = 1024;
const Z: f64 = 1.96;
const BUDGET_ERROR_PP: f64 = 2.0;

/// The largest Wilson half-width is at p = 1/2. Compare every candidate on
/// this same seed prefix, even when estimating its mean needs more trials.
pub(crate) fn budget_comparison_runs() -> usize {
    ((50.0 * Z / BUDGET_ERROR_PP).powi(2).ceil() as usize).next_multiple_of(BATCH)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SamplingStatus {
    Running,
    Converged,
    Stopped,
    Censored,
    Memory,
}

/// Approximate precision at the latest batch boundary, not a confidence sequence.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SamplingReport {
    pub status: SamplingStatus,
    pub mean_error_pct: Option<f64>,
    pub budget_error_pp: Option<f64>,
}

impl SamplingReport {
    #[must_use]
    pub fn finished(self) -> bool {
        self.status != SamplingStatus::Running
    }
}

/// Welford moments and budget hits over independent, globally indexed trials.
#[derive(Default)]
pub struct SamplingStats {
    n: usize,
    hits: usize,
    mean: f64,
    m2: f64,
    censored: usize,
}

impl SamplingStats {
    /// Leave room for the graph and for geometric buffer growth between batches.
    #[must_use]
    pub fn fits_memory(samples: usize, max_memory_bytes: usize) -> bool {
        let allowance = if max_memory_bytes == 0 {
            1 << 30
        } else {
            max_memory_bytes
        };
        samples.saturating_mul(2 * (size_of::<f64>() + 2)) <= allowance / 16
    }

    pub fn push(&mut self, cost: f64, in_budget: bool) {
        if !cost.is_finite() {
            self.censored += 1;
            return;
        }
        self.n += 1;
        self.hits += usize::from(in_budget);
        let delta = cost - self.mean;
        self.mean += delta / self.n as f64;
        self.m2 += delta * (cost - self.mean);
    }

    #[must_use]
    pub fn report(&self, has_budget: bool, stopped: bool) -> SamplingReport {
        let n = self.n as f64;
        let usable =
            self.censored == 0 && self.n > 1 && self.mean.is_finite() && self.m2.is_finite();
        let half = usable.then(|| Z * (self.m2.max(0.0) / (n * (n - 1.0))).sqrt());
        let mean_error_pct = half.and_then(|h| {
            if h == 0.0 {
                Some(0.0)
            } else {
                let pct = 100.0 * h / self.mean.abs();
                pct.is_finite().then_some(pct)
            }
        });
        // Wilson half-width in percentage points, also valid at zero or all hits.
        let budget_error_pp = (usable && has_budget).then(|| {
            let p = self.hits as f64 / n;
            100.0 * Z * (n * p * (1.0 - p) + Z * Z / 4.0).sqrt() / (n + Z * Z)
        });
        let status = if self.censored > 0
            && self.n > 0
            && self.n + self.censored < MIN_SAMPLES
            && !stopped
        {
            SamplingStatus::Running
        } else if self.censored > 0 || !self.mean.is_finite() || !self.m2.is_finite() {
            SamplingStatus::Censored
        } else if stopped {
            SamplingStatus::Stopped
        } else if self.n >= MIN_SAMPLES
            && half.is_some_and(|h| h <= (0.03 * self.mean.abs()).max(0.001))
            && (!has_budget || self.n >= budget_comparison_runs())
            && budget_error_pp.is_none_or(|pp| pp <= BUDGET_ERROR_PP)
        {
            SamplingStatus::Converged
        } else {
            SamplingStatus::Running
        };
        SamplingReport {
            status,
            mean_error_pct,
            budget_error_pp,
        }
    }
}

/// Pre-allocated Monte Carlo rollout scratch buffer (reusable with **0 heap allocations**).
#[derive(Clone, Debug)]
pub struct McScratch {
    pub(crate) budget_rank: Option<(f64, f64, f64)>,
    pub max_memory_bytes: usize,
    pub costs: Vec<f64>,
    pub within_budget_flags: Vec<u8>,
    pub hit_step_limit: Vec<u8>,
    pub max_steps_per_rollout: u32,
    /// Pre-allocated per-state optimal-stopping thresholds for `DesecrationChoose3Echo` (0 allocs).
    pub echo_thresholds: Vec<f64>,
    /// Pre-allocated scratch for computing Echo stopping thresholds on the main thread (0 allocs).
    pub desecration: DesecrationScratch,
}

impl McScratch {
    /// Allocates buffers for up to `max_rollouts` simulated crafts.
    #[must_use]
    pub fn with_capacity(max_rollouts: usize) -> Self {
        Self {
            budget_rank: None,
            max_memory_bytes: 0,
            costs: vec![0.0; max_rollouts],
            within_budget_flags: vec![0; max_rollouts],
            hit_step_limit: vec![0; max_rollouts],
            max_steps_per_rollout: 100_000,
            echo_thresholds: Vec::new(),
            desecration: DesecrationScratch::with_capacity(0),
        }
    }

    /// Allocates buffers for up to `max_rollouts` simulated crafts AND pre-sizes Echo threshold
    /// scratch for `graph` so even `DesecrationChoose3Echo` rollouts perform **0 heap allocations**.
    #[must_use]
    pub fn for_graph(max_rollouts: usize, graph: &CraftGraph) -> Self {
        Self {
            budget_rank: None,
            max_memory_bytes: 0,
            costs: vec![0.0; max_rollouts],
            within_budget_flags: vec![0; max_rollouts],
            hit_step_limit: vec![0; max_rollouts],
            max_steps_per_rollout: 100_000,
            echo_thresholds: vec![f64::INFINITY; graph.num_states()],
            desecration: DesecrationScratch::with_capacity(graph.max_desecration_outcomes()),
        }
    }

    #[must_use]
    pub fn capacity(&self) -> usize {
        self.costs.len()
    }
}

/// Summary statistics from [`run_monte_carlo`] (pure `Copy`, zero heap allocations).
#[derive(Copy, Clone, PartialEq, Debug, Default)]
pub struct McSummary {
    pub sampling: Option<SamplingReport>,
    /// Number of rollouts that actually reached `GOAL` within `max_steps_per_rollout`.
    pub rollouts_completed: usize,
    /// Number of rollouts truncated at `max_steps_per_rollout` (or hitting invalid/dead action).
    pub rollouts_hit_step_limit: usize,
    /// Mean cost across completed rollouts (`f64::INFINITY` if none completed).
    pub mean: f64,
    /// Cost quantiles across all rollouts (censored/truncated runs are treated as `+inf`
    /// so tail quantiles never understate true risk).
    pub p10: f64,
    pub p50: f64,
    pub p75: f64,
    pub p90: f64,
    pub p99: f64,
    pub cvar_90: f64,
    /// Fraction of rollouts that reached `GOAL` while never exceeding `budget` at any step.
    pub prob_within_budget: f64,
}

/// Full-avalanche `SplitMix64` finalizer (prevents stream overlap across consecutive rollout IDs).
#[inline]
const fn splitmix64_mix(mut z: u64) -> u64 {
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic `SplitMix64` PRNG seeded independently per rollout index.
#[derive(Copy, Clone)]
struct SplitMix64(u64);

impl SplitMix64 {
    #[inline]
    const fn from_seed_and_index(base_seed: u64, rollout_idx: u64) -> Self {
        let mixed = splitmix64_mix(
            base_seed ^ splitmix64_mix(rollout_idx.wrapping_add(0x517C_C1B7_2722_0A95)),
        );
        Self(mixed)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        splitmix64_mix(self.0)
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
    }
}

/// Runs `num_rollouts` deterministic parallel Monte Carlo simulations of `policy` on `pool`
/// with **0 heap allocations inside worker rollouts or quantile sorting**.
///
/// - `values` is the solved value slice corresponding to `policy`, used to pick the exact same
///   `argmin` order on `DesecrationChoose3` actions as [`crate::solve_ssp`].
/// - Tracks running peak cumulative cost at every step so temporary budget overruns followed by
///   salvage credits are accurately rejected by `prob_within_budget`.
/// - Rollouts hitting `max_steps_per_rollout` (or invalid policy entries) are excluded from
///   `rollouts_completed` and recorded as `+inf` in tail quantiles so risk is never understated.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn run_monte_carlo(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    num_rollouts: usize,
    base_seed: u64,
    budget: f64,
    pool: &rayon::ThreadPool,
    mc_scratch: &mut McScratch,
) -> McSummary {
    run_monte_carlo_ranked(
        graph,
        policy,
        values,
        None,
        num_rollouts,
        base_seed,
        budget,
        pool,
        mc_scratch,
    )
}

/// Runs `num_rollouts` deterministic parallel Monte Carlo simulations using optional explicit
/// `tie_ranks` (e.g., `scratch.dist(n)`) so `DesecrationChoose3` / `DesecrationChoose3Echo`
/// tie-breaking matches [`crate::solve_ssp`] and [`crate::compute_currency_breakdown_from_scratch`].
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn run_monte_carlo_ranked(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    num_rollouts: usize,
    base_seed: u64,
    budget: f64,
    pool: &rayon::ThreadPool,
    mc_scratch: &mut McScratch,
) -> McSummary {
    run_monte_carlo_with_theta(
        graph,
        policy,
        values,
        tie_ranks,
        None,
        num_rollouts,
        base_seed,
        budget,
        pool,
        mc_scratch,
    )
}

/// Runs `num_rollouts` deterministic parallel Monte Carlo simulations with optional entropic
/// risk-aversion `entropic_theta` so `DesecrationChoose3Echo` uses the exact entropic stopping
/// threshold `J_reroll` when evaluating `RiskAverse` policies (**0 heap allocations** when
/// `mc_scratch` was constructed via [`McScratch::for_graph`]).
#[must_use]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn run_monte_carlo_with_theta(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    entropic_theta: Option<f64>,
    num_rollouts: usize,
    base_seed: u64,
    budget: f64,
    pool: &rayon::ThreadPool,
    mc_scratch: &mut McScratch,
) -> McSummary {
    sample_policy(
        graph,
        policy,
        values,
        tie_ranks,
        entropic_theta,
        Some(num_rollouts),
        base_seed,
        budget,
        pool,
        mc_scratch,
        None,
    )
}

/// `None` requests adaptive sampling. Only the coordinator may grow storage between batches.
#[must_use]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn sample_policy(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    entropic_theta: Option<f64>,
    requested: Option<usize>,
    base_seed: u64,
    budget: f64,
    pool: &rayon::ThreadPool,
    mc_scratch: &mut McScratch,
    progress: Option<&SolveProgressShared>,
) -> McSummary {
    let n_states = graph.num_states();
    mc_scratch.budget_rank = None;
    if requested.is_some_and(|n| n == 0 || mc_scratch.capacity() == 0)
        || n_states == 0
        || policy.len() < n_states
        || values.len() < n_states
        || tie_ranks.is_some_and(|r| r.len() < n_states)
    {
        return McSummary::default();
    }

    // Precompute exact stopping thresholds for any policy state using `DesecrationChoose3Echo`.
    // Performs 0 heap allocations when `mc_scratch` was pre-sized with `McScratch::for_graph`.
    let has_echo_in_policy = policy.iter().take(n_states).enumerate().any(|(s, &act)| {
        !graph.is_goal[s]
            && act != ACTION_NONE
            && act != ACTION_SALVAGE
            && (act as usize) < graph.actions.len()
            && graph.actions[act as usize].kind.is_desecration_echo()
    });
    if has_echo_in_policy {
        if mc_scratch.echo_thresholds.len() < n_states {
            mc_scratch.echo_thresholds.resize(n_states, f64::INFINITY);
        }
        let max_out = graph.max_desecration_outcomes();
        if mc_scratch.desecration.capacity() < max_out {
            mc_scratch.desecration = DesecrationScratch::with_capacity(max_out);
        }
        for (s, &act) in policy.iter().take(n_states).enumerate() {
            mc_scratch.echo_thresholds[s] = f64::INFINITY;
            if graph.is_goal[s]
                || act == ACTION_NONE
                || act == ACTION_SALVAGE
                || (act as usize) >= graph.actions.len()
            {
                continue;
            }
            let action = &graph.actions[act as usize];
            if action.kind.is_desecration_echo() {
                let outcomes = graph.action_outcomes(action);
                let thresh =
                    if let Some(theta) = entropic_theta.filter(|t| t.is_finite() && *t > 0.0) {
                        desecration_action_entropic_probs_ranked(
                            action.kind,
                            outcomes,
                            values,
                            tie_ranks,
                            theta,
                            &mut mc_scratch.desecration,
                        )
                        .0
                    } else if let Some(lich_count) = action.kind.desecration_lich_count() {
                        desecration_lich_winner_probs_ranked(
                            outcomes,
                            lich_count,
                            values,
                            tie_ranks,
                            false,
                            &mut mc_scratch.desecration,
                        )
                        .0
                    } else {
                        desecration_winner_probs_ranked(
                            outcomes,
                            values,
                            tie_ranks,
                            false,
                            &mut mc_scratch.desecration,
                        )
                        .0
                    };
                mc_scratch.echo_thresholds[s] = thresh;
            }
        }
    }

    let max_steps = mc_scratch.max_steps_per_rollout;
    let echo_thresholds: &[f64] = if has_echo_in_policy {
        &mc_scratch.echo_thresholds[..n_states]
    } else {
        &[]
    };

    let num_threads = pool.current_num_threads().max(1);
    let mut n_rollouts = 0;
    let mut stats = SamplingStats::default();
    // Submit once. Repeated external submissions can allocate Rayon injector blocks.
    let sampling = pool.install(|| {
        loop {
            let count = requested.map_or(BATCH, |n| n.min(mc_scratch.costs.len()));
            let end = n_rollouts + count;
            if requested.is_none() && !SamplingStats::fits_memory(end, mc_scratch.max_memory_bytes)
            {
                break Some(SamplingReport {
                    status: SamplingStatus::Memory,
                    ..stats.report(budget.is_finite(), false)
                });
            }
            if end > mc_scratch.costs.len() {
                let extra = end - mc_scratch.costs.len();
                if mc_scratch.costs.try_reserve(extra).is_err()
                    || mc_scratch.within_budget_flags.try_reserve(extra).is_err()
                    || mc_scratch.hit_step_limit.try_reserve(extra).is_err()
                {
                    break Some(SamplingReport {
                        status: SamplingStatus::Memory,
                        ..stats.report(budget.is_finite(), false)
                    });
                }
                mc_scratch.costs.resize(end, 0.0);
                mc_scratch.within_budget_flags.resize(end, 0);
                mc_scratch.hit_step_limit.resize(end, 0);
            }
            let costs = &mut mc_scratch.costs[n_rollouts..end];
            let within_flags = &mut mc_scratch.within_budget_flags[n_rollouts..end];
            let truncated = &mut mc_scratch.hit_step_limit[n_rollouts..end];
            let chunk_size = count.div_ceil(num_threads).max(1);

            let interrupt = progress;
            if interrupt.is_some_and(SolveProgressShared::stop_requested) {
                break Some(stats.report(budget.is_finite(), true));
            }
            costs
                .par_chunks_mut(chunk_size)
                .zip(within_flags.par_chunks_mut(chunk_size))
                .zip(truncated.par_chunks_mut(chunk_size))
                .enumerate()
                .for_each(|(chunk_idx, ((cost_chunk, budget_chunk), trunc_chunk))| {
                    let base_idx = n_rollouts + chunk_idx * chunk_size;
                    for offset in 0..cost_chunk.len() {
                        let rollout_idx = (base_idx + offset) as u64;
                        let (c, stayed_in_budget, hit_limit) = simulate_single_rollout(
                            graph,
                            policy,
                            values,
                            tie_ranks,
                            echo_thresholds,
                            base_seed,
                            rollout_idx,
                            budget,
                            max_steps,
                            interrupt,
                        );
                        cost_chunk[offset] = if hit_limit { f64::INFINITY } else { c };
                        budget_chunk[offset] = u8::from(!hit_limit && stayed_in_budget);
                        trunc_chunk[offset] = u8::from(hit_limit);
                    }
                });
            // Discard the whole interrupted batch to avoid favouring short, cheap runs.
            if interrupt.is_some_and(SolveProgressShared::stop_requested) {
                break Some(stats.report(budget.is_finite(), true));
            }
            n_rollouts = end;
            if requested.is_some() {
                break None;
            }
            for (&cost, &within) in costs.iter().zip(within_flags.iter()) {
                stats.push(cost, within != 0);
            }
            let report = stats.report(
                budget.is_finite(),
                progress.is_some_and(SolveProgressShared::stop_requested),
            );
            if let Some(p) = progress {
                p.record_samples(n_rollouts, &report);
            }
            if report.finished() {
                break Some(report);
            }
        }
    });
    if n_rollouts == 0 {
        return McSummary {
            sampling,
            ..McSummary::default()
        };
    }
    let costs = &mut mc_scratch.costs[..n_rollouts];
    let within_flags = &mc_scratch.within_budget_flags[..n_rollouts];
    let truncated = &mc_scratch.hit_step_limit[..n_rollouts];
    let mut completed_sum = 0.0f64;
    let mut completed_count = 0usize;
    let mut within_budget = 0usize;
    let mut hit_limit_count = 0usize;

    for i in 0..n_rollouts {
        if truncated[i] != 0 {
            hit_limit_count += 1;
        } else {
            completed_count += 1;
            completed_sum += costs[i];
            if within_flags[i] != 0 {
                within_budget += 1;
            }
        }
    }

    if requested.is_none() && budget.is_finite() && n_rollouts >= budget_comparison_runs() {
        let n = budget_comparison_runs();
        let hits = within_flags[..n]
            .iter()
            .map(|&flag| usize::from(flag))
            .sum::<usize>();
        let prefix = &mut costs[..n];
        prefix.sort_unstable_by(f64::total_cmp);
        let tail = &prefix[n * 9 / 10..];
        mc_scratch.budget_rank = Some((
            hits as f64 / n as f64,
            tail.iter().sum::<f64>() / tail.len() as f64,
            quantile_sorted(prefix, 0.90),
        ));
    }
    // Strictly in-place sort (zero heap allocations). Censored `+inf` runs sort to the top tail.
    costs.sort_unstable_by(f64::total_cmp);

    let mean = if completed_count > 0 {
        completed_sum / (completed_count as f64)
    } else {
        f64::INFINITY
    };
    let p10 = quantile_sorted(costs, 0.10);
    let p50 = quantile_sorted(costs, 0.50);
    let p75 = quantile_sorted(costs, 0.75);
    let p90 = quantile_sorted(costs, 0.90);
    let p99 = quantile_sorted(costs, 0.99);

    let tail_start = ((n_rollouts as f64) * 0.90).floor() as usize;
    let tail_start = tail_start.min(n_rollouts.saturating_sub(1));
    let tail = &costs[tail_start..];
    let tail_sum: f64 = tail.iter().copied().sum();
    let cvar_90 = tail_sum / (tail.len() as f64);

    McSummary {
        sampling,
        rollouts_completed: completed_count,
        rollouts_hit_step_limit: hit_limit_count,
        mean,
        p10,
        p50,
        p75,
        p90,
        p99,
        cvar_90,
        prob_within_budget: (within_budget as f64) / (n_rollouts as f64),
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn simulate_single_rollout(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    echo_thresholds: &[f64],
    base_seed: u64,
    rollout_idx: u64,
    budget: f64,
    max_steps: u32,
    interrupt: Option<&SolveProgressShared>,
) -> (f64, bool, bool) {
    let mut rng = SplitMix64::from_seed_and_index(base_seed, rollout_idx);
    let mut state = graph.start_state as usize;
    let mut total_cost = 0.0f64;
    let mut stayed_within_budget = budget >= -1e-12;

    for step in 0..max_steps {
        if step % 1024 == 0 && interrupt.is_some_and(SolveProgressShared::stop_requested) {
            return (0.0, false, false);
        }
        if graph.is_goal[state] {
            return (total_cost, stayed_within_budget, false);
        }
        let act = policy[state];
        if act == ACTION_NONE {
            return (f64::INFINITY, false, true);
        }
        if act == ACTION_SALVAGE {
            if !graph.salvage_value[state].is_finite() {
                return (f64::INFINITY, false, true);
            }
            total_cost -= graph.salvage_value[state];
            if total_cost > budget + 1e-12 {
                stayed_within_budget = false;
            }
            state = graph.start_state as usize;
            continue;
        }

        let (a_start, a_end) = graph.state_action_range(state);
        if act < a_start || act >= a_end {
            return (f64::INFINITY, false, true);
        }

        let action = &graph.actions[act as usize];
        total_cost += graph.action_cost(action);
        if total_cost > budget + 1e-12 {
            stayed_within_budget = false;
        }
        let outcomes = graph.action_outcomes(action);
        state = match action.kind {
            ActionKind::Stochastic => sample_stochastic(outcomes, &mut rng),
            ActionKind::DesecrationChoose3 => {
                sample_desecration_choose3(outcomes, values, tie_ranks, &graph.is_goal, &mut rng)
            }
            ActionKind::DesecrationChoose3Echo => {
                let first = sample_desecration_choose3(
                    outcomes,
                    values,
                    tie_ranks,
                    &graph.is_goal,
                    &mut rng,
                );
                let thresh = echo_thresholds.get(state).copied().unwrap_or(f64::INFINITY);
                if thresh.is_finite() && values[first] > thresh {
                    sample_desecration_choose3(
                        outcomes,
                        values,
                        tie_ranks,
                        &graph.is_goal,
                        &mut rng,
                    )
                } else {
                    first
                }
            }
            ActionKind::DesecrationChoose3Lich { lich_count } => sample_desecration_choose3_lich(
                outcomes,
                usize::from(lich_count),
                values,
                tie_ranks,
                &graph.is_goal,
                &mut rng,
            ),
            ActionKind::DesecrationChoose3LichEcho { lich_count } => {
                let lc = usize::from(lich_count);
                let first = sample_desecration_choose3_lich(
                    outcomes,
                    lc,
                    values,
                    tie_ranks,
                    &graph.is_goal,
                    &mut rng,
                );
                let thresh = echo_thresholds.get(state).copied().unwrap_or(f64::INFINITY);
                if thresh.is_finite() && values[first] > thresh {
                    sample_desecration_choose3_lich(
                        outcomes,
                        lc,
                        values,
                        tie_ranks,
                        &graph.is_goal,
                        &mut rng,
                    )
                } else {
                    first
                }
            }
        };
    }

    let reached = graph.is_goal[state];
    (total_cost, reached && stayed_within_budget, !reached)
}

#[inline]
fn sample_stochastic(outcomes: &[Outcome], rng: &mut SplitMix64) -> usize {
    let mut total = 0.0f64;
    for o in outcomes {
        if o.weight > 0.0 {
            total += o.weight;
        }
    }
    let threshold = rng.next_f64() * total;
    let mut acc = 0.0f64;
    let mut last_pos = outcomes[0].next_state as usize;
    for o in outcomes {
        if o.weight > 0.0 {
            last_pos = o.next_state as usize;
            acc += o.weight;
            if threshold < acc {
                return last_pos;
            }
        }
    }
    last_pos
}

/// True sequential weighted draw of 3 distinct outcomes without replacement using **0 scratch bytes**,
/// breaking exact value ties using `tie_ranks` (or `GOAL`-first fallback) and then smaller outcome index.
#[inline]
fn sample_desecration_choose3(
    outcomes: &[Outcome],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    is_goal: &[bool],
    rng: &mut SplitMix64,
) -> usize {
    #[inline]
    fn rank_of(state: usize, tie_ranks: Option<&[u32]>, is_goal: &[bool]) -> u32 {
        match tie_ranks {
            Some(ranks) => ranks[state],
            None => u32::from(!is_goal[state]),
        }
    }

    let mut total = 0.0f64;
    let mut pos_count = 0usize;
    let mut any_grouped = false;
    let mut best_all_idx = usize::MAX;
    let mut best_all_val = f64::INFINITY;
    let mut best_all_rank = u32::MAX;

    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight > 0.0 {
            total += o.weight;
            pos_count += 1;
            if o.family_id != 0 {
                any_grouped = true;
            }
            let next = o.next_state as usize;
            let v = values[next];
            let rank = rank_of(next, tie_ranks, is_goal);
            if best_all_idx == usize::MAX
                || is_better_min_ranked(v, rank, idx, best_all_val, best_all_rank, best_all_idx)
            {
                best_all_idx = idx;
                best_all_val = v;
                best_all_rank = rank;
            }
        }
    }

    if !any_grouped && pos_count <= 3 {
        return outcomes[best_all_idx].next_state as usize;
    }

    let i1 = sample_excluding(outcomes, total, usize::MAX, 0, usize::MAX, 0, rng);
    let f1 = outcomes[i1].family_id;
    let mut best_idx = i1;
    let s1 = outcomes[i1].next_state as usize;
    let mut best_val = values[s1];
    let mut best_rank = rank_of(s1, tie_ranks, is_goal);

    let rem1 = sum_weights_excluding(outcomes, i1, f1, usize::MAX, 0);
    if rem1 <= 0.0 {
        return outcomes[best_idx].next_state as usize;
    }
    let i2 = sample_excluding(outcomes, rem1, i1, f1, usize::MAX, 0, rng);
    let f2 = outcomes[i2].family_id;
    let s2 = outcomes[i2].next_state as usize;
    let v2 = values[s2];
    let r2 = rank_of(s2, tie_ranks, is_goal);
    if is_better_min_ranked(v2, r2, i2, best_val, best_rank, best_idx) {
        best_idx = i2;
        best_val = v2;
        best_rank = r2;
    }

    let rem2 = sum_weights_excluding(outcomes, i1, f1, i2, f2);
    if rem2 > 0.0 {
        let i3 = sample_excluding(outcomes, rem2, i1, f1, i2, f2, rng);
        let s3 = outcomes[i3].next_state as usize;
        let v3 = values[s3];
        let r3 = rank_of(s3, tie_ranks, is_goal);
        if is_better_min_ranked(v3, r3, i3, best_val, best_rank, best_idx) {
            best_idx = i3;
        }
    }

    outcomes[best_idx].next_state as usize
}

/// True Lich-guaranteed sequential draw of 3 distinct physical families without replacement using
/// **0 scratch bytes**: draw 1 from `outcomes[..lich_count]`, then draws 2 & 3 without
/// replacement from `Pool \ family(draw 1)`.
#[inline]
fn sample_desecration_choose3_lich(
    outcomes: &[Outcome],
    lich_count: usize,
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    is_goal: &[bool],
    rng: &mut SplitMix64,
) -> usize {
    #[inline]
    fn rank_of(state: usize, tie_ranks: Option<&[u32]>, is_goal: &[bool]) -> u32 {
        match tie_ranks {
            Some(ranks) => ranks[state],
            None => u32::from(!is_goal[state]),
        }
    }

    let lc = lich_count.min(outcomes.len());
    let mut lich_total = 0.0f64;
    let mut pos_count = 0usize;
    let mut any_grouped = false;
    let mut best_all_idx = usize::MAX;
    let mut best_all_val = f64::INFINITY;
    let mut best_all_rank = u32::MAX;

    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight > 0.0 {
            if idx < lc {
                lich_total += o.weight;
            }
            pos_count += 1;
            if o.family_id != 0 {
                any_grouped = true;
            }
            let next = o.next_state as usize;
            let v = values[next];
            let rank = rank_of(next, tie_ranks, is_goal);
            if best_all_idx == usize::MAX
                || is_better_min_ranked(v, rank, idx, best_all_val, best_all_rank, best_all_idx)
            {
                best_all_idx = idx;
                best_all_val = v;
                best_all_rank = rank;
            }
        }
    }

    if !any_grouped && pos_count <= 3 {
        return outcomes[best_all_idx].next_state as usize;
    }

    // Draw 1 strictly from Lich sub-pool `0..lc`.
    let i1 = sample_excluding(
        &outcomes[..lc],
        lich_total,
        usize::MAX,
        0,
        usize::MAX,
        0,
        rng,
    );
    let f1 = outcomes[i1].family_id;
    let mut best_idx = i1;
    let s1 = outcomes[i1].next_state as usize;
    let mut best_val = values[s1];
    let mut best_rank = rank_of(s1, tie_ranks, is_goal);

    let rem1 = sum_weights_excluding(outcomes, i1, f1, usize::MAX, 0);
    if rem1 <= 0.0 {
        return outcomes[best_idx].next_state as usize;
    }
    let i2 = sample_excluding(outcomes, rem1, i1, f1, usize::MAX, 0, rng);
    let f2 = outcomes[i2].family_id;
    let s2 = outcomes[i2].next_state as usize;
    let v2 = values[s2];
    let r2 = rank_of(s2, tie_ranks, is_goal);
    if is_better_min_ranked(v2, r2, i2, best_val, best_rank, best_idx) {
        best_idx = i2;
        best_val = v2;
        best_rank = r2;
    }

    let rem2 = sum_weights_excluding(outcomes, i1, f1, i2, f2);
    if rem2 > 0.0 {
        let i3 = sample_excluding(outcomes, rem2, i1, f1, i2, f2, rng);
        let s3 = outcomes[i3].next_state as usize;
        let v3 = values[s3];
        let r3 = rank_of(s3, tie_ranks, is_goal);
        if is_better_min_ranked(v3, r3, i3, best_val, best_rank, best_idx) {
            best_idx = i3;
        }
    }

    outcomes[best_idx].next_state as usize
}

#[inline]
const fn is_excluded_outcome(
    idx: usize,
    o: Outcome,
    skip1: usize,
    fid1: u32,
    skip2: usize,
    fid2: u32,
) -> bool {
    idx == skip1
        || idx == skip2
        || (fid1 != 0 && o.family_id == fid1)
        || (fid2 != 0 && o.family_id == fid2)
}

#[inline]
fn sum_weights_excluding(
    outcomes: &[Outcome],
    skip1: usize,
    fid1: u32,
    skip2: usize,
    fid2: u32,
) -> f64 {
    let mut total = 0.0f64;
    for (idx, &o) in outcomes.iter().enumerate() {
        if !is_excluded_outcome(idx, o, skip1, fid1, skip2, fid2) && o.weight > 0.0 {
            total += o.weight;
        }
    }
    total
}

#[inline]
fn sample_excluding(
    outcomes: &[Outcome],
    total: f64,
    skip1: usize,
    fid1: u32,
    skip2: usize,
    fid2: u32,
    rng: &mut SplitMix64,
) -> usize {
    let threshold = rng.next_f64() * total;
    let mut acc = 0.0f64;
    let mut last_idx = 0usize;
    for (idx, &o) in outcomes.iter().enumerate() {
        if is_excluded_outcome(idx, o, skip1, fid1, skip2, fid2) || o.weight <= 0.0 {
            continue;
        }
        last_idx = idx;
        acc += o.weight;
        if threshold < acc {
            return idx;
        }
    }
    last_idx
}

#[inline]
fn quantile_sorted(sorted: &[f64], q: f64) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return 0.0;
    }
    let idx = (((n - 1) as f64) * q).round() as usize;
    sorted[idx.min(n - 1)]
}

#[test]
fn adaptive_precision_handles_long_tails_and_incomplete_trials() {
    let mut stats = SamplingStats::default();
    for i in 0..150_000 {
        stats.push(if i % 32 == 0 { 100.0 } else { 0.0 }, i % 2 == 0);
        if i == 32_767 {
            assert_eq!(stats.report(true, false).status, SamplingStatus::Running);
        }
    }
    assert_eq!(stats.report(true, false).status, SamplingStatus::Converged);
    assert!(!SamplingStats::fits_memory(usize::MAX, 0));
    let mut stats = SamplingStats::default();
    stats.push(f64::INFINITY, false);
    for _ in 1..MIN_SAMPLES {
        stats.push(0.0, true);
    }
    let partial = stats.report(true, false);
    assert_eq!(partial.status, SamplingStatus::Censored);
    assert_eq!(
        (partial.mean_error_pct, partial.budget_error_pp),
        (None, None)
    );
}

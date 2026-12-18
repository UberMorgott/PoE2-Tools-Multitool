use rayon::prelude::*;

use crate::desecration::{
    DesecrationScratch, desecration_action_entropic_probs_ranked, desecration_action_probs_ranked,
};
use crate::graph::{ACTION_NONE, ACTION_SALVAGE, Action, ActionKind, CraftGraph, SolverError};
use crate::scratch::{PAR_IMPROVE_MIN_OUTCOMES, PAR_IMPROVE_MIN_SCC, SolverScratch, TarjanFrame};

/// Configuration for [`solve_ssp`].
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct SspConfig {
    /// Bellman convergence tolerance (`max |V_new - V_old| <= tolerance`).
    pub tolerance: f64,
    /// Maximum Gauss-Seidel sweeps per SCC.
    pub max_iters: u32,
}

impl Default for SspConfig {
    fn default() -> Self {
        Self {
            tolerance: 1e-10,
            max_iters: 50_000,
        }
    }
}

/// Scalar summary returned by [`solve_ssp`] (zero heap allocations).
///
/// The full optimal value table and policy slice live in `scratch.values(n)` and `scratch.policy(n)`.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct SspSolution {
    /// Optimal expected total objective from `start_state`: `E[cost] + lambda_time * E[steps]`.
    pub expected_cost: f64,
    /// Total Gauss-Seidel sweeps executed across all SCCs.
    pub iterations: u32,
    /// Number of strongly connected components processed by TVI.
    pub scc_count: u32,
}

/// Solves the crafting Stochastic Shortest Path problem via iterative Tarjan SCC +
/// reverse-topological Gauss-Seidel Value Iteration (TVI) with **0 heap allocations**.
///
/// # Errors
/// Returns [`SolverError`] if the graph or scratch is invalid, `GOAL` is unreachable with
/// probability 1, an unbounded negative-cost salvage/restart cycle exists, or VI fails to converge.
pub fn solve_ssp(
    graph: &CraftGraph,
    lambda_time: f64,
    cfg: SspConfig,
    scratch: &mut SolverScratch,
) -> Result<SspSolution, SolverError> {
    graph.validate()?;
    if !lambda_time.is_finite() || lambda_time < 0.0 {
        return Err(SolverError::InvalidInput(
            "lambda_time must be finite and non-negative",
        ));
    }
    if !cfg.tolerance.is_finite() || cfg.tolerance <= 0.0 {
        return Err(SolverError::InvalidInput("tolerance must be positive"));
    }
    if cfg.max_iters == 0 {
        return Err(SolverError::InvalidInput("max_iters must be positive"));
    }
    if !scratch.can_fit_graph(graph) {
        return Err(SolverError::ScratchTooSmall);
    }

    let n = graph.num_states();
    let start = graph.start_state as usize;

    // 1. Compute maximal almost-surely-winning (ASW) `safe` set and an initial proper policy `pi_0`.
    compute_safe_region_and_initial_policy(graph, scratch);
    if !scratch.safe[start] {
        return Err(SolverError::GoalUnreachable);
    }

    // 2. Iterative Tarjan SCC over safe states (emits sink SCCs first = exact reverse topological order).
    let scc_count = compute_tarjan_sccs(graph, scratch);

    // 3. Evaluate proper initial policy `pi_0` to finite upper bound V^{pi_0} >= V*.
    //    Approaching V* monotonically from above prevents 0-cost improper loop traps.
    for s in 0..n {
        scratch.values[s] = if graph.is_goal[s] || scratch.safe[s] {
            0.0
        } else {
            f64::INFINITY
        };
    }

    let has_neg = graph_has_negative_step_cost(graph, lambda_time);
    evaluate_initial_policy(graph, lambda_time, cfg, scc_count, has_neg, scratch)?;

    // 4. Reverse-topological Gauss-Seidel Bellman optimality sweeps over each SCC.
    let mut total_iters = 0u32;
    for scc_idx in 0..scc_count {
        let scc_start = scratch.scc_offsets[scc_idx] as usize;
        let scc_end = scratch.scc_offsets[scc_idx + 1] as usize;
        let iters = solve_scc(
            graph,
            lambda_time,
            cfg,
            scc_start,
            scc_end,
            has_neg,
            scratch,
        )?;
        total_iters = total_iters.saturating_add(iters);
    }

    // 5. Final exact proper-policy reachability verification from `start_state` (R subseteq B).
    if !is_policy_proper_from_start(graph, scratch) {
        if has_negative_cycle_on_trap(graph, lambda_time, scratch) {
            return Err(SolverError::UnboundedSalvageCycle);
        }
        return Err(SolverError::ImproperPolicy);
    }

    let expected_cost = scratch.values[start];
    if !expected_cost.is_finite() {
        return Err(SolverError::GoalUnreachable);
    }

    Ok(SspSolution {
        expected_cost,
        iterations: total_iters,
        scc_count: scc_count as u32,
    })
}

/// Validates that `policy` has valid action indices owned by each state and valid salvage flags.
pub(crate) fn validate_policy(graph: &CraftGraph, policy: &[u32]) -> Result<(), SolverError> {
    let n = graph.num_states();
    if policy.len() < n {
        return Err(SolverError::InvalidInput(
            "policy slice shorter than num_states",
        ));
    }
    for (s, &act) in policy.iter().take(n).enumerate() {
        if graph.is_goal[s] || act == ACTION_NONE {
            continue;
        }
        if act == ACTION_SALVAGE {
            if !graph.salvage_value[s].is_finite() {
                return Err(SolverError::InvalidInput(
                    "policy selects ACTION_SALVAGE on state with NO_SALVAGE",
                ));
            }
            continue;
        }
        let (a_start, a_end) = graph.state_action_range(s);
        if act < a_start || act >= a_end {
            return Err(SolverError::InvalidInput(
                "policy action index does not belong to state",
            ));
        }
    }
    Ok(())
}

fn graph_has_negative_step_cost(graph: &CraftGraph, lambda_time: f64) -> bool {
    for a in &graph.actions {
        if graph.action_cost(a) + lambda_time < 0.0 {
            return true;
        }
    }
    for &sv in &graph.salvage_value {
        if sv.is_finite() && (-sv + lambda_time) < 0.0 {
            return true;
        }
    }
    false
}

/// Iterative Tarjan SCC decomposition of a FIXED policy `policy` restricted to `subset_nodes`
/// (with `policy_desec_offsets`/`policy_desec_probs` pre-cached). Emits policy-SCCs into
/// `scratch.policy_scc_nodes` / `scratch.policy_scc_offsets` in reverse topological order
/// (sink SCCs first). Zero recursion, zero heap allocations.
#[allow(clippy::too_many_lines)]
pub(crate) fn compute_policy_sccs(
    graph: &CraftGraph,
    subset_nodes: &[u32],
    policy: &[u32],
    rank_vals: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
) -> usize {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    scratch.can_hit_goal[..n].fill(false);
    for &u_u32 in subset_nodes {
        let u = u_u32 as usize;
        scratch.can_hit_goal[u] = true;
        scratch.tarjan_index[u] = u32::MAX;
        scratch.tarjan_on_stack[u] = false;
    }

    let mut next_index = 0u32;
    let mut stack_len = 0usize;
    let mut out_len = 0usize;
    let mut scc_count = 0usize;
    scratch.policy_scc_offsets[0] = 0;

    for &root_u32 in subset_nodes {
        let root = root_u32 as usize;
        if scratch.tarjan_index[root] != u32::MAX {
            continue;
        }
        scratch.tarjan_index[root] = next_index;
        scratch.tarjan_lowlink[root] = next_index;
        next_index += 1;
        scratch.tarjan_stack[stack_len] = root as u32;
        stack_len += 1;
        scratch.tarjan_on_stack[root] = true;

        scratch.tarjan_frames[0] = TarjanFrame {
            node: root as u32,
            action_idx: policy[root],
            outcome_idx: 0,
            salvage_done: false,
        };
        let mut frame_len = 1usize;

        while frame_len > 0 {
            let top = frame_len - 1;
            let u = scratch.tarjan_frames[top].node as usize;
            let next_w = next_policy_tarjan_neighbor(
                graph,
                u,
                start,
                &scratch.can_hit_goal,
                rank_vals,
                tie_ranks,
                &scratch.policy_desec_offsets,
                &scratch.policy_desec_probs,
                &mut scratch.desecration,
                &mut scratch.tarjan_frames[top],
            );

            if let Some(w) = next_w {
                if scratch.tarjan_index[w] == u32::MAX {
                    scratch.tarjan_index[w] = next_index;
                    scratch.tarjan_lowlink[w] = next_index;
                    next_index += 1;
                    scratch.tarjan_stack[stack_len] = w as u32;
                    stack_len += 1;
                    scratch.tarjan_on_stack[w] = true;
                    scratch.tarjan_frames[frame_len] = TarjanFrame {
                        node: w as u32,
                        action_idx: policy[w],
                        outcome_idx: 0,
                        salvage_done: false,
                    };
                    frame_len += 1;
                } else if scratch.tarjan_on_stack[w] {
                    let idx_w = scratch.tarjan_index[w];
                    if idx_w < scratch.tarjan_lowlink[u] {
                        scratch.tarjan_lowlink[u] = idx_w;
                    }
                }
            } else {
                frame_len -= 1;
                if frame_len > 0 {
                    let parent = scratch.tarjan_frames[frame_len - 1].node as usize;
                    let low_u = scratch.tarjan_lowlink[u];
                    if low_u < scratch.tarjan_lowlink[parent] {
                        scratch.tarjan_lowlink[parent] = low_u;
                    }
                }
                if scratch.tarjan_lowlink[u] == scratch.tarjan_index[u] {
                    loop {
                        stack_len -= 1;
                        let v = scratch.tarjan_stack[stack_len] as usize;
                        scratch.tarjan_on_stack[v] = false;
                        scratch.policy_scc_nodes[out_len] = v as u32;
                        out_len += 1;
                        if v == u {
                            break;
                        }
                    }
                    scc_count += 1;
                    scratch.policy_scc_offsets[scc_count] = out_len as u32;
                }
            }
        }
    }

    scc_count
}

#[allow(clippy::too_many_arguments)]
fn next_policy_tarjan_neighbor(
    graph: &CraftGraph,
    u: usize,
    start: usize,
    allowed: &[bool],
    rank_vals: &[f64],
    tie_ranks: Option<&[u32]>,
    desec_offsets: &[u32],
    desec_probs: &[f64],
    desecration: &mut DesecrationScratch,
    frame: &mut TarjanFrame,
) -> Option<usize> {
    if graph.is_goal[u] {
        return None;
    }
    let act = frame.action_idx;
    if act == ACTION_NONE {
        return None;
    }
    if act == ACTION_SALVAGE {
        if !frame.salvage_done {
            frame.salvage_done = true;
            if allowed[start] {
                return Some(start);
            }
        }
        return None;
    }
    let action = &graph.actions[act as usize];
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            while (frame.outcome_idx as usize) < outcomes.len() {
                let idx = frame.outcome_idx as usize;
                frame.outcome_idx += 1;
                let o = &outcomes[idx];
                let w = o.next_state as usize;
                if o.weight > 0.0 && allowed[w] {
                    return Some(w);
                }
            }
            None
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            let off = desec_offsets[u];
            let probs: &[f64] = if off == u32::MAX {
                desecration_action_probs_ranked(
                    action.kind,
                    outcomes,
                    rank_vals,
                    tie_ranks,
                    false,
                    desecration,
                );
                desecration.probs(outcomes.len())
            } else {
                let start_i = off as usize;
                &desec_probs[start_i..start_i + outcomes.len()]
            };
            while (frame.outcome_idx as usize) < outcomes.len() {
                let idx = frame.outcome_idx as usize;
                frame.outcome_idx += 1;
                let w = outcomes[idx].next_state as usize;
                if probs[idx] > 0.0 && allowed[w] {
                    return Some(w);
                }
            }
            None
        }
    }
}

/// Outcome of fast fixed-policy evaluation on an outer SCC (`evaluate_policy_fast`).
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum PolicyEvalOutcome {
    /// Every policy-SCC is proper and solved to tolerance.
    Solved,
    /// A closed irreducible sink policy-SCC was certified strictly negative-cost.
    ClosedNegativeCycle,
    /// Policy had an uncertified/zero-cost closed trap or numerical evaluation fell short;
    /// caller should roll back to the last accepted proper policy and fall back to VI.
    Fallback,
}

/// Selects the highest-in-degree non-goal state inside `policy_scc_nodes[ps_start..ps_end]`,
/// reading frozen `DesecrationChoose3` rankings from `scratch.prev_values`.
fn select_policy_hub(
    graph: &CraftGraph,
    ps_start: usize,
    ps_end: usize,
    scratch: &mut SolverScratch,
) -> Option<usize> {
    let n = graph.num_states();
    scratch.reachable[..n].fill(false);
    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        scratch.reachable[u] = true;
        scratch.tarjan_lowlink[u] = 0;
    }

    let policy_buf = core::mem::take(&mut scratch.policy);
    let prev_buf = core::mem::take(&mut scratch.prev_values);
    let dist_buf = core::mem::take(&mut scratch.dist);

    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[u] {
            continue;
        }
        for_each_policy_successor(
            graph,
            u,
            &policy_buf,
            &prev_buf,
            Some(&dist_buf),
            &mut scratch.desecration,
            |v| {
                if v != u && scratch.reachable[v] {
                    scratch.tarjan_lowlink[v] = scratch.tarjan_lowlink[v].saturating_add(1);
                }
            },
        );
    }

    scratch.policy = policy_buf;
    scratch.prev_values = prev_buf;
    scratch.dist = dist_buf;

    let mut best_hub: Option<usize> = None;
    let mut best_deg = 0u32;
    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[u] {
            continue;
        }
        let deg = scratch.tarjan_lowlink[u];
        if deg > best_deg || (deg == best_deg && deg > 0 && best_hub.is_none_or(|b| u < b)) {
            best_deg = deg;
            best_hub = Some(u);
        }
    }
    best_hub
}

/// Precomputes `DesecrationChoose3` winner probabilities ONCE for the current fixed policy
/// into `scratch.policy_desec_probs` (0 heap allocations). Falls back per-state if scratch
/// capacity was allocated for a smaller graph.
#[allow(clippy::too_many_arguments)]
pub(crate) fn cache_policy_desec_probs(
    graph: &CraftGraph,
    states: &[u32],
    policy: &[u32],
    rank_vals: &[f64],
    tie_ranks: Option<&[u32]>,
    offsets: &mut [u32],
    probs_buf: &mut [f64],
    desecration: &mut DesecrationScratch,
) {
    cache_policy_desec_probs_with_theta(
        graph,
        states,
        policy,
        rank_vals,
        tie_ranks,
        None,
        offsets,
        probs_buf,
        desecration,
    );
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn cache_policy_desec_probs_with_theta(
    graph: &CraftGraph,
    states: &[u32],
    policy: &[u32],
    rank_vals: &[f64],
    tie_ranks: Option<&[u32]>,
    entropic_theta: Option<f64>,
    offsets: &mut [u32],
    probs_buf: &mut [f64],
    desecration: &mut DesecrationScratch,
) {
    let mut cursor = 0usize;
    for &u_u32 in states {
        let s = u_u32 as usize;
        offsets[s] = u32::MAX;
        if graph.is_goal[s] {
            continue;
        }
        let act = policy[s];
        if act == ACTION_NONE || act == ACTION_SALVAGE {
            continue;
        }
        let action = &graph.actions[act as usize];
        if !action.kind.is_desecration() {
            continue;
        }
        let outcomes = graph.action_outcomes(action);
        let len = outcomes.len();
        if cursor.saturating_add(len) > probs_buf.len() {
            continue;
        }
        if action.kind.is_desecration_echo()
            && let Some(theta) = entropic_theta
            && theta > 0.0
        {
            desecration_action_entropic_probs_ranked(
                action.kind,
                outcomes,
                rank_vals,
                tie_ranks,
                theta,
                desecration,
            );
        } else {
            desecration_action_probs_ranked(
                action.kind,
                outcomes,
                rank_vals,
                tie_ranks,
                false,
                desecration,
            );
        }
        probs_buf[cursor..cursor + len].copy_from_slice(desecration.probs(len));
        offsets[s] = cursor as u32;
        cursor += len;
    }
}

/// Evaluates the fixed policy `scratch.policy` on `scc_start..scc_end` in closed form via
/// exact renewal hub elimination (`V[h] = A_h / P_exit_h`, `V[s] = A[s] + B_h[s] * V[h]`),
/// eliminating slow `(1 - p)` restart-loop convergence even for `p = 1e-18`. Zero heap allocs.
///
/// Returns `true` iff the hub-cut system converged with almost-sure boundary absorption;
/// returns `false` if a non-hub sub-cycle prevents fast convergence (caller falls back to BiCGSTAB/VI).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn evaluate_policy_hub_cut(
    graph: &CraftGraph,
    lambda_time: f64,
    custom_step_costs: Option<&[f64]>,
    ps_start: usize,
    ps_end: usize,
    hub: usize,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    // `scratch.reachable[u]` marks membership in this policy-SCC.
    scratch.reachable[..n].fill(false);
    for pos in ps_start..ps_end {
        scratch.reachable[scratch.policy_scc_nodes[pos] as usize] = true;
    }

    // `residual` = A[s] (cost until boundary), `next_residual` = P_exit[s] (prob of exiting SCC),
    // `visits` = B_hub[s] (prob of hitting hub before exiting SCC).
    for s in 0..n {
        if scratch.reachable[s] {
            scratch.residual[s] = 0.0;
            scratch.next_residual[s] = if graph.is_goal[s] { 1.0 } else { 0.0 };
            scratch.visits[s] = if s == hub { 1.0 } else { 0.0 };
        } else {
            scratch.residual[s] = scratch.values[s];
            scratch.next_residual[s] = 1.0;
            scratch.visits[s] = 0.0;
        }
    }

    // Sweep non-hub states in the policy-SCC until `(A, P_exit, B_hub)` converge.
    // Single-hub DAGs converge in ~5-15 sweeps; cap at 64 so multi-hub policy-SCCs switch
    // immediately to cached BiCGSTAB.
    let mut cut_converged = false;
    for _ in 0..64u32 {
        let mut max_cost_diff = 0.0f64;
        let mut max_exit_diff = 0.0f64;
        let mut max_hub_diff = 0.0f64;
        let mut peak_cost = 1.0f64;
        let mut peak_exit = 0.0f64;

        for pos in ps_start..ps_end {
            let s = scratch.policy_scc_nodes[pos] as usize;
            if s == hub || graph.is_goal[s] {
                continue;
            }
            let act = scratch.policy[s];
            let (a_new, p_new, b_new) = if act == ACTION_SALVAGE {
                if start == s {
                    return false;
                }
                let c = custom_step_costs
                    .map_or_else(|| -graph.salvage_value[s] + lambda_time, |sc| sc[s]);
                (
                    c + scratch.residual[start],
                    scratch.next_residual[start],
                    scratch.visits[start],
                )
            } else if act == ACTION_NONE {
                return false;
            } else {
                let action = &graph.actions[act as usize];
                let step_cost = custom_step_costs
                    .map_or_else(|| graph.action_cost(action) + lambda_time, |sc| sc[s]);
                let outcomes = graph.action_outcomes(action);
                match action.kind {
                    ActionKind::Stochastic => {
                        let mut self_w = 0.0f64;
                        let mut exit_w = 0.0f64;
                        let mut sum_a = 0.0f64;
                        let mut sum_p = 0.0f64;
                        let mut sum_b = 0.0f64;
                        for o in outcomes {
                            if o.weight > 0.0 {
                                let next = o.next_state as usize;
                                if next == s {
                                    self_w += o.weight;
                                } else {
                                    let a_n = scratch.residual[next];
                                    if !a_n.is_finite() {
                                        return false;
                                    }
                                    exit_w += o.weight;
                                    sum_a += o.weight * a_n;
                                    sum_p += o.weight * scratch.next_residual[next];
                                    sum_b += o.weight * scratch.visits[next];
                                }
                            }
                        }
                        if exit_w <= 0.0 {
                            return false;
                        }
                        (
                            step_cost * (1.0 + self_w / exit_w) + sum_a / exit_w,
                            sum_p / exit_w,
                            sum_b / exit_w,
                        )
                    }
                    ActionKind::DesecrationChoose3
                    | ActionKind::DesecrationChoose3Echo
                    | ActionKind::DesecrationChoose3Lich { .. }
                    | ActionKind::DesecrationChoose3LichEcho { .. } => {
                        let off = scratch.policy_desec_offsets[s];
                        let probs: &[f64] = if off == u32::MAX {
                            desecration_action_probs_ranked(
                                action.kind,
                                outcomes,
                                &scratch.prev_values,
                                Some(&scratch.dist),
                                false,
                                &mut scratch.desecration,
                            );
                            scratch.desecration.probs(outcomes.len())
                        } else {
                            let start_i = off as usize;
                            &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                        };
                        let mut self_p = 0.0f64;
                        let mut exit_p = 0.0f64;
                        let mut sum_a = 0.0f64;
                        let mut sum_p = 0.0f64;
                        let mut sum_b = 0.0f64;
                        for (idx, o) in outcomes.iter().enumerate() {
                            let pr = probs[idx];
                            if pr > 0.0 {
                                let next = o.next_state as usize;
                                if next == s {
                                    self_p += pr;
                                } else {
                                    let a_n = scratch.residual[next];
                                    if !a_n.is_finite() {
                                        return false;
                                    }
                                    exit_p += pr;
                                    sum_a += pr * a_n;
                                    sum_p += pr * scratch.next_residual[next];
                                    sum_b += pr * scratch.visits[next];
                                }
                            }
                        }
                        if exit_p <= 0.0 {
                            return false;
                        }
                        (
                            step_cost * (1.0 + self_p / exit_p) + sum_a / exit_p,
                            sum_p / exit_p,
                            sum_b / exit_p,
                        )
                    }
                }
            };

            if !a_new.is_finite() || !p_new.is_finite() || !b_new.is_finite() {
                return false;
            }
            let cost_diff = (a_new - scratch.residual[s]).abs();
            let exit_diff = (p_new - scratch.next_residual[s]).abs();
            let hub_diff = (b_new - scratch.visits[s]).abs();
            if cost_diff > max_cost_diff {
                max_cost_diff = cost_diff;
            }
            if exit_diff > max_exit_diff {
                max_exit_diff = exit_diff;
            }
            if hub_diff > max_hub_diff {
                max_hub_diff = hub_diff;
            }
            if a_new.abs() > peak_cost {
                peak_cost = a_new.abs();
            }
            if p_new > peak_exit {
                peak_exit = p_new;
            }
            scratch.residual[s] = a_new;
            scratch.next_residual[s] = p_new;
            scratch.visits[s] = b_new;
        }

        if max_cost_diff <= 1e-12 * peak_cost
            && max_exit_diff <= 1e-13 * peak_exit.max(1e-300)
            && max_hub_diff <= 1e-13
        {
            cut_converged = true;
            break;
        }
    }
    if !cut_converged {
        return false;
    }

    // Evaluate one step from `hub` (treating direct `hub -> hub` via `B_hub[hub] = 1.0`).
    let hub_act = scratch.policy[hub];
    let (a_hub, p_exit_hub, b_hub) = if hub_act == ACTION_SALVAGE {
        if start == hub {
            return false;
        }
        let c =
            custom_step_costs.map_or_else(|| -graph.salvage_value[hub] + lambda_time, |sc| sc[hub]);
        (
            c + scratch.residual[start],
            scratch.next_residual[start],
            scratch.visits[start],
        )
    } else if hub_act == ACTION_NONE {
        return false;
    } else {
        let action = &graph.actions[hub_act as usize];
        let step_cost =
            custom_step_costs.map_or_else(|| graph.action_cost(action) + lambda_time, |sc| sc[hub]);
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                let mut sum_w = 0.0f64;
                let mut sum_a = 0.0f64;
                let mut sum_p = 0.0f64;
                let mut sum_b = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        let a_n = scratch.residual[next];
                        if !a_n.is_finite() {
                            return false;
                        }
                        sum_w += o.weight;
                        sum_a += o.weight * a_n;
                        sum_p += o.weight * scratch.next_residual[next];
                        sum_b += o.weight * scratch.visits[next];
                    }
                }
                if sum_w <= 0.0 {
                    return false;
                }
                (step_cost + sum_a / sum_w, sum_p / sum_w, sum_b / sum_w)
            }
            ActionKind::DesecrationChoose3
            | ActionKind::DesecrationChoose3Echo
            | ActionKind::DesecrationChoose3Lich { .. }
            | ActionKind::DesecrationChoose3LichEcho { .. } => {
                let off = scratch.policy_desec_offsets[hub];
                let probs: &[f64] = if off == u32::MAX {
                    desecration_action_probs_ranked(
                        action.kind,
                        outcomes,
                        &scratch.prev_values,
                        Some(&scratch.dist),
                        false,
                        &mut scratch.desecration,
                    );
                    scratch.desecration.probs(outcomes.len())
                } else {
                    let start_i = off as usize;
                    &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                };
                let mut sum_a = 0.0f64;
                let mut sum_p = 0.0f64;
                let mut sum_b = 0.0f64;
                for (idx, o) in outcomes.iter().enumerate() {
                    let pr = probs[idx];
                    if pr > 0.0 {
                        let next = o.next_state as usize;
                        let a_n = scratch.residual[next];
                        if !a_n.is_finite() {
                            return false;
                        }
                        sum_a += pr * a_n;
                        sum_p += pr * scratch.next_residual[next];
                        sum_b += pr * scratch.visits[next];
                    }
                }
                (step_cost + sum_a, sum_p, sum_b)
            }
        }
    };

    if p_exit_hub <= 0.0
        || !p_exit_hub.is_finite()
        || !a_hub.is_finite()
        || (p_exit_hub + b_hub - 1.0).abs() > 1e-8
    {
        return false;
    }

    // Verify almost-sure absorption into `{outside_SCC, hub}` for every policy-SCC state.
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if s == hub || graph.is_goal[s] {
            continue;
        }
        if (scratch.next_residual[s] + scratch.visits[s] - 1.0).abs() > 1e-8 {
            return false;
        }
    }

    let v_hub = a_hub / p_exit_hub;
    if !v_hub.is_finite() {
        return false;
    }
    scratch.values[hub] = v_hub;
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if s == hub || graph.is_goal[s] {
            continue;
        }
        let v_s = scratch.residual[s] + scratch.visits[s] * v_hub;
        if !v_s.is_finite() {
            return false;
        }
        scratch.values[s] = v_s;
    }

    true
}

/// Applies the self-loop-eliminated policy operator `y = (I - P_pi) x` on `scc_start..scc_end`
/// (with `rank_vals` frozen for `DesecrationChoose3`), storing output in `out_y`.
#[allow(clippy::too_many_arguments)]
fn apply_policy_operator(
    graph: &CraftGraph,
    scc_nodes: &[u32],
    in_scc: &[bool],
    policy: &[u32],
    rank_vals: &[f64],
    dist: &[u32],
    desec_offsets: &[u32],
    desec_probs: &[f64],
    x: &[f64],
    out_y: &mut [f64],
    desecration: &mut DesecrationScratch,
) -> bool {
    let start = graph.start_state as usize;
    for &u_u32 in scc_nodes {
        let s = u_u32 as usize;
        if graph.is_goal[s] {
            out_y[s] = x[s];
            continue;
        }
        let act = policy[s];
        if act == ACTION_SALVAGE {
            if start == s {
                return false;
            }
            out_y[s] = if in_scc[start] { x[s] - x[start] } else { x[s] };
            continue;
        }
        if act == ACTION_NONE {
            return false;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                let mut exit_w = 0.0f64;
                let mut sum_in = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        if next != s {
                            exit_w += o.weight;
                            if in_scc[next] {
                                sum_in += o.weight * x[next];
                            }
                        }
                    }
                }
                if exit_w <= 0.0 {
                    return false;
                }
                out_y[s] = x[s] - sum_in / exit_w;
            }
            ActionKind::DesecrationChoose3
            | ActionKind::DesecrationChoose3Echo
            | ActionKind::DesecrationChoose3Lich { .. }
            | ActionKind::DesecrationChoose3LichEcho { .. } => {
                let off = desec_offsets[s];
                let probs: &[f64] = if off == u32::MAX {
                    desecration_action_probs_ranked(
                        action.kind,
                        outcomes,
                        rank_vals,
                        Some(dist),
                        false,
                        desecration,
                    );
                    desecration.probs(outcomes.len())
                } else {
                    let start_i = off as usize;
                    &desec_probs[start_i..start_i + outcomes.len()]
                };
                let mut exit_p = 0.0f64;
                let mut sum_in = 0.0f64;
                for (idx, o) in outcomes.iter().enumerate() {
                    let pr = probs[idx];
                    if pr > 0.0 {
                        let next = o.next_state as usize;
                        if next != s {
                            exit_p += pr;
                            if in_scc[next] {
                                sum_in += pr * x[next];
                            }
                        }
                    }
                }
                if exit_p <= 0.0 {
                    return false;
                }
                out_y[s] = x[s] - sum_in / exit_p;
            }
        }
    }
    true
}

/// Solves `(I - P_pi) v = c` on `ps_start..ps_end` via zero-allocation `BiCGSTAB` for
/// proper multi-hub / multi-cycle policies (both non-negative and signed-cost graphs).
/// Reads frozen `DesecrationChoose3` rankings from `scratch.prev_values` and strictly
/// verifies the true Bellman residual after solving.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn evaluate_policy_bicgstab(
    graph: &CraftGraph,
    lambda_time: f64,
    custom_step_costs: Option<&[f64]>,
    ps_start: usize,
    ps_end: usize,
    allow_negative: bool,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    scratch.reachable[..n].fill(false);
    for pos in ps_start..ps_end {
        scratch.reachable[scratch.policy_scc_nodes[pos] as usize] = true;
    }

    // Build RHS `bicg_rhs[s]` = effective step cost + boundary values outside policy-SCC.
    // Track actual `b_inf = max_s |rhs[s]|` without an artificial `1.0` floor so tiny step
    // costs (e.g. `1e-13`) can never accept a bogus zero solution.
    let mut b_inf = 0.0f64;
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[s] {
            scratch.bicg_rhs[s] = 0.0;
            scratch.bicg_x[s] = 0.0;
            continue;
        }
        let act = scratch.policy[s];
        let rhs = if act == ACTION_SALVAGE {
            if start == s {
                return false;
            }
            let c =
                custom_step_costs.map_or_else(|| -graph.salvage_value[s] + lambda_time, |sc| sc[s]);
            if scratch.reachable[start] {
                c
            } else {
                c + scratch.values[start]
            }
        } else if act == ACTION_NONE {
            return false;
        } else {
            let action = &graph.actions[act as usize];
            let step_cost = custom_step_costs
                .map_or_else(|| graph.action_cost(action) + lambda_time, |sc| sc[s]);
            let outcomes = graph.action_outcomes(action);
            match action.kind {
                ActionKind::Stochastic => {
                    let mut self_w = 0.0f64;
                    let mut exit_w = 0.0f64;
                    let mut out_val = 0.0f64;
                    for o in outcomes {
                        if o.weight > 0.0 {
                            let next = o.next_state as usize;
                            if next == s {
                                self_w += o.weight;
                            } else {
                                exit_w += o.weight;
                                if !scratch.reachable[next] {
                                    let vn = scratch.values[next];
                                    if !vn.is_finite() {
                                        return false;
                                    }
                                    out_val += o.weight * vn;
                                }
                            }
                        }
                    }
                    if exit_w <= 0.0 {
                        return false;
                    }
                    step_cost * (1.0 + self_w / exit_w) + out_val / exit_w
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    let off = scratch.policy_desec_offsets[s];
                    let probs: &[f64] = if off == u32::MAX {
                        desecration_action_probs_ranked(
                            action.kind,
                            outcomes,
                            &scratch.prev_values,
                            Some(&scratch.dist),
                            false,
                            &mut scratch.desecration,
                        );
                        scratch.desecration.probs(outcomes.len())
                    } else {
                        let start_i = off as usize;
                        &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                    };
                    let mut self_p = 0.0f64;
                    let mut exit_p = 0.0f64;
                    let mut out_val = 0.0f64;
                    for (idx, o) in outcomes.iter().enumerate() {
                        let pr = probs[idx];
                        if pr > 0.0 {
                            let next = o.next_state as usize;
                            if next == s {
                                self_p += pr;
                            } else {
                                exit_p += pr;
                                if !scratch.reachable[next] {
                                    let vn = scratch.values[next];
                                    if !vn.is_finite() {
                                        return false;
                                    }
                                    out_val += pr * vn;
                                }
                            }
                        }
                    }
                    if exit_p <= 0.0 {
                        return false;
                    }
                    step_cost * (1.0 + self_p / exit_p) + out_val / exit_p
                }
            }
        };
        if !rhs.is_finite() {
            return false;
        }
        scratch.bicg_rhs[s] = rhs;
        scratch.bicg_x[s] = if scratch.values[s].is_finite() {
            scratch.values[s]
        } else {
            0.0
        };
        if rhs.abs() > b_inf {
            b_inf = rhs.abs();
        }
    }

    let scc_slice = &scratch.policy_scc_nodes[ps_start..ps_end];
    let rank_vals: &[f64] = &scratch.prev_values;

    // BiCGSTAB with up to 6 restarts: warm start -> iterative-refinement polish on true residual
    // -> cold start (escapes huge stale previous-policy warm starts) -> deterministic perturbed
    // shadow vector (breaks symmetric orthogonal breakdowns).
    let mut solved = false;
    let mut last_hit_recursive_tol = false;
    for restart in 0..6u8 {
        if (restart == 2 || restart == 4) && !last_hit_recursive_tol {
            for &u_u32 in scc_slice {
                scratch.bicg_x[u_u32 as usize] = 0.0;
            }
        }
        last_hit_recursive_tol = false;
        if !apply_policy_operator(
            graph,
            scc_slice,
            &scratch.reachable,
            &scratch.policy,
            rank_vals,
            &scratch.dist,
            &scratch.policy_desec_offsets,
            &scratch.policy_desec_probs,
            &scratch.bicg_x,
            &mut scratch.bicg_v,
            &mut scratch.desecration,
        ) {
            return false;
        }
        let mut max_r = 0.0f64;
        let mut init_ok = true;
        let use_perturbed_r0 = restart == 3 || restart == 4;
        for (idx, &u_u32) in scc_slice.iter().enumerate() {
            let s = u_u32 as usize;
            let r = scratch.bicg_rhs[s] - scratch.bicg_v[s];
            scratch.residual[s] = r;
            scratch.bicg_r0[s] = if use_perturbed_r0 {
                r * (1.0 + 0.125 * ((idx & 7) as f64))
            } else {
                r
            };
            scratch.bicg_p[s] = 0.0;
            scratch.bicg_v[s] = 0.0;
            let tol_s = (1e-11 * b_inf).max(16.0 * f64::EPSILON * scratch.bicg_x[s].abs());
            if r.abs() > tol_s || (b_inf > 0.0 && r.abs() > 1e-4 * b_inf) {
                init_ok = false;
            }
            if r.abs() > max_r {
                max_r = r.abs();
            }
        }
        let mut inner_converged = init_ok || (b_inf == 0.0 && max_r == 0.0);

        let mut rho_prev = 1.0f64;
        let mut alpha = 1.0f64;
        let mut omega = 1.0f64;

        if !inner_converged {
            for _iter in 0..400u32 {
                let mut rho = 0.0f64;
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    rho += scratch.bicg_r0[s] * scratch.residual[s];
                }
                if !rho.is_finite() || rho.abs() <= 1e-300 {
                    break;
                }
                let beta = (rho / rho_prev) * (alpha / omega);
                if !beta.is_finite() {
                    break;
                }
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    scratch.bicg_p[s] = scratch.residual[s]
                        + beta * (scratch.bicg_p[s] - omega * scratch.bicg_v[s]);
                }

                if !apply_policy_operator(
                    graph,
                    scc_slice,
                    &scratch.reachable,
                    &scratch.policy,
                    rank_vals,
                    &scratch.dist,
                    &scratch.policy_desec_offsets,
                    &scratch.policy_desec_probs,
                    &scratch.bicg_p,
                    &mut scratch.bicg_v,
                    &mut scratch.desecration,
                ) {
                    return false;
                }

                let mut denom = 0.0f64;
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    denom += scratch.bicg_r0[s] * scratch.bicg_v[s];
                }
                if !denom.is_finite() || denom.abs() <= 1e-300 {
                    break;
                }
                alpha = rho / denom;
                if !alpha.is_finite() {
                    break;
                }

                let mut half_ok = true;
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    let sv = scratch.residual[s] - alpha * scratch.bicg_v[s];
                    scratch.next_residual[s] = sv;
                    let cand_x = (scratch.bicg_x[s] + alpha * scratch.bicg_p[s]).abs();
                    let tol_s = (1e-11 * b_inf).max(16.0 * f64::EPSILON * cand_x);
                    if sv.abs() > tol_s || (b_inf > 0.0 && sv.abs() > 1e-4 * b_inf) {
                        half_ok = false;
                    }
                }
                if half_ok {
                    for &u_u32 in scc_slice {
                        let s = u_u32 as usize;
                        scratch.bicg_x[s] += alpha * scratch.bicg_p[s];
                    }
                    inner_converged = true;
                    break;
                }

                if !apply_policy_operator(
                    graph,
                    scc_slice,
                    &scratch.reachable,
                    &scratch.policy,
                    rank_vals,
                    &scratch.dist,
                    &scratch.policy_desec_offsets,
                    &scratch.policy_desec_probs,
                    &scratch.next_residual,
                    &mut scratch.bicg_t,
                    &mut scratch.desecration,
                ) {
                    return false;
                }

                let mut tt = 0.0f64;
                let mut ts = 0.0f64;
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    let tv = scratch.bicg_t[s];
                    tt += tv * tv;
                    ts += tv * scratch.next_residual[s];
                }
                if !tt.is_finite() || tt <= 1e-300 {
                    break;
                }
                omega = ts / tt;
                if !omega.is_finite() || omega.abs() <= 1e-300 {
                    break;
                }

                let mut step_ok = true;
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    let new_x = scratch.bicg_x[s]
                        + alpha * scratch.bicg_p[s]
                        + omega * scratch.next_residual[s];
                    let new_r = scratch.next_residual[s] - omega * scratch.bicg_t[s];
                    scratch.bicg_x[s] = new_x;
                    scratch.residual[s] = new_r;
                    let tol_s = (1e-11 * b_inf).max(16.0 * f64::EPSILON * new_x.abs());
                    if new_r.abs() > tol_s || (b_inf > 0.0 && new_r.abs() > 1e-4 * b_inf) {
                        step_ok = false;
                    }
                }
                rho_prev = rho;

                // Backward-stable residual bound: step-cost scale `1e-11 * b_inf` plus IEEE-754
                // rounding floor `16 * eps * |x_s|` (capped at `1e-4 * b_inf` so transient spikes
                // never prematurely accept an unconverged iterate).
                if step_ok {
                    inner_converged = true;
                    break;
                }
            }
        }

        if !inner_converged {
            continue;
        }

        // Verify finite values (plus non-negativity when all step costs are non-negative)
        // and re-check the true Bellman residual INSIDE the restart loop so recursive-residual
        // drift triggers a warm iterative-refinement pass instead of aborting BiCGSTAB.
        let mut bounds_ok = true;
        for &u_u32 in scc_slice {
            let s = u_u32 as usize;
            let xv = scratch.bicg_x[s];
            if !xv.is_finite() || (!allow_negative && xv < -1e-6 * b_inf) {
                bounds_ok = false;
                break;
            }
            if !allow_negative && xv < 0.0 {
                scratch.bicg_x[s] = 0.0;
            }
        }
        if !bounds_ok {
            for &u_u32 in scc_slice {
                scratch.bicg_x[u_u32 as usize] = 0.0;
            }
            continue;
        }
        if !apply_policy_operator(
            graph,
            scc_slice,
            &scratch.reachable,
            &scratch.policy,
            rank_vals,
            &scratch.dist,
            &scratch.policy_desec_offsets,
            &scratch.policy_desec_probs,
            &scratch.bicg_x,
            &mut scratch.bicg_v,
            &mut scratch.desecration,
        ) {
            return false;
        }
        let mut true_ok = true;
        for &u_u32 in scc_slice {
            let s = u_u32 as usize;
            let resid = (scratch.bicg_rhs[s] - scratch.bicg_v[s]).abs();
            let tol_s = (1e-8 * b_inf).max(256.0 * f64::EPSILON * scratch.bicg_x[s].abs());
            if resid > tol_s || (b_inf > 0.0 && resid > 1e-3 * b_inf) {
                true_ok = false;
                break;
            }
        }
        if true_ok {
            solved = true;
            break;
        }
        last_hit_recursive_tol = true;
    }

    if !solved {
        return false;
    }

    for &u_u32 in scc_slice {
        let s = u_u32 as usize;
        scratch.values[s] = scratch.bicg_x[s];
    }
    true
}

/// Returns `true` iff at least one state in `policy_scc_nodes[ps_start..ps_end]` is `GOAL`
/// or has a positive-probability transition leaving `scratch.reachable` (using cached
/// `policy_desec_probs` / frozen `scratch.prev_values`).
fn policy_scc_has_exit(
    graph: &CraftGraph,
    ps_start: usize,
    ps_end: usize,
    scratch: &mut SolverScratch,
) -> bool {
    let start = graph.start_state as usize;
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[s] {
            return true;
        }
        let act = scratch.policy[s];
        if act == ACTION_NONE {
            continue;
        }
        if act == ACTION_SALVAGE {
            if !scratch.reachable[start] {
                return true;
            }
            continue;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                for o in outcomes {
                    if o.weight > 0.0 && !scratch.reachable[o.next_state as usize] {
                        return true;
                    }
                }
            }
            ActionKind::DesecrationChoose3
            | ActionKind::DesecrationChoose3Echo
            | ActionKind::DesecrationChoose3Lich { .. }
            | ActionKind::DesecrationChoose3LichEcho { .. } => {
                let off = scratch.policy_desec_offsets[s];
                let probs: &[f64] = if off == u32::MAX {
                    desecration_action_probs_ranked(
                        action.kind,
                        outcomes,
                        &scratch.prev_values,
                        Some(&scratch.dist),
                        false,
                        &mut scratch.desecration,
                    );
                    scratch.desecration.probs(outcomes.len())
                } else {
                    let start_i = off as usize;
                    &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                };
                for (idx, o) in outcomes.iter().enumerate() {
                    if probs[idx] > 0.0 && !scratch.reachable[o.next_state as usize] {
                        return true;
                    }
                }
            }
        }
    }
    false
}

#[inline]
fn neumaier_add(sum: &mut f64, comp: &mut f64, val: f64) {
    let t = *sum + val;
    if sum.abs() >= val.abs() {
        *comp += (*sum - t) + val;
    } else {
        *comp += (val - t) + *sum;
    }
    *sum = t;
}

/// Error-free transformation (`a + b == sum + err` exactly in IEEE-754 arithmetic when finite).
#[inline]
fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let s = a + b;
    let b_virt = s - a;
    let a_virt = s - b_virt;
    let b_round = b - b_virt;
    let a_round = a - a_virt;
    (s, a_round + b_round)
}

/// Rigorously certifies whether an irreducible closed sink policy-SCC `ps_start..ps_end`
/// (verified to have zero exiting transitions) has strictly negative expected cycle cost `mu^T c < 0`:
/// - For deterministic simple cycles (unique successor `v != u` at every node): uses Shewchuk's
///   exact zero-alloc `TwoSum` floating-point expansion inside `scratch.residual[..ps_len]` so
///   exact zero cycles (`-1e6 + 1e6`) never false-positive and tiny net-negative cycles
///   (`-1e-9 + 1e6 - 1e6`, `-5e-13`) are certified with ZERO rounding error.
/// - For stochastic closed sinks: eliminates self-loops analytically into the embedded chain
///   `P_emb` (`c_emb(u) = c_u * (1 + self_w / exit_w)`, preserving `sign(mu^T c) == sign(nu^T c_emb)`
///   even for `p = 1/65536` self-loops!) and iterates `r_{t+1} = midpoint(r_t, P_emb r_t)` using
///   Neumaier summation with a row-length-aware rounding error bound `err_t`.
#[allow(clippy::too_many_lines)]
fn is_closed_policy_scc_strictly_negative(
    graph: &CraftGraph,
    lambda_time: f64,
    ps_start: usize,
    ps_end: usize,
    scratch: &mut SolverScratch,
) -> bool {
    let ps_len = ps_end - ps_start;
    if ps_len == 0 {
        return false;
    }
    let start = graph.start_state as usize;

    // 1. Check whether the closed SCC is a deterministic simple cycle (unique successor `v != u`
    //    at every node). If so, sum step costs via exact Shewchuk `TwoSum` expansion (0 allocs).
    let mut is_det_cycle = true;
    let mut exp_len = 0usize;

    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[u] {
            return false;
        }
        let act = scratch.policy[u];
        if act == ACTION_NONE {
            return false;
        }
        let step_cost = if act == ACTION_SALVAGE {
            if start == u {
                is_det_cycle = false;
                break;
            }
            -graph.salvage_value[u] + lambda_time
        } else {
            let action = &graph.actions[act as usize];
            let outcomes = graph.action_outcomes(action);
            let mut distinct_succ: Option<usize> = None;
            let mut det_ok = true;
            match action.kind {
                ActionKind::Stochastic => {
                    for o in outcomes {
                        if o.weight > 0.0 {
                            let next = o.next_state as usize;
                            if next == u {
                                det_ok = false;
                                break;
                            }
                            if let Some(prev) = distinct_succ {
                                if prev != next {
                                    det_ok = false;
                                    break;
                                }
                            } else {
                                distinct_succ = Some(next);
                            }
                        }
                    }
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    let off = scratch.policy_desec_offsets[u];
                    let probs: &[f64] = if off == u32::MAX {
                        desecration_action_probs_ranked(
                            action.kind,
                            outcomes,
                            &scratch.prev_values,
                            Some(&scratch.dist),
                            false,
                            &mut scratch.desecration,
                        );
                        scratch.desecration.probs(outcomes.len())
                    } else {
                        let start_i = off as usize;
                        &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                    };
                    for (idx, o) in outcomes.iter().enumerate() {
                        if probs[idx] > 0.0 {
                            let next = o.next_state as usize;
                            if next == u {
                                det_ok = false;
                                break;
                            }
                            if let Some(prev) = distinct_succ {
                                if prev != next {
                                    det_ok = false;
                                    break;
                                }
                            } else {
                                distinct_succ = Some(next);
                            }
                        }
                    }
                }
            }
            if !det_ok || distinct_succ.is_none() {
                is_det_cycle = false;
                break;
            }
            graph.action_cost(action) + lambda_time
        };
        if !step_cost.is_finite() {
            return false;
        }
        // Shewchuk Grow-Expansion into `scratch.residual[0..exp_len]` (capacity `n >= ps_len`).
        let mut q = step_cost;
        let mut write = 0usize;
        for i in 0..exp_len {
            let (s, e) = two_sum(q, scratch.residual[i]);
            if !s.is_finite() {
                return false;
            }
            q = s;
            if e != 0.0 {
                scratch.residual[write] = e;
                write += 1;
            }
        }
        if q != 0.0 {
            scratch.residual[write] = q;
            write += 1;
        }
        exp_len = write;
    }

    if is_det_cycle {
        // Non-overlapping Shewchuk expansion: sign equals the most significant component.
        return exp_len > 0 && scratch.residual[exp_len - 1] < 0.0;
    }

    // 2. Stochastic closed sink: eliminate self-loops into the embedded chain `P_emb`
    //    (`c_emb(u) = c_u * (1 + self_w / exit_w)`), preserving `sign(mu^T c) == sign(nu^T c_emb)`
    //    while eliminating O(1/p) slow mixing caused by high-probability self-loops.
    let mut max_abs_c = 0.0f64;
    let mut max_row_len = 1usize;
    let mut init_max = f64::NEG_INFINITY;
    let mut init_min = f64::INFINITY;
    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[u] {
            return false;
        }
        let act = scratch.policy[u];
        if act == ACTION_NONE {
            return false;
        }
        let c_emb = if act == ACTION_SALVAGE {
            if start == u {
                return false;
            }
            -graph.salvage_value[u] + lambda_time
        } else {
            let action = &graph.actions[act as usize];
            let step_cost = graph.action_cost(action) + lambda_time;
            let outcomes = graph.action_outcomes(action);
            let mut row_len = 0usize;
            let mut self_sum = 0.0f64;
            let mut self_comp = 0.0f64;
            let mut exit_sum = 0.0f64;
            let mut exit_comp = 0.0f64;
            match action.kind {
                ActionKind::Stochastic => {
                    for o in outcomes {
                        if o.weight > 0.0 {
                            row_len += 1;
                            if o.next_state as usize == u {
                                neumaier_add(&mut self_sum, &mut self_comp, o.weight);
                            } else {
                                neumaier_add(&mut exit_sum, &mut exit_comp, o.weight);
                            }
                        }
                    }
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    let off = scratch.policy_desec_offsets[u];
                    let probs: &[f64] = if off == u32::MAX {
                        desecration_action_probs_ranked(
                            action.kind,
                            outcomes,
                            &scratch.prev_values,
                            Some(&scratch.dist),
                            false,
                            &mut scratch.desecration,
                        );
                        scratch.desecration.probs(outcomes.len())
                    } else {
                        let start_i = off as usize;
                        &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                    };
                    for (idx, o) in outcomes.iter().enumerate() {
                        let pr = probs[idx];
                        if pr > 0.0 {
                            row_len += 1;
                            if o.next_state as usize == u {
                                neumaier_add(&mut self_sum, &mut self_comp, pr);
                            } else {
                                neumaier_add(&mut exit_sum, &mut exit_comp, pr);
                            }
                        }
                    }
                }
            }
            let self_w = self_sum + self_comp;
            let exit_w = exit_sum + exit_comp;
            if exit_w <= 0.0 || !exit_w.is_finite() || !self_w.is_finite() {
                return false;
            }
            if row_len > max_row_len {
                max_row_len = row_len;
            }
            step_cost * (1.0 + self_w / exit_w)
        };
        if !c_emb.is_finite() {
            return false;
        }
        scratch.residual[u] = c_emb;
        scratch.bicg_rhs[u] = c_emb;
        if c_emb.abs() > max_abs_c {
            max_abs_c = c_emb.abs();
        }
        if c_emb > init_max {
            init_max = c_emb;
        }
        if c_emb < init_min {
            init_min = c_emb;
        }
    }

    let per_step_err = (4.0 + 2.0 * (max_row_len as f64)) * f64::EPSILON * max_abs_c;
    if init_max < -per_step_err {
        return true;
    }
    if init_min > per_step_err {
        return false;
    }

    for step in 1..=256u32 {
        let mut max_r = f64::NEG_INFINITY;
        let mut min_r = f64::INFINITY;
        for pos in ps_start..ps_end {
            let u = scratch.policy_scc_nodes[pos] as usize;
            let act = scratch.policy[u];
            let p_r = if act == ACTION_SALVAGE {
                scratch.residual[start]
            } else {
                let action = &graph.actions[act as usize];
                let outcomes = graph.action_outcomes(action);
                match action.kind {
                    ActionKind::Stochastic => {
                        let mut exit_sum = 0.0f64;
                        let mut exit_comp = 0.0f64;
                        let mut acc_sum = 0.0f64;
                        let mut acc_comp = 0.0f64;
                        for o in outcomes {
                            let next = o.next_state as usize;
                            if o.weight > 0.0 && next != u {
                                neumaier_add(&mut exit_sum, &mut exit_comp, o.weight);
                                neumaier_add(
                                    &mut acc_sum,
                                    &mut acc_comp,
                                    o.weight * scratch.residual[next],
                                );
                            }
                        }
                        let exit_w = exit_sum + exit_comp;
                        if exit_w <= 0.0 {
                            return false;
                        }
                        (acc_sum + acc_comp) / exit_w
                    }
                    ActionKind::DesecrationChoose3
                    | ActionKind::DesecrationChoose3Echo
                    | ActionKind::DesecrationChoose3Lich { .. }
                    | ActionKind::DesecrationChoose3LichEcho { .. } => {
                        let off = scratch.policy_desec_offsets[u];
                        let probs: &[f64] = if off == u32::MAX {
                            desecration_action_probs_ranked(
                                action.kind,
                                outcomes,
                                &scratch.prev_values,
                                Some(&scratch.dist),
                                false,
                                &mut scratch.desecration,
                            );
                            scratch.desecration.probs(outcomes.len())
                        } else {
                            let start_i = off as usize;
                            &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                        };
                        let mut exit_sum = 0.0f64;
                        let mut exit_comp = 0.0f64;
                        let mut acc_sum = 0.0f64;
                        let mut acc_comp = 0.0f64;
                        for (idx, o) in outcomes.iter().enumerate() {
                            let pr = probs[idx];
                            let next = o.next_state as usize;
                            if pr > 0.0 && next != u {
                                neumaier_add(&mut exit_sum, &mut exit_comp, pr);
                                neumaier_add(
                                    &mut acc_sum,
                                    &mut acc_comp,
                                    pr * scratch.residual[next],
                                );
                            }
                        }
                        let exit_p = exit_sum + exit_comp;
                        if exit_p <= 0.0 {
                            return false;
                        }
                        (acc_sum + acc_comp) / exit_p
                    }
                }
            };
            let next_r = f64::midpoint(scratch.residual[u], p_r);
            if !next_r.is_finite() {
                return false;
            }
            scratch.next_residual[u] = next_r;
            if next_r > max_r {
                max_r = next_r;
            }
            if next_r < min_r {
                min_r = next_r;
            }
        }
        for pos in ps_start..ps_end {
            let u = scratch.policy_scc_nodes[pos] as usize;
            scratch.residual[u] = scratch.next_residual[u];
        }
        let err_t = f64::from(step + 1) * per_step_err;
        if max_r < -err_t {
            return true;
        }
        if min_r > err_t {
            return false;
        }
    }

    // 3. Slow-mixing multi-cluster fallback (e.g. two cycles linked by `1/65536` bridge without
    //    self-loops): solve the grounded Poisson system `g * 1 + (I - P_emb) h = c_emb`,
    //    `h[anchor] = 0` via zero-alloc BiCGSTAB, then certify `nu^T c_emb < 0` with an exact
    //    a-posteriori Farkas residual check `max_u (c_emb[u] + (P_emb h)_u - h_u + err_u) < 0`.
    certify_negative_gain_via_grounded_poisson(
        graph,
        ps_start,
        ps_end,
        max_abs_c,
        max_row_len,
        scratch,
    )
}

/// Applies the grounded Poisson operator `y[u] = g + h[u] - (P_emb h)[u]` on `scc_slice` where
/// `g = x[anchor]`, `h[anchor] = 0`, and `h[u] = x[u]` for `u != anchor`.
#[allow(clippy::too_many_arguments)]
fn apply_grounded_poisson_operator(
    graph: &CraftGraph,
    scc_slice: &[u32],
    anchor: usize,
    policy: &[u32],
    rank_vals: &[f64],
    dist: &[u32],
    desec_offsets: &[u32],
    desec_probs: &[f64],
    x: &[f64],
    out_y: &mut [f64],
    desecration: &mut DesecrationScratch,
) -> bool {
    let start = graph.start_state as usize;
    let g = x[anchor];
    for &u_u32 in scc_slice {
        let u = u_u32 as usize;
        let h_u = if u == anchor { 0.0 } else { x[u] };
        let act = policy[u];
        let p_h = if act == ACTION_SALVAGE {
            if start == anchor { 0.0 } else { x[start] }
        } else if act == ACTION_NONE {
            return false;
        } else {
            let action = &graph.actions[act as usize];
            let outcomes = graph.action_outcomes(action);
            match action.kind {
                ActionKind::Stochastic => {
                    let mut exit_sum = 0.0f64;
                    let mut exit_comp = 0.0f64;
                    let mut acc_sum = 0.0f64;
                    let mut acc_comp = 0.0f64;
                    for o in outcomes {
                        let next = o.next_state as usize;
                        if o.weight > 0.0 && next != u {
                            neumaier_add(&mut exit_sum, &mut exit_comp, o.weight);
                            let h_next = if next == anchor { 0.0 } else { x[next] };
                            neumaier_add(&mut acc_sum, &mut acc_comp, o.weight * h_next);
                        }
                    }
                    let exit_w = exit_sum + exit_comp;
                    if exit_w <= 0.0 {
                        return false;
                    }
                    (acc_sum + acc_comp) / exit_w
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    let off = desec_offsets[u];
                    let probs: &[f64] = if off == u32::MAX {
                        desecration_action_probs_ranked(
                            action.kind,
                            outcomes,
                            rank_vals,
                            Some(dist),
                            false,
                            desecration,
                        );
                        desecration.probs(outcomes.len())
                    } else {
                        let start_i = off as usize;
                        &desec_probs[start_i..start_i + outcomes.len()]
                    };
                    let mut exit_sum = 0.0f64;
                    let mut exit_comp = 0.0f64;
                    let mut acc_sum = 0.0f64;
                    let mut acc_comp = 0.0f64;
                    for (idx, o) in outcomes.iter().enumerate() {
                        let pr = probs[idx];
                        let next = o.next_state as usize;
                        if pr > 0.0 && next != u {
                            neumaier_add(&mut exit_sum, &mut exit_comp, pr);
                            let h_next = if next == anchor { 0.0 } else { x[next] };
                            neumaier_add(&mut acc_sum, &mut acc_comp, pr * h_next);
                        }
                    }
                    let exit_p = exit_sum + exit_comp;
                    if exit_p <= 0.0 {
                        return false;
                    }
                    (acc_sum + acc_comp) / exit_p
                }
            }
        };
        out_y[u] = g + h_u - p_h;
    }
    true
}

/// Solves `g * 1 + (I - P_emb) h = c_emb / b_inf` (`h[anchor] = 0`, normalized RHS in
/// `scratch.bicg_rhs`) via zero-alloc `BiCGSTAB`, then verifies an exact a-posteriori Farkas
/// upper bound on `nu^T (c_emb / b_inf)` (scale-invariant for costs up to `2^520` or `2^-520`).
#[allow(clippy::too_many_lines)]
fn certify_negative_gain_via_grounded_poisson(
    graph: &CraftGraph,
    ps_start: usize,
    ps_end: usize,
    b_inf: f64,
    max_row_len: usize,
    scratch: &mut SolverScratch,
) -> bool {
    if !b_inf.is_finite() || b_inf <= 0.0 {
        return false;
    }
    let anchor = scratch.policy_scc_nodes[ps_start] as usize;
    let scc_slice = &scratch.policy_scc_nodes[ps_start..ps_end];
    let start = graph.start_state as usize;

    // Scale-normalize RHS by positive `b_inf` so `rho = r0^T r` never overflows/underflows
    // even for extreme cost magnitudes (e.g. `2^520`), preserving exact sign of `nu^T c_emb`.
    for &u_u32 in scc_slice {
        let s = u_u32 as usize;
        let scaled = scratch.bicg_rhs[s] / b_inf;
        if !scaled.is_finite() {
            return false;
        }
        scratch.bicg_rhs[s] = scaled;
    }
    let b_inf = 1.0f64;

    let mut solved = false;
    for restart in 0..3u8 {
        for &u_u32 in scc_slice {
            scratch.bicg_x[u_u32 as usize] = 0.0;
        }
        let use_perturbed = restart > 0;
        for (idx, &u_u32) in scc_slice.iter().enumerate() {
            let s = u_u32 as usize;
            let r = scratch.bicg_rhs[s];
            scratch.residual[s] = r;
            scratch.bicg_r0[s] = if use_perturbed {
                r * (1.0 + 0.125 * f64::from((idx as u32 + u32::from(restart)) & 7))
            } else {
                r
            };
            scratch.bicg_p[s] = 0.0;
            scratch.bicg_v[s] = 0.0;
        }

        let mut rho_prev = 1.0f64;
        let mut alpha = 1.0f64;
        let mut omega = 1.0f64;

        for _ in 0..400u32 {
            let mut rho = 0.0f64;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                rho += scratch.bicg_r0[s] * scratch.residual[s];
            }
            if !rho.is_finite() || rho.abs() <= 1e-300 {
                break;
            }
            let beta = (rho / rho_prev) * (alpha / omega);
            if !beta.is_finite() {
                break;
            }
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                scratch.bicg_p[s] =
                    scratch.residual[s] + beta * (scratch.bicg_p[s] - omega * scratch.bicg_v[s]);
            }
            if !apply_grounded_poisson_operator(
                graph,
                scc_slice,
                anchor,
                &scratch.policy,
                &scratch.prev_values,
                &scratch.dist,
                &scratch.policy_desec_offsets,
                &scratch.policy_desec_probs,
                &scratch.bicg_p,
                &mut scratch.bicg_v,
                &mut scratch.desecration,
            ) {
                return false;
            }
            let mut denom = 0.0f64;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                denom += scratch.bicg_r0[s] * scratch.bicg_v[s];
            }
            if !denom.is_finite() || denom.abs() <= 1e-300 {
                break;
            }
            alpha = rho / denom;
            if !alpha.is_finite() {
                break;
            }
            let mut half_ok = true;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                let sv = scratch.residual[s] - alpha * scratch.bicg_v[s];
                scratch.next_residual[s] = sv;
                let cand_x = (scratch.bicg_x[s] + alpha * scratch.bicg_p[s]).abs();
                let tol_s = (1e-10 * b_inf).max(32.0 * f64::EPSILON * cand_x);
                if sv.abs() > tol_s {
                    half_ok = false;
                }
            }
            if half_ok {
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    scratch.bicg_x[s] += alpha * scratch.bicg_p[s];
                }
                solved = true;
                break;
            }
            if !apply_grounded_poisson_operator(
                graph,
                scc_slice,
                anchor,
                &scratch.policy,
                &scratch.prev_values,
                &scratch.dist,
                &scratch.policy_desec_offsets,
                &scratch.policy_desec_probs,
                &scratch.next_residual,
                &mut scratch.bicg_t,
                &mut scratch.desecration,
            ) {
                return false;
            }
            let mut tt = 0.0f64;
            let mut ts = 0.0f64;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                let tv = scratch.bicg_t[s];
                tt += tv * tv;
                ts += tv * scratch.next_residual[s];
            }
            if !tt.is_finite() || tt <= 1e-300 {
                break;
            }
            omega = ts / tt;
            if !omega.is_finite() || omega.abs() <= 1e-300 {
                break;
            }
            let mut step_ok = true;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                let new_x = scratch.bicg_x[s]
                    + alpha * scratch.bicg_p[s]
                    + omega * scratch.next_residual[s];
                let new_r = scratch.next_residual[s] - omega * scratch.bicg_t[s];
                scratch.bicg_x[s] = new_x;
                scratch.residual[s] = new_r;
                let tol_s = (1e-10 * b_inf).max(32.0 * f64::EPSILON * new_x.abs());
                if !new_x.is_finite() || new_r.abs() > tol_s {
                    step_ok = false;
                }
            }
            rho_prev = rho;
            if step_ok {
                solved = true;
                break;
            }
        }
        if solved {
            break;
        }
    }

    if !solved {
        return false;
    }

    // Rigorous a-posteriori Farkas certificate: for ANY finite vector `h`,
    // `nu^T (c_emb + P_emb h - h) == nu^T c_emb`. If `res_u + err_u < 0` for EVERY `u in B`,
    // then `nu^T c_emb < 0` is proven in exact real arithmetic!
    let err_mult = (8.0 + 2.0 * (max_row_len as f64)) * f64::EPSILON;
    for &u_u32 in scc_slice {
        let u = u_u32 as usize;
        let c_u = scratch.bicg_rhs[u];
        let h_u = if u == anchor { 0.0 } else { scratch.bicg_x[u] };
        if !h_u.is_finite() {
            return false;
        }
        let act = scratch.policy[u];
        let (p_h, max_succ_h) = if act == ACTION_SALVAGE {
            let hn = if start == anchor {
                0.0
            } else {
                scratch.bicg_x[start]
            };
            (hn, hn.abs())
        } else if act == ACTION_NONE {
            return false;
        } else {
            let action = &graph.actions[act as usize];
            let outcomes = graph.action_outcomes(action);
            match action.kind {
                ActionKind::Stochastic => {
                    let mut exit_sum = 0.0f64;
                    let mut exit_comp = 0.0f64;
                    let mut acc_sum = 0.0f64;
                    let mut acc_comp = 0.0f64;
                    let mut max_h = 0.0f64;
                    for o in outcomes {
                        let next = o.next_state as usize;
                        if o.weight > 0.0 && next != u {
                            let hn = if next == anchor {
                                0.0
                            } else {
                                scratch.bicg_x[next]
                            };
                            if !hn.is_finite() {
                                return false;
                            }
                            neumaier_add(&mut exit_sum, &mut exit_comp, o.weight);
                            neumaier_add(&mut acc_sum, &mut acc_comp, o.weight * hn);
                            if hn.abs() > max_h {
                                max_h = hn.abs();
                            }
                        }
                    }
                    let exit_w = exit_sum + exit_comp;
                    if exit_w <= 0.0 {
                        return false;
                    }
                    ((acc_sum + acc_comp) / exit_w, max_h)
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    let off = scratch.policy_desec_offsets[u];
                    let probs: &[f64] = if off == u32::MAX {
                        desecration_action_probs_ranked(
                            action.kind,
                            outcomes,
                            &scratch.prev_values,
                            Some(&scratch.dist),
                            false,
                            &mut scratch.desecration,
                        );
                        scratch.desecration.probs(outcomes.len())
                    } else {
                        let start_i = off as usize;
                        &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                    };
                    let mut exit_sum = 0.0f64;
                    let mut exit_comp = 0.0f64;
                    let mut acc_sum = 0.0f64;
                    let mut acc_comp = 0.0f64;
                    let mut max_h = 0.0f64;
                    for (idx, o) in outcomes.iter().enumerate() {
                        let pr = probs[idx];
                        let next = o.next_state as usize;
                        if pr > 0.0 && next != u {
                            let hn = if next == anchor {
                                0.0
                            } else {
                                scratch.bicg_x[next]
                            };
                            if !hn.is_finite() {
                                return false;
                            }
                            neumaier_add(&mut exit_sum, &mut exit_comp, pr);
                            neumaier_add(&mut acc_sum, &mut acc_comp, pr * hn);
                            if hn.abs() > max_h {
                                max_h = hn.abs();
                            }
                        }
                    }
                    let exit_p = exit_sum + exit_comp;
                    if exit_p <= 0.0 {
                        return false;
                    }
                    ((acc_sum + acc_comp) / exit_p, max_h)
                }
            }
        };
        let res_u = c_u + (p_h - h_u);
        let scale_u = c_u.abs() + h_u.abs() + max_succ_h;
        let err_u = err_mult * scale_u;
        if !res_u.is_finite() || res_u + err_u >= 0.0 {
            return false;
        }
    }
    true
}

/// Evaluates `scratch.policy` on `scc_start..scc_end` in reverse-topological policy-SCC order,
/// reading frozen `DesecrationChoose3` rankings exclusively from `scratch.prev_values`.
/// Explicitly verifies every policy-SCC has an exiting transition (both signed and non-negative
/// graphs) and certifies strictly negative closed sinks as [`PolicyEvalOutcome::ClosedNegativeCycle`].
#[allow(clippy::too_many_lines)]
fn evaluate_policy_fast(
    graph: &CraftGraph,
    lambda_time: f64,
    scc_start: usize,
    scc_end: usize,
    allow_negative: bool,
    try_hub_cut: &mut bool,
    scratch: &mut SolverScratch,
) -> PolicyEvalOutcome {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    cache_policy_desec_probs(
        graph,
        &scratch.scc_nodes[scc_start..scc_end],
        &scratch.policy,
        &scratch.prev_values,
        Some(&scratch.dist),
        &mut scratch.policy_desec_offsets,
        &mut scratch.policy_desec_probs,
        &mut scratch.desecration,
    );

    // Decompose the FIXED policy into reverse-topological policy-SCCs so disjoint cycles
    // (e.g. `1e-12` vs `2e-12` or separate fractured bases) each solve independently via
    // exact 1-step or 1-hub renewal elimination without cancellation!
    let scc_buf = core::mem::take(&mut scratch.scc_nodes);
    let policy_buf = core::mem::take(&mut scratch.policy);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let prev_buf = core::mem::take(&mut scratch.prev_values);
    let p_scc_count = compute_policy_sccs(
        graph,
        &scc_buf[scc_start..scc_end],
        &policy_buf,
        &prev_buf,
        Some(&dist_buf),
        scratch,
    );
    scratch.scc_nodes = scc_buf;
    scratch.policy = policy_buf;
    scratch.dist = dist_buf;
    scratch.prev_values = prev_buf;

    for p_idx in 0..p_scc_count {
        let ps_start = scratch.policy_scc_offsets[p_idx] as usize;
        let ps_end = scratch.policy_scc_offsets[p_idx + 1] as usize;
        let ps_len = ps_end - ps_start;
        if ps_len == 0 {
            continue;
        }
        if ps_len == 1 {
            let s = scratch.policy_scc_nodes[ps_start] as usize;
            if graph.is_goal[s] {
                scratch.values[s] = 0.0;
                continue;
            }
            let act = scratch.policy[s];
            if act == ACTION_NONE {
                return PolicyEvalOutcome::Fallback;
            }
            if act == ACTION_SALVAGE {
                let c = -graph.salvage_value[s] + lambda_time;
                if start == s {
                    return if c < 0.0 {
                        PolicyEvalOutcome::ClosedNegativeCycle
                    } else {
                        PolicyEvalOutcome::Fallback
                    };
                }
                let q = c + scratch.values[start];
                if !q.is_finite() {
                    return PolicyEvalOutcome::Fallback;
                }
                scratch.values[s] = q;
                continue;
            }
            match eval_action_q_cached_proper(
                graph,
                s,
                &graph.actions[act as usize],
                lambda_time,
                None,
                scratch,
            ) {
                SingletonEval::Value(q) => {
                    scratch.values[s] = q;
                }
                SingletonEval::NegativeSelfLoop => return PolicyEvalOutcome::ClosedNegativeCycle,
                SingletonEval::Fallback => return PolicyEvalOutcome::Fallback,
            }
            continue;
        }

        // Verify this multi-state policy-SCC has at least one exiting transition (properness).
        // Because Tarjan emits sink policy-SCCs first, zero exits proves a closed irreducible trap.
        scratch.reachable[..n].fill(false);
        for pos in ps_start..ps_end {
            scratch.reachable[scratch.policy_scc_nodes[pos] as usize] = true;
        }
        if !policy_scc_has_exit(graph, ps_start, ps_end, scratch) {
            if is_closed_policy_scc_strictly_negative(graph, lambda_time, ps_start, ps_end, scratch)
            {
                return PolicyEvalOutcome::ClosedNegativeCycle;
            }
            return PolicyEvalOutcome::Fallback;
        }

        if *try_hub_cut
            && let Some(hub) = select_policy_hub(graph, ps_start, ps_end, scratch)
            && evaluate_policy_hub_cut(graph, lambda_time, None, ps_start, ps_end, hub, scratch)
        {
            continue;
        }
        if !evaluate_policy_bicgstab(
            graph,
            lambda_time,
            None,
            ps_start,
            ps_end,
            allow_negative,
            scratch,
        ) {
            return PolicyEvalOutcome::Fallback;
        }
        if ps_len > 256 {
            *try_hub_cut = false;
        }
    }
    PolicyEvalOutcome::Solved
}

enum SingletonEval {
    Value(f64),
    NegativeSelfLoop,
    Fallback,
}

fn eval_action_q_cached_proper(
    graph: &CraftGraph,
    s: usize,
    action: &Action,
    lambda_time: f64,
    custom_step_costs: Option<&[f64]>,
    scratch: &mut SolverScratch,
) -> SingletonEval {
    let step_cost =
        custom_step_costs.map_or_else(|| graph.action_cost(action) + lambda_time, |sc| sc[s]);
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            let mut self_w = 0.0f64;
            let mut exit_w = 0.0f64;
            let mut exit_val = 0.0f64;
            for o in outcomes {
                if o.weight > 0.0 {
                    let next = o.next_state as usize;
                    if next == s {
                        self_w += o.weight;
                    } else {
                        let v = scratch.values[next];
                        if !v.is_finite() {
                            return SingletonEval::Fallback;
                        }
                        exit_w += o.weight;
                        exit_val += o.weight * v;
                    }
                }
            }
            if exit_w <= 0.0 {
                return if step_cost < 0.0 {
                    SingletonEval::NegativeSelfLoop
                } else {
                    SingletonEval::Fallback
                };
            }
            let q = step_cost * (1.0 + self_w / exit_w) + (exit_val / exit_w);
            if q.is_finite() {
                SingletonEval::Value(q)
            } else {
                SingletonEval::Fallback
            }
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            let off = scratch.policy_desec_offsets[s];
            let probs: &[f64] = if off == u32::MAX {
                desecration_action_probs_ranked(
                    action.kind,
                    outcomes,
                    &scratch.prev_values,
                    Some(&scratch.dist),
                    false,
                    &mut scratch.desecration,
                );
                scratch.desecration.probs(outcomes.len())
            } else {
                let start_i = off as usize;
                &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
            };
            let mut self_p = 0.0f64;
            let mut exit_p = 0.0f64;
            let mut exit_val = 0.0f64;
            for (idx, o) in outcomes.iter().enumerate() {
                let pr = probs[idx];
                if pr > 0.0 {
                    let next = o.next_state as usize;
                    if next == s {
                        self_p += pr;
                    } else {
                        let v = scratch.values[next];
                        if !v.is_finite() {
                            return SingletonEval::Fallback;
                        }
                        exit_p += pr;
                        exit_val += pr * v;
                    }
                }
            }
            if exit_p <= 0.0 {
                return if step_cost < 0.0 {
                    SingletonEval::NegativeSelfLoop
                } else {
                    SingletonEval::Fallback
                };
            }
            let q = step_cost * (1.0 + self_p / exit_p) + (exit_val / exit_p);
            if q.is_finite() {
                SingletonEval::Value(q)
            } else {
                SingletonEval::Fallback
            }
        }
    }
}

/// Returns `true` iff `(s, act)` is a pure self-loop (`exit == 0`) with strictly negative step cost.
fn is_pure_negative_self_loop(
    graph: &CraftGraph,
    s: usize,
    act: u32,
    lambda_time: f64,
    rank_vals: &[f64],
    dist: &[u32],
    desecration: &mut DesecrationScratch,
) -> bool {
    let start = graph.start_state as usize;
    if act == ACTION_NONE {
        return false;
    }
    if act == ACTION_SALVAGE {
        return start == s && (-graph.salvage_value[s] + lambda_time) < 0.0;
    }
    let action = &graph.actions[act as usize];
    let step_cost = graph.action_cost(action) + lambda_time;
    if step_cost >= 0.0 {
        return false;
    }
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => !outcomes
            .iter()
            .any(|o| o.weight > 0.0 && o.next_state as usize != s),
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            desecration_action_probs_ranked(
                action.kind,
                outcomes,
                rank_vals,
                Some(dist),
                false,
                desecration,
            );
            let probs = desecration.probs(outcomes.len());
            !outcomes
                .iter()
                .enumerate()
                .any(|(i, o)| probs[i] > 0.0 && o.next_state as usize != s)
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn check_desec_winner_changed(
    graph: &CraftGraph,
    s: usize,
    old_act: u32,
    best_act: u32,
    old_v: f64,
    best_q: f64,
    desec_cache_valid: bool,
    prev_values: &[f64],
    dist: &[u32],
    policy_desec_offsets: &[u32],
    policy_desec_probs: &[f64],
    desecration: &mut DesecrationScratch,
) -> bool {
    if best_act != old_act
        || old_act == ACTION_NONE
        || old_act == ACTION_SALVAGE
        || !graph.actions[old_act as usize].kind.is_desecration()
    {
        return false;
    }
    let old_action = &graph.actions[old_act as usize];
    let outcomes = graph.action_outcomes(old_action);
    let off = if desec_cache_valid {
        policy_desec_offsets[s]
    } else {
        u32::MAX
    };
    if off == u32::MAX {
        // On iter 1 (`!desec_cache_valid`) the prior evaluation used `dist`
        // ranking from `pi_0`, so force one exact evaluation under `values`
        // ranking to catch even sub-`8*eps` winner switches (e.g. `1e16 -> 1e16 - 8`).
        return !desec_cache_valid || best_q < old_v;
    }
    desecration_action_probs_ranked(
        old_action.kind,
        outcomes,
        prev_values,
        Some(dist),
        false,
        desecration,
    );
    let new_probs = desecration.probs(outcomes.len());
    let cached = &policy_desec_probs[off as usize..off as usize + outcomes.len()];
    if !new_probs
        .iter()
        .zip(cached.iter())
        .any(|(&a, &b)| (a - b).abs() > 1e-15)
    {
        return false;
    }
    // Shift by `v_min` so even huge-offset switches (`1e16 -> 1e16 - 8`)
    // measure exact `delta_q` without cancellation while ignoring pure
    // equal-value sibling tie-flips from BiCGSTAB `~1e-12` noise.
    let mut v_min = f64::INFINITY;
    let mut v_max = f64::NEG_INFINITY;
    for (idx, o) in outcomes.iter().enumerate() {
        if new_probs[idx] > 0.0 || cached[idx] > 0.0 {
            let v = prev_values[o.next_state as usize];
            if v.is_finite() {
                if v < v_min {
                    v_min = v;
                }
                if v > v_max {
                    v_max = v;
                }
            }
        }
    }
    if v_min.is_finite() && v_max.is_finite() {
        let spread = (v_max - v_min).max(1.0);
        let mut delta_q = 0.0f64;
        for (idx, o) in outcomes.iter().enumerate() {
            let dp = new_probs[idx] - cached[idx];
            if dp != 0.0 {
                let v = prev_values[o.next_state as usize];
                if v.is_finite() {
                    delta_q += dp * (v - v_min);
                }
            }
        }
        delta_q < -1e-10 * spread
    } else {
        true
    }
}

#[allow(clippy::too_many_lines)]
fn solve_scc(
    graph: &CraftGraph,
    lambda_time: f64,
    cfg: SspConfig,
    scc_start: usize,
    scc_end: usize,
    has_neg: bool,
    scratch: &mut SolverScratch,
) -> Result<u32, SolverError> {
    let scc_len = scc_end - scc_start;
    if scc_len == 0 {
        return Ok(0);
    }

    if scc_len == 1 && graph.is_goal[scratch.scc_nodes[scc_start] as usize] {
        let g = scratch.scc_nodes[scc_start] as usize;
        scratch.values[g] = 0.0;
        scratch.policy[g] = ACTION_NONE;
        return Ok(0);
    }

    // Fast exact Howard Policy Iteration with renewal hub-cut / BiCGSTAB policy evaluation
    // for BOTH non-negative and signed-cost SCCs. Uses a frozen value snapshot (`prev_values`)
    // across the entire improvement + evaluation step so `DesecrationChoose3` rankings never
    // drift mid-step, and saves the last accepted proper policy in `bfs_queue` for clean rollback.
    if scc_len >= 2 {
        let n = graph.num_states();
        let mut pi_iters = 0u32;
        let mut try_hub_cut = true;
        let mut pi_converged = false;
        let mut desec_cache_valid = false;
        let mut vi_rescues = 0u32;
        // Engage parallel Howard PI ONLY when already executing inside a Rayon worker pool
        // (`current_thread_index().is_some()`) so work-stealing uses strictly worker-local queues
        // without external crossbeam-deque block allocations (0 hot-path heap allocations!).
        let use_parallel = rayon::current_thread_index().is_some()
            && scc_len >= PAR_IMPROVE_MIN_SCC
            && graph.outcomes.len() >= PAR_IMPROVE_MIN_OUTCOMES
            && scratch.par_desec_scratches.len() >= 2
            && scratch.par_best_q.len() >= scc_len
            && {
                let max_desec_needed = graph.max_desecration_outcomes();
                scratch
                    .par_desec_scratches
                    .iter()
                    .all(|ds| ds.capacity() >= max_desec_needed)
            };
        'howard: for _ in 0..200u32 {
            pi_iters = pi_iters.saturating_add(1);
            let mut improved = false;
            let mut max_rel_diff = 0.0f64;

            scratch.prev_values[..n].copy_from_slice(&scratch.values[..n]);
            scratch.bfs_queue[..n].copy_from_slice(&scratch.policy[..n]);

            if use_parallel {
                let scc_slice = &scratch.scc_nodes[scc_start..scc_end];
                let prev_vals = &scratch.prev_values[..n];
                let old_pol = &scratch.bfs_queue[..n];
                let safe_slice = &scratch.safe[..n];
                let dist_slice = &scratch.dist[..n];
                let desec_offs = &scratch.policy_desec_offsets[..n];
                let desec_probs = &scratch.policy_desec_probs[..];
                let num_workers = scratch.par_desec_scratches.len().min(scc_len / 256).max(1);
                let chunk_size = scc_len.div_ceil(num_workers);
                let actual_chunks = scc_len.div_ceil(chunk_size);
                let par_q = &mut scratch.par_best_q[..scc_len];
                let par_a = &mut scratch.par_best_act[..scc_len];
                let par_dc = &mut scratch.par_desec_changed[..scc_len];
                let worker_scratches = &mut scratch.par_desec_scratches[..actual_chunks];

                scc_slice
                    .par_chunks(chunk_size)
                    .zip(par_q.par_chunks_mut(chunk_size))
                    .zip(par_a.par_chunks_mut(chunk_size))
                    .zip(par_dc.par_chunks_mut(chunk_size))
                    .zip(worker_scratches.par_iter_mut())
                    .for_each(|((((nodes_c, q_c), a_c), dc_c), ds)| {
                        for idx in 0..nodes_c.len() {
                            let s = nodes_c[idx] as usize;
                            if graph.is_goal[s] {
                                q_c[idx] = 0.0;
                                a_c[idx] = ACTION_NONE;
                                dc_c[idx] = false;
                                continue;
                            }
                            let old_v = prev_vals[s];
                            let old_act = old_pol[s];
                            let (best_q, best_act) = best_action_at_state(
                                graph,
                                s,
                                lambda_time,
                                old_act,
                                old_v,
                                prev_vals,
                                safe_slice,
                                dist_slice,
                                ds,
                            );
                            q_c[idx] = best_q;
                            a_c[idx] = best_act;
                            dc_c[idx] = if best_q.is_finite() {
                                check_desec_winner_changed(
                                    graph,
                                    s,
                                    old_act,
                                    best_act,
                                    old_v,
                                    best_q,
                                    desec_cache_valid,
                                    prev_vals,
                                    dist_slice,
                                    desec_offs,
                                    desec_probs,
                                    ds,
                                )
                            } else {
                                false
                            };
                        }
                    });

                for local_idx in 0..scc_len {
                    let s = scratch.scc_nodes[scc_start + local_idx] as usize;
                    if graph.is_goal[s] {
                        scratch.values[s] = 0.0;
                        scratch.policy[s] = ACTION_NONE;
                        continue;
                    }
                    let old_v = scratch.prev_values[s];
                    let old_act = scratch.bfs_queue[s];
                    let best_q = scratch.par_best_q[local_idx];
                    let best_act = scratch.par_best_act[local_idx];
                    if !best_q.is_finite() {
                        if best_q == f64::NEG_INFINITY
                            && best_act != ACTION_NONE
                            && is_pure_negative_self_loop(
                                graph,
                                s,
                                best_act,
                                lambda_time,
                                &scratch.prev_values,
                                &scratch.dist,
                                &mut scratch.desecration,
                            )
                        {
                            return Err(SolverError::UnboundedSalvageCycle);
                        }
                        scratch.values[..n].copy_from_slice(&scratch.prev_values[..n]);
                        scratch.policy[..n].copy_from_slice(&scratch.bfs_queue[..n]);
                        if best_q == f64::INFINITY {
                            return Err(SolverError::GoalUnreachable);
                        }
                        break 'howard;
                    }
                    let scale = old_v.abs().max(best_q.abs()).max(1e-12);
                    let rel_diff = (best_q - old_v).abs() / scale;
                    if rel_diff > max_rel_diff {
                        max_rel_diff = rel_diff;
                    }
                    let desec_winner_changed = scratch.par_desec_changed[local_idx];
                    if best_act != old_act || desec_winner_changed || best_q < old_v - 1e-11 * scale
                    {
                        improved = true;
                        scratch.policy[s] = best_act;
                        scratch.values[s] = best_q;
                    }
                }
            } else {
                for pos in scc_start..scc_end {
                    let s = scratch.scc_nodes[pos] as usize;
                    if graph.is_goal[s] {
                        scratch.values[s] = 0.0;
                        scratch.policy[s] = ACTION_NONE;
                        continue;
                    }
                    let old_v = scratch.prev_values[s];
                    let old_act = scratch.bfs_queue[s];
                    let (best_q, best_act) = best_action_at_state(
                        graph,
                        s,
                        lambda_time,
                        old_act,
                        old_v,
                        &scratch.prev_values,
                        &scratch.safe,
                        &scratch.dist,
                        &mut scratch.desecration,
                    );
                    if !best_q.is_finite() {
                        if best_q == f64::NEG_INFINITY
                            && best_act != ACTION_NONE
                            && is_pure_negative_self_loop(
                                graph,
                                s,
                                best_act,
                                lambda_time,
                                &scratch.prev_values,
                                &scratch.dist,
                                &mut scratch.desecration,
                            )
                        {
                            return Err(SolverError::UnboundedSalvageCycle);
                        }
                        scratch.values[..n].copy_from_slice(&scratch.prev_values[..n]);
                        scratch.policy[..n].copy_from_slice(&scratch.bfs_queue[..n]);
                        if best_q == f64::INFINITY {
                            return Err(SolverError::GoalUnreachable);
                        }
                        break 'howard;
                    }
                    let scale = old_v.abs().max(best_q.abs()).max(1e-12);
                    let rel_diff = (best_q - old_v).abs() / scale;
                    if rel_diff > max_rel_diff {
                        max_rel_diff = rel_diff;
                    }
                    let desec_winner_changed = check_desec_winner_changed(
                        graph,
                        s,
                        old_act,
                        best_act,
                        old_v,
                        best_q,
                        desec_cache_valid,
                        &scratch.prev_values,
                        &scratch.dist,
                        &scratch.policy_desec_offsets,
                        &scratch.policy_desec_probs,
                        &mut scratch.desecration,
                    );
                    // Count action switches, Desecration winner changes (even at huge scale like
                    // 1e12 -> 1e12 - 1), and strict relative improvements.
                    if best_act != old_act || desec_winner_changed || best_q < old_v - 1e-11 * scale
                    {
                        improved = true;
                        scratch.policy[s] = best_act;
                        scratch.values[s] = best_q;
                    }
                }
            }

            if !improved && max_rel_diff <= cfg.tolerance.max(1e-10) {
                pi_converged = true;
                break;
            }

            match evaluate_policy_fast(
                graph,
                lambda_time,
                scc_start,
                scc_end,
                has_neg,
                &mut try_hub_cut,
                scratch,
            ) {
                PolicyEvalOutcome::Solved => {
                    desec_cache_valid = true;
                }
                PolicyEvalOutcome::ClosedNegativeCycle => {
                    return Err(SolverError::UnboundedSalvageCycle);
                }
                PolicyEvalOutcome::Fallback => {
                    scratch.values[..n].copy_from_slice(&scratch.prev_values[..n]);
                    scratch.policy[..n].copy_from_slice(&scratch.bfs_queue[..n]);
                    // Transient early greedy policies (e.g. from huge `V^{pi_0} ~ 1e9` after
                    // disabling a base in break-even analysis) can produce ill-conditioned linear
                    // systems where BiCGSTAB stalls. Run a brief 16-sweep Gauss-Seidel damping
                    // phase to drop out of the ill-conditioned transient and resume Howard PI
                    // instead of immediately abandoning PI for 50,000 sweeps of VI.
                    if vi_rescues < 4 {
                        vi_rescues += 1;
                        let mut rescue_ok = true;
                        for _ in 0..16u32 {
                            for pos in scc_start..scc_end {
                                let s = scratch.scc_nodes[pos] as usize;
                                if graph.is_goal[s] {
                                    scratch.values[s] = 0.0;
                                    scratch.policy[s] = ACTION_NONE;
                                    continue;
                                }
                                let old_v = scratch.values[s];
                                let old_act = scratch.policy[s];
                                let (best_q, best_act) = best_action_at_state(
                                    graph,
                                    s,
                                    lambda_time,
                                    old_act,
                                    old_v,
                                    &scratch.values,
                                    &scratch.safe,
                                    &scratch.dist,
                                    &mut scratch.desecration,
                                );
                                if !best_q.is_finite() {
                                    rescue_ok = false;
                                    break;
                                }
                                scratch.values[s] = best_q;
                                scratch.policy[s] = best_act;
                            }
                            if !rescue_ok {
                                break;
                            }
                        }
                        if rescue_ok {
                            desec_cache_valid = false;
                            continue 'howard;
                        }
                        scratch.values[..n].copy_from_slice(&scratch.prev_values[..n]);
                        scratch.policy[..n].copy_from_slice(&scratch.bfs_queue[..n]);
                    }
                    break;
                }
            }
        }
        if pi_converged {
            return Ok(pi_iters);
        }
    }

    let mut iters = 0u32;
    let mut converged = false;
    let mut neg_drift_streak = 0u32;
    let mut prev_min_scc = f64::INFINITY;

    for iter in 0..cfg.max_iters {
        iters = iters.saturating_add(1);
        let mut all_within_tol = true;
        let mut cur_min_scc = f64::INFINITY;

        for pos in scc_start..scc_end {
            let s = scratch.scc_nodes[pos] as usize;
            scratch.prev_values[s] = scratch.values[s];
            if graph.is_goal[s] {
                scratch.values[s] = 0.0;
                scratch.policy[s] = ACTION_NONE;
                continue;
            }

            let old_v = scratch.values[s];
            let old_act = scratch.policy[s];
            let (best_q, best_act) = best_action_at_state(
                graph,
                s,
                lambda_time,
                old_act,
                old_v,
                &scratch.values,
                &scratch.safe,
                &scratch.dist,
                &mut scratch.desecration,
            );

            if !best_q.is_finite() {
                if best_q == f64::NEG_INFINITY {
                    if best_act != ACTION_NONE
                        && is_pure_negative_self_loop(
                            graph,
                            s,
                            best_act,
                            lambda_time,
                            &scratch.values,
                            &scratch.dist,
                            &mut scratch.desecration,
                        )
                    {
                        return Err(SolverError::UnboundedSalvageCycle);
                    }
                    return Err(SolverError::NonConverged);
                }
                return Err(SolverError::GoalUnreachable);
            }

            let diff = (best_q - old_v).abs();
            // Per-state local rounding bound: keeps tiny-value states strictly bounded at 1e-15
            // while preventing large-scale states (e.g. V = 1e6 where 1 ULP > 1e-10) from stalling.
            let local_rel = (cfg.tolerance * best_q.abs().max(1e-12)).max(1e-15);
            let local_bound = cfg
                .tolerance
                .min(local_rel)
                .max(16.0 * f64::EPSILON * best_q.abs());
            if diff > local_bound {
                all_within_tol = false;
            }
            scratch.values[s] = best_q;
            scratch.policy[s] = best_act;
            if best_q < cur_min_scc {
                cur_min_scc = best_q;
            }
        }

        if all_within_tol {
            // Confirm no closed negative trap is hiding below tolerance regardless of `cur_min_scc`.
            if scc_has_negative_trap(graph, lambda_time, scc_start, scc_end, scratch) {
                return Err(SolverError::UnboundedSalvageCycle);
            }
            // Verify fresh frozen Bellman residual across the entire SCC before accepting.
            let mut frozen_ok = true;
            for pos in scc_start..scc_end {
                let s = scratch.scc_nodes[pos] as usize;
                if graph.is_goal[s] {
                    continue;
                }
                let cur_v = scratch.values[s];
                let cur_act = scratch.policy[s];
                let (best_q, _) = best_action_at_state(
                    graph,
                    s,
                    lambda_time,
                    cur_act,
                    cur_v,
                    &scratch.values,
                    &scratch.safe,
                    &scratch.dist,
                    &mut scratch.desecration,
                );
                let local_rel = (cfg.tolerance * cur_v.abs().max(1e-12)).max(1e-15);
                let local_bound = cfg
                    .tolerance
                    .min(local_rel)
                    .max(16.0 * f64::EPSILON * cur_v.abs());
                if !best_q.is_finite() || (best_q - cur_v).abs() > local_bound {
                    frozen_ok = false;
                    break;
                }
            }
            if frozen_ok {
                converged = true;
                break;
            }
        }

        if iter > 0 && cur_min_scc < prev_min_scc {
            neg_drift_streak = neg_drift_streak.saturating_add(1);
        } else {
            neg_drift_streak = 0;
        }
        prev_min_scc = cur_min_scc;

        let check_threshold = (scc_len as u32).saturating_add(3);
        if neg_drift_streak >= check_threshold
            && neg_drift_streak % 16 == check_threshold % 16
            && scc_has_negative_trap(graph, lambda_time, scc_start, scc_end, scratch)
        {
            return Err(SolverError::UnboundedSalvageCycle);
        }
    }

    if !converged {
        if scc_has_negative_trap(graph, lambda_time, scc_start, scc_end, scratch) {
            return Err(SolverError::UnboundedSalvageCycle);
        }
        return Err(SolverError::NonConverged);
    }

    Ok(iters)
}

#[inline]
pub(crate) fn action_is_safe(graph: &CraftGraph, action: &Action, safe: &[bool]) -> bool {
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            for o in outcomes {
                if o.weight > 0.0 && !safe[o.next_state as usize] {
                    return false;
                }
            }
            true
        }
        ActionKind::DesecrationChoose3 | ActionKind::DesecrationChoose3Echo => {
            // Family-first Choose-3 safety (0 heap allocs):
            // An unsafe draw (all `min(3, F)` shown offers unsafe) exists iff at least `min(3, F)`
            // distinct physical families each have >= 1 positive-weight unsafe variant.
            // Singleton outcomes (`family_id == 0`) each form their own distinct family.
            let mut total_fams = 0usize;
            let mut seen_total = [0u32; 4];
            let mut seen_total_len = 0usize;
            let mut unsafe_fams = 0usize;
            let mut seen_unsafe = [0u32; 3];
            let mut seen_unsafe_len = 0usize;
            for o in outcomes {
                if o.weight <= 0.0 {
                    continue;
                }
                if total_fams < 4 {
                    if o.family_id == 0 {
                        total_fams += 1;
                    } else if !seen_total[..seen_total_len].contains(&o.family_id) {
                        seen_total[seen_total_len] = o.family_id;
                        seen_total_len += 1;
                        total_fams += 1;
                    }
                }
                if !safe[o.next_state as usize] && unsafe_fams < 3 {
                    if o.family_id == 0 {
                        unsafe_fams += 1;
                    } else if !seen_unsafe[..seen_unsafe_len].contains(&o.family_id) {
                        seen_unsafe[seen_unsafe_len] = o.family_id;
                        seen_unsafe_len += 1;
                        unsafe_fams += 1;
                    }
                }
            }
            total_fams > 0 && unsafe_fams < total_fams.min(3)
        }
        ActionKind::DesecrationChoose3Lich { lich_count }
        | ActionKind::DesecrationChoose3LichEcho { lich_count } => {
            let lc = usize::from(lich_count).min(outcomes.len());
            let mut has_lich_pos = false;
            let mut lich_has_unsafe = false;
            let mut total_fams = 0usize;
            let mut seen_total = [0u32; 4];
            let mut seen_total_len = 0usize;
            let mut unsafe_fams = 0usize;
            let mut seen_unsafe = [0u32; 3];
            let mut seen_unsafe_len = 0usize;
            for (idx, o) in outcomes.iter().enumerate() {
                if o.weight <= 0.0 {
                    continue;
                }
                let is_safe = safe[o.next_state as usize];
                if idx < lc {
                    has_lich_pos = true;
                    if !is_safe {
                        lich_has_unsafe = true;
                    }
                }
                if total_fams < 4 {
                    if o.family_id == 0 {
                        total_fams += 1;
                    } else if !seen_total[..seen_total_len].contains(&o.family_id) {
                        seen_total[seen_total_len] = o.family_id;
                        seen_total_len += 1;
                        total_fams += 1;
                    }
                }
                if !is_safe && unsafe_fams < 3 {
                    if o.family_id == 0 {
                        unsafe_fams += 1;
                    } else if !seen_unsafe[..seen_unsafe_len].contains(&o.family_id) {
                        seen_unsafe[seen_unsafe_len] = o.family_id;
                        seen_unsafe_len += 1;
                        unsafe_fams += 1;
                    }
                }
            }
            has_lich_pos && total_fams > 0 && (!lich_has_unsafe || unsafe_fams < total_fams.min(3))
        }
    }
}

#[inline]
pub(crate) fn action_min_dist(
    graph: &CraftGraph,
    action: &Action,
    safe: &[bool],
    dist: &[u32],
) -> u32 {
    let mut best = u32::MAX;
    for o in graph.action_outcomes(action) {
        if o.weight > 0.0 && safe[o.next_state as usize] {
            let d = dist[o.next_state as usize];
            if d < best {
                best = d;
            }
        }
    }
    best
}

pub(crate) fn compute_safe_region_and_initial_policy(
    graph: &CraftGraph,
    scratch: &mut SolverScratch,
) {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    scratch.safe[..n].fill(true);

    loop {
        for s in 0..n {
            if graph.is_goal[s] && scratch.safe[s] {
                scratch.dist[s] = 0;
                scratch.policy[s] = ACTION_NONE;
            } else {
                scratch.dist[s] = u32::MAX;
                scratch.policy[s] = ACTION_NONE;
            }
        }

        let mut changed = true;
        while changed {
            changed = false;
            for s in 0..n {
                if !scratch.safe[s] || graph.is_goal[s] {
                    continue;
                }
                let (a_start, a_end) = graph.state_action_range(s);
                for a_idx in a_start..a_end {
                    let action = &graph.actions[a_idx as usize];
                    if !action_is_safe(graph, action, &scratch.safe) {
                        continue;
                    }
                    let min_d = action_min_dist(graph, action, &scratch.safe, &scratch.dist);
                    if min_d < u32::MAX && min_d + 1 < scratch.dist[s] {
                        scratch.dist[s] = min_d + 1;
                        scratch.policy[s] = a_idx;
                        changed = true;
                    }
                }
                if graph.salvage_value[s].is_finite() && scratch.safe[start] {
                    let d = scratch.dist[start];
                    if d < u32::MAX && d + 1 < scratch.dist[s] {
                        scratch.dist[s] = d + 1;
                        scratch.policy[s] = ACTION_SALVAGE;
                        changed = true;
                    }
                }
            }
        }

        let mut removed = false;
        for s in 0..n {
            if scratch.safe[s] && scratch.dist[s] == u32::MAX {
                scratch.safe[s] = false;
                removed = true;
            }
        }
        if !removed {
            break;
        }
    }
}

pub(crate) fn compute_tarjan_sccs(graph: &CraftGraph, scratch: &mut SolverScratch) -> usize {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    scratch.tarjan_index[..n].fill(u32::MAX);
    scratch.tarjan_on_stack[..n].fill(false);

    let mut next_index = 0u32;
    let mut stack_len = 0usize;
    let mut scc_nodes_len = 0usize;
    let mut scc_count = 0usize;
    scratch.scc_offsets[0] = 0;

    for root in 0..n {
        if !scratch.safe[root] || scratch.tarjan_index[root] != u32::MAX {
            continue;
        }

        scratch.tarjan_index[root] = next_index;
        scratch.tarjan_lowlink[root] = next_index;
        next_index += 1;
        scratch.tarjan_stack[stack_len] = root as u32;
        stack_len += 1;
        scratch.tarjan_on_stack[root] = true;

        let (a_start, a_end) = graph.state_action_range(root);
        let o_start = if a_start < a_end {
            graph.actions[a_start as usize].outcome_start
        } else {
            0
        };
        scratch.tarjan_frames[0] = TarjanFrame {
            node: root as u32,
            action_idx: a_start,
            outcome_idx: o_start,
            salvage_done: graph.is_goal[root] || !graph.salvage_value[root].is_finite(),
        };
        let mut frame_len = 1usize;

        while frame_len > 0 {
            let top = frame_len - 1;
            let u = scratch.tarjan_frames[top].node as usize;

            let next_neighbor = next_tarjan_neighbor(
                graph,
                u,
                start,
                &scratch.safe,
                &mut scratch.tarjan_frames[top],
            );

            if let Some(w) = next_neighbor {
                if scratch.tarjan_index[w] == u32::MAX {
                    scratch.tarjan_index[w] = next_index;
                    scratch.tarjan_lowlink[w] = next_index;
                    next_index += 1;
                    scratch.tarjan_stack[stack_len] = w as u32;
                    stack_len += 1;
                    scratch.tarjan_on_stack[w] = true;

                    let (next_act_start, next_act_end) = graph.state_action_range(w);
                    let next_out_start = if next_act_start < next_act_end {
                        graph.actions[next_act_start as usize].outcome_start
                    } else {
                        0
                    };
                    scratch.tarjan_frames[frame_len] = TarjanFrame {
                        node: w as u32,
                        action_idx: next_act_start,
                        outcome_idx: next_out_start,
                        salvage_done: graph.is_goal[w] || !graph.salvage_value[w].is_finite(),
                    };
                    frame_len += 1;
                } else if scratch.tarjan_on_stack[w] {
                    let idx_w = scratch.tarjan_index[w];
                    if idx_w < scratch.tarjan_lowlink[u] {
                        scratch.tarjan_lowlink[u] = idx_w;
                    }
                }
            } else {
                frame_len -= 1;
                if frame_len > 0 {
                    let parent = scratch.tarjan_frames[frame_len - 1].node as usize;
                    let low_u = scratch.tarjan_lowlink[u];
                    if low_u < scratch.tarjan_lowlink[parent] {
                        scratch.tarjan_lowlink[parent] = low_u;
                    }
                }

                if scratch.tarjan_lowlink[u] == scratch.tarjan_index[u] {
                    loop {
                        stack_len -= 1;
                        let v = scratch.tarjan_stack[stack_len] as usize;
                        scratch.tarjan_on_stack[v] = false;
                        scratch.scc_nodes[scc_nodes_len] = v as u32;
                        scc_nodes_len += 1;
                        if v == u {
                            break;
                        }
                    }
                    scc_count += 1;
                    scratch.scc_offsets[scc_count] = scc_nodes_len as u32;
                }
            }
        }
    }

    scc_count
}

#[inline]
fn next_tarjan_neighbor(
    graph: &CraftGraph,
    u: usize,
    start: usize,
    safe: &[bool],
    frame: &mut TarjanFrame,
) -> Option<usize> {
    if graph.is_goal[u] {
        return None;
    }

    let (_, a_end) = graph.state_action_range(u);
    while frame.action_idx < a_end {
        let action = &graph.actions[frame.action_idx as usize];
        // Check `action_is_safe` ONCE per action (at `outcome_idx == outcome_start`), NOT on every
        // outcome resume — eliminates an `O(M^2)` bottleneck in Tarjan SCC (up to 80-100x faster!).
        if frame.outcome_idx == action.outcome_start && !action_is_safe(graph, action, safe) {
            frame.action_idx += 1;
            if frame.action_idx < a_end {
                frame.outcome_idx = graph.actions[frame.action_idx as usize].outcome_start;
            }
            continue;
        }

        while frame.outcome_idx < action.outcome_end {
            let o = &graph.outcomes[frame.outcome_idx as usize];
            frame.outcome_idx += 1;
            let w = o.next_state as usize;
            if o.weight > 0.0 && safe[w] {
                return Some(w);
            }
        }

        frame.action_idx += 1;
        if frame.action_idx < a_end {
            frame.outcome_idx = graph.actions[frame.action_idx as usize].outcome_start;
        }
    }

    if !frame.salvage_done {
        frame.salvage_done = true;
        if safe[start] {
            return Some(start);
        }
    }

    None
}

/// Evaluates an action's Q-value at state `s` with analytic self-loop elimination
/// (summing exit weights directly to avoid `1 - p_ss` cancellation on rare exits).
#[inline]
pub(crate) fn eval_action_q(
    graph: &CraftGraph,
    s: usize,
    action: &Action,
    lambda_time: f64,
    values: &[f64],
    dist: &[u32],
    desecration: &mut DesecrationScratch,
) -> f64 {
    let step_cost = graph.action_cost(action) + lambda_time;
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            let mut self_w = 0.0f64;
            let mut exit_w = 0.0f64;
            let mut exit_val = 0.0f64;
            for o in outcomes {
                if o.weight > 0.0 {
                    let next = o.next_state as usize;
                    if next == s {
                        self_w += o.weight;
                    } else {
                        let v = values[next];
                        if !v.is_finite() {
                            return v;
                        }
                        exit_w += o.weight;
                        exit_val += o.weight * v;
                    }
                }
            }
            if exit_w <= 0.0 {
                // Pure self-loop: negative step cost is immediately unbounded.
                if step_cost < 0.0 {
                    return f64::NEG_INFINITY;
                }
                return step_cost + values[s];
            }
            // Solve V[s] = step_cost + (self_w / total_w) * V[s] + (exit_val / total_w)
            // => V[s] = step_cost * (1 + self_w / exit_w) + exit_val / exit_w
            step_cost * (1.0 + self_w / exit_w) + (exit_val / exit_w)
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            desecration_action_probs_ranked(
                action.kind,
                outcomes,
                values,
                Some(dist),
                false,
                desecration,
            );
            let probs = desecration.probs(outcomes.len());
            let mut self_p = 0.0f64;
            let mut exit_p = 0.0f64;
            let mut exit_val = 0.0f64;
            for (idx, o) in outcomes.iter().enumerate() {
                let p = probs[idx];
                if p > 0.0 {
                    let next = o.next_state as usize;
                    if next == s {
                        self_p += p;
                    } else {
                        let v = values[next];
                        if !v.is_finite() {
                            return v;
                        }
                        exit_p += p;
                        exit_val += p * v;
                    }
                }
            }
            if exit_p <= 0.0 {
                if step_cost < 0.0 {
                    return f64::NEG_INFINITY;
                }
                return step_cost + values[s];
            }
            step_cost * (1.0 + self_p / exit_p) + (exit_val / exit_p)
        }
    }
}

fn evaluate_initial_policy(
    graph: &CraftGraph,
    lambda_time: f64,
    cfg: SspConfig,
    scc_count: usize,
    has_neg: bool,
    scratch: &mut SolverScratch,
) -> Result<(), SolverError> {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    // Freeze hop-distance ranking in `scratch.prev_values` for the entire initial proper-policy
    // evaluation (both fast hub-cut/BiCGSTAB and Gauss-Seidel fallback) so `DesecrationChoose3`
    // stays proper under `pi_0`.
    for s in 0..n {
        scratch.prev_values[s] = if scratch.safe[s] {
            f64::from(scratch.dist[s])
        } else {
            f64::INFINITY
        };
    }

    for scc_idx in 0..scc_count {
        let scc_start = scratch.scc_offsets[scc_idx] as usize;
        let scc_end = scratch.scc_offsets[scc_idx + 1] as usize;
        let scc_len = scc_end - scc_start;

        if scc_len >= 2 {
            let mut try_hub_cut = true;
            match evaluate_policy_fast(
                graph,
                lambda_time,
                scc_start,
                scc_end,
                has_neg,
                &mut try_hub_cut,
                scratch,
            ) {
                PolicyEvalOutcome::Solved => continue,
                PolicyEvalOutcome::ClosedNegativeCycle => {
                    return Err(SolverError::UnboundedSalvageCycle);
                }
                PolicyEvalOutcome::Fallback => {}
            }
        }

        // Ensure Desecration probs are cached under frozen `dist` ranking before fallback sweeps.
        cache_policy_desec_probs(
            graph,
            &scratch.scc_nodes[scc_start..scc_end],
            &scratch.policy,
            &scratch.prev_values,
            Some(&scratch.dist),
            &mut scratch.policy_desec_offsets,
            &mut scratch.policy_desec_probs,
            &mut scratch.desecration,
        );

        let mut converged = false;
        for _ in 0..cfg.max_iters {
            let mut max_diff = 0.0f64;
            let mut max_abs_v = 1.0f64;
            for pos in scc_start..scc_end {
                let s = scratch.scc_nodes[pos] as usize;
                if graph.is_goal[s] {
                    scratch.values[s] = 0.0;
                    continue;
                }
                let act = scratch.policy[s];
                let q = if act == ACTION_SALVAGE {
                    if start == s {
                        return Err(SolverError::ImproperPolicy);
                    }
                    -graph.salvage_value[s] + lambda_time + scratch.values[start]
                } else {
                    match eval_action_q_cached_proper(
                        graph,
                        s,
                        &graph.actions[act as usize],
                        lambda_time,
                        None,
                        scratch,
                    ) {
                        SingletonEval::Value(v) => v,
                        SingletonEval::NegativeSelfLoop => {
                            return Err(SolverError::UnboundedSalvageCycle);
                        }
                        SingletonEval::Fallback => return Err(SolverError::GoalUnreachable),
                    }
                };
                if !q.is_finite() {
                    return Err(SolverError::GoalUnreachable);
                }
                let diff = (q - scratch.values[s]).abs();
                if diff > max_diff {
                    max_diff = diff;
                }
                if q.abs() > max_abs_v {
                    max_abs_v = q.abs();
                }
                scratch.values[s] = q;
            }
            if max_diff <= cfg.tolerance * max_abs_v {
                converged = true;
                break;
            }
        }
        if !converged {
            return Err(SolverError::NonConverged);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn best_action_at_state(
    graph: &CraftGraph,
    s: usize,
    lambda_time: f64,
    prev_act: u32,
    prev_v: f64,
    values: &[f64],
    safe: &[bool],
    dist: &[u32],
    desecration: &mut DesecrationScratch,
) -> (f64, u32) {
    let start = graph.start_state as usize;
    let mut best_q = f64::INFINITY;
    let mut best_act = ACTION_NONE;
    let mut best_dist = u32::MAX;

    let (a_start, a_end) = graph.state_action_range(s);
    for a_idx in a_start..a_end {
        let action = &graph.actions[a_idx as usize];
        if !action_is_safe(graph, action, safe) {
            continue;
        }
        let q = eval_action_q(graph, s, action, lambda_time, values, dist, desecration);
        let d = action_min_dist(graph, action, safe, dist);
        if is_better_q(q, d, a_idx, best_q, best_dist, best_act, prev_act) {
            best_q = q;
            best_act = a_idx;
            best_dist = d;
        }
    }

    if graph.salvage_value[s].is_finite() && safe[start] {
        let q = if start == s {
            let net = -graph.salvage_value[s] + lambda_time;
            if net < 0.0 {
                f64::NEG_INFINITY
            } else {
                net + values[s]
            }
        } else {
            -graph.salvage_value[s] + lambda_time + values[start]
        };
        let d = dist[start];
        if is_better_q(q, d, ACTION_SALVAGE, best_q, best_dist, best_act, prev_act) {
            best_q = q;
            best_act = ACTION_SALVAGE;
        }
    }

    // Preserve previous action only on machine-epsilon ties so tiny negative cycles are never swallowed.
    let rel_tie = 4.0 * f64::EPSILON * prev_v.abs();
    if prev_act != ACTION_NONE && (best_q - prev_v).abs() <= rel_tie && best_act != prev_act {
        let prev_q = if prev_act == ACTION_SALVAGE {
            -graph.salvage_value[s] + lambda_time + values[start]
        } else {
            eval_action_q(
                graph,
                s,
                &graph.actions[prev_act as usize],
                lambda_time,
                values,
                dist,
                desecration,
            )
        };
        if prev_q <= best_q + rel_tie {
            return (prev_q, prev_act);
        }
    }

    (best_q, best_act)
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn is_better_q(
    q: f64,
    d: u32,
    act: u32,
    best_q: f64,
    best_dist: u32,
    best_act: u32,
    prev_act: u32,
) -> bool {
    if best_act == ACTION_NONE {
        return true;
    }
    let scale = q.abs().max(best_q.abs());
    let tie = if scale.is_finite() {
        4.0 * f64::EPSILON * scale
    } else {
        0.0
    };
    if q < best_q - tie {
        return true;
    }
    if q > best_q + tie {
        return false;
    }
    if d != best_dist {
        return d < best_dist;
    }
    act == prev_act && best_act != prev_act
}

/// Visits every positive-support successor `next` of state `s` under `policy[s]` and `values`.
pub(crate) fn for_each_policy_successor<F: FnMut(usize)>(
    graph: &CraftGraph,
    s: usize,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    desecration: &mut DesecrationScratch,
    mut f: F,
) {
    if graph.is_goal[s] {
        return;
    }
    let act = policy[s];
    if act == ACTION_NONE {
        return;
    }
    if act == ACTION_SALVAGE {
        f(graph.start_state as usize);
        return;
    }
    let action = &graph.actions[act as usize];
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            for o in outcomes {
                if o.weight > 0.0 {
                    f(o.next_state as usize);
                }
            }
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            let (_, k) = desecration_action_probs_ranked(
                action.kind,
                outcomes,
                values,
                tie_ranks,
                false,
                desecration,
            );
            if k == 0 {
                return;
            }
            // Exact positive-probability support for both singleton and family-first grouped
            // Desecration actions (including Lich slot-1 guarantee and <=3-family cases).
            let probs = desecration.probs(outcomes.len());
            for (idx, o) in outcomes.iter().enumerate() {
                if probs[idx] > 0.0 {
                    f(o.next_state as usize);
                }
            }
        }
    }
}

/// Exact `R subseteq B` check: returns `true` iff every state reachable from `start_state` under
/// `policy` (with positive probability) has a directed positive-probability path to `GOAL`.
pub(crate) fn check_policy_proper(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    scratch.reachable[..n].fill(false);
    scratch.can_hit_goal[..n].fill(false);

    scratch.reachable[start] = true;
    scratch.bfs_queue[0] = start as u32;
    let mut head = 0usize;
    let mut tail = 1usize;

    while head < tail {
        let u = scratch.bfs_queue[head] as usize;
        head += 1;
        for_each_policy_successor(
            graph,
            u,
            policy,
            values,
            tie_ranks,
            &mut scratch.desecration,
            |v| {
                if !scratch.reachable[v] {
                    scratch.reachable[v] = true;
                    scratch.bfs_queue[tail] = v as u32;
                    tail += 1;
                }
            },
        );
    }

    for i in 0..tail {
        let u = scratch.bfs_queue[i] as usize;
        if graph.is_goal[u] {
            scratch.can_hit_goal[u] = true;
        }
    }

    let mut changed = true;
    while changed {
        changed = false;
        for i in 0..tail {
            let u = scratch.bfs_queue[i] as usize;
            if scratch.can_hit_goal[u] {
                continue;
            }
            let mut hits = false;
            for_each_policy_successor(
                graph,
                u,
                policy,
                values,
                tie_ranks,
                &mut scratch.desecration,
                |v| {
                    if scratch.can_hit_goal[v] {
                        hits = true;
                    }
                },
            );
            if hits {
                scratch.can_hit_goal[u] = true;
                changed = true;
            }
        }
    }

    for i in 0..tail {
        let u = scratch.bfs_queue[i] as usize;
        if !scratch.can_hit_goal[u] {
            return false;
        }
    }
    true
}

pub(crate) fn is_policy_proper_from_start(graph: &CraftGraph, scratch: &mut SolverScratch) -> bool {
    let policy_buf = core::mem::take(&mut scratch.policy);
    let values_buf = core::mem::take(&mut scratch.values);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let ok = check_policy_proper(graph, &policy_buf, &values_buf, Some(&dist_buf), scratch);
    scratch.policy = policy_buf;
    scratch.values = values_buf;
    scratch.dist = dist_buf;
    ok
}

/// Checks whether `scratch.bfs_queue[..trap_len]` contains any closed irreducible sink
/// policy-SCC certified to have strictly negative expected cycle cost `mu^T c < 0`.
fn trap_nodes_contain_negative_sink(
    graph: &CraftGraph,
    lambda_time: f64,
    trap_len: usize,
    scratch: &mut SolverScratch,
) -> bool {
    if trap_len == 0 {
        return false;
    }
    let n = graph.num_states();
    scratch.prev_values[..n].copy_from_slice(&scratch.values[..n]);

    cache_policy_desec_probs(
        graph,
        &scratch.bfs_queue[..trap_len],
        &scratch.policy,
        &scratch.prev_values,
        Some(&scratch.dist),
        &mut scratch.policy_desec_offsets,
        &mut scratch.policy_desec_probs,
        &mut scratch.desecration,
    );

    let bfs_buf = core::mem::take(&mut scratch.bfs_queue);
    let policy_buf = core::mem::take(&mut scratch.policy);
    let prev_buf = core::mem::take(&mut scratch.prev_values);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let p_scc_count = compute_policy_sccs(
        graph,
        &bfs_buf[..trap_len],
        &policy_buf,
        &prev_buf,
        Some(&dist_buf),
        scratch,
    );
    scratch.bfs_queue = bfs_buf;
    scratch.policy = policy_buf;
    scratch.prev_values = prev_buf;
    scratch.dist = dist_buf;

    for p_idx in 0..p_scc_count {
        let ps_start = scratch.policy_scc_offsets[p_idx] as usize;
        let ps_end = scratch.policy_scc_offsets[p_idx + 1] as usize;
        let ps_len = ps_end - ps_start;
        if ps_len == 0 {
            continue;
        }
        if ps_len == 1 {
            let s = scratch.policy_scc_nodes[ps_start] as usize;
            if !graph.is_goal[s]
                && is_pure_negative_self_loop(
                    graph,
                    s,
                    scratch.policy[s],
                    lambda_time,
                    &scratch.prev_values,
                    &scratch.dist,
                    &mut scratch.desecration,
                )
            {
                return true;
            }
            continue;
        }

        scratch.reachable[..n].fill(false);
        for pos in ps_start..ps_end {
            scratch.reachable[scratch.policy_scc_nodes[pos] as usize] = true;
        }
        if !policy_scc_has_exit(graph, ps_start, ps_end, scratch)
            && is_closed_policy_scc_strictly_negative(graph, lambda_time, ps_start, ps_end, scratch)
        {
            return true;
        }
    }
    false
}

/// Checks whether the current SCC contains a closed recurrent trap under `scratch.policy`
/// with a certified strictly negative closed sink policy-SCC.
fn scc_has_negative_trap(
    graph: &CraftGraph,
    lambda_time: f64,
    scc_start: usize,
    scc_end: usize,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    scratch.reachable[..n].fill(false);
    scratch.can_hit_goal[..n].fill(true);

    for pos in scc_start..scc_end {
        let u = scratch.scc_nodes[pos] as usize;
        scratch.reachable[u] = true;
        scratch.can_hit_goal[u] = graph.is_goal[u];
    }

    let mut changed = true;
    while changed {
        changed = false;
        for pos in scc_start..scc_end {
            let u = scratch.scc_nodes[pos] as usize;
            if scratch.can_hit_goal[u] {
                continue;
            }
            let mut exits = false;
            for_each_policy_successor(
                graph,
                u,
                &scratch.policy,
                &scratch.values,
                Some(&scratch.dist),
                &mut scratch.desecration,
                |v| {
                    if !scratch.reachable[v] || scratch.can_hit_goal[v] {
                        exits = true;
                    }
                },
            );
            if exits {
                scratch.can_hit_goal[u] = true;
                changed = true;
            }
        }
    }

    let mut trap_len = 0usize;
    for pos in scc_start..scc_end {
        let u = scratch.scc_nodes[pos] as usize;
        if !scratch.can_hit_goal[u] && !graph.is_goal[u] {
            scratch.bfs_queue[trap_len] = u as u32;
            trap_len += 1;
        }
    }
    trap_nodes_contain_negative_sink(graph, lambda_time, trap_len, scratch)
}

/// Evaluates expected cumulative cost `(I - P_pi) v = r` for a fixed policy `(policy, ranking_values,
/// tie_ranks, entropic_theta)` across EVERY state in `0..n` with a valid finite policy entry,
/// storing results in `out_values` (`f64::INFINITY` for dead-end / improper states) with **0 heap allocations**.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn evaluate_fixed_policy_values(
    graph: &CraftGraph,
    policy: &[u32],
    ranking_values: &[f64],
    tie_ranks: &[u32],
    entropic_theta: Option<f64>,
    custom_step_costs: Option<&[f64]>,
    allow_negative: bool,
    scratch: &mut SolverScratch,
    out_values: &mut [f64],
) {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    out_values[..n].fill(f64::INFINITY);
    scratch.values[..n].fill(f64::INFINITY);

    let mut active_len = 0usize;
    for s in 0..n {
        scratch.policy[s] = policy[s];
        scratch.prev_values[s] = ranking_values[s];
        scratch.dist[s] = tie_ranks[s];
        if graph.is_goal[s] {
            scratch.values[s] = 0.0;
            scratch.scc_nodes[active_len] = s as u32;
            active_len += 1;
        } else if policy[s] != ACTION_NONE && ranking_values[s].is_finite() {
            scratch.scc_nodes[active_len] = s as u32;
            active_len += 1;
        }
    }

    if active_len == 0 {
        return;
    }

    cache_policy_desec_probs_with_theta(
        graph,
        &scratch.scc_nodes[..active_len],
        policy,
        ranking_values,
        Some(tie_ranks),
        entropic_theta,
        &mut scratch.policy_desec_offsets,
        &mut scratch.policy_desec_probs,
        &mut scratch.desecration,
    );

    let scc_buf = core::mem::take(&mut scratch.scc_nodes);
    let p_scc_count = compute_policy_sccs(
        graph,
        &scc_buf[..active_len],
        policy,
        ranking_values,
        Some(tie_ranks),
        scratch,
    );
    scratch.scc_nodes = scc_buf;

    let mut try_hub_cut = true;
    for p_idx in 0..p_scc_count {
        let ps_start = scratch.policy_scc_offsets[p_idx] as usize;
        let ps_end = scratch.policy_scc_offsets[p_idx + 1] as usize;
        let ps_len = ps_end - ps_start;
        if ps_len == 0 {
            continue;
        }
        if ps_len == 1 {
            let s = scratch.policy_scc_nodes[ps_start] as usize;
            if graph.is_goal[s] {
                scratch.values[s] = 0.0;
                continue;
            }
            let act = scratch.policy[s];
            if act == ACTION_NONE {
                scratch.values[s] = f64::INFINITY;
                continue;
            }
            if act == ACTION_SALVAGE {
                let c = custom_step_costs.map_or_else(|| -graph.salvage_value[s], |sc| sc[s]);
                if start != s && scratch.values[start].is_finite() {
                    let q = c + scratch.values[start];
                    scratch.values[s] = if q.is_finite() { q } else { f64::INFINITY };
                } else {
                    scratch.values[s] = f64::INFINITY;
                }
                continue;
            }
            match eval_action_q_cached_proper(
                graph,
                s,
                &graph.actions[act as usize],
                0.0,
                custom_step_costs,
                scratch,
            ) {
                SingletonEval::Value(q) => scratch.values[s] = q,
                SingletonEval::NegativeSelfLoop | SingletonEval::Fallback => {
                    scratch.values[s] = f64::INFINITY;
                }
            }
            continue;
        }

        scratch.reachable[..n].fill(false);
        for pos in ps_start..ps_end {
            scratch.reachable[scratch.policy_scc_nodes[pos] as usize] = true;
        }
        if !policy_scc_has_exit(graph, ps_start, ps_end, scratch) {
            for pos in ps_start..ps_end {
                scratch.values[scratch.policy_scc_nodes[pos] as usize] = f64::INFINITY;
            }
            continue;
        }

        let hub_ok = try_hub_cut
            && select_policy_hub(graph, ps_start, ps_end, scratch).is_some_and(|hub| {
                evaluate_policy_hub_cut(
                    graph,
                    0.0,
                    custom_step_costs,
                    ps_start,
                    ps_end,
                    hub,
                    scratch,
                )
            });
        if hub_ok {
            continue;
        }
        let bicg_ok = evaluate_policy_bicgstab(
            graph,
            0.0,
            custom_step_costs,
            ps_start,
            ps_end,
            allow_negative,
            scratch,
        );
        if !bicg_ok {
            for pos in ps_start..ps_end {
                scratch.values[scratch.policy_scc_nodes[pos] as usize] = f64::INFINITY;
            }
            continue;
        }
        if ps_len > 256 {
            try_hub_cut = false;
        }
    }

    out_values[..n].copy_from_slice(&scratch.values[..n]);
}

fn has_negative_cycle_on_trap(
    graph: &CraftGraph,
    lambda_time: f64,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let mut trap_len = 0usize;
    for u in 0..n {
        if scratch.reachable[u] && !scratch.can_hit_goal[u] && !graph.is_goal[u] {
            scratch.bfs_queue[trap_len] = u as u32;
            trap_len += 1;
        }
    }
    trap_nodes_contain_negative_sink(graph, lambda_time, trap_len, scratch)
}

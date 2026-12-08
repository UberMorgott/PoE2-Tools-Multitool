use crate::desecration::{DesecrationScratch, desecration_winner_probs_ranked};
use crate::graph::{ACTION_NONE, ACTION_SALVAGE, Action, ActionKind, CraftGraph, SolverError};
use crate::scratch::{SolverScratch, TarjanFrame};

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

    evaluate_initial_policy(graph, lambda_time, cfg, scc_count, scratch)?;

    // 4. Reverse-topological Gauss-Seidel Bellman optimality sweeps over each SCC.
    let mut total_iters = 0u32;
    for scc_idx in 0..scc_count {
        let scc_start = scratch.scc_offsets[scc_idx] as usize;
        let scc_end = scratch.scc_offsets[scc_idx + 1] as usize;
        let iters = solve_scc(graph, lambda_time, cfg, scc_start, scc_end, scratch)?;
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

fn solve_scc(
    graph: &CraftGraph,
    lambda_time: f64,
    cfg: SspConfig,
    scc_start: usize,
    scc_end: usize,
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

    let mut iters = 0u32;
    let mut converged = false;
    let mut neg_drift_streak = 0u32;
    let mut prev_min_scc = f64::INFINITY;

    for iter in 0..cfg.max_iters {
        iters = iters.saturating_add(1);
        let mut max_diff = 0.0f64;
        let mut max_abs_v = 0.0f64;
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
                    return Err(SolverError::UnboundedSalvageCycle);
                }
                return Err(SolverError::GoalUnreachable);
            }

            let diff = (best_q - old_v).abs();
            if diff > max_diff {
                max_diff = diff;
            }
            scratch.values[s] = best_q;
            scratch.policy[s] = best_act;
            if best_q < cur_min_scc {
                cur_min_scc = best_q;
            }
            if best_q.abs() > max_abs_v {
                max_abs_v = best_q.abs();
            }
        }

        // Strict convergence check: allow scaling for large values, but never terminate early
        // when values are still actively drifting down on a tiny negative cycle.
        let eff_tol = cfg.tolerance * max_abs_v.max(1e-12);
        let effective_bound = cfg.tolerance.min(eff_tol.max(1e-15));
        if max_diff <= effective_bound {
            // Confirm no greedy trap with strictly negative drift is hiding below tolerance.
            if cur_min_scc < prev_min_scc
                && scc_has_negative_trap(graph, lambda_time, scc_start, scc_end, scratch)
            {
                return Err(SolverError::UnboundedSalvageCycle);
            }
            converged = true;
            break;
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
        if neg_drift_streak > 0
            && scc_has_negative_trap(graph, lambda_time, scc_start, scc_end, scratch)
        {
            return Err(SolverError::UnboundedSalvageCycle);
        }
        return Err(SolverError::NonConverged);
    }

    Ok(iters)
}

#[inline]
fn action_is_safe(graph: &CraftGraph, action: &Action, safe: &[bool]) -> bool {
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
        ActionKind::DesecrationChoose3 => {
            let mut pos_safe = 0usize;
            let mut pos_unsafe = 0usize;
            for o in outcomes {
                if o.weight > 0.0 {
                    if safe[o.next_state as usize] {
                        pos_safe += 1;
                    } else {
                        pos_unsafe += 1;
                    }
                }
            }
            pos_safe > 0 && pos_unsafe < 3
        }
    }
}

#[inline]
fn action_min_dist(graph: &CraftGraph, action: &Action, safe: &[bool], dist: &[u32]) -> u32 {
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

fn compute_safe_region_and_initial_policy(graph: &CraftGraph, scratch: &mut SolverScratch) {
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

fn compute_tarjan_sccs(graph: &CraftGraph, scratch: &mut SolverScratch) -> usize {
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
        if !action_is_safe(graph, action, safe) {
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
        ActionKind::DesecrationChoose3 => {
            desecration_winner_probs_ranked(outcomes, values, Some(dist), false, desecration);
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

/// Evaluates raw one-step Bellman Q(s, a) WITHOUT self-loop elimination (used for exact Jacobi
/// negative-cycle certificates).
#[inline]
fn eval_action_q_one_step(
    graph: &CraftGraph,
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
            let mut sum_w = 0.0f64;
            let mut acc = 0.0f64;
            for o in outcomes {
                if o.weight > 0.0 {
                    let v = values[o.next_state as usize];
                    if !v.is_finite() {
                        return v;
                    }
                    sum_w += o.weight;
                    acc += o.weight * v;
                }
            }
            step_cost + acc / sum_w
        }
        ActionKind::DesecrationChoose3 => {
            step_cost
                + desecration_winner_probs_ranked(outcomes, values, Some(dist), false, desecration)
                    .0
        }
    }
}

fn evaluate_initial_policy(
    graph: &CraftGraph,
    lambda_time: f64,
    cfg: SspConfig,
    scc_count: usize,
    scratch: &mut SolverScratch,
) -> Result<(), SolverError> {
    let start = graph.start_state as usize;

    for scc_idx in 0..scc_count {
        let scc_start = scratch.scc_offsets[scc_idx] as usize;
        let scc_end = scratch.scc_offsets[scc_idx + 1] as usize;
        let mut converged = false;
        for _ in 0..cfg.max_iters {
            let mut max_diff = 0.0f64;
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
                    eval_action_q(
                        graph,
                        s,
                        &graph.actions[act as usize],
                        lambda_time,
                        &scratch.values,
                        &scratch.dist,
                        &mut scratch.desecration,
                    )
                };
                if !q.is_finite() {
                    return Err(SolverError::GoalUnreachable);
                }
                let diff = (q - scratch.values[s]).abs();
                if diff > max_diff {
                    max_diff = diff;
                }
                scratch.values[s] = q;
            }
            if max_diff <= cfg.tolerance {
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
fn is_better_q(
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
        ActionKind::DesecrationChoose3 => {
            let (_, k) =
                desecration_winner_probs_ranked(outcomes, values, tie_ranks, false, desecration);
            if k == 0 {
                return;
            }
            let sorted = desecration.sorted_indices(k);
            if k <= 3 {
                f(outcomes[sorted[k - 1]].next_state as usize);
            } else {
                for &orig_idx in &sorted[2..k] {
                    f(outcomes[orig_idx].next_state as usize);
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

fn is_policy_proper_from_start(graph: &CraftGraph, scratch: &mut SolverScratch) -> bool {
    let policy_buf = core::mem::take(&mut scratch.policy);
    let values_buf = core::mem::take(&mut scratch.values);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let ok = check_policy_proper(graph, &policy_buf, &values_buf, Some(&dist_buf), scratch);
    scratch.policy = policy_buf;
    scratch.values = values_buf;
    scratch.dist = dist_buf;
    ok
}

/// Checks whether the current SCC contains a closed recurrent trap under `scratch.policy`
/// with a strict negative-cost certificate (`forall u in T: Q(u) <= V[u]` and `exists u in T: Q(u) < V[u]`).
fn scc_has_negative_trap(
    graph: &CraftGraph,
    lambda_time: f64,
    scc_start: usize,
    scc_end: usize,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;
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

    // Verify exact one-step Jacobi Bellman inequality on the closed trap T:
    // if Q(u, pi[u], V) <= V[u] for all u in T and strictly < for at least one u in T,
    // then for any stationary distribution mu on T, mu^T c = mu^T (Q - V) < 0 (proven negative cycle).
    let mut has_trap = false;
    let mut all_non_increasing = true;
    let mut any_strict_neg = false;
    for pos in scc_start..scc_end {
        let u = scratch.scc_nodes[pos] as usize;
        if scratch.can_hit_goal[u] || graph.is_goal[u] {
            continue;
        }
        has_trap = true;
        let act = scratch.policy[u];
        let q = if act == ACTION_SALVAGE {
            -graph.salvage_value[u] + lambda_time + scratch.values[start]
        } else if act == ACTION_NONE {
            all_non_increasing = false;
            continue;
        } else {
            eval_action_q_one_step(
                graph,
                &graph.actions[act as usize],
                lambda_time,
                &scratch.values,
                &scratch.dist,
                &mut scratch.desecration,
            )
        };
        let resid = q - scratch.values[u];
        if resid > 0.0 {
            all_non_increasing = false;
        } else if resid < 0.0 {
            any_strict_neg = true;
        }
    }

    has_trap && all_non_increasing && any_strict_neg
}

fn has_negative_cycle_on_trap(
    graph: &CraftGraph,
    lambda_time: f64,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    let mut has_trap = false;
    let mut all_non_increasing = true;
    let mut any_strict_neg = false;

    for u in 0..n {
        if !scratch.reachable[u] || scratch.can_hit_goal[u] || graph.is_goal[u] {
            continue;
        }
        has_trap = true;
        let act = scratch.policy[u];
        let q = if act == ACTION_SALVAGE {
            -graph.salvage_value[u] + lambda_time + scratch.values[start]
        } else if act == ACTION_NONE {
            all_non_increasing = false;
            continue;
        } else {
            eval_action_q_one_step(
                graph,
                &graph.actions[act as usize],
                lambda_time,
                &scratch.values,
                &scratch.dist,
                &mut scratch.desecration,
            )
        };
        let resid = q - scratch.values[u];
        if resid > 0.0 {
            all_non_increasing = false;
        } else if resid < 0.0 {
            any_strict_neg = true;
        }
    }

    has_trap && all_non_increasing && any_strict_neg
}

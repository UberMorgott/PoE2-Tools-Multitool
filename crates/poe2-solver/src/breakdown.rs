use crate::desecration::desecration_action_probs_ranked;
use crate::graph::{ACTION_NONE, ACTION_SALVAGE, ActionKind, CraftGraph, SolverError};
use crate::scratch::SolverScratch;
use crate::ssp::{
    cache_policy_desec_probs_with_theta, check_policy_proper, compute_policy_sccs,
    for_each_policy_successor, validate_policy,
};

/// Scalar totals returned by currency breakdown computation (zero heap allocations).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct BreakdownSummary {
    /// Exact expected currency cost from `start_state` (including salvage credits).
    pub expected_currency_cost: f64,
    /// Exact expected number of crafting steps (including salvage resets) from `start_state`.
    pub expected_steps: f64,
    /// Forward-push sweeps executed.
    pub iterations: u32,
}

/// Solves `(I - P_pi^T) v = e_start` iteratively in `scratch` (0 heap allocations) and
/// accumulates exact expected consumption for every currency ID into `out_totals`.
///
/// Validates `policy` ownership/bounds before reading. Uses `scratch.values` and `scratch.dist`
/// (from the preceding [`crate::solve_ssp`] call) for any `DesecrationChoose3` actions; use
/// [`compute_currency_breakdown_with_values`] to pass explicit values/ranks alongside an external policy.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, `out_totals` is too short, `policy` is invalid
/// or improper, or the visit-count solver fails to converge.
pub fn compute_currency_breakdown(
    graph: &CraftGraph,
    policy: &[u32],
    scratch: &mut SolverScratch,
    out_totals: &mut [f64],
) -> Result<BreakdownSummary, SolverError> {
    graph.validate()?;
    validate_policy(graph, policy)?;
    if out_totals.len() < graph.num_currencies() {
        return Err(SolverError::InvalidInput(
            "out_totals slice shorter than num_currencies",
        ));
    }
    if !scratch.can_fit_graph(graph) {
        return Err(SolverError::ScratchTooSmall);
    }

    let values_buf = core::mem::take(&mut scratch.values);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let res = compute_breakdown_core(
        graph,
        policy,
        &values_buf,
        Some(&dist_buf),
        None,
        scratch,
        out_totals,
    );
    scratch.values = values_buf;
    scratch.dist = dist_buf;
    res
}

/// Evaluates an external `(policy, values, tie_ranks)` tuple with **0 heap allocations**.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, `policy`/`values` are invalid or improper,
/// or the visit-count solver fails to converge.
pub fn compute_currency_breakdown_with_values(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
    out_totals: &mut [f64],
) -> Result<BreakdownSummary, SolverError> {
    graph.validate()?;
    validate_policy(graph, policy)?;
    let n = graph.num_states();
    if values.len() < n {
        return Err(SolverError::InvalidInput(
            "values slice shorter than num_states",
        ));
    }
    if let Some(ranks) = tie_ranks
        && ranks.len() < n
    {
        return Err(SolverError::InvalidInput(
            "tie_ranks slice shorter than num_states",
        ));
    }
    if out_totals.len() < graph.num_currencies() {
        return Err(SolverError::InvalidInput(
            "out_totals slice shorter than num_currencies",
        ));
    }
    if !scratch.can_fit_graph(graph) {
        return Err(SolverError::ScratchTooSmall);
    }

    compute_breakdown_core(graph, policy, values, tie_ranks, None, scratch, out_totals)
}

/// Zero-copy convenience variant that evaluates `scratch.policy`, `scratch.values`, and
/// `scratch.dist` directly from the most recent [`crate::solve_ssp`] call with **0 heap allocations**.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, `out_totals` is too short, `policy` is improper,
/// or the visit-count solver fails to converge.
pub fn compute_currency_breakdown_from_scratch(
    graph: &CraftGraph,
    scratch: &mut SolverScratch,
    out_totals: &mut [f64],
) -> Result<BreakdownSummary, SolverError> {
    compute_currency_breakdown_from_scratch_with_theta(graph, None, scratch, out_totals)
}

/// Zero-copy breakdown variant that also supports entropic `DesecrationChoose3Echo` stopping
/// for policies solved by [`crate::solve_risk_sensitive_ssp`] with **0 heap allocations**.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, `out_totals` is too short, `policy` is improper,
/// or the visit-count solver fails to converge.
pub fn compute_currency_breakdown_from_scratch_with_theta(
    graph: &CraftGraph,
    entropic_theta: Option<f64>,
    scratch: &mut SolverScratch,
    out_totals: &mut [f64],
) -> Result<BreakdownSummary, SolverError> {
    graph.validate()?;
    if out_totals.len() < graph.num_currencies() {
        return Err(SolverError::InvalidInput(
            "out_totals slice shorter than num_currencies",
        ));
    }
    if !scratch.can_fit_graph(graph) {
        return Err(SolverError::ScratchTooSmall);
    }

    let policy_buf = core::mem::take(&mut scratch.policy);
    let values_buf = core::mem::take(&mut scratch.values);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let res = validate_policy(graph, &policy_buf).and_then(|()| {
        compute_breakdown_core(
            graph,
            &policy_buf,
            &values_buf,
            Some(&dist_buf),
            entropic_theta,
            scratch,
            out_totals,
        )
    });
    scratch.policy = policy_buf;
    scratch.values = values_buf;
    scratch.dist = dist_buf;
    res
}

/// Computes exact expected visit counts `v = (I - P_π^T)^{-1} e_start` into `scratch.visits[..n]`
/// using the policy, values, and tie ranks currently stored in `scratch`, with **0 heap allocations**.
pub(crate) fn compute_policy_visit_counts_from_scratch(
    graph: &CraftGraph,
    scratch: &mut SolverScratch,
) -> Result<(), SolverError> {
    if !scratch.can_fit_graph(graph) {
        return Err(SolverError::ScratchTooSmall);
    }
    let policy_buf = core::mem::take(&mut scratch.policy);
    let values_buf = core::mem::take(&mut scratch.values);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let res = (|| -> Result<(), SolverError> {
        let n = graph.num_states();
        if !check_policy_proper(graph, &policy_buf, &values_buf, Some(&dist_buf), scratch) {
            return Err(SolverError::ImproperPolicy);
        }
        let mut active_len = 0usize;
        for s in 0..n {
            if scratch.reachable[s] && !graph.is_goal[s] {
                scratch.bfs_queue[active_len] = s as u32;
                active_len += 1;
            }
        }
        cache_policy_desec_probs_with_theta(
            graph,
            &scratch.bfs_queue[..active_len],
            &policy_buf,
            &values_buf,
            Some(&dist_buf),
            None,
            &mut scratch.policy_desec_offsets,
            &mut scratch.policy_desec_probs,
            &mut scratch.desecration,
        );
        let _ = compute_visits_policy_sccs(
            graph,
            active_len,
            &policy_buf,
            &values_buf,
            Some(&dist_buf),
            scratch,
        )?;
        Ok(())
    })();
    scratch.policy = policy_buf;
    scratch.values = values_buf;
    scratch.dist = dist_buf;
    res
}

#[allow(clippy::too_many_lines)]
fn compute_breakdown_core(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    entropic_theta: Option<f64>,
    scratch: &mut SolverScratch,
    out_totals: &mut [f64],
) -> Result<BreakdownSummary, SolverError> {
    let n = graph.num_states();

    if !check_policy_proper(graph, policy, values, tie_ranks, scratch) {
        return Err(SolverError::ImproperPolicy);
    }

    // Pre-cache DesecrationChoose3 / DesecrationChoose3Echo winner probabilities ONCE for all
    // reachable non-goal states.
    let mut active_len = 0usize;
    for s in 0..n {
        if scratch.reachable[s] && !graph.is_goal[s] {
            scratch.bfs_queue[active_len] = s as u32;
            active_len += 1;
        }
    }
    cache_policy_desec_probs_with_theta(
        graph,
        &scratch.bfs_queue[..active_len],
        policy,
        values,
        tie_ranks,
        entropic_theta,
        &mut scratch.policy_desec_offsets,
        &mut scratch.policy_desec_probs,
        &mut scratch.desecration,
    );

    let iters = compute_visits_policy_sccs(graph, active_len, policy, values, tie_ranks, scratch)?;

    out_totals.fill(0.0);
    let mut expected_currency_cost = 0.0f64;
    let mut expected_steps = 0.0f64;

    for s in 0..n {
        if graph.is_goal[s] {
            continue;
        }
        let v = scratch.visits[s];
        if v == 0.0 {
            continue;
        }
        expected_steps += v;
        let act = policy[s];
        if act == ACTION_SALVAGE {
            expected_currency_cost -= v * graph.salvage_value[s];
        } else if act != ACTION_NONE {
            let action = &graph.actions[act as usize];
            out_totals[action.currency_id.as_usize()] += v * action.currency_qty;
            expected_currency_cost += v * graph.action_cost(action);
        }
    }

    Ok(BreakdownSummary {
        expected_currency_cost,
        expected_steps,
        iterations: iters,
    })
}

/// Exact 1-step analytic self-loop elimination for a singleton policy-SCC `{s}`.
#[allow(clippy::too_many_arguments)]
fn push_singleton_scc(
    graph: &CraftGraph,
    s: usize,
    act: u32,
    mass: f64,
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    visits: &mut [f64],
    downstream_inflow: &mut [f64],
    desec_offsets: &[u32],
    desec_probs: &[f64],
    desecration: &mut crate::desecration::DesecrationScratch,
) -> Result<(), SolverError> {
    if act == ACTION_NONE {
        return Err(SolverError::ImproperPolicy);
    }
    let start = graph.start_state as usize;
    if act == ACTION_SALVAGE {
        if start == s {
            return Err(SolverError::ImproperPolicy);
        }
        visits[s] += mass;
        if !graph.is_goal[start] {
            downstream_inflow[start] += mass;
        }
        return Ok(());
    }

    let action = &graph.actions[act as usize];
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            let mut self_w = 0.0f64;
            let mut exit_w = 0.0f64;
            for o in outcomes {
                if o.weight > 0.0 {
                    if o.next_state as usize == s {
                        self_w += o.weight;
                    } else {
                        exit_w += o.weight;
                    }
                }
            }
            if exit_w <= 0.0 {
                return Err(SolverError::ImproperPolicy);
            }
            visits[s] += mass * (1.0 + self_w / exit_w);
            for o in outcomes {
                let next = o.next_state as usize;
                if o.weight > 0.0 && next != s && !graph.is_goal[next] {
                    downstream_inflow[next] += mass * (o.weight / exit_w);
                }
            }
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
                    values,
                    tie_ranks,
                    false,
                    desecration,
                );
                desecration.probs(outcomes.len())
            } else {
                let start_i = off as usize;
                &desec_probs[start_i..start_i + outcomes.len()]
            };
            let mut self_p = 0.0f64;
            let mut exit_p = 0.0f64;
            for (idx, o) in outcomes.iter().enumerate() {
                let p = probs[idx];
                if p > 0.0 {
                    if o.next_state as usize == s {
                        self_p += p;
                    } else {
                        exit_p += p;
                    }
                }
            }
            if exit_p <= 0.0 {
                return Err(SolverError::ImproperPolicy);
            }
            visits[s] += mass * (1.0 + self_p / exit_p);
            for (idx, o) in outcomes.iter().enumerate() {
                let next = o.next_state as usize;
                let p = probs[idx];
                if p > 0.0 && next != s && !graph.is_goal[next] {
                    downstream_inflow[next] += mass * (p / exit_p);
                }
            }
        }
    }
    Ok(())
}

/// Forward-topological Policy-SCC exact visit-count solver for `(I - P_pi^T) v = e_start`.
///
/// Decomposes the fixed policy into policy-SCCs and solves each SCC in forward topological order:
/// - Singleton SCCs: exact 1-step analytic self-loop elimination (`0` iterations).
/// - Single-hub SCCs: exact renewal hub-cut (`visits_h = entry_h / exit_out_c`, requiring exact
///   `remaining == 0.0`), preserving 15-digit precision even for `1e-15` entry into `1e-18` loops.
/// - Multi-hub SCCs: per-SCC normalized `BiCGSTAB` on `(D^{-1}(I - P_C))^T y_norm = inflow_norm`,
///   verifying strict mass conservation (`|exited_norm - 1.0| <= 1e-6`) independent of action costs
///   or `values` so rare inflows into ill-conditioned multi-cycle SCCs are never silently dropped.
///
/// Zero heap allocations.
#[allow(clippy::too_many_lines)]
fn compute_visits_policy_sccs(
    graph: &CraftGraph,
    active_len: usize,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
) -> Result<u32, SolverError> {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    if graph.is_goal[start] {
        scratch.visits[..n].fill(0.0);
        return Ok(0);
    }

    let bfs_buf = core::mem::take(&mut scratch.bfs_queue);
    let p_scc_count = compute_policy_sccs(
        graph,
        &bfs_buf[..active_len],
        policy,
        values,
        tie_ranks,
        scratch,
    );
    scratch.bfs_queue = bfs_buf;

    // `bicg_rhs` holds inflow mass into each state from earlier SCCs (`inflow[start] = 1.0`).
    scratch.bicg_rhs[..n].fill(0.0);
    scratch.bicg_rhs[start] = 1.0;
    scratch.visits[..n].fill(0.0);
    let mut total_iters = 0u32;

    // Reverse of Tarjan's emission order = exact forward topological order (start -> GOAL).
    for p_idx in (0..p_scc_count).rev() {
        let ps_start = scratch.policy_scc_offsets[p_idx] as usize;
        let ps_end = scratch.policy_scc_offsets[p_idx + 1] as usize;
        let ps_len = ps_end - ps_start;
        if ps_len == 0 {
            continue;
        }

        let mut total_inflow = 0.0f64;
        for pos in ps_start..ps_end {
            total_inflow += scratch.bicg_rhs[scratch.policy_scc_nodes[pos] as usize];
        }
        if total_inflow <= 0.0 {
            continue;
        }

        if ps_len == 1 {
            let s = scratch.policy_scc_nodes[ps_start] as usize;
            let mass = scratch.bicg_rhs[s];
            push_singleton_scc(
                graph,
                s,
                policy[s],
                mass,
                values,
                tie_ranks,
                &mut scratch.visits,
                &mut scratch.bicg_rhs,
                &scratch.policy_desec_offsets,
                &scratch.policy_desec_probs,
                &mut scratch.desecration,
            )?;
            continue;
        }

        if let Some(scc_iters) =
            compute_scc_visits_hub_cut(graph, ps_start, ps_end, policy, values, tie_ranks, scratch)?
        {
            total_iters = total_iters.saturating_add(scc_iters);
        } else if let Some(bicg_iters) = compute_scc_visits_bicgstab(
            graph,
            ps_start,
            ps_end,
            total_inflow,
            policy,
            values,
            tie_ranks,
            scratch,
        )? {
            total_iters = total_iters.saturating_add(bicg_iters);
        } else {
            return Err(SolverError::NonConverged);
        }
    }

    Ok(total_iters)
}

/// Exact 1-hub renewal solver for a single policy-SCC `policy_scc_nodes[ps_start..ps_end]`.
/// Reads inflow mass from `scratch.bicg_rhs`, writes exact visits into `scratch.visits`, and
/// propagates exact exiting mass into downstream SCCs in `scratch.bicg_rhs`.
#[allow(clippy::too_many_lines)]
fn compute_scc_visits_hub_cut(
    graph: &CraftGraph,
    ps_start: usize,
    ps_end: usize,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
) -> Result<Option<u32>, SolverError> {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    // Mark membership in this policy-SCC in `can_hit_goal` and count in-degrees in `tarjan_lowlink`.
    scratch.can_hit_goal[..n].fill(false);
    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        scratch.can_hit_goal[u] = true;
        scratch.tarjan_lowlink[u] = 0;
    }

    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[u] {
            continue;
        }
        for_each_policy_successor(
            graph,
            u,
            policy,
            values,
            tie_ranks,
            &mut scratch.desecration,
            |v| {
                if v != u && scratch.can_hit_goal[v] {
                    scratch.tarjan_lowlink[v] = scratch.tarjan_lowlink[v].saturating_add(1);
                }
            },
        );
    }

    let mut best_hub: Option<usize> = None;
    let mut best_deg = 0u32;
    for pos in ps_start..ps_end {
        let u = scratch.policy_scc_nodes[pos] as usize;
        let deg = scratch.tarjan_lowlink[u];
        if deg > best_deg || (deg == best_deg && deg > 0 && best_hub.is_none_or(|b| u < b)) {
            best_deg = deg;
            best_hub = Some(u);
        }
    }
    let Some(hub) = best_hub else {
        return Ok(None);
    };

    let mut iters = 0u32;

    // Phase 1: push inflow of non-`hub` states inside this SCC while trapping `hub` (`entry_h`)
    // and exits out of this SCC (`exit_pre`), requiring exact `remaining == 0.0`.
    let mut entry_h = scratch.bicg_rhs[hub];
    let mut exit_pre = 0.0f64;
    let mut any_non_hub = false;
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        scratch.bicg_x[s] = 0.0; // `bicg_x` stores pre-hub visits inside this SCC
        if s == hub {
            scratch.residual[s] = 0.0;
        } else {
            let m = scratch.bicg_rhs[s];
            scratch.residual[s] = m;
            if m > 0.0 {
                any_non_hub = true;
            }
        }
        scratch.next_residual[s] = 0.0;
    }

    if any_non_hub {
        let mut p1_conv = false;
        for _ in 0..64u32 {
            iters = iters.saturating_add(1);
            for pos in ps_start..ps_end {
                scratch.next_residual[scratch.policy_scc_nodes[pos] as usize] = 0.0;
            }
            let mut remaining = 0.0f64;
            for pos in ps_start..ps_end {
                let s = scratch.policy_scc_nodes[pos] as usize;
                let mass = scratch.residual[s];
                if mass == 0.0 || s == hub {
                    continue;
                }
                remaining += push_state_mass_in_scc(
                    graph,
                    s,
                    policy[s],
                    mass,
                    values,
                    tie_ranks,
                    hub,
                    true,
                    &scratch.can_hit_goal,
                    &mut scratch.bicg_x,
                    &mut scratch.next_residual,
                    &mut entry_h,
                    &mut exit_pre,
                    &scratch.policy_desec_offsets,
                    &scratch.policy_desec_probs,
                    &mut scratch.desecration,
                )?;
            }
            for pos in ps_start..ps_end {
                let s = scratch.policy_scc_nodes[pos] as usize;
                scratch.residual[s] = scratch.next_residual[s];
            }
            if remaining == 0.0 {
                p1_conv = true;
                break;
            }
        }
        if !p1_conv {
            return Ok(None);
        }
    }

    // Phase 2: single raw step out of `hub` (no self-loop elimination), then propagate inside
    // this SCC trapping returns to `hub` and exits out of this SCC (`exit_out_c`).
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        scratch.prev_values[s] = 0.0; // `visits_cycle`
        scratch.residual[s] = 0.0;
        scratch.next_residual[s] = 0.0;
    }

    let mut visits_h = 0.0f64;
    if entry_h > 0.0 {
        let mut ret_h = 0.0f64;
        let mut exit_out_c = 0.0f64;
        let mut rem_init = push_state_mass_in_scc(
            graph,
            hub,
            policy[hub],
            1.0,
            values,
            tie_ranks,
            hub,
            false,
            &scratch.can_hit_goal,
            &mut scratch.prev_values,
            &mut scratch.residual,
            &mut ret_h,
            &mut exit_out_c,
            &scratch.policy_desec_offsets,
            &scratch.policy_desec_probs,
            &mut scratch.desecration,
        )?;

        let mut p2_conv = rem_init == 0.0;
        if !p2_conv {
            for _ in 0..64u32 {
                iters = iters.saturating_add(1);
                for pos in ps_start..ps_end {
                    scratch.next_residual[scratch.policy_scc_nodes[pos] as usize] = 0.0;
                }
                let mut remaining = 0.0f64;
                for pos in ps_start..ps_end {
                    let s = scratch.policy_scc_nodes[pos] as usize;
                    let mass = scratch.residual[s];
                    if mass == 0.0 || s == hub {
                        continue;
                    }
                    remaining += push_state_mass_in_scc(
                        graph,
                        s,
                        policy[s],
                        mass,
                        values,
                        tie_ranks,
                        hub,
                        true,
                        &scratch.can_hit_goal,
                        &mut scratch.prev_values,
                        &mut scratch.next_residual,
                        &mut ret_h,
                        &mut exit_out_c,
                        &scratch.policy_desec_offsets,
                        &scratch.policy_desec_probs,
                        &mut scratch.desecration,
                    )?;
                }
                for pos in ps_start..ps_end {
                    let s = scratch.policy_scc_nodes[pos] as usize;
                    scratch.residual[s] = scratch.next_residual[s];
                }
                rem_init = remaining;
                if remaining == 0.0 {
                    p2_conv = true;
                    break;
                }
            }
        }

        if !p2_conv || exit_out_c <= 0.0 || !exit_out_c.is_finite() || rem_init != 0.0 {
            return Ok(None);
        }
        visits_h = entry_h / exit_out_c;
        if !visits_h.is_finite() {
            return Ok(None);
        }
    }

    // Record exact visits for this SCC and propagate exact exiting mass to downstream SCCs.
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        let v_s = if s == hub {
            visits_h
        } else {
            scratch.bicg_x[s] + visits_h * scratch.prev_values[s]
        };
        scratch.visits[s] += v_s;
        if v_s == 0.0 {
            continue;
        }
        let act = policy[s];
        if act == ACTION_SALVAGE {
            if !scratch.can_hit_goal[start] && !graph.is_goal[start] {
                scratch.bicg_rhs[start] += v_s;
            }
            continue;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                let mut total_w = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        total_w += o.weight;
                    }
                }
                if total_w > 0.0 {
                    for o in outcomes {
                        let next = o.next_state as usize;
                        if o.weight > 0.0 && !scratch.can_hit_goal[next] && !graph.is_goal[next] {
                            scratch.bicg_rhs[next] += v_s * (o.weight / total_w);
                        }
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
                        values,
                        tie_ranks,
                        false,
                        &mut scratch.desecration,
                    );
                    scratch.desecration.probs(outcomes.len())
                } else {
                    let start_i = off as usize;
                    &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                };
                for (idx, o) in outcomes.iter().enumerate() {
                    let next = o.next_state as usize;
                    let pr = probs[idx];
                    if pr > 0.0 && !scratch.can_hit_goal[next] && !graph.is_goal[next] {
                        scratch.bicg_rhs[next] += v_s * pr;
                    }
                }
            }
        }
    }

    Ok(Some(iters))
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn push_state_mass_in_scc(
    graph: &CraftGraph,
    s: usize,
    act: u32,
    mass: f64,
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    trap_hub: usize,
    eliminate_self_loop: bool,
    in_scc: &[bool],
    visits_buf: &mut [f64],
    next_residual: &mut [f64],
    trapped_hub: &mut f64,
    exited_scc: &mut f64,
    desec_offsets: &[u32],
    desec_probs: &[f64],
    desecration: &mut crate::desecration::DesecrationScratch,
) -> Result<f64, SolverError> {
    if act == ACTION_NONE {
        return Err(SolverError::ImproperPolicy);
    }
    let start = graph.start_state as usize;
    let mut route = |next: usize, pushed: f64| -> f64 {
        if next == trap_hub {
            *trapped_hub += pushed;
            0.0
        } else if !in_scc[next] || graph.is_goal[next] {
            *exited_scc += pushed;
            0.0
        } else {
            next_residual[next] += pushed;
            pushed
        }
    };

    if act == ACTION_SALVAGE {
        if start == s {
            return Err(SolverError::ImproperPolicy);
        }
        visits_buf[s] += mass;
        return Ok(route(start, mass));
    }

    let action = &graph.actions[act as usize];
    let outcomes = graph.action_outcomes(action);
    let mut pushed_active = 0.0f64;

    match action.kind {
        ActionKind::Stochastic => {
            if eliminate_self_loop {
                let mut self_w = 0.0f64;
                let mut exit_w = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        if o.next_state as usize == s {
                            self_w += o.weight;
                        } else {
                            exit_w += o.weight;
                        }
                    }
                }
                if exit_w <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                visits_buf[s] += mass * (1.0 + self_w / exit_w);
                for o in outcomes {
                    let next = o.next_state as usize;
                    if o.weight > 0.0 && next != s {
                        pushed_active += route(next, mass * (o.weight / exit_w));
                    }
                }
            } else {
                let mut total_w = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        total_w += o.weight;
                    }
                }
                if total_w <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                visits_buf[s] += mass;
                for o in outcomes {
                    if o.weight > 0.0 {
                        pushed_active += route(o.next_state as usize, mass * (o.weight / total_w));
                    }
                }
            }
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
                    values,
                    tie_ranks,
                    false,
                    desecration,
                );
                desecration.probs(outcomes.len())
            } else {
                let start_i = off as usize;
                &desec_probs[start_i..start_i + outcomes.len()]
            };
            if eliminate_self_loop {
                let mut self_p = 0.0f64;
                let mut exit_p = 0.0f64;
                for (idx, o) in outcomes.iter().enumerate() {
                    let p = probs[idx];
                    if p > 0.0 {
                        if o.next_state as usize == s {
                            self_p += p;
                        } else {
                            exit_p += p;
                        }
                    }
                }
                if exit_p <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                visits_buf[s] += mass * (1.0 + self_p / exit_p);
                for (idx, o) in outcomes.iter().enumerate() {
                    let next = o.next_state as usize;
                    let p = probs[idx];
                    if p > 0.0 && next != s {
                        pushed_active += route(next, mass * (p / exit_p));
                    }
                }
            } else {
                visits_buf[s] += mass;
                for (idx, o) in outcomes.iter().enumerate() {
                    let p = probs[idx];
                    if p > 0.0 {
                        pushed_active += route(o.next_state as usize, mass * p);
                    }
                }
            }
        }
    }

    Ok(pushed_active)
}

/// Applies the transposed self-loop-normalized SCC operator `out_y = (D^{-1}(I - P_C))^T x`
/// restricted to `scc_nodes`, returning `exited_mass = sum_{s in C} x[s] * P_norm(s -> outside C)`.
///
/// When `out_inflow` is `Some((rhs_norm, inflow))`, simultaneously accumulates the exact
/// non-negative total inflow `inflow[s] = rhs_norm[s] + sum_{u != s} x[u] * P_norm(u -> s)`
/// (zero cancellation) so local per-state flow balance can be verified even for `1e-15` rare
/// branches inside a single SCC.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn apply_transposed_scc_operator(
    graph: &CraftGraph,
    scc_nodes: &[u32],
    in_scc: &[bool],
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    desec_offsets: &[u32],
    desec_probs: &[f64],
    x: &[f64],
    out_y: &mut [f64],
    mut out_inflow: Option<(&[f64], &mut [f64])>,
    desecration: &mut crate::desecration::DesecrationScratch,
) -> Result<f64, SolverError> {
    let start = graph.start_state as usize;
    for &u in scc_nodes {
        let s = u as usize;
        out_y[s] = x[s];
        if let Some((rhs, ref mut inflow)) = out_inflow {
            inflow[s] = rhs[s];
        }
    }

    let mut exited_mass = 0.0f64;
    for &u in scc_nodes {
        let s = u as usize;
        let xs = x[s];
        if xs == 0.0 {
            continue;
        }
        let act = policy[s];
        if act == ACTION_NONE {
            return Err(SolverError::ImproperPolicy);
        }
        if act == ACTION_SALVAGE {
            if start == s {
                return Err(SolverError::ImproperPolicy);
            }
            if in_scc[start] && !graph.is_goal[start] {
                out_y[start] -= xs;
                if let Some((_, ref mut inflow)) = out_inflow {
                    inflow[start] += xs;
                }
            } else {
                exited_mass += xs;
            }
            continue;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                let mut exit_w = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 && o.next_state as usize != s {
                        exit_w += o.weight;
                    }
                }
                if exit_w <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                for o in outcomes {
                    let next = o.next_state as usize;
                    if o.weight > 0.0 && next != s {
                        let contrib = xs * (o.weight / exit_w);
                        if in_scc[next] && !graph.is_goal[next] {
                            out_y[next] -= contrib;
                            if let Some((_, ref mut inflow)) = out_inflow {
                                inflow[next] += contrib;
                            }
                        } else {
                            exited_mass += contrib;
                        }
                    }
                }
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
                        values,
                        tie_ranks,
                        false,
                        desecration,
                    );
                    desecration.probs(outcomes.len())
                } else {
                    let start_i = off as usize;
                    &desec_probs[start_i..start_i + outcomes.len()]
                };
                let mut exit_p = 0.0f64;
                for (idx, o) in outcomes.iter().enumerate() {
                    if probs[idx] > 0.0 && o.next_state as usize != s {
                        exit_p += probs[idx];
                    }
                }
                if exit_p <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                for (idx, o) in outcomes.iter().enumerate() {
                    let next = o.next_state as usize;
                    let pr = probs[idx];
                    if pr > 0.0 && next != s {
                        let contrib = xs * (pr / exit_p);
                        if in_scc[next] && !graph.is_goal[next] {
                            out_y[next] -= contrib;
                            if let Some((_, ref mut inflow)) = out_inflow {
                                inflow[next] += contrib;
                            }
                        } else {
                            exited_mass += contrib;
                        }
                    }
                }
            }
        }
    }
    Ok(exited_mass)
}

/// Per-SCC normalized `BiCGSTAB` solver for `(D^{-1}(I - P_C))^T y_norm = inflow_norm`.
///
/// Normalizes this SCC's inflow to sum to `1.0` (stored in `scratch.prev_values` while preserving
/// downstream inflows in `scratch.bicg_rhs`), solves in `O(|C|)` per iteration with zero heap
/// allocations, verifies non-negativity, strict probability mass conservation
/// (`|exited_norm - 1.0| <= 1e-6`, completely independent of action costs or `values`), true
/// elementwise residual, and dual cost bound, then scales back by `total_inflow` and propagates
/// exiting mass to downstream SCCs in `scratch.bicg_rhs`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn compute_scc_visits_bicgstab(
    graph: &CraftGraph,
    ps_start: usize,
    ps_end: usize,
    total_inflow: f64,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
) -> Result<Option<u32>, SolverError> {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    scratch.can_hit_goal[..n].fill(false);
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        scratch.can_hit_goal[s] = true;
        scratch.prev_values[s] = scratch.bicg_rhs[s] / total_inflow;
        scratch.bicg_x[s] = 0.0;
    }

    let scc_nodes = &scratch.policy_scc_nodes[ps_start..ps_end];
    let mut total_iters = 0u32;
    let mut solved = false;
    let mut last_hit_recursive_tol = false;
    let start_val_scale = if values[start].is_finite() {
        values[start].abs().max(1.0)
    } else {
        1.0
    };

    for restart in 0..6u8 {
        if (restart == 2 || restart == 4) && !last_hit_recursive_tol {
            for &u in scc_nodes {
                scratch.bicg_x[u as usize] = 0.0;
            }
        }
        last_hit_recursive_tol = false;
        let _ = apply_transposed_scc_operator(
            graph,
            scc_nodes,
            &scratch.can_hit_goal,
            policy,
            values,
            tie_ranks,
            &scratch.policy_desec_offsets,
            &scratch.policy_desec_probs,
            &scratch.bicg_x,
            &mut scratch.bicg_v,
            None,
            &mut scratch.desecration,
        )?;
        let mut init_ok = true;
        let use_perturbed_r0 = restart == 3 || restart == 4;
        for (idx, &u) in scc_nodes.iter().enumerate() {
            let s = u as usize;
            let r = scratch.prev_values[s] - scratch.bicg_v[s];
            scratch.residual[s] = r;
            scratch.bicg_r0[s] = if use_perturbed_r0 {
                r * (1.0 + 0.125 * ((idx & 7) as f64))
            } else {
                r
            };
            scratch.bicg_p[s] = 0.0;
            scratch.bicg_v[s] = 0.0;
            let tol_s = (1e-12_f64).max(16.0 * f64::EPSILON * scratch.bicg_x[s].abs());
            if r.abs() > tol_s
                || r.abs() > 1e-4
                || (r.abs() > 0.0 && r.abs() > 1e-5 * scratch.bicg_x[s].abs())
            {
                init_ok = false;
            }
        }
        let mut inner_converged = init_ok;

        let mut rho_prev = 1.0f64;
        let mut alpha = 1.0f64;
        let mut omega = 1.0f64;

        if !inner_converged {
            for _iter in 0..500u32 {
                total_iters = total_iters.saturating_add(1);
                let mut rho = 0.0f64;
                for &u in scc_nodes {
                    let s = u as usize;
                    rho += scratch.bicg_r0[s] * scratch.residual[s];
                }
                if !rho.is_finite() || rho.abs() <= 1e-300 {
                    break;
                }
                let beta = (rho / rho_prev) * (alpha / omega);
                if !beta.is_finite() {
                    break;
                }
                for &u in scc_nodes {
                    let s = u as usize;
                    scratch.bicg_p[s] = scratch.residual[s]
                        + beta * (scratch.bicg_p[s] - omega * scratch.bicg_v[s]);
                }

                let _ = apply_transposed_scc_operator(
                    graph,
                    scc_nodes,
                    &scratch.can_hit_goal,
                    policy,
                    values,
                    tie_ranks,
                    &scratch.policy_desec_offsets,
                    &scratch.policy_desec_probs,
                    &scratch.bicg_p,
                    &mut scratch.bicg_v,
                    None,
                    &mut scratch.desecration,
                )?;

                let mut denom = 0.0f64;
                for &u in scc_nodes {
                    let s = u as usize;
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
                for &u in scc_nodes {
                    let s = u as usize;
                    let sv = scratch.residual[s] - alpha * scratch.bicg_v[s];
                    scratch.next_residual[s] = sv;
                    let xh = scratch.bicg_x[s] + alpha * scratch.bicg_p[s];
                    let tol_s = (1e-12_f64).max(16.0 * f64::EPSILON * xh.abs());
                    if sv.abs() > tol_s
                        || sv.abs() > 1e-4
                        || (sv.abs() > 0.0 && sv.abs() > 1e-5 * xh.abs())
                    {
                        half_ok = false;
                    }
                }
                if half_ok {
                    for &u in scc_nodes {
                        let s = u as usize;
                        scratch.bicg_x[s] += alpha * scratch.bicg_p[s];
                    }
                    inner_converged = true;
                    break;
                }

                let _ = apply_transposed_scc_operator(
                    graph,
                    scc_nodes,
                    &scratch.can_hit_goal,
                    policy,
                    values,
                    tie_ranks,
                    &scratch.policy_desec_offsets,
                    &scratch.policy_desec_probs,
                    &scratch.next_residual,
                    &mut scratch.bicg_t,
                    None,
                    &mut scratch.desecration,
                )?;

                let mut tt = 0.0f64;
                let mut ts = 0.0f64;
                for &u in scc_nodes {
                    let s = u as usize;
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
                for &u in scc_nodes {
                    let s = u as usize;
                    let new_x = scratch.bicg_x[s]
                        + alpha * scratch.bicg_p[s]
                        + omega * scratch.next_residual[s];
                    let new_r = scratch.next_residual[s] - omega * scratch.bicg_t[s];
                    scratch.bicg_x[s] = new_x;
                    scratch.residual[s] = new_r;
                    let tol_s = (1e-12_f64).max(16.0 * f64::EPSILON * new_x.abs());
                    if new_r.abs() > tol_s
                        || new_r.abs() > 1e-4
                        || (new_r.abs() > 0.0 && new_r.abs() > 1e-5 * new_x.abs())
                    {
                        step_ok = false;
                    }
                }
                rho_prev = rho;

                if step_ok {
                    inner_converged = true;
                    break;
                }
            }
        }

        if !inner_converged {
            continue;
        }

        // Verify finite non-negative `y_norm`, true residual, local flow balance, and mass
        // conservation INSIDE the restart loop so recursive-residual drift triggers a warm
        // iterative-refinement pass instead of aborting.
        let mut max_y = 1.0f64;
        let mut bounds_ok = true;
        for &u in scc_nodes {
            let s = u as usize;
            let yv = scratch.bicg_x[s];
            if !yv.is_finite() {
                bounds_ok = false;
                break;
            }
            if yv.abs() > max_y {
                max_y = yv.abs();
            }
        }
        if bounds_ok {
            for &u in scc_nodes {
                let s = u as usize;
                let yv = scratch.bicg_x[s];
                if yv < -1e-7 * max_y {
                    bounds_ok = false;
                    break;
                }
                if yv < 0.0 {
                    scratch.bicg_x[s] = 0.0;
                }
            }
        }
        if !bounds_ok {
            for &u in scc_nodes {
                scratch.bicg_x[u as usize] = 0.0;
            }
            continue;
        }

        let exited_norm = apply_transposed_scc_operator(
            graph,
            scc_nodes,
            &scratch.can_hit_goal,
            policy,
            values,
            tie_ranks,
            &scratch.policy_desec_offsets,
            &scratch.policy_desec_probs,
            &scratch.bicg_x,
            &mut scratch.bicg_v,
            Some((&scratch.prev_values, &mut scratch.next_residual)),
            &mut scratch.desecration,
        )?;
        let mut true_ok = exited_norm.is_finite() && (exited_norm - 1.0).abs() <= 1e-6;
        if true_ok {
            let mut dual_cost_err = 0.0f64;
            for &u in scc_nodes {
                let s = u as usize;
                let y_s = scratch.bicg_x[s];
                let inflow_s = scratch.next_residual[s];
                let resid = (scratch.prev_values[s] - scratch.bicg_v[s]).abs();
                let tol_s = (1e-8_f64).max(256.0 * f64::EPSILON * y_s.abs());
                let local_scale = y_s.max(inflow_s);
                if resid > tol_s || resid > 1e-3 || resid > 1e-4 * local_scale {
                    true_ok = false;
                    break;
                }
                if values[s].is_finite() {
                    dual_cost_err += (total_inflow * resid) * values[s].abs();
                }
            }
            if dual_cost_err > 1e-6 * start_val_scale {
                true_ok = false;
            }
        }
        if true_ok {
            solved = true;
            break;
        }
        last_hit_recursive_tol = true;
    }

    if !solved {
        return Ok(None);
    }

    // Rigorous M-matrix L1 dual certificate: solve `(I - P_norm_C) h = 1_C` via 6-buffer zero-alloc
    // BiCGSTAB and certify `||y_exact - y_norm||_1 <= 1.07 * sum_s |r_s| * h_s <= 1e-5 * ||y||_1`
    // plus primal-dual step agreement. Independent of edge-weight scales, path lengths, costs, or
    // external `values` (catches multi-hop `(1/32)^10` / `(1/32)^12` rare paths as well as 1-edge traps).
    if !certify_scc_visits_l1_dual(graph, ps_start, ps_end, policy, values, tie_ranks, scratch)? {
        return Ok(None);
    }

    // Recover exact scaled visits `v = total_inflow * D^{-1} y_norm` and propagate exiting mass
    // to strictly downstream SCCs in `scratch.bicg_rhs`.
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        let y_scaled = scratch.bicg_x[s] * total_inflow;
        if !y_scaled.is_finite() {
            return Ok(None);
        }
        if y_scaled == 0.0 {
            continue;
        }
        let act = policy[s];
        if act == ACTION_SALVAGE {
            scratch.visits[s] += y_scaled;
            if !scratch.can_hit_goal[start] && !graph.is_goal[start] {
                scratch.bicg_rhs[start] += y_scaled;
            }
            continue;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                let mut self_w = 0.0f64;
                let mut exit_w = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        if o.next_state as usize == s {
                            self_w += o.weight;
                        } else {
                            exit_w += o.weight;
                        }
                    }
                }
                if exit_w <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                let v_s = y_scaled * (1.0 + self_w / exit_w);
                if !v_s.is_finite() {
                    return Ok(None);
                }
                scratch.visits[s] += v_s;
                for o in outcomes {
                    let next = o.next_state as usize;
                    if o.weight > 0.0
                        && next != s
                        && !scratch.can_hit_goal[next]
                        && !graph.is_goal[next]
                    {
                        scratch.bicg_rhs[next] += y_scaled * (o.weight / exit_w);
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
                        values,
                        tie_ranks,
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
                for (idx, o) in outcomes.iter().enumerate() {
                    let pr = probs[idx];
                    if pr > 0.0 {
                        if o.next_state as usize == s {
                            self_p += pr;
                        } else {
                            exit_p += pr;
                        }
                    }
                }
                if exit_p <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                let v_s = y_scaled * (1.0 + self_p / exit_p);
                if !v_s.is_finite() {
                    return Ok(None);
                }
                scratch.visits[s] += v_s;
                for (idx, o) in outcomes.iter().enumerate() {
                    let next = o.next_state as usize;
                    let pr = probs[idx];
                    if pr > 0.0 && next != s && !scratch.can_hit_goal[next] && !graph.is_goal[next]
                    {
                        scratch.bicg_rhs[next] += y_scaled * (pr / exit_p);
                    }
                }
            }
        }
    }

    Ok(Some(total_iters))
}

/// Applies the forward self-loop-normalized SCC operator `out_y = (I - P_norm_C) x` restricted
/// to `scc_nodes`, zero heap allocations.
#[allow(clippy::too_many_arguments)]
fn apply_forward_scc_operator(
    graph: &CraftGraph,
    scc_nodes: &[u32],
    in_scc: &[bool],
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    desec_offsets: &[u32],
    desec_probs: &[f64],
    x: &[f64],
    out_y: &mut [f64],
    desecration: &mut crate::desecration::DesecrationScratch,
) -> Result<(), SolverError> {
    let start = graph.start_state as usize;
    for &u in scc_nodes {
        let s = u as usize;
        let act = policy[s];
        if act == ACTION_NONE {
            return Err(SolverError::ImproperPolicy);
        }
        if act == ACTION_SALVAGE {
            if start == s {
                return Err(SolverError::ImproperPolicy);
            }
            out_y[s] = if in_scc[start] && !graph.is_goal[start] {
                x[s] - x[start]
            } else {
                x[s]
            };
            continue;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                let mut exit_w = 0.0f64;
                let mut sum_in = 0.0f64;
                for o in outcomes {
                    let next = o.next_state as usize;
                    if o.weight > 0.0 && next != s {
                        exit_w += o.weight;
                        if in_scc[next] && !graph.is_goal[next] {
                            sum_in += o.weight * x[next];
                        }
                    }
                }
                if exit_w <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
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
                        values,
                        tie_ranks,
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
                    let next = o.next_state as usize;
                    let pr = probs[idx];
                    if pr > 0.0 && next != s {
                        exit_p += pr;
                        if in_scc[next] && !graph.is_goal[next] {
                            sum_in += pr * x[next];
                        }
                    }
                }
                if exit_p <= 0.0 {
                    return Err(SolverError::ImproperPolicy);
                }
                out_y[s] = x[s] - sum_in / exit_p;
            }
        }
    }
    Ok(())
}

/// Rigorous M-matrix L1 dual error certificate for primal `y_norm` (in `scratch.bicg_x`) on SCC
/// `C = policy_scc_nodes[ps_start..ps_end]`, using 6-buffer in-place `BiCGSTAB` (0 heap allocs).
///
/// Solves `(I - P_norm_C) h = 1_C` into `scratch.bicg_t` (reusing `residual` for `t = A s`).
/// Because `M = (I - P_norm_C)^{-1} >= 0`, verifying `0.99 <= (A h)_s <= 1.01` with row-length
/// rounding bound `2 * (max_deg + 4) * eps * max_h <= 0.05` proves exact `(A h)_s >= 0.94`, hence
/// `h_exact <= 1.07 * h` and:
/// `||y_exact - y_norm||_1 <= h_exact^T |r| <= 1.07 * sum_{s in C} |r_s| * h[s]`.
#[allow(clippy::too_many_lines)]
fn certify_scc_visits_l1_dual(
    graph: &CraftGraph,
    ps_start: usize,
    ps_end: usize,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
) -> Result<bool, SolverError> {
    let scc_nodes = &scratch.policy_scc_nodes[ps_start..ps_end];
    for &u in scc_nodes {
        scratch.bicg_t[u as usize] = 0.0;
    }

    let mut solved = false;
    let mut last_hit_recursive_tol = false;
    for restart in 0..6u8 {
        if (restart == 2 || restart == 4) && !last_hit_recursive_tol {
            for &u in scc_nodes {
                scratch.bicg_t[u as usize] = 0.0;
            }
        }
        last_hit_recursive_tol = false;
        apply_forward_scc_operator(
            graph,
            scc_nodes,
            &scratch.can_hit_goal,
            policy,
            values,
            tie_ranks,
            &scratch.policy_desec_offsets,
            &scratch.policy_desec_probs,
            &scratch.bicg_t,
            &mut scratch.bicg_v,
            &mut scratch.desecration,
        )?;
        let mut init_ok = true;
        let use_perturbed_r0 = restart == 3 || restart == 4;
        for (idx, &u) in scc_nodes.iter().enumerate() {
            let s = u as usize;
            let r = 1.0 - scratch.bicg_v[s];
            scratch.residual[s] = r;
            scratch.bicg_r0[s] = if use_perturbed_r0 {
                r * (1.0 + 0.125 * ((idx & 7) as f64))
            } else {
                r
            };
            scratch.bicg_p[s] = 0.0;
            scratch.bicg_v[s] = 0.0;
            let tol_s = (1e-10_f64).max(16.0 * f64::EPSILON * scratch.bicg_t[s].abs());
            if r.abs() > tol_s || r.abs() > 1e-4 {
                init_ok = false;
            }
        }
        let mut inner_converged = init_ok;

        let mut rho_prev = 1.0f64;
        let mut alpha = 1.0f64;
        let mut omega = 1.0f64;

        if !inner_converged {
            for _iter in 0..500u32 {
                let mut rho = 0.0f64;
                for &u in scc_nodes {
                    let s = u as usize;
                    rho += scratch.bicg_r0[s] * scratch.residual[s];
                }
                if !rho.is_finite() || rho.abs() <= 1e-300 {
                    break;
                }
                let beta = (rho / rho_prev) * (alpha / omega);
                if !beta.is_finite() {
                    break;
                }
                for &u in scc_nodes {
                    let s = u as usize;
                    scratch.bicg_p[s] = scratch.residual[s]
                        + beta * (scratch.bicg_p[s] - omega * scratch.bicg_v[s]);
                }

                apply_forward_scc_operator(
                    graph,
                    scc_nodes,
                    &scratch.can_hit_goal,
                    policy,
                    values,
                    tie_ranks,
                    &scratch.policy_desec_offsets,
                    &scratch.policy_desec_probs,
                    &scratch.bicg_p,
                    &mut scratch.bicg_v,
                    &mut scratch.desecration,
                )?;

                let mut denom = 0.0f64;
                for &u in scc_nodes {
                    let s = u as usize;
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
                for &u in scc_nodes {
                    let s = u as usize;
                    let sv = scratch.residual[s] - alpha * scratch.bicg_v[s];
                    scratch.next_residual[s] = sv;
                    let hh = scratch.bicg_t[s] + alpha * scratch.bicg_p[s];
                    let tol_s = (1e-10_f64).max(16.0 * f64::EPSILON * hh.abs());
                    if sv.abs() > tol_s || sv.abs() > 1e-4 {
                        half_ok = false;
                    }
                }
                if half_ok {
                    for &u in scc_nodes {
                        let s = u as usize;
                        scratch.bicg_t[s] += alpha * scratch.bicg_p[s];
                    }
                    inner_converged = true;
                    break;
                }

                // `residual` is dead after computing `next_residual`; reuse it in-place for `t = A s`.
                apply_forward_scc_operator(
                    graph,
                    scc_nodes,
                    &scratch.can_hit_goal,
                    policy,
                    values,
                    tie_ranks,
                    &scratch.policy_desec_offsets,
                    &scratch.policy_desec_probs,
                    &scratch.next_residual,
                    &mut scratch.residual,
                    &mut scratch.desecration,
                )?;

                let mut tt = 0.0f64;
                let mut ts = 0.0f64;
                for &u in scc_nodes {
                    let s = u as usize;
                    let tv = scratch.residual[s];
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
                for &u in scc_nodes {
                    let s = u as usize;
                    let new_h = scratch.bicg_t[s]
                        + alpha * scratch.bicg_p[s]
                        + omega * scratch.next_residual[s];
                    let new_r = scratch.next_residual[s] - omega * scratch.residual[s];
                    scratch.bicg_t[s] = new_h;
                    scratch.residual[s] = new_r;
                    let tol_s = (1e-10_f64).max(16.0 * f64::EPSILON * new_h.abs());
                    if new_r.abs() > tol_s || new_r.abs() > 1e-4 {
                        step_ok = false;
                    }
                }
                rho_prev = rho;

                if step_ok {
                    inner_converged = true;
                    break;
                }
            }
        }

        if !inner_converged {
            continue;
        }

        let mut max_h = 1.0f64;
        let mut max_deg = 1usize;
        let mut bounds_ok = true;
        for &u in scc_nodes {
            let s = u as usize;
            let hv = scratch.bicg_t[s];
            if !hv.is_finite() || hv < -1e-6 {
                bounds_ok = false;
                break;
            }
            if hv < 0.0 {
                scratch.bicg_t[s] = 0.0;
            } else if hv > max_h {
                max_h = hv;
            }
            let act = policy[s];
            if act != ACTION_SALVAGE && act != ACTION_NONE {
                let deg = graph.action_outcomes(&graph.actions[act as usize]).len();
                if deg > max_deg {
                    max_deg = deg;
                }
            }
        }
        let round_factor = 2.0 * (max_deg.saturating_add(4) as f64);
        if !bounds_ok || round_factor * f64::EPSILON * max_h > 0.05 {
            for &u in scc_nodes {
                scratch.bicg_t[u as usize] = 0.0;
            }
            continue;
        }

        apply_forward_scc_operator(
            graph,
            scc_nodes,
            &scratch.can_hit_goal,
            policy,
            values,
            tie_ranks,
            &scratch.policy_desec_offsets,
            &scratch.policy_desec_probs,
            &scratch.bicg_t,
            &mut scratch.bicg_v,
            &mut scratch.desecration,
        )?;
        let mut true_ok = true;
        for &u in scc_nodes {
            let s = u as usize;
            let ah = scratch.bicg_v[s];
            let resid = (1.0 - ah).abs();
            let tol_s = (1e-6_f64).max(256.0 * f64::EPSILON * scratch.bicg_t[s]);
            if !ah.is_finite() || !(0.99..=1.01).contains(&ah) || resid > tol_s {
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
        return Ok(false);
    }

    // Compute exact primal residual `r = rhs_norm - A^T y_norm` and certify BOTH:
    // 1. L1 visit error bound `||y_exact - y_norm||_1 <= 1.07 * sum_s |r_s| * h_s <= 1e-5 * ||y||_1`
    // 2. Strong primal-dual step duality `|sum_s y_s - sum_s rhs_norm[s] * h_s| <= 1e-5 * dual_steps`.
    let _ = apply_transposed_scc_operator(
        graph,
        scc_nodes,
        &scratch.can_hit_goal,
        policy,
        values,
        tie_ranks,
        &scratch.policy_desec_offsets,
        &scratch.policy_desec_probs,
        &scratch.bicg_x,
        &mut scratch.bicg_v,
        None,
        &mut scratch.desecration,
    )?;
    let mut err_l1 = 0.0f64;
    let mut sum_y = 0.0f64;
    let mut dual_steps = 0.0f64;
    for &u in scc_nodes {
        let s = u as usize;
        let resid = (scratch.prev_values[s] - scratch.bicg_v[s]).abs();
        let hs = scratch.bicg_t[s];
        err_l1 += resid * hs;
        sum_y += scratch.bicg_x[s];
        dual_steps += scratch.prev_values[s] * hs;
    }
    Ok(err_l1.is_finite()
        && sum_y.is_finite()
        && dual_steps.is_finite()
        && err_l1 <= 1e-5 * sum_y.max(1.0)
        && (sum_y - dual_steps).abs() <= 1e-5 * dual_steps.max(1.0))
}

use crate::desecration::desecration_winner_probs_ranked;
use crate::graph::{ACTION_NONE, ACTION_SALVAGE, ActionKind, CraftGraph, SolverError};
use crate::scratch::SolverScratch;
use crate::ssp::{check_policy_proper, validate_policy};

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

    compute_breakdown_core(graph, policy, values, tie_ranks, scratch, out_totals)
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
            scratch,
            out_totals,
        )
    });
    scratch.policy = policy_buf;
    scratch.values = values_buf;
    scratch.dist = dist_buf;
    res
}

fn compute_breakdown_core(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
    out_totals: &mut [f64],
) -> Result<BreakdownSummary, SolverError> {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    if !check_policy_proper(graph, policy, values, tie_ranks, scratch) {
        return Err(SolverError::ImproperPolicy);
    }

    // Scale stopping threshold by maximum per-step cost magnitude so rare high-cost branches
    // (e.g. p = 1e-14 with cost 1e15) are never dropped prematurely.
    let mut max_step_cost = 1.0f64;
    for s in 0..n {
        if graph.is_goal[s] || !scratch.reachable[s] {
            continue;
        }
        let act = policy[s];
        let c = if act == ACTION_SALVAGE {
            graph.salvage_value[s].abs()
        } else if act != ACTION_NONE {
            graph.action_cost(&graph.actions[act as usize]).abs()
        } else {
            0.0
        };
        if c > max_step_cost {
            max_step_cost = c;
        }
    }

    scratch.visits[..n].fill(0.0);
    scratch.residual[..n].fill(0.0);
    scratch.next_residual[..n].fill(0.0);
    scratch.residual[start] = 1.0;

    let max_iters = 200_000u32;
    let mut iters = 0u32;
    let mut converged = false;

    for iter in 0..max_iters {
        iters = iter + 1;
        scratch.next_residual[..n].fill(0.0);
        let mut remaining_mass = 0.0f64;

        for s in 0..n {
            let mass = scratch.residual[s];
            if mass == 0.0 || graph.is_goal[s] {
                continue;
            }
            remaining_mass +=
                push_state_mass(graph, s, policy[s], mass, values, tie_ranks, scratch)?;
        }

        core::mem::swap(&mut scratch.residual, &mut scratch.next_residual);
        if remaining_mass == 0.0
            || (remaining_mass <= 1e-14 && remaining_mass * max_step_cost <= 1e-11)
        {
            converged = true;
            break;
        }
    }

    if !converged {
        return Err(SolverError::NonConverged);
    }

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

fn push_state_mass(
    graph: &CraftGraph,
    s: usize,
    act: u32,
    mass: f64,
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    scratch: &mut SolverScratch,
) -> Result<f64, SolverError> {
    if act == ACTION_NONE {
        return Err(SolverError::ImproperPolicy);
    }
    let start = graph.start_state as usize;
    if act == ACTION_SALVAGE {
        if start == s {
            return Err(SolverError::ImproperPolicy);
        }
        scratch.visits[s] += mass;
        scratch.next_residual[start] += mass;
        return Ok(if graph.is_goal[start] { 0.0 } else { mass });
    }

    let action = &graph.actions[act as usize];
    let outcomes = graph.action_outcomes(action);
    let mut pushed_non_goal = 0.0f64;

    match action.kind {
        ActionKind::Stochastic => {
            // Sum self and exit weights separately (never `sum_w - self_w`) so rare exits
            // like 1e-18 next to a self-loop weight of 1.0 never round to zero.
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
            let eff = mass * (1.0 + self_w / exit_w);
            scratch.visits[s] += eff;
            for o in outcomes {
                let next = o.next_state as usize;
                if o.weight > 0.0 && next != s {
                    let pushed = mass * (o.weight / exit_w);
                    scratch.next_residual[next] += pushed;
                    if !graph.is_goal[next] {
                        pushed_non_goal += pushed;
                    }
                }
            }
        }
        ActionKind::DesecrationChoose3 => {
            desecration_winner_probs_ranked(
                outcomes,
                values,
                tie_ranks,
                false,
                &mut scratch.desecration,
            );
            let probs = scratch.desecration.probs(outcomes.len());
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
            let eff = mass * (1.0 + self_p / exit_p);
            scratch.visits[s] += eff;
            for (idx, o) in outcomes.iter().enumerate() {
                let next = o.next_state as usize;
                let p = probs[idx];
                if p > 0.0 && next != s {
                    let pushed = mass * (p / exit_p);
                    scratch.next_residual[next] += pushed;
                    if !graph.is_goal[next] {
                        pushed_non_goal += pushed;
                    }
                }
            }
        }
    }

    Ok(pushed_non_goal)
}

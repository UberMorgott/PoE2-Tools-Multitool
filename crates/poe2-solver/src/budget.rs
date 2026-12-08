use crate::desecration::desecration_expected_max;
use crate::graph::{ActionKind, CraftGraph, SolverError};
use crate::scratch::SolverScratch;

/// Scalar result returned by [`solve_budget_risk`] (zero heap allocations).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct BudgetRiskResult {
    /// Maximum probability `P(reach GOAL before spending > max_budget)` from `start_state`.
    pub prob_within_budget: f64,
    /// Outer Gauss-Seidel passes executed.
    pub iterations: u32,
}

/// Computes `max P(reach GOAL before spending > max_budget)` via discrete remaining-budget DP
/// in pre-allocated flat `scratch` buffers with **0 heap allocations**.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, `max_budget < 0`, `buckets == 0`,
/// `scratch` was not pre-allocated for `buckets`, a negative cost or positive salvage exceeds
/// the fixed `max_budget` ceiling, or iterative updates fail to converge.
pub fn solve_budget_risk(
    graph: &CraftGraph,
    max_budget: f64,
    buckets: usize,
    scratch: &mut SolverScratch,
) -> Result<BudgetRiskResult, SolverError> {
    graph.validate()?;
    if !max_budget.is_finite() || max_budget < 0.0 {
        return Err(SolverError::InvalidInput(
            "max_budget must be finite and non-negative",
        ));
    }
    if buckets == 0 {
        return Err(SolverError::InvalidInput("buckets must be positive"));
    }
    if !scratch.can_fit_budget(graph, buckets) {
        return Err(SolverError::ScratchTooSmall);
    }

    let n = graph.num_states();
    let start = graph.start_state as usize;
    let total_entries = (buckets + 1) * n;
    scratch.budget_dp[..total_entries].fill(0.0);

    for b in 0..=buckets {
        let base = b * n;
        for s in 0..n {
            if graph.is_goal[s] {
                scratch.budget_dp[base + s] = 1.0;
            }
        }
    }

    if graph.is_goal[start] {
        return Ok(BudgetRiskResult {
            prob_within_budget: 1.0,
            iterations: 0,
        });
    }

    if max_budget == 0.0 {
        return solve_zero_budget(graph, n, start, scratch);
    }

    let db = max_budget / (buckets as f64);
    let has_neg = graph_has_negative_cost(graph);
    let max_outer = if has_neg { 5_000u32 } else { 1u32 };
    let tol = 1e-11f64;
    let mut outer_iters = 0u32;
    let mut outer_converged = !has_neg;

    for outer in 0..max_outer {
        outer_iters = outer + 1;
        let mut outer_diff = 0.0f64;

        for b in 0..=buckets {
            let mut inner_converged = false;
            for _ in 0..5_000u32 {
                let mut inner_diff = 0.0f64;
                for s in 0..n {
                    if graph.is_goal[s] {
                        continue;
                    }
                    let best_p = best_prob_at_bucket(graph, s, b, db, buckets, n, scratch)?;
                    let idx = b * n + s;
                    let old = scratch.budget_dp[idx];
                    if best_p > old {
                        let diff = best_p - old;
                        if diff > inner_diff {
                            inner_diff = diff;
                        }
                        if diff > outer_diff {
                            outer_diff = diff;
                        }
                        scratch.budget_dp[idx] = best_p;
                    }
                }
                if inner_diff <= tol {
                    inner_converged = true;
                    break;
                }
            }
            if !inner_converged {
                return Err(SolverError::NonConverged);
            }
        }

        if !has_neg || outer_diff <= tol {
            outer_converged = true;
            break;
        }
    }

    if !outer_converged {
        return Err(SolverError::NonConverged);
    }

    Ok(BudgetRiskResult {
        prob_within_budget: scratch.budget_dp[buckets * n + start].clamp(0.0, 1.0),
        iterations: outer_iters,
    })
}

fn solve_zero_budget(
    graph: &CraftGraph,
    n: usize,
    start: usize,
    scratch: &mut SolverScratch,
) -> Result<BudgetRiskResult, SolverError> {
    let mut iters = 0u32;
    let mut converged = false;
    for iter in 0..10_000u32 {
        iters = iter + 1;
        let mut max_diff = 0.0f64;
        for s in 0..n {
            if graph.is_goal[s] {
                continue;
            }
            let best_p = best_prob_at_bucket(graph, s, 0, 0.0, 0, n, scratch)?;
            let old = scratch.budget_dp[s];
            if best_p > old {
                let diff = best_p - old;
                if diff > max_diff {
                    max_diff = diff;
                }
                scratch.budget_dp[s] = best_p;
            }
        }
        if max_diff <= 1e-12 {
            converged = true;
            break;
        }
    }
    if !converged {
        return Err(SolverError::NonConverged);
    }
    Ok(BudgetRiskResult {
        prob_within_budget: scratch.budget_dp[start].clamp(0.0, 1.0),
        iterations: iters,
    })
}

fn graph_has_negative_cost(graph: &CraftGraph) -> bool {
    graph.actions.iter().any(|a| graph.action_cost(a) < 0.0)
        || graph
            .salvage_value
            .iter()
            .any(|&sv| sv.is_finite() && sv > 0.0)
}

/// Computes the target remaining-budget bucket after paying `cost` from bucket `b`.
/// Returns `Ok(None)` if unaffordable, or `Err` if a negative cost pushes remaining budget
/// above `max_budget` (which cannot be represented accurately in a fixed `0..=max_buckets` table).
#[inline]
fn next_budget_bucket(
    b: usize,
    cost: f64,
    db: f64,
    max_buckets: usize,
) -> Result<Option<usize>, SolverError> {
    if db == 0.0 {
        if cost < -1e-12 {
            return Err(SolverError::InvalidInput(
                "negative cost or positive salvage exceeds zero max_budget ceiling",
            ));
        }
        return Ok((cost <= 1e-12).then_some(0));
    }
    let max_budget = (max_buckets as f64) * db;
    let rem = (b as f64) * db - cost;
    if rem < -1e-12 {
        return Ok(None);
    }
    if rem > max_budget + 1e-12 {
        return Err(SolverError::InvalidInput(
            "negative cost or positive salvage exceeds max_budget ceiling in budget DP",
        ));
    }
    let raw = ((rem / db) + 1e-12).floor();
    let idx = if raw <= 0.0 { 0 } else { raw as usize };
    Ok(Some(idx.min(max_buckets)))
}

fn best_prob_at_bucket(
    graph: &CraftGraph,
    s: usize,
    b: usize,
    db: f64,
    max_buckets: usize,
    n: usize,
    scratch: &mut SolverScratch,
) -> Result<f64, SolverError> {
    let mut best = scratch.budget_dp[b * n + s];
    let (a_start, a_end) = graph.state_action_range(s);

    for a_idx in a_start..a_end {
        let action = &graph.actions[a_idx as usize];
        let cost = graph.action_cost(action);
        let Some(b_next) = next_budget_bucket(b, cost, db, max_buckets)? else {
            continue;
        };
        let row_offset = b_next * n;
        let outcomes = graph.action_outcomes(action);
        let p = match action.kind {
            ActionKind::Stochastic => {
                if b_next == b {
                    // Analytic self-loop elimination at the same budget level:
                    // P[s,b] = sum_{next != s} (w_next / exit_w) * P[next, b].
                    let mut exit_w = 0.0f64;
                    let mut exit_acc = 0.0f64;
                    for o in outcomes {
                        let next = o.next_state as usize;
                        if o.weight > 0.0 && next != s {
                            exit_w += o.weight;
                            exit_acc += o.weight * scratch.budget_dp[row_offset + next];
                        }
                    }
                    if exit_w > 0.0 { exit_acc / exit_w } else { 0.0 }
                } else {
                    let mut sum_w = 0.0f64;
                    let mut acc = 0.0f64;
                    for o in outcomes {
                        if o.weight > 0.0 {
                            sum_w += o.weight;
                            acc += o.weight * scratch.budget_dp[row_offset + o.next_state as usize];
                        }
                    }
                    acc / sum_w
                }
            }
            ActionKind::DesecrationChoose3 => {
                let row = &scratch.budget_dp[row_offset..row_offset + n];
                desecration_expected_max(outcomes, row, &mut scratch.desecration)
            }
        };
        if p > best {
            best = p;
        }
    }

    if graph.salvage_value[s].is_finite() {
        let cost = -graph.salvage_value[s];
        if let Some(b_next) = next_budget_bucket(b, cost, db, max_buckets)? {
            let p = scratch.budget_dp[b_next * n + graph.start_state as usize];
            if p > best {
                best = p;
            }
        }
    }

    Ok(best.clamp(0.0, 1.0))
}

use crate::desecration::desecration_action_expected_max;
use crate::graph::{ActionKind, CraftGraph, SolverError};
use crate::scratch::SolverScratch;

/// Scalar result returned by [`solve_budget_risk`] (zero heap allocations).
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct BudgetRiskResult {
    /// Maximum probability `P(reach GOAL before spending > max_budget)` from `start_state`.
    pub prob_within_budget: f64,
    /// Inner Gauss-Seidel passes executed across budget buckets.
    pub iterations: u32,
}

/// Computes `max P(reach GOAL before spending > max_budget)` via discrete remaining-budget DP
/// in pre-allocated flat `scratch` buffers with **0 heap allocations**.
///
/// When negative costs (salvage credits) are present, runs zero-alloc SPFA to compute the
/// shortest-path net-spend potential `d_start(s)` (detecting negative cycles via shortest-path
/// hop length `>= n`, immune to parallel edges) and indexes the DP by the shifted potential
/// `x = remaining + d_start(s)`. By triangle inequality `d_start(v) <= d_start(u) + c`, `x` is
/// monotonically non-increasing along EVERY edge (including negative salvage edges!), so
/// guaranteed salvage proceeds are preserved accurately without ever overflowing `max_budget`
/// and the entire DP solves in a single forward sweep `b = 0..=buckets`.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, `max_budget < 0`, `buckets == 0`,
/// `scratch` was not pre-allocated for `buckets`, an unbounded negative-cost salvage cycle
/// exists, or iterative zero-slack updates fail to converge.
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
    if !scratch.can_fit_graph(graph) {
        return Err(SolverError::ScratchTooSmall);
    }

    let n = graph.num_states();
    let start = graph.start_state as usize;
    let total_entries = buckets
        .checked_add(1)
        .and_then(|rows| rows.checked_mul(n))
        .ok_or(SolverError::InvalidInput("budget DP table size overflow"))?;
    scratch.ensure_budget_dp_capacity(n, buckets);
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

    let has_neg = graph_has_negative_cost(graph);
    if has_neg {
        compute_min_spend_from_start(graph, scratch)?;
    } else {
        scratch.residual[..n].fill(0.0);
    }

    if max_budget == 0.0 {
        return solve_zero_budget(graph, n, start, has_neg, scratch);
    }

    let db = max_budget / (buckets as f64);
    let tol = 1e-11f64;
    let mut total_passes = 0u32;

    // Because `x = remaining + d_start(s)` never increases along any edge (`eff_cost >= 0`),
    // a single forward pass over `b = 0..=buckets` is exact (only zero-slack cycles iterate inside `b`).
    for b in 0..=buckets {
        let mut inner_converged = false;
        for _ in 0..5_000u32 {
            total_passes = total_passes.saturating_add(1);
            let mut inner_diff = 0.0f64;
            for s in 0..n {
                if graph.is_goal[s] {
                    continue;
                }
                if has_neg {
                    let ds = scratch.residual[s];
                    if !ds.is_finite() || (b as f64) * db - ds < -1e-12 {
                        continue;
                    }
                }
                let best_p = best_prob_at_bucket(graph, s, b, db, has_neg, n, scratch);
                let idx = b * n + s;
                let old = scratch.budget_dp[idx];
                if best_p > old {
                    let diff = best_p - old;
                    if diff > inner_diff {
                        inner_diff = diff;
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

    Ok(BudgetRiskResult {
        prob_within_budget: scratch.budget_dp[buckets * n + start].clamp(0.0, 1.0),
        iterations: total_passes,
    })
}

fn solve_zero_budget(
    graph: &CraftGraph,
    n: usize,
    start: usize,
    has_neg: bool,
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
            if has_neg {
                let ds = scratch.residual[s];
                if !ds.is_finite() || -ds < -1e-12 {
                    continue;
                }
            }
            let best_p = best_prob_at_bucket(graph, s, 0, 0.0, has_neg, n, scratch);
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

/// Zero-allocation SPFA computing shortest-path minimum net spend `d_start(s)` from `start_state`
/// into `scratch.residual[..n]`. Detects negative cycles via shortest-path hop length `len[v] >= n`
/// (stored in `scratch.tarjan_lowlink`), which is immune to parallel edges on acyclic graphs.
fn compute_min_spend_from_start(
    graph: &CraftGraph,
    scratch: &mut SolverScratch,
) -> Result<(), SolverError> {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    scratch.residual[..n].fill(f64::INFINITY);
    scratch.reachable[..n].fill(false);
    scratch.tarjan_lowlink[..n].fill(0);

    scratch.residual[start] = 0.0;
    scratch.reachable[start] = true;
    scratch.bfs_queue[0] = start as u32;
    let mut head = 0usize;
    let mut tail = 1usize;
    let mut count = 1usize;

    while count > 0 {
        let u = scratch.bfs_queue[head] as usize;
        head += 1;
        if head == n {
            head = 0;
        }
        count -= 1;
        scratch.reachable[u] = false;

        let du = scratch.residual[u];
        let len_u = scratch.tarjan_lowlink[u];
        if !du.is_finite() || graph.is_goal[u] {
            continue;
        }

        let mut relax = |v: usize, w: f64| -> Result<(), SolverError> {
            let cand = du + w;
            if cand + 1e-12 < scratch.residual[v] {
                let next_len = len_u.saturating_add(1);
                if (next_len as usize) >= n {
                    return Err(SolverError::UnboundedSalvageCycle);
                }
                scratch.residual[v] = cand;
                scratch.tarjan_lowlink[v] = next_len;
                if !scratch.reachable[v] {
                    scratch.reachable[v] = true;
                    scratch.bfs_queue[tail] = v as u32;
                    tail += 1;
                    if tail == n {
                        tail = 0;
                    }
                    count += 1;
                }
            }
            Ok(())
        };

        let (a_start, a_end) = graph.state_action_range(u);
        for a_idx in a_start..a_end {
            let action = &graph.actions[a_idx as usize];
            let c = graph.action_cost(action);
            for o in graph.action_outcomes(action) {
                if o.weight > 0.0 {
                    relax(o.next_state as usize, c)?;
                }
            }
        }
        if graph.salvage_value[u].is_finite() {
            relax(start, -graph.salvage_value[u])?;
        }
    }

    Ok(())
}

fn graph_has_negative_cost(graph: &CraftGraph) -> bool {
    graph.actions.iter().any(|a| graph.action_cost(a) < 0.0)
        || graph
            .salvage_value
            .iter()
            .any(|&sv| sv.is_finite() && sv > 0.0)
}

/// Computes the shifted potential bucket `b_next <= b` for transition `s -> next` of cost `cost`.
///
/// With `d_start` from SPFA, `eff_cost = d_start(s) + cost - d_start(next) >= 0`, so `x_next <= x`
/// always holds without clamping away salvage income.
#[inline]
fn next_shifted_bucket(
    b: usize,
    cost: f64,
    ds: f64,
    d_next: f64,
    db: f64,
    has_neg: bool,
) -> Option<usize> {
    let eff_cost = if has_neg {
        if !d_next.is_finite() {
            return None;
        }
        (ds + cost - d_next).max(0.0)
    } else {
        cost
    };
    if db == 0.0 {
        return (eff_cost <= 1e-12).then_some(0);
    }
    let x_next = (b as f64) * db - eff_cost;
    if x_next < -1e-12 {
        return None;
    }
    let raw = ((x_next / db) + 1e-12).floor();
    let idx = if raw <= 0.0 { 0 } else { raw as usize };
    Some(idx.min(b))
}

#[allow(clippy::too_many_lines)]
fn best_prob_at_bucket(
    graph: &CraftGraph,
    s: usize,
    b: usize,
    db: f64,
    has_neg: bool,
    n: usize,
    scratch: &mut SolverScratch,
) -> f64 {
    let mut best = scratch.budget_dp[b * n + s];
    let ds = if has_neg { scratch.residual[s] } else { 0.0 };
    let rem_s = (b as f64) * db - ds;
    if rem_s < -1e-12 {
        return best.clamp(0.0, 1.0);
    }

    let (a_start, a_end) = graph.state_action_range(s);
    for a_idx in a_start..a_end {
        let action = &graph.actions[a_idx as usize];
        let cost = graph.action_cost(action);
        // Must afford the action using actual cash remaining BEFORE outcomes resolve.
        if rem_s - cost < -1e-12 {
            continue;
        }

        let outcomes = graph.action_outcomes(action);
        let p = if has_neg {
            match action.kind {
                ActionKind::Stochastic => {
                    // Sum exit weights DIRECTLY without `sum_w - self_same_w` subtraction,
                    // preventing catastrophic cancellation when `self = 1.0` and `exit = 1e-18`!
                    let mut exit_w = 0.0f64;
                    let mut acc = 0.0f64;
                    for o in outcomes {
                        if o.weight <= 0.0 {
                            continue;
                        }
                        let next = o.next_state as usize;
                        let d_next = scratch.residual[next];
                        let Some(b_next) = next_shifted_bucket(b, cost, ds, d_next, db, true)
                        else {
                            exit_w += o.weight;
                            continue;
                        };
                        if next == s && b_next == b {
                            continue;
                        }
                        exit_w += o.weight;
                        acc += o.weight * scratch.budget_dp[b_next * n + next];
                    }
                    if exit_w > 0.0 { acc / exit_w } else { 0.0 }
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    // Stage per-outcome probabilities in pre-allocated `scratch.visits` (0 allocs).
                    for o in outcomes {
                        let next = o.next_state as usize;
                        let d_next = scratch.residual[next];
                        scratch.visits[next] = next_shifted_bucket(b, cost, ds, d_next, db, true)
                            .map_or(0.0, |b_next| scratch.budget_dp[b_next * n + next]);
                    }
                    desecration_action_expected_max(
                        action.kind,
                        outcomes,
                        &scratch.visits,
                        &mut scratch.desecration,
                    )
                }
            }
        } else {
            let Some(b_next) = next_shifted_bucket(b, cost, 0.0, 0.0, db, false) else {
                continue;
            };
            let row_offset = b_next * n;
            match action.kind {
                ActionKind::Stochastic => {
                    if b_next == b {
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
                                acc += o.weight
                                    * scratch.budget_dp[row_offset + o.next_state as usize];
                            }
                        }
                        acc / sum_w
                    }
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    let row = &scratch.budget_dp[row_offset..row_offset + n];
                    desecration_action_expected_max(
                        action.kind,
                        outcomes,
                        row,
                        &mut scratch.desecration,
                    )
                }
            }
        };
        if p > best {
            best = p;
        }
    }

    if graph.salvage_value[s].is_finite() {
        let cost = -graph.salvage_value[s];
        if rem_s - cost >= -1e-12 {
            let start = graph.start_state as usize;
            let d_next = if has_neg {
                scratch.residual[start]
            } else {
                0.0
            };
            if let Some(b_next) = next_shifted_bucket(b, cost, ds, d_next, db, has_neg) {
                let p = scratch.budget_dp[b_next * n + start];
                if p > best {
                    best = p;
                }
            }
        }
    }

    best.clamp(0.0, 1.0)
}

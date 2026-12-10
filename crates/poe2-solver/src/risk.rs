use crate::desecration::{DesecrationScratch, desecration_action_entropic_probs_ranked};

#[inline]
fn risk_desecration_probs_ranked(
    kind: ActionKind,
    outcomes: &[crate::graph::Outcome],
    values: &[f64],
    tie_ranks: Option<&[u32]>,
    theta: f64,
    desecration: &mut DesecrationScratch,
) {
    let _ = desecration_action_entropic_probs_ranked(
        kind,
        outcomes,
        values,
        tie_ranks,
        theta,
        desecration,
    );
}
use crate::graph::{ACTION_NONE, ACTION_SALVAGE, Action, ActionKind, CraftGraph, SolverError};
use crate::scratch::SolverScratch;
use crate::ssp::{
    SspConfig, action_is_safe, action_min_dist, compute_policy_sccs, is_better_q,
    is_policy_proper_from_start, solve_ssp,
};

/// Scalar summary returned by [`solve_risk_sensitive_ssp`] (zero heap allocations).
///
/// The full certainty-equivalent value table and optimal risk-averse policy live in
/// `scratch.values(n)` and `scratch.policy(n)`.
#[derive(Copy, Clone, PartialEq, Debug)]
pub struct RiskSensitiveSolution {
    /// Optimal certainty-equivalent cost from `start_state`:
    /// `J_theta(start) = (1 / theta) * ln(E[exp(theta * total_cost)])`.
    pub certainty_equivalent_cost: f64,
    /// Risk-aversion parameter `theta > 0` actually used.
    pub theta: f64,
    /// Total Howard policy iterations executed.
    pub iterations: u32,
    /// Number of policy strongly connected components evaluated on the final iteration.
    pub scc_count: u32,
}

/// Solves the Entropic / Risk-Sensitive Stochastic Shortest Path problem in shifted log-domain
/// (`J_theta(s) = (1/theta) * ln(E[exp(theta * total_cost)])`, `theta > 0`) via Howard Policy
/// Iteration with shifted multiplicative `BiCGSTAB` policy evaluation and **0 heap allocations**.
///
/// Uses shifted log-sum-exp (`expm1`/`ln_1p`) for policy improvement and singleton SCCs, plus
/// `m_out`-shifted multiplicative `BiCGSTAB` (`u(s) = exp(theta * (J(s) - m_out))`) on multi-state
/// cyclic policy SCCs so `exp(theta * cost)` never overflows `f64` even at `50_000+` Ex while
/// converging in milliseconds on 6,000+ state crafting graphs.
///
/// Certifies both almost-sure `GOAL` reachability (`R subseteq B`) and finite MGF Bellman
/// fixed-point consistency (`rho(D_c P_pi) < 1`) on every reachable state.
///
/// # Errors
/// Returns [`SolverError`] if the graph, `theta`, or scratch is invalid, `GOAL` is unreachable,
/// an unbounded negative-cost salvage cycle exists, no proper policy has a finite MGF at `theta`,
/// or policy iteration does not converge within `cfg.max_iters`.
#[allow(clippy::too_many_lines)]
pub fn solve_risk_sensitive_ssp(
    graph: &CraftGraph,
    theta: f64,
    lambda_time: f64,
    cfg: SspConfig,
    scratch: &mut SolverScratch,
) -> Result<RiskSensitiveSolution, SolverError> {
    graph.validate()?;
    if !theta.is_finite() || theta <= 0.0 {
        return Err(SolverError::InvalidInput(
            "risk parameter theta must be finite and strictly positive",
        ));
    }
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

    // 0. Start from the risk-neutral optimal proper policy (`solve_ssp`):
    //    - Immediately certifies `GoalUnreachable` and `UnboundedSalvageCycle` in milliseconds.
    //    - Provides an already near-optimal warm start so Howard PI converges in 1–4 iterations!
    let warm_cfg = SspConfig {
        tolerance: cfg.tolerance,
        max_iters: cfg.max_iters.max(2_000),
    };
    let _ = solve_ssp(graph, lambda_time, warm_cfg, scratch)?;

    // Collect all safe states into `scratch.scc_nodes[0..safe_len]`.
    let mut safe_len = 0usize;
    for s in 0..n {
        if scratch.safe[s] {
            scratch.scc_nodes[safe_len] = s as u32;
            safe_len += 1;
        }
    }
    if safe_len == 0 {
        return Err(SolverError::GoalUnreachable);
    }

    // 1. Evaluate `pi_neutral` under `J_theta`; if its MGF diverges (e.g. high-variance gamble is
    //    cheaper in expectation while a deterministic or safer cyclic route has finite MGF), run:
    //    (a) backward finite-MGF discovery (acyclic + self-loop routes), then
    //    (b) bounded 0-initialized entropic VI discovery (finite cyclic alternatives).
    let mut last_scc_count = 0usize;
    let mut initial_eval_ready = false;
    if let Ok(sc) = evaluate_risk_policy(graph, safe_len, theta, lambda_time, scratch) {
        initial_eval_ready = true;
        last_scc_count = sc;
    } else if discover_finite_mgf_policy(graph, safe_len, theta, lambda_time, scratch)
        && is_policy_proper_from_start(graph, scratch)
        && let Ok(sc) = evaluate_risk_policy(graph, safe_len, theta, lambda_time, scratch)
    {
        initial_eval_ready = true;
        last_scc_count = sc;
    } else if discover_finite_mgf_cyclic_policy(graph, safe_len, theta, lambda_time, scratch)
        && is_policy_proper_from_start(graph, scratch)
        && let Ok(sc) = evaluate_risk_policy(graph, safe_len, theta, lambda_time, scratch)
    {
        initial_eval_ready = true;
        last_scc_count = sc;
    }

    if !initial_eval_ready {
        return Err(SolverError::NonConverged);
    }

    // If any unreachable safe states still have `+inf` (e.g. an unused alternative cycle whose
    // initial action diverged, even though a finite-MGF cyclic policy exists on that branch!),
    // repair those `+inf` unreachable states once so Howard PI can see & switch onto them!
    if repair_unreachable_inf_states(graph, safe_len, theta, lambda_time, scratch)
        && let Ok(sc) = evaluate_risk_policy(graph, safe_len, theta, lambda_time, scratch)
    {
        last_scc_count = sc;
    }

    // 2. Howard Policy Iteration in shifted log-domain:
    //    Monotonically decreases `J_theta` from the finite-MGF initial policy until exact fixed point.
    let stop_tol = cfg.tolerance.max(1e-7);
    let pi_cap = cfg.max_iters.min(64);
    let mut total_iters = 0u32;
    let mut converged = false;

    for iter in 0..pi_cap {
        total_iters = iter + 1;
        // Snapshot current J for Desecration consistency & improvement checks.
        for pos in 0..safe_len {
            let s = scratch.scc_nodes[pos] as usize;
            scratch.prev_values[s] = scratch.values[s];
        }

        // Greedy policy improvement over all safe non-goal states.
        // (`scratch.tarjan_on_stack[s]` marks states reachable from `start` under the current policy.)
        let mut policy_changed = false;
        let mut max_scaled_gap = 0.0f64;

        for pos in 0..safe_len {
            let s = scratch.scc_nodes[pos] as usize;
            if graph.is_goal[s] {
                scratch.policy[s] = ACTION_NONE;
                continue;
            }
            let prev_v = scratch.prev_values[s];
            let prev_act = scratch.policy[s];
            let is_reach = scratch.tarjan_on_stack[s];
            let (best_q, best_act) = best_risk_action_at_state(
                graph,
                s,
                theta,
                lambda_time,
                prev_act,
                prev_v,
                &scratch.prev_values,
                &scratch.safe,
                &scratch.dist,
                &mut scratch.desecration,
            );
            if best_q == f64::NEG_INFINITY {
                return Err(SolverError::UnboundedSalvageCycle);
            }
            if !best_q.is_finite() || best_act == ACTION_NONE {
                if is_reach {
                    return Err(SolverError::NonConverged);
                }
                continue;
            }
            if prev_v.is_finite() {
                // Check Bellman residual across ALL finite safe states (not only currently reachable
                // states!) because an internal keep/reroll improvement in a temporarily unreachable
                // Echo state can lower its J enough to become a winner in a reachable Desecration!
                let scaled_gap = theta * (best_q - prev_v).abs();
                if scaled_gap > max_scaled_gap {
                    max_scaled_gap = scaled_gap;
                }
                // Keep the tight action-switch threshold (`1e-12 / theta`) so tiny per-step
                // improvements across long low-exit-probability cycles are never missed; SCC
                // linear-solver noise on unchanged Desecration actions is filtered below by
                // checking whether ranked winner probabilities actually changed.
                let tol_improve = (1e-12 / theta).max(4.0 * f64::EPSILON * prev_v.abs());
                if best_act != prev_act {
                    if best_q + tol_improve < prev_v {
                        scratch.policy[s] = best_act;
                        policy_changed = true;
                    }
                } else if prev_act != ACTION_NONE
                    && prev_act != ACTION_SALVAGE
                    && graph.actions[prev_act as usize].kind.is_desecration()
                    && best_q + tol_improve < prev_v
                {
                    // Flag an internal Desecration/Echo improvement only when its cached winner
                    // probabilities actually changed; otherwise the gap is SCC solver noise.
                    let off = scratch.policy_desec_offsets[s];
                    let probs_changed = if off == u32::MAX {
                        scaled_gap > stop_tol
                    } else {
                        let prev_action = &graph.actions[prev_act as usize];
                        let outcomes = graph.action_outcomes(prev_action);
                        risk_desecration_probs_ranked(
                            prev_action.kind,
                            outcomes,
                            &scratch.prev_values,
                            Some(&scratch.dist),
                            theta,
                            &mut scratch.desecration,
                        );
                        let new_probs = scratch.desecration.probs(outcomes.len());
                        let cached = &scratch.policy_desec_probs
                            [off as usize..off as usize + outcomes.len()];
                        new_probs
                            .iter()
                            .zip(cached.iter())
                            .any(|(&a, &b)| (a - b).abs() > 1e-15)
                    };
                    if probs_changed {
                        policy_changed = true;
                    }
                }
            } else {
                // Unreachable state previously had +inf under an unused divergent branch,
                // now discovered a finite action — adopt it!
                scratch.policy[s] = best_act;
                policy_changed = true;
            }
        }

        if !policy_changed && max_scaled_gap <= stop_tol {
            converged = true;
            break;
        }

        // Verify properness of improved policy; extract proper optimal tie-break if needed.
        if !is_policy_proper_from_start(graph, scratch) {
            extract_proper_optimal_risk_policy(graph, theta, lambda_time, cfg.tolerance, scratch);
        }
        if !is_policy_proper_from_start(graph, scratch) {
            if has_negative_risk_trap(graph, theta, lambda_time, scratch) {
                return Err(SolverError::UnboundedSalvageCycle);
            }
            return Err(SolverError::ImproperPolicy);
        }

        // Re-evaluate exact `J_theta` for the improved proper policy.
        if let Ok(sc) = evaluate_risk_policy(graph, safe_len, theta, lambda_time, scratch) {
            last_scc_count = sc;
            // Check shift-invariant value convergence across ALL finite safe states.
            let mut max_scaled_diff = 0.0f64;
            for pos in 0..safe_len {
                let s = scratch.scc_nodes[pos] as usize;
                let v_new = scratch.values[s];
                let v_old = scratch.prev_values[s];
                if !v_new.is_finite() && !v_old.is_finite() {
                    continue;
                }
                if !v_new.is_finite() || !v_old.is_finite() {
                    max_scaled_diff = f64::INFINITY;
                    break;
                }
                let d = theta * (v_new - v_old).abs();
                if d > max_scaled_diff {
                    max_scaled_diff = d;
                }
            }
            // Stop cleanly if policy stabilized, OR if BOTH the Bellman residual and exact
            // policy re-evaluation delta are 1000x tighter than `stop_tol` (prevents BiCGSTAB
            // ~1e-11 tie-breaking oscillation across symmetric actions from hitting `pi_cap`).
            let tight_tol = (stop_tol * 1e-3).min(1e-10);
            if (!policy_changed && max_scaled_diff <= stop_tol)
                || (max_scaled_gap <= tight_tol && max_scaled_diff <= tight_tol)
            {
                converged = true;
                break;
            }
        } else {
            // Restore previous finite values if a borderline policy hit numerical blow-up.
            for pos in 0..safe_len {
                let s = scratch.scc_nodes[pos] as usize;
                scratch.values[s] = scratch.prev_values[s];
            }
            return Err(SolverError::NonConverged);
        }
    }

    if !converged {
        return Err(SolverError::NonConverged);
    }

    let ce_cost = scratch.values[start];
    if !ce_cost.is_finite() {
        return Err(SolverError::NonConverged);
    }

    // Final properness + exact 1-step Bellman fixed-point certificate (`rho(D_c P_pi) < 1`).
    if !is_policy_proper_from_start(graph, scratch) {
        extract_proper_optimal_risk_policy(graph, theta, lambda_time, cfg.tolerance, scratch);
        if !is_policy_proper_from_start(graph, scratch) {
            return Err(SolverError::ImproperPolicy);
        }
    }
    if !verify_risk_policy_fixed_point(graph, theta, lambda_time, scratch) {
        return Err(SolverError::NonConverged);
    }

    Ok(RiskSensitiveSolution {
        certainty_equivalent_cost: scratch.values[start],
        theta,
        iterations: total_iters,
        scc_count: last_scc_count as u32,
    })
}

/// Discovers a finite-MGF proper policy by backward relaxation from `GOAL` (`J = +inf` elsewhere),
/// strictly filtering out self-loops whose MGF diverges (`r >= 1`).
fn discover_finite_mgf_policy(
    graph: &CraftGraph,
    safe_len: usize,
    theta: f64,
    lambda_time: f64,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    for s in 0..n {
        scratch.values[s] = if graph.is_goal[s] { 0.0 } else { f64::INFINITY };
        scratch.policy[s] = ACTION_NONE;
    }

    let max_passes = safe_len.clamp(4, 16);
    for _ in 0..max_passes {
        let mut any_improved = false;
        for pos in 0..safe_len {
            let s = scratch.scc_nodes[pos] as usize;
            if graph.is_goal[s] {
                continue;
            }
            let cur_v = scratch.values[s];
            let cur_act = scratch.policy[s];
            let (best_q, best_act) = best_risk_action_at_state(
                graph,
                s,
                theta,
                lambda_time,
                cur_act,
                cur_v,
                &scratch.values,
                &scratch.safe,
                &scratch.dist,
                &mut scratch.desecration,
            );
            if best_q.is_finite() && best_act != ACTION_NONE && best_q + 1e-12 < cur_v {
                scratch.values[s] = best_q;
                scratch.policy[s] = best_act;
                any_improved = true;
            }
        }
        if !any_improved {
            break;
        }
    }

    if !scratch.values[start].is_finite() {
        return false;
    }
    // Keep any safe states that couldn't reach GOAL via finite-MGF acyclic paths assigned to
    // some safe action if needed, though only states reachable from `start` matter.
    for pos in 0..safe_len {
        let s = scratch.scc_nodes[pos] as usize;
        if !graph.is_goal[s] && scratch.policy[s] == ACTION_NONE {
            // Fall back to any safe action for unreachable states (won't affect start reachability).
            let (a_start, a_end) = graph.state_action_range(s);
            for a_idx in a_start..a_end {
                if action_is_safe(graph, &graph.actions[a_idx as usize], &scratch.safe) {
                    scratch.policy[s] = a_idx;
                    break;
                }
            }
        }
    }
    true
}

/// Discovers a finite-MGF proper policy even when all finite-MGF routes contain multi-state
/// cycles (which `+inf`-initialized backward relaxation cannot see) via bounded 0-initialized
/// entropic Value Iteration: divergent cycles climb past finite cyclic alternatives, allowing
/// greedy selection to lock onto the finite cyclic route. Zero heap allocations.
fn discover_finite_mgf_cyclic_policy(
    graph: &CraftGraph,
    safe_len: usize,
    theta: f64,
    lambda_time: f64,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    for s in 0..n {
        scratch.values[s] = if graph.is_goal[s] || scratch.safe[s] {
            0.0
        } else {
            f64::INFINITY
        };
        scratch.policy[s] = ACTION_NONE;
    }

    let sweeps = if safe_len <= 256 { 256u32 } else { 48u32 };
    for _ in 0..sweeps {
        let mut max_scaled_diff = 0.0f64;
        for pos in 0..safe_len {
            let s = scratch.scc_nodes[pos] as usize;
            if graph.is_goal[s] {
                scratch.values[s] = 0.0;
                continue;
            }
            let prev_v = scratch.values[s];
            let prev_act = scratch.policy[s];
            let (best_q, best_act) = best_risk_action_at_state(
                graph,
                s,
                theta,
                lambda_time,
                prev_act,
                prev_v,
                &scratch.values,
                &scratch.safe,
                &scratch.dist,
                &mut scratch.desecration,
            );
            if !best_q.is_finite() || best_act == ACTION_NONE {
                scratch.values[s] = f64::INFINITY;
                continue;
            }
            let d = theta * (best_q - prev_v).abs();
            if d > max_scaled_diff {
                max_scaled_diff = d;
            }
            scratch.values[s] = best_q;
            scratch.policy[s] = best_act;
        }
        if max_scaled_diff <= 1e-8 {
            break;
        }
    }

    scratch.values[start].is_finite() && scratch.policy[start] != ACTION_NONE
}

/// Repairs safe states that are NOT reachable from `start` under the current policy and currently
/// have `values[s] == +inf` (e.g. an unexplored finite-MGF cyclic alternative whose default
/// `pi_neutral` action diverged). Runs bounded 0-initialized entropic VI strictly on those `+inf`
/// states while holding all finite states frozen, so Howard PI can discover better alternative
/// cyclic branches! Returns `true` if any `+inf` state obtained a finite candidate policy.
fn repair_unreachable_inf_states(
    graph: &CraftGraph,
    safe_len: usize,
    theta: f64,
    lambda_time: f64,
    scratch: &mut SolverScratch,
) -> bool {
    let mut inf_count = 0usize;
    for pos in 0..safe_len {
        let s = scratch.scc_nodes[pos] as usize;
        if !graph.is_goal[s] && !scratch.tarjan_on_stack[s] && !scratch.values[s].is_finite() {
            scratch.prev_values[s] = 0.0;
            inf_count += 1;
        } else {
            scratch.prev_values[s] = scratch.values[s];
        }
    }
    if inf_count == 0 {
        return false;
    }

    let sweeps = if inf_count <= 256 { 128u32 } else { 32u32 };
    for _ in 0..sweeps {
        let mut max_scaled_diff = 0.0f64;
        for pos in 0..safe_len {
            let s = scratch.scc_nodes[pos] as usize;
            if graph.is_goal[s] || scratch.tarjan_on_stack[s] || scratch.values[s].is_finite() {
                continue;
            }
            let prev_v = scratch.prev_values[s];
            let prev_act = scratch.policy[s];
            let (best_q, best_act) = best_risk_action_at_state(
                graph,
                s,
                theta,
                lambda_time,
                prev_act,
                prev_v,
                &scratch.prev_values,
                &scratch.safe,
                &scratch.dist,
                &mut scratch.desecration,
            );
            if !best_q.is_finite() || best_act == ACTION_NONE {
                scratch.prev_values[s] = f64::INFINITY;
                continue;
            }
            let d = theta * (best_q - prev_v).abs();
            if d > max_scaled_diff {
                max_scaled_diff = d;
            }
            scratch.prev_values[s] = best_q;
            scratch.policy[s] = best_act;
        }
        if max_scaled_diff <= 1e-8 {
            break;
        }
    }

    let mut any_repaired = false;
    for pos in 0..safe_len {
        let s = scratch.scc_nodes[pos] as usize;
        if !graph.is_goal[s]
            && !scratch.tarjan_on_stack[s]
            && !scratch.values[s].is_finite()
            && scratch.prev_values[s].is_finite()
        {
            scratch.values[s] = scratch.prev_values[s];
            any_repaired = true;
        }
    }
    any_repaired
}

/// Evaluates a fixed proper policy `scratch.policy` under `J_theta` across all safe states
/// reachable from `start_state` (plus any safe sink states) via policy-SCC decomposition and
/// shifted multiplicative `BiCGSTAB`. Returns `Ok(policy_scc_count)` if finite MGF holds, or
/// `Err(())` if `rho(D_c P_pi) >= 1`. Zero heap allocations.
#[allow(clippy::too_many_lines)]
fn evaluate_risk_policy(
    graph: &CraftGraph,
    safe_len: usize,
    theta: f64,
    lambda_time: f64,
    scratch: &mut SolverScratch,
) -> Result<usize, ()> {
    let start = graph.start_state as usize;

    // Cache `DesecrationChoose3` / `DesecrationChoose3Echo` probs for current fixed policy.
    cache_risk_policy_desec_probs(graph, safe_len, theta, scratch);

    // Compute policy SCCs in reverse topological order (sink SCCs first).
    let subset_buf = core::mem::take(&mut scratch.scc_nodes);
    let policy_buf = core::mem::take(&mut scratch.policy);
    let values_buf = core::mem::take(&mut scratch.values);
    let dist_buf = core::mem::take(&mut scratch.dist);
    let pscc_count = compute_policy_sccs(
        graph,
        &subset_buf[..safe_len],
        &policy_buf,
        &values_buf,
        Some(&dist_buf),
        scratch,
    );
    scratch.scc_nodes = subset_buf;
    scratch.policy = policy_buf;
    scratch.values = values_buf;
    scratch.dist = dist_buf;

    // Mark states actually reachable from `start_state` under `scratch.policy` into
    // `scratch.tarjan_on_stack` (preserved across SCC solves, which use `scratch.reachable`).
    // Unreachable divergent branches get `values[s] = +inf` instead of rejecting a valid finite policy!
    mark_policy_reachable_into_on_stack(graph, theta, scratch);

    for ps_idx in 0..pscc_count {
        let ps_start = scratch.policy_scc_offsets[ps_idx] as usize;
        let ps_end = scratch.policy_scc_offsets[ps_idx + 1] as usize;
        let scc_len = ps_end - ps_start;
        let scc_is_reachable = (ps_start..ps_end)
            .any(|pos| scratch.tarjan_on_stack[scratch.policy_scc_nodes[pos] as usize]);

        if scc_len == 1 {
            let s = scratch.policy_scc_nodes[ps_start] as usize;
            if graph.is_goal[s] {
                scratch.values[s] = 0.0;
                continue;
            }
            let act = scratch.policy[s];
            let q = if act == ACTION_SALVAGE {
                if start == s || !scratch.values[start].is_finite() {
                    f64::INFINITY
                } else {
                    -graph.salvage_value[s] + lambda_time + scratch.values[start]
                }
            } else if act == ACTION_NONE {
                f64::INFINITY
            } else {
                eval_risk_action_q(
                    graph,
                    s,
                    &graph.actions[act as usize],
                    theta,
                    lambda_time,
                    &scratch.values,
                    &scratch.dist,
                    true,
                    &mut scratch.desecration,
                )
            };
            if !q.is_finite() {
                if scc_is_reachable {
                    return Err(());
                }
                scratch.values[s] = f64::INFINITY;
                continue;
            }
            scratch.values[s] = q;
            continue;
        }

        // Multi-state policy SCC: solve shifted multiplicative system `(I - A_C) u = b_C`.
        if !solve_risk_policy_scc_bicgstab(graph, theta, lambda_time, ps_start, ps_end, scratch) {
            if scc_is_reachable {
                return Err(());
            }
            for pos in ps_start..ps_end {
                scratch.values[scratch.policy_scc_nodes[pos] as usize] = f64::INFINITY;
            }
        }
    }

    if !scratch.values[start].is_finite() {
        return Err(());
    }
    Ok(pscc_count)
}

/// Zero-alloc BFS marking states reachable from `start_state` under `scratch.policy`
/// (using cached `policy_desec_probs`) into `scratch.tarjan_on_stack[..n]`.
fn mark_policy_reachable_into_on_stack(
    graph: &CraftGraph,
    theta: f64,
    scratch: &mut SolverScratch,
) {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    scratch.tarjan_on_stack[..n].fill(false);
    if !scratch.safe[start] {
        return;
    }
    scratch.tarjan_on_stack[start] = true;
    scratch.bfs_queue[0] = start as u32;
    let mut head = 0usize;
    let mut tail = 1usize;

    while head < tail {
        let u = scratch.bfs_queue[head] as usize;
        head += 1;
        if graph.is_goal[u] {
            continue;
        }
        let act = scratch.policy[u];
        if act == ACTION_NONE {
            continue;
        }
        if act == ACTION_SALVAGE {
            if !scratch.tarjan_on_stack[start] {
                scratch.tarjan_on_stack[start] = true;
                scratch.bfs_queue[tail] = start as u32;
                tail += 1;
            }
            continue;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        if !scratch.tarjan_on_stack[next] {
                            scratch.tarjan_on_stack[next] = true;
                            scratch.bfs_queue[tail] = next as u32;
                            tail += 1;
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
                    risk_desecration_probs_ranked(
                        action.kind,
                        outcomes,
                        &scratch.values,
                        Some(&scratch.dist),
                        theta,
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
                        if !scratch.tarjan_on_stack[next] {
                            scratch.tarjan_on_stack[next] = true;
                            scratch.bfs_queue[tail] = next as u32;
                            tail += 1;
                        }
                    }
                }
            }
        }
    }
}

fn cache_risk_policy_desec_probs(
    graph: &CraftGraph,
    safe_len: usize,
    theta: f64,
    scratch: &mut SolverScratch,
) {
    let n = graph.num_states();
    scratch.policy_desec_offsets[..n].fill(u32::MAX);
    let mut cursor = 0usize;
    let cap = scratch.policy_desec_probs.len();

    for pos in 0..safe_len {
        let s = scratch.scc_nodes[pos] as usize;
        if graph.is_goal[s] {
            continue;
        }
        let act = scratch.policy[s];
        if act == ACTION_NONE || act == ACTION_SALVAGE {
            continue;
        }
        let action = &graph.actions[act as usize];
        if !action.kind.is_desecration() {
            continue;
        }
        let outcomes = graph.action_outcomes(action);
        if cursor + outcomes.len() > cap {
            continue;
        }
        risk_desecration_probs_ranked(
            action.kind,
            outcomes,
            &scratch.values,
            Some(&scratch.dist),
            theta,
            &mut scratch.desecration,
        );
        let probs = scratch.desecration.probs(outcomes.len());
        scratch.policy_desec_offsets[s] = cursor as u32;
        scratch.policy_desec_probs[cursor..cursor + outcomes.len()].copy_from_slice(probs);
        cursor += outcomes.len();
    }
}

/// Solves `(I - A_C) u = b_C` for shifted multiplicative values `u(s) = exp(theta * (J(s) - m_out))`
/// on a multi-state policy SCC `ps_start..ps_end` using zero-alloc `BiCGSTAB`.
///
/// Certifies finite MGF (`rho(A_C) < 1`) via the M-matrix theorem: every `u(s)` must be strictly
/// positive and finite with small residual. Falls back to bounded log-domain GS if `theta * c > 200`.
#[allow(clippy::too_many_lines)]
fn solve_risk_policy_scc_bicgstab(
    graph: &CraftGraph,
    theta: f64,
    lambda_time: f64,
    ps_start: usize,
    ps_end: usize,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;

    // Mark SCC membership in `scratch.reachable`.
    scratch.reachable[..n].fill(false);
    for pos in ps_start..ps_end {
        scratch.reachable[scratch.policy_scc_nodes[pos] as usize] = true;
    }

    // 1. Compute `m_out = max_{s in C, j not in C} J[j]` and check `max_{s in C} (theta * c_s)`.
    let mut m_out = f64::NEG_INFINITY;
    let mut max_tc = f64::NEG_INFINITY;
    let mut has_exit = false;

    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[s] {
            continue;
        }
        let act = scratch.policy[s];
        if act == ACTION_NONE {
            return false;
        }
        if act == ACTION_SALVAGE {
            if start == s {
                return false;
            }
            let tc = theta * (-graph.salvage_value[s] + lambda_time);
            if tc > max_tc {
                max_tc = tc;
            }
            if !scratch.reachable[start] {
                let v = scratch.values[start];
                if !v.is_finite() {
                    return false;
                }
                if v > m_out {
                    m_out = v;
                }
                has_exit = true;
            }
            continue;
        }
        let action = &graph.actions[act as usize];
        let step_cost = graph.action_cost(action) + lambda_time;
        let tc = theta * step_cost;
        if tc > max_tc {
            max_tc = tc;
        }
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        if !scratch.reachable[next] {
                            let v = scratch.values[next];
                            if !v.is_finite() {
                                return false;
                            }
                            if v > m_out {
                                m_out = v;
                            }
                            has_exit = true;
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
                    risk_desecration_probs_ranked(
                        action.kind,
                        outcomes,
                        &scratch.values,
                        Some(&scratch.dist),
                        theta,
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
                        if !scratch.reachable[next] {
                            let v = scratch.values[next];
                            if !v.is_finite() {
                                return false;
                            }
                            if v > m_out {
                                m_out = v;
                            }
                            has_exit = true;
                        }
                    }
                }
            }
        }
    }

    if !has_exit || !m_out.is_finite() {
        return false;
    }

    // If any step inside the cyclic SCC has `theta * c > 200`, `exp(theta * c)` overflows f64;
    // try a short log-domain Gauss-Seidel fallback (which finishes quickly if p_cycle is tiny,
    // or cleanly rejects infinite MGF).
    if max_tc > 200.0 {
        return solve_risk_policy_scc_log_gs(graph, theta, lambda_time, ps_start, ps_end, scratch);
    }

    // 2. Assemble RHS `b_C` and per-state scale `exp(theta * c_s) / (1 - p_ss * exp(theta * c_s))`
    //    into `scratch.visits[s]` (reusing pre-allocated `visits` buffer!).
    let mut b_inf = 0.0f64;
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[s] {
            scratch.visits[s] = 0.0;
            scratch.bicg_rhs[s] = (-theta * m_out).exp();
            scratch.bicg_x[s] = scratch.bicg_rhs[s];
            continue;
        }
        let act = scratch.policy[s];
        let (scale_s, rhs_s) = if act == ACTION_SALVAGE {
            let tc = theta * (-graph.salvage_value[s] + lambda_time);
            let e_c = tc.exp();
            let rhs = if scratch.reachable[start] {
                0.0
            } else {
                e_c * (theta * (scratch.values[start] - m_out)).exp()
            };
            (e_c, rhs)
        } else {
            let action = &graph.actions[act as usize];
            let step_cost = graph.action_cost(action) + lambda_time;
            let tc = theta * step_cost;
            let e_c = tc.exp();
            let outcomes = graph.action_outcomes(action);
            match action.kind {
                ActionKind::Stochastic => {
                    let mut self_w = 0.0f64;
                    let mut total_w = 0.0f64;
                    let mut out_sum = 0.0f64;
                    for o in outcomes {
                        if o.weight > 0.0 {
                            total_w += o.weight;
                            let next = o.next_state as usize;
                            if next == s {
                                self_w += o.weight;
                            } else if !scratch.reachable[next] {
                                let z = theta * (scratch.values[next] - m_out);
                                out_sum += o.weight * z.exp();
                            }
                        }
                    }
                    if total_w <= 0.0 {
                        return false;
                    }
                    let p_ss = self_w / total_w;
                    let denom = 1.0 - p_ss * e_c;
                    if !denom.is_finite() || denom <= 1e-15 {
                        return false;
                    }
                    let scale = e_c / denom;
                    (scale, scale * (out_sum / total_w))
                }
                ActionKind::DesecrationChoose3
                | ActionKind::DesecrationChoose3Echo
                | ActionKind::DesecrationChoose3Lich { .. }
                | ActionKind::DesecrationChoose3LichEcho { .. } => {
                    let off = scratch.policy_desec_offsets[s];
                    let probs: &[f64] = if off == u32::MAX {
                        risk_desecration_probs_ranked(
                            action.kind,
                            outcomes,
                            &scratch.values,
                            Some(&scratch.dist),
                            theta,
                            &mut scratch.desecration,
                        );
                        scratch.desecration.probs(outcomes.len())
                    } else {
                        let start_i = off as usize;
                        &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                    };
                    let mut self_p = 0.0f64;
                    let mut out_sum = 0.0f64;
                    for (idx, o) in outcomes.iter().enumerate() {
                        let pr = probs[idx];
                        if pr > 0.0 {
                            let next = o.next_state as usize;
                            if next == s {
                                self_p += pr;
                            } else if !scratch.reachable[next] {
                                let z = theta * (scratch.values[next] - m_out);
                                out_sum += pr * z.exp();
                            }
                        }
                    }
                    let denom = 1.0 - self_p * e_c;
                    if !denom.is_finite() || denom <= 1e-15 {
                        return false;
                    }
                    let scale = e_c / denom;
                    (scale, scale * out_sum)
                }
            }
        };
        if !scale_s.is_finite() || !rhs_s.is_finite() {
            return false;
        }
        scratch.visits[s] = scale_s;
        scratch.bicg_rhs[s] = rhs_s;
        // Warm-start `u(s)` from previous `values[s]` if well-conditioned, else `1.0`.
        let prev_z = theta * (scratch.values[s] - m_out);
        scratch.bicg_x[s] = if prev_z.is_finite() && (-100.0..=100.0).contains(&prev_z) {
            prev_z.exp()
        } else {
            1.0
        };
        if rhs_s.abs() > b_inf {
            b_inf = rhs_s.abs();
        }
    }

    if b_inf <= 0.0 {
        return false;
    }

    // Fast exact single-hub solver: PoE 2 crafting policy-SCCs almost always cycle solely through
    // one restart hub (`HUB_MARKET_STATE` or a fractured base). Solving `u(s) = A(s) + B(s) * u(h)`
    // converges in ~8 sweeps (< 1ms) AND proves `rho(A_C) >= 1` immediately when `B(h) >= 1`!
    if let Some(hub_res) =
        try_solve_risk_policy_scc_single_hub(graph, theta, m_out, ps_start, ps_end, scratch)
    {
        return hub_res;
    }

    let scc_slice = &scratch.policy_scc_nodes[ps_start..ps_end];
    let mut solved = false;

    for restart in 0..2u8 {
        if restart == 1 {
            for &u_u32 in scc_slice {
                scratch.bicg_x[u_u32 as usize] = 1.0;
            }
        }
        if !apply_risk_policy_operator(
            graph,
            scc_slice,
            &scratch.reachable,
            &scratch.policy,
            &scratch.visits,
            &scratch.values,
            &scratch.dist,
            theta,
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
        let use_perturbed_r0 = restart == 1;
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
            let tol_s = (1e-10 * b_inf).max(16.0 * f64::EPSILON * scratch.bicg_x[s].abs());
            if r.abs() > tol_s {
                init_ok = false;
            }
            if r.abs() > max_r {
                max_r = r.abs();
            }
        }
        if init_ok {
            solved = true;
            break;
        }

        let mut rho_prev = 1.0f64;
        let mut alpha = 1.0f64;
        let mut omega = 1.0f64;

        for _iter in 0..120u32 {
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

            if !apply_risk_policy_operator(
                graph,
                scc_slice,
                &scratch.reachable,
                &scratch.policy,
                &scratch.visits,
                &scratch.values,
                &scratch.dist,
                theta,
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

            let mut s_ok = true;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                let sv = scratch.residual[s] - alpha * scratch.bicg_v[s];
                scratch.next_residual[s] = sv;
                let x_half = scratch.bicg_x[s] + alpha * scratch.bicg_p[s];
                let tol_s = (1e-10 * b_inf).max(16.0 * f64::EPSILON * x_half.abs());
                if sv.abs() > tol_s {
                    s_ok = false;
                }
            }
            if s_ok {
                for &u_u32 in scc_slice {
                    let s = u_u32 as usize;
                    scratch.bicg_x[s] += alpha * scratch.bicg_p[s];
                }
                solved = true;
                break;
            }

            if !apply_risk_policy_operator(
                graph,
                scc_slice,
                &scratch.reachable,
                &scratch.policy,
                &scratch.visits,
                &scratch.values,
                &scratch.dist,
                theta,
                &scratch.policy_desec_offsets,
                &scratch.policy_desec_probs,
                &scratch.next_residual,
                &mut scratch.bicg_t,
                &mut scratch.desecration,
            ) {
                return false;
            }

            let mut ts = 0.0f64;
            let mut tt = 0.0f64;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                ts += scratch.bicg_t[s] * scratch.next_residual[s];
                tt += scratch.bicg_t[s] * scratch.bicg_t[s];
            }
            if !tt.is_finite() || tt <= 1e-300 {
                break;
            }
            omega = ts / tt;
            if !omega.is_finite() || omega.abs() <= 1e-300 {
                break;
            }

            let mut all_ok = true;
            for &u_u32 in scc_slice {
                let s = u_u32 as usize;
                let x_new = scratch.bicg_x[s]
                    + alpha * scratch.bicg_p[s]
                    + omega * scratch.next_residual[s];
                let r_new = scratch.next_residual[s] - omega * scratch.bicg_t[s];
                scratch.bicg_x[s] = x_new;
                scratch.residual[s] = r_new;
                let tol_s = (1e-10 * b_inf).max(16.0 * f64::EPSILON * x_new.abs());
                if r_new.abs() > tol_s || !x_new.is_finite() {
                    all_ok = false;
                }
            }
            rho_prev = rho;
            if all_ok {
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

    // M-matrix positivity & exact residual verification: `u > 0` iff `rho(A_C) < 1`!
    if !apply_risk_policy_operator(
        graph,
        scc_slice,
        &scratch.reachable,
        &scratch.policy,
        &scratch.visits,
        &scratch.values,
        &scratch.dist,
        theta,
        &scratch.policy_desec_offsets,
        &scratch.policy_desec_probs,
        &scratch.bicg_x,
        &mut scratch.bicg_v,
        &mut scratch.desecration,
    ) {
        return false;
    }

    for &u_u32 in scc_slice {
        let s = u_u32 as usize;
        let u_val = scratch.bicg_x[s];
        if !u_val.is_finite() || u_val <= 0.0 {
            return false;
        }
        let r = (scratch.bicg_rhs[s] - scratch.bicg_v[s]).abs();
        let tol = 1e-6 * b_inf.max(u_val);
        if r > tol {
            return false;
        }
    }

    for &u_u32 in scc_slice {
        let s = u_u32 as usize;
        let j_val = m_out + scratch.bicg_x[s].ln() / theta;
        if !j_val.is_finite() {
            return false;
        }
        scratch.values[s] = j_val;
    }
    true
}

/// Exact single-hub multiplicative solver for `u(s) = A(s) + B(s) * u(h)` on a policy SCC.
///
/// Returns:
/// - `Some(true)` if solved accurately and `values[s]` updated for all `s in C`.
/// - `Some(false)` if provably `rho(A_C) >= 1` (`B_h >= 1` or non-positive/overflowing `u`).
/// - `None` if the SCC is multi-hub (sub-graph without `h` did not converge in 48 sweeps),
///   signaling the caller to fall back to `BiCGSTAB`.
#[allow(clippy::too_many_lines)]
fn try_solve_risk_policy_scc_single_hub(
    graph: &CraftGraph,
    theta: f64,
    m_out: f64,
    ps_start: usize,
    ps_end: usize,
    scratch: &mut SolverScratch,
) -> Option<bool> {
    let start = graph.start_state as usize;

    // 1. Pick highest in-degree node inside `C` as candidate hub (reusing `tarjan_lowlink`).
    for pos in ps_start..ps_end {
        scratch.tarjan_lowlink[scratch.policy_scc_nodes[pos] as usize] = 0;
    }
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[s] {
            continue;
        }
        let act = scratch.policy[s];
        if act == ACTION_SALVAGE {
            if start != s && scratch.reachable[start] {
                scratch.tarjan_lowlink[start] = scratch.tarjan_lowlink[start].saturating_add(1);
            }
            continue;
        }
        if act == ACTION_NONE {
            return Some(false);
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        if next != s && scratch.reachable[next] {
                            scratch.tarjan_lowlink[next] =
                                scratch.tarjan_lowlink[next].saturating_add(1);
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
                    risk_desecration_probs_ranked(
                        action.kind,
                        outcomes,
                        &scratch.values,
                        Some(&scratch.dist),
                        theta,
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
                        if next != s && scratch.reachable[next] {
                            scratch.tarjan_lowlink[next] =
                                scratch.tarjan_lowlink[next].saturating_add(1);
                        }
                    }
                }
            }
        }
    }

    let mut hub = None;
    let mut best_deg = 0u32;
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        let deg = scratch.tarjan_lowlink[s];
        if deg > best_deg {
            best_deg = deg;
            hub = Some(s);
        }
    }
    let hub = hub?;

    // 2. Initialize `A(s)` in `scratch.residual[s]` and `B(s)` in `scratch.next_residual[s]`.
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        scratch.residual[s] = 0.0;
        scratch.next_residual[s] = if s == hub { 1.0 } else { 0.0 };
    }

    // 3. Sweep `C \ {hub}` to compute `A(s), B(s)`. Converges in ~6–12 sweeps for single-hub SCCs!
    let mut converged = false;
    for _ in 0..48u32 {
        let mut max_diff = 0.0f64;
        let mut peak = 1.0f64;
        for pos in ps_start..ps_end {
            let s = scratch.policy_scc_nodes[pos] as usize;
            if s == hub || graph.is_goal[s] {
                continue;
            }
            let (a_new, b_new) = eval_ab_step(graph, s, start, theta, scratch)?;
            if !a_new.is_finite() || !b_new.is_finite() {
                return Some(false);
            }
            let da = (a_new - scratch.residual[s]).abs();
            let db = (b_new - scratch.next_residual[s]).abs();
            if da > max_diff {
                max_diff = da;
            }
            if db > max_diff {
                max_diff = db;
            }
            if a_new.abs() > peak {
                peak = a_new.abs();
            }
            if b_new.abs() > peak {
                peak = b_new.abs();
            }
            scratch.residual[s] = a_new;
            scratch.next_residual[s] = b_new;
        }
        if max_diff <= 1e-11 * peak {
            converged = true;
            break;
        }
    }
    if !converged {
        return None;
    }

    // 4. Close the loop at `hub`: `u(hub) = a_hub + b_hub * u(hub)`.
    let (a_hub, b_hub) = eval_ab_step(graph, hub, start, theta, scratch)?;
    if !a_hub.is_finite() || !b_hub.is_finite() || b_hub >= 1.0 || a_hub <= 0.0 {
        // Provable spectral radius >= 1 (MGF diverges)!
        return Some(false);
    }
    let u_hub = a_hub / (1.0 - b_hub);
    if !u_hub.is_finite() || u_hub <= 0.0 {
        return Some(false);
    }

    // 5. Reconstruct `J(s) = m_out + ln(A(s) + B(s) * u_hub) / theta` for all `s in C`.
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        let u_s = if s == hub {
            u_hub
        } else {
            scratch.residual[s] + scratch.next_residual[s] * u_hub
        };
        if !u_s.is_finite() || u_s <= 0.0 {
            return Some(false);
        }
        let j_s = m_out + u_s.ln() / theta;
        if !j_s.is_finite() {
            return Some(false);
        }
        scratch.values[s] = j_s;
    }
    Some(true)
}

#[inline]
fn eval_ab_step(
    graph: &CraftGraph,
    s: usize,
    start: usize,
    theta: f64,
    scratch: &mut SolverScratch,
) -> Option<(f64, f64)> {
    let scale_s = scratch.visits[s];
    let rhs_s = scratch.bicg_rhs[s];
    let act = scratch.policy[s];
    if act == ACTION_SALVAGE {
        if start == s {
            return None;
        }
        return if scratch.reachable[start] {
            Some((
                rhs_s + scale_s * scratch.residual[start],
                scale_s * scratch.next_residual[start],
            ))
        } else {
            Some((rhs_s, 0.0))
        };
    }
    if act == ACTION_NONE {
        return None;
    }
    let action = &graph.actions[act as usize];
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            let mut total_w = 0.0f64;
            let mut sum_a = 0.0f64;
            let mut sum_b = 0.0f64;
            for o in outcomes {
                if o.weight > 0.0 {
                    total_w += o.weight;
                    let next = o.next_state as usize;
                    if next != s && scratch.reachable[next] {
                        sum_a += o.weight * scratch.residual[next];
                        sum_b += o.weight * scratch.next_residual[next];
                    }
                }
            }
            if total_w <= 0.0 {
                return None;
            }
            Some((
                rhs_s + scale_s * (sum_a / total_w),
                scale_s * (sum_b / total_w),
            ))
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            let off = scratch.policy_desec_offsets[s];
            let probs: &[f64] = if off == u32::MAX {
                risk_desecration_probs_ranked(
                    action.kind,
                    outcomes,
                    &scratch.values,
                    Some(&scratch.dist),
                    theta,
                    &mut scratch.desecration,
                );
                scratch.desecration.probs(outcomes.len())
            } else {
                let start_i = off as usize;
                &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
            };
            let mut sum_a = 0.0f64;
            let mut sum_b = 0.0f64;
            for (idx, o) in outcomes.iter().enumerate() {
                let pr = probs[idx];
                if pr > 0.0 {
                    let next = o.next_state as usize;
                    if next != s && scratch.reachable[next] {
                        sum_a += pr * scratch.residual[next];
                        sum_b += pr * scratch.next_residual[next];
                    }
                }
            }
            Some((rhs_s + scale_s * sum_a, scale_s * sum_b))
        }
    }
}

/// Applies `y = (I - A_C) x` where `A_C(s, j) = scale[s] * P_pi(s, j)` for `j in C, j != s`.
#[allow(clippy::too_many_arguments)]
fn apply_risk_policy_operator(
    graph: &CraftGraph,
    scc_nodes: &[u32],
    in_scc: &[bool],
    policy: &[u32],
    scales: &[f64],
    rank_vals: &[f64],
    dist: &[u32],
    theta: f64,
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
        let factor = scales[s];
        if act == ACTION_SALVAGE {
            if start == s {
                return false;
            }
            out_y[s] = if in_scc[start] {
                x[s] - factor * x[start]
            } else {
                x[s]
            };
            continue;
        }
        if act == ACTION_NONE {
            return false;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                let mut total_w = 0.0f64;
                let mut sum_in = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        total_w += o.weight;
                        let next = o.next_state as usize;
                        if next != s && in_scc[next] {
                            sum_in += o.weight * x[next];
                        }
                    }
                }
                if total_w <= 0.0 {
                    return false;
                }
                out_y[s] = x[s] - factor * (sum_in / total_w);
            }
            ActionKind::DesecrationChoose3
            | ActionKind::DesecrationChoose3Echo
            | ActionKind::DesecrationChoose3Lich { .. }
            | ActionKind::DesecrationChoose3LichEcho { .. } => {
                let off = desec_offsets[s];
                let probs: &[f64] = if off == u32::MAX {
                    risk_desecration_probs_ranked(
                        action.kind,
                        outcomes,
                        rank_vals,
                        Some(dist),
                        theta,
                        desecration,
                    );
                    desecration.probs(outcomes.len())
                } else {
                    let start_i = off as usize;
                    &desec_probs[start_i..start_i + outcomes.len()]
                };
                let mut sum_in = 0.0f64;
                for (idx, o) in outcomes.iter().enumerate() {
                    let pr = probs[idx];
                    if pr > 0.0 {
                        let next = o.next_state as usize;
                        if next != s && in_scc[next] {
                            sum_in += pr * x[next];
                        }
                    }
                }
                out_y[s] = x[s] - factor * sum_in;
            }
        }
    }
    true
}

/// Bounded log-domain Gauss-Seidel fallback when `max_{s in C} (theta * c_s) > 200.0`,
/// paired with an exact shift-invariant Perron-Frobenius spectral certificate (`rho(D_c P_C) < 1`)
/// so huge exit costs (e.g. `1e9 Ex`) can NEVER mask a divergent cycle (`rho >= 1`).
#[allow(clippy::too_many_lines)]
fn solve_risk_policy_scc_log_gs(
    graph: &CraftGraph,
    theta: f64,
    lambda_time: f64,
    ps_start: usize,
    ps_end: usize,
    scratch: &mut SolverScratch,
) -> bool {
    let start = graph.start_state as usize;
    let value_cap = 1e14 / theta.min(1.0);
    let mut converged = false;
    for _ in 0..256u32 {
        let mut max_scaled_diff = 0.0f64;
        for pos in ps_start..ps_end {
            let s = scratch.policy_scc_nodes[pos] as usize;
            if graph.is_goal[s] {
                scratch.values[s] = 0.0;
                continue;
            }
            let act = scratch.policy[s];
            let q = if act == ACTION_SALVAGE {
                if start == s {
                    return false;
                }
                -graph.salvage_value[s] + lambda_time + scratch.values[start]
            } else if act == ACTION_NONE {
                return false;
            } else {
                eval_risk_action_q(
                    graph,
                    s,
                    &graph.actions[act as usize],
                    theta,
                    lambda_time,
                    &scratch.values,
                    &scratch.dist,
                    true,
                    &mut scratch.desecration,
                )
            };
            if !q.is_finite() || q.abs() > value_cap {
                return false;
            }
            let scaled_d = theta * (q - scratch.values[s]).abs();
            if scaled_d > max_scaled_diff {
                max_scaled_diff = scaled_d;
            }
            scratch.values[s] = q;
        }
        if max_scaled_diff <= 1e-10 {
            converged = true;
            break;
        }
    }
    if !converged {
        return false;
    }

    // Exact shift-invariant Perron-Frobenius certificate on irreducible SCC `C`:
    // With `z(s) = exp(theta * J(s)) > 0`, compute `alpha_s = (D_c P_C z)_s / z_s` and
    // `beta_s = (D_c P_out z)_s / z_s`. Because `c_s + J(j) - J(s)` cancels any constant
    // offset (even `1e9 Ex`!), `alpha_s + beta_s == 1`, `alpha_s <= 1` for all `s in C`,
    // and `beta_s > 0` on at least one exit state rigorously proves `rho(D_c P_C) < 1`!
    let mut any_strict_exit = false;
    for pos in ps_start..ps_end {
        let s = scratch.policy_scc_nodes[pos] as usize;
        if graph.is_goal[s] {
            continue;
        }
        let js = scratch.values[s];
        if !js.is_finite() {
            return false;
        }
        let act = scratch.policy[s];
        let (alpha_s, beta_s) = if act == ACTION_SALVAGE {
            if start == s {
                return false;
            }
            let z = theta * (-graph.salvage_value[s] + lambda_time + scratch.values[start] - js);
            let w = z.exp();
            if scratch.reachable[start] {
                (w, 0.0)
            } else {
                (0.0, w)
            }
        } else if act == ACTION_NONE {
            return false;
        } else {
            let action = &graph.actions[act as usize];
            let c_s = graph.action_cost(action) + lambda_time;
            let outcomes = graph.action_outcomes(action);
            let mut a_sum = 0.0f64;
            let mut b_sum = 0.0f64;
            match action.kind {
                ActionKind::Stochastic => {
                    let mut total_w = 0.0f64;
                    for o in outcomes {
                        if o.weight > 0.0 {
                            total_w += o.weight;
                        }
                    }
                    if total_w <= 0.0 {
                        return false;
                    }
                    for o in outcomes {
                        if o.weight > 0.0 {
                            let next = o.next_state as usize;
                            let p = o.weight / total_w;
                            let z = theta * (c_s + scratch.values[next] - js);
                            let term = p * z.exp();
                            if scratch.reachable[next] {
                                a_sum += term;
                            } else {
                                b_sum += term;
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
                        risk_desecration_probs_ranked(
                            action.kind,
                            outcomes,
                            &scratch.values,
                            Some(&scratch.dist),
                            theta,
                            &mut scratch.desecration,
                        );
                        scratch.desecration.probs(outcomes.len())
                    } else {
                        let start_i = off as usize;
                        &scratch.policy_desec_probs[start_i..start_i + outcomes.len()]
                    };
                    for (idx, o) in outcomes.iter().enumerate() {
                        let p = probs[idx];
                        if p > 0.0 {
                            let next = o.next_state as usize;
                            let z = theta * (c_s + scratch.values[next] - js);
                            let term = p * z.exp();
                            if scratch.reachable[next] {
                                a_sum += term;
                            } else {
                                b_sum += term;
                            }
                        }
                    }
                }
            }
            (a_sum, b_sum)
        };
        if !alpha_s.is_finite() || !beta_s.is_finite() {
            return false;
        }
        if (alpha_s + beta_s - 1.0).abs() > 1e-7 {
            return false;
        }
        if alpha_s > 1.0 + 1e-12 {
            return false;
        }
        if beta_s > 1e-15 && alpha_s < 1.0 - 1e-15 {
            any_strict_exit = true;
        }
    }
    any_strict_exit
}

#[allow(clippy::too_many_arguments)]
fn best_risk_action_at_state(
    graph: &CraftGraph,
    s: usize,
    theta: f64,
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
        let q = eval_risk_action_q(
            graph,
            s,
            action,
            theta,
            lambda_time,
            values,
            dist,
            true,
            desecration,
        );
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
                f64::INFINITY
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

    let rel_tie = 4.0 * f64::EPSILON * prev_v.abs();
    if prev_act != ACTION_NONE
        && prev_v.is_finite()
        && (best_q - prev_v).abs() <= rel_tie
        && best_act != prev_act
    {
        let prev_q = if prev_act == ACTION_SALVAGE {
            if start == s {
                f64::INFINITY
            } else {
                -graph.salvage_value[s] + lambda_time + values[start]
            }
        } else {
            eval_risk_action_q(
                graph,
                s,
                &graph.actions[prev_act as usize],
                theta,
                lambda_time,
                values,
                dist,
                true,
                desecration,
            )
        };
        if prev_q <= best_q + rel_tie {
            return (prev_q, prev_act);
        }
    }

    (best_q, best_act)
}

/// Evaluates the entropic certainty-equivalent Q-value in shifted log-domain (`expm1` / `ln_1p`):
/// `Q_theta(s, a) = c(s, a) + m + (1 / theta) * ln(sum_j p_j * exp(theta * (J(j) - m)))`,
/// optionally eliminating direct self-loops `s -> s` analytically without `1 - p_ss` cancellation:
/// `r = (w_ss / w_exit) * expm1(theta * c)`, finite iff `r < 1.0`, adding `-ln_1p(-r) / theta`.
#[inline]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn eval_risk_action_q(
    graph: &CraftGraph,
    s: usize,
    action: &Action,
    theta: f64,
    lambda_time: f64,
    values: &[f64],
    dist: &[u32],
    eliminate_self_loop: bool,
    desecration: &mut DesecrationScratch,
) -> f64 {
    let step_cost = graph.action_cost(action) + lambda_time;
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => {
            if eliminate_self_loop {
                let mut self_w = 0.0f64;
                let mut exit_w = 0.0f64;
                let mut m_exit = f64::NEG_INFINITY;
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        if next == s {
                            self_w += o.weight;
                        } else {
                            let v = values[next];
                            if v == f64::INFINITY || v.is_nan() {
                                return f64::INFINITY;
                            }
                            if v == f64::NEG_INFINITY {
                                return f64::NEG_INFINITY;
                            }
                            exit_w += o.weight;
                            if v > m_exit {
                                m_exit = v;
                            }
                        }
                    }
                }
                if exit_w <= 0.0 {
                    return if step_cost < 0.0 {
                        f64::NEG_INFINITY
                    } else {
                        f64::INFINITY
                    };
                }
                let ln_self_factor = if self_w > 0.0 {
                    let tc = theta * step_cost;
                    if tc >= 700.0 {
                        return f64::INFINITY;
                    }
                    let r = (self_w / exit_w) * tc.exp_m1();
                    if !r.is_finite() || r >= 1.0 {
                        return f64::INFINITY;
                    }
                    -(-r).ln_1p()
                } else {
                    0.0
                };
                let mut delta = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        if next != s {
                            let z = theta * (values[next] - m_exit);
                            delta += (o.weight / exit_w) * z.exp_m1();
                        }
                    }
                }
                let ln_cond = if delta > -0.5 && delta.is_finite() {
                    delta.ln_1p()
                } else {
                    let mut cond_sum = 0.0f64;
                    for o in outcomes {
                        if o.weight > 0.0 {
                            let next = o.next_state as usize;
                            if next != s {
                                let z = theta * (values[next] - m_exit);
                                cond_sum += (o.weight / exit_w) * z.exp();
                            }
                        }
                    }
                    cond_sum.ln()
                };
                step_cost + m_exit + (ln_cond + ln_self_factor) / theta
            } else {
                let mut total_w = 0.0f64;
                let mut m_all = f64::NEG_INFINITY;
                for o in outcomes {
                    if o.weight > 0.0 {
                        let v = values[o.next_state as usize];
                        if v == f64::INFINITY || v.is_nan() {
                            return f64::INFINITY;
                        }
                        if v == f64::NEG_INFINITY {
                            return f64::NEG_INFINITY;
                        }
                        total_w += o.weight;
                        if v > m_all {
                            m_all = v;
                        }
                    }
                }
                if total_w <= 0.0 {
                    return f64::INFINITY;
                }
                let mut delta = 0.0f64;
                for o in outcomes {
                    if o.weight > 0.0 {
                        let z = theta * (values[o.next_state as usize] - m_all);
                        delta += (o.weight / total_w) * z.exp_m1();
                    }
                }
                let ln_cond = if delta > -0.5 && delta.is_finite() {
                    delta.ln_1p()
                } else {
                    let mut cond_sum = 0.0f64;
                    for o in outcomes {
                        if o.weight > 0.0 {
                            let z = theta * (values[o.next_state as usize] - m_all);
                            cond_sum += (o.weight / total_w) * z.exp();
                        }
                    }
                    cond_sum.ln()
                };
                step_cost + m_all + ln_cond / theta
            }
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            // Since x -> exp(theta * x) is strictly increasing for theta > 0, minimizing J_theta
            // selects the exact same unveil winner order as minimizing values directly; for Echo,
            // entropic optimal stopping compares J[s_i] against J_reroll = (1/theta)*ln(E[exp(theta*J(X))]).
            risk_desecration_probs_ranked(
                action.kind,
                outcomes,
                values,
                Some(dist),
                theta,
                desecration,
            );
            let probs = desecration.probs(outcomes.len());
            if eliminate_self_loop {
                let mut self_p = 0.0f64;
                let mut exit_p = 0.0f64;
                let mut m_exit = f64::NEG_INFINITY;
                for (idx, o) in outcomes.iter().enumerate() {
                    let p = probs[idx];
                    if p > 0.0 {
                        let next = o.next_state as usize;
                        if next == s {
                            self_p += p;
                        } else {
                            let v = values[next];
                            if v == f64::INFINITY || v.is_nan() {
                                return f64::INFINITY;
                            }
                            if v == f64::NEG_INFINITY {
                                return f64::NEG_INFINITY;
                            }
                            exit_p += p;
                            if v > m_exit {
                                m_exit = v;
                            }
                        }
                    }
                }
                if exit_p <= 0.0 {
                    return if step_cost < 0.0 {
                        f64::NEG_INFINITY
                    } else {
                        f64::INFINITY
                    };
                }
                let ln_self_factor = if self_p > 0.0 {
                    let tc = theta * step_cost;
                    if tc >= 700.0 {
                        return f64::INFINITY;
                    }
                    let r = (self_p / exit_p) * tc.exp_m1();
                    if !r.is_finite() || r >= 1.0 {
                        return f64::INFINITY;
                    }
                    -(-r).ln_1p()
                } else {
                    0.0
                };
                let mut delta = 0.0f64;
                for (idx, o) in outcomes.iter().enumerate() {
                    let p = probs[idx];
                    if p > 0.0 {
                        let next = o.next_state as usize;
                        if next != s {
                            let z = theta * (values[next] - m_exit);
                            delta += (p / exit_p) * z.exp_m1();
                        }
                    }
                }
                let ln_cond = if delta > -0.5 && delta.is_finite() {
                    delta.ln_1p()
                } else {
                    let mut cond_sum = 0.0f64;
                    for (idx, o) in outcomes.iter().enumerate() {
                        let p = probs[idx];
                        if p > 0.0 {
                            let next = o.next_state as usize;
                            if next != s {
                                let z = theta * (values[next] - m_exit);
                                cond_sum += (p / exit_p) * z.exp();
                            }
                        }
                    }
                    cond_sum.ln()
                };
                step_cost + m_exit + (ln_cond + ln_self_factor) / theta
            } else {
                let mut total_p = 0.0f64;
                let mut m_all = f64::NEG_INFINITY;
                for (idx, o) in outcomes.iter().enumerate() {
                    let p = probs[idx];
                    if p > 0.0 {
                        let v = values[o.next_state as usize];
                        if v == f64::INFINITY || v.is_nan() {
                            return f64::INFINITY;
                        }
                        if v == f64::NEG_INFINITY {
                            return f64::NEG_INFINITY;
                        }
                        total_p += p;
                        if v > m_all {
                            m_all = v;
                        }
                    }
                }
                if total_p <= 0.0 {
                    return f64::INFINITY;
                }
                let mut delta = 0.0f64;
                for (idx, o) in outcomes.iter().enumerate() {
                    let p = probs[idx];
                    if p > 0.0 {
                        let z = theta * (values[o.next_state as usize] - m_all);
                        delta += (p / total_p) * z.exp_m1();
                    }
                }
                let ln_cond = if delta > -0.5 && delta.is_finite() {
                    delta.ln_1p()
                } else {
                    let mut cond_sum = 0.0f64;
                    for (idx, o) in outcomes.iter().enumerate() {
                        let p = probs[idx];
                        if p > 0.0 {
                            let z = theta * (values[o.next_state as usize] - m_all);
                            cond_sum += (p / total_p) * z.exp();
                        }
                    }
                    cond_sum.ln()
                };
                step_cost + m_all + ln_cond / theta
            }
        }
    }
}

/// Extracts a proper policy strictly among Bellman-optimal safe actions (`Q <= J[s] + tol`)
/// via backward hop-distance propagation from `GOAL`, breaking 0-cost improper tie cycles.
fn extract_proper_optimal_risk_policy(
    graph: &CraftGraph,
    theta: f64,
    lambda_time: f64,
    tolerance: f64,
    scratch: &mut SolverScratch,
) {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    scratch.can_hit_goal[..n].fill(false);
    for s in 0..n {
        if graph.is_goal[s] && scratch.safe[s] {
            scratch.can_hit_goal[s] = true;
            scratch.policy[s] = ACTION_NONE;
        }
    }

    let opt_tol = (tolerance * 100.0).max(1e-8);
    let mut changed = true;
    while changed {
        changed = false;
        for s in 0..n {
            if !scratch.safe[s] || scratch.can_hit_goal[s] || !scratch.values[s].is_finite() {
                continue;
            }
            let thresh = scratch.values[s] + opt_tol * scratch.values[s].abs().max(1.0);
            let mut found = ACTION_NONE;

            let (a_start, a_end) = graph.state_action_range(s);
            for a_idx in a_start..a_end {
                let action = &graph.actions[a_idx as usize];
                if !action_is_safe(graph, action, &scratch.safe) {
                    continue;
                }
                let q = eval_risk_action_q(
                    graph,
                    s,
                    action,
                    theta,
                    lambda_time,
                    &scratch.values,
                    &scratch.dist,
                    true,
                    &mut scratch.desecration,
                );
                if q <= thresh
                    && action_can_hit_marked(
                        graph,
                        action,
                        theta,
                        &scratch.values,
                        &scratch.dist,
                        &scratch.can_hit_goal,
                        &mut scratch.desecration,
                    )
                {
                    found = a_idx;
                    break;
                }
            }
            if found == ACTION_NONE
                && graph.salvage_value[s].is_finite()
                && s != start
                && scratch.can_hit_goal[start]
            {
                let q = -graph.salvage_value[s] + lambda_time + scratch.values[start];
                if q <= thresh {
                    found = ACTION_SALVAGE;
                }
            }
            if found != ACTION_NONE {
                scratch.policy[s] = found;
                scratch.can_hit_goal[s] = true;
                changed = true;
            }
        }
    }
}

fn action_can_hit_marked(
    graph: &CraftGraph,
    action: &Action,
    theta: f64,
    values: &[f64],
    dist: &[u32],
    marked: &[bool],
    desecration: &mut DesecrationScratch,
) -> bool {
    let outcomes = graph.action_outcomes(action);
    match action.kind {
        ActionKind::Stochastic => outcomes
            .iter()
            .any(|o| o.weight > 0.0 && marked[o.next_state as usize]),
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            risk_desecration_probs_ranked(
                action.kind,
                outcomes,
                values,
                Some(dist),
                theta,
                desecration,
            );
            let probs = desecration.probs(outcomes.len());
            outcomes
                .iter()
                .enumerate()
                .any(|(i, o)| probs[i] > 0.0 && marked[o.next_state as usize])
        }
    }
}

/// Verifies exact 1-step Bellman fixed-point consistency `J[s] = Q_one_step(s, pi[s], J)` on
/// every state reachable from `start_state` under `scratch.policy` (certifying `rho(D_c P_pi) < 1`).
fn verify_risk_policy_fixed_point(
    graph: &CraftGraph,
    theta: f64,
    lambda_time: f64,
    scratch: &mut SolverScratch,
) -> bool {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    // `scratch.reachable` was populated by the immediately preceding `is_policy_proper_from_start`.
    for s in 0..n {
        if !scratch.reachable[s] || graph.is_goal[s] {
            continue;
        }
        let v = scratch.values[s];
        if !v.is_finite() {
            return false;
        }
        let act = scratch.policy[s];
        let q = if act == ACTION_SALVAGE {
            if start == s {
                return false;
            }
            -graph.salvage_value[s] + lambda_time + scratch.values[start]
        } else if act == ACTION_NONE {
            return false;
        } else {
            eval_risk_action_q(
                graph,
                s,
                &graph.actions[act as usize],
                theta,
                lambda_time,
                &scratch.values,
                &scratch.dist,
                false,
                &mut scratch.desecration,
            )
        };
        if !q.is_finite() {
            return false;
        }
        // Shift-invariant dimensionless log-MGF residual check (`theta * |q - v| <= 1e-6`),
        // immune to huge additive exit costs (e.g. `1e9 Ex`) that would inflate `1e-5 * |v|`.
        if theta * (q - v).abs() > 1e-6 {
            return false;
        }
    }
    true
}

fn has_negative_risk_trap(
    graph: &CraftGraph,
    theta: f64,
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
            eval_risk_action_q(
                graph,
                u,
                &graph.actions[act as usize],
                theta,
                lambda_time,
                &scratch.values,
                &scratch.dist,
                false,
                &mut scratch.desecration,
            )
        };
        let resid = q - scratch.values[u];
        if resid > 0.0 || !resid.is_finite() {
            all_non_increasing = false;
        } else if resid < 0.0 {
            any_strict_neg = true;
        }
    }

    has_trap && all_non_increasing && any_strict_neg
}

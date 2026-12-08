#![forbid(unsafe_code)]

pub mod breakdown;
pub mod budget;
pub mod desecration;
pub mod graph;
pub mod monte_carlo;
pub mod pareto;
pub mod scratch;
pub mod ssp;
pub mod wand_craft;

pub use breakdown::{
    BreakdownSummary, compute_currency_breakdown, compute_currency_breakdown_from_scratch,
    compute_currency_breakdown_with_values,
};
pub use budget::{BudgetRiskResult, solve_budget_risk};
pub use desecration::{
    DesecrationScratch, desecration_expected_max, desecration_expected_min,
    desecration_winner_probs, desecration_winner_probs_ranked, is_better_max, is_better_min,
    is_better_min_ranked,
};
pub use graph::{
    ACTION_NONE, ACTION_SALVAGE, Action, ActionKind, CraftGraph, NO_SALVAGE, Outcome, SolverError,
};
pub use monte_carlo::{McScratch, McSummary, run_monte_carlo, run_monte_carlo_ranked};
pub use pareto::{ParetoPoint, solve_pareto};
pub use scratch::SolverScratch;
pub use ssp::{SspConfig, SspSolution, solve_ssp};
pub use wand_craft::{
    BranchSummary, BuiltWandGraph, CraftCurrency, CraftPool, CraftReport, CraftSolveConfig,
    CurrencyPriceTable, CurrencyUsage, EntryBaseKind, EntryBaseOffer, EntryBreakEven, EssenceMode,
    EssenceSpec, ModFamilySpec, ModTierSpec, MonteCarloReport, PlanStep, StartingAffixSpec,
    StrategyKind, StrategyReport, WeightSensitivityReport, build_wand_craft_graph,
    solve_wand_craft,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use poe2_core::{CurrencyId, ItemKey};

    use super::*;

    fn blank_states(n: usize) -> Vec<ItemKey> {
        vec![ItemKey::default(); n]
    }

    /// Toy `PoE` 2 crafting graph with cycles:
    /// - State 0 (START):
    ///   - Action 0 (Chaos, cost 2.0): 0.4 -> State 1 (good prefix), 0.6 -> State 0 (miss/retry)
    ///   - Action 1 (Expensive Essence, cost 9.0): 1.0 -> State 1 (fast deterministic path)
    /// - State 1 (good prefix):
    ///   - Action 2 (Annul/Whittle retry, cost 3.0): 0.5 -> State 2 (ready for Desecration), 0.5 -> State 0 (bricked back to start)
    /// - State 2 (Desecration pool of 4 unequal weights):
    ///   - Action 3 (Desecrate, cost 4.0, DesecrationChoose3):
    ///     outcomes: [w=10 -> State 0, w=20 -> State 1, w=30 -> State 2, w=40 -> State 3 (GOAL)]
    /// - State 3 (GOAL)
    fn build_toy_craft_graph() -> CraftGraph {
        CraftGraph {
            states: blank_states(4),
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 2, 3, 4, 4],
            actions: vec![
                // State 0, action 0: cheap Chaos spam
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                // State 0, action 1: expensive deterministic Essence
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                // State 1, action 2: Whittling step
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 5,
                },
                // State 2, action 3: Desecration Choose 3 of 4
                Action {
                    kind: ActionKind::DesecrationChoose3,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 5,
                    outcome_end: 9,
                },
            ],
            outcomes: vec![
                // Action 0
                Outcome {
                    next_state: 1,
                    weight: 0.4,
                },
                Outcome {
                    next_state: 0,
                    weight: 0.6,
                },
                // Action 1
                Outcome {
                    next_state: 1,
                    weight: 1.0,
                },
                // Action 2
                Outcome {
                    next_state: 2,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 0,
                    weight: 0.5,
                },
                // Action 3 (Desecration pool of 4)
                Outcome {
                    next_state: 0,
                    weight: 10.0,
                },
                Outcome {
                    next_state: 1,
                    weight: 20.0,
                },
                Outcome {
                    next_state: 2,
                    weight: 30.0,
                },
                Outcome {
                    next_state: 3,
                    weight: 40.0,
                },
            ],
            currency_costs: vec![2.0, 9.0, 3.0, 4.0],
            start_state: 0,
            goal_state: 3,
        }
    }

    #[test]
    fn toy_craft_ssp_matches_exact_analytical_closed_form() {
        // Pure stochastic 3-state cyclic craft with exact closed form:
        // S0 -> (cost 2, 0.4 -> S1, 0.6 -> S0) => V0 = 2 + 0.4*V1 + 0.6*V0 => V0 = 5 + V1
        // S1 -> (cost 3, 0.5 -> GOAL, 0.5 -> S0) => V1 = 3 + 0.5*0 + 0.5*V0
        // Substitute V0 = 5 + V1 into V1: V1 = 3 + 0.5*(5 + V1) => 0.5*V1 = 5.5 => V1 = 11.0, V0 = 16.0!
        // Exact visit counts:
        //   v1 = 1 / 0.5 = 2.0 (uses currency 1 twice -> 2.0)
        //   v0 = (1 + 0.5*v1) / 0.4 = 2.0 / 0.4 = 5.0 (uses currency 0 five times -> 5.0)
        //   check cost: 5 * 2.0 + 2 * 3.0 = 16.0!
        let graph = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
            state_action_offsets: vec![0, 1, 2, 2],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 4,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    weight: 0.4,
                },
                Outcome {
                    next_state: 0,
                    weight: 0.6,
                },
                Outcome {
                    next_state: 2,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 0,
                    weight: 0.5,
                },
            ],
            currency_costs: vec![2.0, 3.0],
            start_state: 0,
            goal_state: 2,
        };

        let mut scratch = SolverScratch::for_graph(&graph, 64);
        let sol = solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap();
        assert!(
            (sol.expected_cost - 16.0).abs() < 1e-9,
            "got {}",
            sol.expected_cost
        );
        assert!((scratch.values(3)[1] - 11.0).abs() < 1e-9);

        let mut totals = [0.0f64; 2];
        let br =
            compute_currency_breakdown_from_scratch(&graph, &mut scratch, &mut totals).unwrap();
        assert!((totals[0] - 5.0).abs() < 1e-9, "v0={}", totals[0]);
        assert!((totals[1] - 2.0).abs() < 1e-9, "v1={}", totals[1]);
        assert!((br.expected_currency_cost - 16.0).abs() < 1e-9);
        assert!((br.expected_steps - 7.0).abs() < 1e-9);
    }

    #[test]
    fn desecration_cycle_ssp_breakdown_and_monte_carlo_agree() {
        let graph = build_toy_craft_graph();
        let mut scratch = SolverScratch::for_graph(&graph, 200);
        let sol = solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap();

        // At lambda = 0, Chaos (expected 5.0 to reach S1) beats Essence (9.0).
        assert_eq!(scratch.policy(4)[0], 0);

        let mut totals = [0.0f64; 4];
        let br =
            compute_currency_breakdown_from_scratch(&graph, &mut scratch, &mut totals).unwrap();
        assert!(
            (br.expected_currency_cost - sol.expected_cost).abs() < 1e-9,
            "breakdown={} vs ssp={}",
            br.expected_currency_cost,
            sol.expected_cost
        );

        let pool4 = rayon::ThreadPoolBuilder::new()
            .num_threads(4)
            .build()
            .unwrap();
        let pool1 = rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .build()
            .unwrap();
        let mut mc_scratch = McScratch::with_capacity(60_000);

        let mc4 = run_monte_carlo(
            &graph,
            scratch.policy(4),
            scratch.values(4),
            60_000,
            0x1234_5678,
            25.0,
            &pool4,
            &mut mc_scratch,
        );
        let mc1 = run_monte_carlo(
            &graph,
            scratch.policy(4),
            scratch.values(4),
            60_000,
            0x1234_5678,
            25.0,
            &pool1,
            &mut mc_scratch,
        );

        // Exact thread-schedule invariance.
        assert_eq!(mc4, mc1);
        assert_eq!(mc4.rollouts_completed, 60_000);
        assert_eq!(mc4.rollouts_hit_step_limit, 0);

        // Statistical agreement between MC mean and exact SSP expected cost.
        let rel_err = (mc4.mean - sol.expected_cost).abs() / sol.expected_cost;
        assert!(
            rel_err < 0.015,
            "mc_mean={} vs ssp={} (rel_err={})",
            mc4.mean,
            sol.expected_cost,
            rel_err
        );
        assert!(
            mc4.p10 <= mc4.p50 && mc4.p50 <= mc4.p75 && mc4.p75 <= mc4.p90 && mc4.p90 <= mc4.p99
        );
        assert!(mc4.cvar_90 >= mc4.p90 - 1e-12);
    }

    #[test]
    fn budget_risk_dp_matches_monte_carlo_and_beats_single_policy() {
        // Single-action geometric craft: cost 2.0, p=0.4 -> GOAL, 0.6 -> START.
        // With budget 10.0, you get floor(10/2) = 5 attempts => P(success) = 1 - 0.6^5 = 0.92224!
        let graph = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 1, 1],
            actions: vec![Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 2,
            }],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    weight: 0.4,
                },
                Outcome {
                    next_state: 0,
                    weight: 0.6,
                },
            ],
            currency_costs: vec![2.0],
            start_state: 0,
            goal_state: 1,
        };

        let mut scratch = SolverScratch::for_graph(&graph, 100);
        let dp = solve_budget_risk(&graph, 10.0, 50, &mut scratch).unwrap();
        let exact = 1.0 - 0.6f64.powi(5);
        assert!(
            (dp.prob_within_budget - exact).abs() < 1e-11,
            "dp={} exact={}",
            dp.prob_within_budget,
            exact
        );

        let sol = solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap();
        assert!((sol.expected_cost - 5.0).abs() < 1e-9);

        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let mut mc_scratch = McScratch::with_capacity(50_000);
        let mc = run_monte_carlo(
            &graph,
            scratch.policy(2),
            scratch.values(2),
            50_000,
            42,
            10.0,
            &pool,
            &mut mc_scratch,
        );
        assert!(
            (mc.prob_within_budget - exact).abs() < 0.01,
            "mc={} exact={}",
            mc.prob_within_budget,
            exact
        );
    }

    #[test]
    fn pareto_sweep_finds_cheap_slow_and_fast_expensive_policies() {
        let graph = build_toy_craft_graph();
        let mut scratch = SolverScratch::for_graph(&graph, 16);
        let lambdas = [0.0, 0.5, 1.0, 2.0, 4.0, 8.0, 20.0];
        let mut frontier = Vec::new();
        solve_pareto(
            &graph,
            &lambdas,
            SspConfig::default(),
            &mut scratch,
            &mut frontier,
        )
        .unwrap();

        assert!(
            frontier.len() >= 2,
            "expected at least 2 Pareto points (cheap-slow vs fast-expensive), got {frontier:?}"
        );
        for pair in frontier.windows(2) {
            assert!(pair[0].expected_cost < pair[1].expected_cost);
            assert!(pair[0].expected_steps > pair[1].expected_steps);
        }
    }

    #[test]
    fn detects_unbounded_salvage_cycle_and_allows_finite_negative_exit() {
        // Profitable salvage loop: S0 -> S1 (cost 2.0), S1 -> GOAL (cost 1.0), S1 salvage = +5.0 -> S0 (net -3.0/cycle!)
        let unbounded = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE, 5.0, NO_SALVAGE],
            state_action_offsets: vec![0, 1, 2, 2],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 2,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![2.0, 1.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut scratch = SolverScratch::for_graph(&unbounded, 16);
        assert_eq!(
            solve_ssp(&unbounded, 0.0, SspConfig::default(), &mut scratch),
            Err(SolverError::UnboundedSalvageCycle)
        );

        // Codex counterexample: mandatory exit chance with negative step cost has FINITE expected cost (-100.0).
        let finite_neg = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 1, 1],
            actions: vec![Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 2,
            }],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    weight: 0.99,
                },
                Outcome {
                    next_state: 1,
                    weight: 0.01,
                },
            ],
            currency_costs: vec![-1.0],
            start_state: 0,
            goal_state: 1,
        };
        let mut scratch2 = SolverScratch::for_graph(&finite_neg, 16);
        let sol = solve_ssp(&finite_neg, 0.0, SspConfig::default(), &mut scratch2).unwrap();
        assert!(
            (sol.expected_cost - (-100.0)).abs() < 1e-7,
            "got {}",
            sol.expected_cost
        );
    }

    #[test]
    fn avoids_zero_cost_improper_loop_and_rejects_unreachable_goal() {
        // Codex counterexample: 0-cost self-loop vs cost-1 edge to GOAL -> must pick GOAL (cost 1.0)!
        let zero_loop = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 2, 2],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 2,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![0.0, 1.0],
            start_state: 0,
            goal_state: 1,
        };
        let mut scratch = SolverScratch::for_graph(&zero_loop, 16);
        let sol = solve_ssp(&zero_loop, 0.0, SspConfig::default(), &mut scratch).unwrap();
        assert!((sol.expected_cost - 1.0).abs() < 1e-12);
        assert_eq!(scratch.policy(2)[0], 1);

        // Unreachable goal.
        let dead = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 1, 1],
            actions: vec![Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 1,
            }],
            outcomes: vec![Outcome {
                next_state: 0,
                weight: 1.0,
            }],
            currency_costs: vec![1.0],
            start_state: 0,
            goal_state: 1,
        };
        let mut scratch_dead = SolverScratch::for_graph(&dead, 16);
        assert_eq!(
            solve_ssp(&dead, 0.0, SspConfig::default(), &mut scratch_dead),
            Err(SolverError::GoalUnreachable)
        );
    }

    #[test]
    fn ssp_rare_exit_and_desecration_tie_regressions() {
        // 1. Rare-exit craft (p=0.001, cost=1) alongside free 0-cost wait loop -> must solve to 1000.0!
        let rare_with_wait = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 2, 2],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 3,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    weight: 0.999,
                },
                Outcome {
                    next_state: 1,
                    weight: 0.001,
                },
            ],
            currency_costs: vec![0.0, 1.0],
            start_state: 0,
            goal_state: 1,
        };
        let mut s1 = SolverScratch::for_graph(&rare_with_wait, 8);
        let sol1 = solve_ssp(&rare_with_wait, 0.0, SspConfig::default(), &mut s1).unwrap();
        assert!(
            (sol1.expected_cost - 1000.0).abs() < 1e-6,
            "got {}",
            sol1.expected_cost
        );
        assert_eq!(s1.policy(2)[0], 1);

        // 2. Ultra-rare exit (cost 1e-10, p=1e-9) -> exact 0.1!
        let ultra_rare = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 1, 1],
            actions: vec![Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 2,
            }],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    weight: 1.0 - 1e-9,
                },
                Outcome {
                    next_state: 1,
                    weight: 1e-9,
                },
            ],
            currency_costs: vec![1e-10],
            start_state: 0,
            goal_state: 1,
        };
        let mut s2 = SolverScratch::for_graph(&ultra_rare, 8);
        let sol2 = solve_ssp(&ultra_rare, 0.0, SspConfig::default(), &mut s2).unwrap();
        assert!(
            (sol2.expected_cost - 0.1).abs() < 1e-9,
            "got {}",
            sol2.expected_cost
        );
    }

    #[test]
    fn ssp_free_desecration_tie_breaks_toward_goal() {
        // 3. Free Desecration tie [self, GOAL] -> breaks tie toward GOAL (0.0), proper policy!
        let desec_tie = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 1, 1],
            actions: vec![Action {
                kind: ActionKind::DesecrationChoose3,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 2,
            }],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![0.0],
            start_state: 0,
            goal_state: 1,
        };
        let mut s3 = SolverScratch::for_graph(&desec_tie, 8);
        let sol3 = solve_ssp(&desec_tie, 0.0, SspConfig::default(), &mut s3).unwrap();
        assert!((sol3.expected_cost - 0.0).abs() < 1e-12);
    }

    #[test]
    fn ssp_signed_cost_and_tiny_salvage_cycle_regressions() {
        // 4. Acyclic path with cost -2e15 -> Ok(-2e15), NOT UnboundedSalvageCycle!
        let huge_neg_acyclic = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 1, 1],
            actions: vec![Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 1,
            }],
            outcomes: vec![Outcome {
                next_state: 1,
                weight: 1.0,
            }],
            currency_costs: vec![-2e15],
            start_state: 0,
            goal_state: 1,
        };
        let mut s4 = SolverScratch::for_graph(&huge_neg_acyclic, 8);
        let sol4 = solve_ssp(&huge_neg_acyclic, 0.0, SspConfig::default(), &mut s4).unwrap();
        assert!((sol4.expected_cost - (-2e15)).abs() < 1.0);

        // 5. Tiny repeatable salvage profit (5e-13) with free exit -> UnboundedSalvageCycle!
        let tiny_salvage_loop = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE, 5e-13, NO_SALVAGE],
            state_action_offsets: vec![0, 2, 3, 3],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 2,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![0.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut s5 = SolverScratch::for_graph(&tiny_salvage_loop, 8);
        assert_eq!(
            solve_ssp(&tiny_salvage_loop, 0.0, SspConfig::default(), &mut s5),
            Err(SolverError::UnboundedSalvageCycle)
        );
    }

    #[test]
    fn breakdown_budget_and_mc_edge_case_regressions() {
        // 6. Breakdown: rare high-cost branch (p=1e-14, cost=1e15) + invalid policy error check.
        let rare_exit = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
            state_action_offsets: vec![0, 1, 2, 2],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 2,
                    weight: 1.0 - 1e-14,
                },
                Outcome {
                    next_state: 1,
                    weight: 1e-14,
                },
                Outcome {
                    next_state: 2,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![0.0, 1e15],
            start_state: 0,
            goal_state: 2,
        };
        let mut s6 = SolverScratch::for_graph(&rare_exit, 8);
        let mut tot6 = [0.0; 2];
        let br6 = compute_currency_breakdown_with_values(
            &rare_exit,
            &[0, 1, ACTION_NONE],
            &[10.0, 1e15, 0.0],
            None,
            &mut s6,
            &mut tot6,
        )
        .unwrap();
        assert!(
            (br6.expected_currency_cost - 10.0).abs() < 1e-6,
            "got {}",
            br6.expected_currency_cost
        );

        assert!(matches!(
            compute_currency_breakdown(&rare_exit, &[42, 1, ACTION_NONE], &mut s6, &mut tot6),
            Err(SolverError::InvalidInput(_))
        ));

        // 7. Budget DP: free retry with p=1e-12 -> exact 1.0!
        let free_retry = CraftGraph {
            states: blank_states(2),
            is_goal: vec![false, true],
            salvage_value: vec![NO_SALVAGE; 2],
            state_action_offsets: vec![0, 1, 1],
            actions: vec![Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 2,
            }],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    weight: 1.0 - 1e-12,
                },
                Outcome {
                    next_state: 1,
                    weight: 1e-12,
                },
            ],
            currency_costs: vec![0.0],
            start_state: 0,
            goal_state: 1,
        };
        let mut s7 = SolverScratch::for_graph(&free_retry, 8);
        let b7 = solve_budget_risk(&free_retry, 1.0, 4, &mut s7).unwrap();
        assert!(
            (b7.prob_within_budget - 1.0).abs() < 1e-12,
            "got {}",
            b7.prob_within_budget
        );
    }

    #[test]
    fn monte_carlo_censoring_and_peak_budget_overrun_regression() {
        let two_step = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
            state_action_offsets: vec![0, 1, 2, 2],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 2,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![2.0, -2.0],
            start_state: 0,
            goal_state: 2,
        };
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let mut mc_s = McScratch::with_capacity(16);

        // Step 1 spends +2.0 (> budget 1.0) before step 2 refunds -2.0 -> must NOT count within budget.
        let mc_overrun = run_monte_carlo(
            &two_step,
            &[0, 1, ACTION_NONE],
            &[0.0, -2.0, 0.0],
            16,
            0,
            1.0,
            &pool,
            &mut mc_s,
        );
        assert_eq!(mc_overrun.rollouts_completed, 16);
        assert!((mc_overrun.prob_within_budget - 0.0).abs() < 1e-12);

        // Step limit = 1 on 2-step craft -> completed == 0, truncated == 16, p90 == +inf.
        mc_s.max_steps_per_rollout = 1;
        let mc_trunc = run_monte_carlo(
            &two_step,
            &[0, 1, ACTION_NONE],
            &[0.0, -2.0, 0.0],
            16,
            0,
            10.0,
            &pool,
            &mut mc_s,
        );
        assert_eq!(mc_trunc.rollouts_completed, 0);
        assert_eq!(mc_trunc.rollouts_hit_step_limit, 16);
        assert!(mc_trunc.p90.is_infinite());
    }
}

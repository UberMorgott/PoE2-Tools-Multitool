#![forbid(unsafe_code)]

pub mod breakdown;
pub mod budget;
pub mod desecration;
pub mod graph;
pub mod monte_carlo;
pub mod neural;
pub mod pareto;
pub mod risk;
pub mod scratch;
pub mod ssp;
pub mod wand_craft;

pub use breakdown::{
    BreakdownSummary, compute_currency_breakdown, compute_currency_breakdown_from_scratch,
    compute_currency_breakdown_from_scratch_with_theta, compute_currency_breakdown_with_values,
};
pub use budget::{BudgetRiskResult, solve_budget_risk};
pub use desecration::{
    DesecrationScratch, desecration_action_entropic_probs_ranked, desecration_action_expected_max,
    desecration_action_probs_ranked, desecration_echo_entropic_probs_ranked,
    desecration_echo_winner_probs_ranked, desecration_expected_max, desecration_expected_min,
    desecration_lich_winner_probs_ranked, desecration_winner_probs,
    desecration_winner_probs_ranked, is_better_max, is_better_min, is_better_min_ranked,
};
pub use graph::{
    ACTION_NONE, ACTION_SALVAGE, Action, ActionKind, CraftGraph, NO_SALVAGE, Outcome, SolverError,
};
pub use monte_carlo::{
    McScratch, McSummary, SamplingReport, SamplingStats, SamplingStatus, run_monte_carlo,
    run_monte_carlo_ranked, run_monte_carlo_with_theta, sample_policy,
};
pub use neural::{
    CRAFT_NET_ACTION_FAMILIES, CRAFT_NET_HIDDEN_DIM, CRAFT_NET_INPUT_DIM, CRAFT_NET_MAGIC,
    CRAFT_NET_PARAM_COUNT, CRAFT_NET_VERSION, CraftNet, CraftNetOutput, CraftNetTrainer,
    NeuralActionFamily, TrainConfig, TrainMetrics, TrainingSample, classify_action_id,
    evaluate_samples, train_adamw, train_adamw_with_progress,
};
pub use pareto::{ParetoPoint, solve_pareto};
pub use risk::{RiskSensitiveSolution, solve_risk_sensitive_ssp};
pub use scratch::SolverScratch;
pub use ssp::{SspConfig, SspSolution, solve_ssp};
pub use wand_craft::{
    BranchSummary, BuiltWandGraph, BuiltWandGraphMeta, CachedStrategyPolicy, CatalystKind,
    CopilotAffixRaw, CopilotDesecrationChoice, CopilotDesecrationEval, CopilotOutcomeRaw,
    CopilotStepEvaluation, CraftCurrency, CraftPool, CraftReport, CraftSafetyMode,
    CraftSolveConfig, CurrencyPriceTable, CurrencyUsage, DiscoveredTechnique, EntryBaseKind,
    EntryBaseOffer, EntryBreakEven, EssenceMode, EssenceRelaxationHint, EssenceSpec,
    HiddenSnipeBase, MinCostSolveInfo, ModFamilySpec, ModTierSpec, MonteCarloReport,
    NeuralFeatureContext, NeuralGuideStats, PersistedActionMeta, PersistedCurrencySpec,
    PersistedEntryOfferLink, PersistedKeyMapper, PlanStep, RecoveryMode, SanctifyTargetSpec,
    SolveProgressShared, SolvedWandCraftBundle, StartingAffixSpec, StepRiskSummary, StrategyKind,
    StrategyReport, WeightSensitivityReport, build_wand_craft_graph,
    collect_feasible_fringe_zero_alloc, compute_echo_thresholds, extract_neural_features,
    extract_neural_features_with_defs, extract_training_samples, initial_risk_averse_theta,
    recommend_copilot_step_from_cached, rerank_fringe_zero_alloc, sanctify_hit_probability,
    sanctify_min_pre_roll, solve_copilot_recommendation, solve_copilot_recommendation_for_strategy,
    solve_strategy_policy_for_kind, solve_strategy_policy_with_progress, solve_wand_craft,
    solve_wand_craft_min_cost, solve_wand_craft_min_cost_info, solve_wand_craft_with_policies,
    solve_wand_craft_with_progress,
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
                    family_id: 0,
                    weight: 0.4,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.6,
                },
                // Action 1
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                // Action 2
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.5,
                },
                // Action 3 (Desecration pool of 4)
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 10.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 20.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 30.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 0.4,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.6,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 0.4,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 0.99,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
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
                family_id: 0,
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.999,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 1.0 - 1e-9,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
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
                family_id: 0,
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 1.0 - 1e-14,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1e-14,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 1.0 - 1e-12,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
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

    #[test]
    fn rare_renewal_cycle_p_1e12_and_1e18_matches_exact_closed_form() {
        // h (0) --cost 3.0--> s (1) --cost 5.0--> { (1 - p): h (0), p: GOAL (2) }
        // Exact E[visits(h)] = E[visits(s)] = 1 / p
        // Exact E[currency_cost] = (3 + 5) / p = 8 / p
        // Exact E[steps] = 2 / p
        // Exact V(h) with lambda_time = 1.5: (8 + 2 * 1.5) / p = 11 / p
        for p in [1e-12_f64, 1e-18_f64] {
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
                        next_state: 1,
                        family_id: 0,
                        weight: 1.0,
                    },
                    Outcome {
                        next_state: 0,
                        family_id: 0,
                        weight: 1.0,
                    },
                    Outcome {
                        next_state: 2,
                        family_id: 0,
                        weight: p,
                    },
                ],
                currency_costs: vec![3.0, 5.0],
                start_state: 0,
                goal_state: 2,
            };
            // Normalized goal probability is p / (1 + p).
            let exact_p_goal = p / (1.0 + p);
            let exact_visits = 1.0 / exact_p_goal;
            let exact_cost = 8.0 * exact_visits;
            let exact_steps = 2.0 * exact_visits;
            let lambda = 1.5;
            let exact_v = exact_cost + lambda * exact_steps;

            let mut scratch = SolverScratch::for_graph(&graph, 1);
            let sol = solve_ssp(&graph, lambda, SspConfig::default(), &mut scratch).unwrap();
            let rel_v = (sol.expected_cost - exact_v).abs() / exact_v;
            assert!(
                rel_v < 1e-12,
                "p={p:e}: V={} vs exact={exact_v} (rel={rel_v:e})",
                sol.expected_cost
            );

            let mut totals = [0.0f64; 2];
            let br =
                compute_currency_breakdown_from_scratch(&graph, &mut scratch, &mut totals).unwrap();
            assert!((br.expected_currency_cost - exact_cost).abs() / exact_cost < 1e-12);
            assert!((br.expected_steps - exact_steps).abs() / exact_steps < 1e-12);
            assert!(
                ((br.expected_currency_cost + lambda * br.expected_steps) - sol.expected_cost)
                    .abs()
                    / exact_v
                    < 1e-12
            );
            assert!((totals[0] - exact_visits).abs() / exact_visits < 1e-12);
            assert!((totals[1] - exact_visits).abs() / exact_visits < 1e-12);
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn bicgstab_never_accepts_inaccurate_two_cycle_solution_and_breakdown_never_drops_rare_tail() {
        // 1. Two disjoint rare cycles inside one outer SCC (via restart edges back to state 0):
        //    State 0 chooses:
        //      - Action 0 (cost 1.0) -> State 1 (2-state cycle 1<->2, exit p=1e-12 => V = 2e12 + 1)
        //      - Action 1 (cost 1.0) -> State 3 (2-state cycle 3<->4, exit p=2e-12 => V = 1e12 + 1)
        //    Exact optimum from State 0 is Action 1 with cost `1e12 + 1` (NEVER `2e12 + 1`!).
        let two_cycle = CraftGraph {
            states: blank_states(6),
            is_goal: vec![false, false, false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 6],
            state_action_offsets: vec![0, 2, 3, 5, 6, 8, 8],
            actions: vec![
                // State 0: Action 0 -> 1 (cost 1), Action 1 -> 3 (cost 1)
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
                // State 1: cost 1 -> State 2
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                // State 2: Action 3 (cost 1): {1: 1.0, GOAL: 1e-12}; Action 4 (restart -> 0, cost 100)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 5,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 5,
                    outcome_end: 6,
                },
                // State 3: cost 1 -> State 4
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 6,
                    outcome_end: 7,
                },
                // State 4: Action 6 (cost 1): {3: 1.0, GOAL: 2e-12}; Action 7 (restart -> 0, cost 100)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 7,
                    outcome_end: 9,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 9,
                    outcome_end: 10,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 5,
                    family_id: 0,
                    weight: 1e-12,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 5,
                    family_id: 0,
                    weight: 2e-12,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![1.0, 100.0],
            start_state: 0,
            goal_state: 5,
        };
        let mut sc = SolverScratch::for_graph(&two_cycle, 1);
        match solve_ssp(&two_cycle, 0.0, SspConfig::default(), &mut sc) {
            Ok(sol) => {
                // Exact optimum is 1 + 2 / (2e-12 / (1 + 2e-12)) ~= 1e12 + 3.
                let exact = 1.0 + 2.0 * (1.0 + 2e-12) / 2e-12;
                let rel = (sol.expected_cost - exact).abs() / exact;
                assert!(
                    rel < 1e-6,
                    "SSP picked wrong cycle or inaccurate cost: got {} vs exact {exact}",
                    sol.expected_cost
                );
                assert_eq!(
                    sc.policy(6)[0],
                    1,
                    "must choose the cheaper 2e-12 exit cycle"
                );
            }
            Err(SolverError::NonConverged) => {
                // Acceptable to report NonConverged if condition number 1e12 exceeds VI fallback;
                // NEVER acceptable to silently accept an inaccurate wrong-route answer!
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }

        // 2. Rare branch (entry p=1e-15) into a tiny-exit loop (exit q=1e-18) adds ~1000 cost.
        //    Breakdown MUST NEVER silently drop the 1e-15 tail and return ~2.0!
        let rare_tail = CraftGraph {
            states: blank_states(4),
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 1, 2, 3, 3],
            actions: vec![
                // State 0 (cost 1): {GOAL: 1.0, State 1: 1e-15}
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                // State 1 (cost 0): -> State 2
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                // State 2 (cost 1): {State 1: 1.0, GOAL: 1e-18}
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 5,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1e-15,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1e-18,
                },
            ],
            currency_costs: vec![1.0, 0.0],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc2 = SolverScratch::for_graph(&rare_tail, 1);
        let sol2 = solve_ssp(&rare_tail, 0.0, SspConfig::default(), &mut sc2).unwrap();
        assert!(
            (sol2.expected_cost - 1001.0).abs() < 1.0,
            "expected ~1001.0, got {}",
            sol2.expected_cost
        );
        let mut totals2 = [0.0f64; 2];
        let br2 =
            compute_currency_breakdown_from_scratch(&rare_tail, &mut sc2, &mut totals2).unwrap();
        assert!(
            (br2.expected_currency_cost - sol2.expected_cost).abs() / sol2.expected_cost < 1e-9,
            "breakdown dropped rare tail: br={} vs ssp={}",
            br2.expected_currency_cost,
            sol2.expected_cost
        );

        // 3. Zero-cost / zero-values multi-hub SCC entered with p=1e-15:
        //    (a) With q=1e-18 exit (numerically singular in f64), breakdown MUST NOT silently drop
        //        the 1e-15 inflow and report expected_steps ~= 1.0 (must return NonConverged or accurate).
        //    (b) With q=1e-8 exit (well-conditioned per-SCC), per-SCC normalized BiCGSTAB MUST
        //        preserve the 1e-15 inflow and match the exact closed-form `1 + 3 * (1e-15/1e-8)`!
        let build_rare_multihub = |q: f64| CraftGraph {
            states: blank_states(6),
            is_goal: vec![false, false, false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 6],
            state_action_offsets: vec![0, 1, 2, 3, 4, 5, 5],
            actions: vec![
                // 0 -> {GOAL: 1.0, 1: 1e-15}
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                // 1 -> {2: 1.0, 3: 1.0}
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 4,
                },
                // 2 -> {1: 1.0, GOAL: q}
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 4,
                    outcome_end: 6,
                },
                // 3 -> {4: 1.0, 1: 1.0}
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 6,
                    outcome_end: 8,
                },
                // 4 -> {3: 1.0, GOAL: q}
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 8,
                    outcome_end: 10,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 5,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1e-15,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 5,
                    family_id: 0,
                    weight: q,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 5,
                    family_id: 0,
                    weight: q,
                },
            ],
            currency_costs: vec![0.0],
            start_state: 0,
            goal_state: 5,
        };

        let mh_sing = build_rare_multihub(1e-18);
        let mut sc3 = SolverScratch::for_graph(&mh_sing, 1);
        let mut tot3 = [0.0f64; 1];
        let pol3 = [0, 1, 2, 3, 4, ACTION_NONE];
        let zero_vals = [0.0f64; 6];
        match compute_currency_breakdown_with_values(
            &mh_sing, &pol3, &zero_vals, None, &mut sc3, &mut tot3,
        ) {
            Err(SolverError::NonConverged) => {}
            Ok(br) => {
                assert!(
                    (br.expected_steps - 3001.0).abs() < 10.0,
                    "dropped zero-cost rare multi-hub tail: got {} steps",
                    br.expected_steps
                );
            }
            Err(other) => panic!("unexpected error on singular multi-hub: {other:?}"),
        }

        let mh_ok = build_rare_multihub(1e-8);
        let mut sc4 = SolverScratch::for_graph(&mh_ok, 1);
        let mut tot4 = [0.0f64; 1];
        let br4 = compute_currency_breakdown_with_values(
            &mh_ok, &pol3, &zero_vals, None, &mut sc4, &mut tot4,
        )
        .expect("well-conditioned per-SCC normalized multi-hub must converge");
        let exact_steps = 1.0 + 3.0 * (1e-15 / (1.0 + 1e-15)) * (1.0 + 1e-8) / 1e-8;
        assert!(
            (br4.expected_steps - exact_steps).abs() < 1e-12,
            "per-SCC BiCGSTAB lost rare inflow precision: got {} vs exact {exact_steps}",
            br4.expected_steps
        );

        // 4. Intra-SCC rare branch (`START --1e-15--> {1,2,3,4} --1e-18--> START`) so all 5
        //    non-goal states form ONE single multi-hub SCC. Even with `values = 0` and unit/zero
        //    costs, breakdown MUST NOT accept `y = [1, 0, 0, 0, 0]` (1 step/cost instead of ~3001)!
        let build_intra_scc_rare = |cost: f64| CraftGraph {
            states: blank_states(6),
            is_goal: vec![false, false, false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 6],
            state_action_offsets: vec![0, 1, 2, 3, 4, 5, 5],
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
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 4,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 4,
                    outcome_end: 6,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 6,
                    outcome_end: 8,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 8,
                    outcome_end: 10,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 5,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1e-15,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                // Return to START (state 0) instead of GOAL -> merges into ONE SCC with START!
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1e-18,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1e-18,
                },
            ],
            currency_costs: vec![cost],
            start_state: 0,
            goal_state: 5,
        };
        for cost in [0.0f64, 1.0f64] {
            let g_intra = build_intra_scc_rare(cost);
            let mut sc5 = SolverScratch::for_graph(&g_intra, 1);
            let mut tot5 = [0.0f64; 1];
            match compute_currency_breakdown_with_values(
                &g_intra, &pol3, &zero_vals, None, &mut sc5, &mut tot5,
            ) {
                Err(SolverError::NonConverged) => {}
                Ok(br) => {
                    assert!(
                        (br.expected_steps - 3001.0).abs() < 10.0,
                        "dropped intra-SCC rare branch (cost={cost}): got {} steps",
                        br.expected_steps
                    );
                }
                Err(other) => panic!("unexpected error on intra-SCC rare branch: {other:?}"),
            }
        }

        // 5. Multi-hop rare path where EVERY edge has p >= 1/32 (26 states, 1 single SCC):
        //    10-step (1/32)^10 entry chain -> 2-cycle trap {10..13} -> 12-step (1/32)^12 return
        //    chain back to START. With `values = 0` and unit cost, M-matrix L1 dual certificate
        //    MUST reject (or match ~4130 steps) and NEVER return ~1.032 steps!
        let mut actions_26 = Vec::new();
        let mut outcomes_26 = Vec::new();
        let mut offsets_26 = vec![0u32];
        let p_rare = 1.0 / 32.0;
        let p_main = 31.0 / 32.0;
        let push_act = |acts: &mut Vec<Action>,
                        outs: &mut Vec<Outcome>,
                        offs: &mut Vec<u32>,
                        edges: &[(u32, f64)]| {
            let start_o = outs.len() as u32;
            for &(next_state, weight) in edges {
                outs.push(Outcome {
                    next_state,
                    family_id: 0,
                    weight,
                });
            }
            acts.push(Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: start_o,
                outcome_end: outs.len() as u32,
            });
            offs.push(acts.len() as u32);
        };
        for i in 0..10u32 {
            push_act(
                &mut actions_26,
                &mut outcomes_26,
                &mut offsets_26,
                &[(25, p_main), (i + 1, p_rare)],
            );
        }
        // Two-cycle trap {10, 11, 12, 13}, entering 12-step return chain at state 14.
        push_act(
            &mut actions_26,
            &mut outcomes_26,
            &mut offsets_26,
            &[(11, 0.5), (12, 0.5)],
        );
        push_act(
            &mut actions_26,
            &mut outcomes_26,
            &mut offsets_26,
            &[(10, p_main), (14, p_rare)],
        );
        push_act(
            &mut actions_26,
            &mut outcomes_26,
            &mut offsets_26,
            &[(13, 0.5), (10, 0.5)],
        );
        push_act(
            &mut actions_26,
            &mut outcomes_26,
            &mut offsets_26,
            &[(12, p_main), (14, p_rare)],
        );
        for j in 14..25u32 {
            let next_ok = if j == 24 { 0 } else { j + 1 };
            push_act(
                &mut actions_26,
                &mut outcomes_26,
                &mut offsets_26,
                &[(10, p_main), (next_ok, p_rare)],
            );
        }
        offsets_26.push(actions_26.len() as u32); // state 25 = GOAL
        let mut is_goal_26 = vec![false; 26];
        is_goal_26[25] = true;
        let chain_26 = CraftGraph {
            states: blank_states(26),
            is_goal: is_goal_26,
            salvage_value: vec![NO_SALVAGE; 26],
            state_action_offsets: offsets_26,
            actions: actions_26,
            outcomes: outcomes_26,
            currency_costs: vec![1.0],
            start_state: 0,
            goal_state: 25,
        };
        let mut pol_26: Vec<u32> = (0..25).collect();
        pol_26.push(ACTION_NONE);
        let zero_26 = [0.0f64; 26];
        let mut sc_26 = SolverScratch::for_graph(&chain_26, 1);
        let mut tot_26 = [0.0f64; 1];
        match compute_currency_breakdown_with_values(
            &chain_26,
            &pol_26,
            &zero_26,
            None,
            &mut sc_26,
            &mut tot_26,
        ) {
            Err(SolverError::NonConverged) => {}
            Ok(br) => {
                assert!(
                    br.expected_steps > 3000.0,
                    "dropped 26-state 1/32-chain rare branch: got {} steps",
                    br.expected_steps
                );
            }
            Err(other) => panic!("unexpected error on 26-state chain: {other:?}"),
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn risk_sensitive_ssp_prefers_safe_route_avoids_50k_overflow_and_rejects_negative_cycle() {
        // High-cost craft (50,000+ Ex scale):
        // - Action 0 (Gamble): cost 5_000 Ex, p=0.10 -> GOAL, p=0.90 -> retry (E[cost] = 50_000 Ex, huge P90 tail!)
        // - Action 1 (Deterministic Omen/Fracture): cost 55_000 Ex, p=1.0 -> GOAL (higher mean, zero variance!)
        let high_scale = CraftGraph {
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
                    next_state: 1,
                    family_id: 0,
                    weight: 0.10,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.90,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![5_000.0, 55_000.0],
            start_state: 0,
            goal_state: 1,
        };

        let mut scratch = SolverScratch::for_graph(&high_scale, 16);
        let neutral = solve_ssp(&high_scale, 0.0, SspConfig::default(), &mut scratch).unwrap();
        assert!((neutral.expected_cost - 50_000.0).abs() < 1e-6);
        assert_eq!(scratch.policy(2)[0], 0, "risk-neutral picks cheaper gamble");

        // As theta -> 0+, certainty equivalent converges to exact E[cost] = 50_000.0!
        let tiny_theta = 1e-9;
        let near_neutral = solve_risk_sensitive_ssp(
            &high_scale,
            tiny_theta,
            0.0,
            SspConfig::default(),
            &mut scratch,
        )
        .unwrap();
        assert!(
            (near_neutral.certainty_equivalent_cost - 50_000.0).abs() < 5.0,
            "tiny theta CE={}",
            near_neutral.certainty_equivalent_cost
        );
        assert_eq!(scratch.policy(2)[0], 0);

        // At theta = 1.0 / 50_000.0 (= 2e-5), gamble has J_theta >> 55_000 (in fact MGF explodes
        // when p_ss * exp(theta * c) = 0.9 * exp(0.1) = 0.9946 -> CE ~= 157_000 Ex!) while
        // deterministic route has exact CE = 55_000.0 Ex with ZERO overflow!
        let risk_theta = 1.0 / 50_000.0;
        let risk_sol = solve_risk_sensitive_ssp(
            &high_scale,
            risk_theta,
            0.0,
            SspConfig::default(),
            &mut scratch,
        )
        .unwrap();
        assert!(risk_sol.certainty_equivalent_cost.is_finite());
        assert!(
            (risk_sol.certainty_equivalent_cost - 55_000.0).abs() < 1e-6,
            "risk-averse should pick deterministic 55_000 route, got {}",
            risk_sol.certainty_equivalent_cost
        );
        assert_eq!(scratch.policy(2)[0], 1);

        // DesecrationChoose3 + cycles under risk-sensitive SSP must stay finite and >= risk-neutral.
        let toy = build_toy_craft_graph();
        let mut toy_sc = SolverScratch::for_graph(&toy, 16);
        let toy_neutral = solve_ssp(&toy, 0.0, SspConfig::default(), &mut toy_sc).unwrap();
        let toy_risk = solve_risk_sensitive_ssp(
            &toy,
            0.25 / toy_neutral.expected_cost,
            0.0,
            SspConfig::default(),
            &mut toy_sc,
        )
        .unwrap();
        assert!(toy_risk.certainty_equivalent_cost >= toy_neutral.expected_cost - 1e-9);

        // Unbounded negative salvage cycle must be rejected by risk-sensitive SSP and budget DP too!
        let unbounded_salvage = CraftGraph {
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![2.0, 1.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc_bad = SolverScratch::for_graph(&unbounded_salvage, 16);
        assert_eq!(
            solve_risk_sensitive_ssp(
                &unbounded_salvage,
                0.05,
                0.0,
                SspConfig::default(),
                &mut sc_bad
            ),
            Err(SolverError::UnboundedSalvageCycle)
        );
        assert_eq!(
            solve_budget_risk(&unbounded_salvage, 10.0, 16, &mut sc_bad),
            Err(SolverError::UnboundedSalvageCycle)
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn risk_sensitive_and_budget_dp_codex_adversarial_regressions() {
        // 1. Divergent 2-state cycle (rho = 1.00000001) with huge 1e9 Ex exit cost MUST be rejected!
        let theta = 1.0;
        let c_cycle = (2.0f64 * 1.000_000_01).ln(); // 0.5 * exp(c_cycle) = 1.00000001 > 1
        let divergent_1e9 = CraftGraph {
            states: blank_states(4), // 0=A, 1=B, 2=ExitGate (cost 1e9 -> GOAL), 3=GOAL
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 1, 2, 3, 3],
            actions: vec![
                // A -> B (cost 0)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                // B -> 0.5 A + 0.5 ExitGate (cost c_cycle)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 3,
                },
                // ExitGate -> GOAL (cost 1e9)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 4,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![0.0, c_cycle, 1e9],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc1 = SolverScratch::for_graph(&divergent_1e9, 4);
        assert!(
            solve_risk_sensitive_ssp(&divergent_1e9, theta, 0.0, SspConfig::default(), &mut sc1)
                .is_err(),
            "divergent cycle rho=1.00000001 with 1e9 exit must NEVER return finite CE"
        );

        // 2. Direct 1-Ex path + unreachable divergent branch MUST succeed (CE = 1.0)!
        let bypass_divergent = CraftGraph {
            states: blank_states(4), // 0=start, 1=divA, 2=divB, 3=GOAL
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 2, 3, 4, 4],
            actions: vec![
                // start -> GOAL (1 Ex)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                // start -> divA (cost 100 Ex)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 2,
                },
                // divA -> divB (cost 0)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                // divB -> 0.5 divA + 0.5 GOAL (cost c_cycle, rho > 1)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 5,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.5,
                },
            ],
            currency_costs: vec![1.0, c_cycle, 100.0, 0.0],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc2 = SolverScratch::for_graph(&bypass_divergent, 4);
        let sol2 =
            solve_risk_sensitive_ssp(&bypass_divergent, 1.0, 0.0, SspConfig::default(), &mut sc2)
                .unwrap();
        assert!((sol2.certainty_equivalent_cost - 1.0).abs() < 1e-9);

        // 3. Finite cyclic alternative when cheaper risk-neutral cycle diverges at theta!
        //    start -> 0: cheap high-variance cycle (E=2.0, p_retry=0.9, c=0.2 -> diverges at theta=1.0: 0.9*exp(0.2)=1.099 > 1)
        //    start -> 1: safer 2-state cycle (s2 -> s3 -> 0.5 s2 + 0.5 GOAL, c=0.5, E=1.0+3.0=4.0 -> finite at theta=1.0: 0.5*exp(0.5)=0.824 < 1)
        let cyclic_alt = CraftGraph {
            states: blank_states(4), // 0=start, 1=safeA, 2=safeB, 3=GOAL
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 2, 3, 4, 4],
            actions: vec![
                // action 0: cheap gamble (0.9 self, 0.1 GOAL), cost 0.2 -> E = 2.0, MGF diverges at theta=1.0
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                // action 1: enter safer 2-state cycle safeA (cost 3.0 -> E = 4.0 > 2.0)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                // safeA -> safeB (cost 0.0)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 4,
                },
                // safeB -> 0.5 safeA + 0.5 GOAL (cost 0.5 -> rho = 0.5 * exp(0.5) < 1)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 4,
                    outcome_end: 6,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.9,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.1,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.5,
                },
            ],
            currency_costs: vec![0.2, 3.0, 0.0, 0.5],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc3 = SolverScratch::for_graph(&cyclic_alt, 4);
        let sol3 = solve_risk_sensitive_ssp(&cyclic_alt, 1.0, 0.0, SspConfig::default(), &mut sc3)
            .unwrap();
        assert!(sol3.certainty_equivalent_cost.is_finite());
        assert_eq!(sc3.policy(4)[0], 1);

        // 4. Single-hub with rho = 0.999999999999995 (< 1.0) MUST succeed!
        let c_close = (2.0f64 * 0.999_999_999_999_995).ln();
        let near_boundary = CraftGraph {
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
                    outcome_end: 3,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.5,
                },
            ],
            currency_costs: vec![0.0, c_close],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc4 = SolverScratch::for_graph(&near_boundary, 4);
        let sol4 =
            solve_risk_sensitive_ssp(&near_boundary, 1.0, 0.0, SspConfig::default(), &mut sc4)
                .unwrap();
        assert!(sol4.certainty_equivalent_cost.is_finite());

        // 5. SPFA parallel edges on acyclic graph (start -> A with 3 parallel edges 3, 2, 1 Ex; A -> GOAL -1 Ex)
        //    MUST NOT falsely trigger UnboundedSalvageCycle!
        let parallel_acyclic = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
            state_action_offsets: vec![0, 3, 4, 4],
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
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 4,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![3.0, 2.0, 1.0, -1.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc5 = SolverScratch::for_graph(&parallel_acyclic, 10);
        let bud5 = solve_budget_risk(&parallel_acyclic, 1.0, 10, &mut sc5).unwrap();
        assert!((bud5.prob_within_budget - 1.0).abs() < 1e-12);

        // 6. Budget DP preserving salvage proceeds above initial budget:
        //    budget=1 Ex, start -> A (-5 Ex proceeds -> 6 Ex cash), A -> GOAL (+6 Ex) => prob = 1.0!
        let salvage_funding = CraftGraph {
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
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![-5.0, 6.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc6 = SolverScratch::for_graph(&salvage_funding, 10);
        let bud6 = solve_budget_risk(&salvage_funding, 1.0, 10, &mut sc6).unwrap();
        assert!(
            (bud6.prob_within_budget - 1.0).abs() < 1e-12,
            "expected prob 1.0 with salvage proceeds funding next step, got {}",
            bud6.prob_within_budget
        );

        // 7. Shift-invariant improvement threshold at 1e9 Ex offset:
        //    action 0 has CE = 1e9 + 0.105, action 1 has CE = 1e9 + 0.102 -> MUST pick action 1!
        let offset_1e9 = CraftGraph {
            states: blank_states(3), // 0=start, 1=gate(1e9->GOAL), 2=GOAL
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
            state_action_offsets: vec![0, 2, 3, 3],
            actions: vec![
                // action 0: cheaper in risk-neutral E (0.100 vs 0.102), higher variance (0.5: 0, 0.5: 0.2 -> CE ~= 0.105 at theta=1)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                // action 1: deterministic 0.102 -> gate (CE = 1e9 + 0.102 < 1e9 + 0.105)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                // gate -> GOAL (cost 1e9)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 4,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            // action 0: E = 0.05 / 0.5 = 0.100 < 0.102 (risk-neutral starts here!),
            //           CE(theta=1) = 0.05 - ln(1 - expm1(0.05)) = 0.10263 > 0.102 (must switch to action 1 despite +1e9!).
            currency_costs: vec![0.05, 0.102, 1e9],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc7 = SolverScratch::for_graph(&offset_1e9, 4);
        let sol7 = solve_risk_sensitive_ssp(&offset_1e9, 1.0, 0.0, SspConfig::default(), &mut sc7)
            .unwrap();
        assert_eq!(
            sc7.policy(3)[0],
            1,
            "1e9 offset must not suppress 0.0006+ CE improvement; got CE={}",
            sol7.certainty_equivalent_cost
        );

        // 8. Unreachable branch whose initial risk-neutral action diverges at theta=2.0, while a
        //    safer 2-state cycle inside that branch yields strictly lower CE (0.881 < 1.695)!
        //    - start(0) action0: 0.5 self / 0.5 GOAL, c=0.33 -> E=0.66, CE(2.0)~=1.695 (finite!)
        //    - start(0) action1: -> 1, c=0.10 -> E=0.10+0.60=0.70 > 0.66 (risk-neutral ignores state 1)
        //    - state(1) action2: 0.9 self / 0.1 GOAL, c=0.06 -> E=0.60, diverges at theta=2.0
        //    - state(1) action3 -> state(2) action4 (0.2->1, 0.8->GOAL), c=0.25 each -> E=0.625 > 0.60,
        //      CE(1)~=0.781 => total start CE ~= 0.881 << 1.695!
        let hidden_cyclic_better = CraftGraph {
            states: blank_states(4),
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 2, 4, 5, 5],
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
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 5,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 5,
                    outcome_end: 6,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(4),
                    currency_qty: 1.0,
                    outcome_start: 6,
                    outcome_end: 8,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.9,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.1,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.2,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 0.8,
                },
            ],
            currency_costs: vec![0.33, 0.10, 0.06, 0.25, 0.25],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc_hidden = SolverScratch::for_graph(&hidden_cyclic_better, 4);
        let sol_hidden = solve_risk_sensitive_ssp(
            &hidden_cyclic_better,
            2.0,
            0.0,
            SspConfig::default(),
            &mut sc_hidden,
        )
        .unwrap();
        assert_eq!(
            sc_hidden.policy(4)[0],
            1,
            "must repair unreachable +inf cyclic branch and switch from CE=1.695 to CE=0.881; got {}",
            sol_hidden.certainty_equivalent_cost
        );
        assert!(
            sol_hidden.certainty_equivalent_cost < 1.0,
            "expected CE ~= 0.881, got {}",
            sol_hidden.certainty_equivalent_cost
        );

        // 8. Budget DP free self-loop with rare exit `1e-18` when negative edge enables `has_neg`:
        //    start -> 1 (-1 Ex), 1 -> (self w=1.0, GOAL w=1e-18) cost 0 => prob MUST be 1.0!
        let rare_free_loop = CraftGraph {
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
                    outcome_end: 3,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1e-18,
                },
            ],
            currency_costs: vec![-1.0, 0.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc8 = SolverScratch::for_graph(&rare_free_loop, 4);
        let bud8 = solve_budget_risk(&rare_free_loop, 1.0, 4, &mut sc8).unwrap();
        assert!(
            (bud8.prob_within_budget - 1.0).abs() < 1e-12,
            "free self-loop with 1e-18 exit must not cancel to 0; got {}",
            bud8.prob_within_budget
        );

        // 9. Cyclic multi-state SCC containing DesecrationChoose3Echo with high retry weight
        //    must converge cleanly (SCC linear-solver residual must not trigger false PI cycling).
        let cyclic_desec = CraftGraph {
            states: blank_states(5), // 0=hub, 1=step1, 2=desec_state, 3=brick->hub, 4=GOAL
            is_goal: vec![false, false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 5],
            state_action_offsets: vec![0, 1, 2, 3, 4, 4],
            actions: vec![
                // 0 -> 1 (cost 15.0)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                // 1 -> 0.90*hub + 0.10*desec (cost 20.0)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 3,
                },
                // 2 -> DesecrationChoose3Echo over {GOAL w=1, brick w=5, brick w=5, hub w=5} (cost 30.0)
                Action {
                    kind: ActionKind::DesecrationChoose3Echo,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 7,
                },
                // 3 -> hub (cost 1.0)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 7,
                    outcome_end: 8,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 0.90,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.10,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 5.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 5.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 5.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![15.0, 20.0, 30.0, 1.0],
            start_state: 0,
            goal_state: 4,
        };
        let mut sc9 = SolverScratch::for_graph(&cyclic_desec, 4);
        let neutral9 = solve_ssp(&cyclic_desec, 0.0, SspConfig::default(), &mut sc9).unwrap();
        let sol9 = solve_risk_sensitive_ssp(
            &cyclic_desec,
            0.5 / neutral9.expected_cost,
            0.0,
            SspConfig::default(),
            &mut sc9,
        )
        .unwrap();
        assert!(sol9.certainty_equivalent_cost.is_finite());
        assert!(
            sol9.iterations <= 16,
            "cyclic Desecration risk SSP must not cycle on solver noise; took {} iters",
            sol9.iterations
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn signed_howard_pi_distinguishes_zero_cost_cycle_from_stochastic_negative_cycle() {
        // 1. Codex counterexample: A -> GOAL (5e-13), A -> B (-1e6), B -> A (+1e6).
        //    Exact cycle cost is 0.0 (NOT negative!), even though `1e6 + 5e-13 == 1e6` in f64
        //    (so sub-ULP exit may yield ImproperPolicy, never UnboundedSalvageCycle).
        let zero_cycle_large_offset = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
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
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 2,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![5e-13, -1e6, 1e6],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc_zero = SolverScratch::for_graph(&zero_cycle_large_offset, 4);
        let res_zero = solve_ssp(
            &zero_cycle_large_offset,
            0.0,
            SspConfig::default(),
            &mut sc_zero,
        );
        assert_ne!(
            res_zero,
            Err(SolverError::UnboundedSalvageCycle),
            "exact zero-cost cycle (-1e6 + 1e6) must never be misclassified as UnboundedSalvageCycle"
        );

        // 1b. Above-ULP exit (1.0) with same (-1e6 + 1e6) zero-cost cycle must solve to Ok(1.0).
        let mut zero_cycle_resolvable = zero_cycle_large_offset;
        zero_cycle_resolvable.currency_costs[0] = 1.0;
        let sol_res = solve_ssp(
            &zero_cycle_resolvable,
            0.0,
            SspConfig::default(),
            &mut sc_zero,
        )
        .unwrap();
        assert!((sol_res.expected_cost - 1.0).abs() < 1e-9);
        assert_eq!(sc_zero.policy(3)[0], 0);

        // 2. Deterministic tiny net-negative cycle hidden by large cancellation:
        //    [-1e-9, +1e6, -1e6] -> exact sum is -1e-9 < 0 (must return UnboundedSalvageCycle!).
        let cancel_neg_cycle = CraftGraph {
            states: blank_states(4),
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 2, 3, 4, 4],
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
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 3,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 4,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![1.0, -1e-9, 1e6, -1e6],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc_cancel = SolverScratch::for_graph(&cancel_neg_cycle, 4);
        assert_eq!(
            solve_ssp(&cancel_neg_cycle, 0.0, SspConfig::default(), &mut sc_cancel),
            Err(SolverError::UnboundedSalvageCycle)
        );

        // 3. Slow-mixing stochastic negative cycle: costs [-2, +1], self-loop 1 - 1/65536,
        //    switch prob 1/65536 -> embedded chain certifies UnboundedSalvageCycle immediately!
        let p_switch = 1.0 / 65_536.0;
        let slow_stoch_neg = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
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
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 3,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 5,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0 - p_switch,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: p_switch,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0 - p_switch,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: p_switch,
                },
            ],
            currency_costs: vec![10.0, -2.0, 1.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc_slow = SolverScratch::for_graph(&slow_stoch_neg, 4);
        assert_eq!(
            solve_ssp(&slow_stoch_neg, 0.0, SspConfig::default(), &mut sc_slow),
            Err(SolverError::UnboundedSalvageCycle)
        );

        // 4. Stochastic zero-cost cycle [[0.5, 0.5], [0.5, 0.5]] with 32,768 tiny weights (2^-56)
        //    and costs [-1, +1] -> exact stationary cost is 0.0, MUST NOT report UnboundedSalvageCycle!
        let tiny_w = 2.0f64.powi(-56);
        let n_tiny = 32_768usize;
        let rem_w = 0.5 - (n_tiny as f64) * tiny_w;
        let mut many_outcomes = Vec::with_capacity(n_tiny + 5);
        many_outcomes.push(Outcome {
            next_state: 2,
            family_id: 0,
            weight: 1.0,
        });
        many_outcomes.push(Outcome {
            next_state: 0,
            family_id: 0,
            weight: 0.5,
        });
        many_outcomes.push(Outcome {
            next_state: 1,
            family_id: 0,
            weight: rem_w,
        });
        for _ in 0..n_tiny {
            many_outcomes.push(Outcome {
                next_state: 1,
                family_id: 0,
                weight: tiny_w,
            });
        }
        let act1_end = many_outcomes.len() as u32;
        many_outcomes.push(Outcome {
            next_state: 0,
            family_id: 0,
            weight: 0.5,
        });
        many_outcomes.push(Outcome {
            next_state: 1,
            family_id: 0,
            weight: 0.5,
        });
        let act2_end = many_outcomes.len() as u32;
        let many_weight_zero = CraftGraph {
            states: blank_states(3),
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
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
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: act1_end,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: act1_end,
                    outcome_end: act2_end,
                },
            ],
            outcomes: many_outcomes,
            currency_costs: vec![1.0, -1.0, 1.0],
            start_state: 0,
            goal_state: 2,
        };
        let mut sc_many = SolverScratch::for_graph(&many_weight_zero, 4);
        assert_ne!(
            solve_ssp(&many_weight_zero, 0.0, SspConfig::default(), &mut sc_many),
            Err(SolverError::UnboundedSalvageCycle)
        );

        // 5. Desecration winner switch with unchanged action_id at huge scale (1e12 -> 1e12 - 1):
        //    Howard PI must re-evaluate and return 1e12 - 1.0 (not stale 1e12.0!).
        let desec_high_scale = CraftGraph {
            states: blank_states(5),
            is_goal: vec![false, false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 5],
            state_action_offsets: vec![0, 1, 2, 4, 5, 5],
            actions: vec![
                // S0: DesecrationChoose3 choosing best of {S1, S2, S3} (k=3 => always picks min!)
                Action {
                    kind: ActionKind::DesecrationChoose3,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 3,
                },
                // S1 -> GOAL cost 1e12 (dist 1, picked first under dist ranking)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 4,
                },
                // S2 -> S3 (cost 0, dist 2) or S2 -> S0 (cost 1e13, creates SCC {S0, S2})
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 4,
                    outcome_end: 5,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 5,
                    outcome_end: 6,
                },
                // S3 -> GOAL cost 1e12 - 1.0
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 6,
                    outcome_end: 7,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![0.0, 1e12, 1e12 - 1.0, 1e13],
            start_state: 0,
            goal_state: 4,
        };
        let mut sc_desec = SolverScratch::for_graph(&desec_high_scale, 4);
        let sol_desec =
            solve_ssp(&desec_high_scale, 0.0, SspConfig::default(), &mut sc_desec).unwrap();
        assert!(
            (sol_desec.expected_cost - (1e12 - 1.0)).abs() < 1e-3,
            "Desecration winner switch at 1e12 must return 1e12 - 1.0, got {}",
            sol_desec.expected_cost
        );

        // 5b. Extreme-scale Desecration winner switch (`1e16 -> 1e16 - 8`, below `8*eps*1e16`):
        //     first Howard PI step must still re-evaluate and return `1e16 - 8.0`.
        let mut desec_extreme = desec_high_scale;
        desec_extreme.currency_costs[1] = 1e16;
        desec_extreme.currency_costs[2] = 1e16 - 8.0;
        desec_extreme.currency_costs[3] = 1e17;
        let sol_desec_ext =
            solve_ssp(&desec_extreme, 0.0, SspConfig::default(), &mut sc_desec).unwrap();
        assert!(
            (sol_desec_ext.expected_cost - (1e16 - 8.0)).abs() <= 2.0,
            "Desecration winner switch at 1e16 must return 1e16 - 8, got {}",
            sol_desec_ext.expected_cost
        );

        // 5c. Two 2-state cycles WITHOUT self-loops (costs -2 and +1) coupled by a `1/65536`
        //     bridge per revolution (mean cost -0.5 < 0): grounded Poisson BiCGSTAB + Farkas
        //     certificate must detect UnboundedSalvageCycle cleanly!
        let p_bridge = 1.0 / 65_536.0;
        let barbell_neg = CraftGraph {
            states: blank_states(5),
            is_goal: vec![false, false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 5],
            state_action_offsets: vec![0, 2, 3, 4, 5, 5],
            actions: vec![
                // S0 -> GOAL (cost 10)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                // S0 -> S1 (cost -2)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 2,
                },
                // S1 -> (1 - p) S0 + p S2 (cost -2)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 2,
                    outcome_end: 4,
                },
                // S2 -> S3 (cost +1)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 4,
                    outcome_end: 5,
                },
                // S3 -> (1 - p) S2 + p S0 (cost +1)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 5,
                    outcome_end: 7,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0 - p_bridge,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: p_bridge,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 1.0 - p_bridge,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: p_bridge,
                },
            ],
            currency_costs: vec![10.0, -2.0, 1.0],
            start_state: 0,
            goal_state: 4,
        };
        let mut sc_barbell = SolverScratch::for_graph(&barbell_neg, 4);
        assert_eq!(
            solve_ssp(&barbell_neg, 0.0, SspConfig::default(), &mut sc_barbell),
            Err(SolverError::UnboundedSalvageCycle)
        );
        // Same barbell scaled by 2^520 must stay overflow-free and return UnboundedSalvageCycle!
        let mut barbell_huge = barbell_neg;
        let huge_scale = 2.0f64.powi(520);
        for c in &mut barbell_huge.currency_costs {
            *c *= huge_scale;
        }
        assert_eq!(
            solve_ssp(&barbell_huge, 0.0, SspConfig::default(), &mut sc_barbell),
            Err(SolverError::UnboundedSalvageCycle)
        );

        // 6. Multi-branch stochastic negative-cost cycle: S0 -> 0.5*S1 + 0.5*S2 (cost 0),
        //    S1 -> S0 (-10), S2 -> S0 (+4), S0 -> GOAL (100). Stationary cycle cost = -3 < 0!
        let stoch_neg_cycle = CraftGraph {
            states: blank_states(4),
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 2, 3, 4, 4],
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
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 3,
                    outcome_end: 4,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 4,
                    outcome_end: 5,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![100.0, 0.0, -10.0, 4.0],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc_neg = SolverScratch::for_graph(&stoch_neg_cycle, 4);
        assert_eq!(
            solve_ssp(&stoch_neg_cycle, 0.0, SspConfig::default(), &mut sc_neg),
            Err(SolverError::UnboundedSalvageCycle)
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn entropic_howard_pi_echo_matches_exact_bellman_vi_across_unreachable_states() {
        // Codex P1 #1 regression: state 0 chooses between a safe direct route and an Echo
        // Desecration whose best outcome depends on an initially-unreachable Echo state (state 1)
        // improving its own internal keep/reroll threshold!
        let graph = CraftGraph {
            states: vec![ItemKey::default(); 5],
            is_goal: vec![false, false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 5],
            state_action_offsets: vec![0, 2, 3, 4, 5, 5],
            actions: vec![
                // State 0, act 0: Direct safe path -> GOAL at cost 7.3
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 1,
                },
                // State 0, act 1: Echo Desecration over {S1, S2, S3, GOAL} at cost 1.5
                Action {
                    kind: ActionKind::DesecrationChoose3Echo,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 1,
                    outcome_end: 5,
                },
                // State 1, act 2: Echo Desecration over {S2, S3, S0, GOAL} at cost 1.0
                Action {
                    kind: ActionKind::DesecrationChoose3Echo,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 5,
                    outcome_end: 9,
                },
                // State 2, act 3: Direct to GOAL at cost 4.0
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    currency_qty: 1.0,
                    outcome_start: 9,
                    outcome_end: 10,
                },
                // State 3, act 4: Direct to GOAL at cost 9.0
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(4),
                    currency_qty: 1.0,
                    outcome_start: 10,
                    outcome_end: 11,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 1,
                    family_id: 0,
                    weight: 25.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 25.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 40.0,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 10.0,
                },
                Outcome {
                    next_state: 2,
                    family_id: 0,
                    weight: 30.0,
                },
                Outcome {
                    next_state: 3,
                    family_id: 0,
                    weight: 35.0,
                },
                Outcome {
                    next_state: 0,
                    family_id: 0,
                    weight: 20.0,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 15.0,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 4,
                    family_id: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![7.3, 1.5, 1.0, 4.0, 9.0],
            start_state: 0,
            goal_state: 4,
        };
        let theta = 0.42;
        let mut scratch = SolverScratch::for_graph(&graph, 8);
        let sol = solve_risk_sensitive_ssp(&graph, theta, 0.0, SspConfig::default(), &mut scratch)
            .unwrap();

        // Independent exact entropic Bellman Value Iteration reference.
        let mut j = [10.0, 10.0, 4.0, 9.0, 0.0];
        let mut dsc = DesecrationScratch::with_capacity(8);
        for _ in 0..400 {
            let mut next_j = j;
            for (s, slot) in next_j.iter_mut().enumerate().take(4) {
                let mut best = f64::INFINITY;
                for act in graph.state_actions(s) {
                    let c = graph.action_cost(act);
                    let outs = graph.action_outcomes(act);
                    let q = match act.kind {
                        ActionKind::Stochastic => {
                            let mut tot = 0.0;
                            let mut m = f64::NEG_INFINITY;
                            for o in outs {
                                tot += o.weight;
                                m = m.max(j[o.next_state as usize]);
                            }
                            let mut s_exp = 0.0;
                            for o in outs {
                                s_exp += (o.weight / tot)
                                    * (theta * (j[o.next_state as usize] - m)).exp();
                            }
                            c + m + s_exp.ln() / theta
                        }
                        ActionKind::DesecrationChoose3
                        | ActionKind::DesecrationChoose3Echo
                        | ActionKind::DesecrationChoose3Lich { .. }
                        | ActionKind::DesecrationChoose3LichEcho { .. } => {
                            let _ = desecration_echo_entropic_probs_ranked(
                                outs, &j, None, theta, &mut dsc,
                            );
                            let ps = dsc.probs(outs.len());
                            let mut m = f64::NEG_INFINITY;
                            for (i, o) in outs.iter().enumerate() {
                                if ps[i] > 0.0 {
                                    m = m.max(j[o.next_state as usize]);
                                }
                            }
                            let mut s_exp = 0.0;
                            for (i, o) in outs.iter().enumerate() {
                                if ps[i] > 0.0 {
                                    s_exp += ps[i] * (theta * (j[o.next_state as usize] - m)).exp();
                                }
                            }
                            c + m + s_exp.ln() / theta
                        }
                    };
                    if q < best {
                        best = q;
                    }
                }
                *slot = best;
            }
            j = next_j;
        }

        assert!(
            (sol.certainty_equivalent_cost - j[0]).abs() < 1e-6,
            "entropic Howard PI ({:.8}) diverged from exact Bellman VI ({:.8})",
            sol.certainty_equivalent_cost,
            j[0]
        );
    }
}

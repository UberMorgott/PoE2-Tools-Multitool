#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use poe2_core::{
    AffixDef, AffixId, AffixSlot, AffixSpecial, AugmentSocketState, CatalystKind, CurrencyId,
    GoalSpec, ItemFlags, ItemKey, ModRequirement, Provenance, Rarity,
};
use poe2_solver::{
    ACTION_NONE, Action, ActionKind, CRAFT_NET_ACTION_FAMILIES, CRAFT_NET_INPUT_DIM,
    CRAFT_NET_VERSION, CraftCurrency, CraftGraph, CraftNet, CraftPool, CraftSolveConfig,
    CurrencyPriceTable, DesecrationScratch, EntryBaseKind, EntryBaseOffer, McScratch,
    ModFamilySpec, ModTierSpec, NO_SALVAGE, NeuralFeatureContext, NeuralGuideStats, Outcome,
    ParetoPoint, SanctifyTargetSpec, SolverScratch, SspConfig, StartingAffixSpec,
    build_wand_craft_graph, collect_feasible_fringe_zero_alloc, compute_currency_breakdown,
    compute_currency_breakdown_from_scratch, compute_currency_breakdown_from_scratch_with_theta,
    desecration_action_entropic_probs_ranked, desecration_action_probs_ranked,
    desecration_echo_entropic_probs_ranked, desecration_echo_winner_probs_ranked,
    desecration_expected_min, desecration_lich_winner_probs_ranked, extract_neural_features,
    rerank_fringe_zero_alloc, run_monte_carlo, run_monte_carlo_with_theta, solve_budget_risk,
    solve_pareto, solve_risk_sensitive_ssp, solve_ssp,
};

struct CountingAllocator;

thread_local! {
    static COUNTING_ENABLED: Cell<bool> = const { Cell::new(false) };
}

static ALLOC_EVENTS: AtomicUsize = AtomicUsize::new(0);
static ALLOC_LOCK: Mutex<()> = Mutex::new(());

// SAFETY: Delegates directly to `std::alloc::System` with identical layouts/pointers,
// adding only lock-free TLS-guarded atomic counting before forwarding.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.try_with(Cell::get).unwrap_or(false) {
            ALLOC_EVENTS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Forwards the caller-validated `layout` directly to `System::alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if COUNTING_ENABLED.try_with(Cell::get).unwrap_or(false) {
            ALLOC_EVENTS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Forwards the caller-validated `layout` directly to `System::alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING_ENABLED.try_with(Cell::get).unwrap_or(false) {
            ALLOC_EVENTS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: Forwards caller-validated `ptr`, `layout`, and `new_size` directly to `System::realloc`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Forwards caller-validated `ptr` and `layout` directly to `System::dealloc`.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

fn set_thread_counting(enabled: bool) {
    COUNTING_ENABLED.with(|flag| flag.set(enabled));
}

fn measure_zero_alloc<T>(label: &str, f: impl FnOnce() -> T) -> T {
    let _guard = ALLOC_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ALLOC_EVENTS.store(0, Ordering::SeqCst);
    set_thread_counting(true);
    let out = black_box(f());
    set_thread_counting(false);
    let allocs = ALLOC_EVENTS.load(Ordering::SeqCst);
    assert_eq!(allocs, 0, "{label} performed {allocs} heap allocations");
    out
}

#[allow(clippy::too_many_lines)]
fn build_graph() -> CraftGraph {
    CraftGraph {
        states: vec![ItemKey::default(); 4],
        is_goal: vec![false, false, false, true],
        salvage_value: vec![NO_SALVAGE, NO_SALVAGE, -1.5, NO_SALVAGE],
        state_action_offsets: vec![0, 2, 3, 5, 5],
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
                kind: ActionKind::DesecrationChoose3,
                currency_id: CurrencyId(3),
                currency_qty: 1.0,
                outcome_start: 5,
                outcome_end: 9,
            },
            Action {
                kind: ActionKind::DesecrationChoose3Echo,
                currency_id: CurrencyId(4),
                currency_qty: 1.0,
                outcome_start: 9,
                outcome_end: 13,
            },
        ],
        outcomes: vec![
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 0.45,
            },
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 0.55,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 1.0,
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
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 30.0,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 30.0,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
                weight: 30.0,
            },
            Outcome {
                next_state: 3,
                family_id: 0,
                weight: 10.0,
            },
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 30.0,
            },
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 30.0,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
                weight: 30.0,
            },
            Outcome {
                next_state: 3,
                family_id: 0,
                weight: 10.0,
            },
        ],
        currency_costs: vec![2.0, 8.0, 3.0, 4.0, 4.5],
        start_state: 0,
        goal_state: 3,
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn hot_solver_kernels_perform_zero_heap_allocations() {
    let graph = build_graph();
    let mut scratch = SolverScratch::for_graph(&graph, 64);
    let mut desec_scratch = DesecrationScratch::with_capacity(8);
    let desec_outcomes = [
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
        Outcome {
            next_state: 1,
            family_id: 0,
            weight: 5.0,
        },
    ];
    let desec_values = [50.0, 20.0, 12.0, 0.0];

    // 1. desecration_expected_min + DesecrationChoose3Echo (risk-neutral & entropic)
    let desec_val = measure_zero_alloc("desecration_expected_min", || {
        desecration_expected_min(&desec_outcomes, &desec_values, &mut desec_scratch)
    });
    assert!(desec_val.is_finite());

    let (echo_val, _) = measure_zero_alloc("desecration_echo_winner_probs_ranked", || {
        desecration_echo_winner_probs_ranked(
            &desec_outcomes,
            &desec_values,
            None,
            false,
            &mut desec_scratch,
        )
    });
    assert!(echo_val.is_finite() && echo_val <= desec_val + 1e-12);

    let (echo_entropic, _) = measure_zero_alloc("desecration_echo_entropic_probs_ranked", || {
        desecration_echo_entropic_probs_ranked(
            &desec_outcomes,
            &desec_values,
            None,
            0.05,
            &mut desec_scratch,
        )
    });
    assert!(echo_entropic.is_finite() && echo_entropic >= echo_val - 1e-12);

    // 1b. Lich Desecration (Choose3Lich & Choose3LichEcho, risk-neutral & entropic)
    let (lich_val, _) = measure_zero_alloc("desecration_lich_winner_probs_ranked", || {
        desecration_lich_winner_probs_ranked(
            &desec_outcomes,
            2,
            &desec_values,
            None,
            false,
            &mut desec_scratch,
        )
    });
    assert!(lich_val.is_finite());

    let (lich_echo_val, _) = measure_zero_alloc("desecration_lich_echo_probs_ranked", || {
        desecration_action_probs_ranked(
            ActionKind::DesecrationChoose3LichEcho { lich_count: 2 },
            &desec_outcomes,
            &desec_values,
            None,
            false,
            &mut desec_scratch,
        )
    });
    assert!(lich_echo_val.is_finite() && lich_echo_val <= lich_val + 1e-12);

    let (lich_echo_entropic, _) =
        measure_zero_alloc("desecration_lich_echo_entropic_probs_ranked", || {
            desecration_action_entropic_probs_ranked(
                ActionKind::DesecrationChoose3LichEcho { lich_count: 2 },
                &desec_outcomes,
                &desec_values,
                None,
                0.05,
                &mut desec_scratch,
            )
        });
    assert!(lich_echo_entropic.is_finite());

    // 2. solve_ssp
    let ssp = measure_zero_alloc("solve_ssp", || {
        solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap()
    });
    assert!(ssp.expected_cost > 0.0 && ssp.expected_cost.is_finite());

    // 2b. solve_risk_sensitive_ssp + entropic Echo breakdown & MC (0 heap allocations!)
    let risk_theta = 0.25 / ssp.expected_cost.max(1.0);
    let risk_sol = measure_zero_alloc("solve_risk_sensitive_ssp", || {
        solve_risk_sensitive_ssp(&graph, risk_theta, 0.0, SspConfig::default(), &mut scratch)
            .unwrap()
    });
    assert!(
        risk_sol.certainty_equivalent_cost >= ssp.expected_cost - 1e-8
            && risk_sol.certainty_equivalent_cost.is_finite()
    );
    let mut risk_totals = [0.0f64; 5];
    let risk_br = measure_zero_alloc("compute_currency_breakdown_from_scratch_with_theta", || {
        compute_currency_breakdown_from_scratch_with_theta(
            &graph,
            Some(risk_theta),
            &mut scratch,
            &mut risk_totals,
        )
        .unwrap()
    });
    assert!(risk_br.expected_currency_cost.is_finite() && risk_br.expected_currency_cost > 0.0);
    let mut risk_policy = [0u32; 4];
    let mut risk_values = [0.0f64; 4];
    scratch.copy_policy_into(&mut risk_policy);
    scratch.copy_values_into(&mut risk_values);
    verify_rayon_monte_carlo_zero_alloc(
        &graph,
        &risk_policy,
        &risk_values,
        Some(risk_theta),
        risk_br.expected_currency_cost,
    );

    // Re-run solve_ssp so scratch holds the risk-neutral policy for breakdown/MC assertions below.
    let ssp = measure_zero_alloc("solve_ssp (repeat)", || {
        solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap()
    });

    // Verify state 2 genuinely picks `DesecrationChoose3Echo` (action 4) so all kernels exercise Echo!
    assert_eq!(scratch.policy(4)[2], 4);

    // 3. compute_currency_breakdown_from_scratch AND compute_currency_breakdown
    let mut totals = [0.0f64; 5];
    let br_scratch = measure_zero_alloc("compute_currency_breakdown_from_scratch", || {
        compute_currency_breakdown_from_scratch(&graph, &mut scratch, &mut totals).unwrap()
    });
    assert!((br_scratch.expected_currency_cost - ssp.expected_cost).abs() < 1e-8);

    let mut policy_copy = [0u32; 4];
    let mut values_copy = [0.0f64; 4];
    scratch.copy_policy_into(&mut policy_copy);
    scratch.copy_values_into(&mut values_copy);

    let br_ext = measure_zero_alloc("compute_currency_breakdown", || {
        compute_currency_breakdown(&graph, &policy_copy, &mut scratch, &mut totals).unwrap()
    });
    assert!((br_ext.expected_currency_cost - ssp.expected_cost).abs() < 1e-8);

    // 4. solve_budget_risk (both non-negative and negative-cost SPFA potential-shifted paths!)
    let budget_res = measure_zero_alloc("solve_budget_risk", || {
        solve_budget_risk(&graph, 20.0, 64, &mut scratch).unwrap()
    });
    assert!(budget_res.prob_within_budget > 0.0 && budget_res.prob_within_budget <= 1.0);

    let mut neg_graph = graph.clone();
    // Add bounded salvage credit on state 2 (`salvage = 1.0 < min_cost(0 -> 2) = 2.0`),
    // exercising SPFA `compute_min_spend_from_start` + potential-shifted Budget DP with 0 allocs.
    neg_graph.salvage_value[2] = 1.0;
    let neg_budget_res = measure_zero_alloc("solve_budget_risk_with_spfa_salvage", || {
        solve_budget_risk(&neg_graph, 20.0, 64, &mut scratch).unwrap()
    });
    assert!(neg_budget_res.prob_within_budget > 0.0 && neg_budget_res.prob_within_budget <= 1.0);

    // 5. solve_pareto (with pre-allocated output Vec)
    let lambdas = [0.0, 1.0, 5.0, 15.0];
    let mut frontier: Vec<ParetoPoint> = Vec::with_capacity(lambdas.len());
    measure_zero_alloc("solve_pareto", || {
        solve_pareto(
            &graph,
            &lambdas,
            SspConfig::default(),
            &mut scratch,
            &mut frontier,
        )
        .unwrap();
    });
    assert_ne!(frontier.len(), 0);

    // 6. run_monte_carlo inside pre-warmed rayon worker threads (0 allocs on every worker!)
    verify_rayon_monte_carlo_zero_alloc(
        &graph,
        &policy_copy,
        &values_copy,
        None,
        ssp.expected_cost,
    );

    // 7. Real built PoE 2 Wand CraftGraph solves with 0 heap allocations across all kernels.
    verify_built_wand_graph_zero_alloc();
}

#[allow(clippy::too_many_lines)]
fn verify_built_wand_graph_zero_alloc() {
    let pool = CraftPool {
        item_ilvl: 82,
        base_id: 1,
        families: vec![
            ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![],
                name_en: "Spell Damage".to_owned(),
                name_ru: "Урон от чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 0b11,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 80,
                    weight: 400.0,
                    desecration_weight: 300.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 20,
                exclusion_groups: vec![],
                name_en: "Cast Speed".to_owned(),
                name_ru: "Скорость чар".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: 0b01,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 78,
                    weight: 350.0,
                    desecration_weight: 300.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 99,
                exclusion_groups: vec![],
                name_en: "Mana".to_owned(),
                name_ru: "Мана".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 0b100,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 30,
                    weight: 1_500.0,
                    desecration_weight: 400.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
        ],
        essences: vec![],
        prices: CurrencyPriceTable::default(),
        current_item: None,
        current_item_affixes: vec![],
        entry_bases: vec![EntryBaseOffer {
            id: "fractured_spell".to_owned(),
            name_en: "Fractured Spell Wand".to_owned(),
            name_ru: "Расколотый жезл".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![StartingAffixSpec {
                mod_group: 10,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Fractured,
                is_crafted: false,
            }],
            price: 20.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }],
        goal: GoalSpec {
            required: vec![
                ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                },
                ModRequirement {
                    mod_group: 20,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                },
            ],
            groups: vec![],
            allowed_bases: vec![1],
        },
        greater_magic_min_ilvl: 44,
        perfect_magic_min_ilvl: 70,
        greater_exalt_min_ilvl: 35,
        perfect_exalt_min_ilvl: 50,
        allow_homogenising: true,
        allow_whittling: false,
        allow_fracturing: true,
        allow_desecration: true,
        rule_profile: poe2_core::RuleProfile::Patch05,
        allow_hinekora_lock: false,
        allow_catalysing: false,
        catalyst_weight_mult: 5.0,
        base_max_quality: 20,
        starting_quality: 0,
        starting_catalyst: None,
        allow_legacy_omens: false,
        allow_lich_omens: true,
        has_rerollable_implicit: true,
        allow_astrids_creativity: false,
        allow_putrefaction: false,
        allow_sanctification: false,
        allow_vaal: false,
        sanctify_targets: vec![],
        keep_base: false,
    };

    let built = build_wand_craft_graph(&pool, &CraftSolveConfig::default()).unwrap();
    let mut scratch = SolverScratch::for_graph(&built.graph, 32);
    let mut totals = vec![0.0f64; built.graph.num_currencies()];

    let sol = measure_zero_alloc("wand_graph solve_ssp", || {
        solve_ssp(&built.graph, 0.0, SspConfig::default(), &mut scratch).unwrap()
    });
    assert!(sol.expected_cost > 0.0 && sol.expected_cost.is_finite());

    let br = measure_zero_alloc("wand_graph breakdown", || {
        compute_currency_breakdown_from_scratch(&built.graph, &mut scratch, &mut totals).unwrap()
    });
    assert!((br.expected_currency_cost - sol.expected_cost).abs() < 1e-6);

    let budget = measure_zero_alloc("wand_graph budget_risk", || {
        solve_budget_risk(&built.graph, 120.0, 32, &mut scratch).unwrap()
    });
    assert!(budget.prob_within_budget > 0.0);

    let wand_risk = measure_zero_alloc("wand_graph solve_risk_sensitive_ssp", || {
        solve_risk_sensitive_ssp(
            &built.graph,
            0.25 / sol.expected_cost.max(1.0),
            0.0,
            SspConfig::default(),
            &mut scratch,
        )
        .unwrap()
    });
    assert!(
        wand_risk.certainty_equivalent_cost >= sol.expected_cost - 1e-6
            && wand_risk.certainty_equivalent_cost.is_finite()
    );

    // 7b. Built Wand graph with signed-cost salvage edges (`salvage_good_miss_ex = 300.0`)
    //     exercising signed Howard PI + hub-cut/BiCGSTAB + SPFA budget DP with 0 heap allocations.
    let salv_cfg = CraftSolveConfig {
        salvage_good_miss_ex: 300.0,
        ..CraftSolveConfig::default()
    };
    let built_salv = build_wand_craft_graph(&pool, &salv_cfg).unwrap();
    let mut salv_scratch = SolverScratch::for_graph(&built_salv.graph, 32);
    let mut salv_totals = vec![0.0f64; built_salv.graph.num_currencies()];

    let salv_sol = measure_zero_alloc("wand_graph salvage=300 solve_ssp", || {
        solve_ssp(
            &built_salv.graph,
            0.0,
            SspConfig::default(),
            &mut salv_scratch,
        )
        .unwrap()
    });
    assert!(salv_sol.expected_cost > 0.0 && salv_sol.expected_cost.is_finite());

    let salv_br = measure_zero_alloc("wand_graph salvage=300 breakdown", || {
        compute_currency_breakdown_from_scratch(
            &built_salv.graph,
            &mut salv_scratch,
            &mut salv_totals,
        )
        .unwrap()
    });
    assert!((salv_br.expected_currency_cost - salv_sol.expected_cost).abs() < 1e-6);

    let salv_budget = measure_zero_alloc("wand_graph salvage=300 budget_risk", || {
        solve_budget_risk(&built_salv.graph, 120.0, 32, &mut salv_scratch).unwrap()
    });
    assert!(salv_budget.prob_within_budget > 0.0);

    // 7c. Built Wand graph with Symmetry-Class Merging (3 identical junk families -> N=3) +
    //     multi-tier Whittling Desecration (shared `resolve_sid` with repeated `Outcome`s):
    //     verifies 0 heap allocations across SSP, RiskAverse, Breakdown, and Budget DP!
    let mut sym_pool = pool.clone();
    sym_pool.allow_whittling = true;
    for i in 0u16..3 {
        sym_pool.families.push(ModFamilySpec {
            mod_group: 150 + i,
            exclusion_groups: vec![150 + i],
            name_en: format!("SymJunk {i}"),
            name_ru: format!("МусорСим {i}"),
            slot: AffixSlot::Prefix,
            tag_mask: 0,
            max_quality_bonus: 0,
            tiers: vec![
                ModTierSpec {
                    tier: 1,
                    ilvl_req: 70,
                    weight: 400.0,
                    desecration_weight: 200.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                },
                ModTierSpec {
                    tier: 2,
                    ilvl_req: 30,
                    weight: 600.0,
                    desecration_weight: 100.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                },
            ],
        });
    }
    let built_sym = build_wand_craft_graph(&sym_pool, &CraftSolveConfig::default()).unwrap();
    let mut sym_scratch = SolverScratch::for_graph(&built_sym.graph, 32);
    let mut sym_totals = vec![0.0f64; built_sym.graph.num_currencies()];
    let sym_sol = measure_zero_alloc("sym_wand_graph solve_ssp", || {
        solve_ssp(
            &built_sym.graph,
            0.0,
            SspConfig::default(),
            &mut sym_scratch,
        )
        .unwrap()
    });
    assert!(sym_sol.expected_cost > 0.0 && sym_sol.expected_cost.is_finite());
    let sym_br = measure_zero_alloc("sym_wand_graph breakdown", || {
        compute_currency_breakdown_from_scratch(&built_sym.graph, &mut sym_scratch, &mut sym_totals)
            .unwrap()
    });
    assert!((sym_br.expected_currency_cost - sym_sol.expected_cost).abs() < 1e-6);
    let sym_risk = measure_zero_alloc("sym_wand_graph solve_risk_sensitive_ssp", || {
        solve_risk_sensitive_ssp(
            &built_sym.graph,
            0.1 / sym_sol.expected_cost.max(1.0),
            0.0,
            SspConfig::default(),
            &mut sym_scratch,
        )
        .unwrap()
    });
    assert!(sym_risk.certainty_equivalent_cost.is_finite());
    let sym_budget = measure_zero_alloc("sym_wand_graph solve_budget_risk", || {
        solve_budget_risk(&built_sym.graph, 120.0, 32, &mut sym_scratch).unwrap()
    });
    assert!(sym_budget.prob_within_budget >= 0.0 && sym_budget.prob_within_budget <= 1.0);

    // 7c. Also verify 0 heap allocations on R1 features: 2-phase Desecration + Lich Omens +
    //     Hinekora's Lock Preview gadgets across SSP, Breakdown, Risk-Sensitive SSP, Budget DP, and MC!
    let mut r1_pool = pool;
    r1_pool.families[1].tiers[0].lich_target = poe2_core::LichTarget::Ulaman;
    r1_pool.allow_hinekora_lock = true;
    r1_pool.prices.hinekoras_lock = 25.0;
    r1_pool.prices.blessed_orb = 1.0;
    r1_pool.prices.omen_sovereign = 12.0;
    let built_r1 = build_wand_craft_graph(&r1_pool, &CraftSolveConfig::default()).unwrap();
    let mut r1_scratch = SolverScratch::for_graph(&built_r1.graph, 32);
    let mut r1_totals = vec![0.0f64; built_r1.graph.num_currencies()];
    let r1_sol = measure_zero_alloc("r1_wand_graph solve_ssp", || {
        solve_ssp(&built_r1.graph, 0.0, SspConfig::default(), &mut r1_scratch).unwrap()
    });
    assert!(r1_sol.expected_cost > 0.0 && r1_sol.expected_cost.is_finite());
    let r1_br = measure_zero_alloc("r1_wand_graph breakdown", || {
        compute_currency_breakdown_from_scratch(&built_r1.graph, &mut r1_scratch, &mut r1_totals)
            .unwrap()
    });
    assert!((r1_br.expected_currency_cost - r1_sol.expected_cost).abs() < 1e-6);
    let r1_policy = r1_scratch.policy(built_r1.graph.num_states()).to_vec();
    let r1_values = r1_scratch.values(built_r1.graph.num_states()).to_vec();
    let r1_risk = measure_zero_alloc("r1_wand_graph solve_risk_sensitive_ssp", || {
        solve_risk_sensitive_ssp(
            &built_r1.graph,
            0.1 / r1_sol.expected_cost.max(1.0),
            0.0,
            SspConfig::default(),
            &mut r1_scratch,
        )
        .unwrap()
    });
    assert!(r1_risk.certainty_equivalent_cost.is_finite());
    let r1_budget = measure_zero_alloc("r1_wand_graph solve_budget_risk", || {
        solve_budget_risk(&built_r1.graph, 150.0, 32, &mut r1_scratch).unwrap()
    });
    assert!(r1_budget.prob_within_budget >= 0.0 && r1_budget.prob_within_budget <= 1.0);
    verify_rayon_monte_carlo_zero_alloc(
        &built_r1.graph,
        &r1_policy,
        &r1_values,
        None,
        r1_sol.expected_cost,
    );
}

fn verify_rayon_monte_carlo_zero_alloc(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    entropic_theta: Option<f64>,
    expected_cost: f64,
) {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let num_rollouts = 16_000usize;
    let mut mc_scratch = McScratch::for_graph(num_rollouts, graph);

    let warmup = run_monte_carlo_with_theta(
        graph,
        policy,
        values,
        None,
        entropic_theta,
        1_024,
        1,
        20.0,
        &pool,
        &mut mc_scratch,
    );
    assert_eq!(warmup.rollouts_completed, 1_024);
    let adaptive = |scratch: &mut McScratch| {
        poe2_solver::sample_policy(
            graph,
            policy,
            values,
            None,
            entropic_theta,
            None,
            99,
            20.0,
            &pool,
            scratch,
            None,
        )
    };
    let warm_adaptive = adaptive(&mut mc_scratch);

    let _guard = ALLOC_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let workers_armed = AtomicUsize::new(0);
    pool.broadcast(|_| {
        set_thread_counting(true);
        workers_armed.fetch_add(1, Ordering::SeqCst);
    });
    assert_eq!(workers_armed.load(Ordering::SeqCst), 4);

    ALLOC_EVENTS.store(0, Ordering::SeqCst);
    set_thread_counting(true);
    let mc_summary = black_box(if entropic_theta.is_some() {
        run_monte_carlo_with_theta(
            graph,
            policy,
            values,
            None,
            entropic_theta,
            num_rollouts,
            99,
            20.0,
            &pool,
            &mut mc_scratch,
        )
    } else {
        run_monte_carlo(
            graph,
            policy,
            values,
            num_rollouts,
            99,
            20.0,
            &pool,
            &mut mc_scratch,
        )
    });
    let repeated = black_box(adaptive(&mut mc_scratch));
    set_thread_counting(false);
    let mc_allocs = ALLOC_EVENTS.load(Ordering::SeqCst);

    pool.broadcast(|_| {
        set_thread_counting(false);
    });

    assert_eq!(
        mc_allocs, 0,
        "run_monte_carlo performed {mc_allocs} heap allocations on main/worker threads"
    );
    assert_eq!(mc_summary.rollouts_completed, num_rollouts);
    assert_eq!(
        repeated.sampling.unwrap().status,
        poe2_solver::SamplingStatus::Converged
    );
    assert_eq!(
        repeated.rollouts_completed,
        warm_adaptive.rollouts_completed
    );
    assert_eq!(repeated.mean, warm_adaptive.mean);
    assert_eq!(mc_summary.rollouts_hit_step_limit, 0);
    assert!((mc_summary.mean - expected_cost).abs() / expected_cost < 0.05);
}

#[test]
#[allow(clippy::too_many_lines)]
fn forced_lich_echo_and_lock_preview_perform_zero_heap_allocations() {
    // Forced-policy graph:
    // State 0 --[Lock(cost 4.0)]--> PreviewGood(1, p=0.4) | PreviewBad(2, p=0.6)
    // State 1 --[Accept(cost 1.0)]--> State 3  (or Reject(cost 0.5) -> State 0)
    // State 2 --[Accept(cost 100.0)]--> State 0 (or Reject(cost 0.5) -> State 0)
    // State 3 --[DesecrationChoose3LichEcho { lich_count: 1 }(cost 2.0)]-->
    //   [Goal(4, w=1.0), State 0(w=10.0), State 0(w=10.0), State 0(w=10.0)]
    // This simultaneously proves:
    // 1) Codex P1 #1: Lich/LichEcho with ONLY idx==0 reaching goal is proper in SSP & Risk SSP.
    // 2) Codex P2 #7: 16,000-rollout Rayon MC ACTUALLY traverses BOTH Lock Preview Accept/Reject
    //    AND `DesecrationChoose3LichEcho` with EXACTLY 0 heap allocations!
    let graph = CraftGraph {
        states: vec![ItemKey::default(); 5],
        is_goal: vec![false, false, false, false, true],
        salvage_value: vec![NO_SALVAGE; 5],
        state_action_offsets: vec![0, 1, 3, 5, 6, 6],
        actions: vec![
            // State 0: Hinekora's Lock preview
            Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 2,
            },
            // State 1: Accept -> State 3
            Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(1),
                currency_qty: 1.0,
                outcome_start: 2,
                outcome_end: 3,
            },
            // State 1: Reject -> State 0
            Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(2),
                currency_qty: 1.0,
                outcome_start: 3,
                outcome_end: 4,
            },
            // State 2: Accept (expensive bad branch) -> State 0
            Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(3),
                currency_qty: 1.0,
                outcome_start: 4,
                outcome_end: 5,
            },
            // State 2: Reject -> State 0
            Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(2),
                currency_qty: 1.0,
                outcome_start: 5,
                outcome_end: 6,
            },
            // State 3: Lich Echo Choose-3 where ONLY the Lich outcome (idx 0) reaches Goal(4)!
            Action {
                kind: ActionKind::DesecrationChoose3LichEcho { lich_count: 1 },
                currency_id: CurrencyId(4),
                currency_qty: 1.0,
                outcome_start: 6,
                outcome_end: 10,
            },
        ],
        outcomes: vec![
            Outcome {
                next_state: 1,
                family_id: 0,
                weight: 0.4,
            },
            Outcome {
                next_state: 2,
                family_id: 0,
                weight: 0.6,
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
                next_state: 0,
                family_id: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 1.0,
            },
            // Lich outcome (idx 0 -> Goal) + 3 non-Lich outcomes (-> State 0)
            Outcome {
                next_state: 4,
                family_id: 0,
                weight: 1.0,
            },
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 10.0,
            },
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 10.0,
            },
            Outcome {
                next_state: 0,
                family_id: 0,
                weight: 10.0,
            },
        ],
        currency_costs: vec![4.0, 1.0, 0.5, 100.0, 2.0],
        start_state: 0,
        goal_state: 4,
    };

    let mut scratch = SolverScratch::for_graph(&graph, 32);
    let mut totals = [0.0f64; 5];

    let ssp = measure_zero_alloc("forced_lich_lock solve_ssp", || {
        solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap()
    });
    // Expected cost: Lock loop to state 3 = (4.0 + 0.6 * 0.5) / 0.4 + 1.0 = 10.75 + 1.0 = 11.75.
    // State 3 Lich(1) ALWAYS offers idx 0 (Goal!) with probability 1.0 -> + 2.0 = 13.75!
    assert!(
        (ssp.expected_cost - 13.75).abs() < 1e-8,
        "expected exact 13.75, got {}",
        ssp.expected_cost
    );

    let br = measure_zero_alloc("forced_lich_lock breakdown", || {
        compute_currency_breakdown_from_scratch(&graph, &mut scratch, &mut totals).unwrap()
    });
    assert!((br.expected_currency_cost - 13.75).abs() < 1e-6);

    let policy = scratch.policy(graph.num_states()).to_vec();
    let values = scratch.values(graph.num_states()).to_vec();
    // Confirm policy chooses Accept on state 1, Reject on state 2, and LichEcho on state 3.
    assert_eq!(policy[0], 0);
    assert_eq!(policy[1], 1);
    assert_eq!(policy[2], 4);
    assert_eq!(policy[3], 5);

    let theta = 0.05;
    let risk = measure_zero_alloc("forced_lich_lock solve_risk_sensitive_ssp", || {
        solve_risk_sensitive_ssp(&graph, theta, 0.0, SspConfig::default(), &mut scratch).unwrap()
    });
    assert!(risk.certainty_equivalent_cost >= ssp.expected_cost - 1e-8);
    let risk_policy = scratch.policy(graph.num_states()).to_vec();
    let risk_values = scratch.values(graph.num_states()).to_vec();

    let budget = measure_zero_alloc("forced_lich_lock solve_budget_risk", || {
        solve_budget_risk(&graph, 30.0, 32, &mut scratch).unwrap()
    });
    assert!(budget.prob_within_budget > 0.8 && budget.prob_within_budget <= 1.0);

    verify_rayon_monte_carlo_zero_alloc(&graph, &policy, &values, None, ssp.expected_cost);
    verify_rayon_monte_carlo_zero_alloc(
        &graph,
        &risk_policy,
        &risk_values,
        Some(theta),
        ssp.expected_cost,
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn monte_carlo_echo_zero_alloc_on_first_call_with_wide_stochastic_action() {
    // Regression test for Codex P1:
    // Graph contains a 256-outcome regular Stochastic action AND a 3-outcome Echo reveal.
    // `McScratch::for_graph` pre-sizes `desecration` by `max_desecration_outcomes()` (= 3), NOT
    // `max_outcomes_per_action()` (= 256). The VERY FIRST `run_monte_carlo_with_theta` call MUST
    // perform 0 heap allocations (no resizing `DesecrationScratch` up to 256!).
    let mut outcomes = Vec::with_capacity(256 + 1 + 3);
    for i in 0..256u32 {
        outcomes.push(Outcome {
            next_state: if i == 0 { 2 } else { 0 },
            family_id: 0,
            weight: 1.0 / 256.0,
        });
    }
    // Action 1 at state 0: deterministic step to state 1 (cost 1.0)
    outcomes.push(Outcome {
        next_state: 1,
        family_id: 0,
        weight: 1.0,
    });
    // Action 2 at state 1: 3-outcome DesecrationChoose3Echo (cost 2.0)
    outcomes.push(Outcome {
        next_state: 0,
        family_id: 0,
        weight: 30.0,
    });
    outcomes.push(Outcome {
        next_state: 1,
        family_id: 0,
        weight: 30.0,
    });
    outcomes.push(Outcome {
        next_state: 2,
        family_id: 0,
        weight: 40.0,
    });

    let graph = CraftGraph {
        states: vec![ItemKey::default(); 3],
        is_goal: vec![false, false, true],
        salvage_value: vec![NO_SALVAGE; 3],
        state_action_offsets: vec![0, 2, 3, 3],
        actions: vec![
            Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: 0,
                outcome_end: 256,
            },
            Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(1),
                currency_qty: 1.0,
                outcome_start: 256,
                outcome_end: 257,
            },
            Action {
                kind: ActionKind::DesecrationChoose3Echo,
                currency_id: CurrencyId(2),
                currency_qty: 1.0,
                outcome_start: 257,
                outcome_end: 260,
            },
        ],
        outcomes,
        currency_costs: vec![100.0, 1.0, 2.0],
        start_state: 0,
        goal_state: 2,
    };

    assert_eq!(graph.max_outcomes_per_action(), 256);
    assert_eq!(graph.max_desecration_outcomes(), 3);

    let mut scratch = SolverScratch::for_graph(&graph, 16);
    let ssp = solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap();
    let policy = scratch.policy(3).to_vec();
    let values = scratch.values(3).to_vec();
    assert_eq!(policy[0], 1);
    assert_eq!(policy[1], 2);

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    // Pre-warm rayon worker threads (without touching `mc_scratch`!).
    let mut dummy_scratch = McScratch::with_capacity(64);
    let _ = run_monte_carlo(
        &graph,
        &[1, 0, 0],
        &values,
        0,
        1,
        20.0,
        &pool,
        &mut dummy_scratch,
    );
    pool.install(|| {
        rayon::prelude::ParallelIterator::for_each(
            rayon::prelude::IntoParallelIterator::into_par_iter(0..64usize),
            |x| {
                let _ = black_box(x);
            },
        );
    });

    // Fresh `McScratch::for_graph` — NO warmup call on `mc_scratch` before counting!
    let num_rollouts = 2_048;
    let mut mc_scratch = McScratch::for_graph(num_rollouts, &graph);
    assert_eq!(mc_scratch.desecration.capacity(), 3);

    let _guard = ALLOC_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pool.broadcast(|_| set_thread_counting(true));
    ALLOC_EVENTS.store(0, Ordering::SeqCst);
    set_thread_counting(true);
    let first_summary = black_box(run_monte_carlo_with_theta(
        &graph,
        &policy,
        &values,
        None,
        Some(0.05),
        num_rollouts,
        42,
        50.0,
        &pool,
        &mut mc_scratch,
    ));
    set_thread_counting(false);
    let first_allocs = ALLOC_EVENTS.load(Ordering::SeqCst);
    pool.broadcast(|_| set_thread_counting(false));

    assert_eq!(
        first_allocs, 0,
        "VERY FIRST run_monte_carlo_with_theta with 3-outcome Echo + 256-outcome Stochastic performed {first_allocs} heap allocations"
    );
    assert_eq!(first_summary.rollouts_completed, num_rollouts);
    assert_eq!(first_summary.rollouts_hit_step_limit, 0);
    assert!(
        (first_summary.mean - ssp.expected_cost).abs() < 1.0,
        "unexpected MC mean {} vs expected {}",
        first_summary.mean,
        ssp.expected_cost
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn craft_net_feature_extraction_and_inference_zero_alloc() {
    assert_eq!(CRAFT_NET_VERSION, 2);
    assert_eq!(CRAFT_NET_INPUT_DIM, 96);
    assert_eq!(CRAFT_NET_ACTION_FAMILIES, 27);

    // Exercise ALL v2 feature families simultaneously: Desecration blocker (`mod_group = 50`
    // sharing exclusion group 500 with high-weight junk prefix `mod_group = 99`), Whittling + Side
    // Erasure mixed ilvl, Putrefaction pending slots, Hinekora's Lock, Sanctify, and Vaal!
    let pool = CraftPool {
        item_ilvl: 82,
        base_id: 1,
        families: vec![
            ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![10],
                name_en: "Spell Damage".to_owned(),
                name_ru: "Урон от чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 0b11,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 80,
                    weight: 400.0,
                    desecration_weight: 300.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 20,
                exclusion_groups: vec![20],
                name_en: "Cast Speed".to_owned(),
                name_ru: "Скорость чар".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: 0b01,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 78,
                    weight: 350.0,
                    desecration_weight: 300.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 50,
                exclusion_groups: vec![500],
                name_en: "Amanamu Elemental Blocker".to_owned(),
                name_ru: "Блокер Аманаму".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 0b100,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 50,
                    weight: 0.0,
                    desecration_weight: 500.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::Amanamu,
                }],
            },
            ModFamilySpec {
                mod_group: 99,
                exclusion_groups: vec![500],
                name_en: "Mana".to_owned(),
                name_ru: "Мана".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 0b100,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 30,
                    weight: 1_500.0,
                    desecration_weight: 400.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 98,
                exclusion_groups: vec![98],
                name_en: "Light Radius".to_owned(),
                name_ru: "Радиус света".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: 0b1000,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 25,
                    weight: 900.0,
                    desecration_weight: 300.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
        ],
        essences: vec![],
        prices: CurrencyPriceTable {
            hinekoras_lock: 25.0,
            omen_putrefaction: 30.0,
            omen_sanctification: 40.0,
            ..CurrencyPriceTable::default()
        },
        current_item: None,
        current_item_affixes: vec![],
        entry_bases: vec![EntryBaseOffer {
            id: "white_wand".to_owned(),
            name_en: "White Wand".to_owned(),
            name_ru: "Белый жезл".to_owned(),
            kind: EntryBaseKind::WhiteBase,
            rarity: Rarity::Normal,
            affixes: vec![],
            price: 5.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }],
        goal: GoalSpec {
            required: vec![
                ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                },
                ModRequirement {
                    mod_group: 20,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                },
            ],
            groups: vec![],
            allowed_bases: vec![1],
        },
        greater_magic_min_ilvl: 44,
        perfect_magic_min_ilvl: 70,
        greater_exalt_min_ilvl: 35,
        perfect_exalt_min_ilvl: 50,
        allow_homogenising: false,
        allow_whittling: true,
        allow_fracturing: true,
        allow_desecration: true,
        rule_profile: poe2_core::RuleProfile::Patch05,
        allow_hinekora_lock: true,
        allow_catalysing: false,
        catalyst_weight_mult: 5.0,
        base_max_quality: 20,
        starting_quality: 0,
        starting_catalyst: None,
        allow_legacy_omens: false,
        allow_lich_omens: true,
        has_rerollable_implicit: true,
        allow_astrids_creativity: false,
        allow_putrefaction: true,
        allow_sanctification: true,
        allow_vaal: true,
        sanctify_targets: vec![SanctifyTargetSpec {
            mod_group: 10,
            tier: Some(1),
            tier_roll_min: 100,
            tier_roll_max: 110,
            target_min_roll: 120,
            target_max_roll: None,
            roll_class_range: None,
            req_min_roll_class: None,
        }],
        keep_base: false,
    };

    let mut ctx = NeuralFeatureContext::from_pool(&pool).unwrap();
    let cfg = CraftSolveConfig {
        max_states: 512,
        ..CraftSolveConfig::default()
    };
    let built = build_wand_craft_graph(&pool, &cfg).unwrap();
    ctx.sync_affix_defs(&built.affix_defs, &pool.goal);
    let net = CraftNet::default_embedded().expect("embedded CraftNet v2 must load");
    let xavier = CraftNet::new_xavier(0x55AA_1234);
    let sample_keys: Vec<ItemKey> = built
        .graph
        .states
        .iter()
        .copied()
        .skip(3)
        .take(48)
        .collect();
    assert_ne!(sample_keys.len(), 0);

    // Sanity-check new v2 feature channels (static flags, Putrefaction/Sanctify/Blocker signals).
    let mut probe_feats = [0.0f32; CRAFT_NET_INPUT_DIM];
    let mut saw_pending_multi = false;
    let mut saw_blocker = false;
    let mut saw_putrefy_ready = false;
    for &key in &built.graph.states[3..] {
        extract_neural_features(key, &ctx, 10.0, true, &mut probe_feats);
        assert!(probe_feats.iter().all(|v| v.is_finite()));
        if probe_feats[38] > (1.0 / 6.0) + 1e-4 {
            saw_pending_multi = true;
        }
        if probe_feats[34] > 0.5 && probe_feats[36] > 0.5 {
            saw_blocker = true;
        }
        if probe_feats[43] > 0.5 {
            saw_putrefy_ready = true;
        }
    }
    assert_eq!(probe_feats[79], 1.0, "allow_whittling flag at [79]");
    assert_eq!(probe_feats[80], 1.0, "allow_hinekora_lock flag at [80]");
    assert_eq!(probe_feats[84], 1.0, "allow_putrefaction flag at [84]");
    assert_eq!(probe_feats[85], 1.0, "allow_sanctification flag at [85]");
    assert_eq!(probe_feats[86], 1.0, "allow_vaal flag at [86]");
    assert!(
        saw_putrefy_ready,
        "expected Rare state with can_putrefy_now"
    );
    assert!(
        saw_pending_multi || saw_blocker,
        "expected Putrefaction multi-pending or Amanamu blocker states in built graph"
    );

    let mut feats = [0.0f32; CRAFT_NET_INPUT_DIM];
    let checksum = measure_zero_alloc("craft_net_v2_extract_and_infer_1000x", || {
        let mut acc = 0.0f32;
        for iter in 0..1_000usize {
            let key = sample_keys[iter % sample_keys.len()];
            let h = (iter as f64) * 0.25;
            extract_neural_features(key, &ctx, h, true, &mut feats);
            let out_emb = net.infer(&feats);
            let out_xav = xavier.infer(&feats);
            acc += out_emb.v_log
                + out_xav.v_log
                + out_xav.action_logits[iter % CRAFT_NET_ACTION_FAMILIES];
        }
        acc
    });
    assert!(checksum.is_finite());

    // P1 #4: verify 0 heap allocations across the full LAO* neural fringe ranking loop
    // (feature extraction + CraftNet::infer + unstable sort + in-place index writeback).
    let mut fringe: Vec<u32> = (3..built.graph.states.len().min(67) as u32).collect();
    assert!(
        fringe.len() >= 2,
        "need at least 2 states for fringe rerank test"
    );
    let mut scored_buf: Vec<(f64, u8, u8, u32)> = Vec::with_capacity(fringe.len());
    let mut stats = NeuralGuideStats {
        enabled: true,
        model_version: CRAFT_NET_VERSION,
        states_scored: 0,
        fringe_reranks: 0,
        neural_warm_start_used: false,
    };
    measure_zero_alloc("rerank_fringe_zero_alloc_100_rounds", || {
        for round in 0..100u32 {
            rerank_fringe_zero_alloc(
                &mut fringe,
                &built.graph.states,
                &pool.goal,
                &built.affix_defs,
                &xavier,
                &ctx,
                true,
                |sid, _| f64::from(sid.wrapping_add(round) & 15) * 0.5,
                &mut feats,
                &mut scored_buf,
                &mut stats,
            );
        }
    });
    assert_eq!(stats.states_scored, 100 * fringe.len() as u64);
    assert!(stats.neural_warm_start_used);

    // Also verify 0 heap allocations when fringe exceeds pre-allocated `scored_buf.capacity()`
    // (must fall back to zero-alloc in-place sort without ever reallocating `scored_buf`).
    let mut small_buf: Vec<(f64, u8, u8, u32)> = Vec::with_capacity(fringe.len().saturating_sub(1));
    measure_zero_alloc("rerank_fringe_over_capacity_zero_alloc", || {
        rerank_fringe_zero_alloc(
            &mut fringe,
            &built.graph.states,
            &pool.goal,
            &built.affix_defs,
            &xavier,
            &ctx,
            true,
            |sid, _| f64::from(sid),
            &mut feats,
            &mut small_buf,
            &mut stats,
        );
    });
    assert_eq!(small_buf.capacity(), fringe.len().saturating_sub(1));
}

#[test]
#[allow(clippy::too_many_lines)]
fn collect_feasible_fringe_bounded_zero_alloc_and_choose3_exact_selection() {
    const N_FRINGE: usize = 40;
    const FIRST_FRINGE: usize = 8;
    const N_STATES: usize = FIRST_FRINGE + N_FRINGE;
    const MAX_FRINGE: usize = 24;

    // Exercises `collect_feasible_fringe_zero_alloc` with:
    // 1. > 30 (40) reachable unexpanded fringe states -> bounded top-24 in-place with 0 allocs
    //    and exact capacity 24 (no heap reallocation EVER!).
    // 2. `DesecrationChoose3`, `DesecrationChoose3Echo`, and `DesecrationChoose3Lich { lich_count: 1 }`
    //    where the policy deterministically selects the unique best option (prob = 1.0) and the
    //    other unexpanded options have 0.0 actual selection probability -> MUST NOT enter fringe!
    let goal_id = AffixId::new(1).unwrap();
    let junk_id = AffixId::new(2).unwrap();
    let affix_defs = vec![
        AffixDef::EMPTY,
        AffixDef {
            id: goal_id,
            slot: AffixSlot::Prefix,
            mod_group: 10,
            tier: 1,
            roll_class: 0,
            ilvl: 80,
            tag_mask: 0,
            provenance: Provenance::Normal,
            locked: false,
            is_crafted: false,
            special: AffixSpecial::None,
        },
        AffixDef {
            id: junk_id,
            slot: AffixSlot::Prefix,
            mod_group: 99,
            tier: 1,
            roll_class: 0,
            ilvl: 20,
            tag_mask: 0,
            provenance: Provenance::Normal,
            locked: false,
            is_crafted: false,
            special: AffixSpecial::None,
        },
    ];
    let goal = GoalSpec {
        required: vec![
            ModRequirement {
                mod_group: 10,
                min_tier: 1,
                max_tier: 1,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            },
            ModRequirement {
                mod_group: 11,
                min_tier: 1,
                max_tier: 1,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            },
        ],
        groups: vec![],
        allowed_bases: vec![1],
    };
    let rare_flags = ItemFlags::with_rarity(Rarity::Rare);
    let k_root = ItemKey::new([AffixId::EMPTY; 3], [AffixId::EMPTY; 3], rare_flags);
    // Priority (missing=1, junk=0): strictly better than (missing=2, junk=0) and (missing=2, junk=1)
    let k_good = ItemKey::new(
        [goal_id, AffixId::EMPTY, AffixId::EMPTY],
        [AffixId::EMPTY; 3],
        rare_flags,
    );
    // Priority (missing=2, junk=0)
    let k_mid = ItemKey::new([AffixId::EMPTY; 3], [AffixId::EMPTY; 3], rare_flags);
    // Priority (missing=2, junk=1)
    let k_bad = ItemKey::new(
        [junk_id, AffixId::EMPTY, AffixId::EMPTY],
        [AffixId::EMPTY; 3],
        rare_flags,
    );

    // State layout:
    //   0 = START
    //   1 = HUB_MARKET
    //   2 = GOAL
    //   3 = DesecrationChoose3* root (expanded):
    //         options: [s4 (best, prob 1.0), s5 (unexpanded decoy, prob 0.0), s6 (unexpanded decoy, prob 0.0),
    //                   and for Lich variant also s7 (unexpanded decoy, prob 0.0)]
    //   4 = Fanout state (expanded): stochastic to GOAL (0.5) + 40 unexpanded fringe states 8..48!
    //   5, 6, 7 = Unexpanded decoy states with high priority `k_good` (missing=1, junk=0) that
    //             only restart to HUB (expensive value > s4) -> 0.0 choice prob, MUST be skipped!
    //   8..48 = 40 unexpanded fringe states (restarting to HUB), alternating `k_bad`, `k_mid`, `k_good`
    //           in reverse order so top-24 replacement exercises overwriting the worst element!

    let mut states = vec![ItemKey::default(); N_STATES];
    states[3] = k_root;
    states[4] = k_root;
    // Give zero-prob decoys `k_good` (missing=1, junk=0) + small sids 5, 6, 7 so if mistakenly
    // traversed they would ALWAYS beat every other fringe candidate into top-24!
    states[5] = k_good;
    states[6] = k_good;
    states[7] = k_good;
    for i in 0..N_FRINGE {
        let sid = FIRST_FRINGE + i;
        states[sid] = match i % 3 {
            0 => k_bad,  // (2, 1)
            1 => k_mid,  // (2, 0)
            _ => k_good, // (1, 0)
        };
    }

    let mut state_expanded = vec![false; N_STATES];
    state_expanded[0] = true;
    state_expanded[1] = true;
    state_expanded[2] = true;
    state_expanded[3] = true;
    state_expanded[4] = true;
    let state_is_synthetic = vec![false; N_STATES];

    let mut expected_top24: Vec<(u8, u8, u32)> = (0..N_FRINGE)
        .map(|i| {
            let sid = (FIRST_FRINGE + i) as u32;
            let (m, j) = match i % 3 {
                0 => (2u8, 1u8),
                1 => (2u8, 0u8),
                _ => (1u8, 0u8),
            };
            (m, j, sid)
        })
        .collect();
    expected_top24.sort_unstable();
    expected_top24.truncate(MAX_FRINGE);

    let variants = [
        (ActionKind::DesecrationChoose3, 3usize),
        (ActionKind::DesecrationChoose3Echo, 3usize),
        (ActionKind::DesecrationChoose3Lich { lich_count: 1 }, 4usize),
    ];

    let mut visited = vec![false; N_STATES];
    let mut queue: Vec<u32> = Vec::with_capacity(N_STATES);
    let mut out_fringe: Vec<(u8, u8, u32)> = Vec::with_capacity(MAX_FRINGE);
    let mut excluded_stamp = vec![0u32; N_STATES];
    for &(_, _, sid) in &expected_top24 {
        excluded_stamp[sid as usize] = 1;
    }
    let mut expected_rest16: Vec<(u8, u8, u32)> = (0..N_FRINGE)
        .filter_map(|i| {
            let sid = (FIRST_FRINGE + i) as u32;
            (excluded_stamp[sid as usize] == 0).then(|| {
                let (m, j) = match i % 3 {
                    0 => (2u8, 1u8),
                    1 => (2u8, 0u8),
                    _ => (1u8, 0u8),
                };
                (m, j, sid)
            })
        })
        .collect();
    expected_rest16.sort_unstable();
    assert_eq!(expected_rest16.len(), N_FRINGE - MAX_FRINGE);

    for (desec_kind, num_opts) in variants {
        let mut state_action_offsets = Vec::with_capacity(N_STATES + 1);
        let mut actions = Vec::new();
        let mut outcomes = Vec::new();

        // State 0 (START): 0-cost -> HUB (1)
        state_action_offsets.push(actions.len() as u32);
        outcomes.push(Outcome {
            next_state: 1,
            family_id: 0,
            weight: 1.0,
        });
        actions.push(Action {
            kind: ActionKind::Stochastic,
            currency_id: CurrencyId(0),
            currency_qty: 1.0,
            outcome_start: 0,
            outcome_end: 1,
        });

        // State 1 (HUB): buy root -> s3 (cost 100.0)
        state_action_offsets.push(actions.len() as u32);
        let os = outcomes.len() as u32;
        outcomes.push(Outcome {
            next_state: 3,
            family_id: 0,
            weight: 1.0,
        });
        actions.push(Action {
            kind: ActionKind::Stochastic,
            currency_id: CurrencyId(1),
            currency_qty: 1.0,
            outcome_start: os,
            outcome_end: os + 1,
        });

        // State 2 (GOAL): terminal
        state_action_offsets.push(actions.len() as u32);

        // State 3: DesecrationChoose3* with equal weights over `[s4, s5, s6 (, s7)]`.
        // For Lich(1), s4 is at index 0 (guaranteed Lich slot) so s4 wins with prob 1.0!
        // For Choose3 / Echo with 3 options, all 3 are drawn and s4 is unique best -> prob 1.0!
        state_action_offsets.push(actions.len() as u32);
        let os = outcomes.len() as u32;
        for opt_idx in 0..num_opts {
            outcomes.push(Outcome {
                next_state: (4 + opt_idx) as u32,
                family_id: 0,
                weight: 100.0,
            });
        }
        actions.push(Action {
            kind: desec_kind,
            currency_id: CurrencyId(2),
            currency_qty: 1.0,
            outcome_start: os,
            outcome_end: os + (num_opts as u32),
        });

        // State 4: Stochastic fanout -> GOAL (0.5) + all 40 unexpanded fringe states (0.5 / 40 each)
        state_action_offsets.push(actions.len() as u32);
        let os = outcomes.len() as u32;
        outcomes.push(Outcome {
            next_state: 2,
            family_id: 0,
            weight: 0.5,
        });
        let w_each = 0.5 / (N_FRINGE as f64);
        for i in 0..N_FRINGE {
            outcomes.push(Outcome {
                next_state: (FIRST_FRINGE + i) as u32,
                family_id: 0,
                weight: w_each,
            });
        }
        actions.push(Action {
            kind: ActionKind::Stochastic,
            currency_id: CurrencyId(2),
            currency_qty: 1.0,
            outcome_start: os,
            outcome_end: os + 1 + (N_FRINGE as u32),
        });

        // States 5..N_STATES: unexpanded, only 0-cost restart -> HUB (1)
        for _ in 5..N_STATES {
            state_action_offsets.push(actions.len() as u32);
            let os = outcomes.len() as u32;
            outcomes.push(Outcome {
                next_state: 1,
                family_id: 0,
                weight: 1.0,
            });
            actions.push(Action {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(0),
                currency_qty: 1.0,
                outcome_start: os,
                outcome_end: os + 1,
            });
        }
        state_action_offsets.push(actions.len() as u32);

        let mut is_goal = vec![false; N_STATES];
        is_goal[2] = true;
        let graph = CraftGraph {
            states: states.clone(),
            is_goal,
            salvage_value: vec![NO_SALVAGE; N_STATES],
            state_action_offsets,
            actions,
            outcomes,
            currency_costs: vec![0.0, 100.0, 1.0],
            start_state: 0,
            goal_state: 2,
        };
        graph.validate().unwrap();

        let mut scratch = SolverScratch::for_graph(&graph, 0);
        let sol = solve_ssp(&graph, 0.0, SspConfig::default(), &mut scratch).unwrap();
        assert!(sol.expected_cost.is_finite() && sol.expected_cost > 0.0);

        // Verify strictly 0 heap allocations across repeated calls even with 40 > 24 candidates!
        measure_zero_alloc("collect_feasible_fringe_zero_alloc_over_30_choose3", || {
            for _ in 0..10 {
                collect_feasible_fringe_zero_alloc(
                    &graph,
                    &mut scratch,
                    &state_expanded,
                    &state_is_synthetic,
                    &goal,
                    &affix_defs,
                    &[],
                    &excluded_stamp,
                    0,
                    &mut visited,
                    &mut queue,
                    &mut out_fringe,
                    MAX_FRINGE,
                );
            }
        });

        assert_eq!(out_fringe.capacity(), MAX_FRINGE);
        assert_eq!(queue.capacity(), N_STATES);
        assert_eq!(
            out_fringe, expected_top24,
            "failed exact top-24 & zero-prob Choose3 skip for {desec_kind:?}"
        );
        assert!(
            !out_fringe.iter().any(|&(_, _, sid)| (5..=7).contains(&sid)),
            "zero-prob Choose3 decoy states 5..=7 must NEVER enter feasible_fringe for {desec_kind:?}"
        );

        // Excluding the top-24 stamped states BEFORE top-K selection must select the remaining 16
        // unique candidates with strictly 0 heap allocations.
        measure_zero_alloc("collect_feasible_fringe_zero_alloc_excluded_prefix", || {
            for _ in 0..10 {
                collect_feasible_fringe_zero_alloc(
                    &graph,
                    &mut scratch,
                    &state_expanded,
                    &state_is_synthetic,
                    &goal,
                    &affix_defs,
                    &[],
                    &excluded_stamp,
                    1,
                    &mut visited,
                    &mut queue,
                    &mut out_fringe,
                    MAX_FRINGE,
                );
            }
        });
        assert_eq!(
            out_fringe, expected_rest16,
            "failed stamped-prefix exclusion before top-K selection for {desec_kind:?}"
        );
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn family_first_grouped_desecration_zero_alloc_across_all_kernels() {
    // 5 physical families where Family 1 (Lich) has 3 observable variants (T1->GOAL, T2->state 1,
    // T3->state 0), Family 2 (Lich) has 2 variants, and Families 3..5 have 1-2 variants each.
    // Exercises ALL hot kernels (`solve_ssp`, `breakdown`, `budget_risk`, `risk_sensitive`, `MC`)
    // across `Choose3`, `Choose3Echo`, `Choose3Lich`, and `Choose3LichEcho` with 0 heap allocs.
    let kinds = [
        ActionKind::DesecrationChoose3,
        ActionKind::DesecrationChoose3Echo,
        ActionKind::DesecrationChoose3Lich { lich_count: 5 },
        ActionKind::DesecrationChoose3LichEcho { lich_count: 5 },
    ];
    let ssp_cfg = SspConfig::default();

    for kind in kinds {
        let graph = CraftGraph {
            states: vec![ItemKey::default(); 3],
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
            state_action_offsets: vec![0, 1, 2, 2],
            actions: vec![
                // State 0: Family-first grouped Desecration reveal (cost 10 Ex)
                Action {
                    kind,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 9,
                },
                // State 1: deterministic recovery back to state 0 (cost 15 Ex)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 9,
                    outcome_end: 10,
                },
            ],
            outcomes: vec![
                // Family 1 (Lich, 3 variants):
                Outcome::with_family(2, 1, 50.0),  // GOAL
                Outcome::with_family(1, 1, 100.0), // state 1
                Outcome::with_family(0, 1, 150.0), // state 0
                // Family 2 (Lich, 2 variants):
                Outcome::with_family(1, 2, 120.0),
                Outcome::with_family(0, 2, 180.0),
                // Family 3 (2 variants):
                Outcome::with_family(1, 3, 200.0),
                Outcome::with_family(0, 3, 200.0),
                // Family 4 (singleton):
                Outcome::with_family(0, 4, 300.0),
                // Family 5 (singleton):
                Outcome::with_family(1, 5, 300.0),
                // State 1 recovery outcome:
                Outcome::new(0, 1.0),
            ],
            currency_costs: vec![10.0, 15.0],
            start_state: 0,
            goal_state: 2,
        };

        let mut scratch = SolverScratch::for_graph(&graph, 20);
        let mut totals = [0.0f64; 2];
        let mut ssp_cost = 0.0f64;

        measure_zero_alloc("family_first_grouped_ssp_breakdown_budget_risk", || {
            let sol = solve_ssp(&graph, 0.0, ssp_cfg, &mut scratch).unwrap();
            ssp_cost = sol.expected_cost;
            let _ =
                compute_currency_breakdown_from_scratch(&graph, &mut scratch, &mut totals).unwrap();
            let _ = solve_budget_risk(&graph, 120.0, 20, &mut scratch).unwrap();
            let _ = solve_risk_sensitive_ssp(&graph, 0.005, 0.0, ssp_cfg, &mut scratch).unwrap();
            let _ = solve_ssp(&graph, 0.0, ssp_cfg, &mut scratch).unwrap();
        });

        let n = graph.num_states();
        let policy = scratch.policy(n).to_vec();
        let values = scratch.values(n).to_vec();
        verify_rayon_monte_carlo_zero_alloc(&graph, &policy, &values, None, ssp_cost);
    }
}

#[test]
#[allow(clippy::too_many_lines)]
fn parallel_howard_pi_zero_alloc_and_scratch_reuse_safety() {
    // Build a 2,100-state strongly connected graph with >105,000 outcomes (including Desecration
    // actions) so `solve_scc` engages the parallel Howard policy-improvement path.
    const N: usize = 2_100;
    const OUTS_PER_STATE: usize = 52;
    let goal = N - 1;
    let mut is_goal = vec![false; N];
    is_goal[goal] = true;
    let mut state_action_offsets = Vec::with_capacity(N + 1);
    let mut actions = Vec::with_capacity(N * 2);
    let mut outcomes = Vec::with_capacity(N * OUTS_PER_STATE);

    for s in 0..N {
        state_action_offsets.push(actions.len() as u32);
        if s == goal {
            continue;
        }
        // Action 0: wide Stochastic action (48 outcomes forming one big SCC + goal edge)
        let os0 = outcomes.len() as u32;
        let w = 1.0 / 48.0;
        for k in 0..48usize {
            let next = if k == 0 {
                (s + 1).min(goal)
            } else {
                (s + k) % (N - 1)
            };
            outcomes.push(Outcome::new(next as u32, w));
        }
        let oe0 = outcomes.len() as u32;
        actions.push(Action {
            kind: ActionKind::Stochastic,
            currency_id: CurrencyId(0),
            currency_qty: 1.0,
            outcome_start: os0,
            outcome_end: oe0,
        });

        // Action 1: 4-outcome DesecrationChoose3 (exercises worker `DesecrationScratch`)
        let os1 = outcomes.len() as u32;
        outcomes.push(Outcome::new(((s + 1).min(goal)) as u32, 10.0));
        outcomes.push(Outcome::new((s % (N - 1)) as u32, 30.0));
        outcomes.push(Outcome::new(((s + 7) % (N - 1)) as u32, 30.0));
        outcomes.push(Outcome::new(((s + 13) % (N - 1)) as u32, 30.0));
        let oe1 = outcomes.len() as u32;
        actions.push(Action {
            kind: ActionKind::DesecrationChoose3,
            currency_id: CurrencyId(1),
            currency_qty: 1.0,
            outcome_start: os1,
            outcome_end: oe1,
        });
    }
    state_action_offsets.push(actions.len() as u32);

    let graph = CraftGraph {
        states: vec![ItemKey::default(); N],
        is_goal,
        salvage_value: vec![NO_SALVAGE; N],
        state_action_offsets,
        actions,
        outcomes,
        currency_costs: vec![10.0, 4.0],
        start_state: 0,
        goal_state: goal as u32,
    };
    assert!(graph.outcomes.len() >= 100_000);

    // 1. Verify `can_fit_graph` rejects an under-sized worker DesecrationScratch cleanly without panic.
    let mut small_first_scratch = SolverScratch::new();
    let mut no_desec_graph = graph.clone();
    for a in &mut no_desec_graph.actions {
        if a.kind.is_desecration() {
            a.kind = ActionKind::Stochastic;
            for o in &mut no_desec_graph.outcomes[a.outcome_start as usize..a.outcome_end as usize]
            {
                o.weight = 0.25;
            }
        }
    }
    small_first_scratch.prepare_for_graph(&no_desec_graph);
    assert!(
        !small_first_scratch.can_fit_graph(&graph),
        "can_fit_graph must reject scratch whose worker DesecrationScratch capacity < max_desec"
    );

    // 2. Verify pre-allocated `SolverScratch::for_graph` runs parallel Howard PI cleanly and
    //    deterministically across repeated solves inside a pre-warmed rayon pool with 0 allocs.
    let mut scratch = SolverScratch::for_graph(&graph, 0);
    let ssp_cfg = SspConfig::default();
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();

    // Warmup pool & solve once outside counting.
    let warm_cost = pool.install(|| {
        solve_ssp(&graph, 0.0, ssp_cfg, &mut scratch)
            .unwrap()
            .expected_cost
    });
    assert!(warm_cost.is_finite() && warm_cost > 0.0);

    let guard = ALLOC_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pool.broadcast(|_| set_thread_counting(true));
    ALLOC_EVENTS.store(0, Ordering::SeqCst);
    let mut repeat_costs = [0.0f64; 3];
    pool.install(|| {
        for slot in &mut repeat_costs {
            *slot = solve_ssp(&graph, 0.0, ssp_cfg, &mut scratch)
                .unwrap()
                .expected_cost;
        }
    });
    let allocs = ALLOC_EVENTS.load(Ordering::SeqCst);
    pool.broadcast(|_| set_thread_counting(false));
    drop(guard);

    assert_eq!(
        allocs, 0,
        "parallel Howard PI inside pre-warmed rayon pool performed {allocs} heap allocations"
    );
    for (i, &c) in repeat_costs.iter().enumerate() {
        assert_eq!(
            c.to_bits(),
            warm_cost.to_bits(),
            "parallel Howard PI run {i} must be bit-identical ({c} vs {warm_cost})"
        );
    }

    // 3. Reusing the large parallel scratch on a smaller graph with WIDER Desecration outcomes
    //    must grow worker Desecration scratches in `prepare_for_graph` and pass `can_fit_graph`.
    let wide_small = CraftGraph {
        states: vec![ItemKey::default(); 2],
        is_goal: vec![false, true],
        salvage_value: vec![NO_SALVAGE; 2],
        state_action_offsets: vec![0, 1, 1],
        actions: vec![Action {
            kind: ActionKind::DesecrationChoose3,
            currency_id: CurrencyId(0),
            currency_qty: 1.0,
            outcome_start: 0,
            outcome_end: 8,
        }],
        outcomes: (0..8)
            .map(|i| Outcome::new(u32::from(i == 0), 10.0))
            .collect(),
        currency_costs: vec![5.0],
        start_state: 0,
        goal_state: 1,
    };
    scratch.prepare_for_graph(&wide_small);
    assert!(
        scratch.can_fit_graph(&wide_small),
        "reused parallel scratch must fit a smaller graph with wider Desecration outcomes"
    );
    assert!(solve_ssp(&wide_small, 0.0, ssp_cfg, &mut scratch).is_ok());
}

#[test]
#[allow(clippy::too_many_lines)]
fn ring_catalysing_two_layer_kernels_perform_zero_heap_allocations() {
    let caster_tag = CatalystKind::Caster.tag_bit();
    let fire_tag = CatalystKind::Fire.tag_bit();
    let mut prices = CurrencyPriceTable {
        transmute: 1.0,
        augment: 1.0,
        regal: 2.0,
        alchemy: 50.0,
        exalted: 10.0,
        greater_exalted: 5_000.0,
        perfect_exalted: 5_000.0,
        chaos: 5_000.0,
        greater_chaos: 5_000.0,
        perfect_chaos: 5_000.0,
        annul: 50.0,
        omen_catalysing_exalt: 1.0,
        omen_sinistral_exalt: 200.0,
        omen_dextral_exalt: 200.0,
        omen_greater_exalt: 200.0,
        omen_sinistral_annul: 200.0,
        omen_dextral_annul: 200.0,
        ..CurrencyPriceTable::default()
    };
    prices.catalysts[CatalystKind::Caster as usize] = 0.5;
    prices.catalysts[CatalystKind::Fire as usize] = 2.0;

    let p_spell = AffixId::new(1).unwrap();
    let s_fire = AffixId::new(2).unwrap();
    let current_item_affixes = vec![
        AffixDef::EMPTY,
        AffixDef {
            id: p_spell,
            slot: AffixSlot::Prefix,
            mod_group: 10,
            tier: 1,
            roll_class: 0,
            ilvl: 1,
            tag_mask: caster_tag,
            provenance: Provenance::Normal,
            locked: false,
            is_crafted: false,
            special: AffixSpecial::None,
        },
        AffixDef {
            id: s_fire,
            slot: AffixSlot::Suffix,
            mod_group: 21,
            tier: 1,
            roll_class: 0,
            ilvl: 1,
            tag_mask: fire_tag,
            provenance: Provenance::Normal,
            locked: false,
            is_crafted: false,
            special: AffixSpecial::None,
        },
    ];
    let start_rare = ItemKey::new(
        [p_spell, AffixId::EMPTY, AffixId::EMPTY],
        [s_fire, AffixId::EMPTY, AffixId::EMPTY],
        ItemFlags::with_rarity(Rarity::Rare)
            .with_augment_socket_state(AugmentSocketState::CanAddSocket),
    );

    let pool = CraftPool {
        item_ilvl: 82,
        base_id: 1,
        families: vec![
            ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![10],
                name_en: "Spell Damage".to_owned(),
                name_ru: "Урон от чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: caster_tag,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 11,
                exclusion_groups: vec![11],
                name_en: "Flat Life".to_owned(),
                name_ru: "Здоровье".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 0,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 1_500.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 20,
                exclusion_groups: vec![20],
                name_en: "Cast Speed".to_owned(),
                name_ru: "Скорость сотворения".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: caster_tag,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 21,
                exclusion_groups: vec![21],
                name_en: "Fire Resistance".to_owned(),
                name_ru: "Сопротивление огню".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: fire_tag,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 1_500.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 22,
                exclusion_groups: vec![22],
                name_en: "Cold Resistance".to_owned(),
                name_ru: "Сопротивление холоду".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: 0,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 1_500.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: poe2_core::LichTarget::None,
                }],
            },
        ],
        essences: vec![],
        prices,
        current_item: Some(start_rare),
        current_item_affixes,
        entry_bases: vec![EntryBaseOffer {
            id: "breach_ring_white".to_owned(),
            name_en: "Normal Breach Ring".to_owned(),
            name_ru: "Обычное кольцо Разлома".to_owned(),
            kind: EntryBaseKind::WhiteBase,
            rarity: Rarity::Normal,
            affixes: vec![],
            price: 100.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }],
        goal: GoalSpec {
            required: vec![
                ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                },
                ModRequirement {
                    mod_group: 20,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                },
            ],
            groups: vec![],
            allowed_bases: vec![1],
        },
        greater_magic_min_ilvl: 44,
        perfect_magic_min_ilvl: 70,
        greater_exalt_min_ilvl: 35,
        perfect_exalt_min_ilvl: 50,
        allow_homogenising: false,
        allow_whittling: false,
        allow_fracturing: false,
        allow_desecration: false,
        rule_profile: poe2_core::RuleProfile::Patch05,
        allow_hinekora_lock: false,
        allow_catalysing: true,
        catalyst_weight_mult: 5.0,
        base_max_quality: 40,
        starting_quality: 20,
        starting_catalyst: Some(CatalystKind::Caster),
        allow_legacy_omens: false,
        allow_lich_omens: false,
        has_rerollable_implicit: true,
        allow_astrids_creativity: false,
        allow_putrefaction: false,
        allow_sanctification: false,
        allow_vaal: false,
        sanctify_targets: vec![],
        keep_base: false,
    };

    let cfg = CraftSolveConfig {
        max_states: 1_024,
        mc_rollouts: 0,
        use_neural_guide: false,
        ..CraftSolveConfig::default()
    };
    let built = build_wand_craft_graph(&pool, &cfg).unwrap();
    assert_ne!(
        built.init_quality_key_to_state_pairs().len(),
        0,
        "2-layer catalysing Breach Ring graph must populate init_quality_key_to_state"
    );

    let mut scratch = SolverScratch::for_graph(&built.graph, 32);
    let mut totals = vec![0.0f64; built.graph.num_currencies()];

    let sol = measure_zero_alloc("catalysing_ring_2layer solve_ssp", || {
        solve_ssp(&built.graph, 0.0, SspConfig::default(), &mut scratch).unwrap()
    });
    assert!(sol.expected_cost > 0.0 && sol.expected_cost.is_finite());

    let br = measure_zero_alloc("catalysing_ring_2layer breakdown", || {
        compute_currency_breakdown_from_scratch(&built.graph, &mut scratch, &mut totals).unwrap()
    });
    assert!((br.expected_currency_cost - sol.expected_cost).abs() < 1e-6);

    let mut omen_cat_usage = 0.0f64;
    for (cid, &qty) in totals.iter().enumerate() {
        if qty > 0.0 {
            for &(cur, comp_qty) in built.currency_components(cid) {
                if cur == CraftCurrency::OmenCatalysingExalt {
                    omen_cat_usage += qty * comp_qty;
                }
            }
        }
    }
    assert!(
        omen_cat_usage > 0.5,
        "optimal policy must actively spend OmenCatalysingExalt in breakdown, got {omen_cat_usage}"
    );

    let policy = scratch.policy(built.graph.num_states()).to_vec();
    let values = scratch.values(built.graph.num_states()).to_vec();

    // Verify the optimal policy actually executes `catalysing_*` from the init-quality layer
    // (consuming initial quality on every non-GOAL outcome) so MC rollouts traverse it.
    let start_act = policy[built.graph.start_state as usize];
    assert_ne!(start_act, ACTION_NONE);
    let first_item_sid = built
        .graph
        .action_outcomes(&built.graph.actions[start_act as usize])[0]
        .next_state;
    assert!(
        built.is_init_quality_state(first_item_sid),
        "starting Rare ring must enter in init_quality layer"
    );
    let item_act = policy[first_item_sid as usize];
    assert_ne!(item_act, ACTION_NONE);
    let item_act_id = built.action_id(item_act as usize).unwrap_or("");
    assert!(
        item_act_id.starts_with("catalysing_"),
        "optimal policy at pre-catalyzed ring must execute catalysing_* action, got {item_act_id:?}"
    );
    assert!(
        built
            .graph
            .action_outcomes(&built.graph.actions[item_act as usize])
            .iter()
            .all(|o| o.next_state == built.graph.goal_state
                || !built.is_init_quality_state(o.next_state)),
        "catalysing_* transition must consume initial quality on all non-GOAL outcomes"
    );

    let risk = measure_zero_alloc("catalysing_ring_2layer solve_risk_sensitive_ssp", || {
        solve_risk_sensitive_ssp(
            &built.graph,
            0.1 / sol.expected_cost.max(1.0),
            0.0,
            SspConfig::default(),
            &mut scratch,
        )
        .unwrap()
    });
    assert!(risk.certainty_equivalent_cost.is_finite());

    let budget = measure_zero_alloc("catalysing_ring_2layer solve_budget_risk", || {
        solve_budget_risk(&built.graph, 150.0, 32, &mut scratch).unwrap()
    });
    assert!(budget.prob_within_budget > 0.0 && budget.prob_within_budget <= 1.0);

    let lambdas = [0.0, 2.0, 10.0];
    let mut frontier: Vec<ParetoPoint> = Vec::with_capacity(lambdas.len());
    measure_zero_alloc("catalysing_ring_2layer solve_pareto", || {
        solve_pareto(
            &built.graph,
            &lambdas,
            SspConfig::default(),
            &mut scratch,
            &mut frontier,
        )
        .unwrap();
    });
    assert_ne!(frontier.len(), 0);

    verify_rayon_monte_carlo_zero_alloc(&built.graph, &policy, &values, None, sol.expected_cost);
}

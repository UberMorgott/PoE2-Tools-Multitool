#![forbid(unsafe_code)]

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use poe2_app::catalog_bridge::{
    CurrentAffixInput, CustomEntryOfferInput, SolveModReqInput, SolveRequest,
    build_item_catalog_dto, build_solve_inputs_for_base,
};
use poe2_core::{
    AffixSlot, AffixSpecial, AugmentSocketState, GoalSpec, LichTarget, ModRequirement, Provenance,
    Rarity, RuleProfile,
};
use poe2_data::CatalogStore;
use poe2_market::default_fallback_prices;
use poe2_solver::{
    ACTION_NONE, ACTION_SALVAGE, CRAFT_NET_ACTION_FAMILIES, CRAFT_NET_INPUT_DIM, CRAFT_NET_VERSION,
    CatalystKind, CraftNet, CraftPool, CraftSolveConfig, CurrencyPriceTable, EntryBaseKind,
    EntryBaseOffer, EssenceMode, EssenceSpec, ModFamilySpec, ModTierSpec, NeuralActionFamily,
    NeuralFeatureContext, SanctifyTargetSpec, SolverScratch, StartingAffixSpec,
    build_wand_craft_graph, compute_currency_breakdown_from_scratch, extract_neural_features,
    extract_training_samples, solve_ssp, solve_wand_craft,
};

struct AuditResult {
    all_graph_ids: HashSet<String>,
    visited_optimal_ids: HashMap<String, f64>,
    expected_cost: f64,
    certified_optimal: bool,
    truncated: bool,
    explored_states: usize,
}

impl AuditResult {
    fn has_graph_prefix(&self, prefix: &str) -> bool {
        self.all_graph_ids.iter().any(|id| id.starts_with(prefix))
    }

    fn has_graph_exact(&self, exact: &str) -> bool {
        self.all_graph_ids.contains(exact)
    }

    fn has_optimal_prefix(&self, prefix: &str) -> bool {
        self.visited_optimal_ids
            .iter()
            .any(|(id, &v)| id.starts_with(prefix) && v > 1e-9)
    }

    fn has_optimal_exact(&self, exact: &str) -> bool {
        self.visited_optimal_ids
            .get(exact)
            .is_some_and(|&v| v > 1e-9)
    }

    fn has_optimal_substring(&self, sub: &str) -> bool {
        self.visited_optimal_ids
            .iter()
            .any(|(id, &v)| id.contains(sub) && v > 1e-9)
    }
}

fn solve_and_audit(pool: &CraftPool, max_states: usize) -> Result<AuditResult, String> {
    let cfg = CraftSolveConfig {
        max_states,
        max_outcomes: 6_000_000,
        max_build_ms: 20_000,
        convergence_rel_gap: 0.0,
        use_neural_guide: false,
        ..CraftSolveConfig::default()
    };
    let built = build_wand_craft_graph(pool, &cfg).map_err(|e| format!("build graph: {e}"))?;
    let n = built.graph.num_states();
    let mut scratch = SolverScratch::for_graph(&built.graph, 0);
    let sol = solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut scratch)
        .map_err(|e| format!("solve_ssp: {e}"))?;
    let mut totals = vec![0.0f64; built.graph.num_currencies()];
    compute_currency_breakdown_from_scratch(&built.graph, &mut scratch, &mut totals)
        .map_err(|e| format!("breakdown: {e}"))?;

    let mut all_graph_ids = HashSet::new();
    for act_idx in 0..built.graph.actions.len() {
        if let Some(id) = built.action_id(act_idx) {
            all_graph_ids.insert(id.to_owned());
        }
    }

    let policy = scratch.policy(n);
    let visits = scratch.visits(n);
    let mut visited_optimal_ids: HashMap<String, f64> = HashMap::new();
    for sid in 0..n {
        if built.graph.is_goal[sid] {
            continue;
        }
        let vis = visits.get(sid).copied().unwrap_or(0.0);
        if !vis.is_finite() || vis <= 1e-12 {
            continue;
        }
        let act = policy[sid];
        if act == ACTION_NONE || act == ACTION_SALVAGE {
            continue;
        }
        if let Some(id) = built.action_id(act as usize) {
            *visited_optimal_ids.entry(id.to_owned()).or_insert(0.0) += vis;
        }
    }

    Ok(AuditResult {
        all_graph_ids,
        visited_optimal_ids,
        expected_cost: sol.expected_cost,
        certified_optimal: built.certified_optimal,
        truncated: built.truncated,
        explored_states: built.explored_states,
    })
}

fn mk_family(
    mod_group: u16,
    exclusion_groups: Vec<u16>,
    name: &str,
    slot: AffixSlot,
    tag_mask: u64,
    tiers: Vec<ModTierSpec>,
) -> ModFamilySpec {
    ModFamilySpec {
        mod_group,
        exclusion_groups,
        name_en: name.to_owned(),
        name_ru: name.to_owned(),
        slot,
        tag_mask,
        max_quality_bonus: 0,
        tiers,
    }
}

fn mk_tier(
    tier: u8,
    ilvl_req: u8,
    weight: f64,
    desecration_weight: f64,
    lich_target: LichTarget,
) -> ModTierSpec {
    ModTierSpec {
        tier,
        ilvl_req,
        weight,
        desecration_weight,
        roll_class_weights: Vec::new(),
        lich_target,
    }
}

fn mk_req(mod_group: u16, min_tier: u8, max_tier: u8) -> ModRequirement {
    ModRequirement {
        mod_group,
        min_tier,
        max_tier,
        min_roll_class: 0,
        max_roll_class: u8::MAX,
    }
}

fn mk_affix(mod_group: u16, provenance: Provenance) -> StartingAffixSpec {
    StartingAffixSpec {
        mod_group,
        tier: 1,
        roll_class: 0,
        provenance,
        is_crafted: false,
    }
}

fn base_pool(prices: CurrencyPriceTable) -> CraftPool {
    CraftPool {
        item_ilvl: 82,
        base_id: 1,
        families: Vec::new(),
        essences: Vec::new(),
        prices,
        current_item: None,
        current_item_affixes: Vec::new(),
        entry_bases: Vec::new(),
        goal: GoalSpec {
            required: Vec::new(),
            groups: Vec::new(),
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
        rule_profile: RuleProfile::Patch05,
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
        sanctify_targets: Vec::new(),
        keep_base: false,
    }
}

#[allow(clippy::too_many_lines)]
fn pool_whittling_side_phalanx() -> CraftPool {
    let prices = CurrencyPriceTable {
        omen_whittling: 20.0,
        omen_sinistral_erasure: 14.0,
        omen_dextral_erasure: 14.0,
        chaos: 3.0,
        greater_chaos: 18.0,
        perfect_chaos: 65.0,
        annul: 25.0,
        omen_sinistral_annul: 85.0,
        omen_dextral_annul: 85.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.keep_base = true;
    p.allow_whittling = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Goal P1",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 80, 80.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            11,
            vec![11],
            "Goal P2",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 80.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            12,
            vec![12],
            "Missing Goal P3",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 79, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Mid Prefix Junk",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 40, 650.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "High Prefix Junk",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 68, 650.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Low-ilvl Goal S1",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 15, 80.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            21,
            vec![21],
            "Goal S2",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 76, 80.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            22,
            vec![22],
            "Goal S3",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 75, 80.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "High Suffix Junk",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 68, 900.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "phalanx_6mod".to_owned(),
        name_en: "Phalanx 6-Mod Rare".to_owned(),
        name_ru: "Phalanx 6-Mod Rare".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(10, Provenance::Normal),
            mk_affix(11, Provenance::Normal),
            mk_affix(90, Provenance::Normal),
            mk_affix(20, Provenance::Normal),
            mk_affix(21, Provenance::Normal),
            mk_affix(22, Provenance::Normal),
        ],
        price: 0.0,
        repeatable: false,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![
        mk_req(10, 1, 1),
        mk_req(11, 1, 1),
        mk_req(12, 1, 1),
        mk_req(20, 1, 1),
        mk_req(21, 1, 1),
        mk_req(22, 1, 1),
    ];
    p
}

#[allow(clippy::too_many_lines)]
fn pool_greater_side_exalt_roman_rebel() -> CraftPool {
    let prices = CurrencyPriceTable {
        exalted: 30.0,
        greater_exalted: 45.0,
        perfect_exalted: 60.0,
        omen_greater_exalt: 4.0,
        omen_sinistral_exalt: 6.0,
        omen_dextral_exalt: 6.0,
        chaos: 45.0,
        greater_chaos: 90.0,
        perfect_chaos: 220.0,
        annul: 75.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Frac Goal P1",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 500.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            11,
            vec![11],
            "Goal P2",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 500.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            12,
            vec![12],
            "Goal P3",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 500.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Low Junk P1",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 42, 4_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            94,
            vec![94],
            "Low Junk P2",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 42, 4_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "High Junk P",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 100.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "High Junk S1",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 5_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![93],
            "High Junk S2",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 5_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            95,
            vec![95],
            "High Junk S3",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 5_000.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "roman_rebel_frac".to_owned(),
        name_en: "Fractured P1 Bow".to_owned(),
        name_ru: "Fractured P1 Bow".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![mk_affix(10, Provenance::Fractured)],
        price: 500.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(12, 1, 1)];
    p
}

fn pool_catalysing_ring() -> CraftPool {
    let prices = CurrencyPriceTable {
        exalted: 20.0,
        greater_exalted: 35.0,
        perfect_exalted: 55.0,
        omen_catalysing_exalt: 4.0,
        omen_greater_exalt: 4.0,
        omen_sinistral_exalt: 4.0,
        chaos: 50.0,
        annul: 60.0,
        ..CurrencyPriceTable::default()
    };
    let caster_bit = CatalystKind::Caster.tag_bit();
    let mut p = base_pool(prices);
    p.allow_catalysing = true;
    p.catalyst_weight_mult = 5.0;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Ring Caster P1",
            AffixSlot::Prefix,
            caster_bit,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            11,
            vec![11],
            "Ring Caster P2",
            AffixSlot::Prefix,
            caster_bit,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Ring Caster S1",
            AffixSlot::Suffix,
            caster_bit,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Ring Junk P1",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 3_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "Ring Junk P2",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 3_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Ring Junk S1",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 3_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![93],
            "Ring Junk S2",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 3_000.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "ring_frac_caster".to_owned(),
        name_en: "Fractured Caster Ring".to_owned(),
        name_ru: "Fractured Caster Ring".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![mk_affix(20, Provenance::Fractured)],
        price: 300.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CannotSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
    p
}

fn pool_homogenising_standard() -> CraftPool {
    let prices = CurrencyPriceTable {
        exalted: 25.0,
        greater_exalted: 40.0,
        perfect_exalted: 60.0,
        omen_homogenising_exalt: 6.0,
        omen_greater_exalt: 4.0,
        omen_sinistral_exalt: 4.0,
        chaos: 55.0,
        annul: 70.0,
        ..CurrencyPriceTable::default()
    };
    let caster_bit = CatalystKind::Caster.tag_bit();
    let mut p = base_pool(prices);
    p.allow_homogenising = true;
    p.allow_legacy_omens = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Caster P1",
            AffixSlot::Prefix,
            caster_bit,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            11,
            vec![11],
            "Caster P2",
            AffixSlot::Prefix,
            caster_bit,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Caster S1",
            AffixSlot::Suffix,
            caster_bit,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Non-Caster Junk P1",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 4_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "Non-Caster Junk P2",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 4_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Caster Suffix Junk",
            AffixSlot::Suffix,
            caster_bit,
            vec![mk_tier(1, 70, 4_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![93],
            "Non-Caster Junk S1",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 4_000.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "std_homog_base".to_owned(),
        name_en: "Standard Fractured Caster Wand".to_owned(),
        name_ru: "Standard Fractured Caster Wand".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![mk_affix(20, Provenance::Fractured)],
        price: 300.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
    p
}

#[allow(clippy::too_many_lines)]
fn pool_amanamu_blocker_and_light() -> CraftPool {
    let prices = CurrencyPriceTable {
        abyssal_bone: 4.0,
        ancient_bone: 500.0,
        omen_liege: 3.0,
        omen_sinistral_necromancy: 2.0,
        omen_dextral_necromancy: 2.0,
        omen_light: 5.0,
        annul: 12.0,
        exalted: 5.0,
        greater_exalted: 25.0,
        perfect_exalted: 55.0,
        chaos: 45.0,
        omen_sinistral_exalt: 4.0,
        omen_dextral_exalt: 4.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.keep_base = true;
    p.allow_desecration = true;
    p.allow_lich_omens = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Fractured Spell",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 80, 150.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            11,
            vec![11],
            "Plus Skills",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 81, 100.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            50,
            vec![501, 502, 503],
            "Amanamu Elemental Blocker",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 50, 0.0, 900.0, LichTarget::Amanamu)],
        ),
        mk_family(
            90,
            vec![501],
            "Blocked Elemental Junk A",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 65, 5_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![502],
            "Blocked Elemental Junk B",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 65, 5_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![503],
            "Blocked Elemental Junk C",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 65, 5_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            94,
            vec![94],
            "Non-Lich Desec Prefix A",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            95,
            vec![95],
            "Non-Lich Desec Prefix B",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            96,
            vec![96],
            "Non-Lich Desec Prefix C",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Desecration-Only Cast Suffix",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 0.0, 600.0, LichTarget::Ulaman)],
        ),
        mk_family(
            92,
            vec![92],
            "Suffix Junk",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 65, 800.0, 150.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "amanamu_frac_wand".to_owned(),
        name_en: "Fractured Spell Wand".to_owned(),
        name_ru: "Fractured Spell Wand".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![mk_affix(10, Provenance::Fractured)],
        price: 0.0,
        repeatable: false,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
    p
}

fn pool_astrid_dual_alloy() -> CraftPool {
    let prices = CurrencyPriceTable {
        astrids_creativity: 20.0,
        omen_sinistral_crystallisation: 8.0,
        omen_dextral_crystallisation: 8.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.keep_base = true;
    p.allow_astrids_creativity = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Alloy Spell Prefix",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 80, 0.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Alloy Cast Suffix",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 80, 0.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Junk Prefix",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 1_500.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Junk Suffix",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 1_500.0, 0.0, LichTarget::None)],
        ),
    ];
    p.essences = vec![
        EssenceSpec {
            id: "alloy_p".to_owned(),
            name_en: "Perfect Essence of Sorcery".to_owned(),
            name_ru: "Perfect Essence of Sorcery".to_owned(),
            mode: EssenceMode::ReplaceOnRare,
            target_mod_group: 10,
            target_tier: 1,
            alt_targets: Vec::new(),
            target_roll_class: None,
            is_abyss_mark: false,
            max_quality_bonus: 0,
            price: 12.0,
        },
        EssenceSpec {
            id: "alloy_s".to_owned(),
            name_en: "Perfect Essence of Alacrity".to_owned(),
            name_ru: "Perfect Essence of Alacrity".to_owned(),
            mode: EssenceMode::ReplaceOnRare,
            target_mod_group: 20,
            target_tier: 1,
            alt_targets: Vec::new(),
            target_roll_class: None,
            is_abyss_mark: false,
            max_quality_bonus: 0,
            price: 12.0,
        },
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "astrid_2junk".to_owned(),
        name_en: "Rare 2-Junk Socketable".to_owned(),
        name_ru: "Rare 2-Junk Socketable".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(90, Provenance::Normal),
            mk_affix(91, Provenance::Normal),
        ],
        price: 0.0,
        repeatable: false,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::UsableSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
    p
}

fn pool_keep_base_magic_annul_augment() -> CraftPool {
    let prices = CurrencyPriceTable {
        annul: 4.0,
        augment: 1.0,
        greater_augment: 4.0,
        perfect_augment: 8.0,
        alchemy: 45.0,
        regal: 45.0,
        chaos: 50.0,
        exalted: 40.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.keep_base = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Goal Magic Prefix",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 300.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Goal Magic Suffix",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 300.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Magic Junk Prefix A",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 20, 3_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            94,
            vec![94],
            "Magic Junk Prefix B",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 20, 3_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Magic Junk Suffix A",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 20, 3_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "Magic Junk Suffix B",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 20, 3_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![93],
            "Magic Junk Suffix C",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 20, 3_000.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "keep_magic_base".to_owned(),
        name_en: "Expensive Magic Base".to_owned(),
        name_ru: "Expensive Magic Base".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Magic,
        affixes: vec![
            mk_affix(10, Provenance::Normal),
            mk_affix(91, Provenance::Normal),
        ],
        price: 0.0,
        repeatable: false,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
    p
}

#[allow(clippy::too_many_lines)]
fn pool_keep_base_rare_repair() -> CraftPool {
    let prices = CurrencyPriceTable {
        omen_sinistral_erasure: 10.0,
        chaos: 3.0,
        annul: 25.0,
        omen_sinistral_annul: 60.0,
        exalted: 5.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.keep_base = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Goal P1",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            11,
            vec![11],
            "Goal P2",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Junk P1",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 72, 700.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Junk P2",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 72, 700.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "Junk P3",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 72, 700.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Goal S1",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 60.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            21,
            vec![21],
            "Goal S2",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 60.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            22,
            vec![22],
            "Goal S3",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 60.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![93],
            "Junk S1",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 72, 1_200.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "keep_rare_base".to_owned(),
        name_en: "Expensive Rare Base".to_owned(),
        name_ru: "Expensive Rare Base".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(90, Provenance::Normal),
            mk_affix(91, Provenance::Normal),
            mk_affix(92, Provenance::Normal),
            mk_affix(20, Provenance::Normal),
            mk_affix(21, Provenance::Normal),
            mk_affix(22, Provenance::Normal),
        ],
        price: 0.0,
        repeatable: false,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![
        mk_req(10, 1, 1),
        mk_req(11, 1, 1),
        mk_req(20, 1, 1),
        mk_req(21, 1, 1),
        mk_req(22, 1, 1),
    ];
    p
}

#[allow(clippy::too_many_lines)]
fn pool_quiver_lich_desecration() -> CraftPool {
    let prices = CurrencyPriceTable {
        abyssal_bone: 4.0,
        ancient_bone: 400.0,
        omen_liege: 3.0,
        omen_sinistral_necromancy: 2.0,
        omen_light: 15.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.keep_base = true;
    p.allow_desecration = true;
    p.allow_lich_omens = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Quiver Fractured Bow Dmg",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            50,
            vec![50],
            "Quiver Amanamu Prefix",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 0.0, 200.0, LichTarget::Amanamu)],
        ),
        mk_family(
            90,
            vec![90],
            "Quiver Non-Lich Desec Prefix A",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "Quiver Non-Lich Desec Prefix B",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![93],
            "Quiver Non-Lich Desec Prefix C",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            94,
            vec![94],
            "Quiver Non-Lich Desec Prefix D",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Quiver Non-Lich Desec Suffix",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 60, 0.0, 3_000.0, LichTarget::None)],
        ),
        mk_family(
            95,
            vec![95],
            "Quiver Amanamu Junk Suffix A",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 60, 0.0, 2_500.0, LichTarget::Amanamu)],
        ),
        mk_family(
            96,
            vec![96],
            "Quiver Amanamu Junk Suffix B",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 60, 0.0, 2_500.0, LichTarget::Amanamu)],
        ),
        mk_family(
            20,
            vec![20],
            "Quiver Crit Suffix",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 300.0, 100.0, LichTarget::Ulaman)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "quiver_frac".to_owned(),
        name_en: "Fractured Quiver".to_owned(),
        name_ru: "Fractured Quiver".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(10, Provenance::Fractured),
            mk_affix(20, Provenance::Normal),
        ],
        price: 0.0,
        repeatable: false,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CannotSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(50, 1, 1), mk_req(20, 1, 1)];
    p
}

fn pool_lock_light_annul_no_blessed() -> CraftPool {
    let prices = CurrencyPriceTable {
        hinekoras_lock: 10.0,
        omen_light: 2.0,
        annul: 2.0,
        divine: 500.0,
        omen_sanctification: 15.0,
        abyssal_bone: 2.0,
        omen_dextral_necromancy: 2.0,
        exalted: 400.0,
        greater_exalted: 500.0,
        perfect_exalted: 600.0,
        chaos: 500.0,
        omen_sinistral_annul: 400.0,
        omen_dextral_annul: 400.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.allow_hinekora_lock = true;
    p.allow_desecration = true;
    p.allow_sanctification = true;
    p.has_rerollable_implicit = false;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Beyond-Cap Goal P1",
            AffixSlot::Prefix,
            0b1,
            vec![ModTierSpec {
                tier: 1,
                ilvl_req: 80,
                weight: 100.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![0.5, 0.5],
                lich_target: LichTarget::None,
            }],
        ),
        mk_family(
            20,
            vec![20],
            "Goal S1",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 80, 100.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Desecrated Reset Junk S",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 0.0, 1_000.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "lock_desec_base".to_owned(),
        name_en: "Lock Light-Reset Base".to_owned(),
        name_ru: "Lock Light-Reset Base".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(10, Provenance::Normal),
            mk_affix(20, Provenance::Normal),
            mk_affix(91, Provenance::Desecrated),
        ],
        price: 5_000.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CannotSocket,
    }];
    p.goal.required = vec![
        ModRequirement {
            mod_group: 10,
            min_tier: 1,
            max_tier: 1,
            min_roll_class: 2,
            max_roll_class: u8::MAX,
        },
        mk_req(20, 1, 1),
    ];
    p.sanctify_targets = vec![SanctifyTargetSpec {
        mod_group: 10,
        tier: Some(1),
        tier_roll_min: 100,
        tier_roll_max: 110,
        target_min_roll: 120,
        target_max_roll: None,
        roll_class_range: None,
        req_min_roll_class: None,
    }];
    p
}

fn pool_lock_joint_two_action() -> CraftPool {
    let prices = CurrencyPriceTable {
        hinekoras_lock: 5.0,
        blessed_orb: 1.0,
        divine: 40.0,
        omen_sanctification: 1.0,
        vaal_orb: 41.0,
        chaos: 50_000.0,
        exalted: 50_000.0,
        annul: 50_000.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.allow_hinekora_lock = true;
    p.allow_sanctification = true;
    p.allow_vaal = true;
    p.has_rerollable_implicit = true;
    p.families = vec![mk_family(
        10,
        vec![10],
        "Spell Damage",
        AffixSlot::Prefix,
        0b1,
        vec![ModTierSpec {
            tier: 1,
            ilvl_req: 50,
            weight: 100.0,
            desecration_weight: 0.0,
            roll_class_weights: vec![0.9, 0.1],
            lich_target: LichTarget::None,
        }],
    )];
    p.entry_bases = vec![EntryBaseOffer {
        id: "joint_lock_ready".to_owned(),
        name_en: "Joint Lock Sanctify/Vaal Base".to_owned(),
        name_ru: "Joint Lock Sanctify/Vaal Base".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![mk_affix(10, Provenance::Normal)],
        price: 10_000.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CannotSocket,
    }];
    p.goal.required = vec![ModRequirement {
        mod_group: 10,
        min_tier: 1,
        max_tier: 1,
        min_roll_class: 1,
        max_roll_class: 1,
    }];
    p.sanctify_targets = vec![SanctifyTargetSpec {
        mod_group: 10,
        tier: Some(1),
        tier_roll_min: 90,
        tier_roll_max: 109,
        target_min_roll: 105,
        target_max_roll: None,
        roll_class_range: Some((0, 90, 104)),
        req_min_roll_class: None,
    }];
    p
}

fn pool_putrefaction_preserve_fracture() -> CraftPool {
    let prices = CurrencyPriceTable {
        omen_putrefaction: 4.0,
        abyssal_bone: 2.0,
        exalted: 25.0,
        chaos: 25.0,
        annul: 40.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.allow_putrefaction = true;
    p.allow_desecration = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Fractured P1",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 300.0, 300.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Goal S1",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 300.0, 300.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Junk P",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 30, 900.0, 300.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Junk S",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 30, 900.0, 300.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "putr_frac_p1".to_owned(),
        name_en: "Fractured P1 Rare".to_owned(),
        name_ru: "Fractured P1 Rare".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![mk_affix(10, Provenance::Fractured)],
        price: 15.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
    p
}

fn pool_sanctification_beyond_cap(target_is_fractured: bool) -> CraftPool {
    let prices = CurrencyPriceTable {
        omen_sanctification: 40.0,
        divine: 25.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.allow_sanctification = true;
    p.allow_fracturing = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "+4 All Spell Skills",
            AffixSlot::Prefix,
            0b1,
            vec![ModTierSpec {
                tier: 1,
                ilvl_req: 81,
                weight: 100.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![1.0],
                lich_target: LichTarget::None,
            }],
        ),
        mk_family(
            20,
            vec![20],
            "Cast Speed",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 300.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Junk P",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 800.0, 0.0, LichTarget::None)],
        ),
    ];
    let prov = if target_is_fractured {
        Provenance::Fractured
    } else {
        Provenance::Normal
    };
    p.entry_bases = vec![EntryBaseOffer {
        id: "sanc_plus4".to_owned(),
        name_en: "+4 Spell Wand".to_owned(),
        name_ru: "+4 Spell Wand".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![mk_affix(10, prov), mk_affix(20, Provenance::Normal)],
        price: 50.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![
        ModRequirement {
            mod_group: 10,
            min_tier: 1,
            max_tier: 1,
            min_roll_class: 1,
            max_roll_class: u8::MAX,
        },
        mk_req(20, 1, 1),
    ];
    p.sanctify_targets = vec![SanctifyTargetSpec {
        mod_group: 10,
        tier: Some(1),
        tier_roll_min: 4,
        tier_roll_max: 4,
        target_min_roll: 5,
        target_max_roll: None,
        roll_class_range: None,
        req_min_roll_class: None,
    }];
    p
}

fn pool_vaal_and_corruption() -> CraftPool {
    let prices = CurrencyPriceTable {
        vaal_orb: 1.0,
        omen_corruption: 3.0,
        chaos: 50.0,
        exalted: 50.0,
        annul: 50.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.allow_vaal = true;
    p.allow_legacy_omens = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Vaal Goal P1",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 500.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Vaal Goal S1",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 500.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "Vaal Junk P",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 30, 400.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "Vaal Junk S",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 30, 400.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "cheap_vaal_brick".to_owned(),
        name_en: "Cheap 3-Mod Rare".to_owned(),
        name_ru: "Cheap 3-Mod Rare".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(10, Provenance::Fractured),
            mk_affix(90, Provenance::Normal),
            mk_affix(91, Provenance::Normal),
        ],
        price: 2.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CannotSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
    p
}

fn pool_fracture_rare() -> CraftPool {
    let prices = CurrencyPriceTable {
        fracturing: 25.0,
        chaos: 3.0,
        exalted: 2.0,
        annul: 40.0,
        omen_sinistral_annul: 100.0,
        omen_dextral_annul: 100.0,
        omen_sinistral_erasure: 120.0,
        omen_dextral_erasure: 120.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.allow_fracturing = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "Ultra-Rare Goal P1",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 80, 20.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            11,
            vec![11],
            "Goal P2",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 150.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "High Junk P1",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            92,
            vec![92],
            "High Junk P2",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Goal S1",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 150.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "High Junk S1",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            93,
            vec![93],
            "High Junk S2",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "frac_4mod".to_owned(),
        name_en: "4-Mod Fracture Candidate".to_owned(),
        name_ru: "4-Mod Fracture Candidate".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(10, Provenance::Normal),
            mk_affix(90, Provenance::Normal),
            mk_affix(92, Provenance::Normal),
            mk_affix(91, Provenance::Normal),
        ],
        price: 60.0,
        repeatable: true,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
    p
}

fn pool_divine_roll_push() -> CraftPool {
    let prices = CurrencyPriceTable {
        divine: 18.0,
        annul: 25.0,
        chaos: 5.0,
        ..CurrencyPriceTable::default()
    };
    let mut p = base_pool(prices);
    p.keep_base = true;
    p.families = vec![
        mk_family(
            10,
            vec![10],
            "High-Roll Goal P1",
            AffixSlot::Prefix,
            0b1,
            vec![ModTierSpec {
                tier: 1,
                ilvl_req: 80,
                weight: 50.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![0.65, 0.35],
                lich_target: LichTarget::None,
            }],
        ),
        mk_family(
            11,
            vec![11],
            "Rare Goal P2",
            AffixSlot::Prefix,
            0b1,
            vec![mk_tier(1, 78, 50.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            20,
            vec![20],
            "Rare Goal S1",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 50.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            21,
            vec![21],
            "Rare Goal S2",
            AffixSlot::Suffix,
            0b10,
            vec![mk_tier(1, 78, 50.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            90,
            vec![90],
            "High Junk P",
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
        ),
        mk_family(
            91,
            vec![91],
            "High Junk S",
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
        ),
    ];
    p.entry_bases = vec![EntryBaseOffer {
        id: "divine_base".to_owned(),
        name_en: "Finished-Tiers Low-Roll Rare".to_owned(),
        name_ru: "Finished-Tiers Low-Roll Rare".to_owned(),
        kind: EntryBaseKind::PartialBase,
        rarity: Rarity::Rare,
        affixes: vec![
            mk_affix(10, Provenance::Normal),
            mk_affix(11, Provenance::Normal),
            mk_affix(20, Provenance::Normal),
            mk_affix(21, Provenance::Normal),
        ],
        price: 0.0,
        repeatable: false,
        requires_trade: false,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];
    p.goal.required = vec![
        ModRequirement {
            mod_group: 10,
            min_tier: 1,
            max_tier: 1,
            min_roll_class: 1,
            max_roll_class: u8::MAX,
        },
        mk_req(11, 1, 1),
        mk_req(20, 1, 1),
        mk_req(21, 1, 1),
    ];
    p
}

#[test]
#[allow(clippy::too_many_lines)]
fn all_phase1_and_phase2_mechanics_actively_enumerated_and_selected_by_solver() {
    // 1. Whittling + Sinistral/Dextral Erasure (Phalanx route)
    let r1 = match solve_and_audit(&pool_whittling_side_phalanx(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Phalanx WhittlingSide solve failed: {e}"),
    };
    assert!(
        r1.has_graph_prefix("whittling_sinistral_"),
        "Whittling+Sinistral Erasure missing from CSR graph"
    );
    assert!(
        r1.has_optimal_prefix("whittling_sinistral_"),
        "Whittling+Sinistral Erasure not selected on optimal policy: {:?}",
        r1.visited_optimal_ids
    );

    // 2. Greater + Sinistral/Dextral Exalt (RomanRebel route)
    let r2 = match solve_and_audit(&pool_greater_side_exalt_roman_rebel(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("RomanRebel GreaterSideExalt solve failed: {e}"),
    };
    assert!(
        r2.has_graph_prefix("greater_sinistral_"),
        "Greater+Sinistral Exalt missing from CSR graph"
    );
    assert!(
        r2.has_optimal_prefix("greater_sinistral_"),
        "Greater+Sinistral Exalt not selected on optimal policy: {:?}",
        r2.visited_optimal_ids
    );

    // 3. Catalysing + Side / Greater Exalt (Ring/Amulet)
    let r3 = match solve_and_audit(&pool_catalysing_ring(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Catalysing Ring solve failed: {e}"),
    };
    assert!(
        r3.has_graph_prefix("catalysing_sinistral_") && r3.has_graph_prefix("catalysing_greater_"),
        "Catalysing+Side / Catalysing+Greater missing from CSR graph"
    );
    assert!(
        r3.has_optimal_prefix("catalysing_"),
        "Catalysing Exalt not selected on optimal policy: {:?}",
        r3.visited_optimal_ids
    );

    // 4. Homogenising + Side / Greater Exalt (Standard)
    let r4 = match solve_and_audit(&pool_homogenising_standard(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Homogenising Standard solve failed: {e}"),
    };
    assert!(
        r4.has_graph_prefix("homogenising_sinistral_")
            && r4.has_graph_prefix("homogenising_greater_"),
        "Homogenising+Side / Homogenising+Greater missing from CSR graph"
    );
    assert!(
        r4.has_optimal_prefix("homogenising_"),
        "Homogenising Exalt not selected on optimal policy: {:?}",
        r4.visited_optimal_ids
    );

    // 5. Temporary non-goal Desecration blocker (Amanamu) + Omen of Light (Belton/@nater8410 route)
    let r5 = match solve_and_audit(&pool_amanamu_blocker_and_light(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Amanamu blocker + Light solve failed: {e}"),
    };
    assert!(
        r5.all_graph_ids.iter().any(|id| id.contains("liege_"))
            && r5.has_graph_exact("light_annul"),
        "Amanamu Liege desecration or light_annul missing from CSR graph"
    );
    assert!(
        r5.has_optimal_substring("liege_") && r5.has_optimal_exact("light_annul"),
        "Expected BOTH Amanamu Liege blocker AND Omen of Light on optimal policy: {:?}",
        r5.visited_optimal_ids
    );

    // 6. Astrid's Creativity dual-Alloy / dual-Essence
    let r6 = match solve_and_audit(&pool_astrid_dual_alloy(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Astrid dual-alloy solve failed: {e}"),
    };
    assert!(
        r6.has_graph_prefix("socket_astrid"),
        "Astrid's Creativity missing from CSR graph"
    );
    assert!(
        r6.has_optimal_prefix("socket_astrid"),
        "Astrid's Creativity not selected on optimal policy: {:?}",
        r6.visited_optimal_ids
    );

    // 7a & 7b. `keep_base` Magic Annul -> Augment loop & Rare in-place repair (Diztoh CI7zQO_Ml_s)
    let r7a = match solve_and_audit(&pool_keep_base_magic_annul_augment(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("keep_base Magic solve failed: {e}"),
    };
    assert!(
        !r7a.has_graph_exact("restart"),
        "keep_base Magic must forbid restart"
    );
    assert!(
        r7a.has_optimal_exact("annul")
            && (r7a.has_optimal_exact("augment")
                || r7a.has_optimal_exact("greater_augment")
                || r7a.has_optimal_exact("perfect_augment")),
        "keep_base Magic must use Annul -> Augment loop: {:?}",
        r7a.visited_optimal_ids
    );

    let r7b = match solve_and_audit(&pool_keep_base_rare_repair(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("keep_base Rare repair solve failed: {e}"),
    };
    assert!(
        !r7b.has_graph_exact("restart"),
        "keep_base Rare must forbid restart"
    );
    assert!(
        r7b.has_optimal_prefix("sinistral_erasure_"),
        "keep_base Rare must use in-place SideErasure repair: {:?}",
        r7b.visited_optimal_ids
    );

    // 8. Quiver Lich Desecration (Omen of the Liege + Sinistral Necromancy)
    let r8 = match solve_and_audit(&pool_quiver_lich_desecration(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Quiver Lich Desecration solve failed: {e}"),
    };
    assert!(
        r8.all_graph_ids
            .iter()
            .any(|id| id.contains("liege_") && id.contains("sinistral")),
        "Quiver Omen of the Liege + Sinistral Necromancy missing from CSR graph"
    );
    assert!(
        r8.visited_optimal_ids
            .iter()
            .any(|(id, &v)| id.contains("liege_") && id.contains("sinistral") && v > 1e-9),
        "Quiver Omen of the Liege + Sinistral Necromancy not selected on optimal policy: {:?}",
        r8.visited_optimal_ids
    );

    // 9a & 9b. Real PoE 2 Hinekora's Lock with Omen of Light + Annul reset (no Blessed Orb!) & joint 2-action preview
    let r9a = match solve_and_audit(&pool_lock_light_annul_no_blessed(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Lock Light+Annul reset solve failed: {e}"),
    };
    assert!(
        !r9a.has_graph_exact("lock_reject_reset"),
        "Lock without rerollable implicit MUST NOT emit Blessed Orb reset"
    );
    assert!(
        r9a.has_graph_exact("lock_reject_light_annul") && r9a.has_graph_prefix("hinekora_lock_"),
        "Lock Light+Annul reset missing from CSR graph"
    );
    assert!(
        r9a.has_optimal_prefix("hinekora_lock_")
            && r9a.has_optimal_exact("lock_reject_light_annul"),
        "Lock with Light+Annul reset not selected on optimal policy: {:?}",
        r9a.visited_optimal_ids
    );

    let r9b = match solve_and_audit(&pool_lock_joint_two_action(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Lock joint 2-action preview solve failed: {e}"),
    };
    assert!(
        r9b.has_graph_exact("lock_joint_sanctify_divine__or__vaal_orb"),
        "Joint 2-action Lock preview missing from CSR graph"
    );
    assert!(
        r9b.has_optimal_exact("lock_joint_sanctify_divine__or__vaal_orb"),
        "Joint 2-action Lock preview not selected on optimal policy: {:?}",
        r9b.visited_optimal_ids
    );

    // 10. Omen of Putrefaction (Corrupted + sequential normal-pool Well unveils preserving Fracture)
    let r10 = match solve_and_audit(&pool_putrefaction_preserve_fracture(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Putrefaction solve failed: {e}"),
    };
    assert!(
        r10.has_graph_exact("putrefaction_desecrate") && r10.has_graph_prefix("reveal_well_"),
        "Putrefaction or sequential Well reveal missing from CSR graph"
    );
    assert!(
        r10.has_optimal_exact("putrefaction_desecrate") && r10.has_optimal_prefix("reveal_well_"),
        "Putrefaction + sequential Well reveal not selected on optimal policy: {:?}",
        r10.visited_optimal_ids
    );

    // 11. Omen of Sanctification beyond-cap push (+4 -> +5) avoiding fracturing the target mod (Diztoh NgsEj56rsR8)
    let r11_ok = match solve_and_audit(&pool_sanctification_beyond_cap(false), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Sanctification unfractured solve failed: {e}"),
    };
    assert!(
        r11_ok.has_graph_exact("sanctify_divine") && r11_ok.has_optimal_exact("sanctify_divine"),
        "Unfractured +4 -> +5 Sanctification must be enumerated & optimal: {:?}",
        r11_ok.visited_optimal_ids
    );
    let r11_frac = solve_and_audit(&pool_sanctification_beyond_cap(true), 4_000);
    assert!(
        r11_frac.is_err()
            || r11_frac.as_ref().is_ok_and(
                |r| !r.has_optimal_exact("sanctify_divine") || !r.expected_cost.is_finite()
            ),
        "Fractured +4 target mod MUST NOT be pushable to +5 via Sanctification"
    );

    // 12. Vaal Orb + Omen of Corruption (1..=3 mod reroll)
    let r12 = match solve_and_audit(&pool_vaal_and_corruption(), 4_000) {
        Ok(r) => r,
        Err(e) => panic!("Vaal + Omen of Corruption solve failed: {e}"),
    };
    assert!(
        r12.has_graph_exact("vaal_orb") && r12.has_graph_exact("corruption_vaal_orb"),
        "Vaal Orb and Omen of Corruption missing from CSR graph"
    );
    assert!(
        r12.has_optimal_exact("vaal_orb") || r12.has_optimal_exact("corruption_vaal_orb"),
        "Vaal / Omen of Corruption not selected on optimal policy: {:?}",
        r12.visited_optimal_ids
    );

    println!(
        "[meta_craft_audit] Test 1 PASS — all 12 Phase 1 & Phase 2 mechanics actively enumerated AND selected on optimal trajectories:\n  \
         1. WhittlingSide(Phalanx)={:.1}ex (states={})\n  \
         2. GreaterSideExalt(RomanRebel)={:.1}ex (states={})\n  \
         3. Catalysing(Ring)={:.1}ex (states={})\n  \
         4. Homogenising(Std)={:.1}ex (states={})\n  \
         5. Amanamu+Light={:.1}ex (states={})\n  \
         6. AstridDualAlloy={:.1}ex (states={})\n  \
         7. KeepBase Magic={:.1}ex / Rare={:.1}ex\n  \
         8. QuiverLich={:.1}ex\n  \
         9. LockLightReset={:.1}ex / LockJoint={:.1}ex\n  \
        10. PutrefactionFrac={:.1}ex\n  \
        11. Sanctify(+4->+5)={:.1}ex (certified={})\n  \
        12. Vaal+Corruption={:.1}ex (trunc={})",
        r1.expected_cost,
        r1.explored_states,
        r2.expected_cost,
        r2.explored_states,
        r3.expected_cost,
        r3.explored_states,
        r4.expected_cost,
        r4.explored_states,
        r5.expected_cost,
        r5.explored_states,
        r6.expected_cost,
        r6.explored_states,
        r7a.expected_cost,
        r7b.expected_cost,
        r8.expected_cost,
        r9a.expected_cost,
        r9b.expected_cost,
        r10.expected_cost,
        r11_ok.expected_cost,
        r11_ok.certified_optimal,
        r12.expected_cost,
        r12.truncated
    );
}

fn eval_craftnet_on_scenario(
    net: &CraftNet,
    label: &str,
    pool: &CraftPool,
    target_family: NeuralActionFamily,
) -> (f32, usize, usize) {
    let cfg = CraftSolveConfig {
        max_states: 4_000,
        max_outcomes: 6_000_000,
        max_build_ms: 20_000,
        convergence_rel_gap: 0.0,
        use_neural_guide: false,
        ..CraftSolveConfig::default()
    };
    let samples = match extract_training_samples(pool, &cfg, 500) {
        Ok(s) => s,
        Err(e) => panic!("[{label}] extract_training_samples failed: {e}"),
    };
    let Some(sample) = samples
        .iter()
        .find(|s| s.target_action_probs[target_family.index()] > 0.5)
    else {
        panic!(
            "[{label}] could not locate exact optimal state with target family {}",
            target_family.name()
        );
    };

    // Also exercise the public zero-alloc `extract_neural_features` API directly on a sample state.
    if let Ok(ctx) = NeuralFeatureContext::from_pool(pool)
        && let Ok(built) = build_wand_craft_graph(pool, &cfg)
        && let Some(&first_item_key) = built.graph.states.get(2)
    {
        let mut scratch_feat = [0.0f32; CRAFT_NET_INPUT_DIM];
        extract_neural_features(
            first_item_key,
            &ctx,
            0.0,
            !pool.keep_base,
            &mut scratch_feat,
        );
        let probe = net.infer(&scratch_feat);
        assert!(probe.v_log.is_finite(), "[{label}] probe v_log non-finite");
    }

    let out = net.infer(&sample.features);
    assert!(out.v_log.is_finite(), "[{label}] non-finite v_log");
    for (idx, &logit) in out.action_logits.iter().enumerate() {
        assert!(logit.is_finite(), "[{label}] non-finite logit at {idx}");
    }

    let mut ranked: Vec<(usize, f32)> = (0..CRAFT_NET_ACTION_FAMILIES)
        .filter(|&i| sample.action_mask[i])
        .map(|i| (i, out.action_logits[i]))
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let target_rank = ranked
        .iter()
        .position(|&(i, _)| i == target_family.index())
        .map_or(ranked.len(), |pos| pos + 1);
    let top3_names: Vec<&str> = ranked
        .iter()
        .take(3)
        .map(|&(i, _)| NeuralActionFamily::ALL[i].name())
        .collect();
    println!(
        "  [{label:<20}] opt={:<16} rank={:>2}/{:<2} v_log={:.3} (target={:.3}) top3={top3_names:?}",
        target_family.name(),
        target_rank,
        ranked.len(),
        out.v_log,
        sample.target_v_log
    );
    (out.v_log, target_rank, ranked.len())
}

fn find_steam_db_path() -> Option<PathBuf> {
    let manifest_rel =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/release/data/poe2-craft.db");
    let candidates = [
        manifest_rel,
        PathBuf::from("target/release/data/poe2-craft.db"),
        PathBuf::from("../../target/release/data/poe2-craft.db"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

#[test]
#[allow(clippy::too_many_lines)]
fn craft_net_v2_actively_guides_search_and_predicts_all_new_mechanics() {
    let Some(net) = CraftNet::default_embedded() else {
        panic!("embedded craft_net_v2.bin must deserialize cleanly");
    };
    assert_eq!(CRAFT_NET_VERSION, 2);
    assert_eq!(CRAFT_NET_INPUT_DIM, 96);
    assert_eq!(CRAFT_NET_ACTION_FAMILIES, 27);

    let blob = net.to_bytes();
    let hdr_version = u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]);
    let hdr_in = u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
    let hdr_act = u32::from_le_bytes([blob[16], blob[17], blob[18], blob[19]]);
    assert_eq!(hdr_version, 2);
    assert_eq!(hdr_in, 96);
    assert_eq!(hdr_act, 27);

    println!("[meta_craft_audit] CraftNet v2 inference audit across 12 canonical 0.5.5 mechanics:");
    let scenarios: Vec<(&str, CraftPool, NeuralActionFamily)> = vec![
        (
            "WhittlingSide",
            pool_whittling_side_phalanx(),
            NeuralActionFamily::WhittlingSide,
        ),
        (
            "GreaterSideExalt",
            pool_greater_side_exalt_roman_rebel(),
            NeuralActionFamily::GreaterSideExalt,
        ),
        (
            "LichDesecrate",
            pool_quiver_lich_desecration(),
            NeuralActionFamily::LichDesecrate,
        ),
        (
            "Putrefaction",
            pool_putrefaction_preserve_fracture(),
            NeuralActionFamily::Putrefaction,
        ),
        (
            "LockPreview",
            pool_lock_joint_two_action(),
            NeuralActionFamily::LockPreview,
        ),
        (
            "AstridSocket",
            pool_astrid_dual_alloy(),
            NeuralActionFamily::AstridSocket,
        ),
        (
            "Sanctify",
            pool_sanctification_beyond_cap(false),
            NeuralActionFamily::Sanctify,
        ),
        ("Vaal", pool_vaal_and_corruption(), NeuralActionFamily::Vaal),
        (
            "LightAnnul",
            pool_amanamu_blocker_and_light(),
            NeuralActionFamily::LightAnnul,
        ),
        (
            "Fracture",
            pool_fracture_rare(),
            NeuralActionFamily::Fracture,
        ),
        (
            "Divine",
            pool_divine_roll_push(),
            NeuralActionFamily::Divine,
        ),
        (
            "KeepBaseRepair",
            pool_keep_base_rare_repair(),
            NeuralActionFamily::SideErasure,
        ),
    ];

    let mut v_preds = Vec::with_capacity(scenarios.len());
    let mut top5_hits = 0usize;
    let mut top1_hits = 0usize;
    for (label, pool, fam) in &scenarios {
        let (v_log, rank, _legal_cnt) = eval_craftnet_on_scenario(net, label, pool, *fam);
        v_preds.push(v_log);
        if rank <= 5 {
            top5_hits += 1;
        }
        if rank == 1 {
            top1_hits += 1;
        }
    }

    let min_v = v_preds.iter().copied().fold(f32::INFINITY, f32::min);
    let max_v = v_preds.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    assert!(
        max_v - min_v > 0.25,
        "CraftNet v2 value predictions must be non-constant across mechanics (min={min_v:.3}, max={max_v:.3})"
    );
    assert!(
        top5_hits >= 10,
        "Expected CraftNet v2 top-5 legal logits to hit optimal family on >=10/12 canonical 0.5.5 mechanics (got {top5_hits}/12, top1={top1_hits}/12)"
    );
    println!(
        "[meta_craft_audit] CraftNet v2 canonical check: top1={top1_hits}/12 top5={top5_hits}/12 v_log=[{min_v:.3}, {max_v:.3}]"
    );

    // Deterministic DB-free synthetic active-guidance check (runs unconditionally in CI without Steam DB):
    // proves `CraftNet::default_embedded()` is genuinely invoked during search (`states_scored > 0`),
    // preserves exact Bellman cost when untruncated, and yields a valid bounded policy when truncated.
    {
        let synth_pool = pool_greater_side_exalt_roman_rebel();
        let cfg_exact_on = CraftSolveConfig {
            max_states: 2_000,
            max_outcomes: 4_000_000,
            max_build_ms: 15_000,
            mc_rollouts: 0,
            convergence_rel_gap: 0.0,
            use_neural_guide: true,
            ..CraftSolveConfig::default()
        };
        let mut cfg_exact_off = cfg_exact_on.clone();
        cfg_exact_off.use_neural_guide = false;

        let rep_exact_off = match solve_wand_craft(&synth_pool, &cfg_exact_off) {
            Ok(r) => r,
            Err(e) => panic!("DB-free synthetic solve (no-net) failed: {e}"),
        };
        let rep_exact_on = match solve_wand_craft(&synth_pool, &cfg_exact_on) {
            Ok(r) => r,
            Err(e) => panic!("DB-free synthetic solve (CraftNet v2) failed: {e}"),
        };
        let Some(exact_off) = rep_exact_off.strategies.first() else {
            panic!("DB-free synthetic no-net report missing primary strategy");
        };
        let Some(exact_on) = rep_exact_on.strategies.first() else {
            panic!("DB-free synthetic CraftNet v2 report missing primary strategy");
        };
        assert!(
            rep_exact_on.neural_stats.states_scored > 0,
            "CraftNet v2 must actively score states on DB-free synthetic solve (got states_scored=0)"
        );
        assert!(
            !exact_on.plan_steps.is_empty()
                && exact_on.expected_cost.is_finite()
                && exact_on.expected_cost > 0.0,
            "DB-free synthetic CraftNet v2 must produce a valid non-empty finite policy"
        );
        assert!(
            !rep_exact_off.truncated && !rep_exact_on.truncated,
            "DB-free synthetic exact check expected untruncated graphs"
        );
        assert!(
            (exact_on.expected_cost - exact_off.expected_cost).abs()
                <= 1e-6 * exact_off.expected_cost.max(1.0),
            "DB-free untruncated CraftNet v2 cost ({:.6}) diverged from exact no-net cost ({:.6})",
            exact_on.expected_cost,
            exact_off.expected_cost
        );

        let cfg_trunc_on = CraftSolveConfig {
            max_states: 24,
            max_outcomes: 500_000,
            max_build_ms: 15_000,
            mc_rollouts: 0,
            convergence_rel_gap: 0.0,
            use_neural_guide: true,
            ..CraftSolveConfig::default()
        };
        let mut cfg_trunc_off = cfg_trunc_on.clone();
        cfg_trunc_off.use_neural_guide = false;
        let rep_trunc_off = match solve_wand_craft(&synth_pool, &cfg_trunc_off) {
            Ok(r) => r,
            Err(e) => panic!("DB-free truncated synthetic solve (no-net) failed: {e}"),
        };
        let rep_trunc_on = match solve_wand_craft(&synth_pool, &cfg_trunc_on) {
            Ok(r) => r,
            Err(e) => panic!("DB-free truncated synthetic solve (CraftNet v2) failed: {e}"),
        };
        let Some(trunc_off) = rep_trunc_off.strategies.first() else {
            panic!("DB-free truncated no-net report missing primary strategy");
        };
        let Some(trunc_on) = rep_trunc_on.strategies.first() else {
            panic!("DB-free truncated CraftNet v2 report missing primary strategy");
        };
        assert!(
            rep_trunc_on.neural_stats.states_scored > 0,
            "CraftNet v2 must score states during DB-free truncated search"
        );
        assert!(
            !trunc_on.plan_steps.is_empty()
                && trunc_on.expected_cost.is_finite()
                && trunc_on.expected_cost > 0.0,
            "DB-free truncated CraftNet v2 must return a valid finite policy"
        );
        assert!(
            trunc_on.expected_cost <= trunc_off.expected_cost * 1.15,
            "DB-free truncated CraftNet v2 cost ({:.2}ex) exceeded bound vs no-net ({:.2}ex)",
            trunc_on.expected_cost,
            trunc_off.expected_cost
        );
        println!(
            "[meta_craft_audit] DB-free synthetic CraftNet v2 A/B: exact_cost={:.2}ex (scored={}) | trunc(24): off={:.2}ex on={:.2}ex (scored={} reranks={})",
            exact_on.expected_cost,
            rep_exact_on.neural_stats.states_scored,
            trunc_off.expected_cost,
            trunc_on.expected_cost,
            rep_trunc_on.neural_stats.states_scored,
            rep_trunc_on.neural_stats.fringe_reranks
        );
    }

    // Live Steam-catalog 0.5.5 meta-craft Wand solve (`use_neural_guide = true` vs `false`).
    let Some(db_path) = find_steam_db_path() else {
        println!(
            "[meta_craft_audit] Steam DB target/release/data/poe2-craft.db not present — skipping live Steam Wand A/B check."
        );
        return;
    };
    let data_dir = db_path
        .parent()
        .map_or_else(|| PathBuf::from("."), std::path::Path::to_path_buf);
    let mut store = match CatalogStore::open_db_file_readonly(&db_path) {
        Ok(s) => s,
        Err(e) => panic!("failed opening Steam DB {}: {e}", db_path.display()),
    };
    let Some((_meta, catalog)) = (match store.load_active_catalog() {
        Ok(v) => v,
        Err(e) => panic!("load_active_catalog failed: {e}"),
    }) else {
        panic!("no active Steam catalog snapshot in {}", db_path.display());
    };
    let weights = match store.load_weights(None) {
        Ok(w) => w,
        Err(e) => panic!("load_weights failed: {e}"),
    };
    let prices = default_fallback_prices("Standard");
    let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, &data_dir);
    let Some(wand_base) = dto
        .bases
        .iter()
        .find(|b| b.name_en.to_ascii_lowercase().contains("withered"))
        .or_else(|| dto.bases.first())
    else {
        panic!("no Wand base found in Steam catalog");
    };

    let find_fam = |slot_opt: Option<AffixSlot>, needles: &[&str]| {
        dto.families.iter().find(|f| {
            slot_opt.is_none_or(|sl| f.slot == sl)
                && !f.is_desecrated
                && (f.compatible_base_ids.is_empty()
                    || f.compatible_base_ids.contains(&wand_base.base_id))
                && needles.iter().any(|n| {
                    f.label_en.to_ascii_lowercase().contains(n)
                        || f.family_key.to_ascii_lowercase().contains(n)
                })
                && f.tiers.iter().any(|t| t.weight > 0.0 && t.ilvl_req <= 81)
        })
    };
    let Some(spell_fam) = find_fam(Some(AffixSlot::Prefix), &["spell damage", "spelldamage"])
    else {
        panic!("Spell Damage family not found on Wand");
    };
    let Some(plus_lvl_fam) = find_fam(
        None,
        &[
            "+level of all spell",
            "level of all",
            "spell skill",
            "gem_level",
            "gemlevel",
        ],
    ) else {
        panic!("+Level of Spell Skills family not found on Wand");
    };
    let Some(cast_fam) = find_fam(Some(AffixSlot::Suffix), &["cast speed", "castspeed"]) else {
        panic!("Cast Speed family not found on Wand");
    };

    let top_tier = |fam: &poe2_app::catalog_bridge::WandModFamilyDto| -> u8 {
        fam.tiers
            .iter()
            .filter(|t| t.weight > 0.0 && t.ilvl_req <= 81)
            .map(|t| t.tier)
            .min()
            .unwrap_or(1)
    };
    let spell_t = top_tier(spell_fam);
    let lvl_t = top_tier(plus_lvl_fam);
    let cast_t = top_tier(cast_fam);

    let req = SolveRequest {
        item_class: Some("Wand".to_owned()),
        allowed_base_keys: Vec::new(),
        allowed_base_ids: vec![wand_base.base_id],
        ilvl: 81,
        required: vec![
            SolveModReqInput {
                mod_group: spell_fam.mod_group,
                min_tier: spell_t,
                max_tier: spell_t.saturating_add(1),
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: plus_lvl_fam.mod_group,
                min_tier: lvl_t,
                max_tier: lvl_t.saturating_add(1),
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_fam.mod_group,
                min_tier: cast_t,
                max_tier: cast_t.saturating_add(1),
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ],
        groups: Vec::new(),
        current_item: None,
        entry_offers: vec![CustomEntryOfferInput {
            id: "frac_plus_lvl_wand".to_owned(),
            name_en: format!("Fractured {}", plus_lvl_fam.label_en),
            name_ru: format!("Раскол {}", plus_lvl_fam.label_ru),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            base_name: Some(wand_base.name_en.clone()),
            ilvl: Some(81),
            affixes: vec![CurrentAffixInput {
                mod_group: plus_lvl_fam.mod_group,
                tier: lvl_t,
                roll_class: 0,
                provenance: Provenance::Fractured,
                rolled_value: None,
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(plus_lvl_fam.slot),
            }],
            price_ex: 600.0,
            repeatable: true,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            corrupted: false,
            mirrored: false,
        }],
        budget: Some(50.0),
        budget_unit: "div".to_owned(),
        trade_time_penalty: 0.0,
        sensitivity_pct: 0.0,
        salvage_good_miss_ex: 0.0,
        white_base_price_ex: Some(15.0),
        allow_homogenising: false,
        allow_whittling: true,
        allow_fracturing: false,
        allow_desecration: true,
        allow_essences: true,
        allow_alloys: true,
        rule_profile: RuleProfile::Patch05,
        allow_hinekora_lock: false,
        allow_catalysing: false,
        starting_quality: 0,
        starting_catalyst: None,
        allow_legacy_omens: false,
        allow_astrids_creativity: true,
        allow_putrefaction: false,
        allow_sanctification: false,
        allow_vaal: false,
        keep_base: false,
        auto_ilvl: false,
        auto_base: false,
        check_trade_bases: false,
        use_neural_guide: true,
        safety_mode: poe2_solver::CraftSafetyMode::Economic,
        allow_forgemark_whittling: false,
        mc_rollouts: 200,
        max_states: 2_500,
    };

    let (pool, mut cfg_on) = match build_solve_inputs_for_base(
        &req,
        wand_base.base_id,
        &catalog,
        &weights,
        &prices,
        &dto,
    ) {
        Ok(v) => v,
        Err(e) => panic!("build_solve_inputs_for_base failed: {e}"),
    };
    cfg_on.max_states = 2_500;
    cfg_on.max_outcomes = 4_000_000;
    // Compare the same state and outcome budgets regardless of competing build activity.
    cfg_on.max_build_ms = 0;
    cfg_on.mc_rollouts = 200;
    cfg_on.use_neural_guide = true;

    let mut cfg_off = cfg_on.clone();
    cfg_off.use_neural_guide = false;

    let t_off = Instant::now();
    let rep_off = match solve_wand_craft(&pool, &cfg_off) {
        Ok(r) => r,
        Err(e) => panic!("live Steam Wand solve (no-net) failed: {e}"),
    };
    let ms_off = t_off.elapsed().as_millis();

    let t_on = Instant::now();
    let rep_on = match solve_wand_craft(&pool, &cfg_on) {
        Ok(r) => r,
        Err(e) => panic!("live Steam Wand solve (CraftNet v2) failed: {e}"),
    };
    let ms_on = t_on.elapsed().as_millis();

    let Some(s_off) = rep_off.strategies.first() else {
        panic!("no-net report missing primary strategy");
    };
    let Some(s_on) = rep_on.strategies.first() else {
        panic!("CraftNet v2 report missing primary strategy");
    };

    let route_off: Vec<&str> = s_off
        .plan_steps
        .iter()
        .take(6)
        .map(|step| step.action_id.as_str())
        .collect();
    let route_summary: Vec<&str> = s_on
        .plan_steps
        .iter()
        .take(6)
        .map(|step| step.action_id.as_str())
        .collect();
    println!(
        "[meta_craft_audit] Live Steam 0.5.5 Wand ({}) A/B:\n  \
         no-net     : cost={:.1}ex states={} ms={} trunc={} route={:?}\n  \
         CraftNet v2: cost={:.1}ex states={} ms={} trunc={} scored={} reranks={} route={:?}",
        wand_base.name_en,
        s_off.expected_cost,
        rep_off.explored_states,
        ms_off,
        rep_off.truncated,
        route_off,
        s_on.expected_cost,
        rep_on.explored_states,
        ms_on,
        rep_on.truncated,
        rep_on.neural_stats.states_scored,
        rep_on.neural_stats.fringe_reranks,
        route_summary
    );

    assert!(s_off.expected_cost.is_finite() && s_off.expected_cost > 0.0);
    assert!(s_on.expected_cost.is_finite() && s_on.expected_cost > 0.0);
    assert!(
        !s_on.plan_steps.is_empty(),
        "CraftNet v2 plan must be non-empty"
    );
    assert!(
        rep_on.neural_stats.states_scored > 0,
        "CraftNet v2 must actively score states during live Steam search"
    );
    assert!(
        s_on.expected_cost <= s_off.expected_cost * 1.05,
        "CraftNet v2 cost ({:.1}ex) regressed >5% vs no-net ({:.1}ex)",
        s_on.expected_cost,
        s_off.expected_cost
    );
}

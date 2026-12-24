#![forbid(unsafe_code)]

use std::path::Path;
use std::time::Instant;

use poe2_app::catalog_bridge::{
    CurrentAffixInput, CurrentItemInput, SolveGroupReqInput, SolveModReqInput, SolveRequest,
    WandCatalogDto, build_item_catalog_dto, build_solve_inputs_for_base_at_ilvl,
    build_wand_catalog_dto, select_optimal_base_and_ilvl,
};
use poe2_app::simulator::{SimStrategyRequest, run_strategy_simulation_cached};
use poe2_core::{AffixSlot, AffixSpecial, Provenance, Rarity, RuleProfile};
use poe2_data::{
    BaseItemRecord, CatalogStore, ModRecord, ModStatBound, SpawnWeightRule,
    build_fallback_wand_catalog,
};
use poe2_market::default_fallback_prices;
use poe2_solver::{CraftCurrency, StrategyKind, solve_wand_craft_with_policies};

fn keep_base_goal(dto: &WandCatalogDto) -> Result<SolveRequest, serde_json::Error> {
    let requirement = |first: &str, last: &str| {
        let Some((mod_group, min_tier, max_tier)) = dto.families.iter().find_map(|family| {
            let tier = |id: &str| family.tiers.iter().find(|t| t.mod_id == id).map(|t| t.tier);
            Some((family.mod_group, tier(first)?, tier(last)?))
        }) else {
            panic!("missing wand tier range {first}..={last}");
        };
        SolveModReqInput {
            mod_group,
            min_tier,
            max_tier,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }
    };
    let exact = |id: &str| requirement(id, id);
    let mut request: SolveRequest = serde_json::from_str("{}")?;
    request.item_class = Some("Wand".to_owned());
    request.ilvl = 23;
    request.required = vec![
        exact("GlobalChaosSpellGemsLevelWeaponPrefix4"),
        requirement("MoreSpellDamageOnWeapon8", "MoreSpellDamageOnWeapon7"),
        exact("IncreasedCastSpeed7"),
        exact("AbyssModWandAmanamuSuffixSpellAreaOfEffect"),
        exact("WitherEffect2"),
    ];
    request.groups = vec![SolveGroupReqInput {
        required_count: 1,
        requirements: vec![
            exact("AlloySpellLevelManaHybrid1"),
            requirement(
                "MoreSpellDamageAndManaOnWeapon7",
                "MoreSpellDamageAndManaOnWeapon6",
            ),
        ],
    }];
    request.rule_profile = RuleProfile::Patch10;
    request.keep_base = true;
    request.auto_base = true;
    request.auto_ilvl = true;
    request.check_trade_bases = false;
    request.allow_whittling = true;
    request.allow_desecration = true;
    request.allow_fracturing = true;
    request.allow_hinekora_lock = true;
    request.allow_astrids_creativity = true;
    request.allow_putrefaction = true;
    request.allow_sanctification = true;
    request.use_neural_guide = true;
    request.max_states = 32_000;
    request.mc_rollouts = 0;
    request.sensitivity_pct = 0.2;

    Ok(request)
}

#[tokio::test]
#[ignore = "requires the Steam catalog and public weight feeds"]
async fn wand_weights_live() -> Result<(), Box<dyn std::error::Error>> {
    let db = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release/data/poe2-craft.db");
    let mut store = CatalogStore::open_db_file_readonly(&db)?;
    let (_, catalog) = store.load_active_catalog()?.ok_or("no active catalog")?;
    let client = poe2_market::EconomyClient::new()?;
    let json = client
        .fetch_public_text(poe2_data::CRAFT_OF_EXILE_POE2_URL)
        .await?;
    let coe = poe2_data::parse_craft_of_exile_weights(&json, &catalog)?;
    let html = client
        .fetch_public_text("https://poe2db.tw/us/Wands")
        .await?;
    let db = poe2_data::parse_poe2db_mods_view_weights(&html, &catalog, "wand");
    let wands = coe.iter().filter(|e| e.base_tag == "wand").count();
    eprintln!(
        "Craft of Exile: {} total, {wands} wand. PoE2DB: {} wand",
        coe.len(),
        db.len()
    );
    assert!(wands > 0 && !db.is_empty());
    let merged = poe2_data::build_merged_community_weight_overlay(coe, db, "live", "1.0");
    merged.validate()?;
    assert!(merged.entries.iter().any(|e| e.base_tag == "wand"));
    Ok(())
}

#[test]
#[ignore = "requires the Steam 1.0 catalog and a full automatic base/ilvl search"]
fn keep_base_wand() -> Result<(), Box<dyn std::error::Error>> {
    let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release/data");
    let mut store = CatalogStore::open_db_file_readonly(&data.join("poe2-craft.db"))?;
    let (_, catalog) = store.load_active_catalog()?.ok_or("no active catalog")?;
    let weights = store.load_weights(None)?;
    let league = "Conquerors of Wraeclast";
    let prices = match store.get_market_cache(league, "economy_prices")? {
        Some(cache) => serde_json::from_str(&cache.payload_json)?,
        None => default_fallback_prices(league),
    };
    let dto = build_wand_catalog_dto(&catalog, &weights, &prices, &data);
    let request = keep_base_goal(&dto)?;
    let started = Instant::now();
    let best = select_optimal_base_and_ilvl(&request, &catalog, &weights, &prices, &dto)?;
    eprintln!(
        "base={} ilvl={} candidates={} prices={:?} selection={:?}",
        best.chosen_base_name_en,
        best.auto_ilvl_chosen,
        best.evaluated_ilvl_points,
        prices.source,
        started.elapsed()
    );
    let (pool, config) = build_solve_inputs_for_base_at_ilvl(
        &request,
        best.chosen_base_id,
        Some(best.auto_ilvl_chosen),
        &catalog,
        &weights,
        &prices,
        &dto,
    )?;
    assert!(pool.keep_base);
    let solved = solve_wand_craft_with_policies(&pool, &config, None)?;
    let report = &solved.report;
    assert!(report.recovery_route && !report.certified_optimal);
    assert!(best.auto_ilvl_chosen >= 80);
    let cheapest = report
        .strategies
        .iter()
        .find(|s| s.kind == StrategyKind::Cheapest)
        .ok_or("missing Cheapest strategy")?;
    let policy = &solved.policies[&StrategyKind::Cheapest];
    let monetary = policy.monetary_values[solved.built.graph.start_state as usize];
    let bases: f64 = cheapest
        .breakdown
        .iter()
        .filter(|c| matches!(c.currency, CraftCurrency::EntryBase(_)))
        .map(|c| c.expected_qty)
        .sum();
    eprintln!(
        "states={} actions={} truncated={} cost={monetary:.2} Ex steps={:.2} bases={bases} solve_ms={}",
        report.explored_states,
        report.evaluated_actions,
        report.truncated,
        cheapest.expected_steps,
        report.solve_ms
    );
    assert!(monetary.is_finite() && monetary > 0.0);
    assert!((monetary - cheapest.expected_cost).abs() <= 1e-6 * monetary);
    assert!(cheapest.expected_steps.is_finite() && cheapest.expected_steps > 0.0);
    assert!((bases - 1.0).abs() < 1e-8);
    let mc = cheapest.monte_carlo;
    let sampling = mc.sampling.ok_or("missing adaptive statistics")?;
    eprintln!("completed={} sampling={sampling:?}", mc.rollouts_completed);
    assert_eq!(sampling.status, poe2_solver::SamplingStatus::Converged);
    assert_eq!(mc.rollouts_hit_step_limit, 0);
    assert!(sampling.mean_error_pct.is_some_and(|e| e <= 3.0));
    assert!(policy.policy.iter().all(|&action| !matches!(
        solved.built.action_id(action as usize),
        Some("restart" | "sell_and_restart")
    )));
    let replay: SimStrategyRequest = serde_json::from_value(serde_json::json!({
        "solve_request": request, "seed": "42", "keep_base": true
    }))?;
    let trace = run_strategy_simulation_cached(
        &replay,
        &request,
        "Wand",
        best.chosen_base_id,
        best.auto_ilvl_chosen,
        &solved.built,
        &pool,
        &config,
        policy,
        &catalog,
        &weights,
        &prices,
        &data,
    )?
    .single_trace
    .ok_or("missing trace")?;
    assert!(trace.goal_achieved);
    assert_eq!(trace.prior_reset_attempts, 0);
    assert_eq!(trace.final_affix_lines.len(), 6);
    Ok(())
}

#[test]
#[allow(clippy::too_many_lines)]
fn keep_base_focus_4_plus_1_uses_continue_current_without_restarts()
-> Result<(), Box<dyn std::error::Error>> {
    let mut catalog = build_fallback_wand_catalog();
    catalog.base_items.push(BaseItemRecord {
        id: "Metadata/Items/Armours/Shields/FocusPeacock".to_owned(),
        item_class_id: "Focus".to_owned(),
        name_en: "Peacock Focus".to_owned(),
        name_ru: Some("Павлиний фокус".to_owned()),
        inherits_from: "Metadata/Items/Armours/Shields/AbstractFocus".to_owned(),
        drop_level: 35,
        mod_domain: 1,
        tags: vec![
            "focus".to_owned(),
            "armour".to_owned(),
            "default".to_owned(),
        ],
        dds_icon: None,
        implicit_mods_en: Vec::new(),
        implicit_mods_ru: Vec::new(),
    });
    let focus_spawn = |w: i32| {
        vec![
            SpawnWeightRule {
                tag_id: "focus".to_owned(),
                weight: w,
            },
            SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            },
        ]
    };
    let mk_focus_mod = |id: &str,
                        gen_type: i32,
                        level: i32,
                        fam: &str,
                        stat_id: &str,
                        min: i32,
                        max: i32,
                        weight: i32| ModRecord {
        id: id.to_owned(),
        name_en: id.to_owned(),
        name_ru: None,
        domain: 1,
        generation_type: gen_type,
        level,
        spawn_level_override: 0,
        families: vec![fam.to_owned()],
        tags: vec!["caster".to_owned()],
        stats: vec![ModStatBound {
            stat_id: stat_id.to_owned(),
            min,
            max,
        }],
        spawn_weights: focus_spawn(weight),
        is_essence_only: false,
    };

    // 4 existing mods on the ilvl 38 Peacock Focus (2 Prefixes + 2 Suffixes).
    catalog.mods.push(mk_focus_mod(
        "FocusSpellDamage3",
        1,
        28,
        "FocusSpellDamage",
        "spell_damage_+%",
        40,
        54,
        1000,
    ));
    catalog.mods.push(mk_focus_mod(
        "FocusEnergyShieldPercent3",
        1,
        30,
        "FocusEnergyShieldPercent",
        "local_energy_shield_+%",
        45,
        64,
        1000,
    ));
    catalog.mods.push(mk_focus_mod(
        "FocusCastSpeed3",
        2,
        24,
        "FocusCastSpeed",
        "base_cast_speed_+%",
        14,
        17,
        1000,
    ));
    catalog.mods.push(mk_focus_mod(
        "FocusSpellCritChance3",
        2,
        26,
        "FocusSpellCritChance",
        "spell_critical_strike_chance_+%",
        35,
        49,
        1000,
    ));
    // 5th required goal mod: +1 to Level of all Spell Skills (Suffix, ilvl 33 <= 38).
    catalog.mods.push(mk_focus_mod(
        "FocusAllSpellSkillsLevel1",
        2,
        33,
        "FocusAllSpellSkillsLevel",
        "spell_skill_gem_level_+",
        1,
        1,
        400,
    ));
    // Filler Prefix + Suffix mods so the crafting pool has misses.
    catalog.mods.push(mk_focus_mod(
        "FocusFlatMana2",
        1,
        18,
        "FocusFlatMana",
        "base_maximum_mana",
        30,
        45,
        1000,
    ));
    catalog.mods.push(mk_focus_mod(
        "FocusFireRes2",
        2,
        18,
        "FocusFireRes",
        "base_fire_damage_resistance_%",
        18,
        25,
        1000,
    ));

    let prices = default_fallback_prices("Standard");
    let dto = build_item_catalog_dto("Focus", &catalog, &[], &prices, Path::new("."));
    let peacock = dto
        .bases
        .iter()
        .find(|b| b.name_en == "Peacock Focus")
        .ok_or("missing Peacock Focus base")?;

    let find_mod = |mod_id: &str| {
        dto.families
            .iter()
            .find_map(|f| {
                f.tiers
                    .iter()
                    .find(|t| t.mod_id == mod_id)
                    .map(|t| (f.mod_group, t.tier, f.slot))
            })
            .unwrap_or_else(|| panic!("missing Focus mod {mod_id}"))
    };
    let existing_ids = [
        "FocusSpellDamage3",
        "FocusEnergyShieldPercent3",
        "FocusCastSpeed3",
        "FocusSpellCritChance3",
    ];
    let plus_spell = find_mod("FocusAllSpellSkillsLevel1");

    let mut required = Vec::new();
    let mut current_affixes = Vec::new();
    for id in existing_ids {
        let (mg, tier, slot) = find_mod(id);
        required.push(SolveModReqInput {
            mod_group: mg,
            min_tier: tier,
            max_tier: tier,
            min_roll_value: None,
            allow_essence_equivalents: false,
        });
        current_affixes.push(CurrentAffixInput {
            mod_group: mg,
            tier,
            roll_class: 0,
            provenance: Provenance::Normal,
            rolled_value: None,
            is_crafted: false,
            special: AffixSpecial::None,
            slot: Some(slot),
        });
    }
    required.push(SolveModReqInput {
        mod_group: plus_spell.0,
        min_tier: plus_spell.1,
        max_tier: plus_spell.1,
        min_roll_value: None,
        allow_essence_equivalents: false,
    });
    assert_eq!(plus_spell.2, AffixSlot::Suffix);

    let mut request: SolveRequest = serde_json::from_str("{}")?;
    request.item_class = Some("Focus".to_owned());
    request.allowed_base_ids = vec![peacock.base_id];
    request.ilvl = 38;
    request.required = required;
    request.current_item = Some(CurrentItemInput {
        rarity: Rarity::Rare,
        base_id: Some(peacock.base_id),
        ilvl: Some(38),
        affixes: current_affixes,
        corrupted: false,
        mirrored: false,
        astrid_socketed: false,
        has_open_augment_socket: false,
        can_add_augment_socket: false,
        augment_socket_slots: None,
        quality: 0,
        catalyst_type: None,
        lock_seed: None,
    });
    request.rule_profile = RuleProfile::Patch10;
    request.keep_base = true;
    request.auto_base = false;
    request.auto_ilvl = false;
    request.check_trade_bases = false;
    request.allow_whittling = true;
    request.allow_desecration = true;
    request.allow_fracturing = false;
    request.allow_hinekora_lock = false;
    request.max_states = 16_000;
    request.mc_rollouts = 0;

    let (pool, config) = build_solve_inputs_for_base_at_ilvl(
        &request,
        peacock.base_id,
        Some(38),
        &catalog,
        &[],
        &prices,
        &dto,
    )?;
    assert!(pool.keep_base, "keep_base must propagate to CraftPool");

    let solved = solve_wand_craft_with_policies(&pool, &config, None)?;
    let cheapest = solved
        .report
        .strategies
        .iter()
        .find(|s| s.kind == StrategyKind::Cheapest)
        .ok_or("missing Cheapest strategy")?;
    let policy = &solved.policies[&StrategyKind::Cheapest];

    let start_action = policy.policy[solved.built.graph.start_state as usize];
    assert_eq!(
        solved.built.action_id(start_action as usize),
        Some("continue_current"),
        "keep_base=true with current_item must start with continue_current"
    );
    assert!(
        cheapest.expected_cost.is_finite() && cheapest.expected_cost > 0.0,
        "goal must be reachable with finite positive cost, got {}",
        cheapest.expected_cost
    );
    assert!(
        cheapest.expected_steps.is_finite() && cheapest.expected_steps > 0.0,
        "goal must be reachable with finite steps, got {}",
        cheapest.expected_steps
    );
    let bought_bases: f64 = cheapest
        .breakdown
        .iter()
        .filter(|c| matches!(c.currency, CraftCurrency::EntryBase(_)))
        .map(|c| c.expected_qty)
        .sum();
    assert!(
        bought_bases.abs() < 1e-9,
        "keep_base=true on existing Focus must buy 0 market bases, got {bought_bases}"
    );
    assert!(
        policy.policy.iter().all(|&action| !matches!(
            solved.built.action_id(action as usize),
            Some("restart" | "sell_and_restart" | "enter_market")
        )),
        "keep_base=true policy must never use restart, sell_and_restart, or enter_market"
    );
    Ok(())
}

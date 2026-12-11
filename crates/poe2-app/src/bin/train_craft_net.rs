#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use poe2_app::catalog_bridge::{
    CurrentAffixInput, CustomEntryOfferInput, SolveGroupReqInput, SolveModReqInput, SolveRequest,
    WandBaseDto, WandCatalogDto, WandModFamilyDto, build_item_catalog_dto,
    build_solve_inputs_for_base, item_class_supports_astrid,
};
use poe2_core::{AffixSlot, AffixSpecial, Provenance, Rarity, RuleProfile};
use poe2_data::{CatalogData, CatalogStore, WeightEntry};
use poe2_market::{MarketPrices, default_fallback_prices};
use poe2_solver::{
    CraftNet, CraftPool, CraftSolveConfig, SolverScratch, TrainConfig, TrainingSample,
    build_wand_craft_graph, extract_training_samples, solve_ssp, train_adamw,
};
use rayon::prelude::*;

struct CliArgs {
    db_path: PathBuf,
    out_path: Option<PathBuf>,
    threads: usize,
    epochs: usize,
    batch_size: usize,
    max_states: usize,
    max_samples_per_problem: usize,
    bench_states: usize,
    quick: bool,
}

impl Default for CliArgs {
    fn default() -> Self {
        Self {
            db_path: PathBuf::from("target/release/data/poe2-craft.db"),
            out_path: None,
            threads: 12,
            epochs: 80,
            batch_size: 256,
            max_states: 4_000,
            max_samples_per_problem: 500,
            bench_states: 4_000,
            quick: false,
        }
    }
}

fn parse_args() -> Result<CliArgs, String> {
    let mut cfg = CliArgs::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => {
                let val = args.next().ok_or("--db requires a path")?;
                cfg.db_path = PathBuf::from(val);
            }
            "--out" => {
                let val = args.next().ok_or("--out requires a path")?;
                cfg.out_path = Some(PathBuf::from(val));
            }
            "--threads" => {
                let val = args.next().ok_or("--threads requires an integer")?;
                cfg.threads = val
                    .parse::<usize>()
                    .map_err(|e| format!("--threads: {e}"))?;
            }
            "--epochs" => {
                let val = args.next().ok_or("--epochs requires an integer")?;
                cfg.epochs = val.parse::<usize>().map_err(|e| format!("--epochs: {e}"))?;
            }
            "--batch-size" => {
                let val = args.next().ok_or("--batch-size requires an integer")?;
                cfg.batch_size = val
                    .parse::<usize>()
                    .map_err(|e| format!("--batch-size: {e}"))?;
            }
            "--max-states" => {
                let val = args.next().ok_or("--max-states requires an integer")?;
                cfg.max_states = val
                    .parse::<usize>()
                    .map_err(|e| format!("--max-states: {e}"))?;
            }
            "--max-samples-per-problem" => {
                let val = args
                    .next()
                    .ok_or("--max-samples-per-problem requires an integer")?;
                cfg.max_samples_per_problem = val
                    .parse::<usize>()
                    .map_err(|e| format!("--max-samples-per-problem: {e}"))?;
            }
            "--bench-states" => {
                let val = args.next().ok_or("--bench-states requires an integer")?;
                cfg.bench_states = val
                    .parse::<usize>()
                    .map_err(|e| format!("--bench-states: {e}"))?;
            }
            "--quick" => {
                cfg.quick = true;
            }
            "--help" | "-h" => {
                return Err(
                    "Usage: train_craft_net [--db <path>] [--out <path>] [--threads 12] [--epochs 80] [--batch-size 256] [--max-states 4000] [--max-samples-per-problem 500] [--bench-states 4000] [--quick]"
                        .to_owned(),
                );
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    if cfg.quick {
        cfg.epochs = cfg.epochs.min(20);
        cfg.max_states = cfg.max_states.min(2_500);
        cfg.max_samples_per_problem = cfg.max_samples_per_problem.min(200);
        cfg.bench_states = cfg.bench_states.min(2_000);
    }
    cfg.threads = cfg.threads.clamp(1, 64);
    Ok(cfg)
}

#[derive(Copy, Clone, Debug)]
enum EconomyRegime {
    LeagueStart,
    MidLeague,
    StandardInflated,
    CheapOmens,
    ExpensiveBase,
}

impl EconomyRegime {
    const ALL: [Self; 5] = [
        Self::LeagueStart,
        Self::MidLeague,
        Self::StandardInflated,
        Self::CheapOmens,
        Self::ExpensiveBase,
    ];

    const fn label(self) -> &'static str {
        match self {
            Self::LeagueStart => "league_start",
            Self::MidLeague => "mid_league",
            Self::StandardInflated => "std_inflated",
            Self::CheapOmens => "cheap_omens",
            Self::ExpensiveBase => "expensive_base",
        }
    }

    const fn white_base_mult(self) -> f64 {
        match self {
            Self::LeagueStart => 0.6,
            Self::MidLeague | Self::CheapOmens => 1.0,
            Self::StandardInflated => 2.2,
            Self::ExpensiveBase => 4.5,
        }
    }

    fn apply(self, base: &MarketPrices) -> MarketPrices {
        let mut p = base.clone();
        let (div_scale, omen_scale, rare_orb_scale) = match self {
            Self::LeagueStart => (0.55, 0.70, 0.75),
            Self::MidLeague => (1.00, 1.00, 1.00),
            Self::StandardInflated => (2.90, 2.20, 2.50),
            Self::CheapOmens => (1.00, 0.35, 0.90),
            Self::ExpensiveBase => (1.15, 0.85, 1.00),
        };
        p.divine_to_exalted = (base.divine_to_exalted * div_scale).max(20.0);
        for entry in p.items.values_mut() {
            let id_low = entry.id.to_ascii_lowercase();
            let mult = if id_low.contains("omen") {
                omen_scale
            } else if id_low.contains("divine")
                || id_low.contains("fractur")
                || id_low.contains("hinekora")
                || id_low.contains("ancient")
                || id_low.contains("astrid")
            {
                rare_orb_scale
            } else if id_low.contains("perfect") || id_low.contains("greater") {
                f64::midpoint(1.0, rare_orb_scale)
            } else {
                1.0
            };
            entry.exalted_value = (entry.exalted_value * mult).max(0.01);
            entry.divine_value = entry.exalted_value / p.divine_to_exalted;
        }
        p
    }
}

struct CraftProblem {
    name: String,
    item_class: String,
    pool: CraftPool,
    config: CraftSolveConfig,
}

fn fnv1a64(data: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &b in data {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn family_compatible_at_ilvl(fam: &WandModFamilyDto, base_id: u16, ilvl: u8) -> Option<(u8, u8)> {
    if !fam.compatible_base_ids.is_empty() && !fam.compatible_base_ids.contains(&base_id) {
        return None;
    }
    let mut best_tier = u8::MAX;
    let mut second_tier = u8::MAX;
    for t in &fam.tiers {
        if t.weight <= 0.0 || t.ilvl_req > ilvl {
            continue;
        }
        if !t.compatible_base_ids.is_empty() && !t.compatible_base_ids.contains(&base_id) {
            continue;
        }
        if t.tier < best_tier {
            second_tier = best_tier;
            best_tier = t.tier;
        } else if t.tier < second_tier {
            second_tier = t.tier;
        }
    }
    if best_tier == u8::MAX {
        return None;
    }
    let max_tier = if second_tier == u8::MAX {
        best_tier
    } else {
        second_tier
    };
    Some((best_tier, max_tier))
}

fn conflicts_with_selected(fam: &WandModFamilyDto, used_excl: &HashSet<u16>) -> bool {
    if fam.exclusion_groups.is_empty() {
        used_excl.contains(&fam.mod_group)
    } else {
        fam.exclusion_groups.iter().any(|g| used_excl.contains(g))
    }
}

fn record_exclusions(fam: &WandModFamilyDto, used_excl: &mut HashSet<u16>) {
    if fam.exclusion_groups.is_empty() {
        used_excl.insert(fam.mod_group);
    } else {
        for &g in &fam.exclusion_groups {
            used_excl.insert(g);
        }
    }
}

fn select_non_conflicting<'a>(
    fams: &[&'a WandModFamilyDto],
    base_id: u16,
    ilvl: u8,
    start_offset: usize,
    count: usize,
    used_excl: &mut HashSet<u16>,
) -> Vec<(&'a WandModFamilyDto, u8, u8)> {
    let mut chosen = Vec::with_capacity(count);
    if fams.is_empty() || count == 0 {
        return chosen;
    }
    let len = fams.len();
    for step in 0..len {
        if chosen.len() >= count {
            break;
        }
        let fam = fams[(start_offset + step) % len];
        if conflicts_with_selected(fam, used_excl) {
            continue;
        }
        if let Some((min_t, max_t)) = family_compatible_at_ilvl(fam, base_id, ilvl) {
            record_exclusions(fam, used_excl);
            chosen.push((fam, min_t, max_t));
        }
    }
    chosen
}

fn base_req(item_class: &str, ilvl: u8, max_states: usize, regime: EconomyRegime) -> SolveRequest {
    SolveRequest {
        item_class: Some(item_class.to_owned()),
        allowed_base_keys: Vec::new(),
        allowed_base_ids: Vec::new(),
        ilvl,
        required: Vec::new(),
        groups: Vec::new(),
        current_item: None,
        entry_offers: Vec::new(),
        budget: 25.0,
        budget_unit: "div".to_owned(),
        trade_time_penalty: 0.0,
        sensitivity_pct: 0.0,
        salvage_good_miss_ex: 0.0,
        white_base_price_ex: Some((10.0 * regime.white_base_mult()).max(1.0)),
        allow_homogenising: false,
        allow_whittling: false,
        allow_fracturing: false,
        allow_desecration: false,
        rule_profile: RuleProfile::Patch05,
        allow_hinekora_lock: false,
        allow_catalysing: item_class == "Ring" || item_class == "Amulet",
        allow_legacy_omens: false,
        allow_astrids_creativity: false,
        allow_putrefaction: false,
        allow_sanctification: false,
        allow_vaal: false,
        keep_base: false,
        auto_ilvl: false,
        auto_base: false,
        check_trade_bases: false,
        use_neural_guide: true,
        mc_rollouts: 500,
        max_states,
    }
}

fn pick_class_bases<'a>(
    dto: &'a WandCatalogDto,
    preferred_names: &[&str],
    limit: usize,
) -> Vec<&'a WandBaseDto> {
    let mut picked: Vec<&'a WandBaseDto> = Vec::new();
    let mut seen = HashSet::new();
    for pref in preferred_names {
        let pref_low = pref.to_ascii_lowercase();
        if let Some(b) = dto
            .bases
            .iter()
            .find(|b| b.name_en.to_ascii_lowercase().contains(&pref_low))
            && seen.insert(b.base_id)
        {
            picked.push(b);
        }
    }
    for b in &dto.bases {
        if picked.len() >= limit {
            break;
        }
        if seen.insert(b.base_id) {
            picked.push(b);
        }
    }
    picked
}

#[allow(clippy::too_many_lines)]
fn build_problem_suite(
    catalog: &CatalogData,
    weights: &[WeightEntry],
    base_prices: &MarketPrices,
    data_dir: &Path,
    max_states: usize,
    quick: bool,
) -> Vec<CraftProblem> {
    let class_specs: &[(&str, &[&str], usize)] = if quick {
        &[
            ("Wand", &["Withered", "Galvanic", "Attuned"], 3),
            ("Bow", &["Dualstring", "Warmonger"], 1),
            ("Focus", &["Tasalio", "Crystal"], 1),
            ("Ring", &["Breach", "Amethyst"], 1),
            ("Body Armour", &["Vile", "Expert"], 1),
        ]
    } else {
        &[
            (
                "Wand",
                &["Withered", "Galvanic", "Siphoning", "Attuned", "Bone"],
                5,
            ),
            ("Bow", &["Dualstring", "Warmonger", "Gemini"], 2),
            ("Staff", &["Chiming", "Gelid", "Voltaic"], 2),
            ("Focus", &["Tasalio", "Crystal", "Antlered"], 2),
            ("Sceptre", &["Rattling", "Omen", "Stoic"], 2),
            ("Ring", &["Breach", "Amethyst", "Prismatic"], 2),
            ("Amulet", &["Solar", "Stellar", "Gold"], 2),
            ("Body Armour", &["Vile", "Sleek", "Expert"], 2),
            ("Helmet", &["Kamasan", "Expert"], 1),
            ("Boots", &["Expert", "Sekhema"], 1),
        ]
    };

    let regimes: &[EconomyRegime] = if quick {
        &[EconomyRegime::MidLeague, EconomyRegime::CheapOmens]
    } else {
        &EconomyRegime::ALL
    };

    let mut problems = Vec::new();

    for &(class_id, pref_bases, base_limit) in class_specs {
        let dto_ref = build_item_catalog_dto(class_id, catalog, weights, base_prices, data_dir);
        if dto_ref.bases.is_empty() || dto_ref.families.is_empty() {
            continue;
        }
        let bases = pick_class_bases(&dto_ref, pref_bases, base_limit);
        let prefixes: Vec<&WandModFamilyDto> = dto_ref
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Prefix && !f.is_desecrated)
            .collect();
        let suffixes: Vec<&WandModFamilyDto> = dto_ref
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Suffix && !f.is_desecrated)
            .collect();
        let desec_fams: Vec<&WandModFamilyDto> = dto_ref
            .families
            .iter()
            .filter(|f| f.is_desecrated)
            .collect();

        if prefixes.len() < 2 || suffixes.len() < 2 {
            continue;
        }

        for (b_idx, base) in bases.iter().enumerate() {
            let ilvl_choices: &[u8] = if class_id == "Wand" {
                &[81, 82, 78]
            } else {
                &[82, 80]
            };

            // 8 distinct crafting archetypes per (base, regime) covering all PoE 2 0.5 mechanics!
            for (r_idx, &regime) in regimes.iter().enumerate() {
                let prices = regime.apply(base_prices);
                let dto = build_item_catalog_dto(class_id, catalog, weights, &prices, data_dir);
                let ilvl = ilvl_choices[(b_idx + r_idx) % ilvl_choices.len()];
                let p_off = (b_idx * 3 + r_idx * 2) % prefixes.len();
                let s_off = (b_idx * 5 + r_idx * 3) % suffixes.len();

                let mut push_if_valid = |label: String, req: SolveRequest| {
                    if let Ok((pool, mut config)) = build_solve_inputs_for_base(
                        &req,
                        base.base_id,
                        catalog,
                        weights,
                        &prices,
                        &dto,
                    ) {
                        config.max_states = max_states;
                        config.max_outcomes = 6_000_000;
                        config.max_build_ms = 20_000;
                        config.use_neural_guide = false;
                        problems.push(CraftProblem {
                            name: label,
                            item_class: class_id.to_owned(),
                            pool,
                            config,
                        });
                    }
                };

                // Archetype 1: Classic 2-mod (1P + 1S)
                {
                    let mut excl = HashSet::new();
                    let ps =
                        select_non_conflicting(&prefixes, base.base_id, ilvl, p_off, 1, &mut excl);
                    let ss =
                        select_non_conflicting(&suffixes, base.base_id, ilvl, s_off, 1, &mut excl);
                    if ps.len() == 1 && ss.len() == 1 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.required = vec![
                            SolveModReqInput {
                                mod_group: ps[0].0.mod_group,
                                min_tier: ps[0].1,
                                max_tier: ps[0].2,
                                min_roll_value: None,
                            },
                            SolveModReqInput {
                                mod_group: ss[0].0.mod_group,
                                min_tier: ss[0].1,
                                max_tier: ss[0].2,
                                min_roll_value: None,
                            },
                        ];
                        push_if_valid(
                            format!("{class_id}/{}/2mod_1p1s/{}", base.name_en, regime.label()),
                            req,
                        );
                    }
                }

                // Archetype 2: 2-mod (1P + 1S) with Fracturing enabled (exact Fracturing Orb route)
                {
                    let mut excl = HashSet::new();
                    let ps = select_non_conflicting(
                        &prefixes,
                        base.base_id,
                        ilvl,
                        p_off + 1,
                        1,
                        &mut excl,
                    );
                    let ss = select_non_conflicting(
                        &suffixes,
                        base.base_id,
                        ilvl,
                        s_off + 1,
                        1,
                        &mut excl,
                    );
                    if ps.len() == 1 && ss.len() == 1 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.allow_fracturing = true;
                        req.required = vec![
                            SolveModReqInput {
                                mod_group: ps[0].0.mod_group,
                                min_tier: ps[0].1,
                                max_tier: ps[0].2,
                                min_roll_value: None,
                            },
                            SolveModReqInput {
                                mod_group: ss[0].0.mod_group,
                                min_tier: ss[0].1,
                                max_tier: ss[0].2,
                                min_roll_value: None,
                            },
                        ];
                        req.entry_offers.push(CustomEntryOfferInput {
                            id: "frac_p0".to_owned(),
                            name_en: format!("Fractured {}", ps[0].0.label_en),
                            name_ru: format!("Раскол {}", ps[0].0.label_ru),
                            kind: poe2_solver::EntryBaseKind::PartialBase,
                            rarity: Rarity::Rare,
                            base_name: Some(base.name_en.clone()),
                            ilvl: Some(ilvl),
                            affixes: vec![CurrentAffixInput {
                                mod_group: ps[0].0.mod_group,
                                tier: ps[0].1,
                                roll_class: 0,
                                provenance: Provenance::Fractured,
                                rolled_value: None,
                                is_crafted: false,
                                special: AffixSpecial::None,
                                slot: Some(AffixSlot::Prefix),
                            }],
                            price_ex: 180.0 * regime.white_base_mult(),
                            repeatable: true,
                            astrid_socketed: false,
                            has_open_augment_socket: false,
                            can_add_augment_socket: true,
                            corrupted: false,
                            mirrored: false,
                        });
                        push_if_valid(
                            format!("{class_id}/{}/2mod_frac/{}", base.name_en, regime.label()),
                            req,
                        );
                    }
                }

                // Archetype 3: K-of-N (1 required prefix + 1-of-2 suffixes, cleanly exact)
                {
                    let mut excl = HashSet::new();
                    let ps = select_non_conflicting(
                        &prefixes,
                        base.base_id,
                        ilvl,
                        p_off + 2,
                        1,
                        &mut excl,
                    );
                    let ss = select_non_conflicting(
                        &suffixes,
                        base.base_id,
                        ilvl,
                        s_off + 2,
                        2,
                        &mut excl,
                    );
                    if ps.len() == 1 && ss.len() == 2 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.required = vec![SolveModReqInput {
                            mod_group: ps[0].0.mod_group,
                            min_tier: ps[0].1,
                            max_tier: ps[0].2,
                            min_roll_value: None,
                        }];
                        req.groups = vec![SolveGroupReqInput {
                            required_count: 1,
                            requirements: ss
                                .iter()
                                .map(|&(f, min_t, max_t)| SolveModReqInput {
                                    mod_group: f.mod_group,
                                    min_tier: min_t,
                                    max_tier: max_t,
                                    min_roll_value: None,
                                })
                                .collect(),
                        }];
                        push_if_valid(
                            format!(
                                "{class_id}/{}/kofn_1p_1of2s/{}",
                                base.name_en,
                                regime.label()
                            ),
                            req,
                        );
                    }
                }

                // Archetype 4: 2-mod with Astrid's Creativity enabled (only on socketable classes)
                if item_class_supports_astrid(class_id) && (!quick || class_id == "Wand") {
                    let mut excl = HashSet::new();
                    let ps =
                        select_non_conflicting(&prefixes, base.base_id, ilvl, p_off, 1, &mut excl);
                    let ss =
                        select_non_conflicting(&suffixes, base.base_id, ilvl, s_off, 1, &mut excl);
                    if ps.len() == 1 && ss.len() == 1 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.allow_astrids_creativity = true;
                        req.required = ps
                            .iter()
                            .chain(ss.iter())
                            .map(|&(f, min_t, max_t)| SolveModReqInput {
                                mod_group: f.mod_group,
                                min_tier: min_t,
                                max_tier: max_t,
                                min_roll_value: None,
                            })
                            .collect();
                        push_if_valid(
                            format!("{class_id}/{}/2mod_astrid/{}", base.name_en, regime.label()),
                            req,
                        );
                    }
                }

                // Archetype 5: 3-mod from Fractured starting base (cleanly exact endgame finishing)
                if r_idx % 2 == 0 {
                    let mut excl = HashSet::new();
                    let ps = select_non_conflicting(
                        &prefixes,
                        base.base_id,
                        ilvl,
                        p_off + 3,
                        1,
                        &mut excl,
                    );
                    let ss = select_non_conflicting(
                        &suffixes,
                        base.base_id,
                        ilvl,
                        s_off + 3,
                        2,
                        &mut excl,
                    );
                    if ps.len() == 1 && ss.len() == 2 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.required = ps
                            .iter()
                            .chain(ss.iter())
                            .map(|&(f, min_t, max_t)| SolveModReqInput {
                                mod_group: f.mod_group,
                                min_tier: min_t,
                                max_tier: max_t,
                                min_roll_value: None,
                            })
                            .collect();
                        req.entry_offers.push(CustomEntryOfferInput {
                            id: "frac_s0".to_owned(),
                            name_en: format!("Fractured {}", ss[0].0.label_en),
                            name_ru: format!("Раскол {}", ss[0].0.label_ru),
                            kind: poe2_solver::EntryBaseKind::PartialBase,
                            rarity: Rarity::Rare,
                            base_name: Some(base.name_en.clone()),
                            ilvl: Some(ilvl),
                            affixes: vec![CurrentAffixInput {
                                mod_group: ss[0].0.mod_group,
                                tier: ss[0].1,
                                roll_class: 0,
                                provenance: Provenance::Fractured,
                                rolled_value: None,
                                is_crafted: false,
                                special: AffixSpecial::None,
                                slot: Some(AffixSlot::Suffix),
                            }],
                            price_ex: 120.0 * regime.white_base_mult(),
                            repeatable: true,
                            astrid_socketed: false,
                            has_open_augment_socket: false,
                            can_add_augment_socket: true,
                            corrupted: false,
                            mirrored: false,
                        });
                        push_if_valid(
                            format!(
                                "{class_id}/{}/3mod_frac_finish/{}",
                                base.name_en,
                                regime.label()
                            ),
                            req,
                        );
                    }
                }

                // Archetype 6: Desecration-exclusive mod + 1 standard mod (Desecration + Light + Echo)
                if !desec_fams.is_empty() && r_idx % 2 == 1 {
                    let mut excl = HashSet::new();
                    let ds = select_non_conflicting(
                        &desec_fams,
                        base.base_id,
                        ilvl,
                        (b_idx + r_idx) % desec_fams.len(),
                        1,
                        &mut excl,
                    );
                    let ps = select_non_conflicting(
                        &prefixes,
                        base.base_id,
                        ilvl,
                        p_off + 4,
                        1,
                        &mut excl,
                    );
                    if ds.len() == 1 && ps.len() == 1 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.allow_desecration = true;
                        req.required = vec![
                            SolveModReqInput {
                                mod_group: ps[0].0.mod_group,
                                min_tier: ps[0].1,
                                max_tier: ps[0].2,
                                min_roll_value: None,
                            },
                            SolveModReqInput {
                                mod_group: ds[0].0.mod_group,
                                min_tier: ds[0].1,
                                max_tier: ds[0].2,
                                min_roll_value: None,
                            },
                        ];
                        push_if_valid(
                            format!("{class_id}/{}/2mod_desec/{}", base.name_en, regime.label()),
                            req,
                        );
                    }
                }

                // Archetype 7: Targeted 2-mod Whittling (2P with whittling enabled, exact)
                if r_idx % 2 == 1 {
                    let mut excl = HashSet::new();
                    let ps = select_non_conflicting(
                        &prefixes,
                        base.base_id,
                        ilvl,
                        p_off + 2,
                        2,
                        &mut excl,
                    );
                    if ps.len() == 2 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.allow_whittling = true;
                        req.required = ps
                            .iter()
                            .map(|&(f, min_t, max_t)| SolveModReqInput {
                                mod_group: f.mod_group,
                                min_tier: min_t,
                                max_tier: max_t,
                                min_roll_value: None,
                            })
                            .collect();
                        push_if_valid(
                            format!(
                                "{class_id}/{}/2mod_2p_whittling/{}",
                                base.name_en,
                                regime.label()
                            ),
                            req,
                        );
                    }
                }
            }
        }
    }

    problems
}

struct AbEvalOutcome {
    states: usize,
    ms: u128,
    l_val: Option<f64>,
    u_val: f64,
    gap: Option<f64>,
    scored: u64,
    reranks: u64,
}

fn fmt_opt_f64(val: Option<f64>, decimals: usize) -> String {
    match val {
        Some(v) if v.is_finite() => format!("{v:.decimals$}"),
        Some(v) => format!("{v}"),
        None => "N/A".to_owned(),
    }
}

fn eval_one_ab(
    prob: &CraftProblem,
    bench_states: usize,
    use_neural: bool,
) -> Result<AbEvalOutcome, String> {
    let mut cfg = prob.config.clone();
    cfg.max_states = bench_states;
    cfg.max_outcomes = 6_000_000;
    cfg.max_build_ms = 15_000;
    cfg.use_neural_guide = use_neural;

    let t0 = Instant::now();
    let built = build_wand_craft_graph(&prob.pool, &cfg).map_err(|e| format!("build: {e}"))?;
    let mut scratch = SolverScratch::for_graph(&built.graph, 0);
    let sol = solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut scratch)
        .map_err(|e| format!("ssp: {e}"))?;
    let ms = t0.elapsed().as_millis();
    let u_val = sol.expected_cost;
    let l_val = built.lower_bound_cost;
    // Raw un-clamped `U - L`: negative values stay visible to expose any LB violation.
    let gap = l_val.map(|l| u_val - l);
    Ok(AbEvalOutcome {
        states: built.explored_states,
        ms,
        l_val,
        u_val,
        gap,
        scored: built.neural_stats.states_scored,
        reranks: built.neural_stats.fringe_reranks,
    })
}

#[allow(clippy::too_many_lines)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = match parse_args() {
        Ok(c) => c,
        Err(msg) => {
            eprintln!("{msg}");
            std::process::exit(2);
        }
    };

    let (db_file, data_dir) = if args.db_path.is_dir() {
        (args.db_path.join("poe2-craft.db"), args.db_path.clone())
    } else {
        let dir = args
            .db_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
        (args.db_path.clone(), dir)
    };
    let mut store = CatalogStore::open_db_file_readonly(&db_file).map_err(|e| {
        format!(
            "Failed to open catalog SQLite file {}: {e}",
            db_file.display()
        )
    })?;
    let Some((meta, catalog)) = store.load_active_catalog()? else {
        return Err(format!("No active Steam catalog snapshot in {}", db_file.display()).into());
    };
    let weights = store.load_weights(None)?;
    let base_prices = default_fallback_prices("Standard");

    println!(
        "[train_craft_net] Loaded {} snapshot #{} ({}) | bases={} mods={} weights={}",
        db_file.display(),
        meta.id,
        meta.fingerprint,
        catalog.base_items.len(),
        catalog.mods.len(),
        weights.len()
    );

    let problems = build_problem_suite(
        &catalog,
        &weights,
        &base_prices,
        &data_dir,
        args.max_states,
        args.quick,
    );
    if problems.is_empty() {
        return Err("Failed to generate any valid crafting problems from catalog".into());
    }

    // Deduplicate problems by canonical effective-MDP fingerprint BEFORE the 70/15/15 split so
    // two archetypes that compile to the same effective `CraftPool` can never cross splits.
    let raw_count = problems.len();
    let mut seen_mdp_hashes: HashSet<u64> = HashSet::with_capacity(raw_count);
    let mut unique_problems: Vec<CraftProblem> = Vec::with_capacity(raw_count);
    for prob in problems {
        let serialized = serde_json::to_vec(&prob.pool)?;
        let fp = fnv1a64(&serialized);
        if seen_mdp_hashes.insert(fp) {
            unique_problems.push(prob);
        }
    }
    let dedup_dropped = raw_count.saturating_sub(unique_problems.len());
    let classes: HashSet<&str> = unique_problems
        .iter()
        .map(|p| p.item_class.as_str())
        .collect();
    let num_classes = classes.len();

    // Strict whole-problem 3-way split: 70% Train / 15% Val (checkpoint selection) / 15% Held-Out Test.
    // Held-Out Test problems are NEVER used for training or checkpoint selection.
    let mut train_problems = Vec::new();
    let mut val_problems = Vec::new();
    let mut test_problems = Vec::new();
    for (idx, prob) in unique_problems.into_iter().enumerate() {
        match idx % 20 {
            0 | 7 | 14 => val_problems.push(prob),
            3 | 10 | 17 => test_problems.push(prob),
            _ => train_problems.push(prob),
        }
    }
    println!(
        "[train_craft_net] Split: classes={} unique={} (dedup_dropped={}) train={} val={} heldout_test={} | config: epochs={} batch_size={} max_states={} max_samples_per_problem={} threads={}",
        num_classes,
        train_problems.len() + val_problems.len() + test_problems.len(),
        dedup_dropped,
        train_problems.len(),
        val_problems.len(),
        test_problems.len(),
        args.epochs,
        args.batch_size,
        args.max_states,
        args.max_samples_per_problem,
        args.threads
    );

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(args.threads)
        .build()?;

    // Build a weight-matched focused-pool approximation for offline training/validation so every
    // training MDP expands 100% completely (`fully_expanded == true`, exact Bellman `V*(s)` &
    // `pi*(s)` on the focused MDP; note sampling without replacement differs slightly from full
    // 35-family pools). Held-Out Test A/B runs strictly on unmodified full Steam pools.
    let make_exact_training_pool = |orig: &CraftPool| -> CraftPool {
        let mut p = orig.clone();
        let mut required_groups: HashSet<u16> = HashSet::new();
        for r in &p.goal.required {
            required_groups.insert(r.mod_group);
        }
        for g in &p.goal.groups {
            for r in &g.requirements {
                required_groups.insert(r.mod_group);
            }
        }
        for e in &p.entry_bases {
            for a in &e.affixes {
                required_groups.insert(a.mod_group);
            }
        }
        if let Some(ref cur) = p.current_item {
            for a in &p.current_item_affixes {
                required_groups.insert(a.mod_group);
            }
            let _ = cur;
        }
        // Keep exclusion groups linked to any required/goal family.
        let mut keep_excl: HashSet<u16> = HashSet::new();
        for f in &p.families {
            if required_groups.contains(&f.mod_group) {
                keep_excl.insert(f.mod_group);
                for &eg in &f.exclusion_groups {
                    keep_excl.insert(eg);
                }
            }
        }

        let mut kept_groups: HashSet<u16> = HashSet::new();
        for f in &p.families {
            let linked = required_groups.contains(&f.mod_group)
                || f.exclusion_groups.iter().any(|eg| keep_excl.contains(eg));
            if linked {
                kept_groups.insert(f.mod_group);
            }
        }

        // For each slot (Prefix/Suffix), keep top-2 highest-weight normal junk blockers +
        // lowest-ilvl Whittling bait + top-2 Desecration junk families; fold excess junk weight
        // proportionally into kept junk families so total pool mass matches the full Steam pool.
        for slot in [AffixSlot::Prefix, AffixSlot::Suffix] {
            let mut normal_junk: Vec<(usize, f64, u8)> = Vec::new();
            let mut desec_junk: Vec<(usize, f64)> = Vec::new();
            for (idx, f) in p.families.iter().enumerate() {
                if f.slot != slot || kept_groups.contains(&f.mod_group) {
                    continue;
                }
                let std_weight: f64 = f
                    .tiers
                    .iter()
                    .filter(|t| t.ilvl_req <= p.item_ilvl)
                    .map(|t| t.weight.max(0.0))
                    .sum();
                let desec_weight: f64 = f
                    .tiers
                    .iter()
                    .filter(|t| t.ilvl_req <= p.item_ilvl)
                    .map(|t| t.desecration_weight.max(0.0))
                    .sum();
                let min_lv = f
                    .tiers
                    .iter()
                    .filter(|t| t.ilvl_req <= p.item_ilvl && t.weight > 0.0)
                    .map(|t| t.ilvl_req)
                    .min()
                    .unwrap_or(100);
                if std_weight > 0.0 {
                    normal_junk.push((idx, std_weight, min_lv));
                } else if desec_weight > 0.0 {
                    desec_junk.push((idx, desec_weight));
                }
            }
            normal_junk.sort_by(|a, b| b.1.total_cmp(&a.1));
            let mut kept_norm_idx: Vec<usize> = normal_junk.iter().take(2).map(|x| x.0).collect();
            if p.allow_whittling
                && let Some(&(bait_idx, _, _)) = normal_junk.iter().min_by_key(|x| x.2)
                && !kept_norm_idx.contains(&bait_idx)
            {
                kept_norm_idx.push(bait_idx);
            }
            let total_norm_w: f64 = normal_junk.iter().map(|x| x.1).sum();
            let kept_norm_w: f64 = normal_junk
                .iter()
                .filter(|x| kept_norm_idx.contains(&x.0))
                .map(|x| x.1)
                .sum();
            let norm_scale = if kept_norm_w > 0.0 {
                (total_norm_w / kept_norm_w).clamp(1.0, 20.0)
            } else {
                1.0
            };
            for &idx in &kept_norm_idx {
                kept_groups.insert(p.families[idx].mod_group);
                // Filter strictly to ilvl-eligible positive-weight tiers BEFORE scaling and
                // compacting so dropped tier mass NEVER leaks into ineligible high-ilvl tiers.
                p.families[idx].tiers.retain(|t| {
                    t.ilvl_req <= p.item_ilvl && (t.weight > 0.0 || t.desecration_weight > 0.0)
                });
                for t in &mut p.families[idx].tiers {
                    t.weight *= norm_scale;
                }
                // Collapse eligible non-goal junk tiers to highest-ilvl + lowest-ilvl (preserving
                // total eligible weight and Whittling low-ilvl bait without tier blowup).
                if p.families[idx].tiers.len() > 2 {
                    let first = p.families[idx].tiers[0].clone();
                    let last = p.families[idx]
                        .tiers
                        .last()
                        .cloned()
                        .unwrap_or_else(|| first.clone());
                    let dropped_std_weight: f64 = p.families[idx].tiers
                        [1..p.families[idx].tiers.len() - 1]
                        .iter()
                        .map(|t| t.weight)
                        .sum();
                    let dropped_desec_weight: f64 = p.families[idx].tiers
                        [1..p.families[idx].tiers.len() - 1]
                        .iter()
                        .map(|t| t.desecration_weight)
                        .sum();
                    let mut compact = vec![first, last];
                    compact[0].weight += dropped_std_weight * 0.5;
                    compact[1].weight += dropped_std_weight * 0.5;
                    compact[0].desecration_weight += dropped_desec_weight * 0.5;
                    compact[1].desecration_weight += dropped_desec_weight * 0.5;
                    p.families[idx].tiers = compact;
                }
            }

            desec_junk.sort_by(|a, b| b.1.total_cmp(&a.1));
            let kept_desec_idx: Vec<usize> = desec_junk.iter().take(2).map(|x| x.0).collect();
            let total_desec_w: f64 = desec_junk.iter().map(|x| x.1).sum();
            let kept_desec_w: f64 = desec_junk
                .iter()
                .filter(|x| kept_desec_idx.contains(&x.0))
                .map(|x| x.1)
                .sum();
            let desec_scale = if kept_desec_w > 0.0 {
                (total_desec_w / kept_desec_w).clamp(1.0, 20.0)
            } else {
                1.0
            };
            for &idx in &kept_desec_idx {
                kept_groups.insert(p.families[idx].mod_group);
                for t in &mut p.families[idx].tiers {
                    t.desecration_weight *= desec_scale;
                }
            }
        }

        p.families.retain(|f| kept_groups.contains(&f.mod_group));
        p.essences
            .retain(|e| kept_groups.contains(&e.target_mod_group));
        p
    };

    let t_extract = Instant::now();
    let max_per = args.max_samples_per_problem;
    let (train_exact_probs, train_samples, val_exact_probs, val_samples): (
        usize,
        Vec<TrainingSample>,
        usize,
        Vec<TrainingSample>,
    ) = pool.install(|| {
        let tr_per: Vec<Vec<TrainingSample>> = train_problems
            .par_iter()
            .map(|p| {
                let ep = make_exact_training_pool(&p.pool);
                extract_training_samples(&ep, &p.config, max_per).unwrap_or_default()
            })
            .collect();
        let tr_exact = tr_per.iter().filter(|v| !v.is_empty()).count();
        let tr: Vec<TrainingSample> = tr_per.into_iter().flatten().collect();

        let va_per: Vec<Vec<TrainingSample>> = val_problems
            .par_iter()
            .map(|p| {
                let ep = make_exact_training_pool(&p.pool);
                extract_training_samples(&ep, &p.config, max_per).unwrap_or_default()
            })
            .collect();
        let va_exact = va_per.iter().filter(|v| !v.is_empty()).count();
        let va: Vec<TrainingSample> = va_per.into_iter().flatten().collect();
        (tr_exact, tr, va_exact, va)
    });
    println!(
        "[train_craft_net] Extracted exact non-truncated Bellman samples in {:.2}s: train={} ({}/{} exact probs) val={} ({}/{} exact probs)",
        t_extract.elapsed().as_secs_f64(),
        train_samples.len(),
        train_exact_probs,
        train_problems.len(),
        val_samples.len(),
        val_exact_probs,
        val_problems.len()
    );

    if train_samples.is_empty() {
        return Err("Zero exact non-truncated training samples extracted".into());
    }

    let train_cfg = TrainConfig {
        epochs: args.epochs,
        batch_size: args.batch_size,
        ..TrainConfig::default()
    };
    let t_train = Instant::now();
    let (trained_net, metrics) =
        pool.install(|| train_adamw(&train_samples, &val_samples, train_cfg));
    println!(
        "[train_craft_net] Trained CraftNet in {:.2}s (epochs={}):",
        t_train.elapsed().as_secs_f64(),
        metrics.epochs_trained
    );
    println!(
        "  train_loss={:.4}  val_loss={:.4}  val_value_mae={:.4}  val_value_r2={:.4}  val_top1_acc={:.2}%  val_top3_acc={:.2}%",
        metrics.train_loss,
        metrics.val_loss,
        metrics.val_value_mae,
        metrics.val_value_r2,
        metrics.val_top1_acc * 100.0,
        metrics.val_top3_acc * 100.0
    );

    let model_bytes = trained_net.to_bytes();
    // Verify round-trip integrity before saving or benchmarking.
    let _ = CraftNet::from_bytes(&model_bytes)?;
    let model_hash = fnv1a64(&model_bytes);
    if let Some(ref out_path) = args.out_path {
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(out_path, &model_bytes)?;
        println!(
            "[train_craft_net] Wrote verified CraftNet: bytes={} fnv1a64=0x{model_hash:016x} path={}",
            model_bytes.len(),
            out_path.display()
        );
    } else {
        println!(
            "[train_craft_net] Verified in-memory CraftNet: bytes={} fnv1a64=0x{model_hash:016x}",
            model_bytes.len()
        );
    }

    // Install freshly trained weights in-process for immediate A/B unseen Held-Out Test benchmark.
    let _ = CraftNet::set_runtime_override(trained_net);

    let bench_limit = if args.quick { 6 } else { 12 };
    let bench_slice = &test_problems[..test_problems.len().min(bench_limit)];
    println!(
        "\n[train_craft_net] A/B Unseen Held-Out Test Benchmark ({}/{} held-out test problems, max_states={}):",
        bench_slice.len(),
        test_problems.len(),
        args.bench_states
    );
    println!(
        "{:<42} | {:>13} | {:>11} | {:>15} | {:>15} | {:>17} | {:>7}/{:<4}",
        "Problem",
        "States Off/On",
        "ms Off/On",
        "L Off / On",
        "U Off / On",
        "U-L Off / On",
        "Scored",
        "Rer"
    );
    println!("{}", "-".repeat(138));

    let mut solved_pairs = 0usize;
    let mut err_pairs = 0usize;
    let mut sum_states_off = 0usize;
    let mut sum_states_on = 0usize;
    let mut sum_wall_off = 0u128;
    let mut sum_wall_on = 0u128;
    let mut sum_gap_off = 0.0f64;
    let mut sum_gap_on = 0.0f64;
    let mut gap_pairs = 0usize;

    for prob in bench_slice {
        let short_name: String = prob.name.chars().take(42).collect();
        let res_off = eval_one_ab(prob, args.bench_states, false);
        let res_on = eval_one_ab(prob, args.bench_states, true);
        match (res_off, res_on) {
            (Ok(off), Ok(on)) => {
                solved_pairs += 1;
                sum_states_off += off.states;
                sum_states_on += on.states;
                sum_wall_off += off.ms;
                sum_wall_on += on.ms;
                if let (Some(go), Some(gn)) = (off.gap, on.gap) {
                    sum_gap_off += go;
                    sum_gap_on += gn;
                    gap_pairs += 1;
                }
                let l_str = format!(
                    "{:>7}/{:<7}",
                    fmt_opt_f64(off.l_val, 1),
                    fmt_opt_f64(on.l_val, 1)
                );
                let g_str = format!(
                    "{:>8}/{:<8}",
                    fmt_opt_f64(off.gap, 2),
                    fmt_opt_f64(on.gap, 2)
                );
                println!(
                    "{short_name:<42} | {:>6}/{:<6} | {:>5}/{:<5} | {l_str} | {:>7.1}/{:<7.1} | {g_str} | {:>7}/{:<4}",
                    off.states,
                    on.states,
                    off.ms,
                    on.ms,
                    off.u_val,
                    on.u_val,
                    on.scored,
                    on.reranks
                );
            }
            (r_off, r_on) => {
                err_pairs += 1;
                let off_msg = match r_off {
                    Ok(v) => format!("Ok(s={} U={:.1})", v.states, v.u_val),
                    Err(e) => format!("Err({e})"),
                };
                let on_msg = match r_on {
                    Ok(v) => format!("Ok(s={} U={:.1})", v.states, v.u_val),
                    Err(e) => format!("Err({e})"),
                };
                println!("{short_name:<42} | PAIR ERROR: off={off_msg} | on={on_msg}");
            }
        }
    }

    println!("{}", "-".repeat(138));
    let tot_gap_str = if gap_pairs > 0 {
        format!("{sum_gap_off:>8.2}/{sum_gap_on:<8.2}")
    } else {
        format!("{:>8}/{:<8}", "N/A", "N/A")
    };
    println!(
        "TOTAL ({solved_pairs:>2} ok, {err_pairs:>2} err, {gap_pairs:>2} w/LB)         | {:>6}/{:<6} | {:>5}/{:<5} | {:>15} | {:>15} | {tot_gap_str} |",
        sum_states_off, sum_states_on, sum_wall_off, sum_wall_on, "-", "-"
    );

    Ok(())
}

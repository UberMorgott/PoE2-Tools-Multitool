#![forbid(unsafe_code)]

use std::collections::HashSet;
use std::fmt::Write as _;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::Instant;

use poe2_app::catalog_bridge::{
    CurrentAffixInput, CurrentItemInput, CustomEntryOfferInput, SolveGroupReqInput,
    SolveModReqInput, SolveRequest, WandBaseDto, WandCatalogDto, WandModFamilyDto,
    build_item_catalog_dto, build_solve_inputs_for_base, item_class_supports_astrid,
    item_class_supports_catalysing,
};
use poe2_core::{
    AffixDef, AffixId, AffixSlot, AffixSpecial, AugmentSocketState, GoalSpec, ItemFlags, ItemKey,
    LichTarget, ModRequirement, Provenance, Rarity, RuleProfile,
};
use poe2_data::{CatalogData, CatalogStore, WeightEntry};
use poe2_market::{MarketPrices, default_fallback_prices};
use poe2_solver::{
    CRAFT_NET_ACTION_FAMILIES, CRAFT_NET_INPUT_DIM, CRAFT_NET_VERSION, CatalystKind, CraftNet,
    CraftPool, CraftSolveConfig, CurrencyPriceTable, EntryBaseKind, EntryBaseOffer, EssenceMode,
    EssenceSpec, ModFamilySpec, ModTierSpec, NeuralActionFamily, SanctifyTargetSpec, SolverScratch,
    StartingAffixSpec, TrainConfig, TrainingSample, build_wand_craft_graph, evaluate_samples,
    extract_training_samples, solve_ssp, solve_wand_craft, train_adamw_with_progress,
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
    /// Weights file installed as the runtime override for `--bench-only` (default: embedded asset).
    weights_path: Option<PathBuf>,
    /// Skip extraction/training and only run the A/B benchmark + diagnostics.
    bench_only: bool,
    /// Per-problem A/B benchmark rows (CSV) for offline before/after comparison.
    bench_csv: Option<PathBuf>,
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
            weights_path: None,
            bench_only: false,
            bench_csv: None,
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
            "--weights" => {
                let val = args.next().ok_or("--weights requires a path")?;
                cfg.weights_path = Some(PathBuf::from(val));
            }
            "--bench-only" => {
                cfg.bench_only = true;
            }
            "--bench-csv" => {
                let val = args.next().ok_or("--bench-csv requires a path")?;
                cfg.bench_csv = Some(PathBuf::from(val));
            }
            "--help" | "-h" => {
                return Err(
                    "Usage: train_craft_net [--db <path>] [--out <path>] [--threads 12] [--epochs 80] [--batch-size 256] [--max-states 4000] [--max-samples-per-problem 500] [--bench-states 4000] [--quick] [--bench-only [--weights <path>]] [--bench-csv <path>]"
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
    if let Some(ref csv) = cfg.bench_csv
        && std::iter::once(&cfg.db_path)
            .chain(cfg.weights_path.iter())
            .chain(cfg.out_path.iter())
            .any(|p| same_path(csv, p))
    {
        return Err("--bench-csv must not overwrite --db, --weights or --out".to_owned());
    }
    Ok(cfg)
}

/// Case-insensitive (Windows) identity check; canonicalizes existing files, else absolutizes.
fn same_path(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        std::fs::canonicalize(p)
            .or_else(|_| std::path::absolute(p))
            .map(|p| p.to_string_lossy().to_lowercase())
    };
    matches!((norm(a), norm(b)), (Ok(x), Ok(y)) if x == y)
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

    const fn scales(self) -> (f64, f64, f64) {
        match self {
            Self::LeagueStart => (0.55, 0.70, 0.75),
            Self::MidLeague => (1.00, 1.00, 1.00),
            Self::StandardInflated => (8.00, 2.20, 2.50),
            Self::CheapOmens => (1.00, 0.35, 0.90),
            Self::ExpensiveBase => (1.15, 0.85, 1.00),
        }
    }

    fn apply(self, base: &MarketPrices) -> MarketPrices {
        let mut p = base.clone();
        let (div_scale, omen_scale, rare_orb_scale) = self.scales();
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

    fn price_table(self) -> CurrencyPriceTable {
        let (div_scale, omen_scale, rare_orb_scale) = self.scales();
        let mut p = CurrencyPriceTable::default();
        p.divine_to_exalted = (p.divine_to_exalted * div_scale).max(20.0);
        p.divine = (p.divine * rare_orb_scale).max(10.0);
        p.fracturing = (p.fracturing * rare_orb_scale).max(10.0);
        p.hinekoras_lock = (p.hinekoras_lock * rare_orb_scale).max(50.0);
        p.astrids_creativity = (p.astrids_creativity * rare_orb_scale).max(20.0);
        p.ancient_bone = (p.ancient_bone * rare_orb_scale).max(20.0);
        p.omen_sinistral_exalt = (p.omen_sinistral_exalt * omen_scale).max(1.0);
        p.omen_dextral_exalt = (p.omen_dextral_exalt * omen_scale).max(1.0);
        p.omen_greater_exalt = (p.omen_greater_exalt * omen_scale).max(1.0);
        p.omen_homogenising_exalt = (p.omen_homogenising_exalt * omen_scale).max(1.0);
        p.omen_catalysing_exalt = (p.omen_catalysing_exalt * omen_scale).max(1.0);
        p.omen_sinistral_annul = (p.omen_sinistral_annul * omen_scale).max(1.0);
        p.omen_dextral_annul = (p.omen_dextral_annul * omen_scale).max(1.0);
        p.omen_light = (p.omen_light * omen_scale).max(1.0);
        p.omen_whittling = (p.omen_whittling * omen_scale).max(1.0);
        p.omen_sinistral_erasure = (p.omen_sinistral_erasure * omen_scale).max(1.0);
        p.omen_dextral_erasure = (p.omen_dextral_erasure * omen_scale).max(1.0);
        p.omen_sinistral_crystallisation = (p.omen_sinistral_crystallisation * omen_scale).max(1.0);
        p.omen_dextral_crystallisation = (p.omen_dextral_crystallisation * omen_scale).max(1.0);
        p.omen_sinistral_necromancy = (p.omen_sinistral_necromancy * omen_scale).max(1.0);
        p.omen_dextral_necromancy = (p.omen_dextral_necromancy * omen_scale).max(1.0);
        p.omen_sovereign = (p.omen_sovereign * omen_scale).max(1.0);
        p.omen_liege = (p.omen_liege * omen_scale).max(1.0);
        p.omen_blackblooded = (p.omen_blackblooded * omen_scale).max(1.0);
        p.omen_putrefaction = (p.omen_putrefaction * omen_scale).max(1.0);
        p.omen_sanctification = (p.omen_sanctification * omen_scale).max(1.0);
        p.omen_corruption = (p.omen_corruption * omen_scale).max(1.0);
        p
    }
}

struct CraftProblem {
    name: String,
    item_class: String,
    pool: CraftPool,
    config: CraftSolveConfig,
    is_focused_fixture: bool,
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
        budget: None,
        budget_unit: "div".to_owned(),
        trade_time_penalty: 0.0,
        sensitivity_pct: 0.0,
        salvage_good_miss_ex: 0.0,
        white_base_price_ex: Some((10.0 * regime.white_base_mult()).max(1.0)),
        allow_homogenising: false,
        allow_whittling: false,
        allow_fracturing: false,
        allow_desecration: false,
        allow_essences: true,
        allow_alloys: true,
        rule_profile: RuleProfile::Patch05,
        allow_hinekora_lock: false,
        allow_catalysing: item_class_supports_catalysing(item_class),
        starting_quality: 0,
        starting_catalyst: None,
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
        safety_mode: poe2_solver::CraftSafetyMode::Economic,
        allow_forgemark_whittling: false,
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

fn fixture_cfg(max_states: usize) -> CraftSolveConfig {
    CraftSolveConfig {
        max_states,
        max_outcomes: 6_000_000,
        max_build_ms: 20_000,
        use_neural_guide: false,
        ..CraftSolveConfig::default()
    }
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

fn empty_fixture_pool(prices: CurrencyPriceTable) -> CraftPool {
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
        allow_fracturing: true,
        allow_desecration: true,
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

/// Chaos Withered Wand Amanamu-overlap variants (temporary Desecration blocker sharing an
/// `exclusion_group` with a still-missing goal prefix, removed later by Omen of Light + Annul).
#[derive(Copy, Clone, PartialEq, Eq)]
enum OverlapVariant {
    /// Verbatim port of the solver test
    /// `temporary_amanamu_blocker_allowed_with_overlapping_chaos_goal_and_lowers_cost`
    /// (5-mod goal: Spell + Chaos Damage prefixes, `+5 Chaos` / Cast Speed / Celestial suffixes).
    Reference,
    /// Structurally different training pool (3 elemental junk, 1 mana, 4 desec junk) where the
    /// Amanamu trick is profitable.
    Profit,
    /// Same as [`Self::Profit`] but Liege / Light omens are priced out (trick must NOT be used).
    Unprofit,
    /// [`Self::Profit`] with a Fractured Cast Speed suffix on the starting item.
    FracSuffix,
}

#[allow(clippy::too_many_lines)]
fn chaos_wand_overlap_pool(variant: OverlapVariant, omen_scale: f64) -> CraftPool {
    let pre = |mg: u16, excl: Vec<u16>, name: &str, std_w: f64, desec_w: f64, lich: LichTarget| {
        mk_family(
            mg,
            excl,
            name,
            AffixSlot::Prefix,
            0,
            vec![mk_tier(1, 70, std_w, desec_w, lich)],
        )
    };
    let suf = |mg: u16, name: &str, ilvl: u8, w: f64| {
        mk_family(
            mg,
            Vec::new(),
            name,
            AffixSlot::Suffix,
            0,
            vec![mk_tier(1, ilvl, w, 0.0, LichTarget::None)],
        )
    };
    let reference = variant == OverlapVariant::Reference;
    let ele_w = if reference { 5_000.0 } else { 4_000.0 };
    let mut families = vec![
        pre(
            112,
            vec![1001],
            "Increased Spell Damage",
            100.0,
            0.0,
            LichTarget::None,
        ),
        pre(
            114,
            vec![1002],
            "Increased Chaos Damage",
            100.0,
            200.0,
            LichTarget::None,
        ),
        pre(
            120,
            vec![1002],
            "Increased Elemental Damage (Amanamu)",
            0.0,
            200.0,
            LichTarget::Amanamu,
        ),
        pre(
            130,
            vec![1002],
            "Increased Fire Damage",
            ele_w,
            0.0,
            LichTarget::None,
        ),
        pre(
            131,
            vec![1002],
            "Increased Cold Damage",
            ele_w,
            0.0,
            LichTarget::None,
        ),
        pre(
            132,
            vec![1002],
            "Increased Lightning Damage",
            ele_w,
            0.0,
            LichTarget::None,
        ),
    ];
    if reference {
        families.push(pre(
            133,
            vec![1002],
            "Increased Physical Damage",
            5_000.0,
            0.0,
            LichTarget::None,
        ));
        families.push(pre(
            135,
            vec![1003],
            "Maximum Mana",
            500.0,
            0.0,
            LichTarget::None,
        ));
        families.push(pre(
            136,
            vec![1004],
            "Hybrid Spell/Mana",
            500.0,
            0.0,
            LichTarget::None,
        ));
    } else {
        families.push(pre(
            135,
            vec![1003],
            "Maximum Mana",
            700.0,
            0.0,
            LichTarget::None,
        ));
    }
    for (mg, name) in (140u16..).zip(
        [
            "Desec Junk A",
            "Desec Junk B",
            "Desec Junk C",
            "Desec Junk D",
            "Desec Junk E",
            "Desec Junk F",
        ]
        .into_iter()
        .take(if reference { 6 } else { 4 }),
    ) {
        families.push(pre(mg, Vec::new(), name, 0.0, 3_000.0, LichTarget::None));
    }
    families.push(suf(201, "+5 Chaos Skills", 70, 50.0));
    families.push(suf(202, "Cast Speed", 70, 50.0));
    families.push(suf(203, "Celestial Alloy", 70, 50.0));
    families.push(suf(210, "Junk Suffix", 50, 10_000.0));

    let mut prices = CurrencyPriceTable {
        chaos: 10_000.0,
        greater_chaos: 10_000.0,
        perfect_chaos: 10_000.0,
        annul: 10_000.0,
        omen_sinistral_annul: 10_000.0,
        omen_dextral_annul: 10_000.0,
        omen_sinistral_exalt: 10_000.0,
        omen_dextral_exalt: 10_000.0,
        omen_greater_exalt: 10_000.0,
        omen_abyssal_echoes: 10_000.0,
        omen_sinistral_necromancy: 10_000.0,
        omen_dextral_necromancy: 10_000.0,
        omen_light: 10_000.0,
        ..CurrencyPriceTable::default()
    };
    prices.abyssal_bone = 4.0;
    prices.ancient_bone = 500.0;
    prices.omen_liege = 2.0;
    prices.omen_sovereign = 500.0;
    prices.omen_sinistral_necromancy = 2.0;
    prices.omen_dextral_necromancy = 500.0;
    prices.omen_abyssal_echoes = 500.0;
    prices.exalted = 5.0;
    prices.greater_exalted = 500.0;
    prices.perfect_exalted = 500.0;
    prices.omen_sinistral_exalt = 4.0;
    prices.omen_dextral_exalt = 500.0;
    prices.omen_light = 5.0;
    prices.annul = 12.0;
    prices.omen_sinistral_annul = 55.0;
    prices.omen_dextral_annul = 500.0;
    prices.chaos = 500.0;
    if !reference {
        for p in [
            &mut prices.omen_liege,
            &mut prices.omen_light,
            &mut prices.omen_sinistral_exalt,
            &mut prices.omen_sinistral_necromancy,
            &mut prices.omen_sinistral_annul,
        ] {
            *p = (*p * omen_scale).max(1.0);
        }
    }
    if variant == OverlapVariant::Unprofit {
        prices.omen_liege = 2_000.0;
        prices.omen_light = 2_000.0;
    }

    let mut p = empty_fixture_pool(prices);
    p.families = families;
    p.goal.required = [112, 114, 201, 202, 203]
        .into_iter()
        .map(|mg| mk_req(mg, 1, 1))
        .collect();
    p.allow_desecration = true;
    p.allow_lich_omens = true;
    p.allow_fracturing = false;
    p.allow_whittling = false;
    p.keep_base = true;

    let frac_cast = variant == OverlapVariant::FracSuffix;
    let mk_suf = |raw: u32, mg: u16, fractured: bool| -> Option<AffixDef> {
        Some(AffixDef {
            id: AffixId::new(raw)?,
            slot: AffixSlot::Suffix,
            mod_group: mg,
            tier: 1,
            roll_class: 0,
            ilvl: 70,
            tag_mask: 0,
            provenance: if fractured {
                Provenance::Fractured
            } else {
                Provenance::Normal
            },
            locked: fractured,
            is_crafted: false,
            special: AffixSpecial::None,
        })
    };
    if let (Some(s1), Some(s2), Some(s3)) = (
        mk_suf(1, 201, false),
        mk_suf(2, 202, frac_cast),
        mk_suf(3, 203, false),
    ) {
        p.current_item_affixes = vec![AffixDef::EMPTY, s1, s2, s3];
        p.current_item = Some(ItemKey::new(
            [AffixId::EMPTY; 3],
            [s1.id, s2.id, s3.id],
            ItemFlags::with_rarity(Rarity::Rare).with_flag(ItemFlags::HAS_FRACTURED, frac_cast),
        ));
    }
    p
}

/// Dedicated focused A/B benchmark fixtures, NEVER part of the Train/Val/Test split.
fn build_focused_bench_fixtures(max_states: usize) -> Vec<CraftProblem> {
    vec![CraftProblem {
        name: "Bench/chaos_withered_wand_amanamu_overlap".to_owned(),
        item_class: "Wand".to_owned(),
        pool: chaos_wand_overlap_pool(OverlapVariant::Reference, 1.0),
        config: fixture_cfg(max_states),
        is_focused_fixture: true,
    }]
}

/// Generates focused, guaranteed-exact 0.5.5 meta-craft fixtures covering ALL Phase 1 & Phase 2
/// mechanics across every active [`EconomyRegime`] so all 27 [`NeuralActionFamily`] classes receive
/// rich exact Bellman `(V*, pi*)` supervision across Train, Val, and Held-Out Test splits.
#[allow(clippy::too_many_lines)]
fn build_focused_meta_fixtures(regimes: &[EconomyRegime], max_states: usize) -> Vec<CraftProblem> {
    let mut out = Vec::new();
    let cfg = fixture_cfg(max_states);

    for &regime in regimes {
        let rl = regime.label();
        let base_prices = regime.price_table();

        // Archetype 8 (Focused): `keep_base` expensive-base Magic & Rare repair (Annul/Aug/Chaos/Light)
        {
            let mut p = empty_fixture_pool(base_prices.clone());
            p.keep_base = true;
            p.allow_whittling = true;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "Spell Damage",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 78, 350.0, 200.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "Cast Speed",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 76, 350.0, 200.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Low Prefix Junk",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 20, 1200.0, 300.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Low Suffix Junk",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 25, 1200.0, 300.0, LichTarget::None)],
                ),
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: "magic_junk_base".to_owned(),
                name_en: "Expensive Magic Base".to_owned(),
                name_ru: "Expensive Magic Base".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Magic,
                affixes: vec![
                    StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 91,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                ],
                price: 0.0,
                repeatable: false,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch8_keep_base_magic/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 9a (Focused): Unfiltered `Whittling` optimal (full 6-mod Rare, unique low-ilvl junk).
        {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.omen_whittling = (22.0 * mult).max(8.0);
            prices.omen_sinistral_erasure = (35.0 * mult).max(12.0);
            prices.omen_dextral_erasure = (35.0 * mult).max(12.0);
            prices.chaos = (3.0 * mult).max(1.0);
            prices.greater_chaos = (18.0 * mult).max(6.0);
            prices.perfect_chaos = (65.0 * mult).max(20.0);
            prices.annul = (25.0 * mult).max(10.0);
            prices.omen_sinistral_annul = (80.0 * mult).max(30.0);
            prices.omen_dextral_annul = (80.0 * mult).max(30.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_whittling = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "High Goal P1",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 80, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    11,
                    vec![11],
                    "High Goal P2",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 78, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    12,
                    vec![12],
                    "High Goal P3",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 79, 250.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Low Prefix Junk",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 10, 600.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    92,
                    vec![92],
                    "Mid Prefix Junk",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 68, 600.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "High Goal S1",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 76, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    21,
                    vec![21],
                    "High Goal S2",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 75, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    22,
                    vec![22],
                    "High Goal S3",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 74, 80.0, 0.0, LichTarget::None)],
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
                id: "whittling_plain_6mod".to_owned(),
                name_en: "6-Mod Low-Junk Rare".to_owned(),
                name_ru: "6-Mod Low-Junk Rare".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 11,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 90,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 20,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 21,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 22,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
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
            out.push(CraftProblem {
                name: format!("Meta/arch9_whittling_plain/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 9b (Focused): `WhittlingSide` (`Whittling + Sinistral/Dextral Erasure`, Phalanx route).
        // Low-ilvl goal mod (ilvl 15) sits on the OPPOSITE side from mid-ilvl junk (ilvl 40):
        // unfiltered Whittling would delete the ilvl-15 goal mod; plain Erasure risks high-ilvl goals;
        // ONLY `Whittling + Sinistral/Dextral Erasure` deterministically snipes the ilvl-40 junk!
        for (side_label, snipe_prefix) in [("sinistral", true), ("dextral", false)] {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.omen_whittling = (20.0 * mult).max(6.0);
            prices.omen_sinistral_erasure = (14.0 * mult).max(4.0);
            prices.omen_dextral_erasure = (14.0 * mult).max(4.0);
            prices.chaos = (3.0 * mult).max(1.0);
            prices.greater_chaos = (18.0 * mult).max(6.0);
            prices.perfect_chaos = (65.0 * mult).max(20.0);
            prices.annul = (25.0 * mult).max(10.0);
            prices.omen_sinistral_annul = (85.0 * mult).max(30.0);
            prices.omen_dextral_annul = (85.0 * mult).max(30.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_whittling = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
            let (target_slot, protect_slot) = if snipe_prefix {
                (AffixSlot::Prefix, AffixSlot::Suffix)
            } else {
                (AffixSlot::Suffix, AffixSlot::Prefix)
            };
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "High Goal Target 1",
                    target_slot,
                    0b1,
                    vec![mk_tier(1, 80, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    11,
                    vec![11],
                    "High Goal Target 2",
                    target_slot,
                    0b1,
                    vec![mk_tier(1, 78, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    12,
                    vec![12],
                    "Missing Goal Target 3",
                    target_slot,
                    0b1,
                    vec![mk_tier(1, 79, 250.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Mid Target Junk",
                    target_slot,
                    0,
                    vec![mk_tier(1, 40, 650.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    92,
                    vec![92],
                    "High Target Junk",
                    target_slot,
                    0,
                    vec![mk_tier(1, 68, 650.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "Low-ilvl Opposite Goal",
                    protect_slot,
                    0b10,
                    vec![mk_tier(1, 15, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    21,
                    vec![21],
                    "High Opposite Goal 2",
                    protect_slot,
                    0b10,
                    vec![mk_tier(1, 76, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    22,
                    vec![22],
                    "High Opposite Goal 3",
                    protect_slot,
                    0b10,
                    vec![mk_tier(1, 75, 80.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "High Opposite Junk",
                    protect_slot,
                    0,
                    vec![mk_tier(1, 68, 900.0, 0.0, LichTarget::None)],
                ),
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: format!("phalanx_{side_label}"),
                name_en: format!("Phalanx 6-Mod Rare ({side_label})"),
                name_ru: format!("Phalanx 6-Mod Rare ({side_label})"),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 11,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 90,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 20,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 21,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 22,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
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
            out.push(CraftProblem {
                name: format!("Meta/arch9_whittling_side_{side_label}/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 9c (Focused): `SideErasure` (`Sinistral Erasure + Chaos`) optimal with finished Suffixes.
        {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.omen_sinistral_erasure = (12.0 * mult).max(4.0);
            prices.omen_dextral_erasure = (12.0 * mult).max(4.0);
            prices.chaos = (3.0 * mult).max(1.0);
            prices.greater_chaos = (15.0 * mult).max(5.0);
            prices.perfect_chaos = (55.0 * mult).max(18.0);
            prices.annul = (35.0 * mult).max(12.0);
            prices.omen_sinistral_annul = (65.0 * mult).max(20.0);
            prices.omen_dextral_annul = (65.0 * mult).max(20.0);
            prices.exalted = (5.0 * mult).max(2.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_whittling = false;
            p.allow_desecration = false;
            p.allow_fracturing = false;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "Goal Prefix 1",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    11,
                    vec![11],
                    "Goal Prefix 2",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 78, 250.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Junk Prefix A",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 72, 700.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Junk Prefix B",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 72, 700.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    92,
                    vec![92],
                    "Junk Prefix C",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 72, 700.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "Finished Suffix 1",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 60.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    21,
                    vec![21],
                    "Finished Suffix 2",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 60.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    22,
                    vec![22],
                    "Finished Suffix 3",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 60.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    93,
                    vec![93],
                    "Junk Suffix",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 72, 1_200.0, 0.0, LichTarget::None)],
                ),
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: "side_erasure_finished_s".to_owned(),
                name_en: "Finished-Suffixes Rare".to_owned(),
                name_ru: "Finished-Suffixes Rare".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    StartingAffixSpec {
                        mod_group: 90,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 91,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 92,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 20,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 21,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 22,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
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
            out.push(CraftProblem {
                name: format!("Meta/arch9_side_erasure/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 10 (Focused): Amanamu temporary Desecration blocker + Perfect Exalt + Omen of Light
        {
            let mut prices = base_prices.clone();
            prices.omen_liege = (prices.omen_liege * 0.5).max(2.0);
            prices.omen_light = (prices.omen_light * 0.4).max(5.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_desecration = true;
            p.allow_lich_omens = true;
            p.allow_fracturing = false;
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
                    vec![500],
                    "Amanamu Ele Blocker",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 50, 0.0, 900.0, LichTarget::Amanamu)],
                ),
                mk_family(
                    90,
                    vec![500],
                    "Blocked Elemental Junk A",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 60, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![500],
                    "Blocked Elemental Junk B",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 60, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "Cast Speed",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 300.0, 300.0, LichTarget::Ulaman)],
                ),
                mk_family(
                    92,
                    vec![92],
                    "Suffix Junk",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 30, 800.0, 200.0, LichTarget::None)],
                ),
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: "frac_spell_amanamu".to_owned(),
                name_en: "Fractured Spell Wand".to_owned(),
                name_ru: "Fractured Spell Wand".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 0.0,
                repeatable: false,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch10_amanamu_blocker_light/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 10b (Focused): Amanamu temporary blocker sharing an `exclusion_group` with a
        // still-missing goal prefix (Chaos Damage), started from a bought 3-suffix Rare.
        for (tag, variant) in [
            ("profit", OverlapVariant::Profit),
            ("unprofit", OverlapVariant::Unprofit),
            ("frac", OverlapVariant::FracSuffix),
        ] {
            out.push(CraftProblem {
                name: format!("Meta/arch10b_overlap_{tag}/{rl}"),
                item_class: "Wand".to_owned(),
                pool: chaos_wand_overlap_pool(variant, regime.scales().1),
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 11 (Focused): `Astrid's Creativity` dual-Alloy / dual-Essence + Crystallisation
        {
            let mut prices = base_prices.clone();
            prices.astrids_creativity = (prices.astrids_creativity * 0.15).max(15.0);
            prices.omen_sinistral_crystallisation =
                (prices.omen_sinistral_crystallisation * 0.4).max(4.0);
            prices.omen_dextral_crystallisation =
                (prices.omen_dextral_crystallisation * 0.4).max(4.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_astrids_creativity = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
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
                    vec![mk_tier(1, 30, 1_500.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Junk Suffix",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 30, 1_500.0, 0.0, LichTarget::None)],
                ),
            ];
            p.essences = vec![
                EssenceSpec {
                    id: "alloy_spell_p".to_owned(),
                    name_en: "Perfect Essence of Sorcery".to_owned(),
                    name_ru: "Perfect Essence of Sorcery".to_owned(),
                    mode: EssenceMode::ReplaceOnRare,
                    target_mod_group: 10,
                    target_tier: 1,
                    alt_targets: Vec::new(),
                    target_roll_class: None,
                    is_abyss_mark: false,
                    max_quality_bonus: 0,
                    price: 12.0 * regime.white_base_mult(),
                },
                EssenceSpec {
                    id: "alloy_cast_s".to_owned(),
                    name_en: "Perfect Essence of Alacrity".to_owned(),
                    name_ru: "Perfect Essence of Alacrity".to_owned(),
                    mode: EssenceMode::ReplaceOnRare,
                    target_mod_group: 20,
                    target_tier: 1,
                    alt_targets: Vec::new(),
                    target_roll_class: None,
                    is_abyss_mark: false,
                    max_quality_bonus: 0,
                    price: 12.0 * regime.white_base_mult(),
                },
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: "rare_2junk_astrid".to_owned(),
                name_en: "Rare 2-Junk Socketable".to_owned(),
                name_ru: "Rare 2-Junk Socketable".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    StartingAffixSpec {
                        mod_group: 90,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 91,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                ],
                price: 0.0,
                repeatable: false,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::UsableSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch11_astrid_dual_alloy/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 11b (Focused): Pure `Crystallisation` (`Sinistral Crystallisation + Essence`) optimal.
        // Rare with 2 finished rare Suffixes + 1 junk Prefix needing an Essence Prefix, with 3 high-weight
        // junk suffixes in the pool so losing a Suffix to plain Essence is genuinely expensive to recover.
        {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.omen_sinistral_crystallisation = (12.0 * mult).max(4.0);
            prices.omen_dextral_crystallisation = (12.0 * mult).max(4.0);
            prices.annul = (35.0 * mult).max(12.0);
            prices.omen_sinistral_annul = (70.0 * mult).max(25.0);
            prices.chaos = (15.0 * mult).max(5.0);
            prices.exalted = (5.0 * mult).max(2.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "Essence Goal Prefix",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 80, 0.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "Finished Rare Suffix 1",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 40.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    21,
                    vec![21],
                    "Finished Rare Suffix 2",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 40.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Junk Prefix",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Junk Suffix A",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    92,
                    vec![92],
                    "Junk Suffix B",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    93,
                    vec![93],
                    "Junk Suffix C",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 70, 2_000.0, 0.0, LichTarget::None)],
                ),
            ];
            p.essences = vec![EssenceSpec {
                id: "ess_cryst_p1".to_owned(),
                name_en: "Perfect Essence of Sorcery".to_owned(),
                name_ru: "Perfect Essence of Sorcery".to_owned(),
                mode: EssenceMode::ReplaceOnRare,
                target_mod_group: 10,
                target_tier: 1,
                alt_targets: Vec::new(),
                target_roll_class: None,
                is_abyss_mark: false,
                max_quality_bonus: 0,
                price: 15.0 * mult,
            }];
            p.entry_bases = vec![EntryBaseOffer {
                id: "cryst_2s_1junkp".to_owned(),
                name_en: "Finished-Suffixes Crystallisation Base".to_owned(),
                name_ru: "Finished-Suffixes Crystallisation Base".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    StartingAffixSpec {
                        mod_group: 90,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 20,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 21,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                ],
                price: 0.0,
                repeatable: false,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1), mk_req(21, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch11_crystallisation/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 12 (Focused): Greater + Side Exalt (with Perfect Exalt saving), Catalysing, Homogenising
        {
            let mut prices = base_prices.clone();
            prices.perfect_exalted = (85.0 * regime.white_base_mult()).max(40.0);
            prices.omen_greater_exalt = (12.0 * regime.white_base_mult()).max(3.0);
            prices.omen_sinistral_exalt = (10.0 * regime.white_base_mult()).max(2.0);
            prices.omen_dextral_exalt = (10.0 * regime.white_base_mult()).max(2.0);
            prices.omen_catalysing_exalt = (8.0 * regime.white_base_mult()).max(2.0);
            prices.omen_homogenising_exalt = (15.0 * regime.white_base_mult()).max(3.0);
            let caster_bit = CatalystKind::Caster.tag_bit();
            let life_bit = CatalystKind::Life.tag_bit();
            let mut p = empty_fixture_pool(prices);
            p.allow_catalysing = true;
            p.allow_homogenising = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "Ring Life P1",
                    AffixSlot::Prefix,
                    life_bit,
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
                    "Ring Low Junk P",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 20, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Ring Low Junk S",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 20, 4_000.0, 0.0, LichTarget::None)],
                ),
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: "ring_frac_caster".to_owned(),
                name_en: "Fractured Caster Ring".to_owned(),
                name_ru: "Fractured Caster Ring".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 20,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 120.0 * regime.white_base_mult(),
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CannotSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch12_greater_catalysing_homog/{rl}"),
                item_class: "Ring".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 12b (Focused): Pure `GreaterExalt` optimal (2-slot Perfect Exalt savings).
        // Multiple ilvl-42 junk groups per side brick regular/Greater Exalt, so Perfect Exalt (min_ilvl 50)
        // is required and `Omen of Greater Exaltation + Perfect Exalt` saves nearly a full Perfect Exalt!
        {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.exalted = (30.0 * mult).max(12.0);
            prices.greater_exalted = (45.0 * mult).max(18.0);
            prices.perfect_exalted = (60.0 * mult).max(25.0);
            prices.omen_greater_exalt = (4.0 * mult).max(1.5);
            prices.omen_sinistral_exalt = (50.0 * mult).max(20.0);
            prices.omen_dextral_exalt = (50.0 * mult).max(20.0);
            prices.chaos = (45.0 * mult).max(18.0);
            prices.greater_chaos = (90.0 * mult).max(40.0);
            prices.perfect_chaos = (220.0 * mult).max(100.0);
            prices.annul = (75.0 * mult).max(30.0);
            let mut p = empty_fixture_pool(prices);
            p.allow_desecration = false;
            p.allow_fracturing = false;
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
                    20,
                    vec![20],
                    "Goal S1",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 500.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Mid-Low Junk P1",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 42, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    94,
                    vec![94],
                    "Mid-Low Junk P2",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 42, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Mid-Low Junk S1",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 42, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    95,
                    vec![95],
                    "Mid-Low Junk S2",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 42, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    96,
                    vec![96],
                    "Mid-Low Junk S3",
                    AffixSlot::Suffix,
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
                    93,
                    vec![93],
                    "High Junk S",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 70, 100.0, 0.0, LichTarget::None)],
                ),
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: "greater_exalt_start".to_owned(),
                name_en: "Fractured P1 Rare".to_owned(),
                name_ru: "Fractured P1 Rare".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 500.0 * mult,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch12_greater_exalt/{rl}"),
                item_class: "Bow".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 12c (Focused): `GreaterSideExalt` + `SideExalt` (RomanRebel route: 2 open prefixes,
        // 3 high-ilvl suffix junk mods make unfiltered Greater Exaltation wasteful, while 2 ilvl-42 prefix
        // junk mods brick regular/Greater Exalt so `Greater + Sinistral + Perfect Exalt` is optimal!).
        {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.exalted = (30.0 * mult).max(12.0);
            prices.greater_exalted = (45.0 * mult).max(18.0);
            prices.perfect_exalted = (60.0 * mult).max(25.0);
            prices.omen_greater_exalt = (4.0 * mult).max(1.5);
            prices.omen_sinistral_exalt = (6.0 * mult).max(2.0);
            prices.omen_dextral_exalt = (6.0 * mult).max(2.0);
            prices.chaos = (45.0 * mult).max(18.0);
            prices.greater_chaos = (90.0 * mult).max(40.0);
            prices.perfect_chaos = (220.0 * mult).max(100.0);
            prices.annul = (75.0 * mult).max(30.0);
            let mut p = empty_fixture_pool(prices);
            p.allow_desecration = false;
            p.allow_fracturing = false;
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
                    "Mid-Low Junk P1",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 42, 4_000.0, 0.0, LichTarget::None)],
                ),
                mk_family(
                    94,
                    vec![94],
                    "Mid-Low Junk P2",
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
                id: "greater_side_start".to_owned(),
                name_en: "Fractured P1 Prefix-Stack Base".to_owned(),
                name_ru: "Fractured P1 Prefix-Stack Base".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 500.0 * mult,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(12, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch12_greater_side_exalt/{rl}"),
                item_class: "Bow".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 12d (Focused): `Fracture` orb optimal on 4-mod Rare with 1 ultra-rare goal mod + 3 junk!
        {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.fracturing = (25.0 * mult).max(10.0);
            prices.chaos = (3.0 * mult).max(1.0);
            prices.exalted = (2.0 * mult).max(1.0);
            prices.annul = (40.0 * mult).max(15.0);
            prices.omen_sinistral_annul = (100.0 * mult).max(35.0);
            prices.omen_dextral_annul = (100.0 * mult).max(35.0);
            prices.omen_sinistral_erasure = (120.0 * mult).max(40.0);
            prices.omen_dextral_erasure = (120.0 * mult).max(40.0);
            let mut p = empty_fixture_pool(prices);
            p.allow_desecration = false;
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
                id: "frac_cand_4mod".to_owned(),
                name_en: "4-Mod Fracture Candidate".to_owned(),
                name_ru: "4-Mod Fracture Candidate".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 90,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 92,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 91,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                ],
                price: 60.0 * mult,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch12_fracture_rare/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 13 (Focused): Real PoE 2 `Hinekora's Lock` (Blessed, Divine, Light+Annul resets & joint preview)
        for (mode_idx, (mode_label, has_implicit, use_desec_start)) in [
            ("blessed", true, false),
            ("divine", false, false),
            ("light_annul", false, true),
        ]
        .into_iter()
        .enumerate()
        {
            let mut prices = base_prices.clone();
            prices.hinekoras_lock = (35.0 * regime.white_base_mult()).max(10.0);
            prices.blessed_orb = 1.0;
            prices.divine = (25.0 * regime.white_base_mult()).max(10.0);
            prices.omen_light = (20.0 * regime.white_base_mult()).max(8.0);
            prices.fracturing = (120.0 * regime.white_base_mult()).max(40.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_hinekora_lock = true;
            p.allow_fracturing = true;
            p.allow_desecration = use_desec_start;
            p.has_rerollable_implicit = has_implicit;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "Lock Goal P1",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 80, 200.0, 200.0, LichTarget::None)],
                ),
                mk_family(
                    11,
                    vec![11],
                    "Lock Goal P2",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 80, 200.0, 200.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "Lock Goal S1",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 80, 200.0, 200.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Lock Junk P",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 30, 1_000.0, 300.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Lock Junk S",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 30, 1_000.0, 300.0, LichTarget::None)],
                ),
            ];
            let mut start_affixes = vec![
                StartingAffixSpec {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                },
                StartingAffixSpec {
                    mod_group: 11,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
            ];
            if use_desec_start {
                start_affixes.push(StartingAffixSpec {
                    mod_group: 91,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    is_crafted: false,
                });
            } else {
                start_affixes.push(StartingAffixSpec {
                    mod_group: 91,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                });
            }
            p.entry_bases = vec![EntryBaseOffer {
                id: format!("lock_start_{mode_idx}"),
                name_en: format!("Lock Start ({mode_label})"),
                name_ru: format!("Lock Start ({mode_label})"),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: start_affixes,
                price: 0.0,
                repeatable: false,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CannotSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(11, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch13_lock_{mode_label}/{rl}"),
                item_class: "Amulet".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 14 (Focused): `Omen of Putrefaction` (both 6-unveil AND fractured-preserve!)
        for (putr_label, with_fractured) in [("6unveil", false), ("frac_preserve", true)] {
            let mut prices = base_prices.clone();
            prices.omen_putrefaction = (4.0 * regime.white_base_mult()).max(2.0);
            prices.abyssal_bone = 2.0;
            prices.exalted = 25.0;
            prices.chaos = 25.0;
            prices.annul = 40.0;
            let mut p = empty_fixture_pool(prices);
            p.allow_putrefaction = true;
            p.allow_desecration = true;
            p.allow_fracturing = false;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "Putr Goal P1",
                    AffixSlot::Prefix,
                    0b1,
                    vec![mk_tier(1, 78, 300.0, 300.0, LichTarget::None)],
                ),
                mk_family(
                    20,
                    vec![20],
                    "Putr Goal S1",
                    AffixSlot::Suffix,
                    0b10,
                    vec![mk_tier(1, 78, 300.0, 300.0, LichTarget::None)],
                ),
                mk_family(
                    90,
                    vec![90],
                    "Putr Junk P",
                    AffixSlot::Prefix,
                    0,
                    vec![mk_tier(1, 30, 900.0, 300.0, LichTarget::None)],
                ),
                mk_family(
                    91,
                    vec![91],
                    "Putr Junk S",
                    AffixSlot::Suffix,
                    0,
                    vec![mk_tier(1, 30, 900.0, 300.0, LichTarget::None)],
                ),
            ];
            let entry = if with_fractured {
                EntryBaseOffer {
                    id: "putr_frac_p1".to_owned(),
                    name_en: "Fractured P1 Rare".to_owned(),
                    name_ru: "Fractured P1 Rare".to_owned(),
                    kind: EntryBaseKind::PartialBase,
                    rarity: Rarity::Rare,
                    affixes: vec![StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Fractured,
                        is_crafted: false,
                    }],
                    price: 15.0 * regime.white_base_mult(),
                    repeatable: true,
                    requires_trade: false,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                }
            } else {
                EntryBaseOffer {
                    id: "putr_rare_empty".to_owned(),
                    name_en: "Cheap Rare Base".to_owned(),
                    name_ru: "Cheap Rare Base".to_owned(),
                    kind: EntryBaseKind::WhiteBase,
                    rarity: Rarity::Rare,
                    affixes: vec![],
                    price: 5.0 * regime.white_base_mult(),
                    repeatable: true,
                    requires_trade: false,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                }
            };
            p.entry_bases = vec![entry];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch14_putrefaction_{putr_label}/{rl}"),
                item_class: "Body Armour".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 15 (Focused): `Omen of Sanctification` (beyond-cap non-fractured push)
        // without Lock so plain `sanctify_divine` is directly optimal!
        {
            let mut prices = base_prices.clone();
            prices.omen_sanctification = (50.0 * regime.white_base_mult()).max(15.0);
            prices.divine = (30.0 * regime.white_base_mult()).max(10.0);
            let mut p = empty_fixture_pool(prices);
            p.allow_sanctification = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
            p.families = vec![
                mk_family(
                    10,
                    vec![10],
                    "Beyond-Cap Spell",
                    AffixSlot::Prefix,
                    0b1,
                    vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 80,
                        weight: 300.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![0.5, 0.5],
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
                    vec![mk_tier(1, 30, 800.0, 0.0, LichTarget::None)],
                ),
            ];
            p.entry_bases = vec![EntryBaseOffer {
                id: "sanc_ready_rare".to_owned(),
                name_en: "Sanctify-Ready Rare".to_owned(),
                name_ru: "Sanctify-Ready Rare".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                }],
                price: 50.0 * regime.white_base_mult(),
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
            out.push(CraftProblem {
                name: format!("Meta/arch15_sanctify_divine/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p.clone(),
                config: cfg.clone(),
                is_focused_fixture: true,
            });
            // Sibling Lock+Sanctify fixture so both `Sanctify` AND `LockPreview` get exact targets!
            p.allow_hinekora_lock = true;
            p.prices.hinekoras_lock = (30.0 * regime.white_base_mult()).max(10.0);
            out.push(CraftProblem {
                name: format!("Meta/arch13_lock_sanctify/{rl}"),
                item_class: "Wand".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 15b (Focused): Pure `Divine` roll-class push (`keep_base = true`, all 4 rare goal
        // mods already present, 1 goal mod at `roll_class = 0` needing `min_roll_class = 1`).
        {
            let mult = regime.white_base_mult();
            let mut prices = base_prices.clone();
            prices.divine = (18.0 * mult).max(6.0);
            prices.annul = (25.0 * mult).max(10.0);
            prices.chaos = (5.0 * mult).max(2.0);
            let mut p = empty_fixture_pool(prices);
            p.keep_base = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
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
                    StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 11,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 20,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 21,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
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
            out.push(CraftProblem {
                name: format!("Meta/arch15_divine_roll_push/{rl}"),
                item_class: "Quiver".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }

        // Archetype 15c (Focused): `Vaal Orb` / `Omen of Corruption` gamble on cheap 3-mod brick
        {
            let mut prices = base_prices;
            prices.vaal_orb = 1.0;
            prices.omen_corruption = 3.0;
            prices.chaos = 50.0;
            prices.exalted = 50.0;
            prices.annul = 50.0;
            let mut p = empty_fixture_pool(prices);
            p.allow_vaal = true;
            p.allow_legacy_omens = true;
            p.allow_desecration = false;
            p.allow_fracturing = false;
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
                    StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Fractured,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 90,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    StartingAffixSpec {
                        mod_group: 91,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                ],
                price: 2.0 * regime.white_base_mult(),
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CannotSocket,
            }];
            p.goal.required = vec![mk_req(10, 1, 1), mk_req(20, 1, 1)];
            out.push(CraftProblem {
                name: format!("Meta/arch15_vaal_corruption/{rl}"),
                item_class: "Quiver".to_owned(),
                pool: p,
                config: cfg.clone(),
                is_focused_fixture: true,
            });
        }
    }

    out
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
            ("Wand", &["Withered", "Galvanic", "Attuned"], 2),
            ("Bow", &["Dualstring", "Warmonger"], 1),
            ("Quiver", &["Visceral", "Volant", "Broadhead"], 1),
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
            ("Quiver", &["Visceral", "Volant", "Broadhead"], 2),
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

            // 15 crafting archetypes per (base, regime) covering all PoE 2 0.5.5 meta mechanics!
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
                            is_focused_fixture: false,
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
                                allow_essence_equivalents: false,
                            },
                            SolveModReqInput {
                                mod_group: ss[0].0.mod_group,
                                min_tier: ss[0].1,
                                max_tier: ss[0].2,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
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
                                allow_essence_equivalents: false,
                            },
                            SolveModReqInput {
                                mod_group: ss[0].0.mod_group,
                                min_tier: ss[0].1,
                                max_tier: ss[0].2,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
                            },
                        ];
                        req.entry_offers.push(CustomEntryOfferInput {
                            id: "frac_p0".to_owned(),
                            name_en: format!("Fractured {}", ps[0].0.label_en),
                            name_ru: format!("Раскол {}", ps[0].0.label_ru),
                            kind: EntryBaseKind::PartialBase,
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
                            allow_essence_equivalents: false,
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
                                    allow_essence_equivalents: false,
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

                // Archetype 4: 2-mod with Astrid's Creativity enabled (socketable classes)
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
                                allow_essence_equivalents: false,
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
                                allow_essence_equivalents: false,
                            })
                            .collect();
                        req.entry_offers.push(CustomEntryOfferInput {
                            id: "frac_s0".to_owned(),
                            name_en: format!("Fractured {}", ss[0].0.label_en),
                            name_ru: format!("Раскол {}", ss[0].0.label_ru),
                            kind: EntryBaseKind::PartialBase,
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

                // Archetype 6: Desecration-exclusive mod + 1 standard mod (Desecration + Lich + Light + Echo)
                if !desec_fams.is_empty() && (r_idx % 2 == 1 || class_id == "Quiver") {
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
                                allow_essence_equivalents: false,
                            },
                            SolveModReqInput {
                                mod_group: ds[0].0.mod_group,
                                min_tier: ds[0].1,
                                max_tier: ds[0].2,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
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
                                allow_essence_equivalents: false,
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

                // Archetype 8 (Steam): `keep_base` expensive-base repair (Rare Chaos/Whittling/Annul/Light)
                if r_idx % 2 == 0 {
                    let mut excl = HashSet::new();
                    let ps = select_non_conflicting(
                        &prefixes,
                        base.base_id,
                        ilvl,
                        p_off + 1,
                        2,
                        &mut excl,
                    );
                    let ss = select_non_conflicting(
                        &suffixes,
                        base.base_id,
                        ilvl,
                        s_off + 1,
                        2,
                        &mut excl,
                    );
                    if ps.len() == 2 && ss.len() == 2 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.keep_base = true;
                        req.allow_whittling = true;
                        req.allow_desecration = true;
                        req.current_item = Some(CurrentItemInput {
                            rarity: Rarity::Rare,
                            base_id: Some(base.base_id),
                            ilvl: Some(ilvl),
                            affixes: vec![
                                CurrentAffixInput {
                                    mod_group: ps[0].0.mod_group,
                                    tier: ps[0].1,
                                    roll_class: 0,
                                    provenance: Provenance::Normal,
                                    rolled_value: None,
                                    is_crafted: false,
                                    special: AffixSpecial::None,
                                    slot: Some(AffixSlot::Prefix),
                                },
                                CurrentAffixInput {
                                    mod_group: ps[1].0.mod_group,
                                    tier: ps[1].2,
                                    roll_class: 0,
                                    provenance: Provenance::Normal,
                                    rolled_value: None,
                                    is_crafted: false,
                                    special: AffixSpecial::None,
                                    slot: Some(AffixSlot::Prefix),
                                },
                                CurrentAffixInput {
                                    mod_group: ss[1].0.mod_group,
                                    tier: ss[1].2,
                                    roll_class: 0,
                                    provenance: Provenance::Normal,
                                    rolled_value: None,
                                    is_crafted: false,
                                    special: AffixSpecial::None,
                                    slot: Some(AffixSlot::Suffix),
                                },
                            ],
                            corrupted: false,
                            mirrored: false,
                            astrid_socketed: false,
                            has_open_augment_socket: false,
                            can_add_augment_socket: item_class_supports_astrid(class_id),
                            augment_socket_slots: None,
                            quality: 0,
                            catalyst_type: None,
                            lock_seed: None,
                        });
                        req.required = vec![
                            SolveModReqInput {
                                mod_group: ps[0].0.mod_group,
                                min_tier: ps[0].1,
                                max_tier: ps[0].2,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
                            },
                            SolveModReqInput {
                                mod_group: ss[0].0.mod_group,
                                min_tier: ss[0].1,
                                max_tier: ss[0].2,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
                            },
                        ];
                        push_if_valid(
                            format!(
                                "{class_id}/{}/arch8_keep_base_repair/{}",
                                base.name_en,
                                regime.label()
                            ),
                            req,
                        );
                    }
                }

                // Archetype 12 (Steam): Ring/Amulet Catalysing + Homogenising + Greater Side Exalt
                if item_class_supports_catalysing(class_id) {
                    let mut excl = HashSet::new();
                    let ps = select_non_conflicting(
                        &prefixes,
                        base.base_id,
                        ilvl,
                        p_off + 2,
                        2,
                        &mut excl,
                    );
                    let ss = select_non_conflicting(
                        &suffixes,
                        base.base_id,
                        ilvl,
                        s_off + 2,
                        1,
                        &mut excl,
                    );
                    if ps.len() == 2 && ss.len() == 1 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.allow_catalysing = true;
                        req.allow_homogenising = r_idx % 2 == 1;
                        req.required = ps
                            .iter()
                            .chain(ss.iter())
                            .map(|&(f, min_t, max_t)| SolveModReqInput {
                                mod_group: f.mod_group,
                                min_tier: min_t,
                                max_tier: max_t,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
                            })
                            .collect();
                        req.entry_offers.push(CustomEntryOfferInput {
                            id: "frac_ring_s0".to_owned(),
                            name_en: format!("Fractured {}", ss[0].0.label_en),
                            name_ru: format!("Раскол {}", ss[0].0.label_ru),
                            kind: EntryBaseKind::PartialBase,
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
                            price_ex: 140.0 * regime.white_base_mult(),
                            repeatable: true,
                            astrid_socketed: false,
                            has_open_augment_socket: false,
                            can_add_augment_socket: false,
                            corrupted: false,
                            mirrored: false,
                        });
                        push_if_valid(
                            format!(
                                "{class_id}/{}/arch12_cat_homog/{}",
                                base.name_en,
                                regime.label()
                            ),
                            req,
                        );
                    }
                }

                // Archetype 14 (Steam): `Omen of Putrefaction` + Desecration
                if r_idx % 2 == 1 && (!quick || class_id == "Body Armour" || class_id == "Wand") {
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
                        s_off + 1,
                        1,
                        &mut excl,
                    );
                    if ps.len() == 1 && ss.len() == 1 {
                        let mut req = base_req(class_id, ilvl, max_states, regime);
                        req.allow_desecration = true;
                        req.allow_putrefaction = true;
                        req.required = vec![
                            SolveModReqInput {
                                mod_group: ps[0].0.mod_group,
                                min_tier: ps[0].1,
                                max_tier: ps[0].2,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
                            },
                            SolveModReqInput {
                                mod_group: ss[0].0.mod_group,
                                min_tier: ss[0].1,
                                max_tier: ss[0].2,
                                min_roll_value: None,
                                allow_essence_equivalents: false,
                            },
                        ];
                        push_if_valid(
                            format!(
                                "{class_id}/{}/arch14_putrefaction/{}",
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

    // Append focused exact 0.5.5 meta-craft fixtures across all active regimes (Archetypes 8-15).
    problems.extend(build_focused_meta_fixtures(regimes, max_states));
    problems
}

struct AbEvalOutcome {
    states: usize,
    ms: u128,
    l_val: Option<f64>,
    u_val: f64,
    gap: Option<f64>,
    truncated: bool,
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
    // Unlimited wall clock so ON/OFF compare purely at the same state budget.
    cfg.max_build_ms = 0;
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
        truncated: built.truncated,
        scored: built.neural_stats.states_scored,
        reranks: built.neural_stats.fringe_reranks,
    })
}

/// Feature-collision diagnostic: groups bit-identical feature vectors across all splits and counts
/// groups whose exact `V*` targets disagree by `|dV_log| > 0.1` (unlearnable from 96 inputs),
/// overall and restricted to states holding a Desecrated affix (`features[21]`).
fn print_feature_collisions(
    train: &[TrainingSample],
    val: &[TrainingSample],
    test: &[TrainingSample],
) {
    let mut groups: std::collections::HashMap<[u32; CRAFT_NET_INPUT_DIM], (f32, f32, usize)> =
        std::collections::HashMap::new();
    for s in train.iter().chain(val).chain(test) {
        let mut key = [0u32; CRAFT_NET_INPUT_DIM];
        for (dst, &v) in key.iter_mut().zip(s.features.iter()) {
            *dst = v.to_bits();
        }
        let e = groups
            .entry(key)
            .or_insert((s.target_v_log, s.target_v_log, 0));
        e.0 = e.0.min(s.target_v_log);
        e.1 = e.1.max(s.target_v_log);
        e.2 += 1;
    }
    let (mut all_s, mut all_c, mut des_s, mut des_c) = (0usize, 0usize, 0usize, 0usize);
    for (key, &(lo, hi, n)) in &groups {
        let collide = hi - lo > 0.1;
        all_s += n;
        if collide {
            all_c += n;
        }
        if f32::from_bits(key[21]) > 0.5 {
            des_s += n;
            if collide {
                des_c += n;
            }
        }
    }
    let pct = |c: usize, n: usize| {
        if n == 0 {
            0.0
        } else {
            100.0 * c as f64 / n as f64
        }
    };
    println!(
        "[diag] feature collisions |dV_log|>0.1 (rows in conflicting groups): all={all_c}/{all_s} ({:.2}%) any_desecrated={des_c}/{des_s} ({:.2}%)",
        pct(all_c, all_s),
        pct(des_c, des_s)
    );
}

fn benchmark_single_inference_ns(net: &CraftNet, samples: &[TrainingSample]) -> f64 {
    let iters = 100_000usize;
    let fallback = [0.25f32; CRAFT_NET_INPUT_DIM];
    let t0 = Instant::now();
    let mut acc = 0.0f32;
    for i in 0..iters {
        let feat = samples
            .get(i % samples.len().max(1))
            .map_or(&fallback, |s| &s.features);
        let out = black_box(net.infer(black_box(feat)));
        acc += out.v_log;
    }
    let elapsed_ns = t0.elapsed().as_nanos() as f64;
    let _ = black_box(acc);
    elapsed_ns / (iters as f64)
}

fn print_per_family_coverage(
    net: &CraftNet,
    train_samples: &[TrainingSample],
    eval_samples: &[TrainingSample],
    eval_label: &str,
) {
    let mut train_opt = [0usize; CRAFT_NET_ACTION_FAMILIES];
    let mut train_legal = [0usize; CRAFT_NET_ACTION_FAMILIES];
    for s in train_samples {
        for a in 0..CRAFT_NET_ACTION_FAMILIES {
            if s.action_mask[a] {
                train_legal[a] += 1;
            }
            if s.target_action_probs[a] > 0.5 {
                train_opt[a] += 1;
            }
        }
    }

    let mut eval_opt = [0usize; CRAFT_NET_ACTION_FAMILIES];
    let mut eval_top1_hit = [0usize; CRAFT_NET_ACTION_FAMILIES];
    for s in eval_samples {
        let out = net.infer(&s.features);
        let mut best_a = None;
        let mut best_l = f32::NEG_INFINITY;
        let mut opt_a = None;
        for a in 0..CRAFT_NET_ACTION_FAMILIES {
            if s.action_mask[a] && out.action_logits[a] > best_l {
                best_l = out.action_logits[a];
                best_a = Some(a);
            }
            if s.target_action_probs[a] > 0.5 {
                opt_a = Some(a);
            }
        }
        if let Some(oa) = opt_a {
            eval_opt[oa] += 1;
            if best_a == Some(oa) {
                eval_top1_hit[oa] += 1;
            }
        }
    }

    let covered_legal = train_legal.iter().filter(|&&c| c > 0).count();
    let covered_opt = train_opt.iter().filter(|&&c| c > 0).count();
    println!(
        "\n[train_craft_net] Per-Family Coverage ({CRAFT_NET_ACTION_FAMILIES} families | legal_seen={covered_legal}/{CRAFT_NET_ACTION_FAMILIES} | opt_seen={covered_opt}/{CRAFT_NET_ACTION_FAMILIES} | eval={eval_label}):"
    );
    println!(
        "  {:>2} {:<18} | {:>9} | {:>9} | {:>9} | {:>9}",
        "Id", "Family", "TrLegal", "TrOpt", "EvOpt", "EvTop1%"
    );
    for fam in NeuralActionFamily::ALL {
        let i = fam.index();
        let acc_str = if eval_opt[i] > 0 {
            format!(
                "{:7.1}%",
                100.0 * (eval_top1_hit[i] as f64) / (eval_opt[i] as f64)
            )
        } else {
            "     N/A".to_owned()
        };
        println!(
            "  {:>2} {:<18} | {:>9} | {:>9} | {:>9} | {:>9}",
            i,
            fam.name(),
            train_legal[i],
            train_opt[i],
            eval_opt[i],
            acc_str
        );
    }
}

type GoalReqKey = (u16, u8, u8, u8);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SampleKey {
    features_bits: [u32; CRAFT_NET_INPUT_DIM],
    v_target_bits: u32,
    opt_family: u8,
    legal_mask: u32,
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
        "[train_craft_net] CraftNet v{CRAFT_NET_VERSION} ({CRAFT_NET_INPUT_DIM} -> 128 -> 128 -> 1 + {CRAFT_NET_ACTION_FAMILIES}) | DB {} snapshot #{} ({}) | bases={} mods={} weights={}",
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
    let focused_count = unique_problems
        .iter()
        .filter(|p| p.is_focused_fixture)
        .count();

    // Strict whole-group 3-way split: 70% Train / 15% Val (checkpoint selection) / 15% Held-Out Test.
    // - Steam problems are grouped by canonical `(item_class, goal_signature)` so identical
    //   class/goal MDPs never straddle splits.
    // - Focused fixtures group coupled variants (e.g. `arch13_lock_blessed` / `arch13_lock_divine` /
    //   `arch13_lock_light_annul`, `arch9_whittling_*`, `arch14_putrefaction_*`) by archetype family
    //   and split cleanly across economy regimes so coupled variants in the same regime ALWAYS land
    //   in the same split while every mechanic family appears across Train, Val, and Held-Out Test.
    let mut train_problems = Vec::new();
    let mut val_problems = Vec::new();
    let mut test_problems = Vec::new();

    let canonical_goal_sig = |prob: &CraftProblem| -> String {
        let mut reqs: Vec<GoalReqKey> = prob
            .pool
            .goal
            .required
            .iter()
            .map(|r| (r.mod_group, r.min_tier, r.max_tier, r.min_roll_class))
            .collect();
        reqs.sort_unstable();
        let mut grps: Vec<(u8, Vec<GoalReqKey>)> = prob
            .pool
            .goal
            .groups
            .iter()
            .map(|g| {
                let mut gr: Vec<GoalReqKey> = g
                    .requirements
                    .iter()
                    .map(|r| (r.mod_group, r.min_tier, r.max_tier, r.min_roll_class))
                    .collect();
                gr.sort_unstable();
                (g.required_count, gr)
            })
            .collect();
        grps.sort_unstable();
        format!("{}|{reqs:?}|{grps:?}", prob.item_class)
    };

    let focused_family_group = |name: &str| -> (String, String) {
        let (prefix, regime) = name
            .rsplit_once('/')
            .map_or((name, "default"), |(p, r)| (p, r));
        let fam = if prefix.starts_with("Meta/arch13_lock") {
            "Meta/arch13_lock".to_owned()
        } else if prefix.starts_with("Meta/arch9_whittling") {
            "Meta/arch9_whittling".to_owned()
        } else if prefix.starts_with("Meta/arch14_putrefaction") {
            "Meta/arch14_putrefaction".to_owned()
        } else if prefix.starts_with("Meta/arch10b_overlap") {
            "Meta/arch10b_overlap".to_owned()
        } else {
            prefix.to_owned()
        };
        (fam, regime.to_owned())
    };

    let mut steam_by_goal: std::collections::BTreeMap<String, Vec<CraftProblem>> =
        std::collections::BTreeMap::new();
    let mut focused_by_fam: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<String, Vec<CraftProblem>>,
    > = std::collections::BTreeMap::new();
    for prob in unique_problems {
        if prob.is_focused_fixture {
            let (fam, regime) = focused_family_group(&prob.name);
            focused_by_fam
                .entry(fam)
                .or_default()
                .entry(regime)
                .or_default()
                .push(prob);
        } else {
            let key = canonical_goal_sig(&prob);
            steam_by_goal.entry(key).or_default().push(prob);
        }
    }
    for (grp_idx, (_goal_sig, group)) in steam_by_goal.into_iter().enumerate() {
        match grp_idx % 20 {
            0 | 7 | 14 => val_problems.extend(group),
            3 | 10 | 17 => test_problems.extend(group),
            _ => train_problems.extend(group),
        }
    }
    for (fam_idx, (_fam, by_regime)) in focused_by_fam.into_iter().enumerate() {
        let len = by_regime.len();
        if len >= 3 {
            let val_pos = fam_idx % len;
            let test_pos = (fam_idx + 2) % len;
            for (pos, (_regime, probs)) in by_regime.into_iter().enumerate() {
                if pos == val_pos {
                    val_problems.extend(probs);
                } else if pos == test_pos {
                    test_problems.extend(probs);
                } else {
                    train_problems.extend(probs);
                }
            }
        } else {
            for (pos, (_regime, probs)) in by_regime.into_iter().enumerate() {
                if pos == 0 {
                    train_problems.extend(probs);
                } else if fam_idx % 2 == 0 {
                    val_problems.extend(probs);
                } else {
                    test_problems.extend(probs);
                }
            }
        }
    }
    println!(
        "[train_craft_net] Split: classes={} unique={} (steam={} focused={} dedup_dropped={}) train={} val={} heldout_test={} | config: epochs={} batch_size={} max_states={} max_samples_per_problem={} threads={}",
        num_classes,
        train_problems.len() + val_problems.len() + test_problems.len(),
        (train_problems.len() + val_problems.len() + test_problems.len())
            .saturating_sub(focused_count),
        focused_count,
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

    let bench_fixtures = build_focused_bench_fixtures(args.max_states);
    if args.bench_only {
        if let Some(ref w) = args.weights_path {
            let net = CraftNet::from_bytes(&std::fs::read(w)?)?;
            let _ = CraftNet::set_runtime_override(net);
            println!("[train_craft_net] Bench weights: {}", w.display());
        } else {
            println!("[train_craft_net] Bench weights: embedded asset");
        }
        let bench = bench_problem_list(&test_problems, &bench_fixtures, args.quick);
        run_ab_bench(&bench, args.bench_states, args.bench_csv.as_deref())?;
        let diag_probs = overlap_diag_problems([
            &train_problems,
            &val_problems,
            &test_problems,
            &bench_fixtures,
        ]);
        pool.install(|| overlap_diag(&diag_probs, args.max_samples_per_problem, args.bench_states));
        return Ok(());
    }

    // Build a weight-matched focused-pool approximation for offline Steam training/validation so
    // every training MDP expands 100% completely (`fully_expanded == true`, exact Bellman `V*(s)`
    // & `pi*(s)`). Compact focused meta fixtures stay unmodified; Steam A/B runs on unmodified pools.
    let make_exact_training_pool = |prob: &CraftProblem| -> CraftPool {
        if prob.is_focused_fixture {
            return prob.pool.clone();
        }
        let mut p = prob.pool.clone();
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
        if p.current_item.is_some() {
            for a in &p.current_item_affixes {
                required_groups.insert(a.mod_group);
            }
        }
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
                p.families[idx].tiers.retain(|t| {
                    t.ilvl_req <= p.item_ilvl && (t.weight > 0.0 || t.desecration_weight > 0.0)
                });
                for t in &mut p.families[idx].tiers {
                    t.weight *= norm_scale;
                }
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
    let (
        train_exact_probs,
        train_samples,
        val_exact_probs,
        mut val_samples,
        test_exact_probs,
        mut test_samples,
    ): (
        usize,
        Vec<TrainingSample>,
        usize,
        Vec<TrainingSample>,
        usize,
        Vec<TrainingSample>,
    ) = pool.install(|| {
        let tr_per: Vec<Vec<TrainingSample>> = train_problems
            .par_iter()
            .map(|p| {
                let ep = make_exact_training_pool(p);
                extract_training_samples(&ep, &p.config, max_per).unwrap_or_default()
            })
            .collect();
        let tr_exact = tr_per.iter().filter(|v| !v.is_empty()).count();
        let tr: Vec<TrainingSample> = tr_per.into_iter().flatten().collect();

        let va_per: Vec<Vec<TrainingSample>> = val_problems
            .par_iter()
            .map(|p| {
                let ep = make_exact_training_pool(p);
                extract_training_samples(&ep, &p.config, max_per).unwrap_or_default()
            })
            .collect();
        let va_exact = va_per.iter().filter(|v| !v.is_empty()).count();
        let va: Vec<TrainingSample> = va_per.into_iter().flatten().collect();

        let holdout_per: Vec<Vec<TrainingSample>> = test_problems
            .par_iter()
            .map(|p| {
                let ep = make_exact_training_pool(p);
                extract_training_samples(&ep, &p.config, max_per).unwrap_or_default()
            })
            .collect();
        let holdout_exact = holdout_per.iter().filter(|v| !v.is_empty()).count();
        let holdout: Vec<TrainingSample> = holdout_per.into_iter().flatten().collect();

        (tr_exact, tr, va_exact, va, holdout_exact, holdout)
    });

    // Strict bit-exact sample deduplication & zero-leakage verification across Train / Val / Test.
    let sample_key = |s: &TrainingSample| -> SampleKey {
        let mut features_bits = [0u32; CRAFT_NET_INPUT_DIM];
        for (dst, &v) in features_bits.iter_mut().zip(s.features.iter()) {
            *dst = v.to_bits();
        }
        let opt_family = s
            .target_action_probs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(&a.0)))
            .map_or(0u8, |(i, _)| i as u8);
        let mut legal_mask = 0u32;
        for (i, &allowed) in s.action_mask.iter().enumerate() {
            if allowed {
                legal_mask |= 1u32 << i;
            }
        }
        SampleKey {
            features_bits,
            v_target_bits: s.target_v_log.to_bits(),
            opt_family,
            legal_mask,
        }
    };

    let train_keys: HashSet<SampleKey> = train_samples.iter().map(sample_key).collect();
    let val_before = val_samples.len();
    val_samples.retain(|s| !train_keys.contains(&sample_key(s)));
    let val_filtered = val_before.saturating_sub(val_samples.len());
    let val_keys: HashSet<SampleKey> = val_samples.iter().map(sample_key).collect();
    let test_before = test_samples.len();
    test_samples.retain(|s| {
        let k = sample_key(s);
        !train_keys.contains(&k) && !val_keys.contains(&k)
    });
    let test_filtered = test_before.saturating_sub(test_samples.len());
    let test_keys: HashSet<SampleKey> = test_samples.iter().map(sample_key).collect();

    let train_val_overlap = train_keys.intersection(&val_keys).count();
    let train_test_overlap = train_keys.intersection(&test_keys).count();
    let val_test_overlap = val_keys.intersection(&test_keys).count();
    assert!(
        train_val_overlap == 0 && train_test_overlap == 0 && val_test_overlap == 0,
        "Cross-split sample leakage detected: train_val={train_val_overlap} train_test={train_test_overlap} val_test={val_test_overlap}"
    );

    println!(
        "[train_craft_net] Extracted exact non-truncated Bellman samples in {:.2}s: train={} ({}/{} exact) val={} ({}/{} exact) test={} ({}/{} exact) | leak_overlap=0 (train_val={train_val_overlap} train_test={train_test_overlap} val_test={val_test_overlap} filtered_val={val_filtered} filtered_test={test_filtered})",
        t_extract.elapsed().as_secs_f64(),
        train_samples.len(),
        train_exact_probs,
        train_problems.len(),
        val_samples.len(),
        val_exact_probs,
        val_problems.len(),
        test_samples.len(),
        test_exact_probs,
        test_problems.len()
    );

    if train_samples.is_empty() {
        return Err("Zero exact non-truncated training samples extracted".into());
    }
    print_feature_collisions(&train_samples, &val_samples, &test_samples);

    let train_cfg = TrainConfig {
        epochs: args.epochs,
        batch_size: args.batch_size,
        ..TrainConfig::default()
    };
    let log_stride = if args.epochs <= 25 { 5 } else { 10 };
    let t_train = Instant::now();
    let (trained_net, metrics) = pool.install(|| {
        train_adamw_with_progress(
            &train_samples,
            &val_samples,
            train_cfg,
            |ep, tr_l, va_l, va_mae, va_t1, va_t3| {
                if ep == 1 || ep == args.epochs || ep % log_stride == 0 {
                    println!(
                        "  [epoch {:>3}/{:>3}] train_loss={tr_l:.4}  val_loss={va_l:.4}  val_mae={va_mae:.4}  val_top1={:.2}%  val_top3={:.2}%",
                        ep,
                        args.epochs,
                        va_t1 * 100.0,
                        va_t3 * 100.0
                    );
                }
            },
        )
    });
    let infer_ns = benchmark_single_inference_ns(&trained_net, &val_samples);
    println!(
        "[train_craft_net] Trained CraftNet v{CRAFT_NET_VERSION} in {:.2}s (epochs={}) | single-infer={infer_ns:.1} ns/infer:",
        t_train.elapsed().as_secs_f64(),
        metrics.epochs_trained
    );
    println!(
        "  VAL  : train_loss={:.4}  val_loss={:.4}  val_value_mae={:.4}  val_value_r2={:.4}  val_top1={:.2}%  val_top3={:.2}%",
        metrics.train_loss,
        metrics.val_loss,
        metrics.val_value_mae,
        metrics.val_value_r2,
        metrics.val_top1_acc * 100.0,
        metrics.val_top3_acc * 100.0
    );

    if test_samples.is_empty() {
        print_per_family_coverage(&trained_net, &train_samples, &val_samples, "val");
    } else {
        let (holdout_loss, holdout_mae, holdout_r2, holdout_top1, holdout_top3) =
            pool.install(|| evaluate_samples(&trained_net, &test_samples, &train_cfg));
        println!(
            "  TEST : test_loss={holdout_loss:.4}  test_value_mae={holdout_mae:.4}  test_value_r2={holdout_r2:.4}  test_top1={:.2}%  test_top3={:.2}% (n={})",
            holdout_top1 * 100.0,
            holdout_top3 * 100.0,
            test_samples.len()
        );
        print_per_family_coverage(&trained_net, &train_samples, &test_samples, "heldout_test");
    }

    let model_bytes = trained_net.to_bytes();
    let _ = CraftNet::from_bytes(&model_bytes)?;
    let model_hash = fnv1a64(&model_bytes);
    if let Some(ref out_path) = args.out_path {
        if let Some(parent) = out_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(out_path, &model_bytes)?;
        println!(
            "[train_craft_net] Wrote verified CraftNet v{CRAFT_NET_VERSION}: bytes={} fnv1a64=0x{model_hash:016x} path={}",
            model_bytes.len(),
            out_path.display()
        );
    } else {
        println!(
            "[train_craft_net] Verified in-memory CraftNet v{CRAFT_NET_VERSION}: bytes={} fnv1a64=0x{model_hash:016x}",
            model_bytes.len()
        );
    }

    // Install freshly trained weights in-process for immediate A/B unseen Held-Out Steam benchmark.
    let _ = CraftNet::set_runtime_override(trained_net);

    let bench = bench_problem_list(&test_problems, &bench_fixtures, args.quick);
    run_ab_bench(&bench, args.bench_states, args.bench_csv.as_deref())?;
    let diag_probs = overlap_diag_problems([
        &train_problems,
        &val_problems,
        &test_problems,
        &bench_fixtures,
    ]);
    pool.install(|| overlap_diag(&diag_probs, args.max_samples_per_problem, args.bench_states));
    Ok(())
}

/// Fixed A/B benchmark set: first `6`/`12` held-out Steam problems (deterministic goal-signature
/// split), every held-out focused fixture, and the dedicated out-of-split bench fixtures.
fn bench_problem_list<'a>(
    test_problems: &'a [CraftProblem],
    bench_fixtures: &'a [CraftProblem],
    quick: bool,
) -> Vec<&'a CraftProblem> {
    let bench_limit = if quick { 6 } else { 12 };
    let mut out: Vec<&CraftProblem> = test_problems
        .iter()
        .filter(|p| !p.is_focused_fixture)
        .take(bench_limit)
        .collect();
    out.extend(test_problems.iter().filter(|p| p.is_focused_fixture));
    out.extend(bench_fixtures.iter());
    out
}

fn overlap_diag_problems(lists: [&[CraftProblem]; 4]) -> Vec<&CraftProblem> {
    lists
        .into_iter()
        .flatten()
        .filter(|p| p.name.contains("arch10b") || p.name.starts_with("Bench/"))
        .collect()
}

/// Exact label yield + active-net value MAE split by Desecrated-affix presence (pre/post blocker
/// strip) for Amanamu-overlap problems, plus the neural-guided policy chain on `Bench/` fixtures.
fn overlap_diag(probs: &[&CraftProblem], max_samples: usize, bench_states: usize) {
    let Some(net) = CraftNet::active() else {
        println!("[diag] no active CraftNet");
        return;
    };
    let lines: Vec<String> = probs
        .par_iter()
        .map(|p| {
            let samples = extract_training_samples(&p.pool, &p.config, max_samples).unwrap_or_default();
            let (mut n_pre, mut err_pre, mut n_post, mut err_post) = (0usize, 0.0f64, 0usize, 0.0f64);
            for s in &samples {
                let err = f64::from((net.infer_v_log(&s.features) - s.target_v_log).abs());
                if s.features[21] > 0.5 {
                    n_pre += 1;
                    err_pre += err;
                } else {
                    n_post += 1;
                    err_post += err;
                }
            }
            let mae = |e: f64, n: usize| if n == 0 { f64::NAN } else { e / n as f64 };
            let mut line = format!(
                "[diag] {:<48} samples={:>4} any_desecrated={n_pre:>4} (mae={:.4}) no_desecrated={n_post:>4} (mae={:.4})",
                p.name,
                samples.len(),
                mae(err_pre, n_pre),
                mae(err_post, n_post)
            );
            if p.name.starts_with("Bench/") {
                let mut cfg = p.config.clone();
                cfg.max_states = bench_states;
                cfg.max_build_ms = 0;
                cfg.use_neural_guide = true;
                match solve_wand_craft(&p.pool, &cfg) {
                    Ok(rep) => {
                        if let Some(st) = rep.strategies.first() {
                            // Golden path only: Amanamu blocker must precede the Light strip.
                            let ids: Vec<&str> = st
                                .plan_steps
                                .iter()
                                .filter(|s| !s.is_recovery)
                                .map(|s| s.action_id.as_str())
                                .collect();
                            let ama_at = ids.iter().position(|id| id.contains("amanamu"));
                            let light_at = ids.iter().rposition(|id| *id == "light_annul");
                            let ama = ama_at.is_some();
                            let light = light_at.is_some();
                            let chain = matches!((ama_at, light_at), (Some(a), Some(l)) if a < l);
                            let _ = write!(
                                line,
                                " | guided@{bench_states}: cost={:.2} amanamu={ama} light_annul={light} chain={chain}",
                                st.expected_cost
                            );
                        }
                    }
                    Err(e) => {
                        let _ = write!(line, " | guided solve error: {e}");
                    }
                }
            }
            line
        })
        .collect();
    for l in lines {
        println!("{l}");
    }
}

#[allow(clippy::too_many_lines)]
fn run_ab_bench(
    bench_slice: &[&CraftProblem],
    bench_states: usize,
    csv_path: Option<&Path>,
) -> std::io::Result<()> {
    println!(
        "\n[train_craft_net] A/B Held-Out Benchmark ({} problems, max_states={bench_states}, max_build_ms=0):",
        bench_slice.len()
    );
    let mut csv = String::from(
        "name,budget,off_status,off_states,off_ms,off_u,off_gap,off_trunc,on_status,on_states,on_ms,on_u,on_gap,on_trunc\n",
    );
    println!(
        "{:<40} | {:>13} | {:>11} | {:>15} | {:>15} | {:>17} | {:>5} | {:>7}/{:<4}",
        "Problem",
        "States Off/On",
        "ms Off/On",
        "L Off / On",
        "U Off / On",
        "U-L Off / On",
        "TrO/N",
        "Scored",
        "Rer"
    );
    println!("{}", "-".repeat(146));

    let mut solved_pairs = 0usize;
    let mut err_pairs = 0usize;
    let mut sum_states_off = 0usize;
    let mut sum_states_on = 0usize;
    let mut sum_wall_off = 0u128;
    let mut sum_wall_on = 0u128;
    let mut sum_u_off = 0.0f64;
    let mut sum_u_on = 0.0f64;
    let mut sum_gap_off = 0.0f64;
    let mut sum_gap_on = 0.0f64;
    let mut gap_pairs = 0usize;
    let mut trunc_off = 0usize;
    let mut trunc_on = 0usize;

    for &prob in bench_slice {
        let short_name: String = prob.name.chars().take(40).collect();
        let res_off = eval_one_ab(prob, bench_states, false);
        let res_on = eval_one_ab(prob, bench_states, true);
        // One row per problem, even for failed sides, so one-sided losses stay visible.
        let side = |r: &Result<AbEvalOutcome, String>| match r {
            Ok(v) => format!(
                "ok,{},{},{},{},{}",
                v.states,
                v.ms,
                v.u_val,
                v.gap.unwrap_or(f64::NAN),
                v.truncated
            ),
            Err(_) => "err,0,0,inf,NaN,true".to_owned(),
        };
        let _ = writeln!(
            csv,
            "{},{bench_states},{},{}",
            prob.name.replace(',', ";"),
            side(&res_off),
            side(&res_on)
        );
        match (res_off, res_on) {
            (Ok(off), Ok(on)) => {
                solved_pairs += 1;
                sum_states_off += off.states;
                sum_states_on += on.states;
                sum_wall_off += off.ms;
                sum_wall_on += on.ms;
                sum_u_off += off.u_val;
                sum_u_on += on.u_val;
                if off.truncated {
                    trunc_off += 1;
                }
                if on.truncated {
                    trunc_on += 1;
                }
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
                let tr_str = format!(
                    "{}/{}",
                    if off.truncated { "Y" } else { "N" },
                    if on.truncated { "Y" } else { "N" }
                );
                println!(
                    "{short_name:<40} | {:>6}/{:<6} | {:>5}/{:<5} | {l_str} | {:>7.1}/{:<7.1} | {g_str} | {:>5} | {:>7}/{:<4}",
                    off.states,
                    on.states,
                    off.ms,
                    on.ms,
                    off.u_val,
                    on.u_val,
                    tr_str,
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
                println!("{short_name:<40} | PAIR ERROR: off={off_msg} | on={on_msg}");
            }
        }
    }

    println!("{}", "-".repeat(146));
    let tot_gap_str = if gap_pairs > 0 {
        format!("{sum_gap_off:>8.2}/{sum_gap_on:<8.2}")
    } else {
        format!("{:>8}/{:<8}", "N/A", "N/A")
    };
    let tr_tot_str = format!("{trunc_off}/{trunc_on}");
    println!(
        "TOTAL ({solved_pairs:>2} ok, {err_pairs:>2} err, {gap_pairs:>2} w/LB)       | {:>6}/{:<6} | {:>5}/{:<5} | {:>15} | {:>7.1}/{:<7.1} | {tot_gap_str} | {:>5} |",
        sum_states_off,
        sum_states_on,
        sum_wall_off,
        sum_wall_on,
        "-",
        sum_u_off,
        sum_u_on,
        tr_tot_str
    );
    if let Some(path) = csv_path {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        f.write_all(csv.as_bytes())?;
        println!("[train_craft_net] Wrote A/B rows to {}", path.display());
    }
    Ok(())
}

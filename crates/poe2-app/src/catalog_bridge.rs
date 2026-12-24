use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::Path;

use poe2_core::{
    AffixDef, AffixGroupReq, AffixId, AffixSlot, AffixSpecial, AugmentSocketState, GoalSpec,
    ItemFlags, ItemKey, LichTarget, ModLineKind, ModRequirement, ParsedClipboardItem, Provenance,
    Rarity, RuleProfile, is_astrids_creativity_rune_line, parse_clipboard_item,
};
use poe2_data::{
    BaseItemRecord, CatalogData, ModDisplayInfo, ModRecord, ModStatBound, ResolvedWeight,
    StatDisplayTransform, WeightConfidence, WeightEntry, calibrated_tier_weight, clean_ggg_ru_text,
    dds_path_to_png_filename, is_craftable_base_item, resolve_effective_weight,
    sort_series_best_first,
};
use poe2_market::{
    MarketPrices, PriceSource, TradeListingPreview, clean_trade2_mod_markup, trade_price_to_exalted,
};
use poe2_solver::{
    BuiltWandGraph, CachedStrategyPolicy, CatalystKind, CopilotDesecrationChoice,
    CopilotStepEvaluation, CraftCurrency, CraftPool, CraftSafetyMode, CraftSolveConfig,
    CurrencyPriceTable, EntryBaseKind, EntryBaseOffer, EssenceMode, EssenceSpec, MinCostSolveInfo,
    ModFamilySpec, ModTierSpec, SanctifyTargetSpec, StartingAffixSpec, StrategyKind,
    recommend_copilot_step_from_cached, sanctify_hit_probability, sanctify_min_pre_roll,
    solve_copilot_recommendation_for_strategy, solve_wand_craft_min_cost_info,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::error::AppError;

const DOMAIN_ITEM: i32 = 1;
const DOMAIN_UNVEILED: i32 = 28;
const GEN_PREFIX: i32 = 1;
const GEN_SUFFIX: i32 = 2;

/// Static metadata describing a supported craftable `PoE` 2 item class.
#[derive(Copy, Clone, Debug)]
pub struct ItemClassSpec {
    pub id: &'static str,
    pub name_en: &'static str,
    pub name_ru: &'static str,
    pub trade_category: &'static str,
    pub primary_base_tag: &'static str,
    pub abyssal_bone_keys: &'static [&'static str],
    pub clipboard_aliases: &'static [&'static str],
    pub slot_cols: u8,
    pub slot_rows: u8,
}

/// Maximum integer roll reachable via `Omen of Sanctification` (`* 0.78..=1.22`, round-to-nearest).
#[must_use]
pub fn sanctify_max_roll(val: i32) -> i32 {
    #[allow(clippy::cast_possible_truncation)]
    let lo = (f64::from(val) * 0.78).round() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let hi = (f64::from(val) * 1.22).round() as i32;
    lo.max(hi)
}

/// Minimum integer roll reachable via `Omen of Sanctification` (`* 0.78..=1.22`, round-to-nearest).
#[must_use]
pub fn sanctify_min_roll(val: i32) -> i32 {
    #[allow(clippy::cast_possible_truncation)]
    let lo = (f64::from(val) * 0.78).round() as i32;
    #[allow(clippy::cast_possible_truncation)]
    let hi = (f64::from(val) * 1.22).round() as i32;
    lo.min(hi)
}

/// Scales an underlying base roll by Breach Catalyst quality (`quality > 0`).
#[must_use]
pub fn scale_catalysed_roll(base: f64, quality: u8) -> f64 {
    if quality == 0 {
        return base;
    }
    base * (1.0 + f64::from(quality) / 100.0)
}

/// Unscales a catalysed display roll back to the true underlying base roll, rounded to the
/// nearest integer and clamped into `[min(base_lo, base_hi), max(base_lo, base_hi)]`.
#[must_use]
pub fn unscale_catalysed_roll(displayed: f64, quality: u8, base_lo: f64, base_hi: f64) -> f64 {
    if quality == 0 {
        return displayed;
    }
    let lo = base_lo.min(base_hi);
    let hi = base_lo.max(base_hi);
    let scale = 1.0 + f64::from(quality) / 100.0;
    (displayed / scale).round().clamp(lo, hi)
}

/// Scales raw stat bounds `[lo, hi]` by `(1.0 + quality / 100.0)` using round-to-nearest with
/// `±1` truncation/rounding tolerance (handling both positive and negative ranges).
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn scale_bounds_for_catalyst(lo: i32, hi: i32, quality: u8) -> (i32, i32) {
    let raw_lo = lo.min(hi);
    let raw_hi = lo.max(hi);
    if quality == 0 {
        return (raw_lo, raw_hi);
    }
    let a = scale_catalysed_roll(f64::from(raw_lo), quality).round() as i32;
    let b = scale_catalysed_roll(f64::from(raw_hi), quality).round() as i32;
    (a.min(b).saturating_sub(1), a.max(b).saturating_add(1))
}

/// Computes the unified display roll bounds `[lo, hi]` shared by both `catalog_bridge` and
/// `simulator` validation (Sanctification `0.78..=1.22` rounded first, then Catalyst quality
/// scaling with consistent rounding and `±1` tolerance).
#[must_use]
pub(crate) fn effective_roll_bounds(
    raw_lo: i32,
    raw_hi: i32,
    corrupted_non_fractured: bool,
    catalyst_quality: Option<u8>,
) -> (i32, i32) {
    let base_lo = raw_lo.min(raw_hi);
    let base_hi = raw_lo.max(raw_hi);
    let (mut lo, mut hi) = if corrupted_non_fractured {
        (
            base_lo.min(sanctify_min_roll(base_lo)),
            base_hi.max(sanctify_max_roll(base_hi)),
        )
    } else {
        (base_lo, base_hi)
    };
    if let Some(q) = catalyst_quality
        && q > 0
    {
        let (slo, shi) = scale_bounds_for_catalyst(lo, hi, q);
        lo = lo.min(slo);
        hi = hi.max(shi);
    }
    (lo, hi)
}

/// Unscales an affix's displayed integer roll back to its underlying base roll when an active
/// Breach Catalyst matches `tag_mask`. Returns `rolled` unchanged when `quality == 0`, no
/// catalyst is present, or `tag_mask` does not match `catalyst.tag_bit()`.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn unscale_affix_roll_for_item(
    rolled: i32,
    tag_mask: u64,
    corrupted_non_fractured: bool,
    catalyst_type: Option<CatalystKind>,
    quality: u8,
    raw_bounds: Option<(i32, i32)>,
) -> i32 {
    let Some(cat) = catalyst_type else {
        return rolled;
    };
    if quality == 0 || (tag_mask & cat.tag_bit()) == 0 {
        return rolled;
    }
    let (base_lo, base_hi) = if let Some((rlo, rhi)) = raw_bounds {
        let lo = rlo.min(rhi);
        let hi = rlo.max(rhi);
        if corrupted_non_fractured {
            (lo.min(sanctify_min_roll(lo)), hi.max(sanctify_max_roll(hi)))
        } else {
            (lo, hi)
        }
    } else {
        (i32::MIN, i32::MAX)
    };
    unscale_catalysed_roll(
        f64::from(rolled),
        quality,
        f64::from(base_lo),
        f64::from(base_hi),
    ) as i32
}

/// Strips a trailing catalyst quality suffix (`_q<digits>`, e.g. `_q40`) from an action ID.
#[must_use]
pub(crate) fn strip_catalyst_quality_suffix(action_id: &str) -> &str {
    if let Some((prefix, digits)) = action_id.rsplit_once("_q")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        prefix
    } else {
        action_id
    }
}

/// Realistic ilvl-tiered Exalted white-base defaults (calibrated at 120 Ex/Div baseline)
/// when the user did not supply a custom price.
#[must_use]
pub const fn default_white_base_price_ex(ilvl: u8) -> f64 {
    if ilvl <= 78 {
        2.0
    } else if ilvl <= 80 {
        5.0
    } else {
        15.0
    }
}

/// Scales baseline (120 Ex/Div) fallback defaults proportionally to the live league's Divine ratio.
#[must_use]
pub fn fallback_div_scale(div_rate: f64) -> f64 {
    if div_rate.is_finite() && div_rate > 0.0 {
        (div_rate / 120.0).max(1.0)
    } else {
        1.0
    }
}

/// League-scaled ilvl-tiered white-base fallback price in Exalted Orbs.
#[must_use]
pub fn scaled_default_white_base_price_ex(ilvl: u8, div_rate: f64) -> f64 {
    default_white_base_price_ex(ilvl) * fallback_div_scale(div_rate)
}

const JAWBONE_KEYS: &[&str] = &["preserved-jawbone", "gnawed-jawbone", "ancient-jawbone"];
const RIB_KEYS: &[&str] = &["preserved-rib", "gnawed-rib", "ancient-rib"];
const COLLARBONE_KEYS: &[&str] = &[
    "preserved-collarbone",
    "gnawed-collarbone",
    "ancient-collarbone",
];

/// All 19 supported craftable `PoE` 2 item classes mapped to live `ItemClasses.datc64` IDs,
/// Trade2 categories, Abyssal Bone types, and EN/RU localization.
pub const ITEM_CLASS_SPECS: &[ItemClassSpec] = &[
    ItemClassSpec {
        id: "Wand",
        name_en: "Wands",
        name_ru: "Жезлы",
        trade_category: "weapon.wand",
        primary_base_tag: "wand",
        abyssal_bone_keys: JAWBONE_KEYS,
        clipboard_aliases: &["Wand", "Wands", "Жезл", "Жезлы"],
        slot_cols: 1,
        slot_rows: 3,
    },
    ItemClassSpec {
        id: "Staff",
        name_en: "Staves",
        name_ru: "Посохи",
        trade_category: "weapon.staff",
        primary_base_tag: "staff",
        abyssal_bone_keys: JAWBONE_KEYS,
        clipboard_aliases: &["Staff", "Staves", "Посох", "Посохи"],
        slot_cols: 2,
        slot_rows: 4,
    },
    ItemClassSpec {
        id: "Sceptre",
        name_en: "Sceptres",
        name_ru: "Скипетры",
        trade_category: "weapon.sceptre",
        primary_base_tag: "sceptre",
        abyssal_bone_keys: JAWBONE_KEYS,
        clipboard_aliases: &["Sceptre", "Sceptres", "Скипетр", "Скипетры"],
        slot_cols: 1,
        slot_rows: 3,
    },
    ItemClassSpec {
        id: "Focus",
        name_en: "Foci",
        name_ru: "Фокусы",
        trade_category: "armour.focus",
        primary_base_tag: "focus",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &["Focus", "Foci", "Фокус", "Фокусы"],
        slot_cols: 2,
        slot_rows: 2,
    },
    ItemClassSpec {
        id: "Ring",
        name_en: "Rings",
        name_ru: "Кольца",
        trade_category: "accessory.ring",
        primary_base_tag: "ring",
        abyssal_bone_keys: COLLARBONE_KEYS,
        clipboard_aliases: &["Ring", "Rings", "Кольцо", "Кольца"],
        slot_cols: 1,
        slot_rows: 1,
    },
    ItemClassSpec {
        id: "Amulet",
        name_en: "Amulets",
        name_ru: "Амулеты",
        trade_category: "accessory.amulet",
        primary_base_tag: "amulet",
        abyssal_bone_keys: COLLARBONE_KEYS,
        clipboard_aliases: &["Amulet", "Amulets", "Амулет", "Амулеты"],
        slot_cols: 1,
        slot_rows: 1,
    },
    ItemClassSpec {
        id: "Belt",
        name_en: "Belts",
        name_ru: "Пояса",
        trade_category: "accessory.belt",
        primary_base_tag: "belt",
        abyssal_bone_keys: COLLARBONE_KEYS,
        clipboard_aliases: &["Belt", "Belts", "Пояс", "Пояса"],
        slot_cols: 2,
        slot_rows: 1,
    },
    ItemClassSpec {
        id: "Bow",
        name_en: "Bows",
        name_ru: "Луки",
        trade_category: "weapon.bow",
        primary_base_tag: "bow",
        abyssal_bone_keys: JAWBONE_KEYS,
        clipboard_aliases: &["Bow", "Bows", "Лук", "Луки"],
        slot_cols: 2,
        slot_rows: 4,
    },
    ItemClassSpec {
        id: "Crossbow",
        name_en: "Crossbows",
        name_ru: "Арбалеты",
        trade_category: "weapon.crossbow",
        primary_base_tag: "crossbow",
        abyssal_bone_keys: JAWBONE_KEYS,
        clipboard_aliases: &["Crossbow", "Crossbows", "Арбалет", "Арбалеты"],
        slot_cols: 2,
        slot_rows: 4,
    },
    ItemClassSpec {
        id: "Warstaff",
        name_en: "Quarterstaves",
        name_ru: "Боевые посохи",
        trade_category: "weapon.warstaff",
        primary_base_tag: "warstaff",
        abyssal_bone_keys: JAWBONE_KEYS,
        clipboard_aliases: &[
            "Warstaff",
            "Quarterstaff",
            "Quarterstaves",
            "Боевой посох",
            "Боевые посохи",
        ],
        slot_cols: 2,
        slot_rows: 4,
    },
    ItemClassSpec {
        id: "Helmet",
        name_en: "Helmets",
        name_ru: "Шлемы",
        trade_category: "armour.helmet",
        primary_base_tag: "helmet",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &["Helmet", "Helmets", "Шлем", "Шлемы"],
        slot_cols: 2,
        slot_rows: 2,
    },
    ItemClassSpec {
        id: "Body Armour",
        name_en: "Body Armours",
        name_ru: "Доспехи",
        trade_category: "armour.chest",
        primary_base_tag: "body_armour",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &[
            "Body Armour",
            "Body Armours",
            "Доспех",
            "Доспехи",
            "Нательные доспехи",
        ],
        slot_cols: 2,
        slot_rows: 3,
    },
    ItemClassSpec {
        id: "Gloves",
        name_en: "Gloves",
        name_ru: "Перчатки",
        trade_category: "armour.gloves",
        primary_base_tag: "gloves",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &["Gloves", "Перчатки"],
        slot_cols: 2,
        slot_rows: 2,
    },
    ItemClassSpec {
        id: "Boots",
        name_en: "Boots",
        name_ru: "Сапоги",
        trade_category: "armour.boots",
        primary_base_tag: "boots",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &["Boots", "Сапоги", "Обувь"],
        slot_cols: 2,
        slot_rows: 2,
    },
    ItemClassSpec {
        id: "Quiver",
        name_en: "Quivers",
        name_ru: "Колчаны",
        trade_category: "armour.quiver",
        primary_base_tag: "quiver",
        abyssal_bone_keys: JAWBONE_KEYS,
        clipboard_aliases: &["Quiver", "Quivers", "Колчан", "Колчаны"],
        slot_cols: 2,
        slot_rows: 3,
    },
    // PoE 2 1.0.0.1 split the former `Shield` class; names mirror live `ItemClasses.datc64`.
    // Legacy `Item Class: Shields` clipboard text resolves via base-type lookup first, then falls
    // back to `TowerShield` for pre-1.0.0.1 snapshots.
    ItemClassSpec {
        id: "TowerShield",
        name_en: "Tower Shields",
        name_ru: "Ростовые щиты",
        trade_category: "armour.shield",
        primary_base_tag: "shield",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &[
            "Tower Shield",
            "Tower Shields",
            "Ростовой щит",
            "Ростовые щиты",
        ],
        slot_cols: 2,
        slot_rows: 3,
    },
    ItemClassSpec {
        id: "CrestShield",
        name_en: "Crest Shields",
        name_ru: "Гербовые щиты",
        trade_category: "armour.shield",
        primary_base_tag: "shield",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &[
            "Crest Shield",
            "Crest Shields",
            "Гербовый щит",
            "Гербовые щиты",
        ],
        slot_cols: 2,
        slot_rows: 3,
    },
    ItemClassSpec {
        id: "Targe",
        name_en: "Targes",
        name_ru: "Тарджеты",
        trade_category: "armour.shield",
        primary_base_tag: "shield",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &["Targe", "Targes", "Тарджет", "Тарджеты"],
        slot_cols: 2,
        slot_rows: 3,
    },
    ItemClassSpec {
        id: "Buckler",
        name_en: "Bucklers",
        name_ru: "Баклеры",
        trade_category: "armour.buckler",
        primary_base_tag: "shield",
        abyssal_bone_keys: RIB_KEYS,
        clipboard_aliases: &["Buckler", "Bucklers", "Баклер", "Баклеры"],
        slot_cols: 2,
        slot_rows: 2,
    },
];

/// Returns the maximum number of natural `Artificer's Orb` augment sockets for `class_id` (`0` for
/// non-socketable classes such as Rings, Amulets, Belts, Quivers, Jewels, Charms, and Flasks;
/// `1` for one-handed weapons, Wands, Sceptres, Foci, Shields, Helmets, Gloves, and Boots;
/// `2` for two-handed weapons and Body Armours).
#[must_use]
pub fn item_class_max_augment_sockets(class_id: &str) -> u8 {
    const TWO_SOCKET_CLASSES: &[&str] = &[
        "Body Armour",
        "BodyArmour",
        "Staff",
        "Bow",
        "Crossbow",
        "Warstaff",
        "Quarterstaff",
        "TwoHandSword",
        "Two Hand Sword",
        "TwoHandAxe",
        "Two Hand Axe",
        "TwoHandMace",
        "Two Hand Mace",
        "Talisman",
    ];
    const ONE_SOCKET_CLASSES: &[&str] = &[
        "Wand",
        "Sceptre",
        "Focus",
        "Helmet",
        "Gloves",
        "Boots",
        "TowerShield",
        "CrestShield",
        "Targe",
        "Buckler",
        "Shield",
        "OneHandSword",
        "OneHandAxe",
        "OneHandMace",
        "One Hand Sword",
        "One Hand Axe",
        "One Hand Mace",
        "Spear",
        "Flail",
        "Claw",
        "Dagger",
    ];
    let trimmed = class_id.trim();
    if TWO_SOCKET_CLASSES
        .iter()
        .any(|c| c.eq_ignore_ascii_case(trimmed))
    {
        2
    } else {
        u8::from(
            ONE_SOCKET_CLASSES
                .iter()
                .any(|c| c.eq_ignore_ascii_case(trimmed)),
        )
    }
}

/// Returns `true` iff `class_id` is socketable equipment that can hold `Astrid's Creativity` rune
/// (`+1` max crafted/alloy modifier; `PoE` 2 `0.5.3`). Rings, Amulets, Belts, Quivers,
/// Jewels, Charms, and Flasks do not have augment sockets (Sceptres DO support augment sockets).
#[must_use]
pub fn item_class_supports_astrid(class_id: &str) -> bool {
    item_class_max_augment_sockets(class_id) > 0
}

/// Whether `class_id` supports item Quality (`Belt` and `Quiver` cannot have Quality in `PoE` 2).
#[must_use]
pub fn item_class_supports_quality(class_id: &str) -> bool {
    !matches!(class_id, "Belt" | "Quiver")
}

/// Whether `class_id` supports Breach Catalyst + `Omen of Catalysing Exaltation` (Rings & Amulets).
#[must_use]
pub fn item_class_supports_catalysing(class_id: &str) -> bool {
    matches!(class_id, "Ring" | "Amulet")
}

/// Whether `class_id` supports Lich Omens (`Sovereign` / `Liege` / `Blackblooded`) on Desecration.
#[must_use]
pub fn item_class_supports_lich_omens(class_id: &str) -> bool {
    matches!(
        class_id,
        "Wand"
            | "Staff"
            | "Sceptre"
            | "Bow"
            | "Crossbow"
            | "Warstaff"
            | "Quiver"
            | "Ring"
            | "Amulet"
            | "Belt"
    )
}

/// Returns `true` iff `raw` is a pre-1.0.0.1 generic Shield class label (`Shield` / `Shields` /
/// `Щит` / `Щиты`), kept as a legacy compatibility synonym after the 4-way shield class split.
#[must_use]
fn is_legacy_shield_class_label(raw: &str) -> bool {
    matches!(
        raw.trim().to_lowercase().as_str(),
        "shield" | "shields" | "щит" | "щиты"
    )
}

/// Looks up a craftable item class specification by canonical ID, English/Russian name, or alias.
#[must_use]
pub fn find_item_class_spec(raw: &str) -> Option<&'static ItemClassSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    ITEM_CLASS_SPECS
        .iter()
        .find(|s| {
            s.id.eq_ignore_ascii_case(trimmed)
                || s.name_en.eq_ignore_ascii_case(trimmed)
                || s.name_ru.eq_ignore_ascii_case(trimmed)
                || s.clipboard_aliases
                    .iter()
                    .any(|a| a.eq_ignore_ascii_case(trimmed))
        })
        .or_else(|| {
            is_legacy_shield_class_label(trimmed)
                .then(|| ITEM_CLASS_SPECS.iter().find(|s| s.id == "TowerShield"))
                .flatten()
        })
}

/// Looks up a craftable item class specification by its Trade2 category string (e.g. `weapon.wand`).
#[must_use]
pub fn find_item_class_spec_by_trade_category(raw: &str) -> Option<&'static ItemClassSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    ITEM_CLASS_SPECS
        .iter()
        .find(|s| s.trade_category.eq_ignore_ascii_case(trimmed))
}

/// Resolves the craftable item class for a Trade2 preview query: prefers explicit `item_class`,
/// then disambiguates shared Trade2 categories (such as `armour.shield` shared by `TowerShield`,
/// `CrestShield`, and `Targe`) via `base_name` against `catalog`, and finally falls back to
/// `find_item_class_spec_by_trade_category`.
#[must_use]
pub fn find_item_class_spec_for_trade_query(
    item_class: Option<&str>,
    trade_category: &str,
    base_name: Option<&str>,
    catalog: &CatalogData,
) -> Option<&'static ItemClassSpec> {
    let legacy_shield = item_class.is_some_and(is_legacy_shield_class_label);
    if !legacy_shield && let Some(spec) = item_class.and_then(find_item_class_spec) {
        return Some(spec);
    }
    if let Some(bn) = base_name.map(str::trim).filter(|s| !s.is_empty()) {
        for spec in ITEM_CLASS_SPECS {
            if !spec.trade_category.eq_ignore_ascii_case(trade_category) {
                continue;
            }
            if bases_sorted_for_class(catalog, spec.id).iter().any(|b| {
                b.name_en.eq_ignore_ascii_case(bn)
                    || b.name_ru
                        .as_deref()
                        .map(clean_ggg_ru_text)
                        .is_some_and(|ru| ru.eq_ignore_ascii_case(bn))
            }) {
                return Some(spec);
            }
        }
    }
    if legacy_shield {
        return item_class.and_then(find_item_class_spec);
    }
    find_item_class_spec_by_trade_category(trade_category)
}

/// Summary of spawn-weight data quality for the exact base and item level solved, kept strictly
/// separate from LAO\* model optimality certification (`certified_optimal` / `optimality_gap_pct`).
#[derive(Copy, Clone, Eq, PartialEq, Default, Debug, Serialize, Deserialize)]
pub struct WeightQualityDto {
    /// Eligible tiers whose spawn weights rely on calibrated estimates (`CalibratedEstimate` or
    /// `EligibleUnknownWeight` fallback curves).
    pub estimated_tiers: u32,
    /// Eligible tiers backed by community-measured weights (`CommunityMeasured`).
    pub community_tiers: u32,
    /// Eligible tiers overridden manually by the user (`ManualOverride`).
    pub manual_tiers: u32,
    /// Eligible tiers with exact numerical weights from `.datc64` (`Exact`).
    pub exact_tiers: u32,
    /// `true` iff Desecration was enabled and standard pool mods used the modeled `0.25x`
    /// Desecration weight assumption alongside Unveiled mods.
    pub modeled_desecration: bool,
}

/// Computes exact base- & ilvl-scoped spawn-weight data quality for UI disclosure (counting every
/// eligible tier including junk mods, because junk weights affect denominator probabilities).
#[must_use]
pub fn compute_weight_quality_for_base(
    dto: &WandCatalogDto,
    selected_base_id: u16,
    effective_ilvl: u8,
    allow_desecration: bool,
    catalog: &CatalogData,
    weights: &[WeightEntry],
) -> WeightQualityDto {
    let Some(base_dto) = dto.bases.iter().find(|b| b.base_id == selected_base_id) else {
        return WeightQualityDto::default();
    };
    let Some(base_rec) = catalog.base_items.iter().find(|b| b.id == base_dto.id) else {
        return WeightQualityDto::default();
    };
    let mod_by_id: HashMap<&str, &ModRecord> =
        catalog.mods.iter().map(|m| (m.id.as_str(), m)).collect();
    let mut seen_mods: HashSet<&str> = HashSet::new();
    let mut out = WeightQualityDto::default();

    for fam in &dto.families {
        for t in &fam.tiers {
            if t.ilvl_req > effective_ilvl || !seen_mods.insert(t.mod_id.as_str()) {
                continue;
            }
            let Some(&raw_mod) = mod_by_id.get(t.mod_id.as_str()) else {
                continue;
            };
            if raw_mod.is_essence_only {
                continue;
            }
            if raw_mod.domain == DOMAIN_UNVEILED && !allow_desecration {
                continue;
            }
            match resolve_item_mod_weight(raw_mod, &base_rec.tags, weights) {
                ResolvedWeight::Known {
                    weight,
                    confidence,
                    manual_override,
                    ..
                } if weight > 0.0 => {
                    if manual_override || confidence == WeightConfidence::ManualOverride {
                        out.manual_tiers = out.manual_tiers.saturating_add(1);
                    } else {
                        match confidence {
                            WeightConfidence::Exact => {
                                out.exact_tiers = out.exact_tiers.saturating_add(1);
                            }
                            WeightConfidence::CommunityMeasured => {
                                out.community_tiers = out.community_tiers.saturating_add(1);
                            }
                            WeightConfidence::CalibratedEstimate
                            | WeightConfidence::ManualOverride => {
                                out.estimated_tiers = out.estimated_tiers.saturating_add(1);
                            }
                        }
                    }
                    if allow_desecration && raw_mod.domain != DOMAIN_UNVEILED {
                        out.modeled_desecration = true;
                    }
                }
                ResolvedWeight::EligibleUnknownWeight { .. } => {
                    out.estimated_tiers = out.estimated_tiers.saturating_add(1);
                    if allow_desecration && raw_mod.domain != DOMAIN_UNVEILED {
                        out.modeled_desecration = true;
                    }
                }
                ResolvedWeight::Known { .. }
                | ResolvedWeight::Forbidden { .. }
                | ResolvedWeight::Missing => {}
            }
        }
    }
    out
}

/// Summary of an available craftable item class returned by `GET /api/catalog/classes`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ItemClassSummaryDto {
    pub id: String,
    pub name_en: String,
    pub name_ru: String,
    pub base_count: usize,
    pub mod_count: usize,
    pub trade_category: String,
}

const fn default_base_max_quality() -> u8 {
    20
}

/// Serialized Wand base item for UI selection and tooltip display.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WandBaseDto {
    pub id: String,
    pub base_id: u16,
    pub name_en: String,
    pub name_ru: String,
    pub drop_level: i32,
    pub tags: Vec<String>,
    pub icon_file: Option<String>,
    #[serde(default)]
    pub implicit_mods_en: Vec<String>,
    #[serde(default)]
    pub implicit_mods_ru: Vec<String>,
    #[serde(default)]
    pub restrictions_en: Vec<String>,
    #[serde(default)]
    pub restrictions_ru: Vec<String>,
    #[serde(default = "default_base_max_quality")]
    pub max_quality: u8,
}

/// Serialized single tier of a Wand mod series with resolved weight provenance.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct WandModTierDto {
    pub tier: u8,
    pub mod_id: String,
    pub name_en: String,
    pub name_ru: String,
    pub ilvl_req: u8,
    pub stats: Vec<ModStatBound>,
    pub roll_summary: String,
    pub weight: f64,
    pub weight_source: String,
    pub weight_confidence: String,
    pub manual_override: bool,
    pub is_unknown_weight: bool,
    pub is_desecrated: bool,
    /// `true` iff this tier can roll at the Well of Souls (`desecration_weight > 0` on at least
    /// one base of this class, matching `wand_craft::resolve_desecration_choices`; combined with
    /// `BoneTier::min_mod_level()`: `Gnawed = 0`, `Preserved = 0`, `Ancient = 40` with family-max
    /// exception).
    #[serde(default)]
    pub can_desecrate: bool,
    pub is_essence_only: bool,
    pub essence_name_en: Option<String>,
    pub essence_name_ru: Option<String>,
    pub primary_base_tag: String,
    pub primary_roll_min: i32,
    pub primary_roll_max: i32,
    pub primary_stat_label_ru: String,
    pub primary_stat_label_en: String,
    #[serde(default)]
    pub stat_text_en: String,
    #[serde(default)]
    pub stat_text_ru: String,
    #[serde(default)]
    pub stats_display: Vec<StatDisplayTransform>,
    #[serde(default)]
    pub compatible_base_ids: Vec<u16>,
}

impl WandModTierDto {
    pub(crate) fn is_breach(&self) -> bool {
        self.mod_id == "EssenceBreach"
            || self
                .essence_name_en
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case("Essence of the Breach"))
    }
}

/// Serialized targetable Wand mod family (distinct stat series; shares `exclusion_groups`
/// with mutually-exclusive sibling elements and hybrid families).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WandModFamilyDto {
    pub mod_group: u16,
    pub exclusion_groups: Vec<u16>,
    pub family_key: String,
    pub label_en: String,
    pub label_ru: String,
    pub slot: AffixSlot,
    pub tags: Vec<String>,
    pub is_desecrated: bool,
    /// `true` iff at least one tier in this family can roll at the Well of Souls (`desecration_weight > 0`).
    #[serde(default)]
    pub can_desecrate: bool,
    pub primary_stat_id: String,
    #[serde(default)]
    pub compatible_base_ids: Vec<u16>,
    pub tiers: Vec<WandModTierDto>,
}

/// Provenance of a currency/omen/essence quote shared between Wallet and Solver.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PriceStatus {
    Live,
    Estimated,
    Unavailable,
}

/// Serialized crafting currency / omen / essence / bone with current market price & icon.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CatalogCurrencyDto {
    pub id: String,
    pub base_item_id: String,
    pub name_en: String,
    pub name_ru: String,
    pub category: String,
    pub icon_file: Option<String>,
    pub price_ex: f64,
    pub price_div: f64,
    pub price_status: PriceStatus,
}

fn default_wand_class_id() -> String {
    "Wand".to_owned()
}
fn default_wand_name_en() -> String {
    "Wands".to_owned()
}
fn default_wand_name_ru() -> String {
    "Жезлы".to_owned()
}
fn default_wand_trade_cat() -> String {
    "weapon.wand".to_owned()
}

/// Full item-class catalog payload returned by `GET /api/catalog/items` and `GET /api/catalog/wands`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WandCatalogDto {
    #[serde(default = "default_wand_class_id")]
    pub item_class_id: String,
    #[serde(default = "default_wand_name_en")]
    pub item_class_name_en: String,
    #[serde(default = "default_wand_name_ru")]
    pub item_class_name_ru: String,
    #[serde(default = "default_wand_trade_cat")]
    pub trade_category: String,
    #[serde(default)]
    pub slot_cols: u8,
    #[serde(default)]
    pub slot_rows: u8,
    #[serde(default)]
    pub max_augment_sockets: u8,
    pub bases: Vec<WandBaseDto>,
    pub families: Vec<WandModFamilyDto>,
    pub currencies: Vec<CatalogCurrencyDto>,
    pub divine_to_exalted: f64,
    pub unknown_weight_tiers: usize,
}

/// Alias for [`WandCatalogDto`] in multi-class code.
pub type ItemCatalogDto = WandCatalogDto;

/// Single required or group mod condition from the UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SolveModReqInput {
    pub mod_group: u16,
    pub min_tier: u8,
    pub max_tier: u8,
    #[serde(default)]
    pub min_roll_value: Option<i32>,
    #[serde(default)]
    pub allow_essence_equivalents: bool,
}

/// `K-of-N` optional group requirement from the UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SolveGroupReqInput {
    pub required_count: u8,
    pub requirements: Vec<SolveModReqInput>,
}

/// Custom entry base offer supplied by the user (or substituted from Trade2 preview).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct CustomEntryOfferInput {
    pub id: String,
    pub name_en: String,
    pub name_ru: String,
    pub kind: EntryBaseKind,
    pub rarity: Rarity,
    #[serde(default)]
    pub base_name: Option<String>,
    #[serde(default)]
    pub ilvl: Option<u8>,
    #[serde(default)]
    pub affixes: Vec<CurrentAffixInput>,
    pub price_ex: f64,
    #[serde(default = "default_true")]
    pub repeatable: bool,
    #[serde(default)]
    pub astrid_socketed: bool,
    #[serde(default)]
    pub has_open_augment_socket: bool,
    #[serde(default = "default_true")]
    pub can_add_augment_socket: bool,
    #[serde(default)]
    pub corrupted: bool,
    #[serde(default)]
    pub mirrored: bool,
}

/// Expected catalog affix requirement for verifying Trade2 starter break-even lots
/// (exact grouped family identity, slot, tier range, primary roll bounds, provenance,
/// and crafted status).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedTradeAffixDto {
    pub family_key: String,
    pub slot: AffixSlot,
    pub min_tier: u8,
    pub max_tier: u8,
    #[serde(default)]
    pub roll_min: Option<i32>,
    #[serde(default)]
    pub roll_max: Option<i32>,
    #[serde(default)]
    pub require_fractured: bool,
    #[serde(default)]
    pub expected_provenance: Option<Provenance>,
    #[serde(default)]
    pub expected_is_crafted: bool,
}

/// Exact Trade2 search filter matching a Break-Even candidate offer.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BreakEvenTradeFilterDto {
    #[serde(default)]
    pub trade_category: Option<String>,
    pub base_name: Option<String>,
    pub rarity: Option<String>,
    pub min_ilvl: u8,
    pub fractured_only: bool,
    pub fractured_mod: Option<String>,
    pub fractured_min_value: Option<f64>,
    #[serde(default)]
    pub stat_filters: Vec<poe2_market::TradeStatFilter>,
    #[serde(default)]
    pub expected_affixes: Vec<ExpectedTradeAffixDto>,
    #[serde(default)]
    pub require_uncorrupted: bool,
    #[serde(default)]
    pub max_explicit_mods: Option<usize>,
    #[serde(default)]
    pub exact_rarity: Option<String>,
    #[serde(default = "default_true")]
    pub direct_trade_url_supported: bool,
    pub max_price_divine: Option<f64>,
}

/// Single affix on a player's current starting item (`Ctrl+C`), carrying optional rolled stat value
/// so the solver classifies `roll_class` accurately against any `min_roll_value` goal threshold.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CurrentAffixInput {
    pub mod_group: u16,
    pub tier: u8,
    #[serde(default)]
    pub roll_class: u8,
    pub provenance: Provenance,
    #[serde(default)]
    pub rolled_value: Option<i32>,
    #[serde(default)]
    pub is_crafted: bool,
    #[serde(default)]
    pub special: AffixSpecial,
    #[serde(default)]
    pub slot: Option<AffixSlot>,
}

/// Per-socket occupancy tracked for sandbox and UI display without touching `poe2-core` `ItemKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxSocketSlot {
    Empty,
    Astrid,
    Occupied,
    Unknown,
}

/// Optional starting item state (e.g. from `Ctrl+C` clipboard parser).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct CurrentItemInput {
    pub rarity: Rarity,
    #[serde(default)]
    pub base_id: Option<u16>,
    #[serde(default)]
    pub ilvl: Option<u8>,
    #[serde(default)]
    pub affixes: Vec<CurrentAffixInput>,
    #[serde(default)]
    pub corrupted: bool,
    #[serde(default)]
    pub mirrored: bool,
    #[serde(default)]
    pub astrid_socketed: bool,
    #[serde(default)]
    pub has_open_augment_socket: bool,
    #[serde(default = "default_true")]
    pub can_add_augment_socket: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub augment_socket_slots: Option<Vec<SandboxSocketSlot>>,
    #[serde(default)]
    pub quality: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalyst_type: Option<CatalystKind>,
    /// Optional deterministic Hinekora's Lock preview seed (manual simulator only; cleared on
    /// accept, reject, or any subsequent currency application).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::simulator::serde_opt_u64_string"
    )]
    pub lock_seed: Option<u64>,
}

/// Validates client-supplied `augment_socket_slots` / `astrid_socketed` against `class_id`.
///
/// # Errors
/// Returns [`AppError::BadRequest`] when the socket list exceeds the class limit (including at
/// most 1 extra Vaal socket on corrupted socketable classes), contains more than one `Astrid`
/// rune, or specifies `Astrid` on a class without augment sockets.
pub fn validate_sandbox_sockets(
    item: &CurrentItemInput,
    class_id: &str,
    class_name_ru: &str,
) -> Result<(), AppError> {
    let max_sockets = usize::from(item_class_max_augment_sockets(class_id));
    let max_allowed = max_sockets + usize::from(item.corrupted && max_sockets > 0);
    if let Some(slots) = item.augment_socket_slots.as_ref() {
        let astrid_count = slots
            .iter()
            .filter(|s| **s == SandboxSocketSlot::Astrid)
            .count();
        if astrid_count > 0 && !item_class_supports_astrid(class_id) {
            return Err(AppError::BadRequest(format!(
                "Изобретательность Астрид нельзя вставить в предметы класса «{class_name_ru}» ({class_id}) — нет гнёзд усилений."
            )));
        }
        if astrid_count > 1 {
            return Err(AppError::BadRequest(
                "Изобретательность Астрид может быть вставлена не более одного раза.".to_owned(),
            ));
        }
        if slots.len() > max_allowed {
            return Err(AppError::BadRequest(format!(
                "Слишком много гнёзд усилений для класса «{class_name_ru}» ({class_id}): {} (максимум {max_allowed}).",
                slots.len()
            )));
        }
    } else if item.astrid_socketed && !item_class_supports_astrid(class_id) {
        return Err(AppError::BadRequest(format!(
            "Изобретательность Астрид нельзя вставить в предметы класса «{class_name_ru}» ({class_id}) — нет гнёзд усилений."
        )));
    }
    Ok(())
}

/// Keeps `item.augment_socket_slots` and the 3 legacy socket booleans (`astrid_socketed`,
/// `has_open_augment_socket`, `can_add_augment_socket`) 100% consistent for `class_id`.
pub fn normalize_sandbox_sockets(item: &mut CurrentItemInput, class_id: &str) {
    let max_sockets = usize::from(item_class_max_augment_sockets(class_id));
    if max_sockets == 0 {
        item.astrid_socketed = false;
        item.has_open_augment_socket = false;
        item.can_add_augment_socket = false;
        if let Some(slots) = item.augment_socket_slots.as_mut() {
            slots.clear();
        }
        return;
    }
    let max_allowed = max_sockets + usize::from(item.corrupted);
    if let Some(slots) = item.augment_socket_slots.as_mut() {
        slots.truncate(max_allowed);
        item.astrid_socketed = slots.contains(&SandboxSocketSlot::Astrid);
        item.has_open_augment_socket = slots.contains(&SandboxSocketSlot::Empty);
        item.can_add_augment_socket =
            !item.corrupted && !item.mirrored && slots.len() < max_sockets;
        return;
    }
    // Legacy callers/tests without explicit `augment_socket_slots`: infer cleanly from booleans.
    let mut inferred = Vec::with_capacity(max_allowed);
    if item.astrid_socketed {
        inferred.push(SandboxSocketSlot::Astrid);
    }
    if item.has_open_augment_socket {
        inferred.push(SandboxSocketSlot::Empty);
    }
    if !item.corrupted && !item.mirrored && !item.can_add_augment_socket {
        let fill = if inferred.is_empty() {
            SandboxSocketSlot::Occupied
        } else {
            SandboxSocketSlot::Unknown
        };
        while inferred.len() < max_sockets {
            inferred.push(fill);
        }
    }
    inferred.truncate(max_allowed);
    item.astrid_socketed = inferred.contains(&SandboxSocketSlot::Astrid);
    item.has_open_augment_socket = inferred.contains(&SandboxSocketSlot::Empty);
    item.can_add_augment_socket = !item.corrupted && !item.mirrored && inferred.len() < max_sockets;
    item.augment_socket_slots = Some(inferred);
}

/// Request body for `POST /api/solve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct SolveRequest {
    #[serde(default)]
    pub item_class: Option<String>,
    #[serde(default)]
    pub allowed_base_keys: Vec<String>,
    #[serde(default)]
    pub allowed_base_ids: Vec<u16>,
    #[serde(default = "default_ilvl")]
    pub ilvl: u8,
    #[serde(default)]
    pub required: Vec<SolveModReqInput>,
    #[serde(default)]
    pub groups: Vec<SolveGroupReqInput>,
    #[serde(default)]
    pub current_item: Option<CurrentItemInput>,
    #[serde(default)]
    pub entry_offers: Vec<CustomEntryOfferInput>,
    #[serde(default)]
    pub budget: Option<f64>,
    #[serde(default = "default_budget_unit")]
    pub budget_unit: String,
    #[serde(default)]
    pub trade_time_penalty: f64,
    #[serde(default = "default_sensitivity_pct")]
    pub sensitivity_pct: f64,
    #[serde(default)]
    pub salvage_good_miss_ex: f64,
    /// Optional explicit Exalted price override for Normal white bases (defaults to ilvl-tiered 2/5/15 Ex).
    #[serde(default)]
    pub white_base_price_ex: Option<f64>,
    /// Legacy 0.3 Homogenising Omens (stopped dropping in `PoE` 2 0.4; default `false`).
    #[serde(default)]
    pub allow_homogenising: bool,
    /// Omen of Whittling (`Chaos Orb` targets lowest-ilvl explicit mod; default `true`).
    #[serde(default = "default_true")]
    pub allow_whittling: bool,
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
    /// Allow non-Alloy Essences (including `Essence of the Abyss`; default `true`).
    #[serde(default = "default_true")]
    pub allow_essences: bool,
    /// Allow Verisium Alloys (default `true`).
    #[serde(default = "default_true")]
    pub allow_alloys: bool,
    /// `PoE` 2 crafting rules profile (`Patch05` default matching installed client; `Patch10` GGG 1.0).
    #[serde(default)]
    pub rule_profile: RuleProfile,
    /// Allow `Hinekora's Lock` preview on high-value Rare states when priced (default `true`).
    #[serde(default = "default_true")]
    pub allow_hinekora_lock: bool,
    /// Allow `Omen of Catalysing Exaltation` + Breach Catalysts on Rings & Amulets (default `true`).
    #[serde(default = "default_true")]
    pub allow_catalysing: bool,
    /// Optional starting item Quality (`0..=255`) in Scratch mode (e.g. pre-catalyzed Ring/Amulet).
    #[serde(default)]
    pub starting_quality: u8,
    /// Optional starting Breach Catalyst type in Scratch mode (Rings & Amulets only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_catalyst: Option<CatalystKind>,
    /// Opt-in legacy Omens (`Omen of Greater Annulment`, `Omen of Sinistral/Dextral Alchemy`).
    #[serde(default)]
    pub allow_legacy_omens: bool,
    /// Allow socketing `Astrid's Creativity` rune (`+1` crafted/alloy mod cap on socketable equipment; default `true`).
    #[serde(default = "default_true")]
    pub allow_astrids_creativity: bool,
    /// Opt-in `Omen of Putrefaction` (replaces all non-fractured mods with up to 6 unrevealed normal-pool mods and corrupts; default `false`).
    #[serde(default)]
    pub allow_putrefaction: bool,
    /// Opt-in `Omen of Sanctification` (`Divine Orb` discrete uniform `0.78..=1.22` scaling + permanent lock/corrupt; default `false`).
    #[serde(default)]
    pub allow_sanctification: bool,
    /// Opt-in `Vaal Orb` (and `Omen of Corruption` when `allow_legacy_omens` is enabled; default `false`).
    #[serde(default)]
    pub allow_vaal: bool,
    /// Keep the base item — forbids replacing the base on brick (no market resets / restarts).
    #[serde(default)]
    pub keep_base: bool,
    #[serde(default = "default_true")]
    pub auto_ilvl: bool,
    #[serde(default = "default_true")]
    pub auto_base: bool,
    #[serde(default)]
    pub check_trade_bases: bool,
    /// Enables opt-in `CraftNet` LAO* frontier & deferred-action ordering (default `false`).
    #[serde(default)]
    pub use_neural_guide: bool,
    /// Progress-protection safety mode (`economic` default in Rust serde; UI defaults to `safe`).
    #[serde(default)]
    pub safety_mode: CraftSafetyMode,
    /// Experimental Patch 1.0: allows `Omen of Whittling + Chaos` to remove unrevealed `PendingForgemark` (`ilvl = 1`).
    #[serde(default)]
    pub allow_forgemark_whittling: bool,
    #[serde(default = "default_mc_rollouts")]
    pub mc_rollouts: usize,
    #[serde(default = "default_max_states")]
    pub max_states: usize,
}

/// Summary of auto-base and auto-ilvl optimization returned alongside a solve report.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AutoSelectionResult {
    pub chosen_base_id: u16,
    pub chosen_base_key: String,
    pub chosen_base_name_en: String,
    pub chosen_base_name_ru: String,
    pub auto_ilvl_chosen: u8,
    pub junk_tiers_cut_vs_82: usize,
    pub considered_bases_count: usize,
    pub evaluated_archetypes_count: usize,
    pub evaluated_ilvl_points: usize,
    pub selection_explanation_ru: String,
    pub selection_explanation_en: String,
}

/// One offered Well of Souls Desecration choice entered by the player in Copilot mode.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DesecrationOfferInput {
    pub mod_group: u16,
    pub tier: u8,
    #[serde(default)]
    pub rolled_value: Option<i32>,
}

/// Request payload for `POST /api/copilot/step`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopilotStepRequest {
    pub solve_request: SolveRequest,
    pub live_item: CurrentItemInput,
    #[serde(default)]
    pub desecration_choices: Vec<DesecrationOfferInput>,
    #[serde(default)]
    pub cached_solve_id: Option<String>,
    #[serde(default)]
    pub strategy_kind: Option<StrategyKind>,
}

/// Concrete clickable outcome button advancing the interactive Copilot wizard.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopilotOutcomeOption {
    pub label_en: String,
    pub label_ru: String,
    #[serde(default)]
    pub diff_en: String,
    #[serde(default)]
    pub diff_ru: String,
    pub probability_pct: f64,
    pub is_goal: bool,
    pub is_restart: bool,
    pub next_item: Option<CurrentItemInput>,
    #[serde(default)]
    pub next_action_id: Option<String>,
    #[serde(default)]
    pub next_action_en: Option<String>,
    #[serde(default)]
    pub next_action_ru: Option<String>,
    #[serde(default)]
    pub next_icon_files: Vec<String>,
    #[serde(default)]
    pub sub_outcomes: Vec<CopilotOutcomeOption>,
}

/// Ranked Well of Souls Desecration option with exact remaining expected cost `V(s ∪ {m})`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopilotDesecrationRank {
    pub mod_group: u16,
    pub tier: u8,
    pub label_en: String,
    pub label_ru: String,
    pub remaining_expected_cost_ex: Option<f64>,
    pub remaining_expected_cost_div: Option<f64>,
    pub is_goal: bool,
    pub recommended: bool,
    pub next_item: Option<CurrentItemInput>,
}

/// Response payload for `POST /api/copilot/step`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CopilotStepResponse {
    pub done: bool,
    pub message_ru: String,
    pub message_en: String,
    pub action_id: Option<String>,
    pub action_name_ru: Option<String>,
    pub action_name_en: Option<String>,
    pub icon_file: Option<String>,
    #[serde(default)]
    pub icon_files: Vec<String>,
    pub step_cost_ex: f64,
    pub remaining_expected_cost_ex: f64,
    pub remaining_expected_cost_div: f64,
    pub remaining_expected_steps: f64,
    pub clickable_outcomes: Vec<CopilotOutcomeOption>,
    pub desecration_rankings: Vec<CopilotDesecrationRank>,
    pub divine_to_exalted: f64,
    /// `true` ONLY when the client passed `cached_solve_id`, the cached bundle was unavailable or
    /// invalidated, AND fallback had to solve against newer/different live market prices.
    #[serde(default)]
    pub used_current_prices: bool,
}

const fn default_true() -> bool {
    true
}
const fn default_ilvl() -> u8 {
    82
}
fn default_budget_unit() -> String {
    "div".to_owned()
}
const fn default_sensitivity_pct() -> f64 {
    0.20
}
const fn default_mc_rollouts() -> usize {
    6_000
}
const fn default_max_states() -> usize {
    4_000
}

/// Scales the wall-clock LAO* build guard to the requested state budget in release builds
/// (`10s / 25s / 60s / 120s / 180s`), while keeping debug test builds unlimited for determinism.
#[must_use]
pub(crate) const fn build_ms_for_max_states(clamped_max_states: usize) -> u64 {
    if cfg!(debug_assertions) {
        0
    } else if clamped_max_states <= 4_000 {
        10_000
    } else if clamped_max_states <= 16_000 {
        25_000
    } else if clamped_max_states <= 48_000 {
        60_000
    } else if clamped_max_states <= 96_000 {
        120_000
    } else {
        180_000
    }
}

/// Matched affix decoded from a `Ctrl+C` clipboard line.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MatchedClipboardAffix {
    pub raw_text: String,
    pub kind: ModLineKind,
    pub mod_group: u16,
    pub mod_id: String,
    pub label_en: String,
    pub label_ru: String,
    pub slot: AffixSlot,
    pub tier: u8,
    pub provenance: Provenance,
    pub rolled_values: Vec<i32>,
    #[serde(default)]
    pub is_crafted: bool,
}

/// Ambiguous clipboard mod line matching multiple catalog candidates.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AmbiguousClipboardMod {
    pub raw_text: String,
    pub kind: ModLineKind,
    pub candidate_labels: Vec<String>,
}

/// Structured result of `POST /api/clipboard/parse`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipboardMatchResponse {
    pub parsed: ParsedClipboardItem,
    pub is_wand: bool,
    #[serde(default)]
    pub detected_item_class: Option<String>,
    #[serde(default)]
    pub is_craftable_class: bool,
    pub matched_base_id: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_base_key: Option<String>,
    pub matched_base_name_en: Option<String>,
    pub matched_base_name_ru: Option<String>,
    pub matched_affixes: Vec<MatchedClipboardAffix>,
    pub unmatched_mods: Vec<String>,
    pub ambiguous_mods: Vec<AmbiguousClipboardMod>,
    pub can_use_as_start: bool,
    pub block_reason: Option<String>,
    pub starting_item: Option<CurrentItemInput>,
}

/// Returns the extracted PNG filename if the file actually exists in `<data_dir>/assets/icons/`.
#[must_use]
pub fn existing_icon_filename(data_dir: &Path, dds_icon: Option<&str>) -> Option<String> {
    let raw = dds_icon?.trim();
    if raw.is_empty() {
        return None;
    }
    let png = dds_path_to_png_filename(raw);
    if data_dir.join("assets").join("icons").join(&png).is_file() {
        Some(png)
    } else {
        None
    }
}

fn find_extracted_icon_by_prefix(data_dir: &Path, prefix_lower: &str) -> Option<String> {
    let dir = data_dir.join("assets").join("icons");
    let entries = std::fs::read_dir(&dir).ok()?;
    let mut matches: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let lower = name.to_ascii_lowercase();
            let is_png = Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
            (lower.starts_with(prefix_lower) && is_png).then_some(name)
        })
        .collect();
    matches.sort();
    matches.into_iter().next()
}

/// Maps `PoE` 2 mod tags to solver `u64` tag bitmask for Homogenising Exaltation.
#[must_use]
pub fn tags_to_mask(tags: &[String]) -> u64 {
    let mut mask = 0u64;
    for t in tags {
        let bit = match t.as_str() {
            "caster" => 1 << 0,
            "damage" => 1 << 1,
            "elemental" => 1 << 2,
            "lightning" => 1 << 3,
            "cold" => 1 << 4,
            "fire" => 1 << 5,
            "chaos" => 1 << 6,
            "speed" => 1 << 7,
            "critical" => 1 << 8,
            "mana" => 1 << 9,
            "attribute" => 1 << 10,
            "gem" => 1 << 11,
            "physical" => 1 << 12,
            "minion" => 1 << 13,
            "life" => 1 << 14,
            "defences" => 1 << 15,
            "attack" => 1 << 16,
            _ => 0,
        };
        mask |= bit;
    }
    mask
}

/// Infers `PoE` 2 mod tag bits from stat IDs & family key when live `.datc64` `tags_json` is empty,
/// enabling `Omen of Catalysing Exaltation` & Homogenising Omens on real Steam catalogs.
#[must_use]
pub fn infer_stat_tag_mask(fam: &WandModFamilyDto) -> u64 {
    let mut mask = tags_to_mask(&fam.tags);
    let mut scan_str = |raw: &str| {
        let s = raw.to_ascii_lowercase();
        if s.contains("spell_") || s.contains("cast_speed") || s.contains("curse_effect") {
            mask |= 1 << 0; // caster
        }
        if s.contains("_damage")
            || s.contains("damage_")
            || s.contains("decay_inflicted")
            || s.contains("withered_magnitude")
            || s.contains("ailment_effect")
            || s.contains("impale_magnitude")
        {
            mask |= 1 << 1; // damage
        }
        if s.contains("all_elements") || s.contains("elemental_") || s.contains("exposure_effect") {
            mask |= (1 << 2) | (1 << 3) | (1 << 4) | (1 << 5); // elemental + fire/cold/lightning
        }
        if s.contains("lightning") {
            mask |= (1 << 2) | (1 << 3); // elemental + lightning
        }
        if s.contains("cold") {
            mask |= (1 << 2) | (1 << 4); // elemental + cold
        }
        // Avoid false-positive Fire tag on projectile verb phrases like
        // `spell_skills_fire_2_additional_projectiles_final_chance_%` or `to_fire_1_additional`.
        let is_projectile_fire_verb = s.contains("to_fire_")
            || s.contains("_fire_1_additional")
            || s.contains("_fire_2_additional")
            || s.contains("_fire_additional");
        if s.contains("fire") && !is_projectile_fire_verb {
            mask |= (1 << 2) | (1 << 5); // elemental + fire
        }
        if s.contains("chaos") || s.contains("withered") || s.contains("decay_inflicted") {
            mask |= 1 << 6; // chaos
        }
        if s.contains("_speed")
            || s.contains("attack_speed")
            || s.contains("cast_speed")
            || s.contains("movement_velocity")
            || s.contains("skill_speed")
        {
            mask |= 1 << 7; // speed
        }
        if s.contains("critical_strike") || s.contains("crit_") {
            mask |= 1 << 8; // critical
        }
        if s.contains("_mana") || s.contains("mana_") {
            mask |= 1 << 9; // mana
        }
        if s.contains("strength")
            || s.contains("dexterity")
            || s.contains("intelligence")
            || s.contains("all_attributes")
        {
            mask |= 1 << 10; // attribute
        }
        if s.contains("skill_gem_level") || s.contains("gem_level") {
            mask |= 1 << 11; // gem
        }
        if s.contains("physical") {
            mask |= 1 << 12; // physical
        }
        if s.contains("minion") {
            mask |= 1 << 13; // minion
        }
        if s.contains("_life") || s.contains("life_") {
            mask |= 1 << 14; // life
        }
        if s.contains("armour")
            || s.contains("evasion")
            || s.contains("energy_shield")
            || s.contains("physical_damage_reduction")
        {
            mask |= 1 << 15; // defences
        }
        if s.contains("attack_") || s.contains("accuracy_rating") || s.contains("leech") {
            mask |= 1 << 16; // attack
        }
    };
    scan_str(&fam.primary_stat_id);
    if let Some(first_tier) = fam.tiers.first() {
        for st in &first_tier.stats {
            scan_str(&st.stat_id);
        }
    }
    mask
}

/// Returns `true` when the selected base item has at least one numeric non-skill implicit mod
/// that `Blessed Orb` can reroll to reset `Hinekora's Lock`.
#[must_use]
fn base_has_rerollable_implicit(implicit_mods_en: &[String]) -> bool {
    implicit_mods_en.iter().any(|line| {
        let trimmed = line.trim();
        !trimmed.is_empty()
            && !trimmed.to_ascii_lowercase().starts_with("grants skill")
            && trimmed.bytes().any(|b| b.is_ascii_digit())
    })
}

/// Canonicalizes a currency display name into the normalized market key format.
/// Strips apostrophes (`'`, `’`) so `"Hinekora's Lock"` -> `"hinekoras-lock"` and
/// `"Chayula's Catalyst"` -> `"chayulas-catalyst"`, matching `poe.ninja` slugs.
#[must_use]
pub fn normalize_currency_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = true;
    for ch in raw.chars() {
        if matches!(ch, '\'' | '\u{2019}') {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Humanizes an unmapped internal `PoE` 2 stat ID without leaking raw `snake_case` brackets.
#[must_use]
pub fn humanize_stat_id(stat_id: &str) -> String {
    let stripped = stat_id
        .trim()
        .trim_start_matches("non_skill_base_")
        .trim_start_matches("base_")
        .trim_start_matches("local_");
    let suffix = if stripped.ends_with("_+%")
        || stripped.ends_with("_-%")
        || stripped.ends_with("_%")
        || stripped.ends_with("_permyriad")
    {
        " (%)"
    } else if stripped.ends_with("_+") {
        " (+)"
    } else {
        ""
    };
    let core = stripped
        .trim_end_matches("_+%")
        .trim_end_matches("_-%")
        .trim_end_matches("_%")
        .trim_end_matches("_permyriad")
        .trim_end_matches("_+");
    let words: Vec<String> = core
        .split('_')
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "%" => "%".to_owned(),
            "to" | "of" | "as" | "on" | "per" | "with" | "while" | "in" | "for" | "and"
            | "from" => w.to_owned(),
            other => {
                let mut chars = other.chars();
                match chars.next() {
                    Some(first) => {
                        let mut s = first.to_uppercase().to_string();
                        s.push_str(chars.as_str());
                        s
                    }
                    None => String::new(),
                }
            }
        })
        .collect();
    if words.is_empty() {
        return "Modifier".to_owned();
    }
    format!("{}{suffix}", words.join(" "))
}

fn is_min_max_stat_pair(a: &ModStatBound, b: &ModStatBound) -> bool {
    a.stat_id.contains("minimum") && b.stat_id.contains("maximum")
}

fn humanize_all_stats(stats: &[ModStatBound]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(stats.len());
    let mut i = 0;
    while i < stats.len() {
        let label = if i + 1 < stats.len() && is_min_max_stat_pair(&stats[i], &stats[i + 1]) {
            let collapsed = stats[i].stat_id.replacen("minimum_", "", 1);
            i += 2;
            humanize_stat_id(&collapsed)
        } else {
            let s = humanize_stat_id(&stats[i].stat_id);
            i += 1;
            s
        };
        if !label.is_empty() && !parts.contains(&label) {
            parts.push(label);
        }
    }
    parts.join(" / ")
}

#[allow(clippy::too_many_lines)]
fn curated_stat_series_labels(stats: &[ModStatBound]) -> Option<(&'static str, &'static str)> {
    let ids: Vec<&str> = stats.iter().map(|s| s.stat_id.as_str()).collect();
    if ids.len() == 2 {
        if (ids.contains(&"wand_mod_all_spell_damage_+%_final")
            || ids.contains(&"staff_mod_all_spell_damage_+%_final"))
            && ids.contains(&"base_maximum_mana")
        {
            return Some((
                "More Spell Damage & Maximum Mana",
                "Больше урона от чар и Максимум маны",
            ));
        }
        if ids.contains(&"minion_damage_+%") && ids.contains(&"wand_mod_all_spell_damage_+%_final")
        {
            return Some((
                "More Spell & Minion Damage",
                "Больше урона от чар и урон приспешников",
            ));
        }
        if ids.contains(&"accuracy_rating")
            && (ids.contains(&"local_critical_strike_chance_+%")
                || ids.contains(&"local_critical_strike_chance"))
        {
            return Some((
                "Accuracy Rating & Critical Hit Chance",
                "Меткость и шанс критического удара",
            ));
        }
        if ids.contains(&"spell_damage_+%") && ids.contains(&"base_maximum_mana") {
            return Some((
                "Increased Spell Damage & Maximum Mana",
                "Урон от чар и Максимум маны",
            ));
        }
        if ids.contains(&"minion_damage_+%") && ids.contains(&"spell_damage_+%") {
            return Some((
                "Increased Spell & Minion Damage",
                "Урон от чар и урон приспешников",
            ));
        }
        if ids.contains(&"light_radius_+%") && ids.contains(&"mana_regeneration_rate_+%") {
            return Some((
                "Mana Regeneration & Light Radius",
                "Регенерация маны и радиус обзора",
            ));
        }
        if ids.contains(&"base_maximum_mana") && ids.contains(&"spell_skill_gem_level_+") {
            return Some((
                "+Level of Spell Skills & Maximum Mana",
                "+Уровень умений чар и Максимум маны",
            ));
        }
        if ids.contains(&"base_cast_speed_+%")
            && ids.contains(&"non_skill_base_elemental_damage_%_to_gain_as_cold")
        {
            return Some((
                "Cast Speed & Extra Cold Elemental Damage",
                "Скорость чар и доп. урон холодом от стихий",
            ));
        }
        return None;
    }
    if ids.len() != 1 {
        return None;
    }
    let first = ids[0];
    match first {
        "wand_mod_all_spell_damage_+%_final"
        | "staff_mod_all_spell_damage_+%_final"
        | "foci_mod_all_spell_damage_+%_final" => {
            Some(("More Spell Damage", "Больше урона от чар"))
        }
        "abyss_mod_spell_damage_+%_final_with_spells_that_cost_life" => Some((
            "More Damage with Life-Cost Spells",
            "Больше урона чар, расходующих здоровье",
        )),
        "abyss_mod_damage_+%_final_with_invocated_spells" => Some((
            "More Triggered Spell Damage",
            "Больше урона от чар при срабатывании",
        )),
        "abyss_mod_spell_damage_+%_final_while_wielding_melee_weapon" => Some((
            "More Spell Damage while Wielding Melee Weapon",
            "Больше урона от чар с оружием ближнего боя",
        )),
        "curse_effect_+%" => Some(("Increased Curse Magnitude", "Усиление эффекта проклятий")),
        "withered_magnitude_+%_legacy" | "withered_magnitude_+%" => {
            Some(("Increased Withered Magnitude", "Усиление эффекта Увядания"))
        }
        "decay_inflicted_+%" => Some(("Increased Decay Damage", "Увеличение урона Распада")),
        "damage_over_time_+%" => Some((
            "Increased Damage over Time",
            "Увеличение постепенного урона",
        )),
        "base_damaging_ailment_effect_+%" => Some((
            "Increased Damaging Ailment Magnitude",
            "Усиление эффекта наносящих урон состояний",
        )),
        "spell_skills_fire_2_additional_projectiles_final_chance_%" => Some((
            "Chance for Spells to Fire 2 Additional Projectiles",
            "Шанс чар выпустить 2 доп. снаряда",
        )),
        "chance_to_gain_1_more_power_charge_%" => Some((
            "Chance to Gain an Additional Power Charge",
            "Шанс получить доп. заряд энергии",
        )),
        "chance_to_gain_1_more_frenzy_charge_%" => Some((
            "Chance to Gain an Additional Frenzy Charge",
            "Шанс получить доп. заряд ярости",
        )),
        "chance_to_gain_1_more_endurance_charge_%" => Some((
            "Chance to Gain an Additional Endurance Charge",
            "Шанс получить доп. заряд выносливости",
        )),
        "maximum_darkness" => Some(("Maximum Darkness", "Максимум Тьмы")),
        "shapeshift_form_stats_effect_+%" => Some((
            "Increased Shapeshift Form Effect",
            "Усиление эффектов смены облика",
        )),
        "impale_magnitude_+%" => Some(("Increased Impale Magnitude", "Усиление эффекта Прокола")),
        "additional_spell_casting_totems_allowed" => {
            Some(("+Maximum Spell Totems", "+Максимум тотемов чар"))
        }
        "additional_melee_attacking_totems_allowed" => {
            Some(("+Maximum Melee Totems", "+Максимум тотемов ближнего боя"))
        }
        "add_%_maximum_energy_shield_to_stun_threshold" => Some((
            "Energy Shield Added to Stun Threshold",
            "Энергетический щит к порогу оглушения",
        )),
        "add_%_maximum_energy_shield_to_ailment_threshold" => Some((
            "Energy Shield Added to Ailment Threshold",
            "Энергетический щит к порогу состояний",
        )),
        "base_culling_strike_threshold_+%" => Some((
            "Increased Culling Strike Threshold",
            "Увеличение порога добивания",
        )),
        "hit_damage_pin_multiplier_+%" => {
            Some(("Increased Pin Buildup", "Накопление пригвождения"))
        }
        "gain_X_glory_when_an_enemy_is_killed" => {
            Some(("Glory Gained on Kill", "Слава при убийстве врага"))
        }
        "spell_damage_+%" => Some(("Increased Spell Damage", "Увеличение урона от чар")),
        "spell_damage_+%_with_spells_that_cost_life" => Some((
            "Increased Damage with Life-Cost Spells",
            "Урон чар, расходующих здоровье",
        )),
        "spell_physical_damage_+%" => Some((
            "Increased Physical Spell Damage",
            "Увеличение урона от физ. чар",
        )),
        "lightning_damage_+%" => Some(("Increased Lightning Damage", "Увеличение урона от молнии")),
        "cold_damage_+%" => Some(("Increased Cold Damage", "Увеличение урона от холода")),
        "fire_damage_+%" => Some(("Increased Fire Damage", "Увеличение урона от огня")),
        "chaos_damage_+%" => Some(("Increased Chaos Damage", "Увеличение урона от хаоса")),
        "physical_damage_+%" | "local_physical_damage_+%" => {
            Some(("Increased Physical Damage", "Увеличение физического урона"))
        }
        "elemental_damage_+%" => Some(("Increased Elemental Damage", "Увеличение урона от стихий")),
        "minion_damage_+%" => Some(("Increased Minion Damage", "Увеличение урона приспешников")),
        "invocation_spell_damage_+%" => {
            Some(("Triggered Spell Damage", "Урон от чар при срабатывании"))
        }
        "base_maximum_mana" => Some(("Maximum Mana", "Максимум маны")),
        "base_maximum_ward" => Some(("Maximum Runic Ward", "Максимум рунической Опеки")),
        "spell_skill_gem_level_+" => {
            Some(("+Level of all Spell Skills", "+Уровень всех умений чар"))
        }
        "lightning_spell_skill_gem_level_+" => Some((
            "+Level of all Lightning Spell Skills",
            "+Уровень всех умений чар молнии",
        )),
        "cold_spell_skill_gem_level_+" => Some((
            "+Level of all Cold Spell Skills",
            "+Уровень всех умений чар холода",
        )),
        "fire_spell_skill_gem_level_+" => Some((
            "+Level of all Fire Spell Skills",
            "+Уровень всех умений чар огня",
        )),
        "chaos_spell_skill_gem_level_+" => Some((
            "+Level of all Chaos Spell Skills",
            "+Уровень всех умений чар хаоса",
        )),
        "physical_spell_skill_gem_level_+" => Some((
            "+Level of all Physical Spell Skills",
            "+Уровень всех умений физ. чар",
        )),
        "base_cast_speed_+%" => Some(("Increased Cast Speed", "Скорость сотворения чар")),
        "cast_speed_+%_while_on_full_mana" => Some((
            "Increased Cast Speed on Full Mana",
            "Скорость чар при полной мане",
        )),
        "cast_speed_+%_per_num_unique_spells_cast_recently" => Some((
            "Cast Speed per Different Spell Cast Recently",
            "Скорость чар за разные недавние чары",
        )),
        "spell_critical_strike_chance_+%" => {
            Some(("Spell Critical Hit Chance", "Шанс крит. удара чарами"))
        }
        "spell_critical_strike_damage_+%" | "base_spell_critical_strike_multiplier_+" => {
            Some(("Spell Critical Damage Bonus", "Бонус крит. урона чарами"))
        }
        "local_critical_strike_chance" => Some(("Critical Hit Chance", "Шанс критического удара")),
        "local_critical_strike_multiplier_+" => {
            Some(("Critical Damage Bonus", "Бонус критического урона"))
        }
        "mana_regeneration_rate_+%" => {
            Some(("Mana Regeneration Rate", "Скорость регенерации маны"))
        }
        "base_mana_gained_on_enemy_death" => {
            Some(("Mana Gained on Kill", "Мана при убийстве врага"))
        }
        "base_life_gained_on_enemy_death" => {
            Some(("Life Gained on Kill", "Здоровье при убийстве врага"))
        }
        "local_life_gain_per_target" => Some(("Life Gained on Hit", "Здоровье при попадании")),
        "base_mana_cost_efficiency_+%" => {
            Some(("Mana Cost Efficiency", "Эффективность затрат маны"))
        }
        "base_skill_cost_efficiency_+%" => {
            Some(("Skill Cost Efficiency", "Эффективность затрат умений"))
        }
        "base_attack_skill_cost_efficiency_+%" => {
            Some(("Attack Skill Cost Efficiency", "Эффективность затрат атак"))
        }
        "base_spirit_reservation_efficiency_+%" => Some((
            "Spirit Reservation Efficiency",
            "Эффективность удержания духа",
        )),
        "base_skill_cost_life_instead_of_mana_%" | "spells_cost_life_instead_of_mana_%" => Some((
            "Spell Costs Converted to Life",
            "Часть затрат чар за счёт здоровья",
        )),
        "additional_intelligence" => Some(("Intelligence", "Интеллект")),
        "additional_strength" => Some(("Strength", "Сила")),
        "additional_dexterity" => Some(("Dexterity", "Ловкость")),
        "additional_all_attributes" => Some(("All Attributes", "Все характеристики")),
        "base_maximum_life" => Some(("Maximum Life", "Максимум здоровья")),
        "base_maximum_energy_shield" | "local_energy_shield" => {
            Some(("Maximum Energy Shield", "Максимум энергетического щита"))
        }
        "local_energy_shield_+%" => Some(("Increased Energy Shield", "Увеличение энерг. щита")),
        "local_physical_damage_reduction_rating" => Some(("Armour", "Броня")),
        "local_physical_damage_reduction_rating_+%" => {
            Some(("Increased Armour", "Увеличение брони"))
        }
        "local_evasion_rating" | "base_evasion_rating" => Some(("Evasion Rating", "Уклонение")),
        "local_evasion_rating_+%" => Some(("Increased Evasion", "Увеличение уклонения")),
        "base_fire_damage_resistance_%" => Some(("Fire Resistance", "Сопротивление огню")),
        "base_cold_damage_resistance_%" => Some(("Cold Resistance", "Сопротивление холоду")),
        "base_lightning_damage_resistance_%" => {
            Some(("Lightning Resistance", "Сопротивление молнии"))
        }
        "base_chaos_damage_resistance_%" => Some(("Chaos Resistance", "Сопротивление хаосу")),
        "base_resist_all_elements_%" => {
            Some(("All Elemental Resistances", "Сопротивление всем стихиям"))
        }
        "base_movement_velocity_+%" => Some(("Movement Speed", "Скорость передвижения")),
        "base_spirit" | "local_spirit" => Some(("Spirit", "Дух")),
        "local_spirit_+%" => Some(("Increased Spirit", "Увеличение духа")),
        "attack_speed_+%" | "local_attack_speed_+%" => {
            Some(("Increased Attack Speed", "Скорость атаки"))
        }
        "projectile_skill_gem_level_+" => {
            Some(("+Level of Projectile Skills", "+Уровень умений снарядов"))
        }
        "melee_skill_gem_level_+" => {
            Some(("+Level of Melee Skills", "+Уровень умений ближнего боя"))
        }
        "minion_skill_gem_level_+" => {
            Some(("+Level of Minion Skills", "+Уровень умений приспешников"))
        }
        "life_regeneration_rate_per_minute_%" | "base_life_regeneration_rate_per_minute" => {
            Some(("Life Regeneration", "Регенерация здоровья"))
        }
        "item_found_rarity_+%" => Some((
            "Increased Rarity of Items Found",
            "Редкость найденных предметов",
        )),
        "spell_area_of_effect_+%" => {
            Some(("Increased Spell Area of Effect", "Область действия чар"))
        }
        "gain_%_damage_as_extra_lightning_damage"
        | "non_skill_base_all_damage_%_to_gain_as_lightning" => Some((
            "Gain % Damage as Extra Lightning",
            "Доп. урон молнией от урона",
        )),
        "gain_%_damage_as_extra_cold_damage" | "non_skill_base_all_damage_%_to_gain_as_cold" => {
            Some(("Gain % Damage as Extra Cold", "Доп. урон холодом от урона"))
        }
        "non_skill_base_elemental_damage_%_to_gain_as_cold" => Some((
            "Gain % Elemental Damage as Extra Cold",
            "Доп. урон холодом от стихийного урона",
        )),
        "gain_%_damage_as_extra_fire_damage" | "non_skill_base_all_damage_%_to_gain_as_fire" => {
            Some(("Gain % Damage as Extra Fire", "Доп. урон огнём от урона"))
        }
        "non_skill_base_all_damage_%_to_gain_as_fire_while_missing_ward" => Some((
            "Gain % Damage as Extra Fire (Missing Ward)",
            "Доп. урон огнём при неполной Опеке",
        )),
        "gain_%_damage_as_extra_chaos_damage" => {
            Some(("Gain % Damage as Extra Chaos", "Доп. урон хаосом от урона"))
        }
        "non_skill_base_all_damage_%_to_gain_as_physical" => {
            Some(("Gain % Damage as Extra Physical", "Доп. физ. урон от урона"))
        }
        "shock_chance_+%" => Some(("Increased Chance to Shock", "Шанс наложить Шок")),
        "ignite_chance_+%" => Some(("Increased Chance to Ignite", "Шанс поджога")),
        "hit_damage_freeze_multiplier_+%" => {
            Some(("Increased Freeze Buildup", "Накопление заморозки"))
        }
        "base_bleeding_effect_+%" => Some((
            "Increased Bleeding Magnitude",
            "Усиление эффекта кровотечения",
        )),
        "exposure_effect_+%" => Some((
            "Increased Exposure Effect",
            "Усиление эффекта Восприимчивости",
        )),
        "armour_break_amount_+%" => Some(("Increased Armour Break", "Увеличение разрушения брони")),
        "armour_break_equal_to_%_physical_damage_dealt_on_critical_strike_with_spells" => Some((
            "Break Armour on Spell Critical Hit",
            "Разрушение брони от крит. удара чарами",
        )),
        "hinder_enemy_chaos_damage_taken_+%" => Some((
            "Hindered Enemies Take More Chaos Damage",
            "Скованные враги получают больше урона хаосом",
        )),
        "hinder_enemy_elemental_damage_taken_+%" => Some((
            "Hindered Enemies Take More Elemental Damage",
            "Скованные враги получают больше урона стихиями",
        )),
        "hinder_enemy_physical_damage_taken_+%" => Some((
            "Hindered Enemies Take More Physical Damage",
            "Скованные враги получают больше физ. урона",
        )),
        "local_lightning_penetration_%" => {
            Some(("Lightning Penetration", "Пробивание сопротивления молнии"))
        }
        "local_cold_penetration_%" => Some(("Cold Penetration", "Пробивание сопротивления холоду")),
        "local_fire_penetration_%" => Some(("Fire Penetration", "Пробивание сопротивления огню")),
        "additional_maximum_infusion_stacks" => {
            Some(("Maximum Infusion Stacks", "Максимум зарядов Насыщения"))
        }
        "elemental_skill_limit_+" => {
            Some(("Additional Elemental Skill Limit", "+Лимит умений стихий"))
        }
        "local_socketed_items_effect_+%" => Some((
            "Increased Effect of Socketed Runes",
            "Усиление эффекта вставленных рун",
        )),
        "light_radius_+%" => Some(("Increased Light Radius", "Радиус обзора")),
        "local_accuracy_rating" => Some(("Accuracy Rating", "Меткость")),
        "local_attribute_requirements_+%" => Some((
            "Reduced Attribute Requirements",
            "Снижение требований к характеристикам",
        )),
        "local_base_stun_duration_+%" => {
            Some(("Increased Stun Duration", "Длительность оглушения"))
        }
        "local_hit_damage_stun_multiplier_+%" => {
            Some(("Increased Stun Buildup", "Накопление оглушения"))
        }
        "local_life_leech_from_physical_damage_permyriad" => Some((
            "Physical Damage Leeched as Life",
            "Похищение здоровья от физ. урона",
        )),
        "local_mana_leech_from_physical_damage_permyriad" => Some((
            "Physical Damage Leeched as Mana",
            "Похищение маны от физ. урона",
        )),
        _ => None,
    }
}

/// Returns human-readable `(EN, RU)` labels for a mod series based on its stats.
/// Never falls back to raw GGG affix flavor titles (`mods.name_ru` / `mods.name_en`).
#[must_use]
pub fn stat_series_labels(
    stats: &[ModStatBound],
    fallback_id: &str,
    _fallback_ru: &str,
) -> (String, String) {
    if let Some((en, ru)) = curated_stat_series_labels(stats) {
        return (en.to_owned(), ru.to_owned());
    }
    if !stats.is_empty() {
        let pretty = humanize_all_stats(stats);
        return (pretty.clone(), pretty);
    }
    let clean_id = fallback_id.trim();
    let label = if clean_id.is_empty() {
        "Modifier".to_owned()
    } else {
        clean_id.to_owned()
    };
    (label.clone(), label)
}

fn resolve_family_labels(mods: &[&ModRecord], catalog: &CatalogData) -> (String, String) {
    let rep = mods[0];
    if let Some((en, ru)) = curated_stat_series_labels(&rep.stats) {
        return (en.to_owned(), ru.to_owned());
    }
    let rep_csd = mods
        .iter()
        .find(|m| {
            !m.is_essence_only
                && m.domain == DOMAIN_ITEM
                && catalog.mod_descriptions.get(&m.id).is_some_and(|d| {
                    !d.is_fallback
                        && (!d.template_ru.trim().is_empty() || !d.template_en.trim().is_empty())
                })
        })
        .or_else(|| {
            mods.iter().find(|m| {
                catalog.mod_descriptions.get(&m.id).is_some_and(|d| {
                    !d.is_fallback
                        && (!d.template_ru.trim().is_empty() || !d.template_en.trim().is_empty())
                })
            })
        })
        .and_then(|m| catalog.mod_descriptions.get(&m.id));

    let csd_en = rep_csd
        .map(|d| d.template_en.trim())
        .filter(|s| !s.is_empty());
    let csd_ru = rep_csd
        .map(|d| d.template_ru.trim())
        .filter(|s| !s.is_empty());

    let humanized = if rep.stats.is_empty() {
        String::new()
    } else {
        humanize_all_stats(&rep.stats)
    };
    let fallback = if humanized.is_empty() {
        rep.id.clone()
    } else {
        humanized
    };
    let label_en = csd_en.map_or_else(|| fallback.clone(), str::to_owned);
    let label_ru = csd_ru.or(csd_en).map_or(fallback, str::to_owned);
    (label_en, label_ru)
}

fn resolve_primary_stat_labels(
    m: &ModRecord,
    tier_csd: Option<&ModDisplayInfo>,
    family_en: &str,
    family_ru: &str,
) -> (i32, i32, String, String) {
    let Some(first_stat) = m.stats.first() else {
        return (0, 0, family_en.to_owned(), family_ru.to_owned());
    };
    if let Some((en, ru)) = curated_stat_series_labels(std::slice::from_ref(first_stat)) {
        return (first_stat.min, first_stat.max, en.to_owned(), ru.to_owned());
    }
    if m.stats.len() == 1 || (m.stats.len() == 2 && is_min_max_stat_pair(&m.stats[0], &m.stats[1]))
    {
        return (
            first_stat.min,
            first_stat.max,
            family_en.to_owned(),
            family_ru.to_owned(),
        );
    }
    let seg_en = tier_csd
        .and_then(|d| d.template_en.split(" / ").next())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let seg_ru = tier_csd
        .and_then(|d| d.template_ru.split(" / ").next())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let humanized = humanize_stat_id(&first_stat.stat_id);
    let en = seg_en.map_or_else(|| humanized.clone(), str::to_owned);
    let ru = seg_ru.or(seg_en).map_or(humanized, str::to_owned);
    (first_stat.min, first_stat.max, en, ru)
}

fn fallback_tier_stat_text(label: &str, roll_summary: &str) -> String {
    if roll_summary.is_empty() {
        label.to_owned()
    } else if label.contains('#') {
        format!("{label} ({roll_summary})")
    } else {
        format!("{label}: {roll_summary}")
    }
}

fn format_permyriad_scalar(raw: i32) -> String {
    let neg = raw < 0;
    let abs = raw.unsigned_abs();
    let whole = abs / 100;
    let frac = abs % 100;
    let sign = if neg { "-" } else { "" };
    if frac == 0 {
        format!("{sign}{whole}")
    } else if frac.is_multiple_of(10) {
        format!("{sign}{whole}.{}", frac / 10)
    } else {
        format!("{sign}{whole}.{frac:02}")
    }
}

fn is_flag_like_stat(s: &ModStatBound) -> bool {
    (s.min == 0 && s.max == 0)
        || s.stat_id.contains("passive_hash")
        || s.stat_id.contains("guaranteed_pick")
        || s.stat_id.ends_with("_flag")
}

fn format_single_stat_bound(s: &ModStatBound) -> String {
    let (lo, hi) = if s.min <= s.max {
        (s.min, s.max)
    } else {
        (s.max, s.min)
    };
    let is_permyriad = s.stat_id.contains("permyriad");
    let unit = if is_permyriad
        || s.stat_id.ends_with("+%")
        || s.stat_id.ends_with("-%")
        || s.stat_id.ends_with("_%")
    {
        "%"
    } else {
        ""
    };
    let (lo_s, hi_s) = if is_permyriad {
        (format_permyriad_scalar(lo), format_permyriad_scalar(hi))
    } else {
        (lo.to_string(), hi.to_string())
    };
    if lo < 0 {
        if lo == hi {
            format!("{lo_s}{unit}")
        } else {
            format!("{lo_s}…{hi_s}{unit}")
        }
    } else {
        let prefix = if s.stat_id.ends_with("_+") { "+" } else { "" };
        if lo == hi {
            format!("{prefix}{lo_s}{unit}")
        } else {
            format!("{prefix}{lo_s}–{hi_s}{unit}")
        }
    }
}

fn format_roll_summary(stats: &[ModStatBound]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(stats.len());
    let mut i = 0;
    while i < stats.len() {
        let s = &stats[i];
        if is_flag_like_stat(s) {
            i += 1;
            continue;
        }
        if i + 1 < stats.len()
            && is_min_max_stat_pair(s, &stats[i + 1])
            && !is_flag_like_stat(&stats[i + 1])
        {
            let a = format_single_stat_bound(s);
            let b = format_single_stat_bound(&stats[i + 1]);
            parts.push(format!("{a} → {b}"));
            i += 2;
        } else {
            parts.push(format_single_stat_bound(s));
            i += 1;
        }
    }
    parts.join(" / ")
}

fn humanize_camel_family(raw: &str) -> String {
    let stem = raw.split(':').next().unwrap_or(raw).trim();
    if stem.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(stem.len() + 8);
    let mut prev_lower = false;
    for ch in stem.chars() {
        if ch == '_' {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            prev_lower = false;
            continue;
        }
        if ch.is_uppercase() && prev_lower {
            out.push(' ');
        }
        out.push(ch);
        prev_lower = ch.is_lowercase() || ch.is_ascii_digit();
    }
    out
}

fn group_colliding_indices(
    families: &[WandModFamilyDto],
    indices: &[usize],
    use_ru: bool,
) -> Vec<Vec<usize>> {
    let mut map: HashMap<String, Vec<usize>> = HashMap::new();
    for &i in indices {
        let key = if use_ru {
            families[i].label_ru.to_lowercase()
        } else {
            families[i].label_en.to_lowercase()
        };
        map.entry(key).or_default().push(i);
    }
    map.into_values().filter(|g| g.len() > 1).collect()
}

fn disambiguate_colliding_family_labels(families: &mut [WandModFamilyDto]) {
    for use_ru in [false, true] {
        let mut buckets: HashMap<(u8, String), Vec<usize>> = HashMap::new();
        for (idx, fam) in families.iter().enumerate() {
            let slot_ord = u8::from(fam.slot != AffixSlot::Prefix);
            let key_label = if use_ru {
                fam.label_ru.to_lowercase()
            } else {
                fam.label_en.to_lowercase()
            };
            buckets.entry((slot_ord, key_label)).or_default().push(idx);
        }

        for indices in buckets.into_values().filter(|g| g.len() > 1) {
            let all_desecrated = indices.iter().all(|&i| families[i].is_desecrated);
            let all_essence = indices.iter().all(|&i| {
                !families[i].tiers.is_empty() && families[i].tiers.iter().all(|t| t.is_essence_only)
            });
            for &i in &indices {
                let fam = &mut families[i];
                let is_essence_fam =
                    !fam.tiers.is_empty() && fam.tiers.iter().all(|t| t.is_essence_only);
                let suffix = if fam.is_desecrated && !all_desecrated {
                    Some(if use_ru {
                        "Осквернённый"
                    } else {
                        "Desecrated"
                    })
                } else if is_essence_fam && !all_essence {
                    Some(if use_ru {
                        "Сущность"
                    } else {
                        "Essence"
                    })
                } else {
                    None
                };
                if let Some(tag) = suffix {
                    let target = if use_ru {
                        &mut fam.label_ru
                    } else {
                        &mut fam.label_en
                    };
                    let _ = write!(target, " ({tag})");
                }
            }

            for sub in group_colliding_indices(families, &indices, use_ru) {
                for &i in &sub {
                    let hint = humanize_camel_family(&families[i].family_key);
                    let mg = families[i].mod_group;
                    let target = if use_ru {
                        &mut families[i].label_ru
                    } else {
                        &mut families[i].label_en
                    };
                    if hint.is_empty() {
                        let _ = write!(target, " (#{mg})");
                    } else {
                        let _ = write!(target, " ({hint})");
                    }
                }
                for dup in group_colliding_indices(families, &sub, use_ru) {
                    for &i in &dup {
                        let mg = families[i].mod_group;
                        let target = if use_ru {
                            &mut families[i].label_ru
                        } else {
                            &mut families[i].label_en
                        };
                        let _ = write!(target, " (#{mg})");
                    }
                }
            }
        }
    }
}

/// Returns `true` if `b` is a craftable (non-unique-only) `PoE` 2 Wand base item.
#[must_use]
pub fn is_craftable_wand_base(b: &BaseItemRecord) -> bool {
    b.item_class_id.eq_ignore_ascii_case("Wand") && is_craftable_base_item(b)
}

/// Returns craftable base items for `item_class_id`, sorted deterministically by
/// `(drop_level, id)` and deduplicated by canonical English base name.
#[must_use]
pub fn bases_sorted_for_class<'a>(
    catalog: &'a CatalogData,
    item_class_id: &str,
) -> Vec<&'a BaseItemRecord> {
    let mut bases: Vec<&BaseItemRecord> = catalog
        .base_items
        .iter()
        .filter(|b| {
            b.item_class_id.eq_ignore_ascii_case(item_class_id) && is_craftable_base_item(b)
        })
        .collect();
    // Pre-1.0.0.1 snapshots store all shields under legacy `item_class_id = "Shield"`: surface
    // them under `TowerShield` when no 1.0.0.1 `TowerShield` rows exist so legacy snapshots stay usable.
    if bases.is_empty() && item_class_id.eq_ignore_ascii_case("TowerShield") {
        bases = catalog
            .base_items
            .iter()
            .filter(|b| b.item_class_id.eq_ignore_ascii_case("Shield") && is_craftable_base_item(b))
            .collect();
    }
    bases.sort_by(|a, b| {
        a.drop_level
            .cmp(&b.drop_level)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen_keys = HashSet::with_capacity(bases.len());
    bases.retain(|b| {
        seen_keys.insert((
            b.name_en.trim().to_ascii_lowercase(),
            b.implicit_mods_en.clone(),
        ))
    });
    bases
}

/// Returns craftable Wand bases sorted deterministically by `(drop_level, id)` and deduplicated
/// by canonical English base name.
#[must_use]
pub fn wand_bases_sorted(catalog: &CatalogData) -> Vec<&BaseItemRecord> {
    bases_sorted_for_class(catalog, "Wand")
}

/// Lists all available craftable item classes present in `catalog` with base & eligible mod counts.
#[must_use]
pub fn list_craftable_classes(
    catalog: &CatalogData,
    weights: &[WeightEntry],
) -> Vec<ItemClassSummaryDto> {
    let mut out = Vec::with_capacity(ITEM_CLASS_SPECS.len());
    for spec in ITEM_CLASS_SPECS {
        let bases = bases_sorted_for_class(catalog, spec.id);
        if bases.is_empty() {
            continue;
        }
        // Fast representative tag union across bases in this class for eligible mod counting.
        let mut unique_tag_sets: Vec<&[String]> = Vec::new();
        for b in &bases {
            if !unique_tag_sets.contains(&b.tags.as_slice()) {
                unique_tag_sets.push(&b.tags);
            }
        }
        let mod_count = catalog
            .mods
            .iter()
            .filter(|m| {
                (m.domain == DOMAIN_ITEM || m.domain == DOMAIN_UNVEILED)
                    && (m.generation_type == GEN_PREFIX || m.generation_type == GEN_SUFFIX)
                    && !m.is_essence_only
                    && unique_tag_sets
                        .iter()
                        .any(|tags| resolve_effective_weight(m, tags, weights).is_eligible())
            })
            .count();

        out.push(ItemClassSummaryDto {
            id: spec.id.to_owned(),
            name_en: spec.name_en.to_owned(),
            name_ru: spec.name_ru.to_owned(),
            base_count: bases.len(),
            mod_count,
            trade_category: spec.trade_category.to_owned(),
        });
    }
    out
}

fn fallback_wand_implicit_skill(base_id: &str) -> Option<(&'static str, &'static str)> {
    let leaf = base_id.rsplit('/').next().unwrap_or(base_id);
    match leaf {
        "FourWand1" => Some(("Grants Skill: Chaos Bolt", "Дарует умение: Снаряд хаоса")),
        "FourWand2" => Some(("Grants Skill: Bone Blast", "Дарует умение: Костяной взрыв")),
        "FourWand3" => Some((
            "Grants Skill: Mana Drain",
            "Дарует умение: Вытягивание маны",
        )),
        "FourWand4" => Some((
            "Grants Skill: Power Siphon",
            "Дарует умение: Перелив энергии",
        )),
        "FourWand5" => Some((
            "Grants Skill: Volatile Dead",
            "Дарует умение: Нестабильный труп",
        )),
        "FourWand6" => Some((
            "Grants Skill: Galvanic Field",
            "Дарует умение: Электризующее поле",
        )),
        "FourWand7" => Some(("Grants Skill: Decompose", "Дарует умение: Разложение")),
        "FourWand8" => Some((
            "Grants Skill: Soul Offering",
            "Дарует умение: Подношение души",
        )),
        "FourWand9" => Some((
            "Grants Skill: Freezing Shards",
            "Дарует умение: Морозные осколки",
        )),
        "FourWand13" => Some(("Grants Skill: Spellslinger", "Дарует умение: Чароплёт")),
        _ => None,
    }
}

fn wand_tag_restriction_labels(tags: &[String]) -> (Vec<String>, Vec<String>) {
    let mut en = Vec::new();
    let mut ru = Vec::new();
    for tag in tags {
        let pair = match tag.as_str() {
            "no_lightning_spell_mods" => Some(("No Lightning Spell Mods", "Без модов молнии")),
            "no_fire_spell_mods" => Some(("No Fire Spell Mods", "Без модов огня")),
            "no_cold_spell_mods" => Some(("No Cold Spell Mods", "Без модов холода")),
            "no_chaos_spell_mods" => Some(("No Chaos Spell Mods", "Без модов хаоса")),
            "no_physical_spell_mods" => Some(("No Physical Spell Mods", "Без физ. модов чар")),
            _ => None,
        };
        if let Some((e, r)) = pair {
            en.push(e.to_owned());
            ru.push(r.to_owned());
        }
    }
    (en, ru)
}

fn essence_targets_item_class(em: &poe2_data::EssenceModRecord, item_class_id: &str) -> bool {
    if em
        .target_item_classes
        .iter()
        .any(|c| c.eq_ignore_ascii_case(item_class_id))
    {
        return true;
    }
    // Pre-1.0.0.1 snapshots target legacy `"Shield"`; surface those essences on `"TowerShield"`
    // when the essence row has no 1.0.0.1 split shield classes.
    item_class_id.eq_ignore_ascii_case("TowerShield")
        && em
            .target_item_classes
            .iter()
            .any(|c| c.eq_ignore_ascii_case("Shield"))
        && !em.target_item_classes.iter().any(|c| {
            c.eq_ignore_ascii_case("TowerShield")
                || c.eq_ignore_ascii_case("CrestShield")
                || c.eq_ignore_ascii_case("Targe")
        })
}

fn is_class_essence_mod(
    catalog: &CatalogData,
    item_class_id: &str,
    mod_id: &str,
) -> Option<(String, String)> {
    for em in &catalog.essence_mods {
        if !essence_targets_item_class(em, item_class_id) {
            continue;
        }
        let matches = em.mod_id.as_deref() == Some(mod_id)
            || em.outcome_mod_ids.iter().any(|id| id == mod_id);
        if matches
            && let Some(ess) = catalog
                .essences
                .iter()
                .find(|e| e.base_item_id == em.essence_base_item_id)
        {
            return Some((
                ess.name_en.clone(),
                ess.name_ru.clone().unwrap_or_else(|| ess.name_en.clone()),
            ));
        }
    }
    None
}

fn resolve_item_mod_weight(
    m: &ModRecord,
    base_tags: &[String],
    weights: &[WeightEntry],
) -> ResolvedWeight {
    resolve_effective_weight(m, base_tags, weights)
}

/// Returns `true` iff `m` can roll on a craftable base carrying `base_tags`, honoring exact
/// `.datc64` `SpawnWeight` eligibility and class Essence rules (distinguishing direct guaranteed
/// class essence targets from multi-outcome pool essences).
fn is_mod_allowed_on_base(
    direct_essence_mod_ids: &HashSet<&str>,
    multi_essence_mod_ids: &HashSet<&str>,
    m: &ModRecord,
    base_tags: &[String],
    weights: &[WeightEntry],
) -> bool {
    if !m.is_essence_only {
        let resolved = resolve_item_mod_weight(m, base_tags, weights);
        if resolved.is_eligible() {
            return true;
        }
        // Keep mods zeroed via explicit manual override visible in the catalog/weights UI so the
        // user can still inspect or reset them (solver pools still exclude weight == 0.0).
        if matches!(
            resolved,
            ResolvedWeight::Known {
                manual_override: true,
                ..
            }
        ) && resolve_effective_weight(m, base_tags, &[]).is_eligible()
        {
            return true;
        }
    }
    if direct_essence_mod_ids.contains(m.id.as_str())
        && !is_essence_mod_banned_on_base(m, base_tags, false)
    {
        return true;
    }
    multi_essence_mod_ids.contains(m.id.as_str())
        && !is_essence_mod_banned_on_base(m, base_tags, true)
}

/// Returns `true` iff `m` is a `PoE` 2 Genesis Tree drop-only jewellery mod (`genesis_tree_caster`
/// or `genesis_tree_minion`) allowed on a Ring or Belt carrying `base_tags`, honoring exact
/// `.datc64` rule order (`belt: 0` bans Belts, `ring: 0` bans Rings).
fn is_genesis_tree_mod_allowed_on_base(m: &ModRecord, base_tags: &[String]) -> bool {
    if m.domain != DOMAIN_ITEM || m.is_essence_only {
        return false;
    }
    if !base_tags.iter().any(|t| t == "ring" || t == "belt") {
        return false;
    }
    for rule in &m.spawn_weights {
        if rule.tag_id == "default" {
            return false;
        }
        if base_tags.iter().any(|t| t == &rule.tag_id) {
            // Either explicitly banned (`weight == 0`) or already handled by normal spawn weights.
            return false;
        }
        if matches!(
            rule.tag_id.as_str(),
            "genesis_tree_caster" | "genesis_tree_minion"
        ) {
            return rule.weight != 0;
        }
    }
    false
}

fn primary_family_of(m: &ModRecord) -> String {
    m.families.first().cloned().unwrap_or_else(|| m.id.clone())
}

fn stat_signature_of(m: &ModRecord) -> String {
    if m.stats.is_empty() {
        return m.id.clone();
    }
    let mut ids: Vec<&str> = m.stats.iter().map(|s| s.stat_id.as_str()).collect();
    ids.sort_unstable();
    ids.join("+")
}

/// Builds the complete UI Wand catalog DTO (wrapper around [`build_item_catalog_dto`] for `"Wand"`).
#[must_use]
pub fn build_wand_catalog_dto(
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> WandCatalogDto {
    build_item_catalog_dto("Wand", catalog, weights, prices, data_dir)
}

/// Builds the complete UI item-class catalog DTO from active SQLite snapshot, weights, prices,
/// and extracted PNG icons for any craftable `PoE` 2 item class.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_item_catalog_dto(
    item_class_id: &str,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> WandCatalogDto {
    let spec = find_item_class_spec(item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    let raw_bases = bases_sorted_for_class(catalog, spec.id);
    let is_wand_class = spec.id.eq_ignore_ascii_case("Wand");

    let bases: Vec<WandBaseDto> = raw_bases
        .iter()
        .enumerate()
        .map(|(idx, b)| {
            let name_ru = b
                .name_ru
                .as_deref()
                .map(clean_ggg_ru_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| b.name_en.clone());
            let (implicit_mods_en, implicit_mods_ru) = if b.implicit_mods_en.is_empty() {
                if is_wand_class && let Some((en, ru)) = fallback_wand_implicit_skill(&b.id) {
                    (vec![en.to_owned()], vec![ru.to_owned()])
                } else {
                    (Vec::new(), Vec::new())
                }
            } else {
                let ru_list = if b.implicit_mods_ru.len() == b.implicit_mods_en.len() {
                    b.implicit_mods_ru
                        .iter()
                        .map(|s| clean_ggg_ru_text(s))
                        .collect()
                } else {
                    b.implicit_mods_en.clone()
                };
                (b.implicit_mods_en.clone(), ru_list)
            };
            let (restrictions_en, restrictions_ru) = wand_tag_restriction_labels(&b.tags);
            let max_quality = if item_class_supports_quality(spec.id) {
                20u8.saturating_add(poe2_core::parse_max_quality_bonus_from_implicit_mods(
                    &implicit_mods_en,
                ))
            } else {
                0
            };
            WandBaseDto {
                id: b.id.clone(),
                base_id: (idx + 1) as u16,
                name_en: b.name_en.clone(),
                name_ru,
                drop_level: b.drop_level,
                tags: b.tags.clone(),
                icon_file: existing_icon_filename(data_dir, b.dds_icon.as_deref()),
                implicit_mods_en,
                implicit_mods_ru,
                restrictions_en,
                restrictions_ru,
                max_quality,
            }
        })
        .collect();

    // Generic reference tags (base without elemental `no_*` bans, fallback to class primary tag).
    let generic_class_tags: Vec<String> = raw_bases
        .iter()
        .find(|b| !b.tags.iter().any(|t| t.starts_with("no_")))
        .or_else(|| raw_bases.first())
        .map_or_else(
            || vec![spec.primary_base_tag.to_owned(), "default".to_owned()],
            |b| b.tags.clone(),
        );

    // Group craftable bases by identical tag slices once so eligibility & `compatible_base_ids`
    // checks run in O(unique_tag_sets) instead of O(bases).
    let mut unique_tag_groups: Vec<(&[String], Vec<u16>)> = Vec::new();
    for (idx, b) in raw_bases.iter().enumerate() {
        let base_id = (idx + 1) as u16;
        if let Some((_, ids)) = unique_tag_groups
            .iter_mut()
            .find(|(tags, _)| *tags == b.tags.as_slice())
        {
            ids.push(base_id);
        } else {
            unique_tag_groups.push((&b.tags, vec![base_id]));
        }
    }

    // Index all Essence-granted mod IDs targeting this item class once, separating direct
    // guaranteed single-target essences (e.g. `Essence of Hysteria -> Gloves -> CriticalMultiplier4`,
    // `Lesser Essence of the Body -> Focus -> IncreasedLife3`) from multi-outcome pools
    // (e.g. `Lesser Essence of Enhancement` picking from armour/evasion/ES by base defence tag).
    let mut direct_essence_mod_ids: HashSet<&str> = HashSet::new();
    let mut multi_essence_mod_ids: HashSet<&str> = HashSet::new();
    for em in &catalog.essence_mods {
        if !essence_targets_item_class(em, spec.id) {
            continue;
        }
        if em.outcome_mod_ids.len() > 1 {
            for mid in &em.outcome_mod_ids {
                multi_essence_mod_ids.insert(mid.as_str());
            }
        } else {
            if let Some(ref mid) = em.mod_id {
                direct_essence_mod_ids.insert(mid.as_str());
            }
            for mid in &em.outcome_mod_ids {
                direct_essence_mod_ids.insert(mid.as_str());
            }
        }
    }

    // Group eligible class mods into `(slot, primary_family, stat_sig, is_drop_only)` series.
    // Keeping drop-only Genesis Tree mods in a separate bucket prevents them from displacing
    // normal/Desecrated tier numbering while still sharing exact `exclusion_groups`.
    let mut grouped: BTreeMap<(u8, String, String, bool), Vec<&ModRecord>> = BTreeMap::new();
    for m in &catalog.mods {
        if m.domain != DOMAIN_ITEM && m.domain != DOMAIN_UNVEILED {
            continue;
        }
        if m.generation_type != GEN_PREFIX && m.generation_type != GEN_SUFFIX {
            continue;
        }

        let eligible_standard_or_essence = if unique_tag_groups.is_empty() {
            is_mod_allowed_on_base(
                &direct_essence_mod_ids,
                &multi_essence_mod_ids,
                m,
                &generic_class_tags,
                weights,
            )
        } else {
            unique_tag_groups.iter().any(|(tags, _)| {
                is_mod_allowed_on_base(
                    &direct_essence_mod_ids,
                    &multi_essence_mod_ids,
                    m,
                    tags,
                    weights,
                )
            })
        };
        let eligible_genesis_tree = !eligible_standard_or_essence
            && if unique_tag_groups.is_empty() {
                is_genesis_tree_mod_allowed_on_base(m, &generic_class_tags)
            } else {
                unique_tag_groups
                    .iter()
                    .any(|(tags, _)| is_genesis_tree_mod_allowed_on_base(m, tags))
            };
        if !eligible_standard_or_essence && !eligible_genesis_tree {
            continue;
        }

        let slot_ord = u8::from(m.generation_type != GEN_PREFIX);
        let key = (
            slot_ord,
            primary_family_of(m),
            stat_signature_of(m),
            eligible_genesis_tree,
        );
        grouped.entry(key).or_default().push(m);
    }

    // Assign deterministic exclusion group IDs across ALL declared `ModRecord.families`
    // (so hybrid mods like `HybridSpellAndMinionDamage` properly exclude BOTH families).
    let mut excl_ids: HashMap<(u8, String), u16> = HashMap::new();
    let mut next_excl = 10u16;
    let mut next_mod_group = 100u16;
    let mut unknown_weight_tiers = 0usize;
    let mut families = Vec::with_capacity(grouped.len());

    for ((slot_ord, primary_fam, stat_sig, is_drop_only), mut mods) in grouped {
        let mut exclusion_groups: Vec<u16> = Vec::new();
        for m in &mods {
            let fams: Vec<&str> = if m.families.is_empty() {
                vec![primary_fam.as_str()]
            } else {
                m.families.iter().map(String::as_str).collect()
            };
            for fam_name in fams {
                let id = *excl_ids
                    .entry((slot_ord, fam_name.to_owned()))
                    .or_insert_with(|| {
                        let v = next_excl;
                        next_excl = next_excl.saturating_add(1);
                        v
                    });
                if !exclusion_groups.contains(&id) {
                    exclusion_groups.push(id);
                }
            }
        }
        exclusion_groups.sort_unstable();
        let mod_group = next_mod_group;
        next_mod_group = next_mod_group.saturating_add(1);

        // Sort strongest-first (`Tier 1` at index 0) using sign-aware and min-max-aware ordering.
        sort_series_best_first(&mut mods);

        let slot = if slot_ord == 0 {
            AffixSlot::Prefix
        } else {
            AffixSlot::Suffix
        };
        let rep = mods[0];
        let (label_en, label_ru) = resolve_family_labels(&mods, catalog);

        let mut all_tags: Vec<String> = Vec::new();
        let mut seen_tags: HashSet<&str> = HashSet::new();
        for m in &mods {
            for t in &m.tags {
                if seen_tags.insert(t.as_str()) {
                    all_tags.push(t.clone());
                }
            }
        }
        let is_desecrated = mods.iter().all(|m| m.domain == DOMAIN_UNVEILED);
        let mut can_desecrate = false;

        let mut compatible_base_ids: Vec<u16> = Vec::new();
        let mut tiers = Vec::with_capacity(mods.len());
        for (idx, m) in mods.iter().enumerate() {
            let tier_num = (idx + 1).min(usize::from(u8::MAX)) as u8;
            let mut tier_compatible_base_ids: Vec<u16> = Vec::new();
            let mut has_non_essence_spawn_on_any_base = false;
            for (tags, base_ids) in &unique_tag_groups {
                if !m.is_essence_only && resolve_item_mod_weight(m, tags, weights).is_eligible() {
                    has_non_essence_spawn_on_any_base = true;
                }
                if is_mod_allowed_on_base(
                    &direct_essence_mod_ids,
                    &multi_essence_mod_ids,
                    m,
                    tags,
                    weights,
                ) || (is_drop_only && is_genesis_tree_mod_allowed_on_base(m, tags))
                {
                    tier_compatible_base_ids.extend_from_slice(base_ids);
                }
            }
            if has_non_essence_spawn_on_any_base {
                can_desecrate = true;
            }
            // In PoE 2 `.datc64`, Verisium Alloys and Corrupted Essences often leave the legacy
            // `IsEssenceOnly` column `false` while having zero natural spawn weights on every base
            // of this class and appearing strictly in `EssenceMods.datc64`. Treat any such mod
            // as effectively crafted-only so the UI badges it and enforces the 1-crafted-mod cap!
            let effective_essence_only = m.is_essence_only
                || (m.domain != DOMAIN_UNVEILED
                    && !has_non_essence_spawn_on_any_base
                    && (direct_essence_mod_ids.contains(m.id.as_str())
                        || multi_essence_mod_ids.contains(m.id.as_str())));
            tier_compatible_base_ids.sort_unstable();
            compatible_base_ids.extend_from_slice(&tier_compatible_base_ids);

            let resolved = resolve_item_mod_weight(m, &generic_class_tags, weights);
            let (weight, source, confidence, manual_override, is_unknown) = match resolved {
                ResolvedWeight::Known {
                    weight,
                    source,
                    confidence,
                    manual_override,
                    ..
                } => (
                    weight,
                    source,
                    confidence.as_str().to_owned(),
                    manual_override,
                    false,
                ),
                ResolvedWeight::EligibleUnknownWeight { matched_tag } => {
                    unknown_weight_tiers += 1;
                    (
                        calibrated_tier_weight(m, &mods),
                        format!("calibrated_curve ({matched_tag})"),
                        WeightConfidence::CalibratedEstimate.as_str().to_owned(),
                        false,
                        true,
                    )
                }
                ResolvedWeight::Forbidden { .. } | ResolvedWeight::Missing => {
                    // Eligible on a specific base (essence-only, drop-only Genesis Tree, or restricted base).
                    let zero_weight = effective_essence_only || is_drop_only;
                    let w = if zero_weight {
                        0.0
                    } else {
                        unknown_weight_tiers += 1;
                        calibrated_tier_weight(m, &mods)
                    };
                    (
                        w,
                        if effective_essence_only {
                            "essence_only".to_owned()
                        } else if is_drop_only {
                            "genesis_tree".to_owned()
                        } else {
                            "calibrated_curve".to_owned()
                        },
                        WeightConfidence::CalibratedEstimate.as_str().to_owned(),
                        false,
                        !zero_weight,
                    )
                }
            };
            let ess_names = is_class_essence_mod(catalog, spec.id, &m.id);
            let eff_level = if m.spawn_level_override > 0 {
                m.spawn_level_override
            } else {
                m.level
            };
            let ilvl_req = u8::try_from(eff_level.clamp(1, i32::from(u8::MAX))).unwrap_or(1);
            let clean_mod_ru = m
                .name_ru
                .as_deref()
                .map(clean_ggg_ru_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| m.name_en.clone());
            let tier_csd = catalog
                .mod_descriptions
                .get(&m.id)
                .filter(|info| !info.is_fallback);
            let (primary_roll_min, primary_roll_max, primary_stat_label_en, primary_stat_label_ru) =
                resolve_primary_stat_labels(m, tier_csd, &label_en, &label_ru);
            let (roll_summary, stat_text_en, stat_text_ru, stats_display) =
                if let Some(info) = tier_csd {
                    let text_en = if info.text_en.trim().is_empty() {
                        fallback_tier_stat_text(&label_en, &info.roll_summary)
                    } else {
                        info.text_en.clone()
                    };
                    let text_ru = if info.text_ru.trim().is_empty() {
                        if info.text_en.trim().is_empty() {
                            fallback_tier_stat_text(&label_ru, &info.roll_summary)
                        } else {
                            info.text_en.clone()
                        }
                    } else {
                        info.text_ru.clone()
                    };
                    (
                        info.roll_summary.clone(),
                        text_en,
                        text_ru,
                        info.stats_display.clone(),
                    )
                } else {
                    let summary = format_roll_summary(&m.stats);
                    let text_en = fallback_tier_stat_text(&label_en, &summary);
                    let text_ru = fallback_tier_stat_text(&label_ru, &summary);
                    (summary, text_en, text_ru, Vec::new())
                };
            tiers.push(WandModTierDto {
                tier: tier_num,
                mod_id: m.id.clone(),
                name_en: m.name_en.clone(),
                name_ru: clean_mod_ru,
                ilvl_req,
                stats: m.stats.clone(),
                roll_summary,
                weight,
                weight_source: source,
                weight_confidence: confidence,
                manual_override,
                is_unknown_weight: is_unknown,
                is_desecrated: m.domain == DOMAIN_UNVEILED,
                can_desecrate: has_non_essence_spawn_on_any_base,
                is_essence_only: effective_essence_only,
                essence_name_en: ess_names.as_ref().map(|(en, _)| en.clone()),
                essence_name_ru: ess_names
                    .map(|(_, ru)| clean_ggg_ru_text(&ru))
                    .filter(|s| !s.is_empty()),
                primary_base_tag: spec.primary_base_tag.to_owned(),
                primary_roll_min,
                primary_roll_max,
                primary_stat_label_ru,
                primary_stat_label_en,
                stat_text_en,
                stat_text_ru,
                stats_display,
                compatible_base_ids: tier_compatible_base_ids,
            });
        }

        compatible_base_ids.sort_unstable();
        compatible_base_ids.dedup();

        families.push(WandModFamilyDto {
            mod_group,
            exclusion_groups,
            family_key: if is_drop_only {
                format!("{primary_fam}:{stat_sig}:genesis_tree")
            } else {
                format!("{primary_fam}:{stat_sig}")
            },
            label_en,
            label_ru,
            slot,
            tags: all_tags,
            is_desecrated,
            can_desecrate,
            primary_stat_id: if rep.stats.len() > 1 {
                stat_sig
            } else {
                rep.stats
                    .first()
                    .map_or_else(|| rep.id.clone(), |s| s.stat_id.clone())
            },
            compatible_base_ids,
            tiers,
        });
    }

    disambiguate_colliding_family_labels(&mut families);

    let currencies = build_currency_dtos(catalog, prices, data_dir);

    WandCatalogDto {
        item_class_id: spec.id.to_owned(),
        item_class_name_en: spec.name_en.to_owned(),
        item_class_name_ru: spec.name_ru.to_owned(),
        trade_category: spec.trade_category.to_owned(),
        slot_cols: spec.slot_cols,
        slot_rows: spec.slot_rows,
        max_augment_sockets: item_class_max_augment_sockets(spec.id),
        bases,
        families,
        currencies,
        divine_to_exalted: prices.divine_to_exalted,
        unknown_weight_tiers,
    }
}

#[allow(clippy::too_many_lines)]
fn build_currency_dtos(
    catalog: &CatalogData,
    prices: &MarketPrices,
    data_dir: &Path,
) -> Vec<CatalogCurrencyDto> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    let div_rate = prices.divine_to_exalted.max(1.0);

    // Shared common-orb fallback (`0.05 Ex`) used identically by Wallet DTO (`estimated`) and
    // Solver price table ONLY when `poe.ninja` has no quote for Transmute / Augment.
    let resolve_quote = |slug: &str, name_en: &str| -> (f64, f64, PriceStatus) {
        if let Some(v) = lookup_currency_price_ex(prices, slug, name_en)
            && v.is_finite()
            && v > 0.0
        {
            let status = if prices.source == PriceSource::BuiltinFallback {
                PriceStatus::Estimated
            } else {
                PriceStatus::Live
            };
            (v, v / div_rate, status)
        } else if let Some(est) = common_orb_estimated_fallback_ex(slug) {
            let scaled = est * fallback_div_scale(div_rate);
            (scaled, scaled / div_rate, PriceStatus::Estimated)
        } else {
            (0.0, 0.0, PriceStatus::Unavailable)
        }
    };

    for c in &catalog.currencies {
        if c.is_gold || !is_relevant_crafting_currency(&c.name_en, &c.base_item_id) {
            continue;
        }
        let slug = normalize_currency_key(&c.name_en);
        if !seen_ids.insert(slug.clone()) {
            continue;
        }
        let (price_ex, price_div, price_status) = resolve_quote(&slug, &c.name_en);
        let category = if c.base_item_id.contains("AbyssalBenchTicket")
            || c.name_en.contains("Jawbone")
            || c.name_en.contains("Collarbone")
            || c.name_en.contains("Rib")
        {
            "Abyss"
        } else if c
            .base_item_id
            .starts_with("Metadata/Items/Currency/ConquerorsReforge")
        {
            "Forgemark"
        } else if c
            .base_item_id
            .starts_with("Metadata/Items/Currency/CurrencyJewelleryQuality")
            || c.name_en.ends_with("Catalyst")
        {
            "Breach"
        } else {
            "Currency"
        };
        let name_ru = c
            .name_ru
            .as_deref()
            .map(clean_ggg_ru_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| c.name_en.clone());
        let mut icon_file = existing_icon_filename(data_dir, c.dds_icon.as_deref());
        if icon_file.is_none() && slug == "artificers-orb" {
            icon_file = find_extracted_icon_by_prefix(data_dir, "currencyaddequipmentsocket_");
        }
        out.push(CatalogCurrencyDto {
            id: slug,
            base_item_id: c.base_item_id.clone(),
            name_en: c.name_en.clone(),
            name_ru,
            category: category.to_owned(),
            icon_file,
            price_ex,
            price_div,
            price_status,
        });
    }

    for o in &catalog.omens {
        if !is_relevant_poe2_omen(&o.name_en, &o.base_item_id) {
            continue;
        }
        let slug = normalize_currency_key(&o.name_en);
        if !seen_ids.insert(slug.clone()) {
            continue;
        }
        let (price_ex, price_div, price_status) = resolve_quote(&slug, &o.name_en);
        let name_ru = o
            .name_ru
            .as_deref()
            .map(clean_ggg_ru_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| o.name_en.clone());
        out.push(CatalogCurrencyDto {
            id: slug,
            base_item_id: o.base_item_id.clone(),
            name_en: o.name_en.clone(),
            name_ru,
            category: "Omens".to_owned(),
            icon_file: existing_icon_filename(data_dir, o.dds_icon.as_deref()),
            price_ex,
            price_div,
            price_status,
        });
    }

    for e in &catalog.essences {
        let slug = normalize_currency_key(&e.name_en);
        if !seen_ids.insert(slug.clone()) {
            continue;
        }
        let (price_ex, price_div, price_status) = resolve_quote(&slug, &e.name_en);
        let name_ru = e
            .name_ru
            .as_deref()
            .map(clean_ggg_ru_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| e.name_en.clone());
        out.push(CatalogCurrencyDto {
            id: slug,
            base_item_id: e.base_item_id.clone(),
            name_en: e.name_en.clone(),
            name_ru,
            category: "Essences".to_owned(),
            icon_file: existing_icon_filename(data_dir, e.dds_icon.as_deref()),
            price_ex,
            price_div,
            price_status,
        });
    }

    // Older snapshots lack the new materials. Keep quoted upgrades visible to validation.
    for class in ["Wand", "Belt", "Ring"] {
        for currency in CraftCurrency::FORGEMARKS {
            let slug = craft_currency_slug_for_class(currency, class);
            if !seen_ids.contains(slug)
                && let Some(entry) = prices.find_entry(slug)
            {
                let (price_ex, price_div, price_status) = resolve_quote(slug, &entry.name);
                out.push(CatalogCurrencyDto {
                    id: slug.to_owned(),
                    base_item_id: String::new(),
                    name_en: entry.name.clone(),
                    name_ru: entry.name.clone(),
                    category: "Forgemark".to_owned(),
                    icon_file: None,
                    price_ex,
                    price_div,
                    price_status,
                });
            }
        }
    }

    // Ensure `Artificer's Orb` is always exposed in Wallet / Simulator DTOs with its extracted icon.
    if seen_ids.insert("artificers-orb".to_owned()) {
        let (price_ex, price_div, price_status) =
            resolve_quote("artificers-orb", "Artificer's Orb");
        out.push(CatalogCurrencyDto {
            id: "artificers-orb".to_owned(),
            base_item_id: "Metadata/Items/Currency/CurrencyAddEquipmentSocket".to_owned(),
            name_en: "Artificer's Orb".to_owned(),
            name_ru: "Сфера ремесленника".to_owned(),
            category: "Currency".to_owned(),
            icon_file: find_extracted_icon_by_prefix(data_dir, "currencyaddequipmentsocket_"),
            price_ex,
            price_div,
            price_status,
        });
    }

    // Ensure `Astrid's Creativity` rune (`Runes` category) is always exposed in Wallet / UI DTOs.
    if seen_ids.insert("astrids-creativity".to_owned()) {
        let (price_ex, price_div, price_status) =
            resolve_quote("astrids-creativity", "Astrid's Creativity");
        out.push(CatalogCurrencyDto {
            id: "astrids-creativity".to_owned(),
            base_item_id: "Metadata/Items/SoulCores/AstridsCreativity".to_owned(),
            name_en: "Astrid's Creativity".to_owned(),
            name_ru: "Изобретательность Астрид".to_owned(),
            category: "Runes".to_owned(),
            icon_file: None,
            price_ex,
            price_div,
            price_status,
        });
    }

    out.sort_by(|a, b| {
        currency_sort_rank(a)
            .cmp(&currency_sort_rank(b))
            .then_with(|| a.name_en.cmp(&b.name_en))
    });

    out
}

fn is_relevant_poe2_omen(name_en: &str, base_item_id: &str) -> bool {
    let trimmed = name_en.trim();
    if trimmed.is_empty() {
        return false;
    }
    base_item_id.starts_with("Metadata/Items/Currency/")
        && trimmed.to_ascii_lowercase().starts_with("omen of ")
}

/// Strictly filters `CurrencyItems` to verified `PoE` 2 crafting orbs and Abyssal Bones,
/// excluding legacy `PoE` 1 Conqueror/Eldritch/Tainted orbs, shards, incubators, scarabs,
/// scouting reports, and invitations.
#[must_use]
pub fn is_relevant_crafting_currency(name_en: &str, base_item_id: &str) -> bool {
    if !base_item_id.starts_with("Metadata/Items/Currency/") {
        return false;
    }
    let lower = name_en.trim().to_ascii_lowercase();
    if lower.is_empty()
        || lower.contains("shard")
        || lower.contains("incubator")
        || lower.contains("scarab")
        || lower.contains("scouting report")
        || lower.contains("invitation")
        || lower.contains("crusader")
        || lower.contains("hunter")
        || lower.contains("redeemer")
        || lower.contains("warlord")
        || lower.contains("eldritch")
        || lower.contains("tainted")
        || lower.contains("awakener")
        || lower.contains("maven")
        || lower.contains("mirror")
        || lower.contains("incursion")
        || lower.contains("cultivation")
        || lower.contains("siphoner")
        || lower.contains("infuser")
    {
        return false;
    }

    if base_item_id.starts_with("Metadata/Items/Currency/AbyssalBenchTicket")
        || base_item_id.starts_with("Metadata/Items/Currency/CurrencyJewelleryQuality")
        || (base_item_id.starts_with("Metadata/Items/Currency/ConquerorsReforge")
            && !base_item_id.ends_with("Quest"))
    {
        return true;
    }

    matches!(
        lower.as_str(),
        "divine orb"
            | "hinekora's lock"
            | "blessed orb"
            | "exalted orb"
            | "greater exalted orb"
            | "perfect exalted orb"
            | "chaos orb"
            | "greater chaos orb"
            | "perfect chaos orb"
            | "orb of annulment"
            | "fracturing orb"
            | "orb of alchemy"
            | "regal orb"
            | "greater regal orb"
            | "perfect regal orb"
            | "orb of transmutation"
            | "greater orb of transmutation"
            | "perfect orb of transmutation"
            | "orb of augmentation"
            | "greater orb of augmentation"
            | "perfect orb of augmentation"
            | "vaal orb"
            | "orb of chance"
            | "artificer's orb"
            | "arcanist's etcher"
            | "blacksmith's whetstone"
            | "armourer's scrap"
            | "glassblower's bauble"
            | "gemcutter's prism"
    )
}

fn currency_sort_rank(c: &CatalogCurrencyDto) -> (u8, u16) {
    match c.id.as_str() {
        "divine-orb" => (0, 1),
        "exalted-orb" => (0, 2),
        "greater-exalted-orb" => (0, 3),
        "perfect-exalted-orb" => (0, 4),
        "chaos-orb" => (0, 5),
        "greater-chaos-orb" => (0, 6),
        "perfect-chaos-orb" => (0, 7),
        "orb-of-annulment" => (0, 8),
        "fracturing-orb" => (0, 9),
        "orb-of-alchemy" => (0, 10),
        "regal-orb" => (0, 11),
        "greater-regal-orb" => (0, 12),
        "perfect-regal-orb" => (0, 13),
        "orb-of-transmutation" => (0, 14),
        "greater-orb-of-transmutation" => (0, 15),
        "perfect-orb-of-transmutation" => (0, 16),
        "orb-of-augmentation" => (0, 17),
        "greater-orb-of-augmentation" => (0, 18),
        "perfect-orb-of-augmentation" => (0, 19),
        "vaal-orb" => (0, 20),
        "orb-of-chance" => (0, 21),
        "blessed-orb" => (0, 22),
        "hinekoras-lock" => (0, 23),
        "astrids-creativity" => (0, 24),
        "artificers-orb" => (0, 25),
        "omen-of-sinistral-exaltation" => (1, 1),
        "omen-of-dextral-exaltation" => (1, 2),
        "omen-of-greater-exaltation" => (1, 3),
        "omen-of-catalysing-exaltation" => (1, 4),
        "omen-of-sinistral-coronation" => (1, 5),
        "omen-of-dextral-coronation" => (1, 6),
        "omen-of-sinistral-necromancy" => (1, 7),
        "omen-of-dextral-necromancy" => (1, 8),
        "omen-of-abyssal-echoes" => (1, 9),
        "omen-of-the-sovereign" => (1, 10),
        "omen-of-the-liege" => (1, 11),
        "omen-of-the-blackblooded" => (1, 12),
        "omen-of-light" => (1, 13),
        "omen-of-sinistral-crystallisation" => (1, 14),
        "omen-of-dextral-crystallisation" => (1, 15),
        "omen-of-sinistral-annulment" => (1, 16),
        "omen-of-dextral-annulment" => (1, 17),
        "omen-of-greater-annulment" => (1, 18),
        "omen-of-sinistral-alchemy" => (1, 19),
        "omen-of-dextral-alchemy" => (1, 20),
        "omen-of-sinistral-erasure" => (1, 21),
        "omen-of-dextral-erasure" => (1, 22),
        "omen-of-whittling" => (1, 23),
        "omen-of-homogenising-exaltation" => (1, 24),
        "omen-of-homogenising-coronation" => (1, 25),
        "omen-of-putrefaction" => (1, 26),
        "omen-of-sanctification" => (1, 27),
        "omen-of-corruption" => (1, 28),
        "preserved-jawbone" => (2, 1),
        "ancient-jawbone" => (2, 2),
        "gnawed-jawbone" => (2, 3),
        "preserved-collarbone" => (2, 4),
        "ancient-collarbone" => (2, 5),
        "gnawed-collarbone" => (2, 6),
        "preserved-rib" => (2, 7),
        "ancient-rib" => (2, 8),
        "gnawed-rib" => (2, 9),
        _ => match c.category.as_str() {
            "Currency" => (0, 100),
            "Omens" => (1, 100),
            "Abyss" => (2, 100),
            "Breach" => (2, 150),
            "Runes" => (2, 175),
            "Essences" => (3, 100),
            _ => (4, 100),
        },
    }
}

fn push_unique_icon(out: &mut Vec<String>, icon: String) {
    if !icon.is_empty() && !out.contains(&icon) {
        out.push(icon);
    }
}

fn push_slug_icon<S: std::hash::BuildHasher>(
    out: &mut Vec<String>,
    currency_icons: &HashMap<String, String, S>,
    slug: &str,
) {
    if let Some(icon) = currency_icons.get(slug) {
        push_unique_icon(out, icon.clone());
    }
}

fn push_essence_icon<S: std::hash::BuildHasher>(
    out: &mut Vec<String>,
    currency_icons: &HashMap<String, String, S>,
    ess_slug: &str,
) {
    if let Some(icon) = currency_icons
        .get(ess_slug)
        .or_else(|| currency_icons.get(&normalize_currency_key(ess_slug)))
    {
        push_unique_icon(out, icon.clone());
    }
}

fn regal_orb_slug(suffix: &str) -> &'static str {
    if suffix.ends_with("perfect_regal") {
        "perfect-regal-orb"
    } else if suffix.ends_with("greater_regal") {
        "greater-regal-orb"
    } else {
        "regal-orb"
    }
}

fn exalt_orb_slug(suffix: &str) -> &'static str {
    let clean = strip_catalyst_quality_suffix(suffix);
    if clean.ends_with("perfect_exalt") {
        "perfect-exalted-orb"
    } else if clean.ends_with("greater_exalt") {
        "greater-exalted-orb"
    } else {
        "exalted-orb"
    }
}

fn chaos_orb_slug(suffix: &str) -> &'static str {
    if suffix.ends_with("perfect_chaos") {
        "perfect-chaos-orb"
    } else if suffix.ends_with("greater_chaos") {
        "greater-chaos-orb"
    } else {
        "chaos-orb"
    }
}

/// Resolves ALL extracted PNG icon filenames for a solver `action_id` in display order
/// (e.g. `[omen_icon, orb_icon]` for composite Omen + Orb actions), deduplicated.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn resolve_action_icons_for_class<S: std::hash::BuildHasher>(
    action_id: &str,
    item_class_id: &str,
    currency_icons: &HashMap<String, String, S>,
    best_base_icon: Option<&str>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut action_id = action_id;
    loop {
        if let Some(inner) = action_id.strip_prefix("hinekora_lock_") {
            push_slug_icon(&mut out, currency_icons, "hinekoras-lock");
            action_id = inner;
        } else if let Some(inner) = action_id.strip_prefix("lock_preview_") {
            push_slug_icon(&mut out, currency_icons, "hinekoras-lock");
            action_id = inner;
        } else if let Some(inner) = action_id.strip_prefix("lock_joint_") {
            push_slug_icon(&mut out, currency_icons, "hinekoras-lock");
            action_id = inner.split("__or__").next().unwrap_or(inner);
        } else if let Some(inner) = action_id.strip_prefix("lock_accept_") {
            action_id = inner;
        } else {
            break;
        }
    }
    if let Some((currency, _)) = CraftCurrency::parse_forgemark_action_id(action_id) {
        push_slug_icon(
            &mut out,
            currency_icons,
            craft_currency_slug_for_class(currency, item_class_id),
        );
        return out;
    }
    if action_id.starts_with("buy_")
        || matches!(
            action_id,
            "enter_market"
                | "continue_current"
                | "restart"
                | "sell_and_restart"
                | "new_white_base"
                | "scour"
        )
    {
        if let Some(icon) = best_base_icon {
            push_unique_icon(&mut out, icon.to_owned());
        }
        return out;
    }
    if action_id == "lock_reject_reset" {
        push_slug_icon(&mut out, currency_icons, "blessed-orb");
        return out;
    }
    if action_id == "lock_reject_divine" {
        push_slug_icon(&mut out, currency_icons, "divine-orb");
        return out;
    }
    if action_id == "lock_reject_light_annul" {
        push_slug_icon(&mut out, currency_icons, "omen-of-light");
        push_slug_icon(&mut out, currency_icons, "orb-of-annulment");
        return out;
    }
    if action_id.starts_with("lock_") || action_id.starts_with("hinekora_lock") {
        push_slug_icon(&mut out, currency_icons, "hinekoras-lock");
        return out;
    }
    if let Some(ess_slug) = action_id.strip_prefix("essence_") {
        push_essence_icon(&mut out, currency_icons, ess_slug);
        return out;
    }
    if let Some(rest) = action_id.strip_prefix("sinistral_crystallisation_") {
        push_slug_icon(
            &mut out,
            currency_icons,
            "omen-of-sinistral-crystallisation",
        );
        let ess_slug = rest.strip_prefix("essence_").unwrap_or(rest);
        push_essence_icon(&mut out, currency_icons, ess_slug);
        return out;
    }
    if let Some(rest) = action_id.strip_prefix("dextral_crystallisation_") {
        push_slug_icon(&mut out, currency_icons, "omen-of-dextral-crystallisation");
        let ess_slug = rest.strip_prefix("essence_").unwrap_or(rest);
        push_essence_icon(&mut out, currency_icons, ess_slug);
        return out;
    }

    let class_bones =
        find_item_class_spec(item_class_id).map_or(JAWBONE_KEYS, |s| s.abyssal_bone_keys);
    let preserved_bone_slug = class_bones.first().copied().unwrap_or("preserved-jawbone");
    let gnawed_bone_slug = class_bones.get(1).copied().unwrap_or("gnawed-jawbone");
    let ancient_bone_slug = class_bones.get(2).copied().unwrap_or("ancient-jawbone");

    match action_id {
        "transmute" => push_slug_icon(&mut out, currency_icons, "orb-of-transmutation"),
        "greater_transmute" => {
            push_slug_icon(&mut out, currency_icons, "greater-orb-of-transmutation");
        }
        "perfect_transmute" => {
            push_slug_icon(&mut out, currency_icons, "perfect-orb-of-transmutation");
        }
        "augment" => push_slug_icon(&mut out, currency_icons, "orb-of-augmentation"),
        "greater_augment" => {
            push_slug_icon(&mut out, currency_icons, "greater-orb-of-augmentation");
        }
        "perfect_augment" => {
            push_slug_icon(&mut out, currency_icons, "perfect-orb-of-augmentation");
        }
        "regal" => push_slug_icon(&mut out, currency_icons, "regal-orb"),
        "greater_regal" => push_slug_icon(&mut out, currency_icons, "greater-regal-orb"),
        "perfect_regal" => push_slug_icon(&mut out, currency_icons, "perfect-regal-orb"),
        "alchemy" | "alchemy_magic" => push_slug_icon(&mut out, currency_icons, "orb-of-alchemy"),
        "sinistral_alchemy" | "sinistral_alchemy_magic" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-alchemy");
            push_slug_icon(&mut out, currency_icons, "orb-of-alchemy");
        }
        "dextral_alchemy" | "dextral_alchemy_magic" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-dextral-alchemy");
            push_slug_icon(&mut out, currency_icons, "orb-of-alchemy");
        }
        "exalt" => push_slug_icon(&mut out, currency_icons, "exalted-orb"),
        "greater_exalt" => push_slug_icon(&mut out, currency_icons, "greater-exalted-orb"),
        "perfect_exalt" => push_slug_icon(&mut out, currency_icons, "perfect-exalted-orb"),
        "chaos" => push_slug_icon(&mut out, currency_icons, "chaos-orb"),
        "greater_chaos" => push_slug_icon(&mut out, currency_icons, "greater-chaos-orb"),
        "perfect_chaos" => push_slug_icon(&mut out, currency_icons, "perfect-chaos-orb"),
        "annul" => push_slug_icon(&mut out, currency_icons, "orb-of-annulment"),
        "light_annul" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-light");
            push_slug_icon(&mut out, currency_icons, "orb-of-annulment");
        }
        "sinistral_annul" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-annulment");
            push_slug_icon(&mut out, currency_icons, "orb-of-annulment");
        }
        "dextral_annul" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-dextral-annulment");
            push_slug_icon(&mut out, currency_icons, "orb-of-annulment");
        }
        "greater_annul" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-greater-annulment");
            push_slug_icon(&mut out, currency_icons, "orb-of-annulment");
        }
        "greater_sinistral_annul" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-greater-annulment");
            push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-annulment");
            push_slug_icon(&mut out, currency_icons, "orb-of-annulment");
        }
        "greater_dextral_annul" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-greater-annulment");
            push_slug_icon(&mut out, currency_icons, "omen-of-dextral-annulment");
            push_slug_icon(&mut out, currency_icons, "orb-of-annulment");
        }
        "fracturing_orb" => push_slug_icon(&mut out, currency_icons, "fracturing-orb"),
        "divine" => push_slug_icon(&mut out, currency_icons, "divine-orb"),
        "sanctify_divine" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-sanctification");
            push_slug_icon(&mut out, currency_icons, "divine-orb");
        }
        "vaal_orb" => push_slug_icon(&mut out, currency_icons, "vaal-orb"),
        "corruption_vaal_orb" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-corruption");
            push_slug_icon(&mut out, currency_icons, "vaal-orb");
        }
        "putrefaction_desecrate" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-putrefaction");
            if currency_icons.contains_key(preserved_bone_slug) {
                push_slug_icon(&mut out, currency_icons, preserved_bone_slug);
            } else {
                push_slug_icon(&mut out, currency_icons, gnawed_bone_slug);
            }
        }
        "artificer_orb" | "artificers-orb" => {
            push_slug_icon(&mut out, currency_icons, "artificers-orb");
        }
        "socket_astrids_creativity" => {
            push_slug_icon(&mut out, currency_icons, "astrids-creativity");
        }
        "socket_astrids_creativity_artificer" => {
            push_slug_icon(&mut out, currency_icons, "artificers-orb");
            push_slug_icon(&mut out, currency_icons, "astrids-creativity");
        }
        "abyssal_desecration" | "resolve_desecration_roll" => {
            push_slug_icon(&mut out, currency_icons, preserved_bone_slug);
        }
        "abyssal_echoes_desecration" => {
            push_slug_icon(&mut out, currency_icons, "omen-of-abyssal-echoes");
            push_slug_icon(&mut out, currency_icons, preserved_bone_slug);
        }
        id if id == "abyssal_echoes_reveal" || id.starts_with("abyssal_echoes_reveal_") => {
            // Bone and optional Lich Omen were already consumed on the Desecrate step; only Echoes is spent here.
            push_slug_icon(&mut out, currency_icons, "omen-of-abyssal-echoes");
        }
        id if id == "reveal_well" || id.starts_with("reveal_well_") => {}
        id if id.starts_with("sinistral_necromancy_")
            || id.starts_with("dextral_necromancy_")
            || id.starts_with("sovereign_")
            || id.starts_with("liege_")
            || id.starts_with("blackblooded_")
            || id.starts_with("gnawed_bone")
            || id.starts_with("preserved_bone")
            || id.starts_with("ancient_bone") =>
        {
            let mut rest = id;
            if let Some(r) = rest.strip_prefix("sinistral_necromancy_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-necromancy");
                rest = r;
            } else if let Some(r) = rest.strip_prefix("dextral_necromancy_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-dextral-necromancy");
                rest = r;
            }
            if let Some(r) = rest.strip_prefix("sovereign_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-the-sovereign");
                rest = r;
            } else if let Some(r) = rest.strip_prefix("liege_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-the-liege");
                rest = r;
            } else if let Some(r) = rest.strip_prefix("blackblooded_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-the-blackblooded");
                rest = r;
            }
            if rest.starts_with("gnawed_bone") {
                push_slug_icon(&mut out, currency_icons, gnawed_bone_slug);
            } else if rest.starts_with("ancient_bone") {
                push_slug_icon(&mut out, currency_icons, ancient_bone_slug);
            } else {
                push_slug_icon(&mut out, currency_icons, preserved_bone_slug);
            }
        }
        id if id.starts_with("whittling_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-whittling");
            let rest = &id["whittling_".len()..];
            if let Some(tail) = rest.strip_prefix("sinistral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-erasure");
                push_slug_icon(&mut out, currency_icons, chaos_orb_slug(tail));
            } else if let Some(tail) = rest.strip_prefix("dextral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-dextral-erasure");
                push_slug_icon(&mut out, currency_icons, chaos_orb_slug(tail));
            } else {
                push_slug_icon(&mut out, currency_icons, chaos_orb_slug(rest));
            }
        }
        id if id.starts_with("sinistral_erasure_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-erasure");
            push_slug_icon(&mut out, currency_icons, chaos_orb_slug(id));
        }
        id if id.starts_with("dextral_erasure_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-dextral-erasure");
            push_slug_icon(&mut out, currency_icons, chaos_orb_slug(id));
        }
        id if id.starts_with("sinistral_coronation_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-coronation");
            push_slug_icon(&mut out, currency_icons, regal_orb_slug(id));
        }
        id if id.starts_with("dextral_coronation_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-dextral-coronation");
            push_slug_icon(&mut out, currency_icons, regal_orb_slug(id));
        }
        id if id.starts_with("homogenising_coronation_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-homogenising-coronation");
            push_slug_icon(&mut out, currency_icons, regal_orb_slug(id));
        }
        id if id.starts_with("catalysing_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-catalysing-exaltation");
            let mut rest = strip_catalyst_quality_suffix(&id["catalysing_".len()..]);
            if let Some(after) = rest
                .strip_prefix("greater_exaltation_")
                .or_else(|| rest.strip_prefix("greater_"))
            {
                push_slug_icon(&mut out, currency_icons, "omen-of-greater-exaltation");
                rest = after;
            }
            if let Some(after) = rest.strip_prefix("sinistral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-exaltation");
                rest = after;
            } else if let Some(after) = rest.strip_prefix("dextral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-dextral-exaltation");
                rest = after;
            }
            let orb_slug = exalt_orb_slug(rest);
            if let Some(cat_raw) = rest
                .strip_suffix("_perfect_exalt")
                .or_else(|| rest.strip_suffix("_greater_exalt"))
                .or_else(|| rest.strip_suffix("_exalt"))
                && !cat_raw.is_empty()
            {
                let cat_slug = cat_raw.replace('_', "-");
                push_slug_icon(&mut out, currency_icons, &cat_slug);
            }
            push_slug_icon(&mut out, currency_icons, orb_slug);
        }
        id if id.starts_with("greater_omen_")
            || id.starts_with("greater_exaltation_")
            || id.starts_with("greater_sinistral_")
            || id.starts_with("greater_dextral_") =>
        {
            push_slug_icon(&mut out, currency_icons, "omen-of-greater-exaltation");
            let rest = id
                .strip_prefix("greater_omen_")
                .or_else(|| id.strip_prefix("greater_exaltation_"))
                .or_else(|| id.strip_prefix("greater_"))
                .unwrap_or(id);
            if let Some(tail) = rest.strip_prefix("sinistral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-exaltation");
                push_slug_icon(&mut out, currency_icons, exalt_orb_slug(tail));
            } else if let Some(tail) = rest.strip_prefix("dextral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-dextral-exaltation");
                push_slug_icon(&mut out, currency_icons, exalt_orb_slug(tail));
            } else {
                push_slug_icon(&mut out, currency_icons, exalt_orb_slug(rest));
            }
        }
        id if id.starts_with("homogenising_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-homogenising-exaltation");
            let mut rest = &id["homogenising_".len()..];
            if let Some(after) = rest
                .strip_prefix("greater_exaltation_")
                .or_else(|| rest.strip_prefix("greater_omen_"))
            {
                push_slug_icon(&mut out, currency_icons, "omen-of-greater-exaltation");
                rest = after;
            } else if let Some(after) = rest.strip_prefix("greater_")
                && (after.starts_with("sinistral_")
                    || after.starts_with("dextral_")
                    || after == "greater_exalt"
                    || after == "perfect_exalt")
            {
                push_slug_icon(&mut out, currency_icons, "omen-of-greater-exaltation");
                rest = after;
            }
            if let Some(tail) = rest.strip_prefix("sinistral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-exaltation");
                push_slug_icon(&mut out, currency_icons, exalt_orb_slug(tail));
            } else if let Some(tail) = rest.strip_prefix("dextral_") {
                push_slug_icon(&mut out, currency_icons, "omen-of-dextral-exaltation");
                push_slug_icon(&mut out, currency_icons, exalt_orb_slug(tail));
            } else {
                push_slug_icon(&mut out, currency_icons, exalt_orb_slug(rest));
            }
        }
        id if id.starts_with("sinistral_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-sinistral-exaltation");
            push_slug_icon(&mut out, currency_icons, exalt_orb_slug(id));
        }
        id if id.starts_with("dextral_") => {
            push_slug_icon(&mut out, currency_icons, "omen-of-dextral-exaltation");
            push_slug_icon(&mut out, currency_icons, exalt_orb_slug(id));
        }
        _ => {}
    }
    out
}

/// Resolves an extracted PNG icon filename for a solver `PlanStep.action_id` for `item_class_id`.
#[must_use]
pub fn resolve_action_icon_for_class<S: std::hash::BuildHasher>(
    action_id: &str,
    item_class_id: &str,
    currency_icons: &HashMap<String, String, S>,
    best_base_icon: Option<&str>,
) -> Option<String> {
    resolve_action_icons_for_class(action_id, item_class_id, currency_icons, best_base_icon)
        .into_iter()
        .next()
}

/// Resolves an extracted PNG icon filename for a solver `PlanStep.action_id` (Wand default).
#[must_use]
pub fn resolve_action_icon<S: std::hash::BuildHasher>(
    action_id: &str,
    currency_icons: &HashMap<String, String, S>,
    best_base_icon: Option<&str>,
) -> Option<String> {
    resolve_action_icon_for_class(action_id, "Wand", currency_icons, best_base_icon)
}

/// Labeled fallback estimate (`0.05 Ex`) shared identically by Wallet (`PriceStatus::Estimated`)
/// and Solver ONLY when common Magic orbs have no live quote on `poe.ninja`.
fn common_orb_estimated_fallback_ex(slug: &str) -> Option<f64> {
    match slug {
        "orb-of-transmutation" | "transmute" | "orb-of-augmentation" | "augment" => Some(0.05),
        _ => None,
    }
}

fn lookup_currency_price_ex(prices: &MarketPrices, slug: &str, name_en: &str) -> Option<f64> {
    prices
        .price_in_exalted(slug)
        .or_else(|| prices.price_in_exalted(name_en))
        .or_else(|| match slug {
            "exalted-orb" => prices.price_in_exalted("exalted"),
            "divine-orb" => prices.price_in_exalted("divine"),
            "chaos-orb" => prices.price_in_exalted("chaos"),
            "orb-of-annulment" => prices.price_in_exalted("annul"),
            "regal-orb" => prices.price_in_exalted("regal"),
            "orb-of-alchemy" => prices.price_in_exalted("alchemy"),
            "orb-of-transmutation" => prices.price_in_exalted("transmute"),
            "orb-of-augmentation" => prices.price_in_exalted("augment"),
            "artificers-orb" => prices.price_in_exalted("artificers"),
            "blessed-orb" => prices.price_in_exalted("blessed"),
            "vaal-orb" => prices.price_in_exalted("vaal"),
            _ => None,
        })
}

/// Converts normalized `MarketPrices` into solver `CurrencyPriceTable` (in Exalted Orbs)
/// using the Abyssal Bone currency matching `item_class_id`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn market_to_price_table_for_class(
    prices: &MarketPrices,
    item_class_id: &str,
) -> CurrencyPriceTable {
    let spec = find_item_class_spec(item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    let def = CurrencyPriceTable::default();
    let div_rate = if prices.divine_to_exalted.is_finite() && prices.divine_to_exalted > 0.0 {
        prices.divine_to_exalted
    } else {
        def.divine_to_exalted
    };
    let div_scale = fallback_div_scale(div_rate);
    let get = |keys: &[&str], fallback: f64| -> f64 {
        for &k in keys {
            if let Some(v) = prices.price_in_exalted(k)
                && v.is_finite()
                && v > 0.0
            {
                return v;
            }
        }
        fallback * div_scale
    };

    CurrencyPriceTable {
        divine_to_exalted: div_rate,
        transmute: get(&["transmute", "orb-of-transmutation"], def.transmute),
        greater_transmute: get(
            &["greater-orb-of-transmutation", "greater-transmute"],
            def.greater_transmute,
        ),
        perfect_transmute: get(
            &["perfect-orb-of-transmutation", "perfect-transmute"],
            def.perfect_transmute,
        ),
        augment: get(&["augment", "orb-of-augmentation"], def.augment),
        greater_augment: get(
            &["greater-orb-of-augmentation", "greater-augment"],
            def.greater_augment,
        ),
        perfect_augment: get(
            &["perfect-orb-of-augmentation", "perfect-augment"],
            def.perfect_augment,
        ),
        regal: get(&["regal", "regal-orb"], def.regal),
        greater_regal: get(&["greater-regal-orb", "greater-regal"], def.greater_regal),
        perfect_regal: get(&["perfect-regal-orb", "perfect-regal"], def.perfect_regal),
        alchemy: get(&["alchemy", "orb-of-alchemy"], def.alchemy),
        exalted: prices
            .price_in_exalted("exalted")
            .or_else(|| prices.price_in_exalted("exalted-orb"))
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(def.exalted),
        greater_exalted: get(&["greater-exalted-orb"], def.greater_exalted),
        perfect_exalted: get(&["perfect-exalted-orb"], def.perfect_exalted),
        chaos: get(&["chaos", "chaos-orb"], def.chaos),
        greater_chaos: get(&["greater-chaos-orb", "greater-chaos"], def.greater_chaos),
        perfect_chaos: get(&["perfect-chaos-orb", "perfect-chaos"], def.perfect_chaos),
        annul: get(&["annul", "orb-of-annulment"], def.annul),
        divine: prices
            .price_in_exalted("divine")
            .or_else(|| prices.price_in_exalted("divine-orb"))
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(div_rate),
        fracturing: get(&["fracturing-orb"], def.fracturing),
        forgemarks: CraftCurrency::FORGEMARKS.map(|currency| {
            get(
                &[craft_currency_slug_for_class(currency, item_class_id)],
                default_forgemark_fallback_ex(currency),
            )
        }),
        omen_sinistral_exalt: get(&["omen-of-sinistral-exaltation"], def.omen_sinistral_exalt),
        omen_dextral_exalt: get(&["omen-of-dextral-exaltation"], def.omen_dextral_exalt),
        omen_greater_exalt: get(&["omen-of-greater-exaltation"], def.omen_greater_exalt),
        omen_homogenising_exalt: get(
            &["omen-of-homogenising-exaltation"],
            def.omen_homogenising_exalt,
        ),
        omen_sinistral_coronation: get(
            &["omen-of-sinistral-coronation"],
            def.omen_sinistral_coronation,
        ),
        omen_dextral_coronation: get(&["omen-of-dextral-coronation"], def.omen_dextral_coronation),
        omen_homogenising_coronation: get(
            &["omen-of-homogenising-coronation"],
            def.omen_homogenising_coronation,
        ),
        omen_sinistral_annul: get(&["omen-of-sinistral-annulment"], def.omen_sinistral_annul),
        omen_dextral_annul: get(&["omen-of-dextral-annulment"], def.omen_dextral_annul),
        omen_light: get(&["omen-of-light"], def.omen_light),
        omen_sinistral_crystallisation: get(
            &["omen-of-sinistral-crystallisation"],
            def.omen_sinistral_crystallisation,
        ),
        omen_dextral_crystallisation: get(
            &["omen-of-dextral-crystallisation"],
            def.omen_dextral_crystallisation,
        ),
        omen_sinistral_necromancy: get(
            &["omen-of-sinistral-necromancy"],
            def.omen_sinistral_necromancy,
        ),
        omen_dextral_necromancy: get(&["omen-of-dextral-necromancy"], def.omen_dextral_necromancy),
        omen_abyssal_echoes: get(&["omen-of-abyssal-echoes"], def.omen_abyssal_echoes),
        omen_sinistral_erasure: get(&["omen-of-sinistral-erasure"], def.omen_sinistral_erasure),
        omen_dextral_erasure: get(&["omen-of-dextral-erasure"], def.omen_dextral_erasure),
        omen_whittling: get(&["omen-of-whittling"], def.omen_whittling),
        abyssal_bone: get(
            &[spec
                .abyssal_bone_keys
                .first()
                .copied()
                .unwrap_or("preserved-jawbone")],
            def.abyssal_bone,
        ),
        gnawed_bone: get(
            &[spec
                .abyssal_bone_keys
                .get(1)
                .copied()
                .unwrap_or("gnawed-jawbone")],
            def.gnawed_bone,
        ),
        ancient_bone: get(
            &[spec
                .abyssal_bone_keys
                .get(2)
                .copied()
                .unwrap_or("ancient-jawbone")],
            def.ancient_bone,
        ),
        omen_sovereign: get(&["omen-of-the-sovereign"], def.omen_sovereign),
        omen_liege: get(&["omen-of-the-liege"], def.omen_liege),
        omen_blackblooded: get(&["omen-of-the-blackblooded"], def.omen_blackblooded),
        omen_catalysing_exalt: get(
            &["omen-of-catalysing-exaltation"],
            def.omen_catalysing_exalt,
        ),
        omen_greater_annul: get(&["omen-of-greater-annulment"], def.omen_greater_annul),
        omen_sinistral_alchemy: get(&["omen-of-sinistral-alchemy"], def.omen_sinistral_alchemy),
        omen_dextral_alchemy: get(&["omen-of-dextral-alchemy"], def.omen_dextral_alchemy),
        omen_putrefaction: get(&["omen-of-putrefaction"], def.omen_putrefaction),
        omen_sanctification: get(&["omen-of-sanctification"], def.omen_sanctification),
        omen_corruption: get(&["omen-of-corruption"], def.omen_corruption),
        vaal_orb: get(&["vaal-orb", "vaal"], def.vaal_orb),
        hinekoras_lock: get(&["hinekoras-lock", "hinekora-s-lock"], def.hinekoras_lock),
        blessed_orb: get(&["blessed-orb", "blessed"], def.blessed_orb),
        artificers_orb: get(
            &["artificers-orb", "artificers", "Artificer's Orb"],
            def.artificers_orb,
        ),
        astrids_creativity: get(
            &["astrids-creativity", "Astrid's Creativity"],
            def.astrids_creativity,
        ),
        catalysts: {
            let mut arr = def.catalysts;
            for kind in CatalystKind::ALL {
                let (name_en, _) = kind.names();
                arr[kind as usize] = get(&[kind.slug(), name_en], arr[kind as usize]);
            }
            arr
        },
    }
}

/// Converts normalized `MarketPrices` into solver `CurrencyPriceTable` for Wands.
#[must_use]
pub fn market_to_price_table(prices: &MarketPrices) -> CurrencyPriceTable {
    market_to_price_table_for_class(prices, "Wand")
}

/// Maps `CraftCurrency` back to its canonical slug used in `wallet` and `CatalogCurrencyDto`.
#[must_use]
pub fn craft_currency_slug(c: CraftCurrency) -> &'static str {
    match c {
        CraftCurrency::Transmute => "orb-of-transmutation",
        CraftCurrency::GreaterTransmute => "greater-orb-of-transmutation",
        CraftCurrency::PerfectTransmute => "perfect-orb-of-transmutation",
        CraftCurrency::Augment => "orb-of-augmentation",
        CraftCurrency::GreaterAugment => "greater-orb-of-augmentation",
        CraftCurrency::PerfectAugment => "perfect-orb-of-augmentation",
        CraftCurrency::Regal => "regal-orb",
        CraftCurrency::GreaterRegal => "greater-regal-orb",
        CraftCurrency::PerfectRegal => "perfect-regal-orb",
        CraftCurrency::Alchemy => "orb-of-alchemy",
        CraftCurrency::Exalted => "exalted-orb",
        CraftCurrency::GreaterExalted => "greater-exalted-orb",
        CraftCurrency::PerfectExalted => "perfect-exalted-orb",
        CraftCurrency::Chaos => "chaos-orb",
        CraftCurrency::GreaterChaos => "greater-chaos-orb",
        CraftCurrency::PerfectChaos => "perfect-chaos-orb",
        CraftCurrency::Annul => "orb-of-annulment",
        CraftCurrency::Divine => "divine-orb",
        CraftCurrency::Fracturing => "fracturing-orb",
        CraftCurrency::Forgemark
        | CraftCurrency::GreaterForgemark
        | CraftCurrency::PerfectForgemark
        | CraftCurrency::UpgradingForgemark => craft_currency_slug_for_class(c, "Wand"),
        CraftCurrency::OmenSinistralExalt => "omen-of-sinistral-exaltation",
        CraftCurrency::OmenDextralExalt => "omen-of-dextral-exaltation",
        CraftCurrency::OmenGreaterExalt => "omen-of-greater-exaltation",
        CraftCurrency::OmenHomogenisingExalt => "omen-of-homogenising-exaltation",
        CraftCurrency::OmenSinistralCoronation => "omen-of-sinistral-coronation",
        CraftCurrency::OmenDextralCoronation => "omen-of-dextral-coronation",
        CraftCurrency::OmenHomogenisingCoronation => "omen-of-homogenising-coronation",
        CraftCurrency::OmenSinistralAnnul => "omen-of-sinistral-annulment",
        CraftCurrency::OmenDextralAnnul => "omen-of-dextral-annulment",
        CraftCurrency::OmenLight => "omen-of-light",
        CraftCurrency::OmenSinistralCrystallisation => "omen-of-sinistral-crystallisation",
        CraftCurrency::OmenDextralCrystallisation => "omen-of-dextral-crystallisation",
        CraftCurrency::OmenSinistralNecromancy => "omen-of-sinistral-necromancy",
        CraftCurrency::OmenDextralNecromancy => "omen-of-dextral-necromancy",
        CraftCurrency::OmenAbyssalEchoes => "omen-of-abyssal-echoes",
        CraftCurrency::OmenSinistralErasure => "omen-of-sinistral-erasure",
        CraftCurrency::OmenDextralErasure => "omen-of-dextral-erasure",
        CraftCurrency::OmenWhittling => "omen-of-whittling",
        CraftCurrency::GnawedBone => "gnawed-jawbone",
        CraftCurrency::AbyssalBone => "preserved-jawbone",
        CraftCurrency::AncientBone => "ancient-jawbone",
        CraftCurrency::OmenSovereign => "omen-of-the-sovereign",
        CraftCurrency::OmenLiege => "omen-of-the-liege",
        CraftCurrency::OmenBlackblooded => "omen-of-the-blackblooded",
        CraftCurrency::OmenCatalysingExalt => "omen-of-catalysing-exaltation",
        CraftCurrency::OmenGreaterAnnul => "omen-of-greater-annulment",
        CraftCurrency::OmenSinistralAlchemy => "omen-of-sinistral-alchemy",
        CraftCurrency::OmenDextralAlchemy => "omen-of-dextral-alchemy",
        CraftCurrency::OmenPutrefaction => "omen-of-putrefaction",
        CraftCurrency::OmenSanctification => "omen-of-sanctification",
        CraftCurrency::OmenCorruption => "omen-of-corruption",
        CraftCurrency::VaalOrb => "vaal-orb",
        CraftCurrency::HinekorasLock => "hinekoras-lock",
        CraftCurrency::BlessedOrb => "blessed-orb",
        CraftCurrency::ArtificersOrb => "artificers-orb",
        CraftCurrency::AstridsCreativity => "astrids-creativity",
        CraftCurrency::Catalyst(kind) => kind.slug(),
        CraftCurrency::Essence(_) => "essence",
        CraftCurrency::EntryBase(_) => "entry-base",
        CraftCurrency::SalvageCredit => "salvage-credit",
    }
}

/// Conservative baseline (120 Ex/Div) fallback prices for `PoE` 2 1.0 Forgemarks when live
/// market feeds have no quote; always overridden by live quotes or manual overrides.
const fn default_forgemark_fallback_ex(currency: CraftCurrency) -> f64 {
    match currency {
        CraftCurrency::Forgemark => 25.0,
        CraftCurrency::GreaterForgemark => 90.0,
        CraftCurrency::PerfectForgemark => 300.0,
        CraftCurrency::UpgradingForgemark => 180.0,
        _ => 0.0,
    }
}

/// Maps `CraftCurrency` to its class-appropriate slug (resolving Jawbone / Rib / Collarbone).
#[must_use]
pub fn craft_currency_slug_for_class(c: CraftCurrency, item_class_id: &str) -> &'static str {
    if let Some(i) = CraftCurrency::FORGEMARKS.iter().position(|&mark| mark == c) {
        return match find_item_class_spec(item_class_id).map(|s| s.id) {
            Some("Ring" | "Amulet") => [
                "vermilion-gold",
                "auric-gold",
                "eternal-gold",
                "sanguar-oil",
            ][i],
            Some("Wand" | "Staff" | "Sceptre" | "Bow" | "Crossbow" | "Warstaff" | "Quiver") => [
                "crimson-iron",
                "sanguine-iron",
                "sovereign-iron",
                "sanguar-resin",
            ][i],
            Some(_) => [
                "scarlet-hide",
                "incurable-hide",
                "undying-hide",
                "sanguar-thread",
            ][i],
            None => "",
        };
    }
    let spec = find_item_class_spec(item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    match c {
        CraftCurrency::AbyssalBone => spec
            .abyssal_bone_keys
            .first()
            .copied()
            .unwrap_or("preserved-jawbone"),
        CraftCurrency::GnawedBone => spec
            .abyssal_bone_keys
            .get(1)
            .copied()
            .unwrap_or("gnawed-jawbone"),
        CraftCurrency::AncientBone => spec
            .abyssal_bone_keys
            .get(2)
            .copied()
            .unwrap_or("ancient-jawbone"),
        _ => craft_currency_slug(c),
    }
}

/// Returns sorted, deduplicated display names of currencies/essences/alloys used in `report`
/// whose price came from an offline or scaled fallback instead of a live `poe.ninja`/`poe2scout`
/// quote.
#[must_use]
pub fn collect_fallback_price_currencies(
    report: &poe2_solver::CraftReport,
    prices: &MarketPrices,
    item_class_id: &str,
) -> Vec<String> {
    let mut fallback_names: BTreeSet<String> = BTreeSet::new();
    let is_builtin = prices.source == PriceSource::BuiltinFallback;
    for strategy in &report.strategies {
        for usage in &strategy.breakdown {
            if usage.expected_qty <= 1e-12 {
                continue;
            }
            match usage.currency {
                CraftCurrency::EntryBase(_) | CraftCurrency::SalvageCredit => {}
                CraftCurrency::Exalted | CraftCurrency::Divine => {
                    if is_builtin {
                        fallback_names.insert(usage.name_en.clone());
                    }
                }
                CraftCurrency::Essence(_) => {
                    let slug = normalize_currency_key(&usage.name_en);
                    let has_live = !is_builtin
                        && lookup_currency_price_ex(prices, &slug, &usage.name_en)
                            .is_some_and(|p| p.is_finite() && p > 0.0);
                    if !has_live {
                        fallback_names.insert(usage.name_en.clone());
                    }
                }
                c => {
                    let slug = craft_currency_slug_for_class(c, item_class_id);
                    let has_live = !is_builtin
                        && lookup_currency_price_ex(prices, slug, &usage.name_en)
                            .is_some_and(|p| p.is_finite() && p > 0.0);
                    if !has_live {
                        fallback_names.insert(usage.name_en.clone());
                    }
                }
            }
        }
    }
    fallback_names.into_iter().collect()
}

/// Resolves canonical sorted target base IDs for a [`SolveRequest`].
/// Prefers stable string `allowed_base_keys` over numeric `allowed_base_ids`.
/// If `current_item` specifies a `base_id`, only that actual item's base is solved.
#[must_use]
pub fn resolve_target_bases(req: &SolveRequest, dto: &WandCatalogDto) -> Vec<u16> {
    if let Some(ref cur) = req.current_item
        && let Some(bid) = cur.base_id
        && dto.bases.iter().any(|b| b.base_id == bid)
    {
        return vec![bid];
    }
    let mut ids: Vec<u16> = if req.allowed_base_keys.is_empty() {
        req.allowed_base_ids
            .iter()
            .copied()
            .filter(|id| dto.bases.iter().any(|b| b.base_id == *id))
            .collect()
    } else {
        req.allowed_base_keys
            .iter()
            .filter_map(|k| {
                let kt = k.trim();
                dto.bases
                    .iter()
                    .find(|b| b.id == kt || b.name_en.eq_ignore_ascii_case(kt))
                    .map(|b| b.base_id)
            })
            .collect()
    };
    ids.sort_unstable();
    ids.dedup();
    if req.starting_quality > 0 && item_class_supports_quality(&dto.item_class_id) {
        let compat: Vec<u16> = ids
            .iter()
            .copied()
            .filter(|id| {
                dto.bases
                    .iter()
                    .find(|b| b.base_id == *id)
                    .is_some_and(|b| b.max_quality >= req.starting_quality)
            })
            .collect();
        if !compat.is_empty() {
            ids = compat;
        }
    }
    ids.truncate(4);
    if ids.is_empty() {
        let fallback =
            if req.starting_quality > 0 && item_class_supports_quality(&dto.item_class_id) {
                dto.bases
                    .iter()
                    .find(|b| {
                        b.max_quality >= req.starting_quality
                            && !b.tags.iter().any(|t| t.starts_with("no_"))
                    })
                    .or_else(|| {
                        dto.bases
                            .iter()
                            .find(|b| b.max_quality >= req.starting_quality)
                    })
            } else {
                None
            }
            .or_else(|| {
                dto.bases
                    .iter()
                    .find(|b| !b.tags.iter().any(|t| t.starts_with("no_")))
            })
            .or_else(|| dto.bases.first())
            .map_or(1, |b| b.base_id);
        ids.push(fallback);
    }
    ids
}

/// Builds a solver-ready [`CraftPool`] and [`CraftSolveConfig`] for one specific base ID.
///
/// # Errors
/// Returns [`AppError::BadRequest`] or [`AppError::Unreachable`] if goal conditions, base
/// selection, or budget are invalid or jointly infeasible.
pub fn build_solve_inputs_for_base(
    req: &SolveRequest,
    selected_base_id: u16,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    dto: &WandCatalogDto,
) -> Result<(CraftPool, CraftSolveConfig), AppError> {
    build_solve_inputs_for_base_at_ilvl(req, selected_base_id, None, catalog, weights, prices, dto)
}

fn detect_mod_lich_target(raw_mod: &ModRecord) -> LichTarget {
    if raw_mod.domain != DOMAIN_UNVEILED {
        return LichTarget::None;
    }
    for sw in &raw_mod.spawn_weights {
        if sw.weight <= 0 {
            continue;
        }
        let t = sw.tag_id.to_ascii_lowercase();
        if t.contains("ulaman") {
            return LichTarget::Ulaman;
        }
        if t.contains("amanamu") {
            return LichTarget::Amanamu;
        }
        if t.contains("kurgal") {
            return LichTarget::Kurgal;
        }
    }
    let id_low = raw_mod.id.to_ascii_lowercase();
    let name_low = raw_mod.name_en.to_ascii_lowercase();
    if id_low.contains("ulaman") || name_low.contains("ulaman") {
        LichTarget::Ulaman
    } else if id_low.contains("amanamu") || name_low.contains("amanamu") {
        LichTarget::Amanamu
    } else if id_low.contains("kurgal") || name_low.contains("kurgal") {
        LichTarget::Kurgal
    } else {
        LichTarget::None
    }
}

pub(crate) fn is_verisium_alloy_essence(ess: &poe2_data::EssenceRecord) -> bool {
    ess.base_item_id.contains("VerisiumAlloy")
        || ess.base_item_id.contains("Alloy")
        || ess.name_en.to_ascii_lowercase().contains("alloy")
}

fn is_essence_replace_on_rare(ess: &poe2_data::EssenceRecord) -> bool {
    if ess.is_perfect
        || is_verisium_alloy_essence(ess)
        || ess.base_item_id.contains("CorruptedEssence")
    {
        return true;
    }
    let name_low = ess.name_en.to_ascii_lowercase();
    name_low.starts_with("perfect essence")
        || matches!(
            name_low.as_str(),
            "essence of delirium"
                | "essence of horror"
                | "essence of hysteria"
                | "essence of insanity"
                | "essence of the abyss"
                | "essence of the breach"
        )
}

fn is_essence_of_the_abyss(ess: &poe2_data::EssenceRecord, slug: &str) -> bool {
    ess.base_item_id.contains("CorruptedEssenceAbyss") || slug == "essence-of-the-abyss"
}

pub(crate) struct BasePoolBundle {
    pub(crate) solver_families: Vec<ModFamilySpec>,
    pub(crate) essences: Vec<EssenceSpec>,
    pub(crate) split_families: HashSet<u16>,
    pub(crate) roll_thresholds: HashMap<u16, Vec<i32>>,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(crate) fn build_base_families_and_essences<S: std::hash::BuildHasher>(
    req: &SolveRequest,
    class_spec: &ItemClassSpec,
    selected_base_tags: &[String],
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    dto: &WandCatalogDto,
    mod_by_id: &HashMap<&str, &ModRecord, S>,
) -> BasePoolBundle {
    // Collect ALL unique per-family `min_roll_value` thresholds (plus exact Sanctification
    // `min_pre_roll` cutoffs when Sanctification is active) so distinct goal requirements and
    // unreachable pre-Sanctification rolls get exact multi-class roll buckets.
    let roll_thresholds = collect_roll_thresholds(req, dto);

    // Build solver ModFamilySpec list using exact base-specific weights for `selected_base_tags`.
    let mut solver_families = Vec::with_capacity(dto.families.len());
    let mut mod_id_to_group_tier: HashMap<String, (u16, u8)> = HashMap::new();
    let mut split_families: HashSet<u16> = HashSet::new();

    for fam in &dto.families {
        let mut tiers = Vec::with_capacity(fam.tiers.len());
        let thresholds = roll_thresholds.get(&fam.mod_group).map(Vec::as_slice);
        let mut any_split = false;

        let family_raw_mods: Vec<&ModRecord> = fam
            .tiers
            .iter()
            .filter_map(|t| mod_by_id.get(t.mod_id.as_str()).copied())
            .collect();

        for t in &fam.tiers {
            mod_id_to_group_tier.insert(t.mod_id.clone(), (fam.mod_group, t.tier));
            let Some(&raw_mod) = mod_by_id.get(t.mod_id.as_str()) else {
                continue;
            };
            let resolved = resolve_item_mod_weight(raw_mod, selected_base_tags, weights);
            let eff_w = match resolved {
                ResolvedWeight::Known { weight, .. } => weight,
                ResolvedWeight::EligibleUnknownWeight { .. } => {
                    calibrated_tier_weight(raw_mod, &family_raw_mods)
                }
                ResolvedWeight::Forbidden { .. } | ResolvedWeight::Missing => 0.0,
            };

            let (std_w, desec_w) = if raw_mod.is_essence_only {
                (0.0, 0.0)
            } else if raw_mod.domain == DOMAIN_UNVEILED {
                (0.0, eff_w)
            } else {
                (eff_w, eff_w * 0.25)
            };

            let roll_class_weights = if let Some(ts) = thresholds
                && !ts.is_empty()
                && let Some(stat) = t.stats.first()
            {
                any_split = true;
                roll_class_weights_for_thresholds(stat, ts)
            } else {
                vec![]
            };

            tiers.push(ModTierSpec {
                tier: t.tier,
                ilvl_req: t.ilvl_req,
                weight: std_w,
                desecration_weight: desec_w,
                roll_class_weights,
                lich_target: detect_mod_lich_target(raw_mod),
            });
        }

        if any_split {
            split_families.insert(fam.mod_group);
        }

        let max_quality_bonus = fam
            .tiers
            .iter()
            .flat_map(|t| t.stats.iter())
            .filter(|s| s.stat_id == "local_maximum_quality_+")
            .map(|s| s.max.max(s.min).clamp(0, i32::from(u8::MAX)) as u8)
            .max()
            .unwrap_or(0);

        solver_families.push(ModFamilySpec {
            mod_group: fam.mod_group,
            exclusion_groups: fam.exclusion_groups.clone(),
            name_en: fam.label_en.clone(),
            name_ru: fam.label_ru.clone(),
            slot: fam.slot,
            tag_mask: infer_stat_tag_mask(fam),
            max_quality_bonus,
            tiers,
        });
    }

    // Build Essences targeting mods for this item class, inspecting BOTH `mod_id` and
    // ALL `outcome_mod_ids` so multi-outcome essences preserve their class-specific mod.
    let div_scale = fallback_div_scale(prices.divine_to_exalted);
    let mut essences = Vec::new();
    let mut seen_ess_targets: HashSet<(String, u16, u8)> = HashSet::new();
    for em in &catalog.essence_mods {
        if !essence_targets_item_class(em, class_spec.id) {
            continue;
        }
        let Some(ess) = catalog
            .essences
            .iter()
            .find(|e| e.base_item_id == em.essence_base_item_id)
        else {
            continue;
        };
        let is_alloy = is_verisium_alloy_essence(ess);
        if (is_alloy && !req.allow_alloys) || (!is_alloy && !req.allow_essences) {
            continue;
        }

        let mut candidate_mod_ids: Vec<&str> = Vec::new();
        if let Some(ref mid) = em.mod_id {
            candidate_mod_ids.push(mid.as_str());
        }
        for mid in &em.outcome_mod_ids {
            if !candidate_mod_ids.contains(&mid.as_str()) {
                candidate_mod_ids.push(mid.as_str());
            }
        }

        let slug = normalize_currency_key(&ess.name_en);
        let is_replace = is_essence_replace_on_rare(ess);
        let is_abyss = is_essence_of_the_abyss(ess, &slug);
        let price = lookup_currency_price_ex(prices, &slug, &ess.name_en)
            .filter(|p| p.is_finite() && *p > 0.0)
            .or_else(|| {
                poe2_market::fallback_price_ex_for_currency(&slug, prices.divine_to_exalted)
                    .or_else(|| {
                        poe2_market::fallback_price_ex_for_currency(
                            &ess.name_en,
                            prices.divine_to_exalted,
                        )
                    })
            })
            .unwrap_or((if is_replace { 75.0 } else { 25.0 }) * div_scale);

        if is_abyss {
            if seen_ess_targets.insert((slug.clone(), 0, 1)) {
                essences.push(EssenceSpec {
                    id: slug,
                    name_en: ess.name_en.clone(),
                    name_ru: ess
                        .name_ru
                        .as_deref()
                        .map(clean_ggg_ru_text)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| ess.name_en.clone()),
                    mode: EssenceMode::ReplaceOnRare,
                    target_mod_group: 0,
                    target_tier: 1,
                    alt_targets: Vec::new(),
                    target_roll_class: None,
                    price,
                    is_abyss_mark: true,
                    max_quality_bonus: 0,
                });
            }
            continue;
        }

        let is_multi_outcome = candidate_mod_ids.len() > 1;
        let mut valid_targets: Vec<(u16, u8)> = Vec::new();
        let mut ess_max_quality_bonus = 0u8;
        for mid in candidate_mod_ids {
            let Some(&(target_group, target_tier)) = mod_id_to_group_tier.get(mid) else {
                continue;
            };
            if let Some(&raw_mod) = mod_by_id.get(mid) {
                if is_essence_mod_banned_on_base(raw_mod, selected_base_tags, is_multi_outcome) {
                    continue;
                }
                let bonus = raw_mod
                    .stats
                    .iter()
                    .filter(|s| s.stat_id == "local_maximum_quality_+")
                    .map(|s| s.max.max(s.min).clamp(0, i32::from(u8::MAX)) as u8)
                    .max()
                    .unwrap_or(0);
                ess_max_quality_bonus = ess_max_quality_bonus.max(bonus);
            }
            if !valid_targets.contains(&(target_group, target_tier)) {
                valid_targets.push((target_group, target_tier));
            }
        }
        let Some(&(primary_group, primary_tier)) = valid_targets.first() else {
            continue;
        };
        if !seen_ess_targets.insert((slug.clone(), primary_group, primary_tier)) {
            continue;
        }
        let alt_targets = valid_targets[1..].to_vec();
        essences.push(EssenceSpec {
            id: slug,
            name_en: ess.name_en.clone(),
            name_ru: ess
                .name_ru
                .as_deref()
                .map(clean_ggg_ru_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ess.name_en.clone()),
            mode: if is_replace {
                EssenceMode::ReplaceOnRare
            } else {
                EssenceMode::UpgradeMagicToRare
            },
            target_mod_group: primary_group,
            target_tier: primary_tier,
            alt_targets,
            target_roll_class: None,
            price,
            is_abyss_mark: false,
            max_quality_bonus: ess_max_quality_bonus,
        });
    }

    // Ensure `Essence of the Abyss` is also emitted if present in `catalog.essences` even when its
    // placeholder mods (`EssenceAbyssPrefix`/`Suffix`) were not linked in `essence_mods`.
    if req.allow_essences {
        for ess in &catalog.essences {
            let slug = normalize_currency_key(&ess.name_en);
            if is_essence_of_the_abyss(ess, &slug) && seen_ess_targets.insert((slug.clone(), 0, 1))
            {
                let price = lookup_currency_price_ex(prices, &slug, &ess.name_en)
                    .filter(|p| p.is_finite() && *p > 0.0)
                    .or_else(|| {
                        poe2_market::fallback_price_ex_for_currency(&slug, prices.divine_to_exalted)
                            .or_else(|| {
                                poe2_market::fallback_price_ex_for_currency(
                                    &ess.name_en,
                                    prices.divine_to_exalted,
                                )
                            })
                    })
                    .unwrap_or(120.0 * div_scale);
                essences.push(EssenceSpec {
                    id: slug,
                    name_en: ess.name_en.clone(),
                    name_ru: ess
                        .name_ru
                        .as_deref()
                        .map(clean_ggg_ru_text)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| ess.name_en.clone()),
                    mode: EssenceMode::ReplaceOnRare,
                    target_mod_group: 0,
                    target_tier: 1,
                    alt_targets: Vec::new(),
                    target_roll_class: None,
                    price,
                    is_abyss_mark: true,
                    max_quality_bonus: 0,
                });
            }
        }
    }

    BasePoolBundle {
        solver_families,
        essences,
        split_families,
        roll_thresholds,
    }
}

fn is_alloy_tier(t: &WandModTierDto) -> bool {
    t.essence_name_en
        .as_deref()
        .is_some_and(|name| name.to_ascii_lowercase().contains("alloy"))
        || t.mod_id.to_ascii_lowercase().contains("alloy")
}

fn tier_has_allowed_essence_or_alloy_source(
    t: &WandModTierDto,
    allow_essences: bool,
    allow_alloys: bool,
) -> bool {
    if !(t.is_essence_only || t.essence_name_en.is_some()) {
        return false;
    }
    if is_alloy_tier(t) {
        allow_alloys
    } else {
        allow_essences
    }
}

fn family_stat_ids(fam: &WandModFamilyDto, min_tier: u8, max_tier: u8) -> Vec<&str> {
    let rep_tier = fam
        .tiers
        .iter()
        .find(|t| t.tier >= min_tier && t.tier <= max_tier && !t.stats.is_empty())
        .or_else(|| fam.tiers.iter().find(|t| !t.stats.is_empty()));
    let mut ids: Vec<&str> = Vec::new();
    if let Some(t) = rep_tier {
        for s in &t.stats {
            let sid = s.stat_id.trim();
            if !sid.is_empty() && !ids.contains(&sid) {
                ids.push(sid);
            }
        }
    }
    if ids.is_empty() {
        for sid in fam.primary_stat_id.split('+').map(str::trim) {
            if !sid.is_empty() && !ids.contains(&sid) {
                ids.push(sid);
            }
        }
    }
    ids
}

fn stat_bounds_for_range(
    fam: &WandModFamilyDto,
    min_tier: u8,
    max_tier: u8,
    stat_idx_or_id: Result<usize, &str>,
) -> Vec<(i32, i32)> {
    fam.tiers
        .iter()
        .filter(|t| t.tier >= min_tier && t.tier <= max_tier)
        .filter_map(|t| match stat_idx_or_id {
            Ok(idx) => t.stats.get(idx),
            Err(sid) => t.stats.iter().find(|s| s.stat_id.trim() == sid),
        })
        .map(|s| (s.min.min(s.max), s.min.max(s.max)))
        .collect()
}

fn is_negative_bound_series(bounds: &[(i32, i32)]) -> bool {
    !bounds.is_empty() && bounds.iter().all(|&(lo, hi)| lo < 0 && hi <= 0)
}

#[allow(clippy::too_many_lines)]
fn find_essence_equivalents_for_req(
    r: &SolveModReqInput,
    dto: &WandCatalogDto,
    allow_essences: bool,
    allow_alloys: bool,
) -> Vec<SolveModReqInput> {
    const ABYSS_MARK_STAT: &str = "essence_abyss_guaranteed_pick";
    if !r.allow_essence_equivalents || (!allow_essences && !allow_alloys) {
        return Vec::new();
    }
    let Some(target_fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
        return Vec::new();
    };
    let min_t = r.min_tier.max(1);
    let max_t = r.max_tier.max(min_t);
    let target_stat_ids = family_stat_ids(target_fam, min_t, max_t);
    if target_stat_ids.is_empty() || target_stat_ids.contains(&ABYSS_MARK_STAT) {
        return Vec::new();
    }

    let primary_bounds = stat_bounds_for_range(target_fam, min_t, max_t, Ok(0));
    let primary_is_neg = is_negative_bound_series(&primary_bounds);
    let primary_limit: Option<i32> = r.min_roll_value.or_else(|| {
        if primary_is_neg {
            // More negative reduction is stronger (e.g. -25..-23 > -7..-5); worst acceptable is max(hi).
            primary_bounds.iter().map(|&(_, hi)| hi).max()
        } else {
            primary_bounds.iter().map(|&(lo, _)| lo).min()
        }
    });

    let secondary_limits: Vec<(bool, Option<i32>)> = target_stat_ids[1..]
        .iter()
        .map(|&sid| {
            let b = stat_bounds_for_range(target_fam, min_t, max_t, Err(sid));
            let is_neg = is_negative_bound_series(&b);
            let lim = if is_neg {
                b.iter().map(|&(_, hi)| hi).max()
            } else {
                b.iter().map(|&(lo, _)| lo).min()
            };
            (is_neg, lim)
        })
        .collect();

    let mut out = Vec::new();
    for cand in &dto.families {
        if cand.slot != target_fam.slot || cand.mod_group == target_fam.mod_group {
            continue;
        }
        if cand
            .primary_stat_id
            .split('+')
            .any(|s| s.trim() == ABYSS_MARK_STAT)
        {
            continue;
        }

        let mut qualifying: Vec<(u8, bool)> = Vec::new();
        for ct in &cand.tiers {
            if !tier_has_allowed_essence_or_alloy_source(ct, allow_essences, allow_alloys) {
                continue;
            }
            if ct.stats.iter().any(|s| s.stat_id.trim() == ABYSS_MARK_STAT) {
                continue;
            }
            if ct.stats.is_empty() {
                let fallback_ids: Vec<&str> = cand
                    .primary_stat_id
                    .split('+')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let exact_match = !fallback_ids.is_empty()
                    && target_stat_ids
                        .iter()
                        .all(|tid| fallback_ids.iter().any(|cid| cid == tid));
                if exact_match && r.min_roll_value.is_none() && primary_limit.is_none() {
                    qualifying.push((ct.tier.max(1), true));
                }
                continue;
            }
            let Some((primary_idx, primary_stat)) = ct
                .stats
                .iter()
                .enumerate()
                .find(|(_, s)| s.stat_id.trim() == target_stat_ids[0])
            else {
                continue;
            };
            let cand_lo = primary_stat.min.min(primary_stat.max);
            let cand_hi = primary_stat.min.max(primary_stat.max);
            if let Some(v) = r.min_roll_value {
                if primary_is_neg {
                    if primary_idx == 0 {
                        if cand_lo > v {
                            continue;
                        }
                    } else if cand_hi > v {
                        continue;
                    }
                } else if primary_idx == 0 {
                    if cand_hi < v {
                        continue;
                    }
                } else if cand_lo < v {
                    continue;
                }
            } else if let Some(limit) = primary_limit {
                if primary_is_neg {
                    if cand_lo > limit {
                        continue;
                    }
                } else if cand_hi < limit {
                    continue;
                }
            }
            let secondary_ok = target_stat_ids[1..].iter().enumerate().all(|(k, &sid)| {
                let Some(st) = ct.stats.iter().find(|s| s.stat_id.trim() == sid) else {
                    return false;
                };
                let (sec_neg, sec_limit) = secondary_limits[k];
                sec_limit.is_none_or(|lim| {
                    if sec_neg {
                        st.min.min(st.max) <= lim
                    } else {
                        st.min.max(st.max) >= lim
                    }
                })
            });
            if !secondary_ok {
                continue;
            }
            qualifying.push((ct.tier.max(1), primary_idx == 0));
        }

        if qualifying.is_empty() {
            continue;
        }
        qualifying.sort_unstable_by_key(|&(t, _)| t);
        qualifying.dedup_by_key(|(t, _)| *t);

        let mut run: Option<(u8, u8, bool)> = None;
        for (tier, is_primary) in qualifying {
            match run {
                Some((lo, hi, p)) if tier == hi.saturating_add(1) && is_primary == p => {
                    run = Some((lo, tier, p));
                }
                Some((lo, hi, p)) => {
                    out.push(SolveModReqInput {
                        mod_group: cand.mod_group,
                        min_tier: lo,
                        max_tier: hi,
                        min_roll_value: if p { r.min_roll_value } else { None },
                        allow_essence_equivalents: false,
                    });
                    run = Some((tier, tier, is_primary));
                }
                None => {
                    run = Some((tier, tier, is_primary));
                }
            }
        }
        if let Some((lo, hi, p)) = run {
            out.push(SolveModReqInput {
                mod_group: cand.mod_group,
                min_tier: lo,
                max_tier: hi,
                min_roll_value: if p { r.min_roll_value } else { None },
                allow_essence_equivalents: false,
            });
        }
    }
    out
}

fn excl_groups_for_mod_group(dto: &WandCatalogDto, mod_group: u16) -> Vec<u16> {
    dto.families
        .iter()
        .find(|f| f.mod_group == mod_group)
        .map_or_else(|| vec![mod_group], exclusion_groups_of)
}

fn exclusion_groups_overlap(a: &[u16], b: &[u16]) -> bool {
    a.iter().any(|eg| b.contains(eg))
}

/// Expands per-target `allow_essence_equivalents` flags into equivalent Essence/Alloy family
/// alternatives inside `K-of-N` groups (moving expanded `required` items into new `K=1` groups
/// and appending equivalents into existing groups), deduplicated by requirement range.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn expand_essence_equivalent_reqs(
    required: &[SolveModReqInput],
    groups: &[SolveGroupReqInput],
    dto: &WandCatalogDto,
    allow_essences: bool,
    allow_alloys: bool,
) -> (Vec<SolveModReqInput>, Vec<SolveGroupReqInput>) {
    let mut out_required = Vec::with_capacity(required.len());
    let mut out_groups = Vec::with_capacity(groups.len());

    for g in groups {
        let orig_mgs: HashSet<u16> = g.requirements.iter().map(|r| r.mod_group).collect();
        let mut seen_reqs: HashSet<(u16, u8, u8, Option<i32>)> = g
            .requirements
            .iter()
            .map(|r| (r.mod_group, r.min_tier, r.max_tier, r.min_roll_value))
            .collect();
        let mut reqs = Vec::with_capacity(g.requirements.len());
        let is_multi_k = g.required_count >= 2;
        for r in &g.requirements {
            let mut base = r.clone();
            base.allow_essence_equivalents = false;
            reqs.push(base);
            if r.allow_essence_equivalents {
                let mut clique_excls: Vec<Vec<u16>> = if is_multi_k {
                    vec![excl_groups_for_mod_group(dto, r.mod_group)]
                } else {
                    Vec::new()
                };
                for eq in find_essence_equivalents_for_req(r, dto, allow_essences, allow_alloys) {
                    if orig_mgs.contains(&eq.mod_group) {
                        continue;
                    }
                    if is_multi_k {
                        let cand_excl = excl_groups_for_mod_group(dto, eq.mod_group);
                        if !clique_excls
                            .iter()
                            .all(|ex| exclusion_groups_overlap(ex, &cand_excl))
                        {
                            continue;
                        }
                        if seen_reqs.insert((
                            eq.mod_group,
                            eq.min_tier,
                            eq.max_tier,
                            eq.min_roll_value,
                        )) {
                            clique_excls.push(cand_excl);
                            reqs.push(eq);
                        }
                    } else if seen_reqs.insert((
                        eq.mod_group,
                        eq.min_tier,
                        eq.max_tier,
                        eq.min_roll_value,
                    )) {
                        reqs.push(eq);
                    }
                }
            }
        }
        out_groups.push(SolveGroupReqInput {
            required_count: g.required_count,
            requirements: reqs,
        });
    }

    // Merge duplicate `mod_group` entries in `required` BEFORE expansion so intersecting ranges
    // and merged flags are respected; keep contradictory duplicates (`lo > hi`) unexpanded in
    // `out_required` so goal validation rejects them directly.
    let mut merged_req: Vec<SolveModReqInput> = Vec::with_capacity(required.len());
    let mut contradictory_mgs: HashSet<u16> = HashSet::new();
    for r in required {
        if contradictory_mgs.contains(&r.mod_group) {
            continue;
        }
        let min_t = r.min_tier.max(1);
        let max_t = r.max_tier.max(min_t);
        if let Some(existing) = merged_req.iter_mut().find(|m| m.mod_group == r.mod_group) {
            let lo = existing.min_tier.max(min_t);
            let hi = existing.max_tier.min(max_t);
            if lo > hi {
                contradictory_mgs.insert(r.mod_group);
                continue;
            }
            existing.min_tier = lo;
            existing.max_tier = hi;
            existing.min_roll_value = match (existing.min_roll_value, r.min_roll_value) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            existing.allow_essence_equivalents |= r.allow_essence_equivalents;
        } else {
            merged_req.push(SolveModReqInput {
                mod_group: r.mod_group,
                min_tier: min_t,
                max_tier: max_t,
                min_roll_value: r.min_roll_value,
                allow_essence_equivalents: r.allow_essence_equivalents,
            });
        }
    }

    for r in required {
        if contradictory_mgs.contains(&r.mod_group) {
            let mut raw = r.clone();
            raw.allow_essence_equivalents = false;
            out_required.push(raw);
        }
    }

    for r in merged_req {
        if contradictory_mgs.contains(&r.mod_group) {
            continue;
        }
        let mut base = r.clone();
        base.allow_essence_equivalents = false;
        if r.allow_essence_equivalents {
            let equivs = find_essence_equivalents_for_req(&r, dto, allow_essences, allow_alloys);
            if !equivs.is_empty() {
                let mut seen: HashSet<(u16, u8, u8, Option<i32>)> =
                    HashSet::with_capacity(equivs.len() + 1);
                seen.insert((
                    base.mod_group,
                    base.min_tier,
                    base.max_tier,
                    base.min_roll_value,
                ));
                let mut reqs = Vec::with_capacity(equivs.len() + 1);
                reqs.push(base);
                for eq in equivs {
                    if seen.insert((eq.mod_group, eq.min_tier, eq.max_tier, eq.min_roll_value)) {
                        reqs.push(eq);
                    }
                }
                out_groups.push(SolveGroupReqInput {
                    required_count: 1,
                    requirements: reqs,
                });
                continue;
            }
        }
        out_required.push(base);
    }

    (out_required, out_groups)
}

pub(crate) fn expand_solve_request_equivalents<'a>(
    req: &'a SolveRequest,
    dto: &WandCatalogDto,
) -> Cow<'a, SolveRequest> {
    let needs_expand = req.required.iter().any(|r| r.allow_essence_equivalents)
        || req
            .groups
            .iter()
            .any(|g| g.requirements.iter().any(|r| r.allow_essence_equivalents));
    if !needs_expand {
        return Cow::Borrowed(req);
    }
    let (required, groups) = expand_essence_equivalent_reqs(
        &req.required,
        &req.groups,
        dto,
        req.allow_essences,
        req.allow_alloys,
    );
    let mut expanded = req.clone();
    expanded.required = required;
    expanded.groups = groups;
    Cow::Owned(expanded)
}

/// Builds a solver-ready [`CraftPool`] and [`CraftSolveConfig`] for one specific base ID at an
/// optional explicit `ilvl_override` (ignored when `req.current_item` carries an explicit `ilvl`).
///
/// # Errors
/// Returns [`AppError::BadRequest`] or [`AppError::Unreachable`] if goal conditions, base
/// selection, or budget are invalid or jointly infeasible.
#[allow(clippy::too_many_lines)]
pub fn build_solve_inputs_for_base_at_ilvl(
    req: &SolveRequest,
    selected_base_id: u16,
    ilvl_override: Option<u8>,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    dto: &WandCatalogDto,
) -> Result<(CraftPool, CraftSolveConfig), AppError> {
    if req.required.is_empty() && req.groups.is_empty() {
        return Err(AppError::BadRequest(
            "select at least one required mod or K-of-N group".to_owned(),
        ));
    }
    if let Some(b) = req.budget
        && (!b.is_finite() || b <= 0.0)
    {
        return Err(AppError::BadRequest(
            "budget must be positive and finite".to_owned(),
        ));
    }
    if let Some(wbp) = req.white_base_price_ex
        && (!wbp.is_finite() || wbp < 0.0)
    {
        return Err(AppError::BadRequest(
            "white_base_price_ex must be finite and non-negative".to_owned(),
        ));
    }
    validate_raw_goal_limits(req)?;
    let raw_req = req;
    let expanded_req = expand_solve_request_equivalents(req, dto);
    let req = expanded_req.as_ref();
    let _ = validate_global_required_structure_expanded(req, dto)?;

    // In Continue Craft mode (`current_item`), ALWAYS lock ilvl to the pasted item's actual ilvl.
    let effective_ilvl = req
        .current_item
        .as_ref()
        .and_then(|c| c.ilvl)
        .or(ilvl_override)
        .unwrap_or(req.ilvl)
        .clamp(1, 100);

    let class_spec = find_item_class_spec(&dto.item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    let selected_base_dto = dto.bases.iter().find(|b| b.base_id == selected_base_id);
    let selected_base_tags: Vec<String> = selected_base_dto.map_or_else(
        || vec![class_spec.primary_base_tag.to_owned(), "default".to_owned()],
        |b| b.tags.clone(),
    );
    let selected_base_name_en =
        selected_base_dto.map_or_else(|| class_spec.name_en.to_owned(), |b| b.name_en.clone());
    let selected_base_name_ru =
        selected_base_dto.map_or_else(|| class_spec.name_ru.to_owned(), |b| b.name_ru.clone());
    let has_rerollable_implicit =
        selected_base_dto.is_some_and(|b| base_has_rerollable_implicit(&b.implicit_mods_en));

    let mod_by_id: HashMap<&str, &ModRecord> =
        catalog.mods.iter().map(|m| (m.id.as_str(), m)).collect();

    let BasePoolBundle {
        solver_families,
        essences,
        split_families,
        roll_thresholds,
    } = build_base_families_and_essences(
        req,
        class_spec,
        &selected_base_tags,
        catalog,
        weights,
        prices,
        dto,
        &mod_by_id,
    );

    // Build GoalSpec first so every `FinishedItem` offer (whether from Trade2 or client input)
    // is verified strictly against `goal.is_satisfied(...)` before entering the solver or
    // bypassing craft-from-scratch feasibility checks.
    let to_mod_req = |r: &SolveModReqInput| -> ModRequirement {
        let min_rc = if split_families.contains(&r.mod_group) {
            min_roll_class_for_threshold(
                r.min_roll_value,
                roll_thresholds.get(&r.mod_group).map(Vec::as_slice),
            )
        } else {
            0
        };
        ModRequirement {
            mod_group: r.mod_group,
            min_tier: r.min_tier.max(1),
            max_tier: r.max_tier.max(r.min_tier.max(1)),
            min_roll_class: min_rc,
            max_roll_class: u8::MAX,
        }
    };

    let goal = GoalSpec {
        required: req.required.iter().map(to_mod_req).collect(),
        groups: req
            .groups
            .iter()
            .filter(|g| !g.requirements.is_empty())
            .map(|g| AffixGroupReq {
                required_count: g.required_count.max(1),
                requirements: g.requirements.iter().map(to_mod_req).collect(),
            })
            .collect(),
        allowed_bases: vec![selected_base_id],
    };

    let mut verified_entry_offer: Vec<bool> = Vec::with_capacity(req.entry_offers.len());
    let mut has_verified_finished_offer = false;
    for o in &req.entry_offers {
        if o.id.trim().eq_ignore_ascii_case("white_base") {
            return Err(AppError::BadRequest(
                "entry_offers id `white_base` is reserved for the built-in clean white base"
                    .to_owned(),
            ));
        }
        let base_ok = o.base_name.as_deref().map(str::trim).is_none_or(|bn| {
            bn.is_empty()
                || bn.eq_ignore_ascii_case(&selected_base_name_en)
                || bn.eq_ignore_ascii_case(&selected_base_name_ru)
        });
        if o.kind == EntryBaseKind::FinishedItem {
            let ok = base_ok && verify_finished_offer_against_goal(o, &goal, dto, &roll_thresholds);
            if ok {
                has_verified_finished_offer = true;
            }
            verified_entry_offer.push(ok);
        } else {
            verified_entry_offer.push(base_ok);
        }
    }

    // Encode optional current item (`Ctrl+C`) into `ItemKey` + `AffixDef` table BEFORE goal
    // feasibility checks so invalid `rolled_value` / unknown affixes / exclusion conflicts are
    // always rejected with `400 Bad Request` before `already_on_item` can run.
    let (current_item, current_item_affixes) = if let Some(ref cur) = req.current_item {
        encode_current_item(
            cur,
            class_spec.id,
            class_spec.name_ru,
            Some(dto),
            &solver_families,
            &roll_thresholds,
            req.rule_profile,
            req.allow_fracturing,
        )?
    } else {
        (None, Vec::new())
    };

    // Joint feasibility validation: required mods + K-of-N groups must jointly fit (<=3P, <=3S,
    // disjoint exclusion_groups) and be rollable on this base at `effective_ilvl`, unless a
    // verified `FinishedItem` entry offer genuinely satisfies `goal` directly.
    if req.keep_base || !has_verified_finished_offer {
        validate_joint_goal_on_base(
            req,
            effective_ilvl,
            &selected_base_name_ru,
            &selected_base_tags,
            dto,
            &solver_families,
            &essences,
            &mod_by_id,
            weights,
        )?;
    }

    let price_table = market_to_price_table_for_class(prices, class_spec.id);
    let div_rate = price_table.divine_to_exalted.max(1.0);
    let white_base_price_ex = req
        .white_base_price_ex
        .unwrap_or_else(|| scaled_default_white_base_price_ex(effective_ilvl, div_rate));

    // When `keep_base == true`:
    // - If `current_item.is_some()`: pass NO `white_base` and NO repeatable market offers.
    // - If `current_item.is_none()`: emit a SINGLE non-repeatable (`repeatable: false`) entry offer
    //   for the chosen base so the user buys one base and never resets to market.
    let mut entry_bases = if req.keep_base {
        if current_item.is_some() {
            Vec::new()
        } else {
            vec![EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: format!("Normal {selected_base_name_en} (ilvl {effective_ilvl})"),
                name_ru: format!("Обычный {selected_base_name_ru} (ilvl {effective_ilvl})"),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: Vec::new(),
                price: white_base_price_ex.max(0.0),
                repeatable: false,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }]
        }
    } else {
        build_default_entry_offers(
            &selected_base_name_en,
            &selected_base_name_ru,
            effective_ilvl,
            dto,
            &solver_families,
            raw_req,
            &split_families,
            &roll_thresholds,
            white_base_price_ex,
        )
    };
    if !req.keep_base {
        for (offer_idx, o) in req.entry_offers.iter().enumerate() {
            if !verified_entry_offer[offer_idx] {
                continue;
            }
            if let Some(ref bn) = o.base_name
                && !bn.trim().is_empty()
                && !bn.trim().eq_ignore_ascii_case(&selected_base_name_en)
                && !bn.trim().eq_ignore_ascii_case(&selected_base_name_ru)
            {
                continue;
            }
            if let Some(lot_ilvl) = o.ilvl
                && o.kind != EntryBaseKind::FinishedItem
                && lot_ilvl < effective_ilvl
            {
                continue;
            }
            let affixes: Vec<StartingAffixSpec> = o
                .affixes
                .iter()
                .map(|a| {
                    let rc = if split_families.contains(&a.mod_group)
                        && let (Some(rolled), Some(ts)) =
                            (a.rolled_value, roll_thresholds.get(&a.mod_group))
                    {
                        roll_class_for_value(rolled, ts)
                    } else {
                        0
                    };
                    StartingAffixSpec {
                        mod_group: a.mod_group,
                        tier: a.tier,
                        roll_class: rc,
                        provenance: a.provenance,
                        is_crafted: a.is_crafted || a.provenance == Provenance::Essence,
                    }
                })
                .collect();
            if o.corrupted || o.mirrored {
                continue;
            }
            let offer_supports_astrid = item_class_supports_astrid(class_spec.id);
            let offer_socket_state = if o.astrid_socketed && offer_supports_astrid {
                AugmentSocketState::AstridSocketed
            } else if !offer_supports_astrid {
                AugmentSocketState::CanAddSocket
            } else if o.has_open_augment_socket {
                AugmentSocketState::UsableSocket
            } else if o.can_add_augment_socket {
                AugmentSocketState::CanAddSocket
            } else {
                AugmentSocketState::CannotSocket
            };
            entry_bases.push(EntryBaseOffer {
                id: o.id.clone(),
                name_en: o.name_en.clone(),
                name_ru: o.name_ru.clone(),
                kind: o.kind,
                rarity: o.rarity,
                affixes,
                price: o.price_ex.max(0.0),
                repeatable: o.repeatable,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: offer_socket_state,
            });
        }
    }

    let (any_goal_requires_sanctification, sanctify_targets) = build_sanctify_targets_for_request(
        req,
        effective_ilvl,
        dto,
        &solver_families,
        &essences,
        &roll_thresholds,
    );
    let effective_allow_sanctification =
        req.allow_sanctification || any_goal_requires_sanctification;

    let base_max_quality = selected_base_dto
        .map(|b| b.max_quality)
        .filter(|&q| q > 0)
        .unwrap_or(20);
    let (raw_start_quality, raw_start_catalyst) = if let Some(ref cur) = req.current_item {
        (cur.quality, cur.catalyst_type)
    } else {
        (req.starting_quality, req.starting_catalyst)
    };
    let starting_quality = if item_class_supports_quality(class_spec.id) {
        raw_start_quality
    } else {
        0
    };
    let starting_catalyst = if item_class_supports_catalysing(class_spec.id) && starting_quality > 0
    {
        raw_start_catalyst
    } else {
        None
    };

    let pool = CraftPool {
        item_ilvl: effective_ilvl,
        base_id: selected_base_id,
        families: solver_families,
        essences,
        prices: price_table,
        current_item,
        current_item_affixes,
        entry_bases,
        goal,
        greater_magic_min_ilvl: 44,
        perfect_magic_min_ilvl: 70,
        greater_exalt_min_ilvl: 35,
        perfect_exalt_min_ilvl: 50,
        allow_homogenising: req.allow_homogenising,
        allow_whittling: req.allow_whittling,
        allow_fracturing: req.allow_fracturing,
        allow_desecration: req.allow_desecration,
        rule_profile: req.rule_profile,
        allow_hinekora_lock: req.allow_hinekora_lock,
        has_rerollable_implicit,
        allow_astrids_creativity: req.allow_astrids_creativity
            && item_class_supports_astrid(class_spec.id),
        allow_putrefaction: req.allow_putrefaction,
        allow_sanctification: effective_allow_sanctification,
        allow_vaal: req.allow_vaal,
        sanctify_targets,
        keep_base: req.keep_base,
        allow_catalysing: req.allow_catalysing && item_class_supports_catalysing(class_spec.id),
        catalyst_weight_mult: 5.0,
        base_max_quality,
        starting_quality,
        starting_catalyst,
        allow_legacy_omens: req.allow_legacy_omens,
        allow_lich_omens: item_class_supports_lich_omens(class_spec.id),
    };

    let budget_ex = match req.budget {
        Some(b) => {
            if req.budget_unit.eq_ignore_ascii_case("ex") {
                b
            } else {
                b * div_rate
            }
        }
        None => 0.0,
    };
    if !req.salvage_good_miss_ex.is_finite() || req.salvage_good_miss_ex < 0.0 {
        return Err(AppError::BadRequest(
            "salvage_good_miss_ex must be finite and non-negative".to_owned(),
        ));
    }
    let clamped_max_states = req.max_states.clamp(256, 256_000);
    let max_build_ms = build_ms_for_max_states(clamped_max_states);
    let max_outcomes = if clamped_max_states <= 48_000 {
        12_000_000
    } else if clamped_max_states <= 96_000 {
        18_000_000
    } else {
        32_000_000
    };
    let mut config = CraftSolveConfig {
        budget: budget_ex,
        budget_buckets: 80,
        trade_time_penalty: req.trade_time_penalty.max(0.0),
        max_states: clamped_max_states,
        max_outcomes,
        max_build_ms,
        adaptive_mc: req.mc_rollouts == 0,
        mc_rollouts: if req.mc_rollouts == 0 {
            default_mc_rollouts()
        } else {
            req.mc_rollouts.clamp(500, 30_000)
        },
        mc_seed: 0x5EED_CAFE_1234_5678,
        sensitivity_pct: req.sensitivity_pct.clamp(0.0, 0.50),
        salvage_good_miss_ex: req.salvage_good_miss_ex.max(0.0),
        use_neural_guide: req.use_neural_guide,
        safety_mode: req.safety_mode,
        allow_forgemark_whittling: req.allow_forgemark_whittling,
        // The UI requests a larger graph only on explicit refinement (AUTO_SEARCH_STATES).
        recovery: if req.max_states > 32_000 {
            poe2_solver::RecoveryMode::Refine
        } else {
            poe2_solver::RecoveryMode::Automatic
        },
        ..CraftSolveConfig::default()
    };
    // The default memory guard binds first at the 256k tier (~20.6M outcomes): report it honestly.
    config.max_outcomes = config.max_outcomes.min(config.memory_outcome_capacity());

    Ok((pool, config))
}

fn is_affix_on_item_rerollable(
    req: &SolveRequest,
    mod_group: u16,
    dto_tier: &WandModTierDto,
) -> bool {
    req.current_item.as_ref().is_some_and(|cur| {
        !cur.corrupted
            && !cur.mirrored
            && cur.affixes.iter().any(|a| {
                a.special == AffixSpecial::None
                    && a.mod_group == mod_group
                    && a.tier == dto_tier.tier
                    && a.provenance != Provenance::Fractured
                    && !(req.rule_profile == RuleProfile::Patch10 && dto_tier.is_breach())
            })
    })
}

type SanctifyTargetKey = (u16, Option<u8>, Option<(u8, i32, i32)>, Option<u8>);

#[allow(clippy::too_many_lines)]
fn build_sanctify_targets_for_request(
    req: &SolveRequest,
    effective_ilvl: u8,
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    roll_thresholds: &HashMap<u16, Vec<i32>>,
) -> (bool, Vec<SanctifyTargetSpec>) {
    let mut any_goal_requires_sanctification = false;
    let all_reqs: Vec<&SolveModReqInput> = req
        .required
        .iter()
        .chain(req.groups.iter().flat_map(|g| g.requirements.iter()))
        .collect();

    for r in &all_reqs {
        let Some(target_min) = r.min_roll_value else {
            continue;
        };
        let Some(dto_fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
            continue;
        };
        let Some(solver_fam) = solver_families.iter().find(|f| f.mod_group == r.mod_group) else {
            continue;
        };
        let min_t = r.min_tier.max(1);
        let max_t = r.max_tier.max(min_t);
        let mut best_allowed_max: Option<i32> = None;
        for dto_tier in dto_fam
            .tiers
            .iter()
            .filter(|t| t.tier >= min_t && t.tier <= max_t)
        {
            let Some(stat) = dto_tier.stats.first() else {
                continue;
            };
            let has_essence_source = essences.iter().any(|e| {
                (e.target_mod_group == r.mod_group && e.target_tier == dto_tier.tier)
                    || e.alt_targets
                        .iter()
                        .any(|&(mg, tier)| mg == r.mod_group && tier == dto_tier.tier)
            });
            let hi = stat.min.max(stat.max);
            let eligible = has_essence_source
                || is_affix_on_item_rerollable(req, r.mod_group, dto_tier)
                || solver_fam
                    .tiers
                    .iter()
                    .find(|t| t.tier == dto_tier.tier)
                    .is_some_and(|st| {
                        (st.ilvl_req <= effective_ilvl
                            && (st.weight > 0.0
                                || (req.allow_desecration && st.desecration_weight > 0.0)))
                            || (target_min <= hi
                                && can_upgrade_tier(req, dto, effective_ilvl, solver_fam, st))
                    });
            if eligible {
                best_allowed_max = Some(best_allowed_max.map_or(hi, |cur| cur.max(hi)));
            }
        }
        if let Some(best_max) = best_allowed_max
            && target_min > best_max
            && target_min <= sanctify_max_roll(best_max)
        {
            any_goal_requires_sanctification = true;
        }
    }

    if !req.allow_sanctification && !any_goal_requires_sanctification {
        return (false, Vec::new());
    }

    // Deduplicate by `(mod_group, tier, roll_class_range, req_min_roll_class)` so distinct
    // `required` vs optional `K-of-N` thresholds on the same `mod_group` stay strictly separate
    // (an optional group threshold must NEVER tighten a required threshold!).
    let mut specs_map: BTreeMap<SanctifyTargetKey, (i32, i32, i32)> = BTreeMap::new();
    let mut insert_spec = |mg: u16,
                           tier: u8,
                           rc_range: Option<(u8, i32, i32)>,
                           req_min_rc: Option<u8>,
                           lo: i32,
                           hi: i32,
                           target: i32| {
        specs_map
            .entry((mg, Some(tier), rc_range, req_min_rc))
            .or_insert((lo, hi, target));
    };

    for r in all_reqs {
        let Some(target_min) = r.min_roll_value else {
            continue;
        };
        let Some(dto_fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
            continue;
        };
        let min_t = r.min_tier.max(1);
        let max_t = r.max_tier.max(min_t);
        let thresholds = roll_thresholds.get(&r.mod_group).map(Vec::as_slice);
        let req_min_rc = {
            let rc = min_roll_class_for_threshold(r.min_roll_value, thresholds);
            (rc > 0).then_some(rc)
        };

        for dto_tier in dto_fam
            .tiers
            .iter()
            .filter(|t| t.tier >= min_t && t.tier <= max_t)
        {
            let Some(stat) = dto_tier.stats.first() else {
                continue;
            };
            let tier_min = stat.min.min(stat.max);
            let tier_max = stat.min.max(stat.max);
            if target_min > sanctify_max_roll(tier_max)
                || sanctify_hit_probability(tier_min, tier_max, target_min, None) <= 0.0
            {
                continue;
            }
            if let Some(ts) = thresholds
                && !ts.is_empty()
            {
                for idx in 0..=ts.len() {
                    let b_lo = if idx == 0 {
                        tier_min
                    } else {
                        tier_min.max(ts[idx - 1])
                    };
                    let b_hi = if idx == ts.len() {
                        tier_max
                    } else {
                        tier_max.min(ts[idx].saturating_sub(1))
                    };
                    if b_lo <= b_hi
                        && let Ok(rc) = u8::try_from(idx)
                    {
                        insert_spec(
                            r.mod_group,
                            dto_tier.tier,
                            Some((rc, b_lo, b_hi)),
                            req_min_rc,
                            tier_min,
                            tier_max,
                            target_min,
                        );
                    }
                }
            }
            insert_spec(
                r.mod_group,
                dto_tier.tier,
                None,
                req_min_rc,
                tier_min,
                tier_max,
                target_min,
            );
        }
    }

    let targets = specs_map
        .into_iter()
        .map(
            |(
                (mod_group, tier, roll_class_range, req_min_roll_class),
                (tier_roll_min, tier_roll_max, target_min_roll),
            )| {
                SanctifyTargetSpec {
                    mod_group,
                    tier,
                    tier_roll_min,
                    tier_roll_max,
                    target_min_roll,
                    target_max_roll: None,
                    roll_class_range,
                    req_min_roll_class,
                }
            },
        )
        .collect();

    (any_goal_requires_sanctification, targets)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn validate_single_mod_req_on_base<S: std::hash::BuildHasher>(
    r: &SolveModReqInput,
    req: &SolveRequest,
    effective_ilvl: u8,
    base_name_ru: &str,
    base_tags: &[String],
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    mod_by_id: &HashMap<&str, &ModRecord, S>,
    weights: &[WeightEntry],
) -> Result<(), AppError> {
    let Some(fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
        return Err(AppError::BadRequest(format!(
            "Запрошенный мод #{} не найден в текущем каталоге.",
            r.mod_group
        )));
    };
    let min_t = r.min_tier.max(1);
    let max_t = r.max_tier.max(min_t);

    // Already satisfied on `current_item` -> allowed even if base wouldn't roll it anew.
    // Match `encode_current_item` semantics: require explicit unscaled base `rolled_value >= min_v`
    // (never trust client-supplied `roll_class` when `rolled_value` is `None`, and never treat a
    // catalysed display roll as satisfying a base roll bound).
    let fam_tag_mask = solver_families
        .iter()
        .find(|f| f.mod_group == r.mod_group)
        .map_or_else(|| infer_stat_tag_mask(fam), |f| f.tag_mask);
    let already_on_item = req.current_item.as_ref().is_some_and(|cur| {
        cur.affixes.iter().any(|a| {
            a.mod_group == r.mod_group
                && a.tier >= min_t
                && a.tier <= max_t
                && r.min_roll_value.is_none_or(|min_v| {
                    a.rolled_value.is_some_and(|v| {
                        let raw_bounds = fam
                            .tiers
                            .iter()
                            .find(|t| t.tier == a.tier)
                            .and_then(|t| t.stats.first())
                            .map(|s| (s.min.min(s.max), s.min.max(s.max)));
                        let eff_fractured = a.provenance == Provenance::Fractured
                            || (req.rule_profile == RuleProfile::Patch10
                                && fam
                                    .tiers
                                    .iter()
                                    .find(|t| t.tier == a.tier)
                                    .is_some_and(WandModTierDto::is_breach));
                        let base_v = unscale_affix_roll_for_item(
                            v,
                            fam_tag_mask,
                            cur.corrupted && !eff_fractured,
                            cur.catalyst_type,
                            cur.quality,
                            raw_bounds,
                        );
                        base_v >= min_v
                    })
                })
        })
    });
    if already_on_item {
        return Ok(());
    }

    let Some(solver_fam) = solver_families.iter().find(|f| f.mod_group == r.mod_group) else {
        return Err(AppError::BadRequest(format!(
            "Мод «{}» недоступен в пуле решателя.",
            fam.label_ru
        )));
    };

    let mut any_rollable = false;
    let mut forbidden_tag: Option<String> = None;
    let mut min_needed_ilvl: Option<u8> = None;
    let mut max_possible_roll: Option<i32> = None;

    for dto_tier in fam
        .tiers
        .iter()
        .filter(|t| t.tier >= min_t && t.tier <= max_t)
    {
        if let Some(st) = dto_tier.stats.first() {
            max_possible_roll = Some(max_possible_roll.map_or(st.max, |cur| cur.max(st.max)));
        }
        let has_essence_source = essences.iter().any(|e| {
            (e.target_mod_group == fam.mod_group && e.target_tier == dto_tier.tier)
                || e.alt_targets
                    .iter()
                    .any(|&(mg, tier)| mg == fam.mod_group && tier == dto_tier.tier)
        });
        let on_item_rerollable = is_affix_on_item_rerollable(req, r.mod_group, dto_tier);
        let is_base_forbidden = if let Some(&raw_mod) = mod_by_id.get(dto_tier.mod_id.as_str())
            && let ResolvedWeight::Forbidden { matched_tag } =
                resolve_item_mod_weight(raw_mod, base_tags, weights)
        {
            forbidden_tag = Some(matched_tag);
            true
        } else {
            false
        };
        if is_base_forbidden && !has_essence_source && !on_item_rerollable {
            continue;
        }
        let Some(stier) = solver_fam.tiers.iter().find(|t| t.tier == dto_tier.tier) else {
            continue;
        };
        let has_source = has_essence_source
            || on_item_rerollable
            || (!is_base_forbidden
                && (stier.weight > 0.0
                    || (req.allow_desecration && stier.desecration_weight > 0.0)));
        if !has_source {
            continue;
        }
        let upgrade_only =
            !has_essence_source && !on_item_rerollable && stier.ilvl_req > effective_ilvl;
        if upgrade_only && !can_upgrade_tier(req, dto, effective_ilvl, solver_fam, stier) {
            min_needed_ilvl =
                Some(min_needed_ilvl.map_or(stier.ilvl_req, |cur| cur.min(stier.ilvl_req)));
            continue;
        }
        if let Some(min_v) = r.min_roll_value
            && dto_tier.stats.first().is_some_and(|s| {
                let hi = s.min.max(s.max);
                min_v > hi && (upgrade_only || min_v > sanctify_max_roll(hi))
            })
        {
            continue;
        }
        any_rollable = true;
        break;
    }

    if !any_rollable {
        if let Some(tag) = forbidden_tag {
            return Err(AppError::Unreachable(format!(
                "Мод «{}» запрещён на базе «{base_name_ru}» (тег {tag}). Выберите другую базу.",
                fam.label_ru
            )));
        }
        if let Some(need_ilvl) = min_needed_ilvl {
            return Err(AppError::Unreachable(format!(
                "Мод «{}» (T{min_t}–T{max_t}) требует ilvl ≥ {need_ilvl}, но выбран ilvl {effective_ilvl}.",
                fam.label_ru
            )));
        }
        if let (Some(min_v), Some(max_r)) = (r.min_roll_value, max_possible_roll)
            && min_v > max_r
        {
            let sanc_cap = sanctify_max_roll(max_r);
            return Err(AppError::Unreachable(format!(
                "Для мода «{}» (T{min_t}–T{max_t}) запрошен ролл ≥ {min_v}, но максимум этих тиров — {max_r} (с Освящением ×1.22 до {sanc_cap}).",
                fam.label_ru
            )));
        }
        return Err(AppError::Unreachable(format!(
            "Мод «{}» (T{min_t}–T{max_t}) не может выпасть на базе «{base_name_ru}» при текущих настройках.",
            fam.label_ru
        )));
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct AssignedSlot {
    mod_group: u16,
    exclusion_groups: Vec<u16>,
    min_tier: u8,
    max_tier: u8,
    min_roll_value: Option<i32>,
}

fn can_upgrade_tier(
    req: &SolveRequest,
    dto: &WandCatalogDto,
    ilvl: u8,
    family: &ModFamilySpec,
    tier: &ModTierSpec,
) -> bool {
    req.rule_profile == RuleProfile::Patch10
        && req.allow_fracturing
        && family.can_upgrade_to(tier, ilvl)
        && !(req.keep_base
            && req.current_item.as_ref().is_some_and(|item| {
                item.affixes.iter().any(|a| {
                    a.provenance == Provenance::Fractured
                        || dto
                            .families
                            .iter()
                            .find(|f| f.mod_group == a.mod_group)
                            .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
                            .is_some_and(WandModTierDto::is_breach)
                })
            }))
        && {
            let slug = craft_currency_slug_for_class(
                CraftCurrency::UpgradingForgemark,
                &dto.item_class_id,
            );
            dto.currencies
                .iter()
                .any(|c| c.id == slug && c.price_ex.is_finite() && c.price_ex > 0.0)
        }
}

fn exclusion_groups_of(fam: &WandModFamilyDto) -> Vec<u16> {
    if fam.exclusion_groups.is_empty() {
        vec![fam.mod_group]
    } else {
        fam.exclusion_groups.clone()
    }
}

#[allow(clippy::too_many_arguments)]
fn can_satisfy_groups_jointly<S: std::hash::BuildHasher>(
    group_idx: usize,
    active_groups: &[&SolveGroupReqInput],
    assigned: &mut Vec<AssignedSlot>,
    p_cnt: usize,
    s_cnt: usize,
    req: &SolveRequest,
    effective_ilvl: u8,
    base_name_ru: &str,
    base_tags: &[String],
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    mod_by_id: &HashMap<&str, &ModRecord, S>,
    weights: &[WeightEntry],
) -> bool {
    if group_idx >= active_groups.len() {
        return true;
    }
    let grp = active_groups[group_idx];
    let need = usize::from(grp.required_count);
    if need == 0 {
        return can_satisfy_groups_jointly(
            group_idx + 1,
            active_groups,
            assigned,
            p_cnt,
            s_cnt,
            req,
            effective_ilvl,
            base_name_ru,
            base_tags,
            dto,
            solver_families,
            essences,
            mod_by_id,
            weights,
        );
    }
    if need > grp.requirements.len() || need > 6 {
        return false;
    }
    let mut used_in_group: Vec<u16> = Vec::with_capacity(need);
    pick_k_from_group(
        group_idx,
        0,
        need,
        &mut used_in_group,
        active_groups,
        assigned,
        p_cnt,
        s_cnt,
        req,
        effective_ilvl,
        base_name_ru,
        base_tags,
        dto,
        solver_families,
        essences,
        mod_by_id,
        weights,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn pick_k_from_group<S: std::hash::BuildHasher>(
    group_idx: usize,
    req_start: usize,
    remaining_need: usize,
    used_in_group: &mut Vec<u16>,
    active_groups: &[&SolveGroupReqInput],
    assigned: &mut Vec<AssignedSlot>,
    p_cnt: usize,
    s_cnt: usize,
    req: &SolveRequest,
    effective_ilvl: u8,
    base_name_ru: &str,
    base_tags: &[String],
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    mod_by_id: &HashMap<&str, &ModRecord, S>,
    weights: &[WeightEntry],
) -> bool {
    if remaining_need == 0 {
        return can_satisfy_groups_jointly(
            group_idx + 1,
            active_groups,
            assigned,
            p_cnt,
            s_cnt,
            req,
            effective_ilvl,
            base_name_ru,
            base_tags,
            dto,
            solver_families,
            essences,
            mod_by_id,
            weights,
        );
    }
    let reqs = &active_groups[group_idx].requirements;
    if req_start + remaining_need > reqs.len() {
        return false;
    }

    let end_exclusive = reqs.len() - remaining_need + 1;
    for (idx, cand) in reqs.iter().enumerate().take(end_exclusive).skip(req_start) {
        // Distinct slots within one K-of-N group require distinct mod_groups on a valid PoE 2 item.
        if used_in_group.contains(&cand.mod_group) {
            continue;
        }
        let Some(fam) = dto.families.iter().find(|f| f.mod_group == cand.mod_group) else {
            continue;
        };
        if validate_single_mod_req_on_base(
            cand,
            req,
            effective_ilvl,
            base_name_ru,
            base_tags,
            dto,
            solver_families,
            essences,
            mod_by_id,
            weights,
        )
        .is_err()
        {
            continue;
        }

        // Case A: mod_group is already assigned on the item -> check tier/roll intersection.
        if let Some(pos) = assigned.iter().position(|a| a.mod_group == cand.mod_group) {
            let prev = assigned[pos].clone();
            let lo = prev.min_tier.max(cand.min_tier.max(1));
            let hi = prev.max_tier.min(cand.max_tier.max(cand.min_tier.max(1)));
            if lo > hi {
                continue;
            }
            let merged_roll = match (prev.min_roll_value, cand.min_roll_value) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            let merged_req = SolveModReqInput {
                mod_group: cand.mod_group,
                min_tier: lo,
                max_tier: hi,
                min_roll_value: merged_roll,
                allow_essence_equivalents: false,
            };
            if validate_single_mod_req_on_base(
                &merged_req,
                req,
                effective_ilvl,
                base_name_ru,
                base_tags,
                dto,
                solver_families,
                essences,
                mod_by_id,
                weights,
            )
            .is_err()
            {
                continue;
            }
            assigned[pos].min_tier = lo;
            assigned[pos].max_tier = hi;
            assigned[pos].min_roll_value = merged_roll;
            used_in_group.push(cand.mod_group);
            let ok = pick_k_from_group(
                group_idx,
                idx + 1,
                remaining_need - 1,
                used_in_group,
                active_groups,
                assigned,
                p_cnt,
                s_cnt,
                req,
                effective_ilvl,
                base_name_ru,
                base_tags,
                dto,
                solver_families,
                essences,
                mod_by_id,
                weights,
            );
            used_in_group.pop();
            assigned[pos] = prev;
            if ok {
                return true;
            }
            continue;
        }

        // Case B: allocate a new Prefix or Suffix slot, verifying <=3P, <=3S, disjoint exclusions.
        let (np, ns) = match fam.slot {
            AffixSlot::Prefix => (p_cnt + 1, s_cnt),
            AffixSlot::Suffix => (p_cnt, s_cnt + 1),
        };
        if np > 3 || ns > 3 {
            continue;
        }
        let excl = exclusion_groups_of(fam);
        let conflicts = assigned
            .iter()
            .any(|a| a.exclusion_groups.iter().any(|eg| excl.contains(eg)));
        if conflicts {
            continue;
        }
        assigned.push(AssignedSlot {
            mod_group: cand.mod_group,
            exclusion_groups: excl,
            min_tier: cand.min_tier.max(1),
            max_tier: cand.max_tier.max(cand.min_tier.max(1)),
            min_roll_value: cand.min_roll_value,
        });
        used_in_group.push(cand.mod_group);
        let ok = pick_k_from_group(
            group_idx,
            idx + 1,
            remaining_need - 1,
            used_in_group,
            active_groups,
            assigned,
            np,
            ns,
            req,
            effective_ilvl,
            base_name_ru,
            base_tags,
            dto,
            solver_families,
            essences,
            mod_by_id,
            weights,
        );
        used_in_group.pop();
        assigned.pop();
        if ok {
            return true;
        }
    }
    false
}

fn validate_raw_goal_limits(req: &SolveRequest) -> Result<(), AppError> {
    if req.required.len() > 12 {
        return Err(AppError::BadRequest(
            "too many required mod conditions (max 12)".to_owned(),
        ));
    }
    if req.groups.len() > 8 {
        return Err(AppError::BadRequest(
            "too many K-of-N groups (max 8)".to_owned(),
        ));
    }
    for g in &req.groups {
        if g.requirements.len() > 24 {
            return Err(AppError::BadRequest(
                "too many candidates in one K-of-N group (max 24)".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Validates base-independent structural invariants on `req.required` (`<= 3` Prefixes,
/// `<= 3` Suffixes, non-conflicting `exclusion_groups`, non-empty tier intersections) BEFORE
/// checking any specific base so users always get the root structural error immediately.
pub(crate) fn validate_global_required_structure(
    req: &SolveRequest,
    dto: &WandCatalogDto,
) -> Result<(Vec<AssignedSlot>, usize, usize), AppError> {
    validate_raw_goal_limits(req)?;
    let expanded_req = expand_solve_request_equivalents(req, dto);
    validate_global_required_structure_expanded(&expanded_req, dto)
}

fn validate_global_required_structure_expanded(
    req: &SolveRequest,
    dto: &WandCatalogDto,
) -> Result<(Vec<AssignedSlot>, usize, usize), AppError> {
    if req.required.len() > 12 {
        return Err(AppError::BadRequest(
            "too many required mod conditions (max 12)".to_owned(),
        ));
    }
    if req.groups.len() > 20 {
        return Err(AppError::BadRequest(
            "too many K-of-N groups (max 20)".to_owned(),
        ));
    }
    for g in &req.groups {
        if g.required_count == 0 && !g.requirements.is_empty() {
            return Err(AppError::BadRequest(
                "Группа «K из N» должна требовать хотя бы K >= 1 мод.".to_owned(),
            ));
        }
        if g.required_count > 0 && g.requirements.is_empty() {
            return Err(AppError::Unreachable(
                "Группа «K из N» требует K > 0, но список модов пуст.".to_owned(),
            ));
        }
    }
    let mut assigned: Vec<AssignedSlot> = Vec::with_capacity(6);
    let mut p_cnt = 0usize;
    let mut s_cnt = 0usize;

    for r in &req.required {
        let Some(fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
            return Err(AppError::BadRequest(format!(
                "Запрошенный мод #{} не найден в текущем каталоге.",
                r.mod_group
            )));
        };
        let min_t = r.min_tier.max(1);
        let max_t = r.max_tier.max(min_t);
        if let Some(existing) = assigned.iter_mut().find(|a| a.mod_group == r.mod_group) {
            let lo = existing.min_tier.max(min_t);
            let hi = existing.max_tier.min(max_t);
            if lo > hi {
                return Err(AppError::Unreachable(format!(
                    "Несовместимые требования по тирам для мода «{}».",
                    fam.label_ru
                )));
            }
            existing.min_tier = lo;
            existing.max_tier = hi;
            existing.min_roll_value = match (existing.min_roll_value, r.min_roll_value) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            continue;
        }
        let excl = exclusion_groups_of(fam);
        if let Some(conf) = assigned
            .iter()
            .find(|a| a.exclusion_groups.iter().any(|eg| excl.contains(eg)))
        {
            let other_name = dto
                .families
                .iter()
                .find(|f| f.mod_group == conf.mod_group)
                .map_or("другим модом", |f| f.label_ru.as_str());
            return Err(AppError::Unreachable(format!(
                "Взаимоисключающие моды: «{}» не может быть одновременно с «{other_name}».",
                fam.label_ru
            )));
        }
        match fam.slot {
            AffixSlot::Prefix => p_cnt += 1,
            AffixSlot::Suffix => s_cnt += 1,
        }
        if p_cnt > 3 {
            return Err(AppError::Unreachable(
                "Невозможно поместить больше 3 обязательных префиксов на один предмет.".to_owned(),
            ));
        }
        if s_cnt > 3 {
            return Err(AppError::Unreachable(
                "Невозможно поместить больше 3 обязательных суффиксов на один предмет.".to_owned(),
            ));
        }
        assigned.push(AssignedSlot {
            mod_group: r.mod_group,
            exclusion_groups: excl,
            min_tier: min_t,
            max_tier: max_t,
            min_roll_value: r.min_roll_value,
        });
    }
    Ok((assigned, p_cnt, s_cnt))
}

/// Exact Joint Feasibility Validator: verifies that all `required` mods AND all `K-of-N` `groups`
/// can jointly fit on a single item (`<= 3` Prefixes, `<= 3` Suffixes, non-conflicting
/// `exclusion_groups`, and every chosen mod rollable on this base at `effective_ilvl`).
///
/// # Errors
/// Returns [`AppError::BadRequest`] on unknown/excessive goal terms or [`AppError::Unreachable`]
/// when the combined requirements cannot jointly fit or roll on this base and `ilvl`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn validate_joint_goal_on_base<S: std::hash::BuildHasher>(
    req: &SolveRequest,
    effective_ilvl: u8,
    base_name_ru: &str,
    base_tags: &[String],
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    mod_by_id: &HashMap<&str, &ModRecord, S>,
    weights: &[WeightEntry],
) -> Result<(), AppError> {
    if let Some(ref cur) = req.current_item {
        validate_current_item_roll_bounds(cur, dto)?;
    }
    let expanded_req = expand_solve_request_equivalents(req, dto);
    let req = expanded_req.as_ref();
    let (mut assigned, p_cnt, s_cnt) = validate_global_required_structure_expanded(req, dto)?;

    for slot in &assigned {
        let merged_req = SolveModReqInput {
            mod_group: slot.mod_group,
            min_tier: slot.min_tier,
            max_tier: slot.max_tier,
            min_roll_value: slot.min_roll_value,
            allow_essence_equivalents: false,
        };
        validate_single_mod_req_on_base(
            &merged_req,
            req,
            effective_ilvl,
            base_name_ru,
            base_tags,
            dto,
            solver_families,
            essences,
            mod_by_id,
            weights,
        )?;
    }

    let active_groups: Vec<&SolveGroupReqInput> =
        req.groups.iter().filter(|g| g.required_count > 0).collect();
    if !active_groups.is_empty()
        && !can_satisfy_groups_jointly(
            0,
            &active_groups,
            &mut assigned,
            p_cnt,
            s_cnt,
            req,
            effective_ilvl,
            base_name_ru,
            base_tags,
            dto,
            solver_families,
            essences,
            mod_by_id,
            weights,
        )
    {
        return Err(AppError::Unreachable(format!(
            "Группы «K из N» невозможно совместить с обязательными модами на базе «{base_name_ru}» при ilvl {effective_ilvl} (лимит 3 префикса / 3 суффикса, взаимоисключения или недоступные тиры)."
        )));
    }

    Ok(())
}

fn roll_class_weights_for_thresholds(stat: &ModStatBound, thresholds: &[i32]) -> Vec<f64> {
    let min_v = i64::from(stat.min.min(stat.max));
    let max_v = i64::from(stat.min.max(stat.max));
    let mut weights = Vec::with_capacity(thresholds.len() + 1);
    for idx in 0..=thresholds.len() {
        let lo = if idx == 0 {
            min_v
        } else {
            min_v.max(i64::from(thresholds[idx - 1]))
        };
        let hi = if idx == thresholds.len() {
            max_v
        } else {
            max_v.min(i64::from(thresholds[idx]) - 1)
        };
        #[allow(clippy::cast_precision_loss)]
        let count = if lo <= hi { (hi - lo + 1) as f64 } else { 0.0 };
        weights.push(count);
    }
    weights
}

pub(crate) fn roll_class_for_value(rolled: i32, thresholds: &[i32]) -> u8 {
    let passed = thresholds.iter().take_while(|&&t| rolled >= t).count();
    u8::try_from(passed).unwrap_or(u8::MAX)
}

pub(crate) fn min_roll_class_for_threshold(min_val: Option<i32>, thresholds: Option<&[i32]>) -> u8 {
    let (Some(v), Some(ts)) = (min_val, thresholds) else {
        return 0;
    };
    ts.iter()
        .position(|&t| t == v)
        .and_then(|pos| u8::try_from(pos + 1).ok())
        .unwrap_or(0)
}

fn family_stat_max_cap(
    fam: &WandModFamilyDto,
    tier_num: u8,
    stat_idx: usize,
    stat_max: i32,
) -> Option<f64> {
    let fam_top_max = fam
        .tiers
        .iter()
        .filter_map(|t| t.stats.get(stat_idx))
        .map(|s| s.max)
        .max();
    if tier_num > 1 || fam_top_max.is_some_and(|top| stat_max < top) {
        Some(f64::from(stat_max))
    } else {
        None
    }
}

fn resolve_break_even_mod_filters(
    mg: u16,
    fractured: bool,
    dto: &WandCatalogDto,
    req: &SolveRequest,
) -> Option<(
    String,
    Option<f64>,
    Vec<poe2_market::TradeStatFilter>,
    ExpectedTradeAffixDto,
)> {
    let fam = dto.families.iter().find(|f| f.mod_group == mg)?;
    let matched_req = req
        .required
        .iter()
        .chain(req.groups.iter().flat_map(|g| g.requirements.iter()))
        .find(|r| r.mod_group == mg);
    let tier_num = matched_req.map_or(1, |r| r.min_tier.max(1));
    let tier_dto = fam.tiers.iter().find(|t| t.tier == tier_num);
    let tier_primary = tier_dto.and_then(|t| t.stats.first());
    let tier_min = tier_primary.map(|s| s.min);
    let roll_min_i32 = match (matched_req.and_then(|r| r.min_roll_value), tier_min) {
        (Some(req_min), Some(t_min)) => Some(req_min.max(t_min)),
        (Some(req_min), None) => Some(req_min),
        (None, Some(t_min)) => Some(t_min),
        (None, None) => None,
    };
    let effective_min = roll_min_i32.map(f64::from);
    let roll_max_i32 = tier_primary.map(|s| s.max);

    let stat_filters = if let Some(t) = tier_dto
        && t.stats.len() > 1
    {
        let comps: Vec<(&str, Option<f64>)> = t
            .stats
            .iter()
            .enumerate()
            .map(|(idx, s)| {
                let mv = if idx == 0 {
                    effective_min
                } else {
                    Some(f64::from(s.min))
                };
                (s.stat_id.as_str(), mv)
            })
            .collect();
        let mut filters = if fractured {
            poe2_market::map_fractured_mod_stats_to_trade_filters(&comps)?
        } else {
            poe2_market::map_explicit_mod_stats_to_trade_filters(&comps)?
        };
        for (idx, (flt, s)) in filters.iter_mut().zip(t.stats.iter()).enumerate() {
            flt.max = family_stat_max_cap(fam, tier_num, idx, s.max);
        }
        filters
    } else {
        let mut single = if fractured {
            poe2_market::map_fractured_mod_to_trade_stat(&fam.primary_stat_id, effective_min)?
        } else {
            poe2_market::map_explicit_mod_to_trade_stat(&fam.primary_stat_id, effective_min)?
        };
        if let Some(s) = tier_primary {
            single.max = family_stat_max_cap(fam, tier_num, 0, s.max);
        }
        vec![single]
    };

    if stat_filters.is_empty() {
        return None;
    }
    let expected = ExpectedTradeAffixDto {
        family_key: fam.family_key.clone(),
        slot: fam.slot,
        min_tier: tier_num,
        max_tier: tier_num,
        roll_min: roll_min_i32,
        roll_max: roll_max_i32,
        require_fractured: fractured,
        expected_provenance: Some(if fractured {
            Provenance::Fractured
        } else {
            Provenance::Normal
        }),
        expected_is_crafted: false,
    };
    Some((
        fam.primary_stat_id.clone(),
        effective_min,
        stat_filters,
        expected,
    ))
}

/// Builds the exact Trade2 filter matching each Break-Even offer produced by the solver.
///
/// For any partial/starter offer (`fractured_mod_*`, `magic_1mod_*`, `magic_2mod_*`, `rare_2mod_*`),
/// every required affix MUST map to verified Trade2 stat filters; if any affix cannot be mapped,
/// that offer is omitted instead of emitting a misleading filterless link with a break-even price cap.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn build_break_even_trade_filters(
    break_evens: &[poe2_solver::EntryBreakEven],
    best_base_name_en: &str,
    effective_ilvl: u8,
    div_rate: f64,
    dto: &WandCatalogDto,
    req: &SolveRequest,
) -> HashMap<String, BreakEvenTradeFilterDto> {
    let expanded_req = expand_solve_request_equivalents(req, dto);
    let req = expanded_req.as_ref();
    let safe_div = div_rate.max(1.0);
    let mut map = HashMap::with_capacity(break_evens.len());
    for be in break_evens {
        let max_price_divine = be
            .one_shot_max_price
            .filter(|v| v.is_finite() && *v > 0.0)
            .map(|ex| ex / safe_div);
        if be.offer_id == "white_base" {
            map.insert(
                be.offer_id.clone(),
                BreakEvenTradeFilterDto {
                    trade_category: Some(dto.trade_category.clone()),
                    base_name: Some(best_base_name_en.to_owned()),
                    rarity: Some("normal".to_owned()),
                    min_ilvl: effective_ilvl,
                    fractured_only: false,
                    fractured_mod: None,
                    fractured_min_value: None,
                    stat_filters: Vec::new(),
                    expected_affixes: Vec::new(),
                    require_uncorrupted: true,
                    max_explicit_mods: Some(0),
                    exact_rarity: Some("normal".to_owned()),
                    direct_trade_url_supported: true,
                    max_price_divine,
                },
            );
        } else if let Some(mg_str) = be.offer_id.strip_prefix("fractured_mod_")
            && let Ok(mg) = mg_str.parse::<u16>()
        {
            if let Some((primary_stat, effective_min, stat_filters, expected)) =
                resolve_break_even_mod_filters(mg, true, dto, req)
            {
                let (fractured_mod, fractured_min_value) = if stat_filters.len() == 1 {
                    (Some(primary_stat), effective_min)
                } else {
                    (None, None)
                };
                map.insert(
                    be.offer_id.clone(),
                    BreakEvenTradeFilterDto {
                        trade_category: Some(dto.trade_category.clone()),
                        base_name: Some(best_base_name_en.to_owned()),
                        rarity: Some("rare".to_owned()),
                        min_ilvl: effective_ilvl,
                        fractured_only: true,
                        fractured_mod,
                        fractured_min_value,
                        stat_filters,
                        expected_affixes: vec![expected],
                        require_uncorrupted: true,
                        // PoE 2 Fracturing Orbs require a 4-mod Rare, so real Trade2 Fractured
                        // starters almost always have 4–6 mods. Keep strict exact-affix,
                        // Provenance::Fractured, non-crafted, Rare, and uncorrupted validation,
                        // while suppressing direct Trade2 URLs (cannot separate pure vs hybrid).
                        max_explicit_mods: None,
                        exact_rarity: Some("rare".to_owned()),
                        direct_trade_url_supported: false,
                        max_price_divine,
                    },
                );
            }
        } else if let Some(mg_str) = be.offer_id.strip_prefix("magic_1mod_")
            && let Ok(mg) = mg_str.parse::<u16>()
        {
            if let Some((_, _, stat_filters, expected)) =
                resolve_break_even_mod_filters(mg, false, dto, req)
            {
                map.insert(
                    be.offer_id.clone(),
                    BreakEvenTradeFilterDto {
                        trade_category: Some(dto.trade_category.clone()),
                        base_name: Some(best_base_name_en.to_owned()),
                        rarity: Some("magic".to_owned()),
                        min_ilvl: effective_ilvl,
                        fractured_only: false,
                        fractured_mod: None,
                        fractured_min_value: None,
                        stat_filters,
                        expected_affixes: vec![expected],
                        require_uncorrupted: true,
                        max_explicit_mods: Some(1),
                        exact_rarity: Some("magic".to_owned()),
                        // Trade2 search API has no `<= 1 explicit mod` filter for Magic items.
                        direct_trade_url_supported: false,
                        max_price_divine,
                    },
                );
            }
        } else if let Some((rarity_str, pair_str)) = be
            .offer_id
            .strip_prefix("magic_2mod_")
            .map(|rest| ("magic", rest))
            .or_else(|| {
                be.offer_id
                    .strip_prefix("rare_2mod_")
                    .map(|rest| ("rare", rest))
            })
            && let Some((a_str, b_str)) = pair_str.split_once('_')
            && let (Ok(mg1), Ok(mg2)) = (a_str.parse::<u16>(), b_str.parse::<u16>())
            && let (Some((_, _, mut f1, exp1)), Some((_, _, f2, exp2))) = (
                resolve_break_even_mod_filters(mg1, false, dto, req),
                resolve_break_even_mod_filters(mg2, false, dto, req),
            )
        {
            f1.extend(f2);
            map.insert(
                be.offer_id.clone(),
                BreakEvenTradeFilterDto {
                    trade_category: Some(dto.trade_category.clone()),
                    base_name: Some(best_base_name_en.to_owned()),
                    rarity: Some(rarity_str.to_owned()),
                    min_ilvl: effective_ilvl,
                    fractured_only: false,
                    fractured_mod: None,
                    fractured_min_value: None,
                    stat_filters: f1,
                    expected_affixes: vec![exp1, exp2],
                    require_uncorrupted: true,
                    max_explicit_mods: Some(2),
                    exact_rarity: Some(rarity_str.to_owned()),
                    // Trade2's raw numeric URL filters cannot distinguish pure vs hybrid families
                    // or natural vs desecrated/crafted provenance, so direct URL is suppressed for
                    // every affix-filtered starter (both `magic_2mod_*` and `rare_2mod_*`).
                    direct_trade_url_supported: false,
                    max_price_divine,
                },
            );
        }
    }
    map
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn build_default_entry_offers(
    base_en: &str,
    base_ru: &str,
    effective_ilvl: u8,
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    req: &SolveRequest,
    split_families: &HashSet<u16>,
    roll_thresholds: &HashMap<u16, Vec<i32>>,
    white_base_price_ex: f64,
) -> Vec<EntryBaseOffer> {
    struct RollableGoalCand<'a> {
        weight: f64,
        idx: usize,
        fam: &'a WandModFamilyDto,
        tier_num: u8,
        offer_rc: u8,
    }

    let mut offers = vec![EntryBaseOffer {
        id: "white_base".to_owned(),
        name_en: format!("Normal {base_en} (ilvl {effective_ilvl})"),
        name_ru: format!("Обычный {base_ru} (ilvl {effective_ilvl})"),
        kind: EntryBaseKind::WhiteBase,
        rarity: Rarity::Normal,
        affixes: Vec::new(),
        price: white_base_price_ex.max(0.0),
        repeatable: true,
        requires_trade: true,
        symbolic_only: false,
        augment_socket_state: AugmentSocketState::CanAddSocket,
    }];

    // Rank rollable required mods by rarest natural weight first and expose a full buyable
    // starter-base gradation as SYMBOLIC-ONLY break-even targets (NEVER injecting fake
    // purchasable offers!):
    //   1. Top 2 rarest 1-mod Fractured Rare bases
    //   2. 1-mod Magic (rarest rollable goal mod)
    //   3. 2-mod Magic (rarest rollable goal Prefix + rarest rollable goal Suffix)
    //   4. 2-mod Rare (top 2 rarest non-conflicting rollable goal mods)
    let mut scored: Vec<RollableGoalCand<'_>> = Vec::new();
    for (idx, r) in req.required.iter().enumerate() {
        let Some(fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
            continue;
        };
        let tier_num = r.min_tier.max(1);
        let Some(tier_dto) = fam.tiers.iter().find(|t| t.tier == tier_num) else {
            continue;
        };
        if tier_dto.ilvl_req > effective_ilvl {
            continue;
        }
        let Some(stier) = solver_families
            .iter()
            .find(|f| f.mod_group == fam.mod_group)
            .and_then(|f| f.tiers.iter().find(|t| t.tier == tier_num))
            .filter(|t| t.weight > 0.0)
        else {
            continue;
        };
        if let Some(min_val) = r.min_roll_value
            && tier_dto.stats.first().is_some_and(|s| min_val > s.max)
        {
            continue;
        }
        let min_rc = if split_families.contains(&fam.mod_group) {
            min_roll_class_for_threshold(
                r.min_roll_value,
                roll_thresholds.get(&fam.mod_group).map(Vec::as_slice),
            )
        } else {
            0
        };
        // Clamp symbolic offer roll class to the lowest achievable positive-weight roll class
        // of this tier (e.g. if tier.min=110 > threshold=80, class 1 has weight 0 and class 2 has >0).
        let offer_rc = if split_families.contains(&fam.mod_group) {
            if stier.roll_class_weights.is_empty() {
                min_rc
            } else {
                let Some((rc_idx, _)) = stier
                    .roll_class_weights
                    .iter()
                    .enumerate()
                    .skip(usize::from(min_rc))
                    .find(|&(_, &w)| w > 0.0)
                else {
                    continue;
                };
                u8::try_from(rc_idx).unwrap_or(min_rc)
            }
        } else {
            0
        };
        scored.push(RollableGoalCand {
            weight: stier.weight,
            idx,
            fam,
            tier_num,
            offer_rc,
        });
    }
    scored.sort_by(|a, b| {
        a.weight
            .total_cmp(&b.weight)
            .then_with(|| a.idx.cmp(&b.idx))
    });

    let make_affix = |c: &RollableGoalCand<'_>, prov: Provenance| StartingAffixSpec {
        mod_group: c.fam.mod_group,
        tier: c.tier_num,
        roll_class: c.offer_rc,
        provenance: prov,
        is_crafted: false,
    };

    // 1. Top 2 rarest 1-mod Fractured Rare bases.
    for c in scored.iter().take(2) {
        offers.push(EntryBaseOffer {
            id: format!("fractured_mod_{}", c.fam.mod_group),
            name_en: format!("Fractured T{} {} ({base_en})", c.tier_num, c.fam.label_en),
            name_ru: format!("Расколотый T{} {} ({base_ru})", c.tier_num, c.fam.label_ru),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![make_affix(c, Provenance::Fractured)],
            price: 0.0,
            repeatable: true,
            requires_trade: true,
            symbolic_only: true,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
    }

    // 2. 1-mod Magic base (rarest rollable goal mod — cheap buyable magic base).
    if let Some(c0) = scored.first() {
        offers.push(EntryBaseOffer {
            id: format!("magic_1mod_{}", c0.fam.mod_group),
            name_en: format!(
                "Magic 1-mod T{} {} ({base_en})",
                c0.tier_num, c0.fam.label_en
            ),
            name_ru: format!(
                "Волшебный (1 мод) T{} {} ({base_ru})",
                c0.tier_num, c0.fam.label_ru
            ),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Magic,
            affixes: vec![make_affix(c0, Provenance::Normal)],
            price: 0.0,
            repeatable: true,
            requires_trade: true,
            symbolic_only: true,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
    }

    // 3. 2-mod Magic base (1P + 1S: rarest rollable goal Prefix + rarest rollable goal Suffix).
    if let (Some(cp), Some(cs)) = (
        scored.iter().find(|c| c.fam.slot == AffixSlot::Prefix),
        scored.iter().find(|c| c.fam.slot == AffixSlot::Suffix),
    ) {
        offers.push(EntryBaseOffer {
            id: format!("magic_2mod_{}_{}", cp.fam.mod_group, cs.fam.mod_group),
            name_en: format!(
                "Magic 2-mod T{} {} + T{} {} ({base_en})",
                cp.tier_num, cp.fam.label_en, cs.tier_num, cs.fam.label_en
            ),
            name_ru: format!(
                "Волшебный (2 мода) T{} {} + T{} {} ({base_ru})",
                cp.tier_num, cp.fam.label_ru, cs.tier_num, cs.fam.label_ru
            ),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Magic,
            affixes: vec![
                make_affix(cp, Provenance::Normal),
                make_affix(cs, Provenance::Normal),
            ],
            price: 0.0,
            repeatable: true,
            requires_trade: true,
            symbolic_only: true,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
    }

    // 4. 2-mod Rare base (top 2 rarest non-conflicting rollable goal mods).
    if let Some(c0) = scored.first() {
        let excl0 = exclusion_groups_of(c0.fam);
        if let Some(c1) = scored.iter().skip(1).find(|c| {
            c.fam.mod_group != c0.fam.mod_group
                && !exclusion_groups_of(c.fam)
                    .iter()
                    .any(|eg| excl0.contains(eg))
        }) {
            offers.push(EntryBaseOffer {
                id: format!("rare_2mod_{}_{}", c0.fam.mod_group, c1.fam.mod_group),
                name_en: format!(
                    "Rare 2-mod T{} {} + T{} {} ({base_en})",
                    c0.tier_num, c0.fam.label_en, c1.tier_num, c1.fam.label_en
                ),
                name_ru: format!(
                    "Редкий (2 мода) T{} {} + T{} {} ({base_ru})",
                    c0.tier_num, c0.fam.label_ru, c1.tier_num, c1.fam.label_ru
                ),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    make_affix(c0, Provenance::Normal),
                    make_affix(c1, Provenance::Normal),
                ],
                price: 0.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: true,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            });
        }
    }

    offers
}

fn fnv1a_step(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn compute_base_archetype_signature(
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    base_max_quality: u8,
) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    h = fnv1a_step(h, b"|MAXQ|");
    h = fnv1a_step(h, &[base_max_quality]);
    for fam in solver_families {
        let any_active = fam
            .tiers
            .iter()
            .any(|t| t.weight > 0.0 || t.desecration_weight > 0.0);
        if !any_active {
            continue;
        }
        h = fnv1a_step(h, &fam.mod_group.to_le_bytes());
        h = fnv1a_step(h, &[fam.max_quality_bonus]);
        for t in &fam.tiers {
            if t.weight <= 0.0 && t.desecration_weight <= 0.0 {
                continue;
            }
            h = fnv1a_step(h, &[t.tier, t.ilvl_req]);
            h = fnv1a_step(h, &t.weight.to_bits().to_le_bytes());
            h = fnv1a_step(h, &t.desecration_weight.to_bits().to_le_bytes());
        }
    }
    h = fnv1a_step(h, b"|ESS|");
    for e in essences {
        h = fnv1a_step(h, e.id.as_bytes());
        h = fnv1a_step(h, &e.target_mod_group.to_le_bytes());
        h = fnv1a_step(h, &[e.target_tier, e.max_quality_bonus]);
        for &(mg, tier) in &e.alt_targets {
            h = fnv1a_step(h, &mg.to_le_bytes());
            h = fnv1a_step(h, &[tier]);
        }
    }
    h
}

fn compute_ilvl_pool_signature(
    req: &SolveRequest,
    base: &WandBaseDto,
    solver_families: &[ModFamilySpec],
    ilvl: u8,
) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    // Include effective white-base price bucket (2 Ex <=78, 5 Ex 79-80, 15 Ex >=81) so auto_ilvl
    // never deduplicates across a white-base price jump!
    let wbp = req
        .white_base_price_ex
        .unwrap_or_else(|| default_white_base_price_ex(ilvl));
    h = fnv1a_step(h, &wbp.to_bits().to_le_bytes());

    // Include tiered-orb item_ilvl eligibility flags (35/44/50/70) + Gnawed Bone (<=64) and custom entry offer lot_ilvl.
    let orb_flags = u8::from(ilvl >= 35)
        | (u8::from(ilvl >= 44) << 1)
        | (u8::from(ilvl >= 50) << 2)
        | (u8::from(ilvl >= 70) << 3)
        | (u8::from(ilvl <= 64) << 4)
        | (u8::from(
            req.rule_profile == RuleProfile::Patch10 && req.allow_fracturing && ilvl <= 35,
        ) << 5);
    h = fnv1a_step(h, &[orb_flags]);

    for offer in &req.entry_offers {
        if offer.kind == EntryBaseKind::FinishedItem {
            continue;
        }
        let base_ok = offer.base_name.as_deref().map(str::trim).is_none_or(|bn| {
            bn.is_empty()
                || bn.eq_ignore_ascii_case(&base.name_en)
                || bn.eq_ignore_ascii_case(&base.name_ru)
        });
        if base_ok {
            let eligible = offer.ilvl.is_none_or(|lot_lv| lot_lv >= ilvl);
            h = fnv1a_step(h, &[u8::from(eligible)]);
        }
    }

    for fam in solver_families {
        let mut max_std = 0u8;
        let mut active_cnt = 0u16;
        for t in &fam.tiers {
            if t.ilvl_req > ilvl {
                continue;
            }
            // Include standard/desecration tiers AND roll-constrained essence-only tiers whose
            // `roll_class_weights` become registered in `CanonicalCatalog` once `t.ilvl_req <= ilvl`.
            if t.weight > 0.0 || t.desecration_weight > 0.0 || !t.roll_class_weights.is_empty() {
                active_cnt += 1;
                if t.weight > 0.0 && t.ilvl_req > max_std {
                    max_std = t.ilvl_req;
                }
                h = fnv1a_step(h, &fam.mod_group.to_le_bytes());
                h = fnv1a_step(h, &[t.tier, t.ilvl_req]);
                h = fnv1a_step(h, &t.weight.to_bits().to_le_bytes());
                h = fnv1a_step(h, &t.desecration_weight.to_bits().to_le_bytes());
                for &rw in &t.roll_class_weights {
                    h = fnv1a_step(h, &rw.to_bits().to_le_bytes());
                }
            }
        }
        if active_cnt > 0 {
            // Encode Greater (35/44) and Perfect (50/70) minimum-modifier-level effective shifts.
            let rare_greater_flag = u8::from(max_std >= 35);
            let magic_greater_flag = u8::from(max_std >= 44);
            let rare_perfect_flag = u8::from(max_std >= 50);
            let magic_perfect_flag = u8::from(max_std >= 70);
            h = fnv1a_step(
                h,
                &[
                    max_std,
                    rare_greater_flag,
                    magic_greater_flag,
                    rare_perfect_flag,
                    magic_perfect_flag,
                ],
            );
        }
    }
    h
}

/// Counts active non-target (junk) standard + desecration tiers available at `ilvl`.
#[must_use]
pub fn count_junk_tiers_at_ilvl(
    req: &SolveRequest,
    solver_families: &[ModFamilySpec],
    ilvl: u8,
) -> usize {
    let mut target_groups: HashSet<u16> = HashSet::new();
    for r in &req.required {
        target_groups.insert(r.mod_group);
    }
    for g in &req.groups {
        for r in &g.requirements {
            target_groups.insert(r.mod_group);
        }
    }
    let mut count = 0usize;
    for fam in solver_families {
        if target_groups.contains(&fam.mod_group) {
            continue;
        }
        for t in &fam.tiers {
            if t.ilvl_req <= ilvl && (t.weight > 0.0 || t.desecration_weight > 0.0) {
                count += 1;
            }
        }
    }
    count
}

/// Computes `(min_valid_ilvl, breakpoints)` for auto-optimal `ilvl` search on a feasible base:
/// deduplicates consecutive identical effective pools across `[min_valid_ilvl..=scan_max]`,
/// always preserving `min_valid_ilvl`, higher target-tier unlocks, tiered currency thresholds
/// (`35, 44, 50, 70`), `82` (when distinct), and up to 6 informative pool-change points.
///
/// # Errors
/// Returns [`AppError::Unreachable`] if no `ilvl` up to `scan_max` satisfies the joint goal.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn compute_candidate_ilvl_breakpoints<S: std::hash::BuildHasher>(
    req: &SolveRequest,
    base: &WandBaseDto,
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    mod_by_id: &HashMap<&str, &ModRecord, S>,
    weights: &[WeightEntry],
) -> Result<(u8, Vec<u8>), AppError> {
    let expanded_req = expand_solve_request_equivalents(req, dto);
    let req = expanded_req.as_ref();
    let base_floor = u8::try_from(base.drop_level.clamp(1, 84)).unwrap_or(1);

    // Ensure scan upper bound reaches at least 84 and covers EVERY allowed target tier > 84.
    let mut scan_max = 84u8;
    let update_scan_max = |r: &SolveModReqInput, s_max: &mut u8| {
        if let Some(fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) {
            let min_t = r.min_tier.max(1);
            let max_t = r.max_tier.max(min_t);
            for t in fam
                .tiers
                .iter()
                .filter(|t| t.tier >= min_t && t.tier <= max_t)
            {
                if t.ilvl_req > *s_max {
                    *s_max = t.ilvl_req.min(100);
                }
            }
        }
    };
    for r in &req.required {
        update_scan_max(r, &mut scan_max);
    }
    for g in &req.groups {
        if g.required_count > 0 {
            for r in &g.requirements {
                update_scan_max(r, &mut scan_max);
            }
        }
    }

    // Find exact `min_valid_ilvl` where the joint goal first becomes feasible on this base.
    let mut min_valid_ilvl: Option<u8> = None;
    let mut last_err: Option<AppError> = None;
    for lv in base_floor..=scan_max {
        match validate_joint_goal_on_base(
            req,
            lv,
            &base.name_ru,
            &base.tags,
            dto,
            solver_families,
            essences,
            mod_by_id,
            weights,
        ) {
            Ok(()) => {
                min_valid_ilvl = Some(lv);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let Some(min_lv) = min_valid_ilvl else {
        return Err(last_err.unwrap_or_else(|| {
            AppError::Unreachable(format!(
                "Цель недостижима на базе «{}» ни на одном ilvl.",
                base.name_ru
            ))
        }));
    };

    // Scan `[min_lv..=scan_max]` and keep EVERY distinct effective pool (lowest ilvl of each
    // constant-pool equivalence class), guaranteeing exact global optimality over all ilvl pools!
    let mut distinct_changes: Vec<u8> = Vec::new();
    let mut prev_sig: Option<u64> = None;
    for lv in min_lv..=scan_max {
        let sig = compute_ilvl_pool_signature(req, base, solver_families, lv);
        if prev_sig != Some(sig) {
            distinct_changes.push(lv);
            prev_sig = Some(sig);
        }
    }

    Ok((min_lv, distinct_changes))
}

struct BaseArchetype<'a> {
    rep: &'a WandBaseDto,
    solver_families: Vec<ModFamilySpec>,
    essences: Vec<EssenceSpec>,
    is_generic: bool,
}

/// Evaluates feasible base archetypes (deduplicated by effective mod-pool & essence signature)
/// and optimal `ilvl` breakpoints, returning the strictly cheapest `(base_id, ilvl)` and a
/// quantitative RU/EN explanation of why it won.
///
type CandidateEvalRow = (usize, u8, u16, bool, Result<MinCostSolveInfo, AppError>);

/// # Errors
/// Returns [`AppError`] if no candidate base/ilvl can jointly satisfy the requested goal.
pub fn select_optimal_base_and_ilvl(
    req: &SolveRequest,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    dto: &WandCatalogDto,
) -> Result<AutoSelectionResult, AppError> {
    select_optimal_base_and_ilvl_with_progress(req, catalog, weights, prices, dto, None)
}

/// Evaluates feasible base archetypes and `ilvl` breakpoints while optionally reporting screening
/// progress via `progress`.
///
/// # Errors
/// Returns [`AppError`] if no candidate base/ilvl can jointly satisfy the requested goal.
#[allow(clippy::too_many_lines)]
pub fn select_optimal_base_and_ilvl_with_progress(
    req: &SolveRequest,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    dto: &WandCatalogDto,
    progress: Option<&poe2_solver::SolveProgressShared>,
) -> Result<AutoSelectionResult, AppError> {
    if req.required.is_empty() && req.groups.is_empty() {
        return Err(AppError::BadRequest(
            "select at least one required mod or K-of-N group".to_owned(),
        ));
    }
    if let Some(b) = req.budget
        && (!b.is_finite() || b <= 0.0)
    {
        return Err(AppError::BadRequest(
            "budget must be positive and finite".to_owned(),
        ));
    }
    if let Some(wbp) = req.white_base_price_ex
        && (!wbp.is_finite() || wbp < 0.0)
    {
        return Err(AppError::BadRequest(
            "white_base_price_ex must be finite and non-negative".to_owned(),
        ));
    }
    validate_raw_goal_limits(req)?;
    let expanded_req = expand_solve_request_equivalents(req, dto);
    let req = expanded_req.as_ref();
    let _ = validate_global_required_structure_expanded(req, dto)?;

    let class_spec = find_item_class_spec(&dto.item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    let mod_by_id: HashMap<&str, &ModRecord> =
        catalog.mods.iter().map(|m| (m.id.as_str(), m)).collect();

    // Continue Craft (`current_item`) ALWAYS locks ilvl to the pasted item's actual ilvl.
    let has_current_item = req.current_item.is_some();
    let effective_auto_ilvl = req.auto_ilvl && !has_current_item;
    let locked_ilvl = req
        .current_item
        .as_ref()
        .and_then(|c| c.ilvl)
        .unwrap_or(req.ilvl)
        .clamp(1, 100);

    // Resolve candidate bases:
    // 1. Pasted item with matched `base_id` -> lock to that exact base.
    // 2. Explicit `allowed_base_keys` or `allowed_base_ids` -> restrict to those bases.
    // 3. Empty selection + `auto_base == true` -> evaluate ALL craftable bases of this class!
    // 4. Empty selection + `auto_base == false` -> fallback to first unrestricted base.
    let mut candidate_bases: Vec<&WandBaseDto> = if let Some(ref cur) = req.current_item
        && let Some(bid) = cur.base_id
        && let Some(b) = dto.bases.iter().find(|b| b.base_id == bid)
    {
        vec![b]
    } else if !req.allowed_base_keys.is_empty() {
        let mut out: Vec<&WandBaseDto> = req
            .allowed_base_keys
            .iter()
            .filter_map(|k| {
                let kt = k.trim();
                dto.bases
                    .iter()
                    .find(|b| b.id == kt || b.name_en.eq_ignore_ascii_case(kt))
            })
            .collect();
        out.sort_by_key(|b| b.base_id);
        out.dedup_by_key(|b| b.base_id);
        out
    } else if !req.allowed_base_ids.is_empty() {
        let mut out: Vec<&WandBaseDto> = req
            .allowed_base_ids
            .iter()
            .filter_map(|id| dto.bases.iter().find(|b| b.base_id == *id))
            .collect();
        out.sort_by_key(|b| b.base_id);
        out.dedup_by_key(|b| b.base_id);
        out
    } else if req.auto_base {
        dto.bases.iter().collect()
    } else {
        let compat_unrestricted =
            if req.starting_quality > 0 && item_class_supports_quality(class_spec.id) {
                dto.bases
                    .iter()
                    .find(|b| {
                        b.max_quality >= req.starting_quality
                            && !b.tags.iter().any(|t| t.starts_with("no_"))
                    })
                    .or_else(|| {
                        dto.bases
                            .iter()
                            .find(|b| b.max_quality >= req.starting_quality)
                    })
            } else {
                None
            };
        compat_unrestricted
            .or_else(|| {
                dto.bases
                    .iter()
                    .find(|b| !b.tags.iter().any(|t| t.starts_with("no_")))
            })
            .or_else(|| dto.bases.first())
            .into_iter()
            .collect()
    };

    if !has_current_item && req.starting_quality > 0 && item_class_supports_quality(class_spec.id) {
        let compatible: Vec<&WandBaseDto> = candidate_bases
            .iter()
            .copied()
            .filter(|b| b.max_quality >= req.starting_quality)
            .collect();
        if !compatible.is_empty() {
            candidate_bases = compatible;
        }
    }

    if candidate_bases.is_empty() {
        return Err(AppError::BadRequest(format!(
            "В каталоге нет доступных баз класса «{}».",
            class_spec.name_ru
        )));
    }
    if let Some(cur) = req.current_item.as_ref() {
        validate_sandbox_sockets(cur, class_spec.id, class_spec.name_ru)?;
    }
    let considered_bases_count = candidate_bases.len();

    // Deduplicate candidate bases into archetypes by exact `(mod_pool_sig, essence_sig, matching_offers)`.
    // Within each archetype, retain the lowest-`drop_level` representative (widest valid ilvl range).
    let mut archetype_map: BTreeMap<u64, BaseArchetype<'_>> = BTreeMap::new();
    for &b in &candidate_bases {
        let BasePoolBundle {
            solver_families: fams,
            essences: ess,
            ..
        } = build_base_families_and_essences(
            req, class_spec, &b.tags, catalog, weights, prices, dto, &mod_by_id,
        );
        let mut sig = compute_base_archetype_signature(&fams, &ess, b.max_quality);
        // Preserve distinct bases referenced by named `req.entry_offers` so cheaper offers are never dropped.
        for offer in &req.entry_offers {
            if let Some(ref bn) = offer.base_name
                && (bn.trim().eq_ignore_ascii_case(&b.name_en)
                    || bn.trim().eq_ignore_ascii_case(&b.name_ru))
            {
                sig = fnv1a_step(sig, b"|OFFER|");
                sig = fnv1a_step(sig, offer.id.as_bytes());
                sig = fnv1a_step(sig, &offer.price_ex.to_bits().to_le_bytes());
            }
        }
        let is_generic =
            b.restrictions_en.is_empty() && !b.tags.iter().any(|t| t.starts_with("no_"));
        match archetype_map.get_mut(&sig) {
            Some(existing) => {
                if (b.drop_level, b.base_id) < (existing.rep.drop_level, existing.rep.base_id) {
                    existing.rep = b;
                    existing.is_generic = is_generic;
                }
            }
            None => {
                archetype_map.insert(
                    sig,
                    BaseArchetype {
                        rep: b,
                        solver_families: fams,
                        essences: ess,
                        is_generic,
                    },
                );
            }
        }
    }

    let archetypes: Vec<BaseArchetype<'_>> = archetype_map.into_values().collect();
    let evaluated_archetypes_count = archetypes.len();

    // Single base + locked ilvl fast path (e.g. Ctrl+C item or manual base + auto_ilvl=false).
    if archetypes.len() == 1 && !effective_auto_ilvl {
        let arch = &archetypes[0];
        validate_joint_goal_on_base(
            req,
            locked_ilvl,
            &arch.rep.name_ru,
            &arch.rep.tags,
            dto,
            &arch.solver_families,
            &arch.essences,
            &mod_by_id,
            weights,
        )?;
        let junk_cut = count_junk_tiers_at_ilvl(req, &arch.solver_families, 82).saturating_sub(
            count_junk_tiers_at_ilvl(req, &arch.solver_families, locked_ilvl),
        );
        let (expl_ru, expl_en) = if has_current_item {
            (
                format!(
                    "Зафиксированы база «{}» и ilvl {locked_ilvl} вашего предмета (Ctrl+C)",
                    arch.rep.name_ru
                ),
                format!(
                    "Locked to your item's base {} and ilvl {locked_ilvl} (Ctrl+C)",
                    arch.rep.name_en
                ),
            )
        } else {
            (
                format!("Выбрана база «{}» (ilvl {locked_ilvl})", arch.rep.name_ru),
                format!("Selected base {} (ilvl {locked_ilvl})", arch.rep.name_en),
            )
        };
        return Ok(AutoSelectionResult {
            chosen_base_id: arch.rep.base_id,
            chosen_base_key: arch.rep.id.clone(),
            chosen_base_name_en: arch.rep.name_en.clone(),
            chosen_base_name_ru: arch.rep.name_ru.clone(),
            auto_ilvl_chosen: locked_ilvl,
            junk_tiers_cut_vs_82: junk_cut,
            considered_bases_count,
            evaluated_archetypes_count,
            evaluated_ilvl_points: 1,
            selection_explanation_ru: expl_ru,
            selection_explanation_en: expl_en,
        });
    }

    // Collect `(archetype_idx, ilvl)` candidates deterministically, then evaluate in parallel
    // with `rayon` using a fast screening budget (3,000 states / 3.5s in release) so multi-base
    // auto-selection stays snappy; if every candidate fails screening on a deep goal, retry once
    // at up to 16,000 states before giving up.
    // Keep base-compatibility validation errors strictly separate from solver errors so an
    // incompatible skipped base (e.g. Bone Wand with `no_chaos_spell_mods`) can NEVER mask the
    // real solver error on a valid base (e.g. Withered Wand hitting crafted-mod cap or depth cap).
    let mut first_validation_err: Option<AppError> = None;
    let mut first_solver_err: Option<AppError> = None;
    let mut valid_archetype_indices: Vec<usize> = Vec::new();
    let mut eval_jobs: Vec<(usize, u8, u16, bool)> = Vec::new();
    let screen_max_states = req.max_states.clamp(256, 3_000);
    let screen_max_build_ms: u64 = if cfg!(debug_assertions) { 0 } else { 3_500 };
    let retry_max_states = req.max_states.clamp(256, 16_000);
    let retry_max_build_ms = build_ms_for_max_states(retry_max_states);

    for (a_idx, arch) in archetypes.iter().enumerate() {
        let ilvl_candidates: Vec<u8> = if effective_auto_ilvl {
            match compute_candidate_ilvl_breakpoints(
                req,
                arch.rep,
                dto,
                &arch.solver_families,
                &arch.essences,
                &mod_by_id,
                weights,
            ) {
                Ok((_, bps)) => bps,
                Err(e) => {
                    if first_validation_err.is_none() {
                        first_validation_err = Some(e);
                    }
                    continue;
                }
            }
        } else {
            if let Err(e) = validate_joint_goal_on_base(
                req,
                locked_ilvl,
                &arch.rep.name_ru,
                &arch.rep.tags,
                dto,
                &arch.solver_families,
                &arch.essences,
                &mod_by_id,
                weights,
            ) {
                if first_validation_err.is_none() {
                    first_validation_err = Some(e);
                }
                continue;
            }
            vec![locked_ilvl]
        };

        if !ilvl_candidates.is_empty() {
            valid_archetype_indices.push(a_idx);
        }
        for lv in ilvl_candidates {
            eval_jobs.push((a_idx, lv, arch.rep.base_id, arch.is_generic));
        }
    }

    if eval_jobs.is_empty() {
        if archetypes.len() == 1
            && let Some(err) = first_validation_err
        {
            return Err(err);
        }
        // If manual ilvl was locked too low (`!effective_auto_ilvl`), check whether the goal IS
        // feasible on at least one archetype at a higher ilvl and report the exact required ilvl!
        if !effective_auto_ilvl {
            let mut best_needed: Option<(u8, &str)> = None;
            for arch in &archetypes {
                if let Ok((min_lv, _)) = compute_candidate_ilvl_breakpoints(
                    req,
                    arch.rep,
                    dto,
                    &arch.solver_families,
                    &arch.essences,
                    &mod_by_id,
                    weights,
                ) && min_lv > locked_ilvl
                    && best_needed.is_none_or(|(prev_lv, _)| min_lv < prev_lv)
                {
                    best_needed = Some((min_lv, arch.rep.name_ru.as_str()));
                }
            }
            if let Some((need_lv, base_ru)) = best_needed {
                return Err(AppError::Unreachable(format!(
                    "При ilvl {locked_ilvl} выбранная комбинация модов недостижима: минимальный требуемый ilvl (например, для базы «{base_ru}») — {need_lv}. Поднимите ilvl до {need_lv}+ или включите «Авто-оптимальный ilvl»."
                )));
            }
        }
        return Err(AppError::Unreachable(format!(
            "Ни одна из {considered_bases_count} баз класса «{}» не допускает выбранную комбинацию модов одновременно (проверьте взаимоисключающие теги стихий/хаоса/физ. модов или требуемый ilvl).",
            class_spec.name_ru
        )));
    }

    let evaluated_ilvl_points = eval_jobs.len();
    let total_jobs_u32 = u32::try_from(evaluated_ilvl_points).unwrap_or(u32::MAX);
    let rank_threads = std::thread::available_parallelism()
        .map_or(2, std::num::NonZeroUsize::get)
        .clamp(1, 6);
    let run_eval_pass = |budget_states: usize, budget_ms: Option<u64>| -> Vec<CandidateEvalRow> {
        if let Some(prog) = progress {
            prog.set(
                poe2_solver::SolveProgressShared::STAGE_SCREENING,
                0,
                total_jobs_u32,
                2,
            );
        }
        let eval_one = |&(a_idx, lv, base_id, is_generic): &(usize, u8, u16, bool)| {
            let res = build_solve_inputs_for_base_at_ilvl(
                req,
                base_id,
                Some(lv),
                catalog,
                weights,
                prices,
                dto,
            )
            .and_then(|(p, mut cfg)| {
                cfg.max_states = budget_states;
                if let Some(ms) = budget_ms {
                    cfg.max_build_ms = ms;
                }
                // Disable salvage credit during truncated-safe candidate ranking so an
                // over-estimated truncated `d_min(HUB -> s)` can never bias base/ilvl selection.
                cfg.salvage_good_miss_ex = 0.0;
                solve_wand_craft_min_cost_info(&p, &cfg).map_err(AppError::Solver)
            });
            if let Some(prog) = progress {
                prog.bump_screening(total_jobs_u32);
            }
            (a_idx, lv, base_id, is_generic, res)
        };
        match rayon::ThreadPoolBuilder::new()
            .num_threads(rank_threads)
            .build()
        {
            Ok(pool) => pool.install(|| eval_jobs.par_iter().map(eval_one).collect()),
            Err(_) => eval_jobs.iter().map(eval_one).collect(),
        }
    };

    let mut used_rank_states = screen_max_states;
    let mut used_rank_ms = screen_max_build_ms;
    let mut eval_results = run_eval_pass(used_rank_states, Some(used_rank_ms));
    let any_feasible = eval_results
        .iter()
        .any(|(_, _, _, _, res)| matches!(res, Ok(info) if info.expected_cost.is_finite()));
    let can_expand_retry =
        retry_max_states > screen_max_states || retry_max_build_ms > screen_max_build_ms;
    if !any_feasible && can_expand_retry {
        used_rank_states = retry_max_states;
        used_rank_ms = retry_max_build_ms;
        eval_results = run_eval_pass(used_rank_states, Some(used_rank_ms));
    }

    let mut best_winner: Option<(usize, u8, f64, bool)> = None;
    let mut best_generic_cost: Option<(f64, bool)> = None;
    let mut cost_by_arch_ilvl: HashMap<(usize, u8), (f64, bool)> = HashMap::new();
    let mut any_ranking_incomplete = false;
    let mut saw_search_limit = false;

    for (a_idx, lv, base_id, is_generic, res) in eval_results {
        match res {
            Ok(info) if info.expected_cost.is_finite() => {
                let cost = info.expected_cost;
                let trunc = info.truncated;
                if trunc {
                    any_ranking_incomplete = true;
                }
                cost_by_arch_ilvl.insert((a_idx, lv), (cost, trunc));
                if is_generic {
                    let better_gen = match best_generic_cost {
                        None => true,
                        Some((gc, gt)) => {
                            cost + 1e-6 < gc || ((cost - gc).abs() <= 1e-6 && !trunc && gt)
                        }
                    };
                    if better_gen {
                        best_generic_cost = Some((cost, trunc));
                    }
                }
                // Rank strictly by feasible policy cost ascending first (a truncated graph yields
                // a valid conservative upper bound, so a cheaper feasible truncated plan must NEVER
                // lose to a more expensive untruncated one!); break near-ties by preferring `!trunc`.
                let is_better = match best_winner {
                    None => true,
                    Some((wb, wlv, wcost, wtrunc)) => {
                        cost + 1e-6 < wcost
                            || ((cost - wcost).abs() <= 1e-6
                                && ((!trunc && wtrunc)
                                    || (trunc == wtrunc
                                        && (lv, base_id) < (wlv, archetypes[wb].rep.base_id))))
                    }
                };
                if is_better {
                    best_winner = Some((a_idx, lv, cost, trunc));
                }
            }
            Ok(_) => {
                any_ranking_incomplete = true;
            }
            Err(e) => {
                any_ranking_incomplete = true;
                if matches!(
                    e,
                    AppError::Solver(poe2_solver::SolverError::SearchLimitReached)
                ) {
                    saw_search_limit = true;
                }
                if first_solver_err.is_none() {
                    first_solver_err = Some(e);
                }
            }
        }
    }

    let Some((win_idx, win_ilvl, win_cost, win_truncated)) = best_winner else {
        // In Safe / Deterministic mode, let the main solve run on a valid representative base so
        // `/api/solve` returns the structured `CraftReport` (`deterministic_status` + hints)
        // instead of failing with HTTP 422 before hints are generated.
        if req.safety_mode != CraftSafetyMode::Economic
            && (saw_search_limit
                || matches!(
                    first_solver_err,
                    Some(AppError::Solver(poe2_solver::SolverError::GoalUnreachable))
                ))
            && let Some(&(fallback_idx, fallback_lv, _, _)) = eval_jobs
                .iter()
                .find(|&&(_, _, _, is_gen)| is_gen)
                .or_else(|| eval_jobs.first())
        {
            let arch = &archetypes[fallback_idx];
            let junk_cut = count_junk_tiers_at_ilvl(req, &arch.solver_families, 82).saturating_sub(
                count_junk_tiers_at_ilvl(req, &arch.solver_families, fallback_lv),
            );
            return Ok(AutoSelectionResult {
                chosen_base_id: arch.rep.base_id,
                chosen_base_key: arch.rep.id.clone(),
                chosen_base_name_en: arch.rep.name_en.clone(),
                chosen_base_name_ru: arch.rep.name_ru.clone(),
                auto_ilvl_chosen: fallback_lv,
                junk_tiers_cut_vs_82: junk_cut,
                considered_bases_count,
                evaluated_archetypes_count,
                evaluated_ilvl_points,
                selection_explanation_ru: format!(
                    "Выбрана база «{}» (ilvl {fallback_lv}) для диагностики защищённого режима.",
                    arch.rep.name_ru
                ),
                selection_explanation_en: format!(
                    "Selected base {} (ilvl {fallback_lv}) for protected-mode diagnostics.",
                    arch.rep.name_en
                ),
            });
        }
        if saw_search_limit {
            return Err(AppError::Solver(
                poe2_solver::SolverError::SearchLimitReached,
            ));
        }
        if matches!(
            first_solver_err,
            Some(AppError::Solver(poe2_solver::SolverError::GoalUnreachable))
        ) {
            let valid_names: Vec<&str> = valid_archetype_indices
                .iter()
                .map(|&idx| archetypes[idx].rep.name_ru.as_str())
                .collect();
            let sample_arch = &archetypes[valid_archetype_indices[0]];
            return Err(diagnose_goal_unreachable_error(
                req,
                dto,
                &sample_arch.solver_families,
                &sample_arch.essences,
                &valid_names,
                used_rank_states,
            ));
        }
        return Err(first_solver_err.unwrap_or_else(|| {
            AppError::Unreachable(format!(
                "Ни одна из баз класса «{}» не допускает запрошенные моды.",
                class_spec.name_ru
            ))
        }));
    };

    let winner = &archetypes[win_idx];
    let junk_cut = count_junk_tiers_at_ilvl(req, &winner.solver_families, 82).saturating_sub(
        count_junk_tiers_at_ilvl(req, &winner.solver_families, win_ilvl),
    );

    // Also compute cost at ilvl 82 on the winning base (if we chose < 82) to report ilvl savings.
    let cost_at_82: Option<(f64, bool)> = if win_ilvl < 82 {
        cost_by_arch_ilvl.get(&(win_idx, 82)).copied().or_else(|| {
            build_solve_inputs_for_base_at_ilvl(
                req,
                winner.rep.base_id,
                Some(82),
                catalog,
                weights,
                prices,
                dto,
            )
            .ok()
            .and_then(|(pool, mut cfg)| {
                cfg.max_states = used_rank_states;
                cfg.max_build_ms = used_rank_ms;
                cfg.salvage_good_miss_ex = 0.0;
                solve_wand_craft_min_cost_info(&pool, &cfg)
                    .ok()
                    .map(|info| (info.expected_cost, info.truncated))
            })
        })
    } else {
        None
    };

    let generic_cmp_est = win_truncated || best_generic_cost.is_some_and(|(_, gt)| gt);
    let savings_vs_generic_pct = best_generic_cost
        .map(|(gc, _)| gc)
        .filter(|&gc| !winner.is_generic && gc > win_cost + 1e-6 && gc > 0.0)
        .map(|gc| ((gc - win_cost) / gc * 100.0).round());
    let ilvl82_cmp_est = win_truncated || cost_at_82.is_some_and(|(_, t82)| t82);
    let savings_vs_82_pct = cost_at_82
        .map(|(c82, _)| c82)
        .filter(|&c82| c82 > win_cost + 1e-6 && c82 > 0.0)
        .map(|c82| ((c82 - win_cost) / c82 * 100.0).round());

    let mut reasons_ru: Vec<String> = Vec::new();
    let mut reasons_en: Vec<String> = Vec::new();
    if let Some(pct) = savings_vs_generic_pct
        && pct >= 1.0
    {
        let (est_prefix, est_ru, est_en) = if generic_cmp_est {
            ("~", " (оценка)", " (est.)")
        } else {
            ("", "", "")
        };
        if winner.rep.restrictions_ru.is_empty() {
            reasons_ru.push(format!(
                "на {est_prefix}{pct:.0}% дешевле универсальных баз{est_ru}"
            ));
            reasons_en.push(format!(
                "{est_prefix}{pct:.0}% cheaper than generic bases{est_en}"
            ));
        } else {
            reasons_ru.push(format!(
                "на {est_prefix}{pct:.0}% дешевле универсальных баз{est_ru} ({})",
                winner.rep.restrictions_ru.join(", ")
            ));
            reasons_en.push(format!(
                "{est_prefix}{pct:.0}% cheaper than generic bases{est_en} ({})",
                winner.rep.restrictions_en.join(", ")
            ));
        }
    } else if !winner.rep.restrictions_ru.is_empty() {
        reasons_ru.push(format!(
            "узкий пул модов ({})",
            winner.rep.restrictions_ru.join(", ")
        ));
        reasons_en.push(format!(
            "narrower mod pool ({})",
            winner.rep.restrictions_en.join(", ")
        ));
    }
    if junk_cut > 0 {
        if let Some(pct82) = savings_vs_82_pct
            && pct82 >= 1.0
        {
            let (est_prefix, est_ru, est_en) = if ilvl82_cmp_est {
                ("~", " оценка", " est.")
            } else {
                ("", "", "")
            };
            reasons_ru.push(format!(
                "отсечено {junk_cut} лишних тиров относительно ilvl 82 (−{est_prefix}{pct82:.0}% к цене{est_ru})"
            ));
            reasons_en.push(format!(
                "cuts {junk_cut} junk tiers vs ilvl 82 (−{est_prefix}{pct82:.0}% cost{est_en})"
            ));
        } else {
            reasons_ru.push(format!("отсечено {junk_cut} лишних тиров vs ilvl 82"));
            reasons_en.push(format!("cuts {junk_cut} junk tiers vs ilvl 82"));
        }
    }

    let selection_explanation_ru = if reasons_ru.is_empty() {
        if any_ranking_incomplete {
            format!(
                "{} (ilvl {win_ilvl}) — предварительный лидер из {considered_bases_count} баз (оценка по скринингу)",
                winner.rep.name_ru
            )
        } else {
            format!(
                "{} (ilvl {win_ilvl}) — оптимальное сочетание базы и ilvl из {considered_bases_count} баз",
                winner.rep.name_ru
            )
        }
    } else {
        format!(
            "{} (ilvl {win_ilvl}) — {}",
            winner.rep.name_ru,
            reasons_ru.join(" и ")
        )
    };
    let selection_explanation_en = if reasons_en.is_empty() {
        if any_ranking_incomplete {
            format!(
                "{} (ilvl {win_ilvl}) — preliminary best across {considered_bases_count} bases (screening estimate)",
                winner.rep.name_en
            )
        } else {
            format!(
                "{} (ilvl {win_ilvl}) — optimal base and ilvl across {considered_bases_count} bases",
                winner.rep.name_en
            )
        }
    } else {
        format!(
            "{} (ilvl {win_ilvl}) — {}",
            winner.rep.name_en,
            reasons_en.join(" and ")
        )
    };

    Ok(AutoSelectionResult {
        chosen_base_id: winner.rep.base_id,
        chosen_base_key: winner.rep.id.clone(),
        chosen_base_name_en: winner.rep.name_en.clone(),
        chosen_base_name_ru: winner.rep.name_ru.clone(),
        auto_ilvl_chosen: win_ilvl,
        junk_tiers_cut_vs_82: junk_cut,
        considered_bases_count,
        evaluated_archetypes_count,
        evaluated_ilvl_points,
        selection_explanation_ru,
        selection_explanation_en,
    })
}

/// Candidate fractured required mod suitable for Trade2 live search (verified stat mapping).
#[derive(Clone, Debug)]
pub struct FracturedTradeCandidate {
    pub mod_group: u16,
    pub tier: u8,
    pub label_en: String,
    pub label_ru: String,
    pub primary_stat_id: String,
    pub min_value: Option<f64>,
    pub stat_filters: Vec<poe2_market::TradeStatFilter>,
}

/// Returns up to 2 rarest rollable required mods that have a verified Trade2 `fractured.stat_*`
/// mapping, sorted ascending by natural tier weight on `selected_base_id`.
#[must_use]
pub fn rarest_mappable_fractured_candidates(
    req: &SolveRequest,
    selected_base_id: u16,
    effective_ilvl: u8,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    dto: &WandCatalogDto,
) -> Vec<FracturedTradeCandidate> {
    let class_spec = find_item_class_spec(&dto.item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    let base_tags: Vec<String> = dto
        .bases
        .iter()
        .find(|b| b.base_id == selected_base_id)
        .map_or_else(
            || vec![class_spec.primary_base_tag.to_owned(), "default".to_owned()],
            |b| b.tags.clone(),
        );
    let mod_by_id: HashMap<&str, &ModRecord> =
        catalog.mods.iter().map(|m| (m.id.as_str(), m)).collect();
    let BasePoolBundle {
        solver_families, ..
    } = build_base_families_and_essences(
        req, class_spec, &base_tags, catalog, weights, prices, dto, &mod_by_id,
    );

    let mut scored: Vec<(f64, usize, FracturedTradeCandidate)> = Vec::new();
    for (idx, r) in req.required.iter().enumerate() {
        let Some(fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
            continue;
        };
        let tier_num = r.min_tier.max(1);
        let Some(tier_dto) = fam.tiers.iter().find(|t| t.tier == tier_num) else {
            continue;
        };
        if tier_dto.ilvl_req > effective_ilvl {
            continue;
        }
        let Some(nat_weight) = solver_families
            .iter()
            .find(|f| f.mod_group == fam.mod_group)
            .and_then(|f| f.tiers.iter().find(|t| t.tier == tier_num))
            .map(|t| t.weight)
            .filter(|&w| w > 0.0)
        else {
            continue;
        };
        let tier_min = tier_dto.stats.first().map(|s| s.min);
        let effective_min = match (r.min_roll_value, tier_min) {
            (Some(rv), Some(tm)) => Some(f64::from(rv.max(tm))),
            (Some(rv), None) => Some(f64::from(rv)),
            (None, Some(tm)) => Some(f64::from(tm)),
            (None, None) => None,
        };
        let stat_filters = if tier_dto.stats.len() > 1 {
            let comps: Vec<(&str, Option<f64>)> = tier_dto
                .stats
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let mv = if i == 0 {
                        effective_min
                    } else {
                        Some(f64::from(s.min))
                    };
                    (s.stat_id.as_str(), mv)
                })
                .collect();
            let Some(mut fs) = poe2_market::map_fractured_mod_stats_to_trade_filters(&comps) else {
                continue;
            };
            for (idx, (flt, s)) in fs.iter_mut().zip(tier_dto.stats.iter()).enumerate() {
                flt.max = family_stat_max_cap(fam, tier_num, idx, s.max);
            }
            fs
        } else {
            let Some(mut f) =
                poe2_market::map_fractured_mod_to_trade_stat(&fam.primary_stat_id, effective_min)
            else {
                continue;
            };
            if let Some(s) = tier_dto.stats.first() {
                f.max = family_stat_max_cap(fam, tier_num, 0, s.max);
            }
            vec![f]
        };
        scored.push((
            nat_weight,
            idx,
            FracturedTradeCandidate {
                mod_group: fam.mod_group,
                tier: tier_num,
                label_en: fam.label_en.clone(),
                label_ru: fam.label_ru.clone(),
                primary_stat_id: fam.primary_stat_id.clone(),
                min_value: effective_min,
                stat_filters,
            },
        ));
    }
    scored.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(2).map(|(_, _, c)| c).collect()
}

/// Attempts to combine 2 mod lines (e.g. Celestial Alloy's `+1 to Level of all Spell Skills` +
/// `+165 to Maximum Mana` or hybrid `Spell Damage + Mana`) into a single multi-stat hybrid
/// `(fam, tier, primary_rolled_value)`.
fn match_hybrid_mod_pair<'a>(
    line_a: &str,
    line_b: &str,
    dto: &'a WandCatalogDto,
    strict_tiers: bool,
) -> Option<(&'a WandModFamilyDto, &'a WandModTierDto, Option<i32>)> {
    match match_hybrid_mod_pair_filtered(
        line_a,
        line_b,
        dto,
        None,
        ModOriginFilter::Any,
        None,
        ModHeaderHint::default(),
        false,
        strict_tiers,
        None,
    ) {
        LineMatch::Matched(fam, tier, vals) => Some((fam, tier, vals.first().copied())),
        LineMatch::Unmatched | LineMatch::Ambiguous(_) => None,
    }
}

#[derive(Copy, Clone, Default, Debug)]
struct ModHeaderHint<'a> {
    slot: Option<AffixSlot>,
    name: Option<&'a str>,
}

fn mod_header_hint(line: &poe2_core::ParsedModLine) -> ModHeaderHint<'_> {
    ModHeaderHint {
        slot: line.header_slot,
        name: line.header_name.as_deref(),
    }
}

fn strip_ru_nom_adj_ending(word: &str) -> Option<&str> {
    const ENDINGS: [&str; 9] = ["ый", "ий", "ой", "ая", "яя", "ое", "ее", "ые", "ие"];
    let mut has_cyrillic = false;
    for ch in word.chars() {
        if ('\u{0400}'..='\u{04FF}').contains(&ch) {
            has_cyrillic = true;
        } else if ch.is_alphabetic() {
            return None;
        }
    }
    if !has_cyrillic {
        return None;
    }
    for ending in ENDINGS {
        if let Some(stem) = word.strip_suffix(ending)
            && stem.chars().count() >= 4
        {
            return Some(stem);
        }
    }
    None
}

fn ru_header_names_match(catalog_ru: &str, want: &str) -> bool {
    let cat_low = catalog_ru.trim().to_lowercase().replace('ё', "е");
    let want_low = want.trim().to_lowercase().replace('ё', "е");
    if cat_low == want_low {
        return true;
    }
    let cat_words: Vec<&str> = cat_low.split_whitespace().collect();
    let want_words: Vec<&str> = want_low.split_whitespace().collect();
    if cat_words.is_empty() || cat_words.len() != want_words.len() {
        return false;
    }
    cat_words.iter().zip(want_words.iter()).all(|(&cw, &ww)| {
        if cw == ww {
            return true;
        }
        matches!(
            (strip_ru_nom_adj_ending(cw), strip_ru_nom_adj_ending(ww)),
            (Some(sc), Some(sw)) if sc == sw
        )
    })
}

fn tier_matches_header_name(tier: &WandModTierDto, want_name: &str) -> bool {
    let want = want_name.trim();
    if want.is_empty() {
        return false;
    }
    if tier.name_en.eq_ignore_ascii_case(want) {
        return true;
    }
    ru_header_names_match(&tier.name_ru, want)
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum ModOriginFilter {
    Any,
    Crafted,
    Desecrated,
    Natural,
    FracturedNatural,
}

fn line_origin_filter(line: &poe2_core::ParsedModLine) -> ModOriginFilter {
    if line.kind == ModLineKind::Crafted || line.is_crafted {
        ModOriginFilter::Crafted
    } else if line.kind == ModLineKind::Desecrated {
        ModOriginFilter::Desecrated
    } else if line.kind == ModLineKind::Fractured {
        ModOriginFilter::FracturedNatural
    } else {
        ModOriginFilter::Natural
    }
}

fn family_and_tier_match_base(
    fam: &WandModFamilyDto,
    tier: &WandModTierDto,
    base_id: Option<u16>,
) -> bool {
    base_id.is_none_or(|bid| {
        (fam.compatible_base_ids.is_empty() || fam.compatible_base_ids.contains(&bid))
            && (tier.compatible_base_ids.is_empty() || tier.compatible_base_ids.contains(&bid))
    })
}

fn hybrid_tier_matches_filter(
    fam: &WandModFamilyDto,
    tier: &WandModTierDto,
    base_id: Option<u16>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
) -> bool {
    if !family_and_tier_match_base(fam, tier, base_id) {
        return false;
    }
    if !tier.is_essence_only && item_level.is_some_and(|lv| tier.ilvl_req > lv) {
        return false;
    }
    match origin {
        ModOriginFilter::Any | ModOriginFilter::FracturedNatural => true,
        ModOriginFilter::Crafted => tier.is_essence_only,
        ModOriginFilter::Desecrated => {
            !tier.is_essence_only && (tier.is_desecrated || tier.can_desecrate)
        }
        ModOriginFilter::Natural => !tier.is_essence_only && !tier.is_desecrated,
    }
}

fn format_ambiguous_candidate_label(fam: &WandModFamilyDto, tier: &WandModTierDto) -> String {
    let label = if fam.label_ru.trim().is_empty() {
        fam.label_en.as_str()
    } else {
        fam.label_ru.as_str()
    };
    format!("{label} (T{}, {})", tier.tier, tier.mod_id)
}

fn origin_mismatch_warning(
    raw_candidates: &[(&WandModFamilyDto, &WandModTierDto, Vec<i32>)],
    check_desecrated: bool,
) -> Option<Vec<String>> {
    let essence_only: Vec<String> = raw_candidates
        .iter()
        .filter(|(_, t, _)| t.is_essence_only)
        .map(|(f, t, _)| {
            format!(
                "Мод из эссенции/сплава без тега (crafted): {}",
                format_ambiguous_candidate_label(f, t)
            )
        })
        .collect();
    if !essence_only.is_empty() {
        return Some(essence_only);
    }
    if check_desecrated {
        let desec_only: Vec<String> = raw_candidates
            .iter()
            .filter(|(_, t, _)| t.is_desecrated)
            .map(|(f, t, _)| {
                format!(
                    "Осквернённый мод без тега (desecrated): {}",
                    format_ambiguous_candidate_label(f, t)
                )
            })
            .collect();
        if !desec_only.is_empty() {
            return Some(desec_only);
        }
    }
    None
}

#[allow(clippy::too_many_lines)]
fn resolve_mod_candidates<'a>(
    raw_candidates: Vec<(&'a WandModFamilyDto, &'a WandModTierDto, Vec<i32>)>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
    header: ModHeaderHint<'_>,
    strict_tiers: bool,
) -> LineMatch<'a> {
    if raw_candidates.is_empty() {
        return LineMatch::Unmatched;
    }

    let mut filtered: Vec<(&'a WandModFamilyDto, &'a WandModTierDto, Vec<i32>)> = match origin {
        ModOriginFilter::Any => raw_candidates,
        ModOriginFilter::Crafted => raw_candidates
            .into_iter()
            .filter(|(_, t, _)| t.is_essence_only)
            .collect(),
        ModOriginFilter::Desecrated => {
            let non_ess: Vec<_> = raw_candidates
                .into_iter()
                .filter(|(_, t, _)| !t.is_essence_only)
                .collect();
            let unveiled: Vec<_> = non_ess
                .iter()
                .filter(|(_, t, _)| t.is_desecrated)
                .cloned()
                .collect();
            if unveiled.is_empty() {
                non_ess
                    .into_iter()
                    .filter(|(_, t, _)| t.can_desecrate)
                    .collect()
            } else {
                unveiled
            }
        }
        ModOriginFilter::Natural => {
            let natural: Vec<_> = raw_candidates
                .iter()
                .filter(|(_, t, _)| !t.is_essence_only && !t.is_desecrated)
                .cloned()
                .collect();
            if natural.is_empty() {
                return origin_mismatch_warning(&raw_candidates, true)
                    .map_or(LineMatch::Unmatched, LineMatch::Ambiguous);
            }
            natural
        }
        ModOriginFilter::FracturedNatural => {
            let natural: Vec<_> = raw_candidates
                .iter()
                .filter(|(_, t, _)| !t.is_essence_only && !t.is_desecrated)
                .cloned()
                .collect();
            if natural.is_empty() {
                let desec: Vec<_> = raw_candidates
                    .iter()
                    .filter(|(_, t, _)| !t.is_essence_only && t.is_desecrated)
                    .cloned()
                    .collect();
                if desec.is_empty() {
                    raw_candidates
                        .into_iter()
                        .filter(|(_, t, _)| t.is_essence_only)
                        .collect()
                } else {
                    desec
                }
            } else {
                natural
            }
        }
    };

    if filtered.is_empty() {
        return LineMatch::Unmatched;
    }

    filtered.sort_by(|(fa, ta, _), (fb, tb, _)| {
        (
            ta.is_essence_only,
            ta.tier,
            fa.mod_group,
            ta.mod_id.as_str(),
        )
            .cmp(&(
                tb.is_essence_only,
                tb.tier,
                fb.mod_group,
                tb.mod_id.as_str(),
            ))
    });
    let mut distinct: Vec<(&'a WandModFamilyDto, &'a WandModTierDto, Vec<i32>)> = Vec::new();
    for c in filtered {
        if !distinct
            .iter()
            .any(|(f, t, _)| f.mod_group == c.0.mod_group && t.mod_id == c.1.mod_id)
        {
            distinct.push(c);
        }
    }

    if let Some(want_slot) = header.slot {
        distinct.retain(|(f, _, _)| f.slot == want_slot);
    }

    if let Some(want_name) = header.name.map(str::trim).filter(|s| !s.is_empty()) {
        distinct.retain(|(_, t, _)| tier_matches_header_name(t, want_name));
    }

    if distinct.len() > 1
        && let Some(lv) = item_level
    {
        let ilvl_ok: Vec<_> = distinct
            .iter()
            .filter(|(_, t, _)| t.is_essence_only || t.ilvl_req <= lv)
            .cloned()
            .collect();
        if !ilvl_ok.is_empty() {
            distinct = ilvl_ok;
        }
    }

    match distinct.as_slice() {
        [] => LineMatch::Unmatched,
        [(fam, tier, nums)] => LineMatch::Matched(fam, tier, nums.clone()),
        many => {
            let first_group = many[0].0.mod_group;
            let same_group = many.iter().all(|(f, _, _)| f.mod_group == first_group);
            if same_group && !strict_tiers {
                LineMatch::Matched(many[0].0, many[0].1, many[0].2.clone())
            } else {
                LineMatch::Ambiguous(
                    many.iter()
                        .map(|(f, t, _)| format_ambiguous_candidate_label(f, t))
                        .collect(),
                )
            }
        }
    }
}

/// Returns `Some(quality)` iff a Breach Catalyst is active (`quality > 0`) and `fam` carries its tag bit.
fn family_catalyst_quality(
    fam: &WandModFamilyDto,
    catalyst: Option<(CatalystKind, u8)>,
) -> Option<u8> {
    let (cat, q) = catalyst?;
    (q > 0 && (infer_stat_tag_mask(fam) & cat.tag_bit()) != 0).then_some(q)
}

#[allow(clippy::too_many_arguments)]
fn match_hybrid_mod_pair_filtered<'a>(
    line_a: &str,
    line_b: &str,
    dto: &'a WandCatalogDto,
    base_id: Option<u16>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
    header: ModHeaderHint<'_>,
    enforce_ilvl: bool,
    strict_tiers: bool,
    catalyst: Option<(CatalystKind, u8)>,
) -> LineMatch<'a> {
    let hints_a = infer_stat_ids_from_mod_line(line_a);
    let hints_b = infer_stat_ids_from_mod_line(line_b);
    if hints_a.is_empty() || hints_b.is_empty() {
        return LineMatch::Unmatched;
    }
    let cleaned_a = strip_inline_roll_hints(line_a);
    let cleaned_b = strip_inline_roll_hints(line_b);
    let val_a = extract_integers(&cleaned_a).first().copied();
    let val_b = extract_integers(&cleaned_b).first().copied();

    let mut candidates: Vec<(&WandModFamilyDto, &WandModTierDto, Vec<i32>)> = Vec::new();
    for fam in &dto.families {
        let cat_q = family_catalyst_quality(fam, catalyst);
        for tier in &fam.tiers {
            if tier.stats.len() != 2 || !family_and_tier_match_base(fam, tier, base_id) {
                continue;
            }
            if enforce_ilvl
                && !tier.is_essence_only
                && item_level.is_some_and(|lv| tier.ilvl_req > lv)
            {
                continue;
            }
            let s0 = &tier.stats[0];
            let s1 = &tier.stats[1];
            let fits = |hints: &[&str], val: Option<i32>, st: &ModStatBound| -> bool {
                if !hints.contains(&st.stat_id.as_str()) {
                    return false;
                }
                let raw_lo = st.min.min(st.max);
                let raw_hi = st.min.max(st.max);
                let (lo, hi) = match cat_q {
                    Some(q) => scale_bounds_for_catalyst(raw_lo, raw_hi, q),
                    None => (raw_lo, raw_hi),
                };
                val.is_none_or(|v| v >= lo && v <= hi)
            };
            if fits(hints_a, val_a, s0) && fits(hints_b, val_b, s1) {
                let mut vals = Vec::new();
                if let Some(v) = val_a {
                    vals.push(v);
                }
                if let Some(v) = val_b {
                    vals.push(v);
                }
                candidates.push((fam, tier, vals));
            } else if fits(hints_b, val_b, s0) && fits(hints_a, val_a, s1) {
                let mut vals = Vec::new();
                if let Some(v) = val_b {
                    vals.push(v);
                }
                if let Some(v) = val_a {
                    vals.push(v);
                }
                candidates.push((fam, tier, vals));
            }
        }
    }

    resolve_mod_candidates(candidates, origin, item_level, header, strict_tiers)
}

/// Parses a single Trade2 mod line into `(mod_group, tier, rolled_value)` against `dto.families`.
enum LineMatch<'a> {
    Matched(&'a WandModFamilyDto, &'a WandModTierDto, Vec<i32>),
    Unmatched,
    Ambiguous(Vec<String>),
}

fn parse_leading_f64(s: &str) -> Option<(f64, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    if bytes.get(i) == Some(&b'-') {
        i += 1;
    }
    let digits_start = i;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if i == digits_start {
        return None;
    }
    if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    s[..i].parse::<f64>().ok().map(|v| (v, i))
}

fn strip_inline_roll_hints(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '(' {
            let prev_is_digit = out.chars().last().is_some_and(|c| c.is_ascii_digit());
            if prev_is_digit {
                let mut j = i + 1;
                let mut has_digit = false;
                let mut valid_hint = true;
                while j < chars.len() && chars[j] != ')' {
                    let c = chars[j];
                    if c.is_ascii_digit() {
                        has_digit = true;
                    } else if !matches!(c, '.' | '-' | '–' | '—' | '−' | '…' | '+' | ' ') {
                        valid_hint = false;
                        break;
                    }
                    j += 1;
                }
                if valid_hint && has_digit && j < chars.len() && chars[j] == ')' {
                    i = j + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn normalize_clipboard_line_for_match(raw: &str) -> String {
    const TAG_SUFFIXES: &[&str] = &[
        "(implicit)",
        "(собственный)",
        "(собственное)",
        "(enchant)",
        "(зачаровано)",
        "(зачарованное)",
        "(crafted)",
        "(ремесленное)",
        "(ремесленный)",
        "(создано)",
        "(fractured)",
        "(расколотое)",
        "(расколотый)",
        "(desecrated)",
        "(осквернённое)",
        "(оскверненный)",
        "(augmented)",
        "(усилено)",
        "(rune)",
        "(руна)",
    ];
    let mut s = raw.trim().to_lowercase();
    loop {
        let trimmed = s.trim_end();
        let mut stripped = false;
        for tag in TAG_SUFFIXES {
            if let Some(rest) = trimmed.strip_suffix(tag) {
                s = rest.trim_end().to_owned();
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    let no_hints = strip_inline_roll_hints(&s);
    let mut out = String::with_capacity(no_hints.len());
    let chars: Vec<char> = no_hints.chars().collect();
    let mut prev_ws = true;
    for (idx, &ch) in chars.iter().enumerate() {
        let mapped = match ch {
            '–' | '—' | '−' => '-',
            c if c.is_whitespace() => ' ',
            c => c,
        };
        if mapped == '+'
            && chars
                .get(idx + 1)
                .is_some_and(|next| next.is_ascii_digit() || *next == '#')
        {
            continue;
        }
        if mapped == ' ' {
            if !prev_ws {
                out.push(' ');
                prev_ws = true;
            }
        } else {
            out.push(mapped);
            prev_ws = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn normalize_csd_template(tmpl: &str) -> String {
    let mut replaced = String::with_capacity(tmpl.len());
    let chars: Vec<char> = tmpl.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '{' {
            let mut j = i + 1;
            let mut has_digit = false;
            while j < chars.len() && chars[j] != '}' {
                if chars[j].is_ascii_digit() {
                    has_digit = true;
                }
                j += 1;
            }
            if has_digit && j < chars.len() && chars[j] == '}' {
                replaced.push('#');
                i = j + 1;
                continue;
            }
        }
        replaced.push(chars[i]);
        i += 1;
    }
    normalize_clipboard_line_for_match(&replaced)
}

fn match_csd_template_captures(norm_tmpl: &str, norm_line: &str) -> Option<Vec<f64>> {
    if norm_tmpl.is_empty() {
        return None;
    }
    let segs: Vec<&str> = norm_tmpl.split('#').collect();
    if segs.len() == 1 {
        return (norm_line == segs[0]).then(Vec::new);
    }
    let mut rest = norm_line.strip_prefix(segs[0])?;
    let mut captures = Vec::with_capacity(segs.len() - 1);
    for seg in &segs[1..] {
        let (val, consumed) = parse_leading_f64(rest)?;
        captures.push(val);
        rest = rest[consumed..].strip_prefix(seg)?;
    }
    rest.is_empty().then_some(captures)
}

fn displayed_to_raw_stat(
    displayed: f64,
    tr: &StatDisplayTransform,
    st: &ModStatBound,
    catalyst_quality: Option<u8>,
) -> Option<i32> {
    let mut v = displayed - f64::from(tr.offset);
    if tr.negated {
        v = -v;
    }
    let scale_num = if tr.scale_num != 0 {
        f64::from(tr.scale_num)
    } else {
        1.0
    };
    let scale_den = if tr.scale_den != 0 {
        f64::from(tr.scale_den)
    } else if tr.divisor.is_finite() && tr.divisor > 0.0 {
        tr.divisor
    } else {
        1.0
    };
    let raw_f = v * scale_den / scale_num;
    if !raw_f.is_finite() {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    let raw = raw_f.round() as i32;
    let raw_lo = st.min.min(st.max);
    let raw_hi = st.min.max(st.max);
    let (lo, hi) = match catalyst_quality {
        Some(q) if q > 0 => scale_bounds_for_catalyst(raw_lo, raw_hi, q),
        _ => (raw_lo, raw_hi),
    };
    let tol = if tr.scale_den > 100 {
        tr.scale_den / 200
    } else {
        0
    };
    if raw >= lo.saturating_sub(tol) && raw <= hi.saturating_add(tol) {
        Some(raw.clamp(lo, hi))
    } else {
        None
    }
}

fn resolve_tier_visible_stats<'a>(
    tier: &'a WandModTierDto,
    desc: &'a ModDisplayInfo,
) -> Vec<(&'a ModStatBound, StatDisplayTransform)> {
    let mut out = Vec::with_capacity(tier.stats.len());
    for (idx, st) in tier.stats.iter().enumerate() {
        let tr = desc
            .stats_display
            .get(idx)
            .filter(|d| d.stat_id == st.stat_id)
            .or_else(|| desc.stats_display.iter().find(|d| d.stat_id == st.stat_id))
            .cloned()
            .unwrap_or_else(|| StatDisplayTransform {
                stat_id: st.stat_id.clone(),
                ..StatDisplayTransform::default()
            });
        if !tr.is_flag {
            out.push((st, tr));
        }
    }
    out
}

fn match_tier_against_csd_single(
    norm_line: &str,
    tier: &WandModTierDto,
    desc: &ModDisplayInfo,
    catalyst_quality: Option<u8>,
) -> Option<Vec<i32>> {
    if desc.is_fallback || desc.template_en.contains(" / ") || desc.template_ru.contains(" / ") {
        return None;
    }
    let captures = [desc.template_en.as_str(), desc.template_ru.as_str()]
        .into_iter()
        .filter(|t| !t.trim().is_empty())
        .find_map(|tmpl| {
            let norm_tmpl = normalize_csd_template(tmpl);
            match_csd_template_captures(&norm_tmpl, norm_line)
        })?;
    let visible = resolve_tier_visible_stats(tier, desc);
    if captures.len() != visible.len() {
        return None;
    }
    let mut raw_vals = Vec::with_capacity(captures.len());
    for (val, (st, tr)) in captures.into_iter().zip(visible.iter()) {
        raw_vals.push(displayed_to_raw_stat(val, tr, st, catalyst_quality)?);
    }
    Some(raw_vals)
}

#[allow(clippy::too_many_arguments)]
fn match_single_mod_line_by_header_name<'a>(
    line: &str,
    dto: &'a WandCatalogDto,
    base_id: Option<u16>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
    header: ModHeaderHint<'_>,
    strict_tiers: bool,
    catalyst: Option<(CatalystKind, u8)>,
) -> LineMatch<'a> {
    let Some(want_name) = header.name else {
        return LineMatch::Unmatched;
    };
    let cleaned = strip_inline_roll_hints(line);
    let nums = extract_integers(&cleaned);
    let mut candidates: Vec<(&WandModFamilyDto, &WandModTierDto, Vec<i32>)> = Vec::new();
    for fam in &dto.families {
        if header.slot.is_some_and(|want| fam.slot != want) {
            continue;
        }
        let cat_q = family_catalyst_quality(fam, catalyst);
        let bounds_for = |st: &ModStatBound| -> (i32, i32) {
            let raw_lo = st.min.min(st.max);
            let raw_hi = st.min.max(st.max);
            match cat_q {
                Some(q) => scale_bounds_for_catalyst(raw_lo, raw_hi, q),
                None => (raw_lo, raw_hi),
            }
        };
        for tier in &fam.tiers {
            if !family_and_tier_match_base(fam, tier, base_id)
                || !tier_matches_header_name(tier, want_name)
                || tier.stats.is_empty()
            {
                continue;
            }
            if tier.stats.len() == 1 {
                let (lo, hi) = bounds_for(&tier.stats[0]);
                if nums.first().is_none_or(|&v| v >= lo && v <= hi) {
                    candidates.push((fam, tier, nums.clone()));
                }
            } else if nums.len() == tier.stats.len()
                && tier.stats.iter().zip(nums.iter()).all(|(st, &v)| {
                    let (lo, hi) = bounds_for(st);
                    v >= lo && v <= hi
                })
            {
                candidates.push((fam, tier, nums.clone()));
            }
        }
    }
    resolve_mod_candidates(candidates, origin, item_level, header, strict_tiers)
}

#[allow(clippy::too_many_arguments)]
fn match_single_mod_line_with_csd<'a>(
    line: &str,
    dto: &'a WandCatalogDto,
    mod_descriptions: Option<&BTreeMap<String, ModDisplayInfo>>,
    base_id: Option<u16>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
    header: ModHeaderHint<'_>,
    strict_tiers: bool,
    catalyst: Option<(CatalystKind, u8)>,
) -> LineMatch<'a> {
    if let Some(descs) = mod_descriptions
        && !descs.is_empty()
    {
        let norm_line = normalize_clipboard_line_for_match(line);
        let mut csd_candidates: Vec<(&WandModFamilyDto, &WandModTierDto, Vec<i32>)> = Vec::new();
        for fam in &dto.families {
            let cat_q = family_catalyst_quality(fam, catalyst);
            for tier in &fam.tiers {
                if !family_and_tier_match_base(fam, tier, base_id) {
                    continue;
                }
                if let Some(desc) = descs.get(&tier.mod_id)
                    && let Some(raw_vals) =
                        match_tier_against_csd_single(&norm_line, tier, desc, cat_q)
                {
                    csd_candidates.push((fam, tier, raw_vals));
                }
            }
        }
        if !csd_candidates.is_empty() {
            let resolved =
                resolve_mod_candidates(csd_candidates, origin, item_level, header, strict_tiers);
            if !matches!(resolved, LineMatch::Unmatched) {
                return resolved;
            }
        }
    }
    let fallback = match_single_mod_line_filtered(
        line,
        dto,
        base_id,
        origin,
        item_level,
        header,
        strict_tiers,
        catalyst,
    );
    if !matches!(fallback, LineMatch::Unmatched) {
        return fallback;
    }
    match_single_mod_line_by_header_name(
        line,
        dto,
        base_id,
        origin,
        item_level,
        header,
        strict_tiers,
        catalyst,
    )
}

#[allow(clippy::too_many_arguments)]
fn match_hybrid_mod_pair_with_csd<'a>(
    line_a: &str,
    line_b: &str,
    dto: &'a WandCatalogDto,
    mod_descriptions: Option<&BTreeMap<String, ModDisplayInfo>>,
    base_id: Option<u16>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
    header: ModHeaderHint<'_>,
    enforce_ilvl: bool,
    strict_tiers: bool,
    catalyst: Option<(CatalystKind, u8)>,
) -> LineMatch<'a> {
    if let Some(descs) = mod_descriptions
        && !descs.is_empty()
    {
        let norm_a = normalize_clipboard_line_for_match(line_a);
        let norm_b = normalize_clipboard_line_for_match(line_b);
        let mut candidates: Vec<(&WandModFamilyDto, &WandModTierDto, Vec<i32>)> = Vec::new();
        for fam in &dto.families {
            let cat_q = family_catalyst_quality(fam, catalyst);
            for tier in &fam.tiers {
                if !family_and_tier_match_base(fam, tier, base_id) {
                    continue;
                }
                if enforce_ilvl
                    && !tier.is_essence_only
                    && item_level.is_some_and(|lv| tier.ilvl_req > lv)
                {
                    continue;
                }
                let Some(desc) = descs.get(&tier.mod_id).filter(|d| !d.is_fallback) else {
                    continue;
                };
                let visible = resolve_tier_visible_stats(tier, desc);
                for tmpl in [desc.template_en.as_str(), desc.template_ru.as_str()] {
                    let Some((p0, p1)) = tmpl.split_once(" / ") else {
                        continue;
                    };
                    if p1.contains(" / ") {
                        continue;
                    }
                    let t0 = normalize_csd_template(p0);
                    let t1 = normalize_csd_template(p1);
                    let caps = match_csd_template_captures(&t0, &norm_a)
                        .and_then(|mut ca| {
                            let cb = match_csd_template_captures(&t1, &norm_b)?;
                            ca.extend(cb);
                            Some(ca)
                        })
                        .or_else(|| {
                            let mut ca = match_csd_template_captures(&t0, &norm_b)?;
                            let cb = match_csd_template_captures(&t1, &norm_a)?;
                            ca.extend(cb);
                            Some(ca)
                        });
                    if let Some(captures) = caps
                        && captures.len() == visible.len()
                    {
                        let raw_vals: Option<Vec<i32>> = captures
                            .into_iter()
                            .zip(visible.iter())
                            .map(|(v, (st, tr))| displayed_to_raw_stat(v, tr, st, cat_q))
                            .collect();
                        if let Some(raw_vals) = raw_vals {
                            candidates.push((fam, tier, raw_vals));
                            break;
                        }
                    }
                }
            }
        }
        if !candidates.is_empty() {
            let resolved =
                resolve_mod_candidates(candidates, origin, item_level, header, strict_tiers);
            if !matches!(resolved, LineMatch::Unmatched) {
                return resolved;
            }
        }
    }
    match_hybrid_mod_pair_filtered(
        line_a,
        line_b,
        dto,
        base_id,
        origin,
        item_level,
        header,
        enforce_ilvl,
        strict_tiers,
        catalyst,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn find_matching_hybrid_families_for_pair<'a>(
    a: &MatchedClipboardAffix,
    b: &MatchedClipboardAffix,
    dto: &'a WandCatalogDto,
    mod_descriptions: Option<&BTreeMap<String, ModDisplayInfo>>,
    base_id: Option<u16>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
    catalyst: Option<(CatalystKind, u8)>,
) -> Vec<&'a WandModFamilyDto> {
    let mut matched_families: Vec<&'a WandModFamilyDto> = Vec::new();
    let mut push_unique = |fam: &'a WandModFamilyDto| {
        if !matched_families
            .iter()
            .any(|existing| existing.mod_group == fam.mod_group)
        {
            matched_families.push(fam);
        }
    };

    // 1. Check CSD two-line (`" / "`) hybrid templates first (covers arbitrary multi-stat hybrids).
    if let Some(descs) = mod_descriptions
        && !descs.is_empty()
    {
        let norm_a = normalize_clipboard_line_for_match(&a.raw_text);
        let norm_b = normalize_clipboard_line_for_match(&b.raw_text);
        for fam in &dto.families {
            if fam.mod_group == a.mod_group || fam.mod_group == b.mod_group {
                continue;
            }
            let cat_q = family_catalyst_quality(fam, catalyst);
            for tier in &fam.tiers {
                if !hybrid_tier_matches_filter(fam, tier, base_id, origin, item_level) {
                    continue;
                }
                let Some(desc) = descs.get(&tier.mod_id).filter(|d| !d.is_fallback) else {
                    continue;
                };
                let visible = resolve_tier_visible_stats(tier, desc);
                let matched_csd = [desc.template_en.as_str(), desc.template_ru.as_str()]
                    .into_iter()
                    .any(|tmpl| {
                        let Some((p0, p1)) = tmpl.split_once(" / ") else {
                            return false;
                        };
                        if p1.contains(" / ") {
                            return false;
                        }
                        let t0 = normalize_csd_template(p0);
                        let t1 = normalize_csd_template(p1);
                        let caps = match_csd_template_captures(&t0, &norm_a)
                            .and_then(|mut ca| {
                                let cb = match_csd_template_captures(&t1, &norm_b)?;
                                ca.extend(cb);
                                Some(ca)
                            })
                            .or_else(|| {
                                let mut ca = match_csd_template_captures(&t0, &norm_b)?;
                                let cb = match_csd_template_captures(&t1, &norm_a)?;
                                ca.extend(cb);
                                Some(ca)
                            });
                        let Some(captures) = caps else {
                            return false;
                        };
                        captures.len() == visible.len()
                            && captures
                                .into_iter()
                                .zip(visible.iter())
                                .all(|(v, (st, tr))| {
                                    displayed_to_raw_stat(v, tr, st, cat_q).is_some()
                                })
                    });
                if matched_csd {
                    push_unique(fam);
                    break;
                }
            }
        }
    }

    // 2. Direct stat-union check using already-resolved single-mod stat IDs & raw rolled values
    // (works even when `.csd` is absent, e.g. fallback catalogs or synthetic fixtures).
    let tier_a = dto
        .families
        .iter()
        .find(|f| f.mod_group == a.mod_group)
        .and_then(|f| f.tiers.iter().find(|t| t.mod_id == a.mod_id));
    let tier_b = dto
        .families
        .iter()
        .find(|f| f.mod_group == b.mod_group)
        .and_then(|f| f.tiers.iter().find(|t| t.mod_id == b.mod_id));
    if let (Some(ta), Some(tb)) = (tier_a, tier_b) {
        let mut expected: Vec<(&str, i32)> = Vec::with_capacity(ta.stats.len() + tb.stats.len());
        let mut complete = !ta.stats.is_empty() && !tb.stats.is_empty();
        for (st, &val) in ta.stats.iter().zip(a.rolled_values.iter()) {
            expected.push((st.stat_id.as_str(), val));
        }
        if ta.stats.len() != a.rolled_values.len() {
            complete = false;
        }
        for (st, &val) in tb.stats.iter().zip(b.rolled_values.iter()) {
            expected.push((st.stat_id.as_str(), val));
        }
        if tb.stats.len() != b.rolled_values.len() {
            complete = false;
        }
        if complete && expected.len() >= 2 {
            for fam in &dto.families {
                if fam.mod_group == a.mod_group || fam.mod_group == b.mod_group {
                    continue;
                }
                let cat_q = family_catalyst_quality(fam, catalyst);
                let matches_any_tier = fam.tiers.iter().any(|ht| {
                    if ht.stats.len() != expected.len()
                        || !hybrid_tier_matches_filter(fam, ht, base_id, origin, item_level)
                    {
                        return false;
                    }
                    let mut used = vec![false; ht.stats.len()];
                    expected.iter().all(|&(stat_id, val)| {
                        for (idx, hs) in ht.stats.iter().enumerate() {
                            if !used[idx] && hs.stat_id == stat_id {
                                let raw_lo = hs.min.min(hs.max);
                                let raw_hi = hs.min.max(hs.max);
                                let (lo, hi) = match cat_q {
                                    Some(q) => scale_bounds_for_catalyst(raw_lo, raw_hi, q),
                                    None => (raw_lo, raw_hi),
                                };
                                if val >= lo && val <= hi {
                                    used[idx] = true;
                                    return true;
                                }
                            }
                        }
                        false
                    })
                });
                if matches_any_tier {
                    push_unique(fam);
                }
            }
        }
    }

    matched_families
}

fn match_single_mod_line<'a>(
    line: &str,
    dto: &'a WandCatalogDto,
    strict_tiers: bool,
) -> LineMatch<'a> {
    match_single_mod_line_filtered(
        line,
        dto,
        None,
        ModOriginFilter::Any,
        None,
        ModHeaderHint::default(),
        strict_tiers,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn match_single_mod_line_filtered<'a>(
    line: &str,
    dto: &'a WandCatalogDto,
    base_id: Option<u16>,
    origin: ModOriginFilter,
    item_level: Option<u8>,
    header: ModHeaderHint<'_>,
    strict_tiers: bool,
    catalyst: Option<(CatalystKind, u8)>,
) -> LineMatch<'a> {
    let cleaned = strip_inline_roll_hints(line);
    let nums = extract_integers(&cleaned);
    let stat_hints = infer_stat_ids_from_mod_line(line);
    if stat_hints.is_empty() {
        return LineMatch::Unmatched;
    }

    let mut candidates: Vec<(&WandModFamilyDto, &WandModTierDto, Vec<i32>)> = Vec::new();
    for fam in &dto.families {
        if !stat_hints.contains(&fam.primary_stat_id.as_str()) {
            continue;
        }
        let cat_q = family_catalyst_quality(fam, catalyst);
        for tier in &fam.tiers {
            if tier.stats.len() != 1 || !family_and_tier_match_base(fam, tier, base_id) {
                continue;
            }
            if let Some(st) = tier.stats.first() {
                let raw_lo = st.min.min(st.max);
                let raw_hi = st.min.max(st.max);
                let (lo, hi) = match cat_q {
                    Some(q) => scale_bounds_for_catalyst(raw_lo, raw_hi, q),
                    None => (raw_lo, raw_hi),
                };
                if let Some(&v) = nums.first() {
                    if v >= lo && v <= hi {
                        candidates.push((fam, tier, nums.clone()));
                    }
                } else {
                    candidates.push((fam, tier, nums.clone()));
                }
            }
        }
    }

    resolve_mod_candidates(candidates, origin, item_level, header, strict_tiers)
}

/// Parses all explicit, fractured, desecrated, and crafted mod lines on a fetched Trade2 listing
/// into grouped catalog affixes (`CurrentAffixInput`), honoring `extended.hashes` group indices
/// and newline-joined hybrid mods.
///
/// Returns `None` if the listing is unidentified or any line / multi-line hybrid group cannot be
/// unambiguously resolved against `dto`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn parse_trade_listing_affixes(
    listing: &poe2_market::TradeListingPreview,
    dto: &WandCatalogDto,
) -> Option<Vec<CurrentAffixInput>> {
    if !listing.identified {
        return None;
    }
    let mut parsed_affixes: Vec<CurrentAffixInput> = Vec::new();
    let parse_group = |lines: &[String],
                       mod_groups: &[Vec<usize>],
                       crafted_flags: &[bool],
                       prov: Provenance,
                       out: &mut Vec<CurrentAffixInput>|
     -> bool {
        let mut flat: Vec<(String, Option<&[usize]>, bool)> = Vec::with_capacity(lines.len());
        for (raw_idx, raw) in lines.iter().enumerate() {
            let clean = clean_trade2_mod_markup(raw);
            if clean.is_empty() {
                continue;
            }
            let grp_opt = mod_groups
                .get(raw_idx)
                .map(Vec::as_slice)
                .filter(|g| !g.is_empty());
            let line_crafted = crafted_flags.get(raw_idx).copied().unwrap_or(false);
            if clean.contains('\n') {
                let sub: Vec<&str> = clean
                    .lines()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                if sub.len() == 2 {
                    let Some((fam, tier, rolled)) =
                        match_hybrid_mod_pair(sub[0], sub[1], dto, true)
                    else {
                        return false;
                    };
                    out.push(CurrentAffixInput {
                        mod_group: fam.mod_group,
                        tier: tier.tier,
                        roll_class: 0,
                        provenance: prov,
                        rolled_value: rolled,
                        is_crafted: prov == Provenance::Essence
                            || tier.is_essence_only
                            || line_crafted,
                        special: AffixSpecial::None,
                        slot: Some(fam.slot),
                    });
                    continue;
                }
                if sub.len() > 2 {
                    return false;
                }
                if let Some(&single) = sub.first() {
                    flat.push((single.to_owned(), grp_opt, line_crafted));
                }
            } else {
                flat.push((clean, grp_opt, line_crafted));
            }
        }

        let mut gid_counts: HashMap<usize, usize> = HashMap::new();
        for (_, grp, _) in &flat {
            if let Some(g) = grp {
                for &id in *g {
                    *gid_counts.entry(id).or_insert(0) += 1;
                }
            }
        }

        let mut used = vec![false; flat.len()];

        // Only merge two separate lines into a hybrid mod when Trade2 `extended` provenance
        // explicitly confirms both lines share the same underlying mod index (single `\n`-joined
        // mod entries are already handled directly above).
        let should_merge_pair = |a: usize, b: usize| -> bool {
            matches!(
                (flat[a].1, flat[b].1),
                (Some(ga), Some(gb)) if ga.iter().any(|id| gb.contains(id))
            )
        };

        // Pass A: combine adjacent confirmed multi-line hybrid pairs.
        let mut i = 0usize;
        while i + 1 < flat.len() {
            if !used[i]
                && !used[i + 1]
                && should_merge_pair(i, i + 1)
                && let Some((fam, tier, rolled)) =
                    match_hybrid_mod_pair(&flat[i].0, &flat[i + 1].0, dto, true)
            {
                used[i] = true;
                used[i + 1] = true;
                out.push(CurrentAffixInput {
                    mod_group: fam.mod_group,
                    tier: tier.tier,
                    roll_class: 0,
                    provenance: prov,
                    rolled_value: rolled,
                    is_crafted: prov == Provenance::Essence
                        || tier.is_essence_only
                        || flat[i].2
                        || flat[i + 1].2,
                    special: AffixSpecial::None,
                    slot: Some(fam.slot),
                });
                i += 2;
                continue;
            }
            i += 1;
        }

        // Pass B: combine non-adjacent confirmed multi-line hybrid pairs (Trade2 may sort
        // `explicitMods` by stat display order rather than mod grouping).
        for a in 0..flat.len() {
            if used[a] {
                continue;
            }
            for b in (a + 1)..flat.len() {
                if used[b] || !should_merge_pair(a, b) {
                    continue;
                }
                if let Some((fam, tier, rolled)) =
                    match_hybrid_mod_pair(&flat[a].0, &flat[b].0, dto, true)
                {
                    used[a] = true;
                    used[b] = true;
                    out.push(CurrentAffixInput {
                        mod_group: fam.mod_group,
                        tier: tier.tier,
                        roll_class: 0,
                        provenance: prov,
                        rolled_value: rolled,
                        is_crafted: prov == Provenance::Essence
                            || tier.is_essence_only
                            || flat[a].2
                            || flat[b].2,
                        special: AffixSpecial::None,
                        slot: Some(fam.slot),
                    });
                    break;
                }
            }
        }

        // PoE 2 items can only have 1 Fractured mod; ungrouped multi-line fractured entries
        // are hybrid/malformed and must never be split into separate single-stat fractured mods.
        if prov == Provenance::Fractured && flat.len() > 1 && used.iter().any(|&u| !u) {
            return false;
        }

        // Pass C: parse all remaining unconsumed lines strictly as single-stat mods.
        // Any line belonging to a multi-line `extended.hashes` group that failed hybrid matching
        // MUST be rejected rather than falling back to pure single-stat parsing.
        for (idx, (line, grp, line_crafted)) in flat.iter().enumerate() {
            if used[idx] {
                continue;
            }
            if grp.is_some_and(|g| {
                g.iter()
                    .any(|id| gid_counts.get(id).copied().unwrap_or(0) > 1)
            }) {
                return false;
            }
            match match_single_mod_line(line, dto, true) {
                LineMatch::Matched(fam, tier, nums) => {
                    out.push(CurrentAffixInput {
                        mod_group: fam.mod_group,
                        tier: tier.tier,
                        roll_class: 0,
                        provenance: prov,
                        rolled_value: nums.first().copied(),
                        is_crafted: prov == Provenance::Essence
                            || tier.is_essence_only
                            || *line_crafted,
                        special: AffixSpecial::None,
                        slot: Some(fam.slot),
                    });
                }
                LineMatch::Unmatched | LineMatch::Ambiguous(_) => return false,
            }
        }
        true
    };
    if !parse_group(
        &listing.fractured_mods,
        &listing.fractured_mod_groups,
        &listing.fractured_mod_crafted,
        Provenance::Fractured,
        &mut parsed_affixes,
    ) || !parse_group(
        &listing.desecrated_mods,
        &listing.desecrated_mod_groups,
        &[],
        Provenance::Desecrated,
        &mut parsed_affixes,
    ) || !parse_group(
        &listing.crafted_mods,
        &listing.crafted_mod_groups,
        &[],
        Provenance::Essence,
        &mut parsed_affixes,
    ) || !parse_group(
        &listing.explicit_mods,
        &listing.explicit_mod_groups,
        &[],
        Provenance::Normal,
        &mut parsed_affixes,
    ) {
        return None;
    }
    Some(parsed_affixes)
}

/// Verifies that a fetched Trade2 listing satisfies every expected starter affix requirement
/// against `dto`: exact catalog `family_key` (preventing hybrid mods from matching pure mods),
/// `slot`, `min_tier..=max_tier`, primary `roll_min..=roll_max`, exact `provenance`, and
/// `is_crafted` status. Also rejects any listing containing unexpected Desecrated, Fractured,
/// or Crafted/Essence mods that consume craft slots absent from the modeled starter.
///
/// Listings whose grouped affixes cannot be unambiguously confirmed against `dto` are rejected.
#[must_use]
pub fn listing_matches_expected_affixes(
    listing: &poe2_market::TradeListingPreview,
    expected_affixes: &[ExpectedTradeAffixDto],
    dto: &WandCatalogDto,
) -> bool {
    if expected_affixes.is_empty() {
        return true;
    }
    let Some(parsed) = parse_trade_listing_affixes(listing, dto) else {
        return false;
    };
    let expects_any_fractured = expected_affixes
        .iter()
        .any(|e| e.require_fractured || e.expected_provenance == Some(Provenance::Fractured));
    if listing.fractured && !expects_any_fractured {
        return false;
    }
    let mut used = vec![false; parsed.len()];
    for exp in expected_affixes {
        let expected_prov = exp.expected_provenance.unwrap_or(if exp.require_fractured {
            Provenance::Fractured
        } else {
            Provenance::Normal
        });
        if exp.require_fractured && expected_prov != Provenance::Fractured {
            return false;
        }
        let mut matched_idx = None;
        for (idx, aff) in parsed.iter().enumerate() {
            if used[idx] {
                continue;
            }
            let Some(fam) = dto.families.iter().find(|f| f.mod_group == aff.mod_group) else {
                continue;
            };
            if fam.family_key != exp.family_key || fam.slot != exp.slot {
                continue;
            }
            if aff.provenance != expected_prov || aff.is_crafted != exp.expected_is_crafted {
                continue;
            }
            if aff.tier < exp.min_tier || aff.tier > exp.max_tier {
                continue;
            }
            if let Some(rmin) = exp.roll_min
                && aff.rolled_value.is_none_or(|v| v < rmin)
            {
                continue;
            }
            if let Some(rmax) = exp.roll_max
                && aff.rolled_value.is_none_or(|v| v > rmax)
            {
                continue;
            }
            matched_idx = Some(idx);
            break;
        }
        let Some(idx) = matched_idx else {
            return false;
        };
        used[idx] = true;
    }
    // Reject any unmatched mod that carries special provenance (Desecrated/Fractured/Essence)
    // or crafted status, consuming a craft/special slot absent from the modeled starter.
    !parsed
        .iter()
        .enumerate()
        .any(|(idx, aff)| !used[idx] && (aff.provenance != Provenance::Normal || aff.is_crafted))
}

/// Verified Trade2 listing converted into a concrete one-shot offer along with its exact base,
/// actual `ilvl`, and whether its crafting pool matches the Phase 1 winning `(base, ilvl)`.
#[derive(Clone, Debug)]
pub struct ParsedTradeOffer {
    pub offer: CustomEntryOfferInput,
    pub base_id: u16,
    pub ilvl: u8,
    pub matches_target_pool: bool,
    pub listing_item: CurrentItemInput,
}

/// Converts a real Trade2 [`TradeListingPreview`] into a verified one-shot (`repeatable: false`)
/// [`ParsedTradeOffer`] using its actual price, actual base, actual `ilvl`, and strictly parsed
/// unambiguous mods.
///
/// - Rejects unidentified, unpriced, unique, or unknown-base listings (never substituting a wrong base).
/// - Rejects `corrupted` or `mirrored` listings for [`EntryBaseKind::PartialBase`].
/// - Enforces the FULL `GoalSpec::is_satisfied` predicate for [`EntryBaseKind::FinishedItem`].
#[must_use]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn parse_trade_listing_to_offer(
    listing: &TradeListingPreview,
    kind: EntryBaseKind,
    offer_id: &str,
    label_en: &str,
    label_ru: &str,
    selected_base_id: u16,
    target_ilvl: u8,
    req: &SolveRequest,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    dto: &WandCatalogDto,
) -> Option<ParsedTradeOffer> {
    if !listing.identified || listing.ilvl == 0 {
        return None;
    }
    if kind == EntryBaseKind::PartialBase && (listing.corrupted || listing.mirrored) {
        return None;
    }
    let price_ex = trade_price_to_exalted(listing.price.as_ref()?, prices)?;

    // Require an EXACT base match in catalog (never silently substitute an unrelated base!).
    let matched_base = dto.bases.iter().find(|b| {
        b.name_en.eq_ignore_ascii_case(listing.base_type.trim())
            || b.name_ru.eq_ignore_ascii_case(listing.base_type.trim())
    })?;
    let effective_base_id = matched_base.base_id;

    // Respect explicit user base restrictions if specified.
    if !req.allowed_base_keys.is_empty()
        && !req.allowed_base_keys.iter().any(|k| {
            let kt = k.trim();
            matched_base.id == kt || matched_base.name_en.eq_ignore_ascii_case(kt)
        })
    {
        return None;
    }
    if !req.allowed_base_ids.is_empty() && !req.allowed_base_ids.contains(&effective_base_id) {
        return None;
    }

    // Parse all actual explicit/fractured/desecrated mods on the listing strictly (rejecting
    // ambiguous overlapping tiers so GoalSpec never evaluates a wrongly tiered item).
    let parsed_affixes = parse_trade_listing_affixes(listing, dto)?;

    let rarity = match listing.rarity.trim().to_ascii_lowercase().as_str() {
        "normal" => Rarity::Normal,
        "magic" => Rarity::Magic,
        "unique" => return None,
        _ => Rarity::Rare,
    };

    let max_class_sockets = item_class_max_augment_sockets(&dto.item_class_id);
    let supports_astrid_class = max_class_sockets > 0;
    let listing_astrid_socketed = supports_astrid_class && listing.astrid_socketed;
    let listing_has_open_socket =
        supports_astrid_class && !listing_astrid_socketed && listing.has_usable_augment_socket;
    let listing_can_add_socket = supports_astrid_class
        && !listing_astrid_socketed
        && !listing.corrupted
        && listing.augment_sockets < max_class_sockets;

    let listing_item = CurrentItemInput {
        rarity,
        base_id: Some(effective_base_id),
        ilvl: Some(listing.ilvl),
        affixes: parsed_affixes.clone(),
        corrupted: listing.corrupted,
        mirrored: listing.mirrored,
        astrid_socketed: listing_astrid_socketed,
        has_open_augment_socket: listing_has_open_socket,
        can_add_augment_socket: listing_can_add_socket,
        quality: 0,
        catalyst_type: None,
        augment_socket_slots: None,
        lock_seed: None,
    };

    // Build goal/pool for this listing's actual base & actual ilvl and verify strictly.
    let mut check_req = req.clone();
    check_req.current_item = Some(listing_item.clone());
    check_req.auto_ilvl = false;
    check_req.auto_base = false;
    check_req.entry_offers.clear();

    let (pool, _) = build_solve_inputs_for_base_at_ilvl(
        &check_req,
        effective_base_id,
        Some(listing.ilvl),
        catalog,
        weights,
        prices,
        dto,
    )
    .ok()?;

    let curr_key = pool.current_item?;
    let matches_target_pool = if kind == EntryBaseKind::FinishedItem {
        // Finished item MUST satisfy the full GoalSpec (all required + K-of-N + min_roll_value)!
        if !pool.goal.is_satisfied(curr_key, &pool.current_item_affixes) {
            return None;
        }
        true
    } else {
        effective_base_id == selected_base_id && listing.ilvl == target_ilvl
    };

    let div_rate = prices.divine_to_exalted.max(1.0);
    let price_tag = if price_ex >= div_rate * 0.5 {
        format!("{:.2} Div", price_ex / div_rate)
    } else {
        format!("{price_ex:.0} Ex")
    };

    let offer = CustomEntryOfferInput {
        id: offer_id.to_owned(),
        name_en: format!(
            "{label_en} ({}, ilvl {}, {price_tag})",
            matched_base.name_en, listing.ilvl
        ),
        name_ru: format!(
            "{label_ru} ({}, ilvl {}, {price_tag})",
            matched_base.name_ru, listing.ilvl
        ),
        kind,
        rarity,
        base_name: if kind == EntryBaseKind::FinishedItem {
            None
        } else {
            Some(matched_base.name_en.clone())
        },
        ilvl: Some(listing.ilvl),
        affixes: parsed_affixes,
        price_ex,
        repeatable: false,
        astrid_socketed: listing_astrid_socketed,
        has_open_augment_socket: listing_has_open_socket,
        can_add_augment_socket: listing_can_add_socket,
        corrupted: listing.corrupted,
        mirrored: listing.mirrored,
    };

    Some(ParsedTradeOffer {
        offer,
        base_id: effective_base_id,
        ilvl: listing.ilvl,
        matches_target_pool,
        listing_item,
    })
}

#[allow(clippy::too_many_lines)]
fn collect_roll_thresholds(req: &SolveRequest, dto: &WandCatalogDto) -> HashMap<u16, Vec<i32>> {
    let expanded_req = expand_solve_request_equivalents(req, dto);
    let req = expanded_req.as_ref();
    let mut roll_thresholds: HashMap<u16, Vec<i32>> = HashMap::new();
    let all_reqs: Vec<&SolveModReqInput> = req
        .required
        .iter()
        .chain(req.groups.iter().flat_map(|g| g.requirements.iter()))
        .collect();
    let mut sanctify_active = req.allow_sanctification;
    for r in &all_reqs {
        if let Some(v) = r.min_roll_value {
            roll_thresholds.entry(r.mod_group).or_default().push(v);
            if !sanctify_active
                && let Some(dto_fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group)
            {
                let min_t = r.min_tier.max(1);
                let max_t = r.max_tier.max(min_t);
                if dto_fam
                    .tiers
                    .iter()
                    .filter(|t| t.tier >= min_t && t.tier <= max_t)
                    .filter_map(|t| t.stats.first())
                    .any(|s| {
                        let hi = s.min.max(s.max);
                        v > hi && v <= sanctify_max_roll(hi)
                    })
                {
                    sanctify_active = true;
                }
            }
        }
    }
    if sanctify_active {
        for r in &all_reqs {
            let Some(target_min) = r.min_roll_value else {
                continue;
            };
            let Some(dto_fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
                continue;
            };
            let min_t = r.min_tier.max(1);
            let max_t = r.max_tier.max(min_t);
            for dto_tier in dto_fam
                .tiers
                .iter()
                .filter(|t| t.tier >= min_t && t.tier <= max_t)
            {
                let Some(stat) = dto_tier.stats.first() else {
                    continue;
                };
                let tier_min = stat.min.min(stat.max);
                let tier_max = stat.min.max(stat.max);
                if let Some(min_pre) = sanctify_min_pre_roll(tier_min, tier_max, target_min)
                    && min_pre > tier_min
                    && min_pre <= tier_max
                {
                    roll_thresholds
                        .entry(r.mod_group)
                        .or_default()
                        .push(min_pre);
                }
            }
        }
        // Split any known explicit `current_item` roll `r` into its own exact singleton bucket
        // `[r, r]` so Sanctification evaluates `P(round(r * m) >= target)` exactly without
        // averaging across `[min_pre..=tier_max]` while `Divine Orb` stays exact.
        if let Some(cur) = req.current_item.as_ref() {
            for a in &cur.affixes {
                if !matches!(a.special, AffixSpecial::None) {
                    continue;
                }
                let Some(rolled) = a.rolled_value else {
                    continue;
                };
                let is_roll_goal = all_reqs.iter().any(|r| {
                    r.mod_group == a.mod_group
                        && r.min_roll_value.is_some()
                        && a.tier >= r.min_tier.max(1)
                        && a.tier <= r.max_tier.max(r.min_tier.max(1))
                });
                if !is_roll_goal {
                    continue;
                }
                let Some(dto_fam) = dto.families.iter().find(|f| f.mod_group == a.mod_group) else {
                    continue;
                };
                let Some(dto_tier) = dto_fam.tiers.iter().find(|t| t.tier == a.tier) else {
                    continue;
                };
                let Some(stat) = dto_tier.stats.first() else {
                    continue;
                };
                let tier_min = stat.min.min(stat.max);
                let tier_max = stat.min.max(stat.max);
                let eff_fractured = a.provenance == Provenance::Fractured
                    || (req.rule_profile == RuleProfile::Patch10 && dto_tier.is_breach());
                let base_rolled = unscale_affix_roll_for_item(
                    rolled,
                    infer_stat_tag_mask(dto_fam),
                    cur.corrupted && !eff_fractured,
                    cur.catalyst_type,
                    cur.quality,
                    Some((tier_min, tier_max)),
                );
                if base_rolled >= tier_min && base_rolled <= tier_max {
                    let entry = roll_thresholds.entry(a.mod_group).or_default();
                    if base_rolled > tier_min {
                        entry.push(base_rolled);
                    }
                    if base_rolled < tier_max {
                        entry.push(base_rolled.saturating_add(1));
                    }
                }
            }
        }
    }
    for ts in roll_thresholds.values_mut() {
        ts.sort_unstable();
        ts.dedup();
    }
    roll_thresholds
}

fn build_desecration_specs(
    choices: &[DesecrationOfferInput],
    roll_thresholds: &HashMap<u16, Vec<i32>>,
) -> Vec<CopilotDesecrationChoice> {
    choices
        .iter()
        .take(3)
        .map(|c| {
            let known_roll_class = c.rolled_value.map(|v| {
                roll_thresholds
                    .get(&c.mod_group)
                    .map_or(0, |ts| roll_class_for_value(v, ts))
            });
            CopilotDesecrationChoice {
                mod_group: c.mod_group,
                tier: c.tier.max(1),
                known_roll_class,
            }
        })
        .collect()
}

/// Instant `<1ms` Copilot evaluation directly from a cached solved graph and strategy policy.
///
/// Validates `copilot_req.live_item` via `encode_current_item` (propagating `400 BadRequest` on
/// invalid rolls/affixes). Returns `Ok(None)` on cache miss (off-graph item, missing policy, or
/// unresolvable Well of Souls choice) so the caller falls back cleanly to a fresh solve.
///
/// # Errors
/// Returns [`AppError::BadRequest`] if `live_item` violates roll bounds or catalog invariants.
#[allow(clippy::too_many_arguments)]
pub fn evaluate_copilot_step_cached(
    copilot_req: &CopilotStepRequest,
    class_spec: &ItemClassSpec,
    built: &BuiltWandGraph,
    pool: &CraftPool,
    cached_policy: &CachedStrategyPolicy,
    dto: &WandCatalogDto,
    selected_base_id: u16,
    effective_ilvl: u8,
    div_rate: f64,
) -> Result<Option<CopilotStepResponse>, AppError> {
    let roll_thresholds = collect_roll_thresholds(&copilot_req.solve_request, dto);
    let (curr_key_opt, curr_defs) = encode_current_item(
        &copilot_req.live_item,
        class_spec.id,
        class_spec.name_ru,
        Some(dto),
        &pool.families,
        &roll_thresholds,
        pool.rule_profile,
        pool.allow_fracturing,
    )?;
    let Some(curr_raw) = curr_key_opt else {
        return Ok(None);
    };

    if pool.goal.is_satisfied(curr_raw, &curr_defs) {
        return Ok(Some(CopilotStepResponse {
            done: true,
            message_ru: "Цель достигнута!".to_owned(),
            message_en: "Goal achieved!".to_owned(),
            action_id: None,
            action_name_ru: None,
            action_name_en: None,
            icon_file: None,
            icon_files: Vec::new(),
            step_cost_ex: 0.0,
            remaining_expected_cost_ex: 0.0,
            remaining_expected_cost_div: 0.0,
            remaining_expected_steps: 0.0,
            clickable_outcomes: Vec::new(),
            desecration_rankings: Vec::new(),
            divine_to_exalted: div_rate.max(1.0),
            used_current_prices: false,
        }));
    }

    let cur = &copilot_req.live_item;
    let has_init_layer =
        pool.allow_catalysing && pool.starting_quality > 0 && pool.starting_catalyst.is_some();
    let initial_quality_available = has_init_layer
        && cur.quality == pool.starting_quality
        && cur.catalyst_type == pool.starting_catalyst;
    if item_class_supports_catalysing(class_spec.id)
        && pool.allow_catalysing
        && cur.quality > 0
        && cur.catalyst_type.is_some()
        && !initial_quality_available
    {
        return Ok(None);
    }
    let Some(sid) =
        built.lookup_canonical_state_with_quality(curr_raw, &curr_defs, initial_quality_available)
    else {
        return Ok(None);
    };
    let desec_specs = build_desecration_specs(&copilot_req.desecration_choices, &roll_thresholds);
    let Some(eval) = recommend_copilot_step_from_cached(
        built,
        pool,
        cached_policy,
        sid,
        curr_raw,
        &curr_defs,
        &desec_specs,
    ) else {
        return Ok(None);
    };

    Ok(Some(format_copilot_step_response(
        eval,
        copilot_req,
        class_spec.id,
        selected_base_id,
        effective_ilvl,
        div_rate.max(1.0),
        dto,
        &roll_thresholds,
        has_init_layer,
        pool.starting_quality,
        pool.starting_catalyst,
    )))
}

/// Resolves `(base_id, ilvl)` for a live Copilot item using identical rules on both the
/// cached fast path (`handle_copilot_step`) and the uncached fallback (`evaluate_copilot_step`).
#[must_use]
pub fn resolve_copilot_live_base_and_ilvl(
    copilot_req: &CopilotStepRequest,
    dto: &WandCatalogDto,
) -> (u16, u8) {
    let mut locked_req = copilot_req.solve_request.clone();
    locked_req.auto_base = false;
    let selected_base_id = copilot_req
        .live_item
        .base_id
        .filter(|bid| dto.bases.iter().any(|b| b.base_id == *bid))
        .unwrap_or_else(|| {
            resolve_target_bases(&locked_req, dto)
                .into_iter()
                .next()
                .unwrap_or(1)
        });
    let effective_ilvl = copilot_req
        .live_item
        .ilvl
        .unwrap_or(locked_req.ilvl)
        .clamp(1, 100);
    (selected_base_id, effective_ilvl)
}

/// Evaluates `POST /api/copilot/step`: exact optimal next action for `live_item` from the Bellman
/// SSP policy (never truncated `plan_steps`), concrete clickable outcomes with round-trippable
/// `next_item: CurrentItemInput`, and optional ranking of 3 Well of Souls Desecration choices.
///
/// # Errors
/// Returns [`AppError`] if the item class, live item, or goal is invalid or unreachable.
pub fn evaluate_copilot_step(
    copilot_req: &CopilotStepRequest,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<CopilotStepResponse, AppError> {
    let class_spec = match copilot_req
        .solve_request
        .item_class
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => find_item_class_spec(raw).ok_or_else(|| {
            AppError::BadRequest(format!("unsupported craftable item class `{raw}`"))
        })?,
        None => find_item_class_spec("Wand")
            .ok_or_else(|| AppError::Internal("default Wand class missing".to_owned()))?,
    };
    let dto = build_item_catalog_dto(class_spec.id, catalog, weights, prices, data_dir);

    let mut locked_req = copilot_req.solve_request.clone();
    locked_req.current_item = Some(copilot_req.live_item.clone());
    locked_req.auto_ilvl = false;
    locked_req.auto_base = false;
    locked_req.check_trade_bases = false;

    let (selected_base_id, effective_ilvl) = resolve_copilot_live_base_and_ilvl(copilot_req, &dto);

    let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
        &locked_req,
        selected_base_id,
        Some(effective_ilvl),
        catalog,
        weights,
        prices,
        &dto,
    )?;

    let div_rate = pool.prices.divine_to_exalted.max(1.0);
    let roll_thresholds = collect_roll_thresholds(&locked_req, &dto);
    let desec_specs = build_desecration_specs(&copilot_req.desecration_choices, &roll_thresholds);
    let strategy_kind = copilot_req.strategy_kind.unwrap_or(StrategyKind::Cheapest);
    let eval = solve_copilot_recommendation_for_strategy(&pool, &cfg, strategy_kind, &desec_specs)?;

    let has_init_layer =
        pool.allow_catalysing && pool.starting_quality > 0 && pool.starting_catalyst.is_some();

    Ok(format_copilot_step_response(
        eval,
        copilot_req,
        class_spec.id,
        selected_base_id,
        effective_ilvl,
        div_rate,
        &dto,
        &roll_thresholds,
        has_init_layer,
        pool.starting_quality,
        pool.starting_catalyst,
    ))
}

fn strip_copilot_ilvl_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find(" (ilvl ") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + " (ilvl ".len()..];
        if let Some(close) = after.find(')') {
            let num = &after[..close];
            if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
                rest = &after[close + 1..];
                continue;
            }
        }
        out.push_str(" (ilvl ");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn extract_copilot_ilvl_tags(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(pos) = rest.find(" (ilvl ") {
        let after = &rest[pos + " (ilvl ".len()..];
        if let Some(close) = after.find(')') {
            let num = &after[..close];
            if !num.is_empty()
                && num.bytes().all(|b| b.is_ascii_digit())
                && let Ok(lvl) = num.parse::<u8>()
            {
                out.push(lvl);
                rest = &after[close + 1..];
                continue;
            }
        }
        rest = after;
    }
    out
}

fn is_collapsible_junk_diff(diff_en: &str, diff_ru: &str) -> bool {
    diff_en.contains("Junk Prefix")
        || diff_en.contains("Junk Suffix")
        || diff_ru.contains("Мусорный префикс")
        || diff_ru.contains("Мусорный суффикс")
}

fn format_ilvl_runs(sorted_unique: &[u8]) -> String {
    if sorted_unique.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let mut run_start = sorted_unique[0];
    let mut run_end = run_start;
    let mut emitted_any = false;
    for &v in &sorted_unique[1..] {
        if v == run_end.saturating_add(1) {
            run_end = v;
        } else {
            if emitted_any {
                out.push_str(", ");
            }
            if run_start == run_end {
                let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{run_start}"));
            } else {
                let _ = std::fmt::Write::write_fmt(
                    &mut out,
                    format_args!("{run_start}\u{2013}{run_end}"),
                );
            }
            emitted_any = true;
            run_start = v;
            run_end = v;
        }
    }
    if emitted_any {
        out.push_str(", ");
    }
    if run_start == run_end {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{run_start}"));
    } else {
        let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{run_start}\u{2013}{run_end}"));
    }
    out
}

fn format_collapsed_junk_diff(
    stripped_en: &str,
    stripped_ru: &str,
    ilvls: &[u8],
) -> (String, String) {
    let runs = format_ilvl_runs(ilvls);
    let range_suffix = if runs.is_empty() {
        String::new()
    } else {
        format!(" (ilvl {runs})")
    };
    let mut en = stripped_en.to_owned();
    if en.contains("Junk Suffix") {
        en = en.replacen("Junk Suffix", &format!("Any junk suffix{range_suffix}"), 1);
    } else if en.contains("Junk Prefix") {
        en = en.replacen("Junk Prefix", &format!("Any junk prefix{range_suffix}"), 1);
    }
    let mut ru = stripped_ru.to_owned();
    if ru.contains("Мусорный суффикс") {
        ru = ru.replacen(
            "Мусорный суффикс",
            &format!("Любой мусорный суффикс{range_suffix}"),
            1,
        );
    } else if ru.contains("Мусорный префикс") {
        ru = ru.replacen(
            "Мусорный префикс",
            &format!("Любой мусорный префикс{range_suffix}"),
            1,
        );
    }
    (en, ru)
}

fn describe_affix_disambiguator(
    a: &CurrentAffixInput,
    dto: Option<&WandCatalogDto>,
) -> (String, String) {
    let (prov_en, prov_ru) = match (a.provenance, a.is_crafted) {
        (Provenance::Fractured, true) => (" [Fractured, Crafted]", " [Расколот, Крафт]"),
        (Provenance::Fractured, false) => (" [Fractured]", " [Расколот]"),
        (Provenance::Desecrated, _) => (" [Desecrated]", " [Осквернён]"),
        (Provenance::Essence, _) | (_, true) => (" [Crafted]", " [Крафт]"),
        (Provenance::Normal, false) => ("", ""),
    };
    let slot_opt = a.slot.map(|s| match s {
        AffixSlot::Prefix => ("Prefix", "Префикс"),
        AffixSlot::Suffix => ("Suffix", "Суффикс"),
    });
    if let Some(fam) = dto.and_then(|d| d.families.iter().find(|f| f.mod_group == a.mod_group)) {
        let tag_hint = fam
            .tags
            .iter()
            .find(|t| !t.eq_ignore_ascii_case("default"))
            .map(|t| format!(" [{t}]"))
            .unwrap_or_default();
        let en = format!("T{} {}{tag_hint}{prov_en}", a.tier, fam.label_en);
        let ru = format!("T{} {}{tag_hint}{prov_ru}", a.tier, fam.label_ru);
        return (en, ru);
    }
    let (slot_en, slot_ru) = slot_opt.map_or(("", ""), |(se, sr)| (se, sr));
    let sp_en = if slot_en.is_empty() { "" } else { " " };
    let sp_ru = if slot_ru.is_empty() { "" } else { " " };
    (
        format!("{slot_en}{sp_en}mod #{} T{}{prov_en}", a.mod_group, a.tier),
        format!("{slot_ru}{sp_ru}мод #{} T{}{prov_ru}", a.mod_group, a.tier),
    )
}

fn describe_item_flags_disambiguator(item: &CurrentItemInput) -> (String, String) {
    let mut flags_en = vec![format!("{:?}", item.rarity)];
    let mut flags_ru = vec![match item.rarity {
        Rarity::Normal => "Обычный".to_owned(),
        Rarity::Magic => "Магический".to_owned(),
        Rarity::Rare => "Редкий".to_owned(),
        Rarity::Unique => "Уникальный".to_owned(),
    }];
    if item.corrupted {
        flags_en.push("Corrupted".to_owned());
        flags_ru.push("Осквернённый".to_owned());
    }
    if item.mirrored {
        flags_en.push("Mirrored".to_owned());
        flags_ru.push("Отражённый".to_owned());
    }
    if item.astrid_socketed {
        flags_en.push("Socketed".to_owned());
        flags_ru.push("С гнездом".to_owned());
    }
    (flags_en.join(", "), flags_ru.join(", "))
}

/// Ensures every sub-outcome inside a collapsed junk group has visibly distinct `diff_en` and
/// `diff_ru` even when multiple canonical states share the exact same `ilvl` (e.g., distinct tags,
/// slots, provenance, or concrete mod families).
fn disambiguate_duplicate_sub_outcomes(
    members: &mut [(u32, CopilotOutcomeOption)],
    dto: Option<&WandCatalogDto>,
) {
    type AffixKey = (u16, u8, Provenance, bool, AffixSpecial, Option<AffixSlot>);
    let affix_key = |a: &CurrentAffixInput| -> AffixKey {
        (
            a.mod_group,
            a.tier,
            a.provenance,
            a.is_crafted,
            a.special,
            a.slot,
        )
    };

    let mut groups: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (idx, (_, opt)) in members.iter().enumerate() {
        groups
            .entry((opt.diff_en.clone(), opt.diff_ru.clone()))
            .or_default()
            .push(idx);
    }

    for idxs in groups.into_values() {
        if idxs.len() < 2 {
            continue;
        }
        let member_keys: Vec<Vec<AffixKey>> = idxs
            .iter()
            .map(|&i| {
                members[i]
                    .1
                    .next_item
                    .as_ref()
                    .map_or_else(Vec::new, |item| {
                        item.affixes.iter().map(affix_key).collect()
                    })
            })
            .collect();
        let common: Vec<AffixKey> = member_keys
            .first()
            .map(|first| {
                first
                    .iter()
                    .copied()
                    .filter(|k| member_keys[1..].iter().all(|other| other.contains(k)))
                    .collect()
            })
            .unwrap_or_default();

        for &i in &idxs {
            let (hint_en, hint_ru) = if let Some(item) = members[i].1.next_item.as_ref() {
                let mut parts_en = Vec::new();
                let mut parts_ru = Vec::new();
                for a in &item.affixes {
                    if !common.contains(&affix_key(a)) {
                        let (he, hr) = describe_affix_disambiguator(a, dto);
                        parts_en.push(he);
                        parts_ru.push(hr);
                    }
                }
                if parts_en.is_empty() {
                    describe_item_flags_disambiguator(item)
                } else {
                    (parts_en.join(", "), parts_ru.join(", "))
                }
            } else {
                (String::new(), String::new())
            };
            if !hint_en.is_empty() {
                members[i].1.diff_en = format!("{} — {hint_en}", members[i].1.diff_en);
                members[i].1.diff_ru = format!("{} — {hint_ru}", members[i].1.diff_ru);
            }
        }
    }

    // Final guarantee: if any two sub-outcomes still share identical `diff_en` or `diff_ru`,
    // tag them with deterministic variant ordinals so no two rows ever look identical.
    let mut en_counts: HashMap<String, usize> = HashMap::new();
    let mut ru_counts: HashMap<String, usize> = HashMap::new();
    for (_, opt) in members.iter() {
        *en_counts.entry(opt.diff_en.clone()).or_insert(0) += 1;
        *ru_counts.entry(opt.diff_ru.clone()).or_insert(0) += 1;
    }
    let mut en_seen: HashMap<String, usize> = HashMap::new();
    let mut ru_seen: HashMap<String, usize> = HashMap::new();
    for (_, opt) in members.iter_mut() {
        let dup_en = en_counts.get(&opt.diff_en).copied().unwrap_or(0) > 1;
        let dup_ru = ru_counts.get(&opt.diff_ru).copied().unwrap_or(0) > 1;
        if dup_en {
            let n = en_seen.entry(opt.diff_en.clone()).or_insert(0);
            *n += 1;
            opt.diff_en = format!("{} (#{n})", opt.diff_en);
        }
        if dup_ru {
            let n = ru_seen.entry(opt.diff_ru.clone()).or_insert(0);
            *n += 1;
            opt.diff_ru = format!("{} (#{n})", opt.diff_ru);
        }
    }
}

/// Collapses junk Copilot outcomes that share the exact same `(is_goal, is_restart, next_action_id,
/// non-junk diff)` BEFORE applying the final 16-card UI limit:
/// - Keeps ALL goal + useful outcomes plus the top collapsed junk/restart groups up to 16 cards.
/// - Identical canonical `next_state_id` across all merged variants -> direct 1-click transition
///   (`next_item` preserved, `sub_outcomes: []`).
/// - Differing canonical `next_state_id`s (e.g. distinct `ilvl` for Whittling) -> `next_item: None`
///   with concrete, visibly distinct variants placed in `sub_outcomes` so the UI never silently
///   jumps to a wrong state.
#[allow(clippy::too_many_lines)]
fn collapse_copilot_junk_outcomes(
    raw_items: Vec<(u32, u8, CopilotOutcomeOption)>,
    dto: Option<&WandCatalogDto>,
) -> Vec<CopilotOutcomeOption> {
    const MAX_UI_CARDS: usize = 16;
    type CollapseKey = (bool, bool, bool, Option<String>, String, String);
    enum Slot {
        Direct {
            is_priority: bool,
            opt: Box<CopilotOutcomeOption>,
        },
        Group {
            is_priority: bool,
            stripped_en: String,
            stripped_ru: String,
            members: Vec<(u32, CopilotOutcomeOption)>,
        },
    }

    let mut slots: Vec<Slot> = Vec::with_capacity(raw_items.len());
    let mut group_pos: HashMap<CollapseKey, usize> = HashMap::new();

    for (sid, priority_tier, opt) in raw_items {
        // Trust solver-computed `priority_tier` (`0` = goal, `1` = useful/target progress,
        // `2` = junk/restart) so combined outcomes like "target mod + junk suffix" stay in
        // `priority_cards` and are NEVER truncated under the junk card budget.
        let is_priority = opt.is_goal || (priority_tier <= 1 && !opt.is_restart);
        if !opt.is_goal && !opt.is_restart && is_collapsible_junk_diff(&opt.diff_en, &opt.diff_ru) {
            let stripped_en = strip_copilot_ilvl_tags(&opt.diff_en);
            let stripped_ru = strip_copilot_ilvl_tags(&opt.diff_ru);
            let key: CollapseKey = (
                is_priority,
                opt.is_goal,
                opt.is_restart,
                opt.next_action_id.clone(),
                stripped_en.clone(),
                stripped_ru.clone(),
            );
            if let Some(&idx) = group_pos.get(&key) {
                if let Slot::Group { members, .. } = &mut slots[idx] {
                    members.push((sid, opt));
                }
            } else {
                let idx = slots.len();
                group_pos.insert(key, idx);
                slots.push(Slot::Group {
                    is_priority,
                    stripped_en,
                    stripped_ru,
                    members: vec![(sid, opt)],
                });
            }
        } else {
            slots.push(Slot::Direct {
                is_priority,
                opt: Box::new(opt),
            });
        }
    }

    let mut priority_cards: Vec<CopilotOutcomeOption> = Vec::new();
    let mut junk_cards: Vec<CopilotOutcomeOption> = Vec::new();
    for slot in slots {
        match slot {
            Slot::Direct { is_priority, opt } => {
                if is_priority {
                    priority_cards.push(*opt);
                } else {
                    junk_cards.push(*opt);
                }
            }
            Slot::Group {
                is_priority,
                stripped_en,
                stripped_ru,
                mut members,
            } => {
                if members.len() == 1 {
                    if let Some((_, single)) = members.pop() {
                        if is_priority {
                            priority_cards.push(single);
                        } else {
                            junk_cards.push(single);
                        }
                    }
                    continue;
                }
                let first_sid = members[0].0;
                let all_same_state = members.iter().all(|(sid, _)| *sid == first_sid);
                let total_prob: f64 = members
                    .iter()
                    .map(|(_, m)| m.probability_pct)
                    .sum::<f64>()
                    .clamp(0.0, 100.0);
                let mut ilvls: Vec<u8> = Vec::new();
                for (_, m) in &members {
                    ilvls.extend(extract_copilot_ilvl_tags(&m.diff_ru));
                }
                ilvls.sort_unstable();
                ilvls.dedup();
                let (diff_en, diff_ru) =
                    format_collapsed_junk_diff(&stripped_en, &stripped_ru, &ilvls);
                let rep = members[0].1.clone();
                let (label_en, label_ru) = format_collapsed_junk_diff(
                    &strip_copilot_ilvl_tags(&rep.label_en),
                    &strip_copilot_ilvl_tags(&rep.label_ru),
                    &ilvls,
                );
                let (next_item, sub_outcomes) = if all_same_state {
                    (rep.next_item, Vec::new())
                } else {
                    members.sort_unstable_by(|a, b| {
                        b.1.probability_pct
                            .total_cmp(&a.1.probability_pct)
                            .then_with(|| a.0.cmp(&b.0))
                    });
                    disambiguate_duplicate_sub_outcomes(&mut members, dto);
                    (None, members.into_iter().map(|(_, m)| m).collect())
                };
                let card = CopilotOutcomeOption {
                    label_en,
                    label_ru,
                    diff_en,
                    diff_ru,
                    probability_pct: total_prob,
                    is_goal: rep.is_goal,
                    is_restart: rep.is_restart,
                    next_item,
                    next_action_id: rep.next_action_id,
                    next_action_en: rep.next_action_en,
                    next_action_ru: rep.next_action_ru,
                    next_icon_files: rep.next_icon_files,
                    sub_outcomes,
                };
                if is_priority {
                    priority_cards.push(card);
                } else {
                    junk_cards.push(card);
                }
            }
        }
    }

    junk_cards.sort_unstable_by(|a, b| {
        b.probability_pct
            .total_cmp(&a.probability_pct)
            .then_with(|| a.diff_en.cmp(&b.diff_en))
    });
    let junk_budget = MAX_UI_CARDS.saturating_sub(priority_cards.len());
    junk_cards.truncate(junk_budget);
    priority_cards.extend(junk_cards);
    priority_cards
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn format_copilot_step_response(
    eval: CopilotStepEvaluation,
    copilot_req: &CopilotStepRequest,
    item_class_id: &str,
    selected_base_id: u16,
    effective_ilvl: u8,
    div_rate: f64,
    dto: &WandCatalogDto,
    roll_thresholds: &HashMap<u16, Vec<i32>>,
    has_initial_catalyst_layer: bool,
    pool_starting_quality: u8,
    pool_starting_catalyst: Option<CatalystKind>,
) -> CopilotStepResponse {
    if eval.done {
        return CopilotStepResponse {
            done: true,
            message_ru: "Цель достигнута!".to_owned(),
            message_en: "Goal achieved!".to_owned(),
            action_id: None,
            action_name_ru: None,
            action_name_en: None,
            icon_file: None,
            icon_files: Vec::new(),
            step_cost_ex: 0.0,
            remaining_expected_cost_ex: 0.0,
            remaining_expected_cost_div: 0.0,
            remaining_expected_steps: 0.0,
            clickable_outcomes: Vec::new(),
            desecration_rankings: Vec::new(),
            divine_to_exalted: div_rate,
            used_current_prices: false,
        };
    }

    let mut currency_icons = HashMap::new();
    for c in &dto.currencies {
        if let Some(ref icon) = c.icon_file {
            currency_icons.insert(c.id.clone(), icon.clone());
            currency_icons.insert(c.name_en.clone(), icon.clone());
        }
    }
    let best_base_icon = dto
        .bases
        .iter()
        .find(|b| b.base_id == selected_base_id)
        .and_then(|b| b.icon_file.as_deref());
    let icon_files = eval.action_id.as_deref().map_or_else(Vec::new, |aid| {
        resolve_action_icons_for_class(aid, item_class_id, &currency_icons, best_base_icon)
    });
    let icon_file = icon_files.first().cloned();

    // Helper mapping solver `CopilotAffixRaw` (including `tier == 99` junk) back to a valid
    // real tier on `dto.families` so clicking an outcome round-trips cleanly into `/api/copilot/step`.
    let resolve_real_tier = |mod_group: u16, tier: u8, ilvl: u8| -> u8 {
        let Some(fam) = dto.families.iter().find(|f| f.mod_group == mod_group) else {
            return if tier != 99 && tier >= 1 { tier } else { 1 };
        };
        if tier != 99 && tier >= 1 && fam.tiers.iter().any(|t| t.tier == tier) {
            return tier;
        }
        fam.tiers
            .iter()
            .find(|t| ilvl > 0 && t.ilvl_req == ilvl)
            .or_else(|| {
                if tier == 99 {
                    fam.tiers.iter().rev().find(|t| t.tier > 2)
                } else {
                    fam.tiers
                        .iter()
                        .min_by_key(|t| t.tier.abs_diff(tier.max(1)))
                }
            })
            .or_else(|| fam.tiers.last())
            .map_or(1, |t| t.tier)
    };

    let replaces_base_action = eval.action_id.as_deref().is_some_and(|aid| {
        let inner = aid.strip_prefix("lock_accept_").unwrap_or(aid);
        inner.starts_with("buy_") || inner == "restart" || inner == "new_white_base"
    });

    let raw_clickable_outcomes: Vec<(u32, u8, CopilotOutcomeOption)> = eval
        .outcomes
        .into_iter()
        .map(|o| {
            let next_state_id = o.next_state_id;
            let (next_quality, next_catalyst_type) = if has_initial_catalyst_layer {
                if o.next_initial_quality_available {
                    let q = if copilot_req.live_item.quality > 0
                        && copilot_req.live_item.catalyst_type.is_some()
                    {
                        copilot_req.live_item.quality
                    } else {
                        pool_starting_quality
                    };
                    let cat = copilot_req
                        .live_item
                        .catalyst_type
                        .or(pool_starting_catalyst);
                    (q, cat)
                } else {
                    (0u8, None)
                }
            } else if replaces_base_action {
                (0u8, None)
            } else {
                (
                    copilot_req.live_item.quality,
                    copilot_req.live_item.catalyst_type,
                )
            };
            let next_catalyst_pair = (next_quality > 0)
                .then_some(next_catalyst_type)
                .flatten()
                .map(|c| (c, next_quality));
            let next_item = if o.is_goal || o.is_restart {
                // Goal completes the craft; Restart transitions to HUB_MARKET purchase (never a free base).
                None
            } else {
                o.next_rarity.map(|rarity| CurrentItemInput {
                    rarity,
                    base_id: Some(selected_base_id),
                    ilvl: Some(effective_ilvl),
                    affixes: o
                        .next_affixes
                        .into_iter()
                        .map(|a| {
                            if a.special == AffixSpecial::None {
                                let real_tier = resolve_real_tier(a.mod_group, a.tier, a.ilvl);
                                let rolled_value = if a.roll_class > 0 {
                                    roll_thresholds
                                        .get(&a.mod_group)
                                        .and_then(|ts| {
                                            ts.get(usize::from(a.roll_class - 1)).copied()
                                        })
                                        .map(|threshold| {
                                            let dto_fam = dto
                                                .families
                                                .iter()
                                                .find(|f| f.mod_group == a.mod_group);
                                            let base_val = dto_fam
                                                .and_then(|f| {
                                                    f.tiers.iter().find(|t| t.tier == real_tier)
                                                })
                                                .and_then(|t| t.stats.first())
                                                .map_or(threshold, |s| {
                                                    threshold
                                                        .clamp(s.min.min(s.max), s.min.max(s.max))
                                                });
                                            if let Some(fam) = dto_fam
                                                && let Some(q) =
                                                    family_catalyst_quality(fam, next_catalyst_pair)
                                            {
                                                #[allow(clippy::cast_possible_truncation)]
                                                let scaled =
                                                    scale_catalysed_roll(f64::from(base_val), q)
                                                        .round()
                                                        as i32;
                                                scaled
                                            } else {
                                                base_val
                                            }
                                        })
                                } else {
                                    None
                                };
                                CurrentAffixInput {
                                    mod_group: a.mod_group,
                                    tier: real_tier,
                                    roll_class: a.roll_class,
                                    provenance: a.provenance,
                                    rolled_value,
                                    is_crafted: a.is_crafted,
                                    special: AffixSpecial::None,
                                    slot: None,
                                }
                            } else {
                                CurrentAffixInput {
                                    mod_group: a.mod_group,
                                    tier: 1,
                                    roll_class: 0,
                                    provenance: a.provenance,
                                    rolled_value: None,
                                    is_crafted: a.is_crafted,
                                    special: a.special,
                                    slot: a.slot,
                                }
                            }
                        })
                        .collect(),
                    corrupted: o.next_corrupted,
                    mirrored: o.next_mirrored,
                    astrid_socketed: o.next_astrid_socketed,
                    has_open_augment_socket: o.next_has_open_augment_socket,
                    can_add_augment_socket: o.next_can_add_augment_socket,
                    quality: next_quality,
                    catalyst_type: next_catalyst_type,
                    augment_socket_slots: None,
                    lock_seed: None,
                })
            };
            let next_icon_files = if o.is_restart {
                resolve_action_icons_for_class(
                    "restart",
                    item_class_id,
                    &currency_icons,
                    best_base_icon,
                )
            } else if let Some(ref next_aid) = o.next_action_id {
                resolve_action_icons_for_class(
                    next_aid,
                    item_class_id,
                    &currency_icons,
                    best_base_icon,
                )
            } else {
                Vec::new()
            };
            (
                next_state_id,
                o.priority_tier,
                CopilotOutcomeOption {
                    label_en: o.summary_en,
                    label_ru: o.summary_ru,
                    diff_en: o.diff_en,
                    diff_ru: o.diff_ru,
                    probability_pct: (o.probability * 100.0).clamp(0.0, 100.0),
                    is_goal: o.is_goal,
                    is_restart: o.is_restart,
                    next_item,
                    next_action_id: o.next_action_id,
                    next_action_en: o.next_action_en,
                    next_action_ru: o.next_action_ru,
                    next_icon_files,
                    sub_outcomes: Vec::new(),
                },
            )
        })
        .collect();
    let clickable_outcomes = collapse_copilot_junk_outcomes(raw_clickable_outcomes, Some(dto));

    let desecration_rankings: Vec<CopilotDesecrationRank> = eval
        .desecration_evals
        .into_iter()
        .filter_map(|d| {
            let src = copilot_req.desecration_choices.get(d.choice_index)?;
            let fam = dto.families.iter().find(|f| f.mod_group == d.mod_group);
            let label_en = fam.map_or_else(
                || format!("T{} Mod #{}", d.tier, d.mod_group),
                |f| format!("T{} {}", d.tier, f.label_en),
            );
            let label_ru = fam.map_or_else(
                || format!("T{} Мод #{}", d.tier, d.mod_group),
                |f| format!("T{} {}", d.tier, f.label_ru),
            );
            let roll_matters_and_unknown =
                src.rolled_value.is_none() && roll_thresholds.contains_key(&d.mod_group);
            let next_item = if d.remaining_expected_cost.is_none() || roll_matters_and_unknown {
                None
            } else {
                let mut item = copilot_req.live_item.clone();
                item.base_id = Some(selected_base_id);
                item.ilvl = Some(effective_ilvl);
                if let Some(pos) = item
                    .affixes
                    .iter()
                    .position(|a| matches!(a.special, AffixSpecial::PendingDesecrate { .. }))
                {
                    item.affixes.remove(pos);
                }
                let next_catalyst_pair = (item.quality > 0)
                    .then_some(item.catalyst_type)
                    .flatten()
                    .map(|c| (c, item.quality));
                let rolled_value = src.rolled_value.map(|base_val| {
                    if let Some(dto_fam) = fam
                        && let Some(q) = family_catalyst_quality(dto_fam, next_catalyst_pair)
                    {
                        #[allow(clippy::cast_possible_truncation)]
                        let scaled = scale_catalysed_roll(f64::from(base_val), q).round() as i32;
                        scaled
                    } else {
                        base_val
                    }
                });
                item.affixes.push(CurrentAffixInput {
                    mod_group: d.mod_group,
                    tier: d.tier,
                    roll_class: roll_thresholds
                        .get(&d.mod_group)
                        .and_then(|ts| src.rolled_value.map(|v| roll_class_for_value(v, ts)))
                        .unwrap_or(0),
                    provenance: Provenance::Desecrated,
                    rolled_value,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: None,
                });
                Some(item)
            };
            Some(CopilotDesecrationRank {
                mod_group: d.mod_group,
                tier: d.tier,
                label_en,
                label_ru,
                remaining_expected_cost_ex: d.remaining_expected_cost,
                remaining_expected_cost_div: d.remaining_expected_cost.map(|ex| ex / div_rate),
                is_goal: d.is_goal,
                recommended: d.recommended,
                next_item,
            })
        })
        .collect();

    let msg_ru = eval.action_name_ru.as_deref().map_or_else(
        || "Рекомендованное действие определено".to_owned(),
        |a| format!("Следующий шаг: {a}"),
    );
    let msg_en = eval.action_name_en.as_deref().map_or_else(
        || "Optimal next action ready".to_owned(),
        |a| format!("Next step: {a}"),
    );

    CopilotStepResponse {
        done: false,
        message_ru: msg_ru,
        message_en: msg_en,
        action_id: eval.action_id,
        action_name_ru: eval.action_name_ru,
        action_name_en: eval.action_name_en,
        icon_file,
        icon_files,
        step_cost_ex: eval.step_cost,
        remaining_expected_cost_ex: eval.remaining_expected_cost,
        remaining_expected_cost_div: eval.remaining_expected_cost / div_rate,
        remaining_expected_steps: eval.remaining_expected_steps,
        clickable_outcomes,
        desecration_rankings,
        divine_to_exalted: div_rate,
        used_current_prices: false,
    }
}

/// Strictly verifies a `FinishedItem` entry offer (from Trade2 or client input) against the
/// active `GoalSpec` (valid catalog mods/tiers, `<= 3` Prefixes, `<= 3` Suffixes, disjoint
/// exclusion groups, exact `rolled_value` thresholds, and full `goal.is_satisfied`).
fn verify_finished_offer_against_goal(
    offer: &CustomEntryOfferInput,
    goal: &GoalSpec,
    dto: &WandCatalogDto,
    roll_thresholds: &HashMap<u16, Vec<i32>>,
) -> bool {
    if offer.affixes.is_empty() || !offer.price_ex.is_finite() || offer.price_ex < 0.0 {
        return false;
    }
    let mut defs = vec![AffixDef::EMPTY];
    let mut prefixes = [AffixId::EMPTY; 3];
    let mut suffixes = [AffixId::EMPTY; 3];
    let mut p_cnt = 0usize;
    let mut s_cnt = 0usize;
    let mut seen_excl: HashSet<u16> = HashSet::new();

    for a in &offer.affixes {
        let Some(fam) = dto.families.iter().find(|f| f.mod_group == a.mod_group) else {
            return false;
        };
        let Some(tier_dto) = fam.tiers.iter().find(|t| t.tier == a.tier) else {
            return false;
        };
        let excl_list: &[u16] = if fam.exclusion_groups.is_empty() {
            std::slice::from_ref(&fam.mod_group)
        } else {
            &fam.exclusion_groups
        };
        for &eg in excl_list {
            if !seen_excl.insert(eg) {
                return false;
            }
        }
        if let Some(rolled) = a.rolled_value
            && let Some(stat) = tier_dto.stats.first()
        {
            let lo = stat.min.min(stat.max);
            let hi = stat.min.max(stat.max);
            if rolled < lo || rolled > hi {
                return false;
            }
        }
        let roll_class = if let Some(ts) = roll_thresholds.get(&a.mod_group) {
            let Some(rolled) = a.rolled_value else {
                return false;
            };
            roll_class_for_value(rolled, ts)
        } else {
            0
        };
        let Ok(raw_id) = u32::try_from(defs.len()) else {
            return false;
        };
        let Some(aid) = AffixId::new(raw_id) else {
            return false;
        };
        let slot = fam.slot;
        match slot {
            AffixSlot::Prefix => {
                if p_cnt >= 3 {
                    return false;
                }
                prefixes[p_cnt] = aid;
                p_cnt += 1;
            }
            AffixSlot::Suffix => {
                if s_cnt >= 3 {
                    return false;
                }
                suffixes[s_cnt] = aid;
                s_cnt += 1;
            }
        }
        defs.push(AffixDef {
            id: aid,
            slot,
            mod_group: a.mod_group,
            tier: a.tier,
            roll_class,
            ilvl: tier_dto.ilvl_req,
            tag_mask: 0,
            provenance: a.provenance,
            locked: a.provenance == Provenance::Fractured,
            is_crafted: a.is_crafted || a.provenance == Provenance::Essence,
            special: AffixSpecial::None,
        });
    }

    let key = ItemKey::new(prefixes, suffixes, ItemFlags::with_rarity(offer.rarity));
    goal.is_satisfied(key, &defs)
}

/// Validates that every `rolled_value` supplied on `cur.affixes` lies strictly within the
/// catalog tier's `[min, max]` range (and rejects numeric rolls on special placeholders).
fn validate_current_item_roll_bounds(
    cur: &CurrentItemInput,
    dto: &WandCatalogDto,
) -> Result<(), AppError> {
    for a in &cur.affixes {
        if a.special != AffixSpecial::None {
            if let Some(rolled) = a.rolled_value {
                return Err(AppError::BadRequest(format!(
                    "Специальный аффикс {:?} не может иметь числовое значение ролла ({rolled}).",
                    a.special
                )));
            }
            continue;
        }
        let Some(rolled) = a.rolled_value else {
            continue;
        };
        let Some(dto_fam) = dto.families.iter().find(|f| f.mod_group == a.mod_group) else {
            return Err(AppError::BadRequest(format!(
                "unknown current_item affix mod_group {}",
                a.mod_group
            )));
        };
        let Some(dto_tier) = dto_fam.tiers.iter().find(|t| t.tier == a.tier) else {
            return Err(AppError::BadRequest(format!(
                "unknown tier T{} for current_item affix mod_group {}",
                a.tier, a.mod_group
            )));
        };
        let Some(stat) = dto_tier.stats.first() else {
            return Err(AppError::BadRequest(format!(
                "Для мода #{} T{} не задан числовой диапазон ролла, но передано значение {rolled}.",
                a.mod_group, a.tier
            )));
        };
        let cat_q =
            family_catalyst_quality(dto_fam, cur.catalyst_type.map(|cat| (cat, cur.quality)));
        let (lo, hi) = effective_roll_bounds(
            stat.min,
            stat.max,
            cur.corrupted && a.provenance != Provenance::Fractured,
            cat_q,
        );
        if rolled < lo || rolled > hi {
            return Err(AppError::BadRequest(format!(
                "Значение ролла {rolled} для мода #{} T{} выходит за пределы каталога ({lo}..={hi}).",
                a.mod_group, a.tier
            )));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn encode_current_item(
    cur: &CurrentItemInput,
    class_id: &str,
    class_name_ru: &str,
    dto: Option<&WandCatalogDto>,
    families: &[ModFamilySpec],
    roll_thresholds: &HashMap<u16, Vec<i32>>,
    rule_profile: RuleProfile,
    allow_fracturing: bool,
) -> Result<(Option<ItemKey>, Vec<AffixDef>), AppError> {
    validate_sandbox_sockets(cur, class_id, class_name_ru)?;
    let mut normalized = cur.clone();
    normalize_sandbox_sockets(&mut normalized, class_id);
    let cur = &normalized;
    if let Some(catalog_dto) = dto {
        validate_current_item_roll_bounds(cur, catalog_dto)?;
    }
    if rule_profile == RuleProfile::Patch05
        && cur
            .affixes
            .iter()
            .filter(|a| a.provenance == Provenance::Fractured)
            .count()
            > 1
    {
        return Err(AppError::BadRequest(
            "В правилах PoE 2 0.5 допустим только один расколотый мод.".to_owned(),
        ));
    }
    let supports_astrid = item_class_supports_astrid(class_id);
    if cur.astrid_socketed && !supports_astrid {
        return Err(AppError::BadRequest(format!(
            "Изобретательность Астрид нельзя вставить в предметы класса «{class_name_ru}» ({class_id}) — нет гнёзд усилений"
        )));
    }
    let mut defs = vec![AffixDef::EMPTY];
    let mut prefixes = [AffixId::EMPTY; 3];
    let mut suffixes = [AffixId::EMPTY; 3];
    let mut p_cnt = 0usize;
    let mut s_cnt = 0usize;
    let mut has_fractured = false;
    let mut has_unrevealed_desecrated = false;
    let mut pending_forgemark_cnt = 0usize;
    let mut seen_excl: HashSet<u16> = HashSet::new();

    for a in &cur.affixes {
        if a.special != AffixSpecial::None {
            let slot = a.slot.unwrap_or(AffixSlot::Prefix);
            let raw_id = u32::try_from(defs.len())
                .ok()
                .and_then(AffixId::new)
                .ok_or_else(|| AppError::Internal("affix id overflow".to_owned()))?;
            let (mod_group, provenance, locked, is_crafted) = match a.special {
                AffixSpecial::PendingDesecrate { .. } => {
                    has_unrevealed_desecrated = true;
                    (u16::MAX, Provenance::Desecrated, false, false)
                }
                AffixSpecial::MarkOfAbyssalLord => {
                    let is_frac = a.provenance == Provenance::Fractured;
                    if is_frac {
                        has_fractured = true;
                    }
                    (
                        u16::MAX - 1,
                        if is_frac {
                            Provenance::Fractured
                        } else {
                            Provenance::Essence
                        },
                        is_frac,
                        true,
                    )
                }
                AffixSpecial::PendingForgemark { kind } => {
                    if kind > 2 {
                        return Err(AppError::BadRequest(format!(
                            "Неизвестный тип клейма кузни (PendingForgemark kind={kind}; допустимо 0..=2)."
                        )));
                    }
                    if rule_profile != RuleProfile::Patch10 || !allow_fracturing {
                        return Err(AppError::BadRequest(
                            "Нераскрытое клеймо кузни (PendingForgemark) допустимо только в профиле PoE 2 1.0 при разрешённом раскалывании."
                                .to_owned(),
                        ));
                    }
                    if a.provenance == Provenance::Fractured {
                        return Err(AppError::BadRequest(
                            "Нераскрытое клеймо кузни (PendingForgemark) не может быть расколотым."
                                .to_owned(),
                        ));
                    }
                    if cur.rarity != Rarity::Rare {
                        return Err(AppError::BadRequest(
                            "Нераскрытое клеймо кузни (PendingForgemark) допустимо только на редком предмете."
                                .to_owned(),
                        ));
                    }
                    pending_forgemark_cnt += 1;
                    if pending_forgemark_cnt > 1 {
                        return Err(AppError::BadRequest(
                            "Предмет может содержать не более одного нераскрытого клейма кузни."
                                .to_owned(),
                        ));
                    }
                    (u16::MAX - 2, Provenance::Normal, false, false)
                }
                AffixSpecial::None => unreachable!(),
            };
            defs.push(AffixDef {
                id: raw_id,
                slot,
                mod_group,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance,
                locked,
                is_crafted,
                special: a.special,
            });
            match slot {
                AffixSlot::Prefix => {
                    if p_cnt >= 3 {
                        return Err(AppError::BadRequest(
                            "current_item has more than 3 prefix affixes".to_owned(),
                        ));
                    }
                    prefixes[p_cnt] = raw_id;
                    p_cnt += 1;
                }
                AffixSlot::Suffix => {
                    if s_cnt >= 3 {
                        return Err(AppError::BadRequest(
                            "current_item has more than 3 suffix affixes".to_owned(),
                        ));
                    }
                    suffixes[s_cnt] = raw_id;
                    s_cnt += 1;
                }
            }
            continue;
        }
        let Some(fam) = families.iter().find(|f| f.mod_group == a.mod_group) else {
            return Err(AppError::BadRequest(format!(
                "unknown current_item affix mod_group {}",
                a.mod_group
            )));
        };
        // Reject starting items containing mutually-exclusive mod families.
        let excl_list: &[u16] = if fam.exclusion_groups.is_empty() {
            std::slice::from_ref(&fam.mod_group)
        } else {
            &fam.exclusion_groups
        };
        for &eg in excl_list {
            if !seen_excl.insert(eg) {
                return Err(AppError::BadRequest(format!(
                    "current_item contains mutually exclusive affix families (exclusion_group {eg})"
                )));
            }
        }
        let Some(tier_spec) = fam.tiers.iter().find(|t| t.tier == a.tier) else {
            return Err(AppError::BadRequest(format!(
                "unknown tier T{} for current_item affix mod_group {}",
                a.tier, a.mod_group
            )));
        };
        let ilvl = tier_spec.ilvl_req;
        let dto_tier = dto.and_then(|d| {
            d.families
                .iter()
                .find(|f| f.mod_group == a.mod_group)
                .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
        });
        let is_patch10_breach =
            rule_profile == RuleProfile::Patch10 && dto_tier.is_some_and(WandModTierDto::is_breach);
        let eff_provenance = if is_patch10_breach {
            Provenance::Fractured
        } else {
            a.provenance
        };
        if eff_provenance == Provenance::Fractured {
            has_fractured = true;
        }
        let raw_bounds = dto_tier
            .and_then(|t| t.stats.first())
            .map(|s| (s.min.min(s.max), s.min.max(s.max)));
        let base_rolled = a.rolled_value.map(|rolled| {
            unscale_affix_roll_for_item(
                rolled,
                fam.tag_mask,
                cur.corrupted && eff_provenance != Provenance::Fractured,
                cur.catalyst_type,
                cur.quality,
                raw_bounds,
            )
        });
        // Never trust client-supplied `a.roll_class`: when `rolled_value` is unknown (`None`),
        // `roll_class` MUST be `0` (matching `SimContext::compute_roll_class`). Catalysed display
        // rolls are unscaled to their true underlying base roll so consuming quality never turns
        // a false-GOAL item into a miss.
        let roll_class =
            if let (Some(rolled), Some(ts)) = (base_rolled, roll_thresholds.get(&a.mod_group)) {
                roll_class_for_value(rolled, ts)
            } else {
                0
            };
        let raw_id = u32::try_from(defs.len())
            .ok()
            .and_then(AffixId::new)
            .ok_or_else(|| AppError::Internal("affix id overflow".to_owned()))?;
        defs.push(AffixDef {
            id: raw_id,
            slot: fam.slot,
            mod_group: a.mod_group,
            tier: a.tier.max(1),
            roll_class,
            ilvl,
            tag_mask: fam.tag_mask,
            provenance: eff_provenance,
            locked: eff_provenance == Provenance::Fractured,
            is_crafted: a.is_crafted || a.provenance == Provenance::Essence || is_patch10_breach,
            special: AffixSpecial::None,
        });
        match fam.slot {
            AffixSlot::Prefix => {
                if p_cnt >= 3 {
                    return Err(AppError::BadRequest(
                        "current_item has more than 3 prefix affixes".to_owned(),
                    ));
                }
                prefixes[p_cnt] = raw_id;
                p_cnt += 1;
            }
            AffixSlot::Suffix => {
                if s_cnt >= 3 {
                    return Err(AppError::BadRequest(
                        "current_item has more than 3 suffix affixes".to_owned(),
                    ));
                }
                suffixes[s_cnt] = raw_id;
                s_cnt += 1;
            }
        }
    }

    let mut raw_flags = ItemFlags::with_rarity(cur.rarity).raw();
    if cur.corrupted {
        raw_flags |= ItemFlags::CORRUPTED;
    }
    if cur.mirrored {
        raw_flags |= ItemFlags::MIRRORED;
    }
    if has_fractured {
        raw_flags |= ItemFlags::HAS_FRACTURED;
    }
    if has_unrevealed_desecrated {
        raw_flags |= ItemFlags::HAS_UNREVEALED_DESECRATED;
    }
    let socket_state = if cur.astrid_socketed {
        AugmentSocketState::AstridSocketed
    } else if !supports_astrid {
        AugmentSocketState::CanAddSocket
    } else if cur.has_open_augment_socket {
        AugmentSocketState::UsableSocket
    } else if cur.can_add_augment_socket && !cur.corrupted {
        AugmentSocketState::CanAddSocket
    } else {
        AugmentSocketState::CannotSocket
    };
    let flags = ItemFlags::from_raw(raw_flags).with_augment_socket_state(socket_state);
    let key = ItemKey::new(prefixes, suffixes, flags);
    Ok((Some(key), defs))
}

fn detect_clipboard_item_class(
    parsed: &ParsedClipboardItem,
    catalog: &CatalogData,
) -> Option<&'static ItemClassSpec> {
    let raw_class = parsed.item_class.trim();
    let legacy_shield = is_legacy_shield_class_label(raw_class);
    if !raw_class.is_empty()
        && !legacy_shield
        && let Some(spec) = find_item_class_spec(raw_class)
    {
        return Some(spec);
    }
    // Fallback (and primary disambiguator for legacy `Item Class: Shields`): match against base
    // item names across all 19 craftable classes so CrestShield / Targe / Buckler resolve accurately.
    for spec in ITEM_CLASS_SPECS {
        let bases = bases_sorted_for_class(catalog, spec.id);
        if bases.is_empty() {
            continue;
        }
        let en_names: Vec<&str> = bases.iter().map(|b| b.name_en.as_str()).collect();
        if parsed.resolve_base_type(&en_names).is_some() {
            return Some(spec);
        }
        let ru_names: Vec<String> = bases
            .iter()
            .filter_map(|b| b.name_ru.as_deref().map(clean_ggg_ru_text))
            .filter(|s| !s.is_empty())
            .collect();
        let ru_refs: Vec<&str> = ru_names.iter().map(String::as_str).collect();
        if !ru_refs.is_empty() && parsed.resolve_base_type(&ru_refs).is_some() {
            return Some(spec);
        }
    }
    if legacy_shield {
        return find_item_class_spec(raw_class);
    }
    // Last-resort substring check for Russian/English base types when catalog is minimal fallback.
    let bt_low = parsed.base_type.to_ascii_lowercase();
    if bt_low.contains("wand") || parsed.base_type.contains("жезл") {
        return find_item_class_spec("Wand");
    }
    None
}

enum BaseDisambiguation<'a> {
    None,
    Unique(&'a WandBaseDto),
    Ambiguous { base_name: String, count: usize },
}

fn parse_implicit_pattern(imp: &str) -> (String, Vec<(f64, f64)>) {
    let norm = normalize_clipboard_line_for_match(imp).replace('…', "~");
    let mut skel = String::with_capacity(norm.len());
    let mut bounds = Vec::new();
    let bytes = norm.as_bytes();
    let mut i = 0usize;
    while i < norm.len() {
        let prev_is_alnum = skel.chars().last().is_some_and(char::is_alphanumeric);
        let at_num_start = bytes[i].is_ascii_digit()
            || (bytes[i] == b'-'
                && !prev_is_alnum
                && bytes.get(i + 1).is_some_and(u8::is_ascii_digit));
        if at_num_start && let Some((a, len_a)) = parse_leading_f64(&norm[i..]) {
            let mut end = i + len_a;
            let mut hi = a;
            if matches!(bytes.get(end), Some(b'-' | b'~'))
                && let Some((b, len_b)) = parse_leading_f64(&norm[end + 1..])
            {
                hi = b;
                end = end + 1 + len_b;
            }
            bounds.push((a.min(hi), a.max(hi)));
            skel.push('#');
            i = end;
            continue;
        }
        let ch = norm[i..].chars().next().unwrap_or(' ');
        skel.push(ch);
        i += ch.len_utf8();
    }
    (skel, bounds)
}

fn implicit_content_words(skel: &str) -> BTreeSet<String> {
    let mut words = BTreeSet::new();
    let mut cur = String::new();
    let push_word = |w: &mut String, out: &mut BTreeSet<String>| {
        if w.is_empty() {
            return;
        }
        let norm = match w.as_str() {
            "resistances" => "resistance",
            "attributes" => "attribute",
            "skills" => "skill",
            "attacks" => "attack",
            "spells" => "spell",
            other => other,
        };
        if !matches!(
            norm,
            "to" | "of" | "the" | "a" | "an" | "damage" | "к" | "и" | "от" | "по" | "в"
        ) {
            out.insert(norm.to_owned());
        }
        w.clear();
    };
    for ch in skel.chars() {
        if ch.is_alphanumeric() {
            cur.push(ch);
        } else {
            push_word(&mut cur, &mut words);
        }
    }
    push_word(&mut cur, &mut words);
    words
}

fn implicit_matches_line_strict(imp: &str, norm_line: &str) -> bool {
    let (tmpl, bounds) = parse_implicit_pattern(imp);
    if bounds.is_empty() && imp.contains(':') {
        let imp_low = imp.to_lowercase();
        let skill_tail = imp_low
            .split(':')
            .nth(1)
            .map_or(imp_low.as_str(), str::trim);
        return !skill_tail.is_empty() && norm_line.contains(skill_tail);
    }
    let Some(nums) = match_csd_template_captures(&tmpl, norm_line) else {
        return false;
    };
    nums.len() == bounds.len()
        && nums
            .iter()
            .zip(bounds.iter())
            .all(|(&v, &(lo, hi))| v >= lo - 1e-6 && v <= hi + 1e-6)
}

fn implicit_matches_line_legacy_words(imp: &str, norm_line: &str) -> bool {
    let (imp_skel, imp_bounds) = parse_implicit_pattern(imp);
    let (line_skel, line_bounds) = parse_implicit_pattern(norm_line);
    if imp_bounds.is_empty() || imp_bounds.len() != line_bounds.len() {
        return false;
    }
    let bounds_ok = line_bounds
        .iter()
        .zip(imp_bounds.iter())
        .all(|(&(lv, _), &(lo, hi))| lv >= lo - 1e-6 && lv <= hi + 1e-6);
    if !bounds_ok {
        return false;
    }
    let imp_words = implicit_content_words(&imp_skel);
    let line_words = implicit_content_words(&line_skel);
    !imp_words.is_empty() && imp_words == line_words
}

fn score_candidate_implicit_mods(
    b: &WandBaseDto,
    norm_lines: &[String],
    matcher: fn(&str, &str) -> bool,
) -> (bool, usize) {
    let slot_count = b.implicit_mods_en.len().max(b.implicit_mods_ru.len());
    if slot_count == 0 {
        return (false, 0);
    }
    let mut hits = 0usize;
    for idx in 0..slot_count {
        let en = b.implicit_mods_en.get(idx).map(String::as_str);
        let ru = b.implicit_mods_ru.get(idx).map(String::as_str);
        let hit = norm_lines.iter().any(|line| {
            en.is_some_and(|imp| matcher(imp, line)) || ru.is_some_and(|imp| matcher(imp, line))
        });
        if hit {
            hits += 1;
        }
    }
    (hits == slot_count, hits)
}

fn disambiguate_bases<'a>(
    candidates: &[&'a WandBaseDto],
    implicit_lines: &[String],
) -> BaseDisambiguation<'a> {
    match candidates {
        [] => return BaseDisambiguation::None,
        [single] => return BaseDisambiguation::Unique(single),
        _ => {}
    }
    let base_name = candidates[0].name_en.clone();
    if implicit_lines.is_empty() {
        return BaseDisambiguation::Ambiguous {
            base_name,
            count: candidates.len(),
        };
    }
    let norm_lines: Vec<String> = implicit_lines
        .iter()
        .map(|l| normalize_clipboard_line_for_match(l))
        .filter(|l| !l.is_empty())
        .collect();
    if norm_lines.is_empty() {
        return BaseDisambiguation::Ambiguous {
            base_name,
            count: candidates.len(),
        };
    }

    for matcher in [
        implicit_matches_line_strict as fn(&str, &str) -> bool,
        implicit_matches_line_legacy_words as fn(&str, &str) -> bool,
    ] {
        let mut best_score = (false, 0usize);
        let mut winners: Vec<&WandBaseDto> = Vec::new();
        for &cand in candidates {
            let sc = score_candidate_implicit_mods(cand, &norm_lines, matcher);
            if sc.1 == 0 {
                continue;
            }
            if sc > best_score {
                best_score = sc;
                winners.clear();
                winners.push(cand);
            } else if sc == best_score {
                winners.push(cand);
            }
        }
        if winners.len() == 1 {
            return BaseDisambiguation::Unique(winners[0]);
        }
        if winners.len() > 1 {
            return BaseDisambiguation::Ambiguous {
                base_name,
                count: winners.len(),
            };
        }
    }

    BaseDisambiguation::Ambiguous {
        base_name,
        count: candidates.len(),
    }
}

struct HybridPairCandidate<'a> {
    line_i: usize,
    affix_i: usize,
    line_j: usize,
    affix_j: usize,
    origin: ModOriginFilter,
    hybrids: Vec<&'a WandModFamilyDto>,
}

/// Parses `PoE` 2 `Ctrl+C` clipboard text and maps recognized mods to catalog `mod_group` + tier
/// for any supported craftable `PoE` 2 item class.
///
/// # Errors
/// Returns [`AppError::Clipboard`] if the clipboard text is not a valid `PoE` 2 item.
#[allow(clippy::too_many_lines)]
pub fn parse_and_match_clipboard(
    text: &str,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<ClipboardMatchResponse, AppError> {
    let parsed = parse_clipboard_item(text)?;
    let detected_spec = detect_clipboard_item_class(&parsed, catalog);
    let detected_item_class = detected_spec.map(|s| s.id.to_owned());
    let is_craftable_class = detected_spec.is_some();
    let is_wand = detected_spec.is_some_and(|s| s.id == "Wand");

    let target_class_id = detected_spec.map_or("Wand", |s| s.id);
    let dto = build_item_catalog_dto(target_class_id, catalog, weights, prices, data_dir);

    let en_names: Vec<&str> = dto.bases.iter().map(|b| b.name_en.as_str()).collect();
    let ru_names: Vec<&str> = dto.bases.iter().map(|b| b.name_ru.as_str()).collect();
    // Collect parsed implicit lines PLUS raw `Grants Skill:` / `Дарует умение:` / `(implicit)`
    // lines (since `parse_clipboard_item` strips inherent skill headers before mod classification),
    // excluding explicit mods so explicit rolls can never falsely disambiguate an ambiguous base!
    let mut implicit_lines: Vec<String> = parsed
        .mods
        .iter()
        .filter(|m| m.kind == ModLineKind::Implicit)
        .map(|m| m.text.clone())
        .collect();
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let low = trimmed.to_lowercase();
        if low.starts_with("grants skill:")
            || low.starts_with("дарует умение:")
            || low.ends_with("(implicit)")
            || low.ends_with("(собственный)")
            || low.ends_with("(собственное)")
        {
            implicit_lines.push(trimmed.to_owned());
        }
    }
    let base_resolution = if is_craftable_class {
        if let Some(n) = parsed.resolve_base_type(&en_names) {
            let cands: Vec<&WandBaseDto> = dto.bases.iter().filter(|b| b.name_en == n).collect();
            disambiguate_bases(&cands, &implicit_lines)
        } else if let Some(n) = parsed.resolve_base_type(&ru_names) {
            let cands: Vec<&WandBaseDto> = dto.bases.iter().filter(|b| b.name_ru == n).collect();
            disambiguate_bases(&cands, &implicit_lines)
        } else {
            BaseDisambiguation::None
        }
    } else {
        BaseDisambiguation::None
    };
    let (matched_base, ambiguous_base) = match base_resolution {
        BaseDisambiguation::Unique(b) => (Some(b), None),
        BaseDisambiguation::Ambiguous { base_name, count } => (None, Some((base_name, count))),
        BaseDisambiguation::None => (None, None),
    };

    let matched_base_id = matched_base.map(|b| b.base_id);
    let mut matched_affixes = Vec::new();
    let mut unmatched_mods = Vec::new();
    let mut ambiguous_mods = Vec::new();
    let mut astrid_socketed = false;
    let mut has_hybrid_ambiguity = false;

    let mut active_lines: Vec<&poe2_core::ParsedModLine> = Vec::new();
    for line in &parsed.mods {
        // Detect socketed `Astrid's Creativity` rune lines before skipping non-explicit lines.
        if line.kind == ModLineKind::Rune {
            if is_astrids_creativity_rune_line(&line.text) {
                astrid_socketed = true;
            }
            continue;
        }
        // Implicit and enchant lines do not occupy explicit crafting affix slots.
        if matches!(line.kind, ModLineKind::Implicit | ModLineKind::Enchant) {
            continue;
        }
        active_lines.push(line);
    }

    let catalyst_opt = (parsed.quality > 0)
        .then_some(parsed.catalyst_type)
        .flatten()
        .map(|c| (c, parsed.quality));

    // Pass 1: match each headered hybrid line or individual explicit line respecting base
    // compatibility, `Ctrl+Alt+C` header slot/name, and `(crafted)` / `(desecrated)` / natural origin.
    let mut line_matches: Vec<LineMatch<'_>> = Vec::with_capacity(active_lines.len());
    for line in &active_lines {
        let origin = line_origin_filter(line);
        let header = mod_header_hint(line);
        // Never split one advanced hybrid header into multiple independent affixes.
        let matched = if let Some((a, b)) = line.text.split_once('\n') {
            if b.contains('\n') {
                LineMatch::Unmatched
            } else {
                match_hybrid_mod_pair_with_csd(
                    a,
                    b,
                    &dto,
                    Some(&catalog.mod_descriptions),
                    matched_base_id,
                    origin,
                    parsed.item_level,
                    header,
                    false,
                    true,
                    catalyst_opt,
                )
            }
        } else {
            match_single_mod_line_with_csd(
                &line.text,
                &dto,
                Some(&catalog.mod_descriptions),
                matched_base_id,
                origin,
                parsed.item_level,
                header,
                true,
                catalyst_opt,
            )
        };
        line_matches.push(matched);
    }

    // Pass 2: if one or both unheadered single lines could NOT match as single mods, check
    // whether a pair with matching origin resolves cleanly as a 2-line hybrid mod.
    let mut consumed = vec![false; active_lines.len()];
    let mut unmatched_hybrid_pairs: Vec<(usize, usize, LineMatch<'_>)> = Vec::new();
    for i in 0..active_lines.len() {
        let li = active_lines[i];
        if li.has_header || li.text.contains('\n') {
            continue;
        }
        for j in (i + 1)..active_lines.len() {
            let lj = active_lines[j];
            if lj.has_header
                || lj.text.contains('\n')
                || li.kind != lj.kind
                || li.is_crafted != lj.is_crafted
            {
                continue;
            }
            let at_least_one_unmatched = matches!(line_matches[i], LineMatch::Unmatched)
                || matches!(line_matches[j], LineMatch::Unmatched);
            if !at_least_one_unmatched {
                continue;
            }
            let origin = line_origin_filter(li);
            let hyb = match_hybrid_mod_pair_with_csd(
                &li.text,
                &lj.text,
                &dto,
                Some(&catalog.mod_descriptions),
                matched_base_id,
                origin,
                parsed.item_level,
                ModHeaderHint::default(),
                true,
                true,
                catalyst_opt,
            );
            if !matches!(hyb, LineMatch::Unmatched) {
                unmatched_hybrid_pairs.push((i, j, hyb));
            }
        }
    }
    if !unmatched_hybrid_pairs.is_empty() {
        let mut pair_degree = vec![0usize; active_lines.len()];
        for &(i, j, _) in &unmatched_hybrid_pairs {
            pair_degree[i] += 1;
            pair_degree[j] += 1;
        }
        for (i, j, hyb) in unmatched_hybrid_pairs {
            if consumed[i] || consumed[j] {
                continue;
            }
            let li = active_lines[i];
            let lj = active_lines[j];
            let provenance = match li.kind {
                ModLineKind::Fractured => Provenance::Fractured,
                ModLineKind::Desecrated => Provenance::Desecrated,
                ModLineKind::Crafted => Provenance::Essence,
                _ => Provenance::Normal,
            };
            if pair_degree[i] == 1 && pair_degree[j] == 1 {
                consumed[i] = true;
                consumed[j] = true;
                match hyb {
                    LineMatch::Matched(fam, tier, nums) => {
                        matched_affixes.push(MatchedClipboardAffix {
                            raw_text: format!("{}\n{}", li.text, lj.text),
                            kind: li.kind,
                            mod_group: fam.mod_group,
                            mod_id: tier.mod_id.clone(),
                            label_en: fam.label_en.clone(),
                            label_ru: fam.label_ru.clone(),
                            slot: fam.slot,
                            tier: tier.tier,
                            provenance,
                            rolled_values: nums,
                            is_crafted: li.is_crafted
                                || provenance == Provenance::Essence
                                || tier.is_essence_only,
                        });
                    }
                    LineMatch::Ambiguous(candidate_labels) => {
                        has_hybrid_ambiguity = true;
                        ambiguous_mods.push(AmbiguousClipboardMod {
                            raw_text: format!("{} + {}", li.text, lj.text),
                            kind: li.kind,
                            candidate_labels,
                        });
                    }
                    LineMatch::Unmatched => {}
                }
            } else {
                has_hybrid_ambiguity = true;
                let labels = match hyb {
                    LineMatch::Matched(fam, tier, _) => {
                        vec![format_ambiguous_candidate_label(fam, tier)]
                    }
                    LineMatch::Ambiguous(labels) => labels,
                    LineMatch::Unmatched => Vec::new(),
                };
                ambiguous_mods.push(AmbiguousClipboardMod {
                    raw_text: format!("{} + {}", li.text, lj.text),
                    kind: li.kind,
                    candidate_labels: labels,
                });
            }
        }
    }

    // Pass 3: emit all remaining unconsumed line results and track unheadered single-line matches
    // for generalized hybrid-vs-two-singles ambiguity detection.
    let mut single_matched_entries: Vec<(usize, usize)> = Vec::new();
    for (idx, (line, matched)) in active_lines.iter().zip(line_matches).enumerate() {
        if consumed[idx] {
            continue;
        }
        let provenance = match line.kind {
            ModLineKind::Fractured => Provenance::Fractured,
            ModLineKind::Desecrated => Provenance::Desecrated,
            ModLineKind::Crafted => Provenance::Essence,
            _ => Provenance::Normal,
        };
        match matched {
            LineMatch::Unmatched => unmatched_mods.push(line.text.clone()),
            LineMatch::Matched(fam, tier, nums) => {
                let affix_idx = matched_affixes.len();
                matched_affixes.push(MatchedClipboardAffix {
                    raw_text: line.text.clone(),
                    kind: line.kind,
                    mod_group: fam.mod_group,
                    mod_id: tier.mod_id.clone(),
                    label_en: fam.label_en.clone(),
                    label_ru: fam.label_ru.clone(),
                    slot: fam.slot,
                    tier: tier.tier,
                    provenance,
                    rolled_values: nums,
                    is_crafted: line.is_crafted
                        || provenance == Provenance::Essence
                        || tier.is_essence_only,
                });
                if !line.has_header && !line.text.contains('\n') {
                    single_matched_entries.push((idx, affix_idx));
                }
            }
            LineMatch::Ambiguous(candidate_labels) => {
                ambiguous_mods.push(AmbiguousClipboardMod {
                    raw_text: line.text.clone(),
                    kind: line.kind,
                    candidate_labels,
                });
            }
        }
    }

    // Generalized slot-capacity-aware hybrid-vs-singles disambiguation for ANY pair of unheadered
    // explicit lines (including cross-slot pairs such as Bow Phys% Prefix + Accuracy Suffix <->
    // Hybrid Phys%/Acc Prefix, as well as Wand Spell Damage + Mana).
    let max_per_side: usize = match parsed.rarity {
        Some(Rarity::Magic) => 1,
        Some(Rarity::Normal) => 0,
        _ => 3,
    };
    let current_prefixes = matched_affixes
        .iter()
        .filter(|m| m.slot == AffixSlot::Prefix)
        .count();
    let current_suffixes = matched_affixes
        .iter()
        .filter(|m| m.slot == AffixSlot::Suffix)
        .count();
    let singles_slot_feasible =
        current_prefixes <= max_per_side && current_suffixes <= max_per_side;
    let replace_fits = |slot_a: AffixSlot, slot_b: AffixSlot, hybrid_slot: AffixSlot| -> bool {
        let rm_p =
            usize::from(slot_a == AffixSlot::Prefix) + usize::from(slot_b == AffixSlot::Prefix);
        let rm_s =
            usize::from(slot_a == AffixSlot::Suffix) + usize::from(slot_b == AffixSlot::Suffix);
        let new_p = current_prefixes - rm_p + usize::from(hybrid_slot == AffixSlot::Prefix);
        let new_s = current_suffixes - rm_s + usize::from(hybrid_slot == AffixSlot::Suffix);
        new_p <= max_per_side && new_s <= max_per_side
    };

    let mut candidate_pairs: Vec<HybridPairCandidate<'_>> = Vec::new();
    for p in 0..single_matched_entries.len() {
        let (line_i, affix_i) = single_matched_entries[p];
        let li = active_lines[line_i];
        let origin = line_origin_filter(li);
        for &(line_j, affix_j) in &single_matched_entries[(p + 1)..] {
            let lj = active_lines[line_j];
            if li.kind != lj.kind || li.is_crafted != lj.is_crafted {
                continue;
            }
            let a = &matched_affixes[affix_i];
            let b = &matched_affixes[affix_j];
            let matching_hybrids = find_matching_hybrid_families_for_pair(
                a,
                b,
                &dto,
                Some(&catalog.mod_descriptions),
                matched_base_id,
                origin,
                parsed.item_level,
                catalyst_opt,
            );
            if !matching_hybrids.is_empty() {
                candidate_pairs.push(HybridPairCandidate {
                    line_i,
                    affix_i,
                    line_j,
                    affix_j,
                    origin,
                    hybrids: matching_hybrids,
                });
            }
        }
    }

    let push_hybrid_ambiguity = |ambiguous_mods: &mut Vec<AmbiguousClipboardMod>,
                                 a: &MatchedClipboardAffix,
                                 b: &MatchedClipboardAffix,
                                 hybrids: Vec<&WandModFamilyDto>| {
        let mut candidate_labels: Vec<String> = hybrids
            .into_iter()
            .map(|hf| {
                let slot_ru = match hf.slot {
                    AffixSlot::Prefix => "префикс",
                    AffixSlot::Suffix => "суффикс",
                };
                format!("1 гибридный {slot_ru}: {} ({})", hf.label_ru, hf.label_en)
            })
            .collect();
        candidate_labels.push(format!("2 отдельных мода: {} + {}", a.label_ru, b.label_ru));
        ambiguous_mods.push(AmbiguousClipboardMod {
            raw_text: format!("{} + {}", a.raw_text, b.raw_text),
            kind: a.kind,
            candidate_labels,
        });
    };

    if singles_slot_feasible {
        for pair in candidate_pairs {
            let a = &matched_affixes[pair.affix_i];
            let b = &matched_affixes[pair.affix_j];
            let feasible_hybrids: Vec<&WandModFamilyDto> = pair
                .hybrids
                .into_iter()
                .filter(|hf| replace_fits(a.slot, b.slot, hf.slot))
                .collect();
            if !feasible_hybrids.is_empty() {
                has_hybrid_ambiguity = true;
                push_hybrid_ambiguity(&mut ambiguous_mods, a, b, feasible_hybrids);
            }
        }
    } else {
        let mut feasible_pairs: Vec<HybridPairCandidate<'_>> = Vec::new();
        let mut infeasible_pairs: Vec<HybridPairCandidate<'_>> = Vec::new();
        for mut pair in candidate_pairs {
            let slot_a = matched_affixes[pair.affix_i].slot;
            let slot_b = matched_affixes[pair.affix_j].slot;
            let feasible_hybrids: Vec<&WandModFamilyDto> = pair
                .hybrids
                .iter()
                .copied()
                .filter(|hf| replace_fits(slot_a, slot_b, hf.slot))
                .collect();
            if feasible_hybrids.is_empty() {
                infeasible_pairs.push(pair);
            } else {
                pair.hybrids = feasible_hybrids;
                feasible_pairs.push(pair);
            }
        }
        if feasible_pairs.len() == 1
            && let Some(pair) = feasible_pairs.pop()
        {
            let li = active_lines[pair.line_i];
            let lj = active_lines[pair.line_j];
            let slot_a = matched_affixes[pair.affix_i].slot;
            let slot_b = matched_affixes[pair.affix_j].slot;
            let hyb = match_hybrid_mod_pair_with_csd(
                &li.text,
                &lj.text,
                &dto,
                Some(&catalog.mod_descriptions),
                matched_base_id,
                pair.origin,
                parsed.item_level,
                ModHeaderHint::default(),
                true,
                true,
                catalyst_opt,
            );
            match hyb {
                LineMatch::Matched(fam, tier, nums) if replace_fits(slot_a, slot_b, fam.slot) => {
                    let provenance = match li.kind {
                        ModLineKind::Fractured => Provenance::Fractured,
                        ModLineKind::Desecrated => Provenance::Desecrated,
                        ModLineKind::Crafted => Provenance::Essence,
                        _ => Provenance::Normal,
                    };
                    let hybrid_affix = MatchedClipboardAffix {
                        raw_text: format!("{}\n{}", li.text, lj.text),
                        kind: li.kind,
                        mod_group: fam.mod_group,
                        mod_id: tier.mod_id.clone(),
                        label_en: fam.label_en.clone(),
                        label_ru: fam.label_ru.clone(),
                        slot: fam.slot,
                        tier: tier.tier,
                        provenance,
                        rolled_values: nums,
                        is_crafted: li.is_crafted
                            || provenance == Provenance::Essence
                            || tier.is_essence_only,
                    };
                    let (keep_idx, drop_idx) = if pair.affix_i < pair.affix_j {
                        (pair.affix_i, pair.affix_j)
                    } else {
                        (pair.affix_j, pair.affix_i)
                    };
                    matched_affixes[keep_idx] = hybrid_affix;
                    matched_affixes.remove(drop_idx);
                }
                LineMatch::Ambiguous(candidate_labels) => {
                    has_hybrid_ambiguity = true;
                    ambiguous_mods.push(AmbiguousClipboardMod {
                        raw_text: format!("{} + {}", li.text, lj.text),
                        kind: li.kind,
                        candidate_labels,
                    });
                }
                _ => {
                    has_hybrid_ambiguity = true;
                    let a = &matched_affixes[pair.affix_i];
                    let b = &matched_affixes[pair.affix_j];
                    push_hybrid_ambiguity(&mut ambiguous_mods, a, b, pair.hybrids);
                }
            }
        } else {
            let pairs_to_flag = if feasible_pairs.is_empty() {
                infeasible_pairs
            } else {
                feasible_pairs
            };
            for pair in pairs_to_flag {
                has_hybrid_ambiguity = true;
                let a = &matched_affixes[pair.affix_i];
                let b = &matched_affixes[pair.affix_j];
                push_hybrid_ambiguity(&mut ambiguous_mods, a, b, pair.hybrids);
            }
        }
    }

    let block_reason = if !is_craftable_class {
        Some(format!(
            "Класс предмета «{}» пока не поддерживается для крафта",
            if parsed.item_class.trim().is_empty() {
                "неизвестный"
            } else {
                parsed.item_class.trim()
            }
        ))
    } else if parsed.corrupted {
        Some("Предмет осквернён (Corrupted) — крафт невозможен".to_owned())
    } else if parsed.mirrored {
        Some("Предмет отражён (Mirrored) — крафт невозможен".to_owned())
    } else if parsed.unidentified {
        Some("Предмет не опознан (Unidentified)".to_owned())
    } else if parsed.rarity == Some(Rarity::Unique) {
        Some("Уникальный предмет нельзя крафтить сферами".to_owned())
    } else if let Some((ref base_name, count)) = ambiguous_base {
        if parsed.item_level.is_none() {
            Some(format!(
                "Найдено несколько вариантов базы «{base_name}» ({count}) и отсутствует уровень предмета (ilvl) — выберите точную базу и укажите ilvl вручную в Конструкторе"
            ))
        } else {
            Some(format!(
                "Найдено несколько вариантов базы «{base_name}» ({count}) — невозможно однозначно определить базу по собственным свойствам; выберите точную базу вручную в Конструкторе"
            ))
        }
    } else if matched_base.is_none() && parsed.item_level.is_none() {
        Some(
            "База предмета не распознана и отсутствует уровень предмета (ilvl) — выберите базу и укажите ilvl вручную в Конструкторе"
                .to_owned(),
        )
    } else if matched_base.is_none() {
        Some(
            "База предмета не распознана в каталоге — выберите базу вручную в Конструкторе перед расчётом"
                .to_owned(),
        )
    } else if parsed.item_level.is_none() {
        Some(
            "Отсутствует уровень предмета (Item Level / Уровень предмета) — укажите ilvl вручную в Конструкторе"
                .to_owned(),
        )
    } else if !unmatched_mods.is_empty() {
        Some(format!(
            "Не удалось однозначно сопоставить моды ({}): расчёт с этого предмета заблокирован, чтобы не исказить слоты",
            unmatched_mods.len()
        ))
    } else if !ambiguous_mods.is_empty() {
        if has_hybrid_ambiguity {
            Some(format!(
                "Неоднозначность гибридного мода ({}): строки могут быть как 1 гибридным модом, так и 2 отдельными — подтвердите состав модов в Конструкторе (или скопируйте через Ctrl+Alt+C)",
                ambiguous_mods.len()
            ))
        } else {
            Some(format!(
                "Неоднозначные моды ({}): совпало несколько тиров/модов с одинаковым значением — уточните состав в Конструкторе перед стартом с предмета",
                ambiguous_mods.len()
            ))
        }
    } else {
        None
    };

    let can_use_as_start =
        block_reason.is_none() && matched_base.is_some() && parsed.item_level.is_some();
    let max_class_sockets = item_class_max_augment_sockets(target_class_id);
    let supports_astrid_class = max_class_sockets > 0;
    let start_astrid = astrid_socketed && supports_astrid_class;
    let start_usable_socket =
        parsed.has_open_augment_socket && supports_astrid_class && !start_astrid;
    let start_can_add_socket = supports_astrid_class
        && !start_astrid
        && !parsed.corrupted
        && parsed.augment_sockets < max_class_sockets;
    let starting_item = if can_use_as_start {
        let start_socket_slots = if supports_astrid_class {
            let count = usize::from(parsed.augment_sockets);
            let mut slots = Vec::with_capacity(count.max(usize::from(start_astrid)));
            if parsed.has_open_augment_socket && !start_astrid {
                slots.resize(count, SandboxSocketSlot::Empty);
            } else if count > 0 || start_astrid {
                if start_astrid {
                    slots.push(SandboxSocketSlot::Astrid);
                } else {
                    slots.push(SandboxSocketSlot::Occupied);
                }
                while slots.len() < count {
                    slots.push(SandboxSocketSlot::Unknown);
                }
            }
            Some(slots)
        } else {
            None
        };
        let mut item = CurrentItemInput {
            rarity: parsed.rarity.unwrap_or(Rarity::Rare),
            base_id: matched_base.map(|b| b.base_id),
            ilvl: parsed.item_level,
            affixes: matched_affixes
                .iter()
                .map(|m| CurrentAffixInput {
                    mod_group: m.mod_group,
                    tier: m.tier,
                    roll_class: 0,
                    provenance: m.provenance,
                    rolled_value: m.rolled_values.first().copied(),
                    is_crafted: m.is_crafted || m.provenance == Provenance::Essence,
                    special: AffixSpecial::None,
                    slot: None,
                })
                .collect(),
            corrupted: parsed.corrupted,
            mirrored: parsed.mirrored,
            astrid_socketed: start_astrid,
            has_open_augment_socket: start_usable_socket,
            can_add_augment_socket: start_can_add_socket,
            augment_socket_slots: start_socket_slots,
            quality: parsed.quality,
            catalyst_type: parsed.catalyst_type,
            lock_seed: None,
        };
        normalize_sandbox_sockets(&mut item, target_class_id);
        Some(item)
    } else {
        None
    };

    Ok(ClipboardMatchResponse {
        parsed,
        is_wand,
        detected_item_class,
        is_craftable_class,
        matched_base_id: matched_base.map(|b| b.base_id),
        matched_base_key: matched_base.map(|b| b.id.clone()),
        matched_base_name_en: matched_base.map(|b| b.name_en.clone()),
        matched_base_name_ru: matched_base.map(|b| b.name_ru.clone()),
        matched_affixes,
        unmatched_mods,
        ambiguous_mods,
        can_use_as_start,
        block_reason,
        starting_item,
    })
}

fn extract_integers(s: &str) -> Vec<i32> {
    let mut out = Vec::new();
    let mut cur: Option<i32> = None;
    let mut neg = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            let d = i32::from(ch as u8 - b'0');
            let val = cur.unwrap_or(0).saturating_mul(10).saturating_add(d);
            cur = Some(val);
        } else if ch == '-' && cur.is_none() {
            neg = true;
        } else {
            if let Some(v) = cur.take() {
                out.push(if neg { -v } else { v });
            }
            neg = false;
        }
    }
    if let Some(v) = cur {
        out.push(if neg { -v } else { v });
    }
    out
}

/// Returns `true` iff `m` is banned on `base_tags`:
/// - Always checks explicit non-`default` zero-weight spawn rules (e.g.
///   `no_lightning_spell_mods = 0` on `Bone Wand`).
/// - When `require_positive_rule_match` is `true` (multi-outcome pool essences such as
///   `Lesser Essence of Enhancement` choosing across armour/evasion/ES defence mods), also
///   rejects normal pool mods (`>= 1` positive spawn rule) whose positive rules did not match
///   `base_tags` before `default = 0`. Direct single-target guaranteed essences (e.g.
///   `Essence of Hysteria -> Gloves`, `Lesser Essence of the Body -> Focus`) pass `false`.
fn is_essence_mod_banned_on_base(
    m: &ModRecord,
    base_tags: &[String],
    require_positive_rule_match: bool,
) -> bool {
    let mut has_any_positive_rule = false;
    for rule in &m.spawn_weights {
        if rule.tag_id == "default" {
            return require_positive_rule_match && has_any_positive_rule && rule.weight <= 0;
        }
        if rule.weight > 0 {
            has_any_positive_rule = true;
        }
        if base_tags.iter().any(|t| t == &rule.tag_id) {
            return rule.weight <= 0;
        }
    }
    false
}

#[allow(clippy::too_many_lines)]
fn infer_stat_ids_from_mod_line(line: &str) -> &'static [&'static str] {
    let low = line.to_ascii_lowercase();
    if low.contains("level of all lightning spell")
        || line.contains("уровню всех камней умений чар молнии")
        || line.contains("уровню всех умений чар молнии")
    {
        return &["lightning_spell_skill_gem_level_+"];
    }
    if low.contains("level of all cold spell")
        || line.contains("уровню всех камней умений чар холода")
        || line.contains("уровню всех умений чар холода")
    {
        return &["cold_spell_skill_gem_level_+"];
    }
    if low.contains("level of all fire spell")
        || line.contains("уровню всех камней умений чар огня")
        || line.contains("уровню всех умений чар огня")
    {
        return &["fire_spell_skill_gem_level_+"];
    }
    if low.contains("level of all chaos spell")
        || line.contains("уровню всех камней умений чар хаоса")
        || line.contains("уровню всех умений чар хаоса")
    {
        return &["chaos_spell_skill_gem_level_+"];
    }
    if low.contains("level of all physical spell")
        || line.contains("уровню всех камней умений физических чар")
    {
        return &["physical_spell_skill_gem_level_+"];
    }
    if low.contains("level of all spell")
        || line.contains("уровню всех камней умений чар")
        || line.contains("уровню всех умений чар")
    {
        return &["spell_skill_gem_level_+"];
    }
    if low.contains("cast speed") || line.contains("скорости сотворения чар") {
        if low.contains("different spell") || line.contains("разных чар") {
            return &["cast_speed_+%_per_num_unique_spells_cast_recently"];
        }
        return &["base_cast_speed_+%"];
    }
    if low.contains("critical hit chance for spells")
        || low.contains("critical strike chance for spells")
        || line.contains("шанса критического удара чарами")
    {
        return &["spell_critical_strike_chance_+%"];
    }
    if low.contains("critical damage bonus for spells")
        || line.contains("бонусу критического урона чарами")
    {
        return &["spell_critical_strike_damage_+%"];
    }
    if low.contains("critical hit chance")
        || low.contains("critical strike chance")
        || line.contains("шанса критического удара")
    {
        return &[
            "local_critical_strike_chance_+%",
            "critical_strike_chance_+%",
        ];
    }
    if low.contains("mana regeneration") || line.contains("регенерации маны") {
        return &["mana_regeneration_rate_+%"];
    }
    if low.contains("to intelligence") || line.contains("к интеллекту") {
        return &["additional_intelligence"];
    }
    if low.contains("to maximum quality") || line.contains("к максимальному качеству")
    {
        return &["local_maximum_quality_+"];
    }
    if low.contains("to maximum mana") || line.contains("к максимуму маны") {
        return &["base_maximum_mana"];
    }
    if low.contains("more spell damage")
        || line.contains("больше урона от чар")
        || line.contains("больше урона чарами")
    {
        return &[
            "wand_mod_all_spell_damage_+%_final",
            "staff_mod_all_spell_damage_+%_final",
            "foci_mod_all_spell_damage_+%_final",
        ];
    }
    if low.contains("increased spell damage")
        || line.contains("увеличение урона от чар")
        || line.contains("повышение урона от чар")
    {
        return &["spell_damage_+%"];
    }
    if low.contains("withered") && (low.contains("magnitude") || low.contains("effect"))
        || line.contains("увядания")
    {
        return &["withered_magnitude_+%"];
    }
    if low.contains("decay") || line.contains("распада") {
        return &["decay_inflicted_+%"];
    }
    if (low.contains("curse") && (low.contains("magnitude") || low.contains("effect")))
        || line.contains("эффекта проклятий")
        || line.contains("силы проклятий")
    {
        return &["curse_effect_+%"];
    }
    if low.contains("mana cost efficiency of spells")
        || line.contains("эффективности расхода маны чарами")
    {
        return &["base_spell_mana_cost_efficiency_+%"];
    }
    if (low.contains("remnants can be collected") && low.contains("further away"))
        || line.contains("Сгустки можно собрать")
        || line.contains("сгустки можно собрать")
    {
        return &["remnant_pickup_range_+%"];
    }
    if low.contains("exposure effect") || line.contains("восприимчивости") {
        return &["exposure_effect_+%"];
    }
    if low.contains("damage over time") || line.contains("постепенного урона") {
        return &["damage_over_time_+%"];
    }
    if (low.contains("2 additional projectiles") && low.contains("spell"))
        || line.contains("2 дополнительных снаряда")
    {
        return &["spell_skills_fire_2_additional_projectiles_final_chance_%"];
    }
    if low.contains("increased lightning damage") || line.contains("увеличение урона от молнии")
    {
        return &["lightning_damage_+%"];
    }
    if low.contains("increased cold damage") || line.contains("увеличение урона от холода")
    {
        return &["cold_damage_+%"];
    }
    if low.contains("increased fire damage") || line.contains("увеличение урона от огня")
    {
        return &["fire_damage_+%"];
    }
    if low.contains("increased chaos damage") || line.contains("увеличение урона от хаоса")
    {
        return &["chaos_damage_+%"];
    }
    if low.contains("increased elemental damage") || line.contains("увеличение урона от стихий")
    {
        return &["elemental_damage_+%"];
    }
    if low.contains("area of effect") || line.contains("области действия") {
        return &["spell_area_of_effect_+%"];
    }
    if low.contains("level of all projectile") || line.contains("уровню всех умений снарядов")
    {
        return &["projectile_skill_gem_level_+"];
    }
    if low.contains("level of all melee") || line.contains("уровню всех умений ближнего боя")
    {
        return &["melee_skill_gem_level_+"];
    }
    if low.contains("level of all minion") || line.contains("уровню всех умений приспешников")
    {
        return &["minion_skill_gem_level_+"];
    }
    if low.contains("to maximum life") || line.contains("к максимуму здоровья") {
        return &["base_maximum_life"];
    }
    if low.contains("to maximum energy shield") || line.contains("к максимуму энергетического щита")
    {
        return &["local_energy_shield", "base_maximum_energy_shield"];
    }
    if low.contains("increased energy shield") || line.contains("увеличение энергетического щита")
    {
        return &["local_energy_shield_+%", "maximum_energy_shield_+%"];
    }
    if low.contains("to spirit") || line.contains("к духу") {
        return &["base_spirit", "local_spirit"];
    }
    if low.contains("increased movement speed") || line.contains("к скорости передвижения")
    {
        return &["base_movement_velocity_+%"];
    }
    if low.contains("increased attack speed") || line.contains("к скорости атаки") {
        return &["local_attack_speed_+%", "attack_speed_+%"];
    }
    if low.contains("to all elemental resistances") || line.contains("к сопротивлению всем стихиям")
    {
        return &["base_resist_all_elements_%"];
    }
    if low.contains("to fire resistance") || line.contains("к сопротивлению огню")
    {
        return &["base_fire_damage_resistance_%"];
    }
    if low.contains("to cold resistance") || line.contains("к сопротивлению холоду")
    {
        return &["base_cold_damage_resistance_%"];
    }
    if low.contains("to lightning resistance") || line.contains("к сопротивлению молнии")
    {
        return &["base_lightning_damage_resistance_%"];
    }
    if low.contains("to chaos resistance") || line.contains("к сопротивлению хаосу")
    {
        return &["base_chaos_damage_resistance_%"];
    }
    if low.contains("to all attributes") || line.contains("ко всем характеристикам")
    {
        return &["additional_all_attributes"];
    }
    if low.contains("to strength") || line.contains("к силе") {
        return &["additional_strength"];
    }
    if low.contains("to dexterity") || line.contains("к ловкости") {
        return &["additional_dexterity"];
    }
    if low.contains("increased physical damage") || line.contains("увеличение физического урона")
    {
        return &["local_physical_damage_+%", "physical_damage_+%"];
    }
    if low.contains("to accuracy rating") || line.contains("к меткости") {
        return &["local_accuracy_rating", "accuracy_rating"];
    }
    &[]
}

/// Decodes standard RFC 4648 base64 (also stripping optional `data:image/png;base64,` prefix).
///
/// # Errors
/// Returns [`AppError::BadRequest`] on invalid base64 characters or malformed padding.
pub fn decode_base64_png(input: &str) -> Result<Vec<u8>, AppError> {
    let trimmed = input.trim();
    let payload = trimmed
        .strip_prefix("data:image/png;base64,")
        .or_else(|| trimmed.split_once(";base64,").map(|(_, b)| b))
        .unwrap_or(trimmed);

    let mut clean: Vec<u8> = Vec::with_capacity(payload.len());
    for b in payload.bytes() {
        if !b.is_ascii_whitespace() {
            clean.push(b);
        }
    }
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return Err(AppError::BadRequest(
            "invalid base64 payload length".to_owned(),
        ));
    }

    let val = |c: u8| -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };

    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    let chunks = clean.as_chunks::<4>().0;
    for (idx, chunk) in chunks.iter().enumerate() {
        let is_last = (idx + 1) == chunks.len();
        let a =
            val(chunk[0]).ok_or_else(|| AppError::BadRequest("invalid base64 byte".to_owned()))?;
        let b =
            val(chunk[1]).ok_or_else(|| AppError::BadRequest("invalid base64 byte".to_owned()))?;
        out.push((a << 2) | (b >> 4));

        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' {
                return Err(AppError::BadRequest("invalid base64 padding".to_owned()));
            }
            break;
        }
        let c =
            val(chunk[2]).ok_or_else(|| AppError::BadRequest("invalid base64 byte".to_owned()))?;
        out.push((b << 4) | (c >> 2));

        if chunk[3] == b'=' {
            if !is_last {
                return Err(AppError::BadRequest("invalid base64 padding".to_owned()));
            }
            break;
        }
        let d =
            val(chunk[3]).ok_or_else(|| AppError::BadRequest("invalid base64 byte".to_owned()))?;
        out.push((c << 6) | d);
    }

    Ok(out)
}

fn crafted_only_mod_label(
    r: &SolveModReqInput,
    req: &SolveRequest,
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
) -> Option<String> {
    let min_t = r.min_tier.max(1);
    let max_t = r.max_tier.max(min_t);
    let sfam = solver_families
        .iter()
        .find(|f| f.mod_group == r.mod_group)?;
    let has_non_crafted_source = sfam.tiers.iter().any(|t| {
        t.tier >= min_t
            && t.tier <= max_t
            && (t.weight > 0.0 || (req.allow_desecration && t.desecration_weight > 0.0))
    });
    if has_non_crafted_source {
        return None;
    }
    let has_crafted_source = essences.iter().any(|e| {
        (e.target_mod_group == r.mod_group && e.target_tier >= min_t && e.target_tier <= max_t)
            || e.alt_targets
                .iter()
                .any(|&(mg, tier)| mg == r.mod_group && tier >= min_t && tier <= max_t)
    });
    if !has_crafted_source {
        return None;
    }
    let label = dto
        .families
        .iter()
        .find(|f| f.mod_group == r.mod_group)
        .map_or_else(|| sfam.name_ru.clone(), |f| f.label_ru.clone());
    Some(label)
}

/// Translates `SolverError::GoalUnreachable` into an actionable Russian explanation, distinguishing
/// the `PoE` 2 `0.5/1.0` Single Crafted Modifier Cap (stacking ≥ 2 Alloy/Essence-only mods) from
/// state-budget exhaustion on deep 5–6 mod goals.
#[must_use]
pub(crate) fn diagnose_goal_unreachable_error(
    req: &SolveRequest,
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    valid_base_names: &[&str],
    used_states: usize,
) -> AppError {
    let expanded_req = expand_solve_request_equivalents(req, dto);
    let req = expanded_req.as_ref();
    let class_id = req.item_class.as_deref().unwrap_or(&dto.item_class_id);
    let supports_astrid = item_class_supports_astrid(class_id);
    let effective_astrid = req.allow_astrids_creativity && supports_astrid;
    let max_crafted = req.rule_profile.max_crafted_mods_for_item(effective_astrid);
    let mut crafted_only_names: Vec<String> = Vec::new();
    let mut req_crafted_groups: Vec<u16> = Vec::new();
    let mut seen_groups: Vec<u16> = Vec::new();
    for r in &req.required {
        if seen_groups.contains(&r.mod_group) {
            continue;
        }
        seen_groups.push(r.mod_group);
        if let Some(label) = crafted_only_mod_label(r, req, dto, solver_families, essences) {
            req_crafted_groups.push(r.mod_group);
            crafted_only_names.push(label);
        }
    }

    // Also account for `K-of-N` groups that force at least one additional crafted-only mod
    // beyond `req.required` (e.g. a `2-of-2` group containing two Alloy/Essence-only mods).
    // Keep `req_crafted_count` fixed so overlapping groups (e.g. `1 of {A, B}` and `1 of {A, C}`)
    // never double-count the same crafted mod `A`.
    let req_crafted_count = req_crafted_groups.len();
    let mut min_total_crafted = req_crafted_count;
    for g in &req.groups {
        if g.required_count == 0 || g.requirements.is_empty() {
            continue;
        }
        let mut group_status: HashMap<u16, Option<String>> = HashMap::new();
        for r in &g.requirements {
            let crafted_label = crafted_only_mod_label(r, req, dto, solver_families, essences);
            group_status
                .entry(r.mod_group)
                .and_modify(|slot| {
                    // If ANY alternative for this `mod_group` in the group has a non-crafted
                    // source, the family does NOT force a crafted mod regardless of order.
                    if crafted_label.is_none() {
                        *slot = None;
                    }
                })
                .or_insert(crafted_label);
        }
        let mut group_crafted_groups: Vec<u16> = Vec::new();
        let mut group_crafted_labels: Vec<String> = Vec::new();
        let mut group_non_crafted = 0usize;
        for (mg, label_opt) in group_status {
            if let Some(label) = label_opt {
                group_crafted_groups.push(mg);
                group_crafted_labels.push(label);
            } else {
                group_non_crafted += 1;
            }
        }
        let forced_from_group = usize::from(g.required_count).saturating_sub(group_non_crafted);
        if forced_from_group > 0 {
            let overlap_req_crafted = group_crafted_groups
                .iter()
                .filter(|mg| req_crafted_groups.contains(mg))
                .count();
            let group_extra = forced_from_group.saturating_sub(overlap_req_crafted);
            if req_crafted_count + group_extra > min_total_crafted {
                min_total_crafted = req_crafted_count + group_extra;
                for label in group_crafted_labels {
                    if !crafted_only_names.contains(&label) {
                        crafted_only_names.push(label);
                    }
                }
            }
        }
    }

    if min_total_crafted > max_crafted && crafted_only_names.len() >= 2 {
        if !req.allow_astrids_creativity
            && supports_astrid
            && min_total_crafted <= req.rule_profile.max_crafted_mods_for_item(true)
        {
            return AppError::Unreachable(format!(
                "Невозможно получить оба крафтовых мода одновременно: «{}» и «{}». По правилам PoE 2 (Patch 0.5/1.0) без руны лимит — {} крафтовый мод (Сплав / Сущность). Включите опцию «Изобретательность Астрид (2 сплава / 0.5.3)», чтобы поднять лимит до 2, либо замените один из них на обычный или осквернённый мод.",
                crafted_only_names[0], crafted_only_names[1], max_crafted
            ));
        }
        return AppError::Unreachable(format!(
            "Невозможно получить оба крафтовых мода одновременно: «{}» и «{}». По правилам PoE 2 (Patch 0.5/1.0) на одном предмете может быть не более {} крафтового мода (Сплав / Сущность). Замените один из них на обычный или осквернённый мод.",
            crafted_only_names[0], crafted_only_names[1], max_crafted
        ));
    }

    let bases_label = if valid_base_names.is_empty() {
        "выбранной базе".to_owned()
    } else if valid_base_names.len() <= 3 {
        valid_base_names.join(", ")
    } else {
        format!(
            "{} и ещё {}",
            valid_base_names[..2].join(", "),
            valid_base_names.len() - 2
        )
    };
    AppError::Unreachable(format!(
        "Не удалось построить маршрут до цели на подходящих базах ({bases_label}) за {used_states} состояний графа. Попробуйте увеличить «Глубину LAO*» (16k / 48k / 96k / 256k) или временно отключить лишние опции."
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use poe2_data::{build_fallback_wand_catalog, default_wand_weight_overlay};
    use poe2_market::default_fallback_prices;

    use super::*;

    #[test]
    fn stat_labels_never_dump_raw_brackets_or_ggg_tags() {
        let mapped = stat_series_labels(
            &[ModStatBound {
                stat_id: "non_skill_base_all_damage_%_to_gain_as_cold".to_owned(),
                min: 10,
                max: 20,
            }],
            "of the Glacial",
            "<if:MS>{Усиленный Уламаном}<elif:FS>{Усиленная Уламаном}",
        );
        assert!(!mapped.0.contains('[') && !mapped.1.contains('['));
        assert!(!mapped.1.contains('<'));

        let unmapped = stat_series_labels(
            &[ModStatBound {
                stat_id: "non_skill_base_some_future_stat_+%".to_owned(),
                min: 1,
                max: 5,
            }],
            "FlavorTitle",
            "<if:MS>{Будущий}<elif:FS>{Будущая}",
        );
        assert!(!unmapped.0.contains('[') && !unmapped.1.contains('['));
        assert!(!unmapped.0.contains("FlavorTitle") && !unmapped.1.contains("Будущий"));
        assert_eq!(unmapped.0, "Some Future Stat (%)");
        assert_eq!(unmapped.1, "Some Future Stat (%)");
    }

    #[test]
    fn currency_filter_excludes_poe1_conqueror_orbs_and_keeps_poe2_orbs() {
        assert!(is_relevant_crafting_currency(
            "Divine Orb",
            "Metadata/Items/Currency/CurrencyModValues"
        ));
        assert!(is_relevant_crafting_currency(
            "Greater Exalted Orb",
            "Metadata/Items/Currency/CurrencyAddModToRare2"
        ));
        assert!(is_relevant_crafting_currency(
            "Preserved Jawbone",
            "Metadata/Items/Currency/AbyssalBenchTicketWeapon"
        ));
        assert!(!is_relevant_crafting_currency(
            "Crusader's Exalted Orb",
            "Metadata/Items/AtlasExiles/AddModToRareCrusader"
        ));
        assert!(!is_relevant_crafting_currency(
            "Warlord's Exalted Orb",
            "Metadata/Items/AtlasExiles/AddModToRareWarlord"
        ));
        assert!(!is_relevant_crafting_currency(
            "Eldritch Exalted Orb",
            "Metadata/Items/Currency/CurrencyEldritchAddModToRare"
        ));
        assert!(!is_relevant_crafting_currency(
            "Chaos Shard",
            "Metadata/Items/Currency/CurrencyRerollRareShard"
        ));
        assert!(!is_relevant_crafting_currency(
            "Kulemak's Invitation",
            "Metadata/Items/Currency/AbyssBossInvitation"
        ));
    }

    #[test]
    fn excludes_unique_wand_bases_and_validates_forbidden_required_mods() {
        let mut cat = build_fallback_wand_catalog();
        for n in 1..=3 {
            cat.base_items.push(BaseItemRecord {
                id: format!(
                    "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWandUnique2VerisiumUnique{n}"
                ),
                item_class_id: "Wand".to_owned(),
                name_en: "Runemastered Runic Fork".to_owned(),
                name_ru: Some("Рунномастерская руническая вилка".to_owned()),
                inherits_from: "Metadata/Items/Wands/AbstractWand".to_owned(),
                drop_level: 65,
                mod_domain: 1,
                tags: vec!["wand".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: Vec::new(),
                implicit_mods_ru: Vec::new(),
            });
        }
        let weights = default_wand_weight_overlay().entries;
        let prices = default_fallback_prices("Standard");
        let dto = build_wand_catalog_dto(&cat, &weights, &prices, Path::new("."));
        assert!(
            !dto.bases
                .iter()
                .any(|b| b.id.contains("Unique") || b.name_en.contains("Runic Fork"))
        );

        let bone = dto.bases.iter().find(|b| b.name_en == "Bone Wand").unwrap();
        let lightning = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "lightning_spell_skill_gem_level_+")
            .unwrap();

        let req = SolveRequest {
            item_class: None,
            allowed_base_keys: vec![bone.id.clone()],
            allowed_base_ids: vec![bone.base_id],
            ilvl: 82,
            required: vec![SolveModReqInput {
                mod_group: lightning.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(5),
                allow_essence_equivalents: false,
            }],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(25.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.2,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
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
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 500,
            max_states: 1000,
        };
        let err = build_solve_inputs_for_base(&req, bone.base_id, &cat, &weights, &prices, &dto)
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("запрещён") && msg.contains("no_lightning_spell_mods"),
            "expected clear Russian base-restriction error, got: {msg}"
        );
    }

    #[test]
    fn splits_multiple_distinct_roll_thresholds_on_same_family_accurately() {
        let stat = ModStatBound {
            stat_id: "spell_damage_+%".to_owned(),
            min: 75,
            max: 119,
        };
        let ts = [80, 100];
        let w = roll_class_weights_for_thresholds(&stat, &ts);
        // [75..=79] => 5, [80..=99] => 20, [100..=119] => 20
        assert_eq!(w, vec![5.0, 20.0, 20.0]);
        assert_eq!(roll_class_for_value(79, &ts), 0);
        assert_eq!(roll_class_for_value(95, &ts), 1);
        assert_eq!(roll_class_for_value(100, &ts), 2);
        assert_eq!(min_roll_class_for_threshold(Some(80), Some(&ts)), 1);
        assert_eq!(min_roll_class_for_threshold(Some(100), Some(&ts)), 2);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn essence_applicability_and_multi_class_bow_clipboard_regressions() {
        use poe2_data::{EssenceModRecord, EssenceRecord, SpawnWeightRule};

        let mut cat = build_fallback_wand_catalog();
        // Add a Ring base, 3 attribute mods (Strength/Dexterity/Intelligence), and multi-outcome Essence of the Infinite,
        // plus an Essence-only mod with `default=0` (`EssenceGlobalDefences1`) to verify both P1 #3 fixes!
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Rings/Ring1".to_owned(),
            item_class_id: "Ring".to_owned(),
            name_en: "Iron Ring".to_owned(),
            name_ru: Some("Железное кольцо".to_owned()),
            inherits_from: "Metadata/Items/Rings/AbstractRing".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec!["ring".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        for (mid, stat_id) in [
            ("Strength1", "additional_strength"),
            ("Dexterity1", "additional_dexterity"),
            ("Intelligence1", "additional_intelligence"),
        ] {
            cat.mods.push(ModRecord {
                id: mid.to_owned(),
                name_en: mid.to_owned(),
                name_ru: None,
                domain: 1,
                generation_type: 2,
                level: 1,
                spawn_level_override: 0,
                families: vec![mid.to_owned()],
                tags: vec!["attribute".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: stat_id.to_owned(),
                    min: 10,
                    max: 20,
                }],
                spawn_weights: vec![
                    SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    },
                    SpawnWeightRule {
                        tag_id: "default".to_owned(),
                        weight: 0,
                    },
                ],
                is_essence_only: false,
            });
        }
        cat.mods.push(ModRecord {
            id: "EssenceGlobalDefences1".to_owned(),
            name_en: "Essence Global Defences".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 1,
            spawn_level_override: 0,
            families: vec!["GlobalDefences".to_owned()],
            tags: vec!["defences".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "energy_shield_+%".to_owned(),
                min: 20,
                max: 30,
            }],
            spawn_weights: vec![SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            }],
            is_essence_only: true,
        });
        cat.essences.push(EssenceRecord {
            base_item_id: "Metadata/Items/Currency/EssenceInfinite".to_owned(),
            name_en: "Greater Essence of the Infinite".to_owned(),
            name_ru: None,
            tier: 3,
            is_perfect: false,
            dds_icon: None,
        });
        cat.essences.push(EssenceRecord {
            base_item_id: "Metadata/Items/Currency/EssenceEnhancement".to_owned(),
            name_en: "Greater Essence of Enhancement".to_owned(),
            name_ru: None,
            tier: 3,
            is_perfect: false,
            dds_icon: None,
        });
        cat.essence_mods.push(EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/EssenceInfinite".to_owned(),
            target_category_id: "Ring".to_owned(),
            target_item_classes: vec!["Ring".to_owned()],
            mod_id: Some("Strength1".to_owned()),
            display_mod_id: None,
            text_en: "Grants Attribute".to_owned(),
            text_ru: None,
            outcome_mod_ids: vec![
                "Strength1".to_owned(),
                "Dexterity1".to_owned(),
                "Intelligence1".to_owned(),
            ],
            outcome_mod_weights: None,
        });
        cat.essence_mods.push(EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/EssenceEnhancement".to_owned(),
            target_category_id: "Ring".to_owned(),
            target_item_classes: vec!["Ring".to_owned()],
            mod_id: Some("EssenceGlobalDefences1".to_owned()),
            display_mod_id: None,
            text_en: "Global Defences".to_owned(),
            text_ru: None,
            outcome_mod_ids: vec!["EssenceGlobalDefences1".to_owned()],
            outcome_mod_weights: None,
        });

        let weights = default_wand_weight_overlay().entries;
        let prices = default_fallback_prices("Standard");
        let ring_dto = build_item_catalog_dto("Ring", &cat, &weights, &prices, Path::new("."));
        let ring_base = ring_dto.bases.first().unwrap();
        let str_fam = ring_dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "additional_strength")
            .unwrap();
        let req = SolveRequest {
            item_class: Some("Ring".to_owned()),
            allowed_base_keys: vec![ring_base.id.clone()],
            allowed_base_ids: vec![ring_base.base_id],
            ilvl: 82,
            required: vec![SolveModReqInput {
                mod_group: str_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(10.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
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
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 100,
            max_states: 500,
        };
        let (pool, _) = build_solve_inputs_for_base(
            &req,
            ring_base.base_id,
            &cat,
            &weights,
            &prices,
            &ring_dto,
        )
        .unwrap();

        // Multi-outcome Essence of the Infinite MUST be ONE single EssenceSpec with 2 alt_targets!
        let inf_specs: Vec<_> = pool
            .essences
            .iter()
            .filter(|e| e.id == "greater-essence-of-the-infinite")
            .collect();
        assert_eq!(inf_specs.len(), 1);
        assert_eq!(inf_specs[0].alt_targets.len(), 2);

        // Essence-only mod with `default=0` (`EssenceGlobalDefences1`) MUST be included AND pass
        // `validate_required_mods_on_base` when explicitly requested as a required goal mod!
        assert!(
            pool.essences
                .iter()
                .any(|e| e.id == "greater-essence-of-enhancement")
        );
        let ess_def_fam = ring_dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "energy_shield_+%")
            .unwrap();
        let req_ess_only = SolveRequest {
            required: vec![SolveModReqInput {
                mod_group: ess_def_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            ..req
        };
        assert!(
            build_solve_inputs_for_base(
                &req_ess_only,
                ring_base.base_id,
                &cat,
                &weights,
                &prices,
                &ring_dto
            )
            .is_ok(),
            "Essence-only mod with default=0 must pass required-mod validation when provided by an Essence"
        );

        // Bow clipboard with `7% increased Attack Speed` MUST match `local_attack_speed_+%`!
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Weapons/TwoHandWeapons/Bows/Bow1".to_owned(),
            item_class_id: "Bow".to_owned(),
            name_en: "Crude Bow".to_owned(),
            name_ru: Some("Грубый лук".to_owned()),
            inherits_from: "Metadata/Items/Weapons/TwoHandWeapons/Bows/AbstractBow".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec!["bow".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        cat.mods.push(ModRecord {
            id: "LocalIncreasedAttackSpeed1".to_owned(),
            name_en: "of Skill".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 2,
            level: 1,
            spawn_level_override: 0,
            families: vec!["IncreasedAttackSpeed".to_owned()],
            tags: vec!["attack".to_owned(), "speed".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "local_attack_speed_+%".to_owned(),
                min: 5,
                max: 10,
            }],
            spawn_weights: vec![
                SpawnWeightRule {
                    tag_id: "bow".to_owned(),
                    weight: 1000,
                },
                SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
        });
        let bow_clip = "Item Class: Bows\r\nRarity: Magic\r\nCrude Bow of Skill\r\n--------\r\nItem Level: 12\r\n--------\r\n7% increased Attack Speed\r\n";
        let matched =
            parse_and_match_clipboard(bow_clip, &cat, &weights, &prices, Path::new(".")).unwrap();
        assert_eq!(matched.detected_item_class.as_deref(), Some("Bow"));
        assert!(
            matched.can_use_as_start,
            "block_reason={:?}",
            matched.block_reason
        );
        assert_eq!(matched.matched_affixes.len(), 1);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn auto_ilvl_matches_exhaustive_wand_scan_and_cuts_junk_tiers() {
        let cat = build_fallback_wand_catalog();
        let weights = default_wand_weight_overlay().entries;
        let prices = default_fallback_prices("Standard");
        let dto = build_wand_catalog_dto(&cat, &weights, &prices, Path::new("."));

        // Pick Galvanic Wand and a target tier available well below ilvl 82 so higher ilvls
        // unlock high-ilvl junk tiers (like T1 Mana / T1 Spell Damage / +5 Gem).
        let galvanic = dto
            .bases
            .iter()
            .find(|b| b.name_en == "Galvanic Wand")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let t2 = cast_speed
            .tiers
            .iter()
            .find(|t| t.tier == 2)
            .unwrap_or(&cast_speed.tiers[0]);

        let req = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: vec![galvanic.id.clone()],
            allowed_base_ids: vec![galvanic.base_id],
            ilvl: 82,
            required: vec![SolveModReqInput {
                mod_group: cast_speed.mod_group,
                min_tier: 1,
                max_tier: t2.tier,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(25.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
            starting_quality: 0,
            starting_catalyst: None,
            allow_legacy_omens: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: false,
            auto_ilvl: true,
            auto_base: false,
            check_trade_bases: false,
            use_neural_guide: true,
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 500,
            max_states: 2_000,
        };

        let sel = select_optimal_base_and_ilvl(&req, &cat, &weights, &prices, &dto).unwrap();
        assert_eq!(sel.chosen_base_id, galvanic.base_id);

        // Exhaustive scan across EVERY ilvl in [base.drop_level..=84] and verify auto_ilvl
        // achieves the exact global minimum expected crafting cost!
        let mut exhaustive_best_cost = f64::INFINITY;
        let mut exhaustive_best_ilvl = 84u8;
        let floor = u8::try_from(galvanic.drop_level.clamp(1, 84)).unwrap_or(1);
        for lv in floor..=84 {
            let Ok((pool, mut cfg)) = build_solve_inputs_for_base_at_ilvl(
                &req,
                galvanic.base_id,
                Some(lv),
                &cat,
                &weights,
                &prices,
                &dto,
            ) else {
                continue;
            };
            cfg.max_states = 2_000;
            if let Ok(c) = poe2_solver::solve_wand_craft_min_cost(&pool, &cfg)
                && c + 1e-6 < exhaustive_best_cost
            {
                exhaustive_best_cost = c;
                exhaustive_best_ilvl = lv;
            }
        }
        let (chosen_pool, mut chosen_cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            sel.chosen_base_id,
            Some(sel.auto_ilvl_chosen),
            &cat,
            &weights,
            &prices,
            &dto,
        )
        .unwrap();
        chosen_cfg.max_states = 2_000;
        let chosen_cost =
            poe2_solver::solve_wand_craft_min_cost(&chosen_pool, &chosen_cfg).unwrap();

        assert!(
            (chosen_cost - exhaustive_best_cost).abs() <= 1e-4,
            "auto_ilvl chose ilvl={} (cost={chosen_cost:.4}) vs exhaustive ilvl={exhaustive_best_ilvl} (cost={exhaustive_best_cost:.4})",
            sel.auto_ilvl_chosen
        );
        assert!(
            sel.auto_ilvl_chosen < 82 && sel.junk_tiers_cut_vs_82 > 0,
            "expected auto_ilvl to cut junk tiers vs 82, got ilvl={} cut={}",
            sel.auto_ilvl_chosen,
            sel.junk_tiers_cut_vs_82
        );

        // Continue Craft (`current_item`) MUST always lock ilvl to the pasted item's actual ilvl!
        let mut locked_req = req;
        locked_req.current_item = Some(CurrentItemInput {
            rarity: Rarity::Magic,
            base_id: Some(galvanic.base_id),
            ilvl: Some(83),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        });
        let locked_sel =
            select_optimal_base_and_ilvl(&locked_req, &cat, &weights, &prices, &dto).unwrap();
        assert_eq!(locked_sel.auto_ilvl_chosen, 83);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn auto_base_picks_restricted_wand_and_rejects_jointly_infeasible_goals() {
        let cat = build_fallback_wand_catalog();
        let weights = default_wand_weight_overlay().entries;
        let prices = default_fallback_prices("Standard");
        let dto = build_wand_catalog_dto(&cat, &weights, &prices, Path::new("."));

        let lightning = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "lightning_spell_skill_gem_level_+")
            .unwrap();
        let cold = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "cold_spell_skill_gem_level_+")
            .unwrap();

        // 1. "Любая база" (`allowed_base_ids: []`, `auto_base: true`) MUST select Galvanic Wand
        //    (narrower lightning pool) over unrestricted Wands and explain why.
        let req_any = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: Vec::new(),
            allowed_base_ids: Vec::new(),
            ilvl: 82,
            required: vec![SolveModReqInput {
                mod_group: lightning.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(25.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
            starting_quality: 0,
            starting_catalyst: None,
            allow_legacy_omens: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: false,
            auto_ilvl: true,
            auto_base: true,
            check_trade_bases: false,
            use_neural_guide: true,
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 500,
            max_states: 2_000,
        };
        let sel = select_optimal_base_and_ilvl(&req_any, &cat, &weights, &prices, &dto).unwrap();
        assert_eq!(sel.chosen_base_name_en, "Galvanic Wand");
        assert!(sel.considered_bases_count >= 5);
        assert_ne!(sel.selection_explanation_ru, "");
        assert_ne!(sel.selection_explanation_en, "");

        // 2. Zero fake synthetic 12/6 Div purchasable fractured offers when `check_trade_bases == false`!
        let (pool, _) = build_solve_inputs_for_base_at_ilvl(
            &req_any,
            sel.chosen_base_id,
            Some(sel.auto_ilvl_chosen),
            &cat,
            &weights,
            &prices,
            &dto,
        )
        .unwrap();
        assert!(
            !pool
                .entry_bases
                .iter()
                .any(|o| !o.symbolic_only && o.kind == EntryBaseKind::PartialBase),
            "no synthetic purchasable fractured offer should be injected when check_trade_bases is false"
        );
        assert!(
            pool.entry_bases
                .iter()
                .any(|o| o.symbolic_only && o.kind == EntryBaseKind::PartialBase),
            "symbolic break-even candidate should still exist for break-even calculation"
        );

        // 3. Joint feasibility validator MUST reject mutually exclusive required mods (+5 Lightning & +5 Cold).
        let req_conflict = SolveRequest {
            required: vec![
                SolveModReqInput {
                    mod_group: lightning.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: cold.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
            ..req_any.clone()
        };
        let err =
            select_optimal_base_and_ilvl(&req_conflict, &cat, &weights, &prices, &dto).unwrap_err();
        assert!(
            err.to_string().contains("Взаимоисключающие"),
            "expected mutual-exclusion error, got: {err}"
        );

        // 4. Joint feasibility validator MUST reject > 3 prefixes (2 required + K=2-of-2 more prefixes).
        let mut prefixes: Vec<u16> = Vec::new();
        let mut used_excl: Vec<u16> = Vec::new();
        for f in &dto.families {
            if f.slot == AffixSlot::Prefix
                && !f.exclusion_groups.iter().any(|eg| used_excl.contains(eg))
            {
                prefixes.push(f.mod_group);
                used_excl.extend_from_slice(&f.exclusion_groups);
                if prefixes.len() == 4 {
                    break;
                }
            }
        }
        assert_eq!(
            prefixes.len(),
            4,
            "expected at least 4 distinct prefix families"
        );
        let req_overflow = SolveRequest {
            required: vec![
                SolveModReqInput {
                    mod_group: prefixes[0],
                    min_tier: 1,
                    max_tier: 3,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: prefixes[1],
                    min_tier: 1,
                    max_tier: 3,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
            groups: vec![SolveGroupReqInput {
                required_count: 2,
                requirements: vec![
                    SolveModReqInput {
                        mod_group: prefixes[2],
                        min_tier: 1,
                        max_tier: 3,
                        min_roll_value: None,
                        allow_essence_equivalents: false,
                    },
                    SolveModReqInput {
                        mod_group: prefixes[3],
                        min_tier: 1,
                        max_tier: 3,
                        min_roll_value: None,
                        allow_essence_equivalents: false,
                    },
                ],
            }],
            ..req_any
        };
        assert!(
            select_optimal_base_and_ilvl(&req_overflow, &cat, &weights, &prices, &dto).is_err(),
            "4 joint prefixes (2 required + 2-of-2 group) must be rejected as infeasible"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn trade_listing_parser_enforces_full_goal_predicate_for_finished_items() {
        let cat = build_fallback_wand_catalog();
        let weights = default_wand_weight_overlay().entries;
        let prices = default_fallback_prices("Standard");
        let dto = build_wand_catalog_dto(&cat, &weights, &prices, Path::new("."));

        let galvanic = dto
            .bases
            .iter()
            .find(|b| b.name_en == "Galvanic Wand")
            .unwrap();
        let spell = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();

        let req = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: vec![galvanic.id.clone()],
            allowed_base_ids: vec![galvanic.base_id],
            ilvl: 82,
            required: vec![
                SolveModReqInput {
                    mod_group: spell.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: Some(110),
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: cast_speed.mod_group,
                    min_tier: 1,
                    max_tier: 2,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(25.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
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
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 500,
            max_states: 1_500,
        };

        // Listing with roll 102% (< min_roll_value 110) MUST be rejected as FinishedItem!
        let low_roll_listing = TradeListingPreview {
            listing_id: "lot-low".to_owned(),
            item_name: "Storm Spire".to_owned(),
            base_type: "Galvanic Wand".to_owned(),
            rarity: "Rare".to_owned(),
            identified: true,
            ilvl: 82,
            fractured: false,
            corrupted: false,
            mirrored: false,
            price: Some(poe2_market::TradePrice {
                amount: 5.0,
                currency: "divine".to_owned(),
                price_type: "~price".to_owned(),
            }),
            implicit_mods: Vec::new(),
            fractured_mods: Vec::new(),
            desecrated_mods: Vec::new(),
            enchant_mods: Vec::new(),
            rune_mods: Vec::new(),
            crafted_mods: Vec::new(),
            explicit_mods: vec![
                "102% increased Spell Damage".to_owned(),
                "26% increased Cast Speed".to_owned(),
            ],
            fractured_mod_groups: Vec::new(),
            fractured_mod_crafted: Vec::new(),
            desecrated_mod_groups: Vec::new(),
            crafted_mod_groups: Vec::new(),
            explicit_mod_groups: Vec::new(),
            augment_sockets: 0,
            has_socket_bound_augment: false,
            has_usable_augment_socket: false,
            astrid_socketed: false,
            granted_skills: Vec::new(),
            seller_account: Some("seller1".to_owned()),
        };
        assert!(
            parse_trade_listing_to_offer(
                &low_roll_listing,
                EntryBaseKind::FinishedItem,
                "trade_fin",
                "Finished",
                "Готовый",
                galvanic.base_id,
                82,
                &req,
                &cat,
                &weights,
                &prices,
                &dto,
            )
            .is_none()
        );

        // Listing with roll 115% (>= 110) + T1 Cast Speed MUST be accepted as one-shot FinishedItem!
        let mut good_listing = low_roll_listing;
        good_listing.explicit_mods[0] = "115% increased Spell Damage".to_owned();
        let parsed = parse_trade_listing_to_offer(
            &good_listing,
            EntryBaseKind::FinishedItem,
            "trade_fin",
            "Finished",
            "Готовый",
            galvanic.base_id,
            82,
            &req,
            &cat,
            &weights,
            &prices,
            &dto,
        )
        .unwrap();
        assert!(!parsed.offer.repeatable);
        assert_eq!(parsed.offer.kind, EntryBaseKind::FinishedItem);
        assert!((parsed.offer.price_ex - 5.0 * prices.divine_to_exalted).abs() < 1e-6);

        // PartialBase with lower ilvl (82 vs target_ilvl 83) MUST set `matches_target_pool = false`
        // so server routes it to `alt_partial_candidates` at its true `ilvl 82` instead of dropping
        // it inside `build_solve_inputs_for_base_at_ilvl`!
        let partial_ilvl82 = parse_trade_listing_to_offer(
            &good_listing,
            EntryBaseKind::PartialBase,
            "trade_part_82",
            "Fractured",
            "Расколотый",
            galvanic.base_id,
            83,
            &req,
            &cat,
            &weights,
            &prices,
            &dto,
        )
        .unwrap();
        assert!(!partial_ilvl82.matches_target_pool);
        assert_eq!(partial_ilvl82.ilvl, 82);

        // FinishedItem with an impossible tier/roll pair (e.g. T2 claiming 115% > T2 max) MUST
        // be rejected by `build_solve_inputs_for_base_at_ilvl`!
        let mut spoofed_roll_offer = parsed.offer.clone();
        spoofed_roll_offer.id = "trade_finished_spoofed_roll".to_owned();
        spoofed_roll_offer.affixes[0].tier = 2;
        spoofed_roll_offer.affixes[0].rolled_value = Some(115);
        let mut spoof_req = req.clone();
        spoof_req.required[0].max_tier = 2;
        spoof_req.entry_offers = vec![spoofed_roll_offer];
        let (spoof_pool, _) = build_solve_inputs_for_base_at_ilvl(
            &spoof_req,
            galvanic.base_id,
            Some(82),
            &cat,
            &weights,
            &prices,
            &dto,
        )
        .unwrap();
        assert!(
            !spoof_pool
                .entry_bases
                .iter()
                .any(|o| o.id == "trade_finished_spoofed_roll"),
            "FinishedItem with out-of-range rolled_value for its tier must be rejected"
        );

        // Corrupted PartialBase listing MUST be rejected as uncraftable!
        let mut corrupted_partial = good_listing;
        corrupted_partial.corrupted = true;
        assert!(
            parse_trade_listing_to_offer(
                &corrupted_partial,
                EntryBaseKind::PartialBase,
                "trade_part_bad",
                "Fractured",
                "Расколотый",
                galvanic.base_id,
                82,
                &req,
                &cat,
                &weights,
                &prices,
                &dto,
            )
            .is_none()
        );

        // Verified FinishedItem MUST remain solvable in Phase 2 even when crafting from scratch
        // cannot roll the mod (e.g., `allow_desecration = false` on a Desecrated-only target mod).
        let desec_fam = dto
            .families
            .iter()
            .find(|f| f.tiers.iter().all(|t| t.is_desecrated))
            .unwrap();
        let desec_tier = desec_fam.tiers.first().unwrap();
        {
            let mut desec_req = req;
            desec_req.allow_desecration = false;
            desec_req.required = vec![SolveModReqInput {
                mod_group: desec_fam.mod_group,
                min_tier: 1,
                max_tier: desec_tier.tier,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }];
            // Without FinishedItem, crafting from scratch MUST be rejected.
            assert!(
                build_solve_inputs_for_base_at_ilvl(
                    &desec_req,
                    galvanic.base_id,
                    Some(82),
                    &cat,
                    &weights,
                    &prices,
                    &dto,
                )
                .is_err()
            );
            // A FinishedItem whose affixes do NOT satisfy the Desecrated-only goal MUST be
            // rejected (never bypassing feasibility checks via `kind: FinishedItem` alone!).
            let mut wrong_fin_offer = parsed.offer.clone();
            wrong_fin_offer.id = "trade_finished_wrong_0".to_owned();
            desec_req.entry_offers = vec![wrong_fin_offer];
            assert!(
                build_solve_inputs_for_base_at_ilvl(
                    &desec_req,
                    galvanic.base_id,
                    Some(82),
                    &cat,
                    &weights,
                    &prices,
                    &dto,
                )
                .is_err()
            );
            // With a genuinely goal-satisfying FinishedItem offer (actual Desecrated affix),
            // Phase 2 MUST succeed and buy that FinishedItem.
            let mut fin_offer = parsed.offer;
            fin_offer.id = "trade_finished_desec_0".to_owned();
            fin_offer.affixes = vec![CurrentAffixInput {
                mod_group: desec_fam.mod_group,
                tier: desec_tier.tier,
                roll_class: 0,
                provenance: Provenance::Desecrated,
                rolled_value: Some(desec_tier.primary_roll_max),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: None,
            }];
            desec_req.entry_offers = vec![fin_offer];
            let (pool_fin, cfg_fin) = build_solve_inputs_for_base_at_ilvl(
                &desec_req,
                galvanic.base_id,
                Some(82),
                &cat,
                &weights,
                &prices,
                &dto,
            )
            .unwrap();
            let rep_fin = poe2_solver::solve_wand_craft(&pool_fin, &cfg_fin).unwrap();
            let first_step = rep_fin
                .strategies
                .first()
                .and_then(|s| s.plan_steps.first())
                .unwrap();
            assert_eq!(
                first_step.entry_offer_id.as_deref(),
                Some("trade_finished_desec_0")
            );
        }
    }

    #[test]
    fn compatible_base_ids_excludes_banned_elemental_mods_on_volatile_wand() {
        let cat = build_fallback_wand_catalog();
        let weights = default_wand_weight_overlay().entries;
        let prices = default_fallback_prices("Standard");
        let dto = build_wand_catalog_dto(&cat, &weights, &prices, Path::new("."));

        let volatile = dto
            .bases
            .iter()
            .find(|b| b.name_en.eq_ignore_ascii_case("Volatile Wand"))
            .unwrap();
        let attuned = dto
            .bases
            .iter()
            .find(|b| b.name_en.eq_ignore_ascii_case("Attuned Wand"))
            .unwrap();

        let fam_by_stat = |stat: &str| {
            dto.families
                .iter()
                .find(|f| f.primary_stat_id == stat && !f.is_desecrated)
                .unwrap_or_else(|| panic!("missing family for stat {stat}"))
        };

        // Volatile Wand carries `no_cold/no_lightning/no_chaos/no_physical_spell_mods`:
        // those spell mod families MUST exclude Volatile Wand while keeping Attuned Wand.
        let mut checked_banned = 0usize;
        for banned_stat in [
            "cold_damage_+%",
            "cold_spell_skill_gem_level_+",
            "lightning_damage_+%",
            "lightning_spell_skill_gem_level_+",
            "chaos_damage_+%",
            "chaos_spell_skill_gem_level_+",
            "spell_physical_damage_+%",
            "physical_spell_skill_gem_level_+",
        ] {
            if let Some(fam) = dto
                .families
                .iter()
                .find(|f| f.primary_stat_id == banned_stat && !f.is_desecrated)
            {
                checked_banned += 1;
                assert!(
                    !fam.compatible_base_ids.contains(&volatile.base_id),
                    "{banned_stat} must NOT be compatible with Volatile Wand (base_id={})",
                    volatile.base_id
                );
                assert!(
                    fam.compatible_base_ids.contains(&attuned.base_id),
                    "{banned_stat} MUST be compatible with Attuned Wand (base_id={})",
                    attuned.base_id
                );
            }
        }
        assert!(
            checked_banned >= 4,
            "expected at least 4 banned elemental/chaos/phys spell families in fallback catalog, checked {checked_banned}"
        );

        // Fire, generic Spell Damage, Mana, and Cast Speed MUST remain compatible with Volatile Wand.
        for allowed_stat in [
            "fire_damage_+%",
            "fire_spell_skill_gem_level_+",
            "spell_damage_+%",
            "base_maximum_mana",
            "base_cast_speed_+%",
        ] {
            let fam = fam_by_stat(allowed_stat);
            assert!(
                fam.compatible_base_ids.contains(&volatile.base_id),
                "{allowed_stat} MUST be compatible with Volatile Wand (base_id={})",
                volatile.base_id
            );
            assert!(
                fam.compatible_base_ids.contains(&attuned.base_id),
                "{allowed_stat} MUST be compatible with Attuned Wand (base_id={})",
                attuned.base_id
            );
        }
    }

    #[test]
    fn compatible_base_ids_tracks_per_tier_restrictions_within_a_family() {
        let mut cat = build_fallback_wand_catalog();
        // Simulate a family where T1 is restricted away from Volatile Wand (`no_cold_spell_mods = 0`)
        // while T2 has no such restriction, mirroring Body Armour tier-specific base bans.
        let t1 = ModRecord {
            id: "SyntheticTierRestrict2".to_owned(),
            name_en: "Synthetic High".to_owned(),
            name_ru: None,
            domain: DOMAIN_ITEM,
            generation_type: GEN_PREFIX,
            level: 80,
            families: vec!["SyntheticTierRestrict".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "synthetic_tier_restrict_stat".to_owned(),
                min: 80,
                max: 100,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "no_cold_spell_mods".to_owned(),
                    weight: 0,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 100,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        };
        let t2 = ModRecord {
            id: "SyntheticTierRestrict1".to_owned(),
            name_en: "Synthetic Low".to_owned(),
            name_ru: None,
            domain: DOMAIN_ITEM,
            generation_type: GEN_PREFIX,
            level: 20,
            families: vec!["SyntheticTierRestrict".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "synthetic_tier_restrict_stat".to_owned(),
                min: 20,
                max: 40,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 100,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        };
        cat.mods.push(t1);
        cat.mods.push(t2);

        let weights = default_wand_weight_overlay().entries;
        let prices = default_fallback_prices("Standard");
        let dto = build_wand_catalog_dto(&cat, &weights, &prices, Path::new("."));
        let volatile = dto
            .bases
            .iter()
            .find(|b| b.name_en.eq_ignore_ascii_case("Volatile Wand"))
            .unwrap();
        let fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "synthetic_tier_restrict_stat")
            .unwrap();

        assert!(fam.compatible_base_ids.contains(&volatile.base_id));
        assert_eq!(fam.tiers.len(), 2);
        assert!(!fam.tiers[0].compatible_base_ids.contains(&volatile.base_id));
        assert!(fam.tiers[1].compatible_base_ids.contains(&volatile.base_id));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn withered_wand_ilvl81_3mod_app_benchmark_and_price_status() {
        // 1. Verify realistic ilvl-tiered white base prices and legacy/whittling serde defaults.
        assert!((default_white_base_price_ex(78) - 2.0).abs() < 1e-9);
        assert!((default_white_base_price_ex(79) - 5.0).abs() < 1e-9);
        assert!((default_white_base_price_ex(80) - 5.0).abs() < 1e-9);
        assert!((default_white_base_price_ex(81) - 15.0).abs() < 1e-9);
        let default_req: SolveRequest = serde_json::from_str("{}").unwrap();
        assert!(!default_req.allow_homogenising);
        assert!(default_req.allow_whittling);
        assert!(default_req.allow_astrids_creativity);
        assert_eq!(default_req.safety_mode, CraftSafetyMode::Economic);
        assert!(!default_req.allow_forgemark_whittling);
        assert!(default_req.white_base_price_ex.is_none());

        // 2. Verify unified price_status ("live" / "estimated" / "unavailable") and exact tiny
        //    live quote preservation (0.0017 Ex MUST NOT be inflated to 0.05 Ex!).
        let cat = build_fallback_wand_catalog();
        let weights = default_wand_weight_overlay().entries;
        let mut live_prices = default_fallback_prices("Fate of the Vaal");
        live_prices.source = PriceSource::PoeNinja;
        live_prices.divine_to_exalted = 1_307.0;
        live_prices.items.insert(
            "augment".to_owned(),
            poe2_market::CurrencyPriceEntry {
                id: "augment".to_owned(),
                name: "Orb of Augmentation".to_owned(),
                category: "Currency".to_owned(),
                exalted_value: 0.0017,
                divine_value: 0.0017 / 1_307.0,
                volume: 50_000.0,
                primary_unit: None,
            },
        );
        live_prices.items.remove("transmute");
        live_prices.items.remove("orb-of-transmutation");
        live_prices.items.remove("omen-of-light");
        let dto_live = build_wand_catalog_dto(&cat, &weights, &live_prices, Path::new("."));
        let aug_dto = dto_live
            .currencies
            .iter()
            .find(|c| c.id == "orb-of-augmentation")
            .unwrap();
        assert_eq!(aug_dto.price_status, PriceStatus::Live);
        assert!((aug_dto.price_ex - 0.0017).abs() < 1e-9);
        // Common orb (Transmute) missing live quote uses unified scaled fallback (`0.05 * div_scale`)
        // in BOTH Wallet & Solver!
        let expected_div_scale = (1_307.0 / 120.0_f64).max(1.0);
        let trans_dto = dto_live
            .currencies
            .iter()
            .find(|c| c.id == "orb-of-transmutation")
            .unwrap();
        assert_eq!(trans_dto.price_status, PriceStatus::Estimated);
        assert!((trans_dto.price_ex - 0.05 * expected_div_scale).abs() < 1e-9);
        // Non-common unquoted item (e.g. Omen of Light removed) reports `Unavailable` (`Нет котировки`)!
        let light_dto = dto_live
            .currencies
            .iter()
            .find(|c| c.id == "omen-of-light")
            .unwrap();
        assert_eq!(light_dto.price_status, PriceStatus::Unavailable);
        assert_eq!(light_dto.price_ex, 0.0);

        let pt = market_to_price_table_for_class(&live_prices, "Wand");
        assert!(
            (pt.augment - 0.0017).abs() < 1e-9,
            "tiny live quote 0.0017 Ex must NOT be inflated, got {}",
            pt.augment
        );
        assert!(
            (pt.transmute - 0.05 * expected_div_scale).abs() < 1e-9,
            "missing Transmute quote must scale cleanly by div_scale, got {}",
            pt.transmute
        );
        assert!(
            (pt.omen_light - CurrencyPriceTable::default().omen_light * expected_div_scale).abs()
                < 1e-9,
            "missing Omen of Light fallback must scale cleanly by div_scale, got {}",
            pt.omen_light
        );

        // Fallback prices must report `Estimated` status.
        let est_prices = default_fallback_prices("Standard");
        let dto_est = build_wand_catalog_dto(&cat, &weights, &est_prices, Path::new("."));
        let ex_dto = dto_est
            .currencies
            .iter()
            .find(|c| c.id == "exalted-orb")
            .unwrap();
        assert_eq!(ex_dto.price_status, PriceStatus::Estimated);

        // 3. Calibrated Withered Wand ilvl 81 3-mod craft (Spell Damage T1-T3 + Chaos Damage T1-T2 + +All Spell Skills T1):
        //    Must use 15 Ex white base (NOT 326.8 Ex!), fit without truncating, and stay realistically cheap.
        let withered = dto_est
            .bases
            .iter()
            .find(|b| b.name_en == "Withered Wand")
            .unwrap();
        let spell = dto_est
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let chaos = dto_est
            .families
            .iter()
            .find(|f| f.primary_stat_id == "chaos_damage_+%")
            .unwrap();
        let all_spell = dto_est
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_skill_gem_level_+")
            .unwrap();

        let req = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: vec![withered.id.clone()],
            allowed_base_ids: vec![withered.base_id],
            ilvl: 81,
            required: vec![
                SolveModReqInput {
                    mod_group: spell.mod_group,
                    min_tier: 1,
                    max_tier: 3,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: chaos.mod_group,
                    min_tier: 1,
                    max_tier: 2,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: all_spell.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(25.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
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
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 1_500,
            max_states: 6_000,
        };
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            withered.base_id,
            Some(81),
            &cat,
            &weights,
            &live_prices,
            &dto_est,
        )
        .unwrap();
        assert!(
            (pool.entry_bases[0].price - 15.0 * expected_div_scale).abs() < 1e-9,
            "ilvl 81 white base must default to 15.0 * div_scale Ex, got {}",
            pool.entry_bases[0].price
        );
        // Verify starter-base gradation symbolic entries are generated alongside White Base:
        // White + 1-mod Fractured + 1-mod Magic + 2-mod Magic (1P+1S) + 2-mod Rare.
        assert!(pool.entry_bases.iter().any(|o| o.id == "white_base"));
        assert!(
            pool.entry_bases
                .iter()
                .any(|o| o.id.starts_with("fractured_mod_") && o.symbolic_only)
        );
        assert!(
            pool.entry_bases
                .iter()
                .any(|o| o.id.starts_with("magic_1mod_") && o.symbolic_only)
        );
        assert!(
            pool.entry_bases
                .iter()
                .any(|o| o.id.starts_with("magic_2mod_") && o.symbolic_only)
        );
        assert!(
            pool.entry_bases
                .iter()
                .any(|o| o.id.starts_with("rare_2mod_") && o.symbolic_only)
        );
        let rep = poe2_solver::solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &rep.strategies[0];
        eprintln!(
            "CALIBRATED WITHERED_WAND_81 (no-frac): states={} truncated={} cost={:.2} Ex ({:.3} Div)",
            rep.explored_states,
            rep.truncated,
            cheapest.expected_cost,
            cheapest.expected_cost / live_prices.divine_to_exalted
        );
        assert!(
            !rep.truncated,
            "calibrated Withered Wand ilvl 81 3-mod (no-frac, allow_whittling=false) must fit without truncation (states={})",
            rep.explored_states
        );
        assert!(
            cheapest.expected_cost < 5_000.0,
            "calibrated Withered Wand ilvl 81 cost must be realistic (<5000 Ex), got {:.2}",
            cheapest.expected_cost
        );
        let aug_visits: f64 = cheapest
            .plan_steps
            .iter()
            .filter(|s| s.action_id.contains("augment"))
            .map(|s| s.expected_visits)
            .sum();
        assert!(aug_visits < 200.0, "Augment spam regression: {aug_visits}");

        // Also verify default UI settings (`allow_fracturing: true, allow_desecration: true, allow_whittling: false`).
        let mut req_full = req;
        req_full.allow_fracturing = true;
        let (pool_full, cfg_full) = build_solve_inputs_for_base_at_ilvl(
            &req_full,
            withered.base_id,
            Some(81),
            &cat,
            &weights,
            &live_prices,
            &dto_est,
        )
        .unwrap();
        let report_full = poe2_solver::solve_wand_craft(&pool_full, &cfg_full).unwrap();
        let cheapest_full = &report_full.strategies[0];
        assert!(
            cheapest_full.expected_cost <= cheapest.expected_cost + 50.0,
            "full route cost {:.2} Ex should stay realistic vs no-frac {:.2} Ex",
            cheapest_full.expected_cost,
            cheapest.expected_cost
        );
        assert!(cheapest_full.expected_cost < 5_000.0);

        // 4. If the live Steam SQLite DB exists in `target/release/data/poe2-craft.db`, benchmark
        //    the exact user-reported Withered Wand ilvl 81 3-mod craft against REAL Steam data!
        let live_data_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join("data");
        if live_data_dir.join("poe2-craft.db").is_file()
            && let Ok(mut store) = poe2_data::CatalogStore::open(&live_data_dir)
            && let Ok(Some((_meta, live_catalog))) = store.load_active_catalog()
            && let Ok(live_weights) = store.load_weights(None)
        {
            let live_dto =
                build_wand_catalog_dto(&live_catalog, &live_weights, &live_prices, &live_data_dir);
            if let (Some(ww), Some(sp), Some(ch), Some(asg)) = (
                live_dto.bases.iter().find(|b| b.name_en == "Withered Wand"),
                live_dto
                    .families
                    .iter()
                    .find(|f| f.primary_stat_id == "spell_damage_+%"),
                live_dto
                    .families
                    .iter()
                    .find(|f| f.primary_stat_id == "chaos_damage_+%"),
                live_dto
                    .families
                    .iter()
                    .find(|f| f.primary_stat_id == "spell_skill_gem_level_+"),
            ) {
                let live_req = SolveRequest {
                    item_class: Some("Wand".to_owned()),
                    allowed_base_keys: vec![ww.id.clone()],
                    allowed_base_ids: vec![ww.base_id],
                    ilvl: 81,
                    required: vec![
                        SolveModReqInput {
                            mod_group: sp.mod_group,
                            min_tier: 1,
                            max_tier: 3,
                            min_roll_value: None,
                            allow_essence_equivalents: false,
                        },
                        SolveModReqInput {
                            mod_group: ch.mod_group,
                            min_tier: 1,
                            max_tier: 2,
                            min_roll_value: None,
                            allow_essence_equivalents: false,
                        },
                        SolveModReqInput {
                            mod_group: asg.mod_group,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_value: None,
                            allow_essence_equivalents: false,
                        },
                    ],
                    groups: Vec::new(),
                    current_item: None,
                    entry_offers: Vec::new(),
                    budget: Some(25.0),
                    budget_unit: "div".to_owned(),
                    salvage_good_miss_ex: 0.0,
                    white_base_price_ex: None,
                    trade_time_penalty: 0.0,
                    sensitivity_pct: 0.0,
                    allow_homogenising: false,
                    allow_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    rule_profile: RuleProfile::Patch05,
                    allow_hinekora_lock: true,
                    allow_catalysing: true,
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
                    safety_mode: CraftSafetyMode::Economic,
                    allow_forgemark_whittling: false,
                    mc_rollouts: if cfg!(debug_assertions) { 200 } else { 1_500 },
                    max_states: if cfg!(debug_assertions) {
                        3_000
                    } else {
                        16_000
                    },
                };
                let (lp, lcfg) = build_solve_inputs_for_base_at_ilvl(
                    &live_req,
                    ww.base_id,
                    Some(81),
                    &live_catalog,
                    &live_weights,
                    &live_prices,
                    &live_dto,
                )
                .unwrap();
                let lrep = poe2_solver::solve_wand_craft(&lp, &lcfg).unwrap();
                let lc = &lrep.strategies[0];
                let has_risk = lrep
                    .strategies
                    .iter()
                    .any(|s| s.kind == poe2_solver::StrategyKind::RiskAverse);
                eprintln!(
                    "LIVE STEAM WITHERED_WAND_81 (3-mod): states={} actions={} outcomes={} truncated={} solve_ms={} cost={:.2} Ex ({:.3} Div) mc_mean={:.2} Ex risk_averse={}",
                    lrep.explored_states,
                    lrep.evaluated_actions,
                    lrep.evaluated_outcomes,
                    lrep.truncated,
                    lrep.solve_ms,
                    lc.expected_cost,
                    lc.expected_cost / live_prices.divine_to_exalted,
                    lc.monte_carlo.mean,
                    has_risk
                );
                for (i, st) in lc.plan_steps.iter().enumerate() {
                    eprintln!(
                        "  live3 step {}: {} | visits={:.2} | cost={:.2} Ex | state={} | branches={}",
                        i + 1,
                        st.action_id,
                        st.expected_visits,
                        st.step_cost,
                        st.state_summary_en,
                        st.branches
                            .iter()
                            .map(|b| format!("{:.1}% {}", b.probability * 100.0, b.summary_en))
                            .collect::<Vec<_>>()
                            .join(" ; ")
                    );
                }
                assert!(
                    has_risk,
                    "live Steam Withered Wand ilvl 81 3-mod RiskAverse must converge cleanly"
                );
                assert!(
                    lc.plan_steps
                        .iter()
                        .all(|s| s.action_id != "restart" && s.action_id != "sell_and_restart"),
                    "live 3-mod Golden Path must have ZERO standalone restart step cards"
                );
                assert!(
                    lc.plan_steps
                        .iter()
                        .any(|s| s.branches.iter().any(|b| b.is_goal)),
                    "live 3-mod Golden Path must reach GOAL"
                );
                assert!(
                    lc.expected_cost < 3_000.0,
                    "live Steam Withered Wand ilvl 81 cost must be realistic (<3000 Ex), got {:.2} Ex",
                    lc.expected_cost
                );
                let live_aug: f64 = lc
                    .plan_steps
                    .iter()
                    .filter(|s| s.action_id.contains("augment"))
                    .map(|s| s.expected_visits)
                    .sum();
                assert!(live_aug < 500.0, "live Augment spam regression: {live_aug}");

                // Also measure parallel `auto_base + auto_ilvl` search wall-clock time on live Steam DB!
                let mut auto_req = live_req;
                auto_req.allowed_base_keys.clear();
                auto_req.allowed_base_ids.clear();
                auto_req.auto_base = true;
                auto_req.auto_ilvl = true;
                if cfg!(debug_assertions) {
                    auto_req.max_states = 1_000;
                }
                let t_auto = std::time::Instant::now();
                let auto_sel = select_optimal_base_and_ilvl(
                    &auto_req,
                    &live_catalog,
                    &live_weights,
                    &live_prices,
                    &live_dto,
                )
                .unwrap();
                eprintln!(
                    "LIVE STEAM AUTO_BASE x AUTO_ILVL (3-mod): {} ilvl {} in {} ms (archetypes={}, points={})",
                    auto_sel.chosen_base_name_en,
                    auto_sel.auto_ilvl_chosen,
                    t_auto.elapsed().as_millis(),
                    auto_sel.evaluated_archetypes_count,
                    auto_sel.evaluated_ilvl_points
                );
            }
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn live_steam_withered_wand_6xt1_chaos_mirror_tier_benchmark() {
        let live_data_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("release")
            .join("data");
        if !live_data_dir.join("poe2-craft.db").is_file() {
            return;
        }
        let mut store = poe2_data::CatalogStore::open(&live_data_dir).unwrap();
        let Some((_meta, live_catalog)) = store.load_active_catalog().unwrap() else {
            return;
        };
        let live_weights = store.load_weights(None).unwrap();
        let mut live_prices = default_fallback_prices("Standard");
        live_prices.source = PriceSource::Poe2Scout;
        live_prices.divine_to_exalted = 1_300.0;
        let live_dto =
            build_wand_catalog_dto(&live_catalog, &live_weights, &live_prices, &live_data_dir);

        let Some(ww) = live_dto.bases.iter().find(|b| b.name_en == "Withered Wand") else {
            panic!("Withered Wand missing in live Steam DB");
        };
        let Some(spell_mana_hybrid) = live_dto.families.iter().find(|f| {
            f.slot == AffixSlot::Prefix
                && f.tiers
                    .iter()
                    .any(|t| t.mod_id == "AlloySpellLevelManaHybrid1")
        }) else {
            panic!("+1 Spell Skills & Max Mana Prefix missing in live Steam DB");
        };
        let Some(spell_dmg) = live_dto.families.iter().find(|f| {
            f.slot == AffixSlot::Prefix
                && (f.primary_stat_id == "spell_damage_+%"
                    || f.primary_stat_id == "wand_mod_all_spell_damage_+%_final")
        }) else {
            panic!("Spell Damage Prefix missing in live Steam DB");
        };
        let Some(chaos_gem) = live_dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "chaos_spell_skill_gem_level_+")
        else {
            panic!("+Chaos Spell Skills mod missing in live Steam DB");
        };
        let Some(cast_speed) = live_dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
        else {
            panic!("Cast Speed Suffix missing in live Steam DB");
        };
        let Some(mana_eff) = live_dto.families.iter().find(|f| {
            f.slot == AffixSlot::Suffix
                && f.tiers
                    .iter()
                    .any(|t| t.mod_id == "EssenceManaCostReduction")
        }) else {
            panic!("Mana Cost Efficiency Suffix missing in live Steam DB");
        };

        // Support BOTH 0.5 live DB (`chaos_gem` in Suffix + `chaos_damage_+%` in Prefix) AND
        // 1.0.0.1 live DB (`chaos_gem` moved to Prefix + 3rd Suffix picked from Spell Crit/Int).
        let (third_prefix, second_suffix) = if chaos_gem.slot == AffixSlot::Prefix {
            let Some(suf2) = live_dto.families.iter().find(|f| {
                f.slot == AffixSlot::Suffix
                    && f.mod_group != cast_speed.mod_group
                    && f.mod_group != mana_eff.mod_group
                    && (f.primary_stat_id.contains("critical")
                        || f.primary_stat_id == "additional_intelligence")
                    && f.tiers.iter().any(|t| t.tier == 1 && t.weight > 0.0)
            }) else {
                panic!("2nd Suffix missing in live 1.0 Steam DB");
            };
            (chaos_gem, suf2)
        } else {
            let Some(chaos_dmg) = live_dto
                .families
                .iter()
                .find(|f| f.primary_stat_id == "chaos_damage_+%")
            else {
                panic!("Chaos Damage Prefix missing in live 0.5 Steam DB");
            };
            (chaos_dmg, chaos_gem)
        };

        let Some(eff_tier_dto) = mana_eff
            .tiers
            .iter()
            .find(|t| t.mod_id == "EssenceManaCostReduction")
        else {
            panic!("EssenceManaCostReduction tier missing in live Steam DB");
        };
        let Some(hybrid_tier_dto) = spell_mana_hybrid
            .tiers
            .iter()
            .find(|t| t.mod_id == "AlloySpellLevelManaHybrid1")
        else {
            panic!("AlloySpellLevelManaHybrid1 tier missing in live Steam DB");
        };
        assert!(
            hybrid_tier_dto.is_essence_only && eff_tier_dto.is_essence_only,
            "live Steam Alloy/Corrupted Essence mods must be marked is_essence_only=true in DTO"
        );
        let hybrid_tier = hybrid_tier_dto.tier;
        let eff_tier = eff_tier_dto.tier;

        let req = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: vec![ww.id.clone()],
            allowed_base_ids: vec![ww.base_id],
            ilvl: 81,
            required: vec![
                SolveModReqInput {
                    mod_group: third_prefix.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: spell_mana_hybrid.mod_group,
                    min_tier: hybrid_tier,
                    max_tier: hybrid_tier,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: spell_dmg.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: second_suffix.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: cast_speed.mod_group,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: mana_eff.mod_group,
                    min_tier: eff_tier,
                    max_tier: eff_tier,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(500.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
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
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: if cfg!(debug_assertions) { 200 } else { 1_000 },
            max_states: if cfg!(debug_assertions) {
                4_000
            } else {
                16_000
            },
        };

        let Some(crit_chance) = live_dto.families.iter().find(|f| {
            f.slot == AffixSlot::Suffix
                && f.mod_group != cast_speed.mod_group
                && f.mod_group != second_suffix.mod_group
                && f.mod_group != mana_eff.mod_group
                && (f.primary_stat_id == "spell_critical_strike_chance_+%"
                    || f.primary_stat_id == "additional_intelligence"
                    || f.primary_stat_id.contains("critical"))
                && f.tiers.iter().any(|t| t.tier == 1 && t.weight > 0.0)
        }) else {
            panic!("Replacement 3rd Suffix missing in live Steam DB");
        };

        // 1. Verify Patch 0.5's Single Crafted Modifier Cap REJECTS illegal 2-crafted-mod stacking
        //    (`AlloySpellLevelManaHybrid1` Celestial Alloy + `EssenceManaCostReduction` Essence)!
        let (illegal_pool, illegal_cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            ww.base_id,
            Some(81),
            &live_catalog,
            &live_weights,
            &live_prices,
            &live_dto,
        )
        .unwrap();
        assert_eq!(
            poe2_solver::solve_wand_craft(&illegal_pool, &illegal_cfg).unwrap_err(),
            poe2_solver::SolverError::GoalUnreachable,
            "Patch 0.5 must reject stacking 2 crafted-only mods (Celestial Alloy + Essence Mana Efficiency)"
        );

        // 2. Replace the 2nd crafted-only Suffix with a legal 6th T1 Suffix (Spell Crit Chance)
        //    and verify the legal 6xT1 Mirror Chaos Wand solves cleanly with finite cost!
        let mut req_legal = req;
        req_legal.required[5] = SolveModReqInput {
            mod_group: crit_chance.mod_group,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: None,
            allow_essence_equivalents: false,
        };

        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req_legal,
            ww.base_id,
            Some(81),
            &live_catalog,
            &live_weights,
            &live_prices,
            &live_dto,
        )
        .unwrap();
        let rep = poe2_solver::solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &rep.strategies[0];
        let has_risk = rep
            .strategies
            .iter()
            .any(|s| s.kind == poe2_solver::StrategyKind::RiskAverse);
        eprintln!(
            "LIVE STEAM WITHERED_WAND_81 (6xT1 MIRROR CHAOS): states={} actions={} outcomes={} truncated={} certified={} lower_bound={:?} gap={:?} solve_ms={} cost={:.2} Ex ({:.2} Div) steps={:.1} risk_averse={} techniques={:?} hidden_snipes={}",
            rep.explored_states,
            rep.evaluated_actions,
            rep.evaluated_outcomes,
            rep.truncated,
            rep.certified_optimal,
            rep.lower_bound_cost,
            rep.optimality_gap_pct,
            rep.solve_ms,
            cheapest.expected_cost,
            cheapest.expected_cost / live_prices.divine_to_exalted,
            cheapest.expected_steps,
            has_risk,
            rep.discovered_techniques
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>(),
            rep.hidden_snipe_bases.len(),
        );
        for snipe in &rep.hidden_snipe_bases {
            eprintln!(
                "  6xT1 hidden snipe: {} | buy <= {:.1} Ex ({:.2} Div) | finish={:.1} Ex",
                snipe.label_ru,
                snipe.max_buy_price_ex,
                snipe.max_buy_price_ex / live_prices.divine_to_exalted,
                snipe.finish_cost_ex,
            );
        }
        for (i, st) in cheapest.plan_steps.iter().enumerate() {
            eprintln!(
                "  6xT1 step {}: {} | visits={:.2} | cost={:.2} Ex | state={} | branches={}",
                i + 1,
                st.action_id,
                st.expected_visits,
                st.step_cost,
                st.state_summary_ru,
                st.branches
                    .iter()
                    .map(|b| format!("{:.1}% {}", b.probability * 100.0, b.summary_ru))
                    .collect::<Vec<_>>()
                    .join(" ; ")
            );
        }

        assert!(
            cheapest.expected_cost.is_finite() && cheapest.expected_cost > 0.0,
            "6xT1 Mirror Chaos Withered Wand must solve with finite cost!"
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .all(|s| s.action_id != "restart" && s.action_id != "sell_and_restart"),
            "6xT1 Golden Path must NOT contain standalone restart step spam"
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .any(|s| s.branches.iter().any(|b| b.is_goal)),
            "6xT1 Golden Path must reach GOAL!"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn mr1_classifies_alloys_corrupted_essences_abyss_lich_and_resolves_icons() {
        use poe2_data::{
            BaseItemRecord, EssenceModRecord, EssenceRecord, ModRecord, ModStatBound,
            SpawnWeightRule,
        };

        let mut catalog = CatalogData::default();
        catalog.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Weapons/OneHandWeapons/Wands/FourWand1".to_owned(),
            name_en: "Withered Wand".to_owned(),
            name_ru: Some("Иссохший жезл".to_owned()),
            item_class_id: "Wand".to_owned(),
            inherits_from: String::new(),
            drop_level: 1,
            mod_domain: DOMAIN_ITEM,
            tags: vec!["wand".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: vec![],
            implicit_mods_ru: vec![],
        });
        catalog.mods.extend([
            ModRecord {
                id: "ModAlloySpell".to_owned(),
                name_en: "Celestial Spell".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_PREFIX,
                level: 75,
                families: vec!["SpellDamage".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "spell_damage_+%".to_owned(),
                    min: 80,
                    max: 100,
                }],
                spawn_weights: vec![SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 500,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "ModCorruptedHorror".to_owned(),
                name_en: "Horror Mod".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 75,
                families: vec!["CastSpeed".to_owned()],
                tags: vec!["caster".to_owned(), "speed".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "base_cast_speed_+%".to_owned(),
                    min: 20,
                    max: 25,
                }],
                spawn_weights: vec![SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 500,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "ModUlamanDesec".to_owned(),
                name_en: "Ulaman's Desecrated".to_owned(),
                name_ru: None,
                domain: DOMAIN_UNVEILED,
                generation_type: GEN_SUFFIX,
                level: 70,
                families: vec!["UlamanCrit".to_owned()],
                tags: vec!["critical".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "spell_critical_strike_chance_+%".to_owned(),
                    min: 50,
                    max: 70,
                }],
                spawn_weights: vec![
                    SpawnWeightRule {
                        tag_id: "ulaman_mod".to_owned(),
                        weight: 1000,
                    },
                    SpawnWeightRule {
                        tag_id: "wand".to_owned(),
                        weight: 500,
                    },
                ],
                is_essence_only: false,
                spawn_level_override: 0,
            },
        ]);
        catalog.essences.extend([
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyEssenceSorcery3".to_owned(),
                name_en: "Greater Essence of Sorcery".to_owned(),
                name_ru: None,
                tier: 0,
                is_perfect: false,
                dds_icon: None,
            },
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy1".to_owned(),
                name_en: "Celestial Alloy".to_owned(),
                name_ru: None,
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceHorror".to_owned(),
                name_en: "Essence of Horror".to_owned(),
                name_ru: None,
                tier: 2,
                is_perfect: false,
                dds_icon: None,
            },
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceAbyss".to_owned(),
                name_en: "Essence of the Abyss".to_owned(),
                name_ru: None,
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
        ]);
        catalog.essence_mods.extend([
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyEssenceSorcery3".to_owned(),
                target_category_id: "Wand".to_owned(),
                mod_id: Some("ModAlloySpell".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![],
                outcome_mod_weights: None,
                target_item_classes: vec!["Wand".to_owned()],
            },
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy1".to_owned(),
                target_category_id: "Wand".to_owned(),
                mod_id: Some("ModAlloySpell".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![],
                outcome_mod_weights: None,
                target_item_classes: vec!["Wand".to_owned()],
            },
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceHorror"
                    .to_owned(),
                target_category_id: "Wand".to_owned(),
                mod_id: Some("ModCorruptedHorror".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![],
                outcome_mod_weights: None,
                target_item_classes: vec!["Wand".to_owned()],
            },
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceAbyss"
                    .to_owned(),
                target_category_id: "Wand".to_owned(),
                mod_id: None,
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![
                    "EssenceAbyssPrefix".to_owned(),
                    "EssenceAbyssSuffix".to_owned(),
                ],
                outcome_mod_weights: None,
                target_item_classes: vec!["Wand".to_owned()],
            },
        ]);

        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let req = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: vec![],
            allowed_base_ids: vec![1],
            ilvl: 82,
            required: vec![SolveModReqInput {
                mod_group: dto.families[0].mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            groups: vec![],
            current_item: None,
            entry_offers: vec![],
            budget: Some(50.0),
            budget_unit: "div".to_owned(),
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: true,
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
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 500,
            max_states: 512,
        };
        let (pool, _) = build_solve_inputs_for_base(&req, 1, &catalog, &[], &prices, &dto).unwrap();

        let find_ess = |id: &str| pool.essences.iter().find(|e| e.id == id).unwrap();
        assert_eq!(
            find_ess("greater-essence-of-sorcery").mode,
            EssenceMode::UpgradeMagicToRare
        );
        assert_eq!(
            find_ess("celestial-alloy").mode,
            EssenceMode::ReplaceOnRare,
            "Celestial Alloy (tier=1, is_perfect=false) MUST be ReplaceOnRare!"
        );
        assert_eq!(
            find_ess("essence-of-horror").mode,
            EssenceMode::ReplaceOnRare,
            "Corrupted Essence of Horror (tier=2, is_perfect=false) MUST be ReplaceOnRare!"
        );
        let abyss = find_ess("essence-of-the-abyss");
        assert_eq!(abyss.mode, EssenceMode::ReplaceOnRare);
        assert!(abyss.is_abyss_mark);

        assert!(
            pool.families
                .iter()
                .flat_map(|f| f.tiers.iter())
                .any(|t| t.lich_target == LichTarget::Ulaman),
            "ulaman_mod spawn weight must populate LichTarget::Ulaman"
        );
        assert!(pool.allow_lich_omens);
        assert!(
            !pool.allow_catalysing,
            "Wand must NOT enable Ring/Amulet Catalysing"
        );

        assert!(is_relevant_crafting_currency(
            "Hinekora's Lock",
            "Metadata/Items/Currency/CurrencyHinekorasLock"
        ));
        assert!(is_relevant_crafting_currency(
            "Blessed Orb",
            "Metadata/Items/Currency/CurrencyRerollImplicit"
        ));
        assert!(is_relevant_crafting_currency(
            "Flesh Catalyst",
            "Metadata/Items/Currency/CurrencyJewelleryQualityLife"
        ));

        let mut icons = HashMap::new();
        for slug in [
            "hinekoras-lock",
            "blessed-orb",
            "exalted-orb",
            "omen-of-the-sovereign",
            "omen-of-the-liege",
            "omen-of-the-blackblooded",
            "omen-of-catalysing-exaltation",
            "omen-of-greater-annulment",
            "omen-of-sinistral-alchemy",
            "omen-of-dextral-alchemy",
            "omen-of-abyssal-echoes",
            "ancient-jawbone",
            "gnawed-jawbone",
            "preserved-jawbone",
            "ancient-collarbone",
            "essence-of-the-abyss",
        ] {
            icons.insert(slug.to_owned(), format!("{slug}.png"));
        }
        assert_eq!(
            resolve_action_icon_for_class("hinekora_lock_exalt", "Wand", &icons, None).as_deref(),
            Some("hinekoras-lock.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("lock_accept_exalt", "Wand", &icons, None).as_deref(),
            Some("exalted-orb.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("lock_reject_reset", "Wand", &icons, None).as_deref(),
            Some("blessed-orb.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("ancient_bone", "Ring", &icons, None).as_deref(),
            Some("ancient-collarbone.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("sovereign_preserved_bone", "Wand", &icons, None)
                .as_deref(),
            Some("omen-of-the-sovereign.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("catalysing_flesh_catalyst_exalt", "Ring", &icons, None)
                .as_deref(),
            Some("omen-of-catalysing-exaltation.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("greater_sinistral_annul", "Wand", &icons, None)
                .as_deref(),
            Some("omen-of-greater-annulment.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("sinistral_alchemy", "Wand", &icons, None).as_deref(),
            Some("omen-of-sinistral-alchemy.png")
        );
        assert_eq!(
            resolve_action_icon_for_class("essence_essence-of-the-abyss", "Wand", &icons, None)
                .as_deref(),
            Some("essence-of-the-abyss.png")
        );

        // Codex P1 #4, #5, #6, #8 & apostrophe slug regressions:
        assert_eq!(normalize_currency_key("Hinekora's Lock"), "hinekoras-lock");
        assert_eq!(
            normalize_currency_key("Chayula's Catalyst"),
            "chayulas-catalyst"
        );
        assert!(
            !is_essence_replace_on_rare(&EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyEssenceSorcery3".to_owned(),
                name_en: "Greater Essence of Sorcery".to_owned(),
                name_ru: None,
                tier: 3,
                is_perfect: false,
                dds_icon: None,
            }),
            "Fallback Greater Essence with tier=3 must remain UpgradeMagicToRare"
        );
        assert!(!base_has_rerollable_implicit(&[
            "Grants Skill: Level 18 Chaos Bolt".to_owned()
        ]));
        assert!(base_has_rerollable_implicit(&[
            "+(20-30)% to Fire Resistance".to_owned()
        ]));
        // Empty `tags` with real stat ID must still produce Life catalyst bit (1 << 14)!
        let ring_life_fam = WandModFamilyDto {
            mod_group: 99,
            exclusion_groups: vec![99],
            family_key: "IncreasedLife:base_maximum_life".to_owned(),
            label_en: "+ to Maximum Life".to_owned(),
            label_ru: "+ к максимуму здоровья".to_owned(),
            slot: AffixSlot::Prefix,
            tags: vec![],
            is_desecrated: false,
            can_desecrate: true,
            primary_stat_id: "base_maximum_life".to_owned(),
            compatible_base_ids: vec![1],
            tiers: vec![],
        };
        assert_ne!(
            infer_stat_tag_mask(&ring_life_fam) & CatalystKind::Life.tag_bit(),
            0,
            "infer_stat_tag_mask must recover Life tag bit when tags_json is empty"
        );
        // `spawn_level_override = 1` on `level = 65` mod must yield `ilvl_req = 1`!
        let mut cat_ov = catalog.clone();
        cat_ov.mods[2].spawn_level_override = 1;
        let dto_ov = build_item_catalog_dto("Wand", &cat_ov, &[], &prices, Path::new("."));
        let ulaman_tier = dto_ov
            .families
            .iter()
            .flat_map(|f| f.tiers.iter())
            .find(|t| t.mod_id == "ModUlamanDesec")
            .unwrap();
        assert_eq!(ulaman_tier.ilvl_req, 1);

        // Copilot round-trip with PendingDesecrate & MarkOfAbyssalLord must succeed without HTTP 400!
        let cur_special = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: u16::MAX,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: poe2_core::BoneTier::Preserved,
                        lich: LichTarget::Ulaman,
                    },
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: u16::MAX - 1,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Essence,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::MarkOfAbyssalLord,
                    slot: Some(AffixSlot::Prefix),
                },
            ],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let (enc_key, enc_defs) = encode_current_item(
            &cur_special,
            "Wand",
            "Жезлы",
            None,
            &pool.families,
            &HashMap::new(),
            RuleProfile::Patch10,
            true,
        )
        .unwrap();
        let enc_key = enc_key.unwrap();
        assert_eq!((enc_key.prefix_count(), enc_key.suffix_count()), (1, 1));
        assert!(enc_key.flags().has_unrevealed_desecrated());
        assert!(enc_defs.iter().any(AffixDef::is_pending_desecrate));
        assert!(enc_defs.iter().any(AffixDef::is_mark_of_abyssal_lord));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn auto_base_never_blames_skipped_incompatible_base_on_crafted_cap_or_class_conflict() {
        use poe2_data::{
            BaseItemRecord, EssenceModRecord, EssenceRecord, ModRecord, ModStatBound,
            SpawnWeightRule,
        };

        // Synthetic Wand catalog with Bone Wand (`no_chaos_spell_mods`) FIRST and Withered Wand SECOND,
        // plus two crafted-only (Alloy/Essence-only) mods so Withered Wand passes validation and hits
        // Patch 0.5's Single Crafted Modifier Cap (`GoalUnreachable`).
        let mut catalog = CatalogData::default();
        catalog.base_items.extend([
            BaseItemRecord {
                id: "Metadata/Items/Weapons/OneHandWeapons/Wands/BoneWand".to_owned(),
                name_en: "Bone Wand".to_owned(),
                name_ru: Some("Костяной жезл".to_owned()),
                item_class_id: "Wand".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: DOMAIN_ITEM,
                tags: vec![
                    "wand".to_owned(),
                    "default".to_owned(),
                    "no_chaos_spell_mods".to_owned(),
                ],
                dds_icon: None,
                implicit_mods_en: vec![],
                implicit_mods_ru: vec![],
            },
            BaseItemRecord {
                id: "Metadata/Items/Weapons/OneHandWeapons/Wands/WitheredWand".to_owned(),
                name_en: "Withered Wand".to_owned(),
                name_ru: Some("Увядший жезл".to_owned()),
                item_class_id: "Wand".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: DOMAIN_ITEM,
                tags: vec![
                    "wand".to_owned(),
                    "default".to_owned(),
                    "no_fire_spell_mods".to_owned(),
                ],
                dds_icon: None,
                implicit_mods_en: vec![],
                implicit_mods_ru: vec![],
            },
        ]);
        catalog.mods.extend([
            ModRecord {
                id: "ChaosGemT1".to_owned(),
                name_en: "+5 Chaos".to_owned(),
                name_ru: Some("+5 хаос".to_owned()),
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 81,
                families: vec!["ChaosGemGrp".to_owned()],
                tags: vec!["chaos".to_owned(), "caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "chaos_spell_skill_gem_level_+".to_owned(),
                    min: 5,
                    max: 5,
                }],
                spawn_weights: vec![
                    SpawnWeightRule {
                        tag_id: "no_chaos_spell_mods".to_owned(),
                        weight: 0,
                    },
                    SpawnWeightRule {
                        tag_id: "wand".to_owned(),
                        weight: 100,
                    },
                ],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "FireGemT1".to_owned(),
                name_en: "+5 Fire".to_owned(),
                name_ru: Some("+5 огонь".to_owned()),
                domain: DOMAIN_ITEM,
                generation_type: GEN_PREFIX,
                level: 81,
                families: vec!["FireGemGrp".to_owned()],
                tags: vec!["fire".to_owned(), "caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "fire_spell_skill_gem_level_+".to_owned(),
                    min: 5,
                    max: 5,
                }],
                spawn_weights: vec![
                    SpawnWeightRule {
                        tag_id: "no_fire_spell_mods".to_owned(),
                        weight: 0,
                    },
                    SpawnWeightRule {
                        tag_id: "wand".to_owned(),
                        weight: 100,
                    },
                ],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "AlloyMod1".to_owned(),
                name_en: "Alloy Spell".to_owned(),
                name_ru: Some("Сплав чар".to_owned()),
                domain: DOMAIN_ITEM,
                generation_type: GEN_PREFIX,
                level: 65,
                families: vec!["AlloyGrp".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "spell_level_and_mana".to_owned(),
                    min: 1,
                    max: 1,
                }],
                spawn_weights: Vec::new(),
                // Simulate real PoE 2 `.datc64` Alloys & Corrupted Essences where legacy
                // `IsEssenceOnly` is `false` yet natural spawn weights are empty.
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "EssenceMod2".to_owned(),
                name_en: "Essence Mana".to_owned(),
                name_ru: Some("Сущность маны".to_owned()),
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 65,
                families: vec!["EssGrp".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "mana_cost_efficiency_+%".to_owned(),
                    min: 18,
                    max: 20,
                }],
                spawn_weights: Vec::new(),
                is_essence_only: false,
                spawn_level_override: 0,
            },
        ]);
        catalog.essences.extend([
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy1".to_owned(),
                name_en: "Celestial Alloy".to_owned(),
                name_ru: Some("Небесный сплав".to_owned()),
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceInsanity".to_owned(),
                name_en: "Essence of Insanity".to_owned(),
                name_ru: Some("Сущность безумия".to_owned()),
                tier: 2,
                is_perfect: false,
                dds_icon: None,
            },
        ]);
        catalog.essence_mods.extend([
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy1".to_owned(),
                target_category_id: "Wand".to_owned(),
                mod_id: Some("AlloyMod1".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![],
                outcome_mod_weights: None,
                target_item_classes: vec!["Wand".to_owned()],
            },
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceInsanity"
                    .to_owned(),
                target_category_id: "Wand".to_owned(),
                mod_id: Some("EssenceMod2".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![],
                outcome_mod_weights: None,
                target_item_classes: vec!["Wand".to_owned()],
            },
        ]);

        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let chaos_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "chaos_spell_skill_gem_level_+")
            .unwrap()
            .mod_group;
        let fire_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "fire_spell_skill_gem_level_+")
            .unwrap()
            .mod_group;
        let alloy_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_level_and_mana")
            .unwrap();
        let alloy_mg = alloy_fam.mod_group;
        let ess_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "mana_cost_efficiency_+%")
            .unwrap();
        let ess_mg = ess_fam.mod_group;
        assert!(
            alloy_fam.tiers.iter().all(|t| t.is_essence_only),
            "Alloy mod with empty spawn_weights MUST be flagged is_essence_only in DTO for UI blocking"
        );
        assert!(
            ess_fam.tiers.iter().all(|t| t.is_essence_only),
            "Corrupted Essence mod with empty spawn_weights MUST be flagged is_essence_only in DTO for UI blocking"
        );

        // Case 1: Withered Wand is valid for Chaos + Alloy + Essence, while Bone Wand is skipped.
        // Solver hits Patch 0.5 single crafted cap -> MUST report crafted cap, NEVER Bone Wand!
        let req_crafted = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: Vec::new(),
            allowed_base_ids: Vec::new(),
            ilvl: 81,
            required: vec![
                SolveModReqInput {
                    mod_group: chaos_mg,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: alloy_mg,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: ess_mg,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(50.0),
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: false,
            allow_essences: true,
            allow_alloys: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            starting_quality: 0,
            starting_catalyst: None,
            allow_legacy_omens: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: false,
            auto_ilvl: true,
            auto_base: true,
            check_trade_bases: false,
            use_neural_guide: true,
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 500,
            max_states: 2_000,
        };
        let err_crafted = select_optimal_base_and_ilvl(&req_crafted, &catalog, &[], &prices, &dto)
            .unwrap_err()
            .to_string();
        assert!(
            !err_crafted.contains("Костяной жезл") && !err_crafted.contains("no_chaos_spell_mods"),
            "auto_base must NOT blame skipped Bone Wand, got: {err_crafted}"
        );
        assert!(
            err_crafted.contains("крафтовых мода") && err_crafted.contains("Patch 0.5/1.0"),
            "expected explicit Patch 0.5/1.0 crafted-mod cap error, got: {err_crafted}"
        );

        // Case 2: K-of-N `2 of 2` group containing two crafted-only mods -> MUST also detect crafted cap!
        let mut req_kofn = req_crafted.clone();
        req_kofn.required = vec![SolveModReqInput {
            mod_group: chaos_mg,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        req_kofn.groups = vec![SolveGroupReqInput {
            required_count: 2,
            requirements: vec![
                SolveModReqInput {
                    mod_group: alloy_mg,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: ess_mg,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
        }];
        let err_kofn = select_optimal_base_and_ilvl(&req_kofn, &catalog, &[], &prices, &dto)
            .unwrap_err()
            .to_string();
        assert!(
            err_kofn.contains("крафтовых мода") && err_kofn.contains("Patch 0.5/1.0"),
            "expected crafted-mod cap error for 2-of-2 K-of-N group, got: {err_kofn}"
        );

        // Case 3: Mutually incompatible Chaos + Fire across ALL bases with `auto_base = true`
        // -> MUST report class-wide incompatibility, NEVER blame a single skipped base!
        let mut req_conflict = req_crafted;
        req_conflict.required = vec![
            SolveModReqInput {
                mod_group: chaos_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: fire_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];
        let err_conflict =
            select_optimal_base_and_ilvl(&req_conflict, &catalog, &[], &prices, &dto)
                .unwrap_err()
                .to_string();
        assert!(
            !err_conflict.contains("Костяной жезл")
                && !err_conflict.contains("Выберите другую базу"),
            "auto_base class-wide conflict must NOT blame single base, got: {err_conflict}"
        );
        assert!(
            err_conflict.contains("Ни одна из"),
            "expected class-wide incompatibility message, got: {err_conflict}"
        );

        // Case 4: Astrid's Creativity socketable class filter, diagnostic hint, clipboard detection, and 256k clamp.
        assert!(item_class_supports_astrid("Wand"));
        assert!(item_class_supports_astrid("Sceptre"));
        assert!(item_class_supports_astrid("Body Armour"));
        assert!(item_class_supports_astrid("BodyArmour"));
        assert!(item_class_supports_astrid("OneHandSword"));
        assert!(!item_class_supports_astrid("Ring"));
        assert!(!item_class_supports_astrid("Amulet"));
        assert!(!item_class_supports_astrid("Belt"));
        assert!(!item_class_supports_astrid("Quiver"));
        assert!(!item_class_supports_astrid("Jewel"));
        assert!(
            err_crafted.contains("Изобретательность Астрид (2 сплава / 0.5.3)"),
            "socketable class with 2 crafted mods and astrid=false must recommend Astrid, got: {err_crafted}"
        );
        // Server validation: Ring with `astrid_socketed = true` MUST fail with BadRequest (400),
        // while Sceptre with `astrid_socketed = true` MUST be accepted!
        let cur_astrid = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: None,
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: true,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let ring_err = encode_current_item(
            &cur_astrid,
            "Ring",
            "Кольца",
            None,
            &[],
            &HashMap::new(),
            RuleProfile::Patch10,
            true,
        )
        .unwrap_err();
        assert!(
            matches!(ring_err, AppError::BadRequest(ref msg) if msg.contains("Изобретательность Астрид")),
            "expected BadRequest Astrid error for Ring, got: {ring_err:?}"
        );
        let (sceptre_key, _) = encode_current_item(
            &cur_astrid,
            "Sceptre",
            "Скипетры",
            None,
            &[],
            &HashMap::new(),
            RuleProfile::Patch10,
            true,
        )
        .unwrap();
        assert!(sceptre_key.unwrap().is_astrid_socketed());

        let wand_clip = "\
Item Class: Wands
Rarity: Rare
Astrid Test
Withered Wand
--------
Sockets: S
--------
Item Level: 81
--------
Can have 1 additional Crafted Modifier (rune)
";
        let clip_match =
            parse_and_match_clipboard(wand_clip, &catalog, &[], &prices, Path::new(".")).unwrap();
        let start_filled = clip_match.starting_item.as_ref().unwrap();
        assert!(
            start_filled.astrid_socketed && !start_filled.has_open_augment_socket,
            "clipboard Astrid rune occupying sole socket must set astrid_socketed=true, has_open_augment_socket=false"
        );

        let open_sock_clip = "\
Item Class: Wands
Rarity: Rare
Open Socket Wand
Withered Wand
--------
Sockets: S
--------
Item Level: 81
";
        let open_match =
            parse_and_match_clipboard(open_sock_clip, &catalog, &[], &prices, Path::new("."))
                .unwrap();
        let start_open = open_match.starting_item.as_ref().unwrap();
        assert!(
            !start_open.astrid_socketed && start_open.has_open_augment_socket,
            "clipboard empty `Sockets: S` must set has_open_augment_socket=true"
        );

        // Filled unknown rune on 1-socket wand is conservative: Ctrl+C omits rune descriptions,
        // so it must NOT claim `has_open_augment_socket = true` and cannot add another socket.
        let filled_rune_clip = "\
Item Class: Wands
Rarity: Rare
Multi Rune Wand
Withered Wand
--------
Sockets: S
--------
Item Level: 81
--------
Adds 10 to 20 Fire Damage (rune)
15% increased Ignite Chance (rune)
";
        let filled_match =
            parse_and_match_clipboard(filled_rune_clip, &catalog, &[], &prices, Path::new("."))
                .unwrap();
        let start_filled_rune = filled_match.starting_item.as_ref().unwrap();
        assert!(
            !start_filled_rune.astrid_socketed
                && !start_filled_rune.has_open_augment_socket
                && !start_filled_rune.can_add_augment_socket,
            "filled unknown rune on 1-socket wand must stay conservative (no usable socket, max sockets reached)"
        );

        // Socket-bound augment on 1-socket wand -> `CannotSocket` (no usable socket, cannot add).
        let bound_clip = "\
Item Class: Wands
Rarity: Rare
Bound Socket Wand
Withered Wand
--------
Sockets: S
--------
Item Level: 81
--------
Socket-bound: +15% increased Spell Damage (rune)
";
        let bound_match =
            parse_and_match_clipboard(bound_clip, &catalog, &[], &prices, Path::new(".")).unwrap();
        let start_bound = bound_match.starting_item.as_ref().unwrap();
        assert!(
            !start_bound.astrid_socketed
                && !start_bound.has_open_augment_socket
                && !start_bound.can_add_augment_socket,
            "socket-bound 1-socket wand must disable both usable socket and adding socket"
        );
        let (bound_key, _) = encode_current_item(
            start_bound,
            "Wand",
            "Жезлы",
            None,
            &[],
            &HashMap::new(),
            RuleProfile::Patch10,
            true,
        )
        .unwrap();
        assert_eq!(
            bound_key.unwrap().augment_socket_state(),
            AugmentSocketState::CannotSocket
        );

        // Trade2 offer preserves socket flags cleanly (`open/replaceable`, `astrid`, `socket-bound`).
        let withered = dto
            .bases
            .iter()
            .find(|b| b.name_en.eq_ignore_ascii_case("Withered Wand"))
            .unwrap();
        let base_req = SolveRequest {
            item_class: Some("Wand".to_owned()),
            allowed_base_keys: Vec::new(),
            allowed_base_ids: Vec::new(),
            ilvl: 81,
            required: vec![SolveModReqInput {
                mod_group: chaos_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: Some(100.0),
            budget_unit: "div".to_owned(),
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            white_base_price_ex: None,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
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
            safety_mode: CraftSafetyMode::Economic,
            allow_forgemark_whittling: false,
            mc_rollouts: 16,
            max_states: 512,
        };
        let trade_open = TradeListingPreview {
            listing_id: "trade-open".to_owned(),
            item_name: "Open Spire".to_owned(),
            base_type: "Withered Wand".to_owned(),
            rarity: "Rare".to_owned(),
            identified: true,
            ilvl: 81,
            fractured: false,
            corrupted: false,
            mirrored: false,
            price: Some(poe2_market::TradePrice {
                amount: 2.0,
                currency: "divine".to_owned(),
                price_type: "~price".to_owned(),
            }),
            implicit_mods: Vec::new(),
            fractured_mods: Vec::new(),
            desecrated_mods: Vec::new(),
            enchant_mods: Vec::new(),
            rune_mods: vec!["Adds 10 to 20 Fire Damage".to_owned()],
            crafted_mods: Vec::new(),
            explicit_mods: Vec::new(),
            fractured_mod_groups: Vec::new(),
            fractured_mod_crafted: Vec::new(),
            desecrated_mod_groups: Vec::new(),
            crafted_mod_groups: Vec::new(),
            explicit_mod_groups: Vec::new(),
            augment_sockets: 1,
            has_socket_bound_augment: false,
            has_usable_augment_socket: true,
            astrid_socketed: false,
            granted_skills: Vec::new(),
            seller_account: None,
        };
        let parsed_open = parse_trade_listing_to_offer(
            &trade_open,
            EntryBaseKind::PartialBase,
            "trade_open",
            "Open Trade",
            "Открытый трейд",
            withered.base_id,
            81,
            &base_req,
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(!parsed_open.offer.astrid_socketed);
        assert!(parsed_open.offer.has_open_augment_socket);
        assert!(parsed_open.listing_item.has_open_augment_socket);

        let mut trade_astrid = trade_open.clone();
        trade_astrid.listing_id = "trade-astrid".to_owned();
        trade_astrid.astrid_socketed = true;
        trade_astrid.has_usable_augment_socket = false;
        let parsed_astrid = parse_trade_listing_to_offer(
            &trade_astrid,
            EntryBaseKind::PartialBase,
            "trade_astrid",
            "Astrid Trade",
            "Трейд с Астрид",
            withered.base_id,
            81,
            &base_req,
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(parsed_astrid.offer.astrid_socketed);
        assert!(!parsed_astrid.offer.has_open_augment_socket);
        assert!(parsed_astrid.listing_item.astrid_socketed);

        let mut trade_bound = trade_open;
        trade_bound.listing_id = "trade-bound".to_owned();
        trade_bound.has_socket_bound_augment = true;
        trade_bound.has_usable_augment_socket = false;
        let parsed_bound = parse_trade_listing_to_offer(
            &trade_bound,
            EntryBaseKind::PartialBase,
            "trade_bound",
            "Bound Trade",
            "Привязанный трейд",
            withered.base_id,
            81,
            &base_req,
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(!parsed_bound.offer.astrid_socketed);
        assert!(!parsed_bound.offer.has_open_augment_socket);
        assert!(!parsed_bound.offer.can_add_augment_socket);

        let mut trade_hybrid_bound = trade_bound;
        trade_hybrid_bound.listing_id = "trade-hybrid-bound".to_owned();
        trade_hybrid_bound.augment_sockets = 2;
        trade_hybrid_bound.has_socket_bound_augment = true;
        trade_hybrid_bound.has_usable_augment_socket = true;
        let parsed_hybrid = parse_trade_listing_to_offer(
            &trade_hybrid_bound,
            EntryBaseKind::PartialBase,
            "trade_hybrid",
            "Hybrid Bound Trade",
            "Гибридный привязанный трейд",
            withered.base_id,
            81,
            &base_req,
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(!parsed_hybrid.offer.astrid_socketed);
        assert!(parsed_hybrid.offer.has_open_augment_socket);

        let mut offer_req = base_req;
        offer_req.entry_offers = vec![
            parsed_open.offer,
            parsed_astrid.offer,
            parsed_bound.offer,
            parsed_hybrid.offer,
        ];
        let (offer_pool, _) = build_solve_inputs_for_base_at_ilvl(
            &offer_req,
            withered.base_id,
            Some(81),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert_eq!(
            offer_pool
                .entry_bases
                .iter()
                .find(|o| o.id == "trade_open")
                .unwrap()
                .augment_socket_state,
            AugmentSocketState::UsableSocket
        );
        assert_eq!(
            offer_pool
                .entry_bases
                .iter()
                .find(|o| o.id == "trade_astrid")
                .unwrap()
                .augment_socket_state,
            AugmentSocketState::AstridSocketed
        );
        assert_eq!(
            offer_pool
                .entry_bases
                .iter()
                .find(|o| o.id == "trade_bound")
                .unwrap()
                .augment_socket_state,
            AugmentSocketState::CannotSocket
        );
        assert_eq!(
            offer_pool
                .entry_bases
                .iter()
                .find(|o| o.id == "trade_hybrid")
                .unwrap()
                .augment_socket_state,
            AugmentSocketState::UsableSocket
        );
    }

    #[test]
    fn resolve_action_icons_for_class_returns_composite_omen_and_orb_pairs() {
        let icons: HashMap<String, String> = [
            ("omen-of-sinistral-coronation", "omen_sin_cor.png"),
            ("perfect-regal-orb", "perf_regal.png"),
            ("omen-of-whittling", "omen_whittle.png"),
            ("chaos-orb", "chaos.png"),
            ("omen-of-light", "omen_light.png"),
            ("orb-of-annulment", "annul.png"),
            ("omen-of-sinistral-necromancy", "omen_sin_necro.png"),
            ("omen-of-the-sovereign", "omen_sov.png"),
            ("ancient-jawbone", "ancient_jaw.png"),
            ("omen-of-sinistral-crystallisation", "omen_sin_cryst.png"),
            ("greater-essence-of-sorcery", "ess_sorc.png"),
            ("hinekoras-lock", "lock.png"),
            ("exalted-orb", "exalt.png"),
            ("perfect-exalted-orb", "perf_exalt.png"),
            ("perfect-orb-of-transmutation", "perf_trans.png"),
            ("astrids-creativity", "astrid.png"),
            ("artificers-orb", "artificer.png"),
            ("omen-of-abyssal-echoes", "omen_echoes.png"),
            ("preserved-jawbone", "pres_jaw.png"),
            ("omen-of-catalysing-exaltation", "omen_cat.png"),
            ("flesh-catalyst", "flesh_cat.png"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

        let cases: &[(&str, &str, &[&str])] = &[
            (
                "sinistral_coronation_perfect_regal",
                "Wand",
                &["omen_sin_cor.png", "perf_regal.png"],
            ),
            (
                "whittling_chaos",
                "Wand",
                &["omen_whittle.png", "chaos.png"],
            ),
            ("light_annul", "Wand", &["omen_light.png", "annul.png"]),
            (
                "sinistral_necromancy_sovereign_ancient_bone",
                "Wand",
                &["omen_sin_necro.png", "omen_sov.png", "ancient_jaw.png"],
            ),
            (
                "sinistral_crystallisation_essence_greater-essence-of-sorcery",
                "Wand",
                &["omen_sin_cryst.png", "ess_sorc.png"],
            ),
            (
                "hinekora_lock_perfect_exalt",
                "Wand",
                &["lock.png", "perf_exalt.png"],
            ),
            // Accepting a previewed Lock outcome consumes ONLY the previewed orb (no extra Lock).
            ("lock_accept_exalt", "Wand", &["exalt.png"]),
            // Astrid's Creativity: open socket spends only the rune; closed socket spends Artificer + rune.
            ("socket_astrids_creativity", "Wand", &["astrid.png"]),
            (
                "socket_astrids_creativity_artificer",
                "Wand",
                &["artificer.png", "astrid.png"],
            ),
            // Well of Souls reveal: bone was already spent on Desecrate; free reveal spends nothing,
            // while Echoes reveal spends ONLY Omen of Abyssal Echoes.
            ("abyssal_echoes_reveal_prefix", "Wand", &["omen_echoes.png"]),
            (
                "abyssal_echoes_reveal_prefix_ulaman",
                "Wand",
                &["omen_echoes.png"],
            ),
            ("reveal_well_prefix", "Wand", &[]),
            ("reveal_well_prefix_ulaman", "Wand", &[]),
            // Catalysing Exalt consumes Omen + 20x Catalyst + Exalted Orb.
            (
                "catalysing_flesh_catalyst_exalt",
                "Ring",
                &["omen_cat.png", "flesh_cat.png", "exalt.png"],
            ),
            ("perfect_transmute", "Wand", &["perf_trans.png"]),
            ("restart", "Wand", &["wand.png"]),
        ];
        for &(action_id, class_id, expected) in cases {
            assert_eq!(
                resolve_action_icons_for_class(action_id, class_id, &icons, Some("wand.png")),
                expected.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(),
                "action_id={action_id}"
            );
        }
        // First icon matches backward-compatible `resolve_action_icon_for_class`.
        assert_eq!(
            resolve_action_icon_for_class(
                "sinistral_coronation_perfect_regal",
                "Wand",
                &icons,
                Some("wand.png")
            ),
            Some("omen_sin_cor.png".to_owned())
        );

        // Legacy saved BranchSummary JSON without `next_action_*` fields deserializes cleanly.
        let legacy_json = r#"{"next_state_id":5,"probability":0.5,"is_goal":false,"is_restart":false,"summary_en":"Magic [A]","summary_ru":"Волшебный [A]"}"#;
        let parsed: poe2_solver::BranchSummary = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(parsed.next_action_id, None);
        assert_eq!(parsed.next_action_en, None);
        assert_eq!(parsed.next_action_ru, None);
    }

    #[test]
    #[allow(clippy::too_many_lines, clippy::expect_used)]
    fn phase1a_k_zero_validation_hybrid_trade_parse_and_fallback_provenance() {
        let mut cat = build_fallback_wand_catalog();
        // Also inject a standalone `+1 to Level of all Spell Skills` Suffix tier (mirrors real
        // Steam catalog T5) so separate `+1 Spell` + `+150 Mana` are both independently valid mods.
        cat.mods.push(ModRecord {
            id: "GlobalSpellGemsLevelWeapon1".to_owned(),
            name_en: "Mage's".to_owned(),
            name_ru: Some("Мага".to_owned()),
            domain: DOMAIN_ITEM,
            generation_type: GEN_SUFFIX,
            level: 1,
            spawn_level_override: 0,
            is_essence_only: false,
            families: vec!["IncreaseSocketedGemLevel".to_owned()],
            tags: vec!["caster".to_owned(), "gem".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "spell_skill_gem_level_+".to_owned(),
                min: 1,
                max: 1,
            }],
            spawn_weights: Vec::new(),
        });
        // Inject a synthetic Celestial Alloy multi-stat hybrid Prefix (`base_maximum_mana` + `spell_skill_gem_level_+`).
        cat.mods.push(ModRecord {
            id: "AlloySpellLevelManaHybrid1".to_owned(),
            name_en: "Verisium".to_owned(),
            name_ru: Some("Веризиум".to_owned()),
            domain: DOMAIN_ITEM,
            generation_type: GEN_PREFIX,
            level: 1,
            spawn_level_override: 0,
            is_essence_only: true,
            families: vec!["AlloySpellMana".to_owned()],
            tags: vec!["caster".to_owned(), "mana".to_owned()],
            stats: vec![
                ModStatBound {
                    stat_id: "base_maximum_mana".to_owned(),
                    min: 142,
                    max: 188,
                },
                ModStatBound {
                    stat_id: "spell_skill_gem_level_+".to_owned(),
                    min: 1,
                    max: 1,
                },
            ],
            spawn_weights: Vec::new(),
        });
        cat.essences.push(poe2_data::EssenceRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy10".to_owned(),
            name_en: "Celestial Alloy".to_owned(),
            name_ru: Some("Небесный сплав".to_owned()),
            tier: 1,
            is_perfect: false,
            dds_icon: None,
        });
        cat.essence_mods.push(poe2_data::EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy10".to_owned(),
            target_category_id: "Wand".to_owned(),
            mod_id: Some("AlloySpellLevelManaHybrid1".to_owned()),
            display_mod_id: None,
            text_en: String::new(),
            text_ru: None,
            outcome_mod_ids: vec!["AlloySpellLevelManaHybrid1".to_owned()],
            outcome_mod_weights: None,
            target_item_classes: vec!["Wand".to_owned()],
        });

        let weights = default_wand_weight_overlay().entries;
        let mut live_prices = default_fallback_prices("Fate of the Vaal");
        live_prices.source = PriceSource::PoeNinja;
        live_prices.divine_to_exalted = 1_300.0;
        // Remove Celestial Alloy quote to verify fallback provenance tracking.
        live_prices.items.remove("celestial-alloy");
        let dto = build_wand_catalog_dto(&cat, &weights, &live_prices, Path::new("."));
        let withered = dto
            .bases
            .iter()
            .find(|b| b.name_en == "Withered Wand")
            .unwrap();
        let alloy_fam = dto
            .families
            .iter()
            .find(|f| {
                f.tiers
                    .iter()
                    .any(|t| t.mod_id == "AlloySpellLevelManaHybrid1")
            })
            .unwrap();
        let cast_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();

        // 1. K = 0 in a non-empty K-of-N group must return BadRequest instead of being silently dropped.
        let mut req_k0: SolveRequest = serde_json::from_str("{}").unwrap();
        req_k0.groups.push(SolveGroupReqInput {
            required_count: 0,
            requirements: vec![SolveModReqInput {
                mod_group: cast_fam.mod_group,
                min_tier: 1,
                max_tier: 2,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
        });
        assert!(matches!(
            validate_global_required_structure(&req_k0, &dto),
            Err(AppError::BadRequest(_))
        ));

        // 2. Hybrid multi-line Trade2 finished wand listing (both adjacent AND separated lines)
        //    must combine `+1 to Level of all Spell Skills` + `+165 to Maximum Mana` into the
        //    single Celestial Alloy Prefix and pass strict `GoalSpec::is_satisfied`!
        let mut req_hybrid: SolveRequest = serde_json::from_str("{}").unwrap();
        req_hybrid.allowed_base_ids = vec![withered.base_id];
        req_hybrid.ilvl = 81;
        req_hybrid.max_states = 1_500;
        req_hybrid.mc_rollouts = 200;
        req_hybrid.sensitivity_pct = 0.0;
        req_hybrid.required = vec![
            SolveModReqInput {
                mod_group: alloy_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];
        let listing = TradeListingPreview {
            listing_id: "hybrid-finished-1".to_owned(),
            item_name: "Miracle Spire".to_owned(),
            base_type: "Withered Wand".to_owned(),
            rarity: "Rare".to_owned(),
            identified: true,
            ilvl: 81,
            fractured: false,
            corrupted: false,
            mirrored: false,
            price: Some(poe2_market::TradePrice {
                amount: 120.0,
                currency: "divine".to_owned(),
                price_type: "~price".to_owned(),
            }),
            implicit_mods: Vec::new(),
            fractured_mods: Vec::new(),
            desecrated_mods: Vec::new(),
            enchant_mods: Vec::new(),
            rune_mods: Vec::new(),
            crafted_mods: Vec::new(),
            explicit_mods: vec![
                "+165 to Maximum Mana".to_owned(),
                "27% increased Cast Speed".to_owned(),
                "+1 to Level of all Spell Skills".to_owned(),
            ],
            fractured_mod_groups: Vec::new(),
            fractured_mod_crafted: Vec::new(),
            desecrated_mod_groups: Vec::new(),
            crafted_mod_groups: Vec::new(),
            // Trade2 `extended.hashes.explicit`: lines 0 & 2 share mod index 0 (single hybrid mod).
            explicit_mod_groups: vec![vec![0], vec![1], vec![0]],
            augment_sockets: 1,
            has_socket_bound_augment: false,
            has_usable_augment_socket: true,
            astrid_socketed: false,
            granted_skills: Vec::new(),
            seller_account: Some("tester".to_owned()),
        };
        let parsed = parse_trade_listing_to_offer(
            &listing,
            EntryBaseKind::FinishedItem,
            "trade_finished_hybrid",
            "Finished Wand",
            "Готовый жезл",
            withered.base_id,
            81,
            &req_hybrid,
            &cat,
            &weights,
            &live_prices,
            &dto,
        )
        .unwrap();
        assert!(parsed.matches_target_pool);
        assert!(
            parsed
                .offer
                .affixes
                .iter()
                .any(|a| a.mod_group == alloy_fam.mod_group && a.rolled_value == Some(165)),
            "expected combined Celestial Alloy affix with primary mana roll 165, got {:?}",
            parsed.offer.affixes
        );

        // 3. Fallback price provenance reports unquoted Celestial Alloy when live prices miss it.
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req_hybrid,
            withered.base_id,
            Some(81),
            &cat,
            &weights,
            &live_prices,
            &dto,
        )
        .unwrap();
        let rep = poe2_solver::solve_wand_craft(&pool, &cfg).unwrap();
        let fb = collect_fallback_price_currencies(&rep, &live_prices, "Wand");
        assert!(
            fb.iter().any(|n| n == "Celestial Alloy"),
            "expected Celestial Alloy in fallback_price_currencies, got {fb:?}"
        );

        // 4. Unified Alloy fallback price: partial live cache missing Verisium MUST price
        //    Celestial Alloy at 30.0 * live_div_rate (30 Div), NOT 0.625 Div!
        let cel_ess = pool
            .essences
            .iter()
            .find(|e| e.name_en == "Celestial Alloy")
            .expect("Celestial Alloy must be present in solver essence pool");
        assert!(
            (cel_ess.price - 30.0 * 1_300.0).abs() < 1e-6,
            "expected Celestial Alloy fallback = 30 Div ({}), got {}",
            30.0 * 1_300.0,
            cel_ess.price
        );

        // 5. Two SEPARATE non-hybrid explicit mods (`+1 Spell Skills` + `+150 Mana`) MUST NOT be
        //    merged into Celestial Alloy (both with explicit disjoint `extended` hashes AND without
        //    `extended` metadata)!
        let separate_json = r#"{
            "result": [{
                "id": "sep-1",
                "listing": {"price": {"amount": 5, "currency": "divine", "type": "~price"}},
                "item": {
                    "name": "Fake Hybrid",
                    "baseType": "Withered Wand",
                    "rarity": "Rare",
                    "identified": true,
                    "ilvl": 81,
                    "explicitMods": [
                        "+150 to Maximum Mana",
                        "27% increased Cast Speed",
                        "+1 to Level of all Spell Skills"
                    ],
                    "extended": {
                        "mods": {
                            "explicit": [
                                {"name": "Sapphire", "tier": "P2", "magnitudes": [{"hash": "explicit.stat_1050105434", "min": "140", "max": "154"}]},
                                {"name": "of Skill", "tier": "S1", "magnitudes": [{"hash": "explicit.stat_2891184298", "min": "25", "max": "29"}]},
                                {"name": "Mage's", "tier": "P5", "magnitudes": [{"hash": "explicit.stat_124131830", "min": "1", "max": "1"}]}
                            ]
                        },
                        "hashes": {
                            "explicit": [
                                ["explicit.stat_1050105434", [0]],
                                ["explicit.stat_2891184298", [1]],
                                ["explicit.stat_124131830", [2]]
                            ]
                        }
                    }
                }
            }]
        }"#;
        let sep_listing = poe2_market::parse_trade2_fetch_response(separate_json)
            .unwrap()
            .pop()
            .unwrap();
        assert_eq!(
            sep_listing.explicit_mod_groups,
            vec![vec![0], vec![1], vec![2]]
        );
        // Must NOT match the Celestial Alloy finished-item goal!
        assert!(
            parse_trade_listing_to_offer(
                &sep_listing,
                EntryBaseKind::FinishedItem,
                "sep_finished",
                "Sep",
                "Раздельные",
                withered.base_id,
                81,
                &req_hybrid,
                &cat,
                &weights,
                &live_prices,
                &dto,
            )
            .is_none(),
            "separate +1 Spell + +150 Mana with disjoint extended hashes must NOT merge into Celestial Alloy"
        );
        // Even without `extended` metadata, two valid standalone mods must NOT merge into Celestial Alloy.
        let mut sep_no_ext = sep_listing;
        sep_no_ext.explicit_mod_groups.clear();
        assert!(
            parse_trade_listing_to_offer(
                &sep_no_ext,
                EntryBaseKind::FinishedItem,
                "sep_no_ext",
                "Sep",
                "Раздельные",
                withered.base_id,
                81,
                &req_hybrid,
                &cat,
                &weights,
                &live_prices,
                &dto,
            )
            .is_none(),
            "separate +1 Spell + +150 Mana without extended metadata must NOT merge into Celestial Alloy"
        );

        // 6. Starter-base Trade2 filters: `magic_2mod_*` and `rare_2mod_*` emit exact stat_filters
        //    when all affixes map, and are OMITTED (never filterless!) when any affix is unmappable.
        let spell_dmg_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let mut req_starter: SolveRequest = serde_json::from_str("{}").unwrap();
        req_starter.required = vec![
            SolveModReqInput {
                mod_group: spell_dmg_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];
        let be_list = vec![
            poe2_solver::EntryBreakEven {
                offer_id: format!(
                    "magic_2mod_{}_{}",
                    spell_dmg_fam.mod_group, cast_fam.mod_group
                ),
                name_en: "Magic 2-mod".to_owned(),
                name_ru: "Маг 2-мод".to_owned(),
                current_offer_price: 0.0,
                one_shot_max_price: Some(1_300.0),
                repeatable_max_price: Some(1_300.0),
                base_reachable: true,
                profitable_at_offer_price: true,
                is_symbolic: true,
            },
            poe2_solver::EntryBreakEven {
                offer_id: format!(
                    "rare_2mod_{}_{}",
                    spell_dmg_fam.mod_group, cast_fam.mod_group
                ),
                name_en: "Rare 2-mod".to_owned(),
                name_ru: "Редк 2-мод".to_owned(),
                current_offer_price: 0.0,
                one_shot_max_price: Some(2_600.0),
                repeatable_max_price: Some(2_600.0),
                base_reachable: true,
                profitable_at_offer_price: true,
                is_symbolic: true,
            },
            poe2_solver::EntryBreakEven {
                offer_id: format!("rare_2mod_{}_65500", spell_dmg_fam.mod_group),
                name_en: "Unmappable Rare 2-mod".to_owned(),
                name_ru: "Несопоставляемый".to_owned(),
                current_offer_price: 0.0,
                one_shot_max_price: Some(5_000.0),
                repeatable_max_price: Some(5_000.0),
                base_reachable: true,
                profitable_at_offer_price: true,
                is_symbolic: true,
            },
        ];
        let filters = build_break_even_trade_filters(
            &be_list,
            "Withered Wand",
            81,
            1_300.0,
            &dto,
            &req_starter,
        );
        let m2 = filters
            .get(&format!(
                "magic_2mod_{}_{}",
                spell_dmg_fam.mod_group, cast_fam.mod_group
            ))
            .expect("mappable magic_2mod must emit Trade2 filter");
        assert_eq!(m2.rarity.as_deref(), Some("magic"));
        assert_eq!(m2.stat_filters.len(), 2);
        assert!(m2.require_uncorrupted);
        assert_eq!(m2.max_explicit_mods, Some(2));
        assert_eq!(m2.exact_rarity.as_deref(), Some("magic"));
        assert!(
            !m2.direct_trade_url_supported,
            "magic_2mod requires local family/provenance verification so direct Trade2 URL must be suppressed"
        );
        let r2 = filters
            .get(&format!(
                "rare_2mod_{}_{}",
                spell_dmg_fam.mod_group, cast_fam.mod_group
            ))
            .expect("mappable rare_2mod must emit Trade2 filter");
        assert_eq!(r2.rarity.as_deref(), Some("rare"));
        assert_eq!(r2.stat_filters.len(), 2);
        assert!(r2.require_uncorrupted);
        assert_eq!(r2.max_explicit_mods, Some(2));
        assert_eq!(r2.exact_rarity.as_deref(), Some("rare"));
        assert!(
            !r2.direct_trade_url_supported,
            "rare_2mod cannot enforce <= 2 explicit mods in a direct Trade2 URL"
        );
        assert!(
            !filters.contains_key(&format!("rare_2mod_{}_65500", spell_dmg_fam.mod_group)),
            "unmappable starter candidate must NOT emit a filterless Trade2 link"
        );
    }

    #[test]
    fn fractured_mark_of_abyssal_lord_preserves_locked_and_provenance_across_solver_encoding() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();

        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.allowed_base_ids = vec![dto.bases[0].base_id];
        req.ilvl = 82;
        req.required = vec![SolveModReqInput {
            mod_group: spell_dmg.mod_group,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        req.current_item = Some(CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(dto.bases[0].base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: spell_dmg.mod_group,
                    tier: 3,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    rolled_value: None,
                    is_crafted: true,
                    special: AffixSpecial::MarkOfAbyssalLord,
                    slot: Some(AffixSlot::Suffix),
                },
            ],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        });

        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req,
            dto.bases[0].base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let key = pool.current_item.unwrap();
        assert!(
            key.flags().has_fractured(),
            "HAS_FRACTURED flag must be set when MarkOfAbyssalLord is fractured"
        );
        let mark_def = pool
            .current_item_affixes
            .iter()
            .find(|d| d.special == AffixSpecial::MarkOfAbyssalLord)
            .unwrap();
        assert_eq!(mark_def.provenance, Provenance::Fractured);
        assert!(mark_def.locked);
        assert!(mark_def.is_crafted);

        let built = poe2_solver::build_wand_craft_graph(&pool, &cfg).unwrap();
        let cont_act = (0..built.graph.actions.len())
            .find(|&ai| built.action_id(ai) == Some("continue_current"))
            .unwrap();
        let curr_sid = built.graph.action_outcomes(&built.graph.actions[cont_act])[0].next_state;
        let graph_key = built.graph.states[curr_sid as usize];
        assert!(graph_key.flags().has_fractured());
        let graph_mark_def = graph_key
            .suffixes()
            .into_iter()
            .filter(|id| !id.is_empty())
            .map(|id| built.affix_defs[id.as_usize()])
            .find(|d| d.special == AffixSpecial::MarkOfAbyssalLord)
            .unwrap();
        assert_eq!(graph_mark_def.provenance, Provenance::Fractured);
        assert!(graph_mark_def.locked);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn round3_p1_4_exact_t2_stat_bounds_and_fractured_1mod_starter_filter_contract() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let cast_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let t2 = cast_fam.tiers.iter().find(|t| t.tier == 2).unwrap();
        let t2_min = f64::from(t2.stats[0].min);
        let t2_max = f64::from(t2.stats[0].max);
        let t1 = cast_fam.tiers.iter().find(|t| t.tier == 1).unwrap();
        assert!(
            t1.stats[0].max > t2.stats[0].max,
            "T1 max must exceed T2 max for cap check"
        );

        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.ilvl = 82;
        req.required = vec![SolveModReqInput {
            mod_group: cast_fam.mod_group,
            min_tier: 2,
            max_tier: 2,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];

        let be_list = vec![
            poe2_solver::EntryBreakEven {
                offer_id: format!("fractured_mod_{}", cast_fam.mod_group),
                name_en: "Fractured T2 Cast Speed".to_owned(),
                name_ru: "Расколотый T2".to_owned(),
                current_offer_price: 0.0,
                one_shot_max_price: Some(600.0),
                repeatable_max_price: Some(600.0),
                base_reachable: true,
                profitable_at_offer_price: true,
                is_symbolic: true,
            },
            poe2_solver::EntryBreakEven {
                offer_id: format!("magic_1mod_{}", cast_fam.mod_group),
                name_en: "Magic 1-mod T2 Cast Speed".to_owned(),
                name_ru: "Волшебный 1-мод T2".to_owned(),
                current_offer_price: 0.0,
                one_shot_max_price: Some(240.0),
                repeatable_max_price: Some(240.0),
                base_reachable: true,
                profitable_at_offer_price: true,
                is_symbolic: true,
            },
        ];

        let filters =
            build_break_even_trade_filters(&be_list, "Withered Wand", 82, 120.0, &dto, &req);

        // 1. Symbolic `fractured_mod_*`: real 4–6-mod Fractured Rare allowed (`max_explicit_mods: None`)
        //    with T2 min/max + strict Rare/uncorrupted/fractured/expected_affixes + direct URL suppressed.
        let frac = filters
            .get(&format!("fractured_mod_{}", cast_fam.mod_group))
            .unwrap();
        assert_eq!(frac.rarity.as_deref(), Some("rare"));
        assert_eq!(frac.exact_rarity.as_deref(), Some("rare"));
        assert!(frac.fractured_only);
        assert!(frac.require_uncorrupted);
        assert_eq!(frac.max_explicit_mods, None);
        assert!(
            !frac.direct_trade_url_supported,
            "fractured_mod_* must suppress direct Trade2 URL (cannot distinguish pure vs hybrid/crafted)"
        );
        assert_eq!(frac.stat_filters.len(), 1);
        assert_eq!(frac.stat_filters[0].min, Some(t2_min));
        assert_eq!(frac.stat_filters[0].max, Some(t2_max));
        assert_eq!(frac.expected_affixes.len(), 1);
        assert!(frac.expected_affixes[0].require_fractured);
        assert_eq!(
            frac.expected_affixes[0].expected_provenance,
            Some(Provenance::Fractured)
        );
        assert!(!frac.expected_affixes[0].expected_is_crafted);

        // 2. Magic 1-mod T2 Cast Speed: carries both min & max bounds and rejects T1 overshoot.
        let m1 = filters
            .get(&format!("magic_1mod_{}", cast_fam.mod_group))
            .unwrap();
        assert_eq!(m1.stat_filters.len(), 1);
        assert_eq!(m1.stat_filters[0].min, Some(t2_min));
        assert_eq!(m1.stat_filters[0].max, Some(t2_max));
        assert!(!m1.direct_trade_url_supported);

        // 3. Verify `filter_listings_by_shape` + `listing_matches_expected_affixes` built from `frac`:
        //    - Accepts a real 4-mod Fractured Rare with the right T2 fractured mod
        //    - Rejects T1 overshoot, corrupted, crafted-fractured, and non-rare items!
        let shape = poe2_market::TradeLotShapeFilter {
            exact_rarity: frac.exact_rarity.clone(),
            require_uncorrupted: frac.require_uncorrupted,
            max_explicit_mods: frac.max_explicit_mods,
            require_fractured: frac.fractured_only,
            required_stat_filters: frac.stat_filters.clone(),
        };
        let make_lot = |id: &str,
                        frac_val: i32,
                        extra_explicit: usize,
                        corrupted: bool,
                        crafted_frac: bool| {
            poe2_market::TradeListingPreview {
                listing_id: id.to_owned(),
                item_name: id.to_owned(),
                base_type: "Withered Wand".to_owned(),
                rarity: "Rare".to_owned(),
                identified: true,
                ilvl: 82,
                fractured: true,
                corrupted,
                mirrored: false,
                price: Some(poe2_market::TradePrice {
                    amount: 1.0,
                    currency: "divine".to_owned(),
                    price_type: "~price".to_owned(),
                }),
                implicit_mods: Vec::new(),
                fractured_mods: vec![format!("{frac_val}% increased Cast Speed")],
                desecrated_mods: Vec::new(),
                enchant_mods: Vec::new(),
                rune_mods: Vec::new(),
                crafted_mods: Vec::new(),
                explicit_mods: [
                    "+32 to Intelligence",
                    "+140 to Maximum Mana",
                    "65% increased Mana Regeneration Rate",
                ]
                .into_iter()
                .take(extra_explicit)
                .map(str::to_owned)
                .collect(),
                fractured_mod_groups: Vec::new(),
                fractured_mod_crafted: vec![crafted_frac],
                desecrated_mod_groups: Vec::new(),
                crafted_mod_groups: Vec::new(),
                explicit_mod_groups: Vec::new(),
                augment_sockets: 0,
                has_socket_bound_augment: false,
                has_usable_augment_socket: false,
                astrid_socketed: false,
                granted_skills: Vec::new(),
                seller_account: None,
            }
        };
        let t2_val = t2.stats[0].min;
        let t1_val = t1.stats[0].max;
        let shape_kept = poe2_market::filter_listings_by_shape(
            vec![
                make_lot("ok-4mod-t2", t2_val, 3, false, false),
                make_lot("reject-t1-overshoot", t1_val, 3, false, false),
                make_lot("reject-corrupted", t2_val, 3, true, false),
                make_lot("crafted-frac-candidate", t2_val, 3, false, true),
            ],
            &shape,
        );
        let kept: Vec<_> = shape_kept
            .into_iter()
            .filter(|lot| listing_matches_expected_affixes(lot, &frac.expected_affixes, &dto))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].listing_id, "ok-4mod-t2");
    }

    #[test]
    fn resolve_action_icons_for_class_handles_10000_nested_hinekora_prefixes_safely() {
        let mut icons = HashMap::new();
        icons.insert("hinekoras-lock".to_owned(), "lock.png".to_owned());
        icons.insert("exalted-orb".to_owned(), "exalt.png".to_owned());
        let nested = format!("{}exalt", "hinekora_lock_".repeat(10_000));
        let resolved = resolve_action_icons_for_class(&nested, "Wand", &icons, Some("wand.png"));
        assert_eq!(
            resolved,
            vec!["lock.png".to_owned(), "exalt.png".to_owned()]
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn collapse_copilot_junk_outcomes_direct_vs_sub_outcomes_and_can_desecrate_flag() {
        let dummy_item = |tier: u8| CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: 23,
                tier,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: None,
                is_crafted: false,
                special: AffixSpecial::None,
                slot: None,
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let make_opt = |diff_en: &str, diff_ru: &str, prob: f64, next_act: &str, tier: u8| {
            CopilotOutcomeOption {
                label_en: format!("Rare [{diff_en}]"),
                label_ru: format!("Редкий [{diff_ru}]"),
                diff_en: diff_en.to_owned(),
                diff_ru: diff_ru.to_owned(),
                probability_pct: prob,
                is_goal: false,
                is_restart: false,
                next_item: Some(dummy_item(tier)),
                next_action_id: Some(next_act.to_owned()),
                next_action_en: Some(next_act.to_owned()),
                next_action_ru: Some(next_act.to_owned()),
                next_icon_files: Vec::new(),
                sub_outcomes: Vec::new(),
            }
        };

        // 1. Different canonical states (`ilvl 52, 64, 79`) -> collapsed with `next_item: None`
        //    and all 3 concrete variants in `sub_outcomes`, preserving target hit at index 0!
        let target_opt = CopilotOutcomeOption {
            label_en: "Rare [T1 Cast Speed]".to_owned(),
            label_ru: "Редкий [T1 Скорость сотворения чар]".to_owned(),
            diff_en: "+ T1 Cast Speed".to_owned(),
            diff_ru: "+ T1 Скорость сотворения чар".to_owned(),
            probability_pct: 4.5,
            is_goal: false,
            is_restart: false,
            next_item: Some(dummy_item(1)),
            next_action_id: Some("exalt".to_owned()),
            next_action_en: Some("Exalted Orb".to_owned()),
            next_action_ru: Some("Сфера возвышения".to_owned()),
            next_icon_files: Vec::new(),
            sub_outcomes: Vec::new(),
        };
        let collapsed_diff = collapse_copilot_junk_outcomes(
            vec![
                (100, 1, target_opt),
                (
                    201,
                    2,
                    make_opt(
                        "+ Junk Suffix (ilvl 52)",
                        "+ Мусорный суффикс (ilvl 52)",
                        10.0,
                        "whittling_chaos",
                        5,
                    ),
                ),
                (
                    202,
                    2,
                    make_opt(
                        "+ Junk Suffix (ilvl 64)",
                        "+ Мусорный суффикс (ilvl 64)",
                        15.0,
                        "whittling_chaos",
                        4,
                    ),
                ),
                (
                    203,
                    2,
                    make_opt(
                        "+ Junk Suffix (ilvl 79)",
                        "+ Мусорный суффикс (ilvl 79)",
                        12.5,
                        "whittling_chaos",
                        3,
                    ),
                ),
            ],
            None,
        );
        assert_eq!(collapsed_diff.len(), 2);
        assert_eq!(collapsed_diff[0].diff_en, "+ T1 Cast Speed");
        assert!(collapsed_diff[0].next_item.is_some());
        assert!(collapsed_diff[0].sub_outcomes.is_empty());

        let junk_group = &collapsed_diff[1];
        assert!((junk_group.probability_pct - 37.5).abs() < 1e-9);
        assert_eq!(
            junk_group.diff_ru,
            "+ Любой мусорный суффикс (ilvl 52, 64, 79)"
        );
        assert_eq!(junk_group.diff_en, "+ Any junk suffix (ilvl 52, 64, 79)");
        assert!(
            junk_group.next_item.is_none(),
            "differing canonical ilvl states must NOT silently pick one state"
        );
        assert_eq!(junk_group.sub_outcomes.len(), 3);
        assert!((junk_group.sub_outcomes[0].probability_pct - 15.0).abs() < 1e-9);

        // 2. Identical canonical `next_state_id` -> direct 1-click transition (`next_item: Some`, `sub_outcomes: []`).
        let collapsed_same = collapse_copilot_junk_outcomes(
            vec![
                (
                    300,
                    2,
                    make_opt("+ Junk Suffix", "+ Мусорный суффикс", 20.0, "chaos", 5),
                ),
                (
                    300,
                    2,
                    make_opt("+ Junk Suffix", "+ Мусорный суффикс", 15.0, "chaos", 5),
                ),
            ],
            None,
        );
        assert_eq!(collapsed_same.len(), 1);
        assert!((collapsed_same[0].probability_pct - 35.0).abs() < 1e-9);
        assert!(collapsed_same[0].next_item.is_some());
        assert!(collapsed_same[0].sub_outcomes.is_empty());

        // 3. `WandModFamilyDto::can_desecrate`: `true` for normal/desecrated, `false` for essence-only.
        let mut cat = poe2_data::build_fallback_wand_catalog();
        cat.mods.push(ModRecord {
            id: "EssenceOnlyWandTestMod".to_owned(),
            name_en: "of Essence Only".to_owned(),
            name_ru: Some("Сущностный тест".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 50,
            families: vec!["EssenceOnlyTestFamily".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "essence_only_test_stat_+".to_owned(),
                min: 10,
                max: 20,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            }],
            is_essence_only: true,
            spawn_level_override: 0,
        });
        cat.essences.push(poe2_data::EssenceRecord {
            base_item_id: "EssenceTestBase".to_owned(),
            name_en: "Essence of Test".to_owned(),
            name_ru: None,
            tier: 3,
            is_perfect: false,
            dds_icon: None,
        });
        cat.essence_mods.push(poe2_data::EssenceModRecord {
            essence_base_item_id: "EssenceTestBase".to_owned(),
            target_category_id: "Wand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("EssenceOnlyWandTestMod".to_owned()),
            display_mod_id: None,
            text_en: "Essence test".to_owned(),
            text_ru: None,
            outcome_mod_ids: vec!["EssenceOnlyWandTestMod".to_owned()],
            outcome_mod_weights: None,
        });
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &cat, &[], &prices, Path::new("."));
        let normal_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id.contains("cast_speed"))
            .unwrap();
        assert!(normal_fam.can_desecrate);
        let ess_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "essence_only_test_stat_+")
            .unwrap();
        assert!(!ess_fam.can_desecrate);
        assert!(ess_fam.tiers.iter().all(|t| !t.can_desecrate));
        assert!(normal_fam.tiers.iter().all(|t| t.can_desecrate));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn copilot_junk_collapsing_preserves_24_variants_discontinuous_ilvl_runs_and_distinct_sub_outcomes()
     {
        let make_item = |mod_group: u16, tier: u8, prov: Provenance| CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group,
                tier,
                roll_class: 0,
                provenance: prov,
                rolled_value: None,
                is_crafted: false,
                special: AffixSpecial::None,
                slot: None,
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let target_opt = CopilotOutcomeOption {
            label_en: "Rare [T1 Cast Speed]".to_owned(),
            label_ru: "Редкий [T1 Скорость сотворения чар]".to_owned(),
            diff_en: "+ T1 Cast Speed".to_owned(),
            diff_ru: "+ T1 Скорость сотворения чар".to_owned(),
            probability_pct: 4.0,
            is_goal: false,
            is_restart: false,
            next_item: Some(make_item(10, 1, Provenance::Normal)),
            next_action_id: Some("exalt".to_owned()),
            next_action_en: Some("Exalted Orb".to_owned()),
            next_action_ru: Some("Сфера возвышения".to_owned()),
            next_icon_files: Vec::new(),
            sub_outcomes: Vec::new(),
        };

        // 1 useful outcome (4%) + 24 junk variants (4% each = 96%) spanning ilvl 52..=75,
        // with ilvl 64 taking a DIFFERENT next action (`annul` instead of `whittling_chaos`).
        let mut raw = vec![(100u32, 1u8, target_opt)];
        for (idx, ilvl) in (52u8..=75u8).enumerate() {
            let next_act = if ilvl == 64 {
                "annul"
            } else {
                "whittling_chaos"
            };
            raw.push((
                200 + idx as u32,
                2u8,
                CopilotOutcomeOption {
                    label_en: format!("Rare [Junk Suffix (ilvl {ilvl})]"),
                    label_ru: format!("Редкий [Мусорный суффикс (ilvl {ilvl})]"),
                    diff_en: format!("+ Junk Suffix (ilvl {ilvl})"),
                    diff_ru: format!("+ Мусорный суффикс (ilvl {ilvl})"),
                    probability_pct: 4.0,
                    is_goal: false,
                    is_restart: false,
                    next_item: Some(make_item(23, 5, Provenance::Normal)),
                    next_action_id: Some(next_act.to_owned()),
                    next_action_en: Some(next_act.to_owned()),
                    next_action_ru: Some(next_act.to_owned()),
                    next_icon_files: Vec::new(),
                    sub_outcomes: Vec::new(),
                },
            ));
        }

        let collapsed = collapse_copilot_junk_outcomes(raw, None);
        assert_eq!(collapsed.len(), 3, "1 useful + 2 collapsed junk groups");
        assert_eq!(collapsed[0].diff_en, "+ T1 Cast Speed");
        assert!((collapsed[0].probability_pct - 4.0).abs() < 1e-9);

        let main_junk = &collapsed[1];
        assert!(
            (main_junk.probability_pct - 92.0).abs() < 1e-9,
            "all 23 whittling junk variants must sum to 92% (not truncated at 15!)"
        );
        assert_eq!(
            main_junk.diff_en,
            "+ Any junk suffix (ilvl 52\u{2013}63, 65\u{2013}75)"
        );
        assert_eq!(
            main_junk.diff_ru,
            "+ Любой мусорный суффикс (ilvl 52\u{2013}63, 65\u{2013}75)"
        );
        assert_eq!(main_junk.sub_outcomes.len(), 23);

        let gap_junk = &collapsed[2];
        assert!((gap_junk.probability_pct - 4.0).abs() < 1e-9);
        assert_eq!(gap_junk.diff_en, "+ Junk Suffix (ilvl 64)");
        assert_eq!(gap_junk.next_action_id.as_deref(), Some("annul"));

        let total_junk_prob = main_junk.probability_pct + gap_junk.probability_pct;
        assert!(
            (total_junk_prob - 96.0).abs() < 1e-9,
            "100% of all 24 junk variants must be preserved (got {total_junk_prob})"
        );

        // Two distinct canonical states with the SAME ilvl (64) inside one collapsed group MUST
        // produce visibly distinct `diff_en` and `diff_ru` on their `sub_outcomes`.
        let cat = poe2_data::build_fallback_wand_catalog();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &cat, &[], &prices, Path::new("."));
        let mg_a = dto.families[0].mod_group;
        let mg_b = dto.families[1].mod_group;
        let same_ilvl_collapsed = collapse_copilot_junk_outcomes(
            vec![
                (
                    501,
                    2,
                    CopilotOutcomeOption {
                        label_en: "Rare [Junk Suffix (ilvl 64)]".to_owned(),
                        label_ru: "Редкий [Мусорный суффикс (ilvl 64)]".to_owned(),
                        diff_en: "+ Junk Suffix (ilvl 64)".to_owned(),
                        diff_ru: "+ Мусорный суффикс (ilvl 64)".to_owned(),
                        probability_pct: 30.0,
                        is_goal: false,
                        is_restart: false,
                        next_item: Some(make_item(mg_a, 3, Provenance::Normal)),
                        next_action_id: Some("whittling_chaos".to_owned()),
                        next_action_en: Some("Whittling".to_owned()),
                        next_action_ru: Some("Whittling".to_owned()),
                        next_icon_files: Vec::new(),
                        sub_outcomes: Vec::new(),
                    },
                ),
                (
                    502,
                    2,
                    CopilotOutcomeOption {
                        label_en: "Rare [Junk Suffix (ilvl 64)]".to_owned(),
                        label_ru: "Редкий [Мусорный суффикс (ilvl 64)]".to_owned(),
                        diff_en: "+ Junk Suffix (ilvl 64)".to_owned(),
                        diff_ru: "+ Мусорный суффикс (ilvl 64)".to_owned(),
                        probability_pct: 20.0,
                        is_goal: false,
                        is_restart: false,
                        next_item: Some(make_item(mg_b, 4, Provenance::Normal)),
                        next_action_id: Some("whittling_chaos".to_owned()),
                        next_action_en: Some("Whittling".to_owned()),
                        next_action_ru: Some("Whittling".to_owned()),
                        next_icon_files: Vec::new(),
                        sub_outcomes: Vec::new(),
                    },
                ),
            ],
            Some(&dto),
        );
        assert_eq!(same_ilvl_collapsed.len(), 1);
        let subs = &same_ilvl_collapsed[0].sub_outcomes;
        assert_eq!(subs.len(), 2);
        assert_ne!(
            subs[0].diff_en, subs[1].diff_en,
            "same-ilvl sub-outcomes must have distinct diff_en"
        );
        assert_ne!(
            subs[0].diff_ru, subs[1].diff_ru,
            "same-ilvl sub-outcomes must have distinct diff_ru"
        );

        // Solver `priority_tier == 1` ("target mod + junk suffix") MUST stay in priority_cards
        // even when 20 distinct `priority_tier == 2` junk groups fill the 16-card UI budget.
        let mut mixed_raw: Vec<(u32, u8, CopilotOutcomeOption)> = Vec::new();
        for i in 0..20u32 {
            mixed_raw.push((
                600 + i,
                2,
                CopilotOutcomeOption {
                    label_en: format!("Rare [Junk Suffix (ilvl {})]", 50 + i),
                    label_ru: format!("Редкий [Мусорный суффикс (ilvl {})]", 50 + i),
                    diff_en: format!("+ Junk Suffix (ilvl {})", 50 + i),
                    diff_ru: format!("+ Мусорный суффикс (ilvl {})", 50 + i),
                    probability_pct: 4.0,
                    is_goal: false,
                    is_restart: false,
                    next_item: Some(make_item(mg_a, 3, Provenance::Normal)),
                    next_action_id: Some(format!("act_{i}")),
                    next_action_en: Some(format!("Act {i}")),
                    next_action_ru: Some(format!("Ход {i}")),
                    next_icon_files: Vec::new(),
                    sub_outcomes: Vec::new(),
                },
            ));
        }
        mixed_raw.push((
            700,
            1,
            CopilotOutcomeOption {
                label_en: "Rare [T1 Cast Speed, Junk Suffix (ilvl 55)]".to_owned(),
                label_ru: "Редкий [T1 Скорость сотворения чар, Мусорный суффикс (ilvl 55)]"
                    .to_owned(),
                diff_en: "+ T1 Cast Speed, + Junk Suffix (ilvl 55)".to_owned(),
                diff_ru: "+ T1 Скорость сотворения чар, + Мусорный суффикс (ilvl 55)".to_owned(),
                probability_pct: 0.5,
                is_goal: false,
                is_restart: false,
                next_item: Some(make_item(mg_b, 1, Provenance::Normal)),
                next_action_id: Some("whittling_chaos".to_owned()),
                next_action_en: Some("Whittling".to_owned()),
                next_action_ru: Some("Whittling".to_owned()),
                next_icon_files: Vec::new(),
                sub_outcomes: Vec::new(),
            },
        ));
        let mixed_out = collapse_copilot_junk_outcomes(mixed_raw, None);
        assert_eq!(mixed_out.len(), 16);
        assert!(
            mixed_out[0].diff_en.contains("T1 Cast Speed"),
            "solver priority_tier=1 'target + junk' must rank first and never be dropped by junk budget"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used, clippy::too_many_lines)]
    fn per_tier_can_desecrate_matches_solver_desecration_weight_and_bone_tier_floors() {
        let mut cat = poe2_data::build_fallback_wand_catalog();
        // Create a mixed family with 1 normal tier (can desecrate) and 1 essence-only tier
        // (cannot desecrate, higher roll so it becomes T1 while normal becomes T2).
        cat.mods.push(ModRecord {
            id: "MixedFamEssenceT1".to_owned(),
            name_en: "of Essence Spike".to_owned(),
            name_ru: Some("Сущностный пик".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 65,
            families: vec!["MixedDesecFamily".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "mixed_desec_test_stat_+".to_owned(),
                min: 40,
                max: 50,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            }],
            is_essence_only: true,
            spawn_level_override: 0,
        });
        cat.mods.push(ModRecord {
            id: "MixedFamNormalT2".to_owned(),
            name_en: "of Normal Roll".to_owned(),
            name_ru: Some("Обычный ролл".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 30,
            families: vec!["MixedDesecFamily".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "mixed_desec_test_stat_+".to_owned(),
                min: 10,
                max: 20,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 500,
            }],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        cat.essences.push(poe2_data::EssenceRecord {
            base_item_id: "MixedEssBase".to_owned(),
            name_en: "Essence of Mixed".to_owned(),
            name_ru: None,
            tier: 3,
            is_perfect: false,
            dds_icon: None,
        });
        cat.essence_mods.push(poe2_data::EssenceModRecord {
            essence_base_item_id: "MixedEssBase".to_owned(),
            target_category_id: "Wand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("MixedFamEssenceT1".to_owned()),
            display_mod_id: None,
            text_en: "Mixed essence".to_owned(),
            text_ru: None,
            outcome_mod_ids: vec!["MixedFamEssenceT1".to_owned()],
            outcome_mod_weights: None,
        });

        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &cat, &[], &prices, Path::new("."));
        let mixed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "mixed_desec_test_stat_+")
            .unwrap();
        assert!(mixed.can_desecrate, "family has one desecratable tier");
        let t1_ess = mixed
            .tiers
            .iter()
            .find(|t| t.mod_id == "MixedFamEssenceT1")
            .unwrap();
        let t2_norm = mixed
            .tiers
            .iter()
            .find(|t| t.mod_id == "MixedFamNormalT2")
            .unwrap();
        assert!(
            !t1_ess.can_desecrate,
            "essence-only tier must expose can_desecrate == false"
        );
        assert!(
            t2_norm.can_desecrate,
            "normal tier must expose can_desecrate == true"
        );

        // Verify parity with solver `CraftPool` `desecration_weight > 0.0`.
        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.ilvl = 82;
        req.required = vec![SolveModReqInput {
            mod_group: mixed.mod_group,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        let (pool, _) = build_solve_inputs_for_base_at_ilvl(
            &req,
            dto.bases[0].base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let pool_fam = pool
            .families
            .iter()
            .find(|f| f.mod_group == mixed.mod_group)
            .unwrap();
        for dto_tier in &mixed.tiers {
            let pool_tier = pool_fam
                .tiers
                .iter()
                .find(|t| t.tier == dto_tier.tier)
                .unwrap();
            assert_eq!(
                dto_tier.can_desecrate,
                pool_tier.desecration_weight > 0.0,
                "WandModTierDto::can_desecrate must match solver desecration_weight > 0.0"
            );
        }

        // Verify exact `BoneTier` floor parity with `poe2-core`.
        assert_eq!(poe2_core::BoneTier::Gnawed.min_mod_level(), 0);
        assert_eq!(poe2_core::BoneTier::Gnawed.max_item_ilvl(), Some(64));
        assert_eq!(poe2_core::BoneTier::Preserved.min_mod_level(), 0);
        assert_eq!(poe2_core::BoneTier::Preserved.max_item_ilvl(), None);
        assert_eq!(poe2_core::BoneTier::Ancient.min_mod_level(), 40);
        assert_eq!(poe2_core::BoneTier::Ancient.max_item_ilvl(), None);
    }

    #[test]
    #[allow(clippy::too_many_lines, clippy::expect_used)]
    fn round4_p1_3_expected_affixes_rejects_hybrid_spell_mana_and_accepts_pure_spell_damage() {
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        // Add matching 25-34% pure Spell Damage tier and 30-34% Spell Damage / +28-32 Mana hybrid tier
        // to reproduce the exact Round-4 finding (`31% Spell Damage / +31 Mana` vs pure `25-34%`).
        catalog.mods.push(ModRecord {
            id: "SpellDamageOnWeapon2".to_owned(),
            name_en: "Apprentice's".to_owned(),
            name_ru: Some("Ученический".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 15,
            families: vec!["WeaponCasterDamagePrefix".to_owned()],
            tags: vec!["caster".to_owned(), "damage".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "spell_damage_+%".to_owned(),
                min: 25,
                max: 34,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        catalog.mods.push(ModRecord {
            id: "SpellDamageAndManaOnWeapon4".to_owned(),
            name_en: "Mage's".to_owned(),
            name_ru: Some("Магический".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 20,
            families: vec!["SpellDamageAndMana".to_owned()],
            tags: vec!["caster".to_owned(), "damage".to_owned(), "mana".to_owned()],
            stats: vec![
                ModStatBound {
                    stat_id: "spell_damage_+%".to_owned(),
                    min: 30,
                    max: 34,
                },
                ModStatBound {
                    stat_id: "base_maximum_mana".to_owned(),
                    min: 28,
                    max: 32,
                },
            ],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });

        let prices = poe2_market::default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round4_p1_3_hybrid_vs_pure");
        let _ = std::fs::create_dir_all(&tmp);
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);

        let pure_spell_fam = dto
            .families
            .iter()
            .find(|f| {
                f.primary_stat_id == "spell_damage_+%" && f.tiers.iter().all(|t| t.stats.len() == 1)
            })
            .expect("pure Spell Damage family");
        let target_tier = pure_spell_fam
            .tiers
            .iter()
            .find(|t| t.stats[0].min == 25 && t.stats[0].max == 34)
            .expect("pure 25-34% Spell Damage tier");

        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.ilvl = 82;
        req.required = vec![SolveModReqInput {
            mod_group: pure_spell_fam.mod_group,
            min_tier: target_tier.tier,
            max_tier: target_tier.tier,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        let be_list = vec![poe2_solver::EntryBreakEven {
            offer_id: format!("fractured_mod_{}", pure_spell_fam.mod_group),
            name_en: "Fractured Spell Damage 25-34%".to_owned(),
            name_ru: "Расколотый урон от чар 25-34%".to_owned(),
            current_offer_price: 0.0,
            one_shot_max_price: Some(600.0),
            repeatable_max_price: Some(600.0),
            base_reachable: true,
            profitable_at_offer_price: true,
            is_symbolic: true,
        }];

        let filters =
            build_break_even_trade_filters(&be_list, "Withered Wand", 82, 120.0, &dto, &req);
        let frac = filters
            .get(&format!("fractured_mod_{}", pure_spell_fam.mod_group))
            .expect("fractured_mod filter");
        assert_eq!(frac.expected_affixes.len(), 1);
        assert_eq!(
            frac.expected_affixes[0].family_key,
            pure_spell_fam.family_key
        );
        assert_eq!(frac.expected_affixes[0].slot, AffixSlot::Prefix);
        assert_eq!(frac.expected_affixes[0].min_tier, target_tier.tier);
        assert_eq!(frac.expected_affixes[0].max_tier, target_tier.tier);
        assert_eq!(frac.expected_affixes[0].roll_min, Some(25));
        assert_eq!(frac.expected_affixes[0].roll_max, Some(34));
        assert!(frac.expected_affixes[0].require_fractured);

        let mk_lot =
            |id: &str,
             frac_mods: Vec<String>,
             frac_groups: Vec<Vec<usize>>,
             expl_mods: Vec<String>| poe2_market::TradeListingPreview {
                listing_id: id.to_owned(),
                item_name: id.to_owned(),
                base_type: "Withered Wand".to_owned(),
                rarity: "Rare".to_owned(),
                identified: true,
                ilvl: 82,
                fractured: !frac_mods.is_empty(),
                corrupted: false,
                mirrored: false,
                price: None,
                implicit_mods: Vec::new(),
                fractured_mods: frac_mods,
                desecrated_mods: Vec::new(),
                enchant_mods: Vec::new(),
                rune_mods: Vec::new(),
                crafted_mods: Vec::new(),
                explicit_mods: expl_mods,
                fractured_mod_groups: frac_groups,
                fractured_mod_crafted: Vec::new(),
                desecrated_mod_groups: Vec::new(),
                crafted_mod_groups: Vec::new(),
                explicit_mod_groups: Vec::new(),
                augment_sockets: 0,
                has_socket_bound_augment: false,
                has_usable_augment_socket: false,
                astrid_socketed: false,
                granted_skills: Vec::new(),
                seller_account: None,
            };

        let hybrid_grouped = mk_lot(
            "hybrid-grouped",
            vec![
                "31% increased Spell Damage".to_owned(),
                "+31 to maximum Mana".to_owned(),
            ],
            vec![vec![0], vec![0]],
            Vec::new(),
        );
        let hybrid_newline = mk_lot(
            "hybrid-newline",
            vec!["31% increased Spell Damage\n+31 to maximum Mana".to_owned()],
            Vec::new(),
            Vec::new(),
        );
        let hybrid_ungrouped = mk_lot(
            "hybrid-ungrouped",
            vec![
                "31% increased Spell Damage".to_owned(),
                "+31 to maximum Mana".to_owned(),
            ],
            Vec::new(),
            Vec::new(),
        );
        let wrong_prov_explicit = mk_lot(
            "explicit-not-fractured",
            Vec::new(),
            Vec::new(),
            vec!["31% increased Spell Damage".to_owned()],
        );
        let pure_ok = mk_lot(
            "pure-fractured-31",
            vec!["31% increased Spell Damage".to_owned()],
            vec![vec![0]],
            Vec::new(),
        );

        assert!(
            !listing_matches_expected_affixes(&hybrid_grouped, &frac.expected_affixes, &dto),
            "grouped hybrid 31% Spell Damage / +31 Mana MUST be rejected under pure Spell Damage"
        );
        assert!(
            !listing_matches_expected_affixes(&hybrid_newline, &frac.expected_affixes, &dto),
            "newline hybrid 31% Spell Damage / +31 Mana MUST be rejected under pure Spell Damage"
        );
        assert!(
            !listing_matches_expected_affixes(&hybrid_ungrouped, &frac.expected_affixes, &dto),
            "ungrouped 2-line fractured mod MUST be rejected"
        );
        assert!(
            !listing_matches_expected_affixes(&wrong_prov_explicit, &frac.expected_affixes, &dto),
            "non-fractured pure Spell Damage MUST be rejected when require_fractured=true"
        );
        assert!(
            listing_matches_expected_affixes(&pure_ok, &frac.expected_affixes, &dto),
            "pure 1-mod Fractured 31% Spell Damage MUST be accepted"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn round5_p1_3_and_4_exact_provenance_and_direct_url_suppression_for_starters() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round5_p1_3_4_starters");
        let _ = std::fs::create_dir_all(&tmp);
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let spell_fam = dto
            .families
            .iter()
            .find(|f| {
                f.primary_stat_id == "spell_damage_+%" && f.tiers.iter().all(|t| t.stats.len() == 1)
            })
            .unwrap();
        let cast_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let spell_t1 = spell_fam.tiers.iter().find(|t| t.tier == 1).unwrap();
        let cast_t1 = cast_fam.tiers.iter().find(|t| t.tier == 1).unwrap();
        let spell_roll = spell_t1.stats[0].min;
        let cast_roll = cast_t1.stats[0].min;

        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.ilvl = 82;
        req.required = vec![
            SolveModReqInput {
                mod_group: spell_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_fam.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];

        let mk_be = |offer_id: String| poe2_solver::EntryBreakEven {
            offer_id,
            name_en: "starter".to_owned(),
            name_ru: "заготовка".to_owned(),
            current_offer_price: 0.0,
            one_shot_max_price: Some(2_000.0),
            repeatable_max_price: Some(2_000.0),
            base_reachable: true,
            profitable_at_offer_price: true,
            is_symbolic: true,
        };
        let frac_id = format!("fractured_mod_{}", spell_fam.mod_group);
        let m1_id = format!("magic_1mod_{}", spell_fam.mod_group);
        let m2_id = format!("magic_2mod_{}_{}", spell_fam.mod_group, cast_fam.mod_group);
        let r2_id = format!("rare_2mod_{}_{}", spell_fam.mod_group, cast_fam.mod_group);
        let be_list = vec![
            mk_be("white_base".to_owned()),
            mk_be(frac_id.clone()),
            mk_be(m1_id.clone()),
            mk_be(m2_id.clone()),
            mk_be(r2_id.clone()),
        ];

        let filters =
            build_break_even_trade_filters(&be_list, "Withered Wand", 82, 120.0, &dto, &req);

        // P1-4: ONLY plain white_base has direct_trade_url_supported == true;
        // every affix-filtered starter MUST have direct_trade_url_supported == false.
        assert!(filters["white_base"].direct_trade_url_supported);
        assert_eq!(filters["white_base"].expected_affixes.len(), 0);
        for id in [&frac_id, &m1_id, &m2_id, &r2_id] {
            let f = filters.get(id).unwrap();
            assert!(
                !f.expected_affixes.is_empty(),
                "{id} must carry expected_affixes"
            );
            assert!(
                !f.direct_trade_url_supported,
                "{id} MUST suppress direct_trade_url_supported"
            );
        }

        // P1-3: rare_2mod_* expects Provenance::Normal and is_crafted == false on both affixes.
        let r2 = &filters[&r2_id];
        assert_eq!(r2.expected_affixes.len(), 2);
        for exp in &r2.expected_affixes {
            assert_eq!(exp.expected_provenance, Some(Provenance::Normal));
            assert!(!exp.expected_is_crafted);
        }

        let spell_line = format!("{spell_roll}% increased Spell Damage");
        let cast_line = format!("{cast_roll}% increased Cast Speed");
        let mk_rare =
            |id: &str,
             explicit: Vec<String>,
             desecrated: Vec<String>,
             crafted: Vec<String>,
             fractured: Vec<String>| poe2_market::TradeListingPreview {
                listing_id: id.to_owned(),
                item_name: id.to_owned(),
                base_type: "Withered Wand".to_owned(),
                rarity: "Rare".to_owned(),
                identified: true,
                ilvl: 82,
                fractured: !fractured.is_empty(),
                corrupted: false,
                mirrored: false,
                price: None,
                implicit_mods: Vec::new(),
                fractured_mods: fractured,
                desecrated_mods: desecrated,
                enchant_mods: Vec::new(),
                rune_mods: Vec::new(),
                crafted_mods: crafted,
                explicit_mods: explicit,
                fractured_mod_groups: Vec::new(),
                fractured_mod_crafted: Vec::new(),
                desecrated_mod_groups: Vec::new(),
                crafted_mod_groups: Vec::new(),
                explicit_mod_groups: Vec::new(),
                augment_sockets: 0,
                has_socket_bound_augment: false,
                has_usable_augment_socket: false,
                astrid_socketed: false,
                granted_skills: Vec::new(),
                seller_account: None,
            };

        let natural_ok = mk_rare(
            "natural-2mod-ok",
            vec![spell_line.clone(), cast_line.clone()],
            Vec::new(),
            Vec::new(),
            Vec::new(),
        );
        let one_desecrated = mk_rare(
            "desecrated-1-of-2",
            vec![spell_line.clone()],
            vec![cast_line.clone()],
            Vec::new(),
            Vec::new(),
        );
        let one_crafted = mk_rare(
            "crafted-1-of-2",
            vec![spell_line.clone()],
            Vec::new(),
            vec![cast_line.clone()],
            Vec::new(),
        );
        let one_fractured = mk_rare(
            "fractured-1-of-2",
            vec![cast_line.clone()],
            Vec::new(),
            Vec::new(),
            vec![spell_line.clone()],
        );
        let extra_desecrated = mk_rare(
            "natural-plus-extra-desecrated",
            vec![spell_line, cast_line],
            vec!["+100 to maximum Mana".to_owned()],
            Vec::new(),
            Vec::new(),
        );

        assert!(
            listing_matches_expected_affixes(&natural_ok, &r2.expected_affixes, &dto),
            "natural non-crafted 2-mod Rare MUST be accepted"
        );
        assert!(
            !listing_matches_expected_affixes(&one_desecrated, &r2.expected_affixes, &dto),
            "2-mod Rare where 1 mod is Desecrated MUST be rejected under natural rare_2mod_*"
        );
        assert!(
            !listing_matches_expected_affixes(&one_crafted, &r2.expected_affixes, &dto),
            "2-mod Rare where 1 mod is Crafted/Essence MUST be rejected under natural rare_2mod_*"
        );
        assert!(
            !listing_matches_expected_affixes(&one_fractured, &r2.expected_affixes, &dto),
            "2-mod Rare where 1 mod is Fractured MUST be rejected under natural rare_2mod_*"
        );
        assert!(
            !listing_matches_expected_affixes(&extra_desecrated, &r2.expected_affixes, &dto),
            "Rare with an extra unexpected Desecrated mod MUST be rejected"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn fractured_crafted_spell_damage_sets_is_crafted_and_rejected_by_pure_fractured_break_even() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round6_p1_3_fractured_crafted");
        let _ = std::fs::create_dir_all(&tmp);
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let spell = dto
            .families
            .iter()
            .find(|f| {
                f.primary_stat_id == "spell_damage_+%" && f.tiers.iter().all(|t| t.stats.len() == 1)
            })
            .unwrap();
        let cast = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let spell_t2 = spell.tiers.iter().find(|t| t.tier == 2).unwrap();
        let spell_t2_roll = spell_t2.stats[0].min;

        let mut req: SolveRequest = serde_json::from_str("{}").unwrap();
        req.item_class = Some("Wand".to_owned());
        req.ilvl = 82;
        req.required = vec![
            SolveModReqInput {
                mod_group: spell.mod_group,
                min_tier: 2,
                max_tier: 2,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast.mod_group,
                min_tier: 1,
                max_tier: 2,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];

        let frac_id = format!("fractured_mod_{}", spell.mod_group);
        let be_list = vec![poe2_solver::EntryBreakEven {
            offer_id: frac_id.clone(),
            name_en: "fractured starter".to_owned(),
            name_ru: "расколотая заготовка".to_owned(),
            current_offer_price: 0.0,
            one_shot_max_price: Some(2_000.0),
            repeatable_max_price: Some(2_000.0),
            base_reachable: true,
            profitable_at_offer_price: true,
            is_symbolic: true,
        }];
        let filters =
            build_break_even_trade_filters(&be_list, "Withered Wand", 82, 120.0, &dto, &req);
        let frac_filter = &filters[&frac_id];
        assert_eq!(frac_filter.expected_affixes.len(), 1);
        assert_eq!(
            frac_filter.expected_affixes[0].expected_provenance,
            Some(Provenance::Fractured)
        );
        assert!(!frac_filter.expected_affixes[0].expected_is_crafted);

        let fetch_json = format!(
            r#"{{
                "result": [
                    {{
                        "id": "frac-crafted-spell-t2",
                        "listing": {{"price": {{"type": "~price", "amount": 1.0, "currency": "divine"}}}},
                        "item": {{
                            "name": "Fractured Crafted Spell Wand",
                            "baseType": "Withered Wand",
                            "ilvl": 82,
                            "frameType": 2,
                            "fractured": true,
                            "corrupted": false,
                            "fracturedMods": [
                                {{"description": "{spell_t2_roll}% increased Spell Damage", "flags": {{"crafted": true}}}}
                            ],
                            "explicitMods": []
                        }}
                    }},
                    {{
                        "id": "frac-natural-spell-t2",
                        "listing": {{"price": {{"type": "~price", "amount": 1.0, "currency": "divine"}}}},
                        "item": {{
                            "name": "Fractured Natural Spell Wand",
                            "baseType": "Withered Wand",
                            "ilvl": 82,
                            "frameType": 2,
                            "fractured": true,
                            "corrupted": false,
                            "fracturedMods": [
                                {{"description": "{spell_t2_roll}% increased Spell Damage", "flags": {{"crafted": false}}}}
                            ],
                            "explicitMods": []
                        }}
                    }}
                ]
            }}"#
        );
        let lots = poe2_market::parse_trade2_fetch_response(&fetch_json).unwrap();
        assert_eq!(lots.len(), 2);

        let crafted_affixes = parse_trade_listing_affixes(&lots[0], &dto).unwrap();
        assert_eq!(crafted_affixes.len(), 1);
        assert_eq!(crafted_affixes[0].provenance, Provenance::Fractured);
        assert!(
            crafted_affixes[0].is_crafted,
            "fractured mod with flags.crafted=true MUST parse with is_crafted=true"
        );
        assert!(
            !listing_matches_expected_affixes(&lots[0], &frac_filter.expected_affixes, &dto),
            "fractured crafted mod MUST be rejected under pure non-crafted fractured break-even"
        );

        let natural_affixes = parse_trade_listing_affixes(&lots[1], &dto).unwrap();
        assert_eq!(natural_affixes.len(), 1);
        assert_eq!(natural_affixes[0].provenance, Provenance::Fractured);
        assert!(!natural_affixes[0].is_crafted);
        assert!(
            listing_matches_expected_affixes(&lots[1], &frac_filter.expected_affixes, &dto),
            "natural non-crafted fractured mod MUST be accepted"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn phase1_stacked_action_icons_quiver_lich_and_keep_base_entry_offers() {
        // 1. Quiver MUST enable Lich Omens.
        assert!(item_class_supports_lich_omens("Quiver"));
        assert!(item_class_supports_lich_omens("Wand"));
        assert!(!item_class_supports_lich_omens("BodyArmour"));

        // 2. Every Phase 1 stacked action ID must resolve to its exact ordered icon array.
        let mut icons: HashMap<String, String> = HashMap::new();
        for slug in [
            "omen-of-whittling",
            "omen-of-sinistral-erasure",
            "omen-of-dextral-erasure",
            "omen-of-greater-exaltation",
            "omen-of-sinistral-exaltation",
            "omen-of-dextral-exaltation",
            "omen-of-catalysing-exaltation",
            "omen-of-homogenising-exaltation",
            "omen-of-homogenising-coronation",
            "omen-of-the-sovereign",
            "omen-of-the-liege",
            "omen-of-the-blackblooded",
            "omen-of-sinistral-necromancy",
            "omen-of-dextral-necromancy",
            "flesh-catalyst",
            "neural-catalyst",
            "chaos-orb",
            "greater-chaos-orb",
            "perfect-chaos-orb",
            "exalted-orb",
            "greater-exalted-orb",
            "perfect-exalted-orb",
            "regal-orb",
            "preserved-jawbone",
            "ancient-collarbone",
        ] {
            icons.insert(slug.to_owned(), format!("{slug}.png"));
        }

        let expected: &[(&str, &str, &[&str])] = &[
            (
                "whittling_sinistral_chaos",
                "Wand",
                &[
                    "omen-of-whittling.png",
                    "omen-of-sinistral-erasure.png",
                    "chaos-orb.png",
                ],
            ),
            (
                "whittling_dextral_perfect_chaos",
                "Wand",
                &[
                    "omen-of-whittling.png",
                    "omen-of-dextral-erasure.png",
                    "perfect-chaos-orb.png",
                ],
            ),
            (
                "greater_sinistral_exalt",
                "Wand",
                &[
                    "omen-of-greater-exaltation.png",
                    "omen-of-sinistral-exaltation.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "greater_dextral_perfect_exalt",
                "Wand",
                &[
                    "omen-of-greater-exaltation.png",
                    "omen-of-dextral-exaltation.png",
                    "perfect-exalted-orb.png",
                ],
            ),
            (
                "catalysing_flesh_catalyst_exalt",
                "Ring",
                &[
                    "omen-of-catalysing-exaltation.png",
                    "flesh-catalyst.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "catalysing_sinistral_flesh_catalyst_exalt",
                "Ring",
                &[
                    "omen-of-catalysing-exaltation.png",
                    "omen-of-sinistral-exaltation.png",
                    "flesh-catalyst.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "catalysing_dextral_neural_catalyst_perfect_exalt",
                "Ring",
                &[
                    "omen-of-catalysing-exaltation.png",
                    "omen-of-dextral-exaltation.png",
                    "neural-catalyst.png",
                    "perfect-exalted-orb.png",
                ],
            ),
            (
                "catalysing_greater_exaltation_flesh_catalyst_exalt",
                "Ring",
                &[
                    "omen-of-catalysing-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "flesh-catalyst.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "catalysing_greater_exaltation_sinistral_flesh_catalyst_greater_exalt",
                "Ring",
                &[
                    "omen-of-catalysing-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "omen-of-sinistral-exaltation.png",
                    "flesh-catalyst.png",
                    "greater-exalted-orb.png",
                ],
            ),
            (
                "catalysing_greater_exaltation_dextral_neural_catalyst_perfect_exalt",
                "Ring",
                &[
                    "omen-of-catalysing-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "omen-of-dextral-exaltation.png",
                    "neural-catalyst.png",
                    "perfect-exalted-orb.png",
                ],
            ),
            (
                "catalysing_greater_flesh_catalyst_exalt",
                "Ring",
                &[
                    "omen-of-catalysing-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "flesh-catalyst.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "homogenising_sinistral_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "omen-of-sinistral-exaltation.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "homogenising_dextral_perfect_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "omen-of-dextral-exaltation.png",
                    "perfect-exalted-orb.png",
                ],
            ),
            (
                "homogenising_greater_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "greater-exalted-orb.png",
                ],
            ),
            (
                "homogenising_greater_exaltation_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "homogenising_greater_exaltation_greater_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "greater-exalted-orb.png",
                ],
            ),
            (
                "homogenising_greater_exaltation_perfect_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "perfect-exalted-orb.png",
                ],
            ),
            (
                "homogenising_greater_exaltation_sinistral_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "omen-of-sinistral-exaltation.png",
                    "exalted-orb.png",
                ],
            ),
            (
                "homogenising_greater_exaltation_dextral_greater_exalt",
                "Wand",
                &[
                    "omen-of-homogenising-exaltation.png",
                    "omen-of-greater-exaltation.png",
                    "omen-of-dextral-exaltation.png",
                    "greater-exalted-orb.png",
                ],
            ),
            (
                "sinistral_necromancy_sovereign_preserved_bone",
                "Wand",
                &[
                    "omen-of-sinistral-necromancy.png",
                    "omen-of-the-sovereign.png",
                    "preserved-jawbone.png",
                ],
            ),
        ];

        for &(aid, class_id, want) in expected {
            let got = resolve_action_icons_for_class(aid, class_id, &icons, None);
            let want_vec: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
            assert!(
                !got.is_empty(),
                "action_id `{aid}` must resolve to non-empty icon list"
            );
            assert_eq!(got, want_vec, "icon list mismatch for `{aid}`");
        }

        // 3. `keep_base == true` entry_bases contract on real fallback catalog.
        let catalog = poe2_data::build_fallback_wand_catalog();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let Some(first_base) = dto.bases.first() else {
            panic!("fallback catalog must have a Wand base");
        };
        let Some(first_fam) = dto.families.first() else {
            panic!("fallback catalog must have a Wand family");
        };
        let mut req_scratch: SolveRequest = match serde_json::from_str("{}") {
            Ok(r) => r,
            Err(e) => panic!("default SolveRequest serde failed: {e}"),
        };
        req_scratch.item_class = Some("Wand".to_owned());
        req_scratch.allowed_base_ids = vec![first_base.base_id];
        req_scratch.ilvl = 82;
        req_scratch.required = vec![SolveModReqInput {
            mod_group: first_fam.mod_group,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        req_scratch.keep_base = true;
        req_scratch.auto_base = false;
        req_scratch.auto_ilvl = false;

        let Ok((pool_scratch, _)) = build_solve_inputs_for_base_at_ilvl(
            &req_scratch,
            first_base.base_id,
            Some(82),
            &catalog,
            &weights,
            &prices,
            &dto,
        ) else {
            panic!("build_solve_inputs_for_base_at_ilvl failed for keep_base scratch");
        };
        assert!(pool_scratch.keep_base);
        assert_eq!(
            pool_scratch.entry_bases.len(),
            1,
            "keep_base with current_item=None must emit a SINGLE entry offer"
        );
        assert_eq!(pool_scratch.entry_bases[0].id, "white_base");
        assert!(
            !pool_scratch.entry_bases[0].repeatable,
            "keep_base white_base offer MUST be non-repeatable"
        );

        let mut req_cur = req_scratch;
        req_cur.current_item = Some(CurrentItemInput {
            rarity: Rarity::Magic,
            base_id: Some(first_base.base_id),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        });
        let Ok((pool_cur, _)) = build_solve_inputs_for_base_at_ilvl(
            &req_cur,
            first_base.base_id,
            Some(82),
            &catalog,
            &weights,
            &prices,
            &dto,
        ) else {
            panic!("build_solve_inputs_for_base_at_ilvl failed for keep_base current_item");
        };
        assert!(pool_cur.keep_base);
        assert!(
            pool_cur.entry_bases.is_empty(),
            "keep_base with current_item=Some must emit NO white_base and NO repeatable market offers"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn phase2b_icons_prices_and_beyond_cap_sanctify_targets_wire_cleanly() {
        // 1. All Phase 2 action IDs resolve iteratively to non-empty ordered icon lists.
        let mut icons: HashMap<String, String> = HashMap::new();
        for slug in [
            "omen-of-putrefaction",
            "preserved-jawbone",
            "gnawed-jawbone",
            "omen-of-sanctification",
            "divine-orb",
            "vaal-orb",
            "omen-of-corruption",
            "omen-of-light",
            "orb-of-annulment",
            "blessed-orb",
            "hinekoras-lock",
            "fracturing-orb",
        ] {
            icons.insert(slug.to_owned(), format!("{slug}.png"));
        }

        let cases: &[(&str, &[&str])] = &[
            (
                "putrefaction_desecrate",
                &["omen-of-putrefaction.png", "preserved-jawbone.png"],
            ),
            (
                "sanctify_divine",
                &["omen-of-sanctification.png", "divine-orb.png"],
            ),
            ("vaal_orb", &["vaal-orb.png"]),
            (
                "corruption_vaal_orb",
                &["omen-of-corruption.png", "vaal-orb.png"],
            ),
            (
                "lock_reject_light_annul",
                &["omen-of-light.png", "orb-of-annulment.png"],
            ),
            ("lock_reject_divine", &["divine-orb.png"]),
            ("lock_reject_reset", &["blessed-orb.png"]),
            (
                "lock_joint_sanctify_divine__or__vaal_orb",
                &[
                    "hinekoras-lock.png",
                    "omen-of-sanctification.png",
                    "divine-orb.png",
                ],
            ),
            (
                "lock_joint_fracturing_orb__or__annul",
                &["hinekoras-lock.png", "fracturing-orb.png"],
            ),
            (
                "lock_preview_sanctify_divine",
                &[
                    "hinekoras-lock.png",
                    "omen-of-sanctification.png",
                    "divine-orb.png",
                ],
            ),
            (
                "lock_accept_sanctify_divine",
                &["omen-of-sanctification.png", "divine-orb.png"],
            ),
            (
                "lock_accept_corruption_vaal_orb",
                &["omen-of-corruption.png", "vaal-orb.png"],
            ),
        ];
        for &(aid, want) in cases {
            let got = resolve_action_icons_for_class(aid, "Wand", &icons, None);
            let want_vec: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
            assert!(!got.is_empty(), "Phase 2 action `{aid}` must have icons");
            assert_eq!(got, want_vec, "icon order mismatch for `{aid}`");
        }

        // Verify putrefaction_desecrate falls back to gnawed bone when preserved bone icon is absent.
        let mut icons_gnawed_only = icons;
        icons_gnawed_only.remove("preserved-jawbone");
        assert_eq!(
            resolve_action_icons_for_class(
                "putrefaction_desecrate",
                "Wand",
                &icons_gnawed_only,
                None
            ),
            vec![
                "omen-of-putrefaction.png".to_owned(),
                "gnawed-jawbone.png".to_owned(),
            ]
        );

        // 2. Price mapping for all 4 Phase 2 currencies (live values + scaled fallback).
        let mut live = poe2_market::default_fallback_prices("Standard");
        let insert_live = |mp: &mut MarketPrices, id: &str, name: &str, cat: &str, ex: f64| {
            mp.items.insert(
                id.to_owned(),
                poe2_market::CurrencyPriceEntry {
                    id: id.to_owned(),
                    name: name.to_owned(),
                    category: cat.to_owned(),
                    exalted_value: ex,
                    divine_value: ex / mp.divine_to_exalted,
                    volume: 100.0,
                    primary_unit: None,
                },
            );
        };
        insert_live(
            &mut live,
            "omen-of-putrefaction",
            "Omen of Putrefaction",
            "Omens",
            333.0,
        );
        insert_live(
            &mut live,
            "omen-of-sanctification",
            "Omen of Sanctification",
            "Omens",
            444.0,
        );
        insert_live(
            &mut live,
            "omen-of-corruption",
            "Omen of Corruption",
            "Omens",
            77.0,
        );
        insert_live(&mut live, "vaal-orb", "Vaal Orb", "Currency", 5.5);
        let pt = market_to_price_table_for_class(&live, "Wand");
        assert!((pt.omen_putrefaction - 333.0).abs() < 1e-9);
        assert!((pt.omen_sanctification - 444.0).abs() < 1e-9);
        assert!((pt.omen_corruption - 77.0).abs() < 1e-9);
        assert!((pt.vaal_orb - 5.5).abs() < 1e-9);

        // 3. Beyond-cap `min_roll_value` auto-enables `allow_sanctification`, sets `min_roll_class >= 1`
        //    with `0.0` natural weight on that class, and populates `sanctify_targets` with exact bounds.
        let catalog = poe2_data::build_fallback_wand_catalog();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let Some(base) = dto
            .bases
            .iter()
            .find(|b| !b.tags.iter().any(|t| t.starts_with("no_")))
            .or_else(|| dto.bases.first())
        else {
            panic!("fallback catalog must have a Wand base");
        };
        let Some((fam, t1, stat_max)) = dto.families.iter().find_map(|f| {
            let t = f.tiers.iter().find(|t| t.tier == 1)?;
            let st = t.stats.first()?;
            let hi = st.min.max(st.max);
            (sanctify_max_roll(hi) > hi).then_some((f, t, hi))
        }) else {
            panic!("fallback catalog must contain a T1 mod expandable by Sanctification x1.22");
        };
        let beyond_target = stat_max + 1;
        assert!(beyond_target <= sanctify_max_roll(stat_max));

        let mut req: SolveRequest = match serde_json::from_str("{}") {
            Ok(r) => r,
            Err(e) => panic!("default SolveRequest serde failed: {e}"),
        };
        req.item_class = Some("Wand".to_owned());
        req.allowed_base_ids = vec![base.base_id];
        req.ilvl = 82;
        req.auto_base = false;
        req.auto_ilvl = false;
        req.allow_sanctification = false; // MUST auto-enable because target exceeds tier max!
        req.allow_putrefaction = true;
        req.allow_vaal = true;
        req.required = vec![SolveModReqInput {
            mod_group: fam.mod_group,
            min_tier: t1.tier,
            max_tier: t1.tier,
            min_roll_value: Some(beyond_target),
            allow_essence_equivalents: false,
        }];

        let Ok((pool, _)) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base.base_id,
            Some(82),
            &catalog,
            &weights,
            &prices,
            &dto,
        ) else {
            panic!("beyond-cap Sanctification goal must build cleanly");
        };
        assert!(pool.allow_putrefaction);
        assert!(pool.allow_vaal);
        assert!(
            pool.allow_sanctification,
            "beyond-cap min_roll_value must auto-enable pool.allow_sanctification"
        );
        let goal_req = &pool.goal.required[0];
        assert!(
            goal_req.min_roll_class >= 1,
            "beyond-cap goal must require min_roll_class >= 1"
        );
        let Some(stier) = pool
            .families
            .iter()
            .find(|f| f.mod_group == fam.mod_group)
            .and_then(|f| f.tiers.iter().find(|t| t.tier == t1.tier))
        else {
            panic!("solver tier missing");
        };
        assert_eq!(
            stier
                .roll_class_weights
                .get(usize::from(goal_req.min_roll_class))
                .copied()
                .unwrap_or(-1.0),
            0.0,
            "beyond-cap roll class must have 0.0 natural weight so unsanctified rolls never satisfy GoalSpec early"
        );
        assert!(
            pool.sanctify_targets.iter().any(|st| {
                st.mod_group == fam.mod_group
                    && st.tier == Some(t1.tier)
                    && st.tier_roll_max == stat_max
                    && st.target_min_roll == beyond_target
                    && st.needs_sanctification()
            }),
            "pool.sanctify_targets must contain exact beyond-cap SanctifyTargetSpec"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_2_sanctify_unreachable_roll_forces_divine_and_blocks_lock_blessed() {
        // Synthetic Wand catalog with a rerollable implicit base and a T1 Prefix mod with range `90..=109`.
        // Target `>= 120` requires `min_pre_roll = 98` (`round(97*1.22)=118 < 120`, `round(98*1.22)=120`).
        // A `current_item` with known explicit roll `90` (`round(90*1.22)=110 < 120`) MUST NOT be
        // offered `sanctify_divine` directly (even with Blessed Lock reset!); it must Divine first,
        // or return `GoalUnreachable` when the mod is Fractured (Divine unavailable).
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        catalog.base_items.truncate(1);
        catalog.base_items[0].implicit_mods_en = vec!["(20-30)% increased Spell Damage".to_owned()];
        catalog.mods = vec![ModRecord {
            id: "TestSpellDmgT1".to_owned(),
            name_en: "Test Spell Damage".to_owned(),
            name_ru: Some("Урон от чар".to_owned()),
            domain: DOMAIN_ITEM,
            generation_type: GEN_PREFIX,
            level: 1,
            families: vec!["TestSpellDamage".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "spell_damage_+%".to_owned(),
                min: 90,
                max: 109,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 1000,
            }],
            is_essence_only: false,
            spawn_level_override: 0,
        }];
        catalog.essences.clear();
        catalog.essence_mods.clear();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let mg = dto.families[0].mod_group;
        let base_id = dto.bases[0].base_id;

        let mut req: SolveRequest = match serde_json::from_str("{}") {
            Ok(r) => r,
            Err(e) => panic!("SolveRequest serde failed: {e}"),
        };
        req.item_class = Some("Wand".to_owned());
        req.allowed_base_ids = vec![base_id];
        req.ilvl = 82;
        req.auto_base = false;
        req.auto_ilvl = false;
        req.keep_base = true;
        req.allow_hinekora_lock = true;
        req.allow_sanctification = true;
        req.required = vec![SolveModReqInput {
            mod_group: mg,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: Some(120),
            allow_essence_equivalents: false,
        }];
        req.current_item = Some(CurrentItemInput {
            base_id: Some(base_id),
            ilvl: Some(82),
            rarity: Rarity::Rare,
            corrupted: false,
            mirrored: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
            astrid_socketed: false,
            affixes: vec![CurrentAffixInput {
                mod_group: mg,
                tier: 1,
                roll_class: 0,
                rolled_value: Some(90),
                provenance: Provenance::Normal,
                is_crafted: false,
                slot: None,
                special: AffixSpecial::None,
            }],
        });

        let Ok((pool, cfg)) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base_id,
            Some(82),
            &catalog,
            &weights,
            &prices,
            &dto,
        ) else {
            panic!("roll=90 Sanctification request must build cleanly");
        };
        assert!(pool.has_rerollable_implicit);
        let Ok(built) = poe2_solver::build_wand_craft_graph(&pool, &cfg) else {
            panic!("graph build must succeed");
        };
        let Some(curr_key) = pool.current_item else {
            panic!("expected pool.current_item");
        };
        let Some(cur_sid) = built.lookup_canonical_state(curr_key, &pool.current_item_affixes)
        else {
            panic!("expected current_item canonical state in built graph");
        };
        let start_act = built.graph.state_action_offsets[cur_sid as usize] as usize;
        let end_act = built.graph.state_action_offsets[(cur_sid + 1) as usize] as usize;
        let cur_action_ids: Vec<&str> = (start_act..end_act)
            .filter_map(|i| built.action_id(i))
            .collect();
        assert!(
            !cur_action_ids.contains(&"sanctify_divine"),
            "sanctify_divine MUST NOT be offered on roll=90 (90..=97 cannot reach 120 at x1.22): {cur_action_ids:?}"
        );
        assert!(
            cur_action_ids.contains(&"divine"),
            "divine must be offered on roll=90 so solver can roll into 98..=109 before Sanctification"
        );
        let Ok(sol) = solve_wand_craft_min_cost_info(&pool, &cfg) else {
            panic!("solve must succeed via Divine -> Sanctification");
        };
        assert!(sol.expected_cost.is_finite() && sol.expected_cost > 0.0);

        // When the mod is Fractured (Divine cannot reroll it & Sanctification is immune), it MUST be unreachable!
        if let Some(ref mut cur) = req.current_item {
            cur.affixes[0].provenance = Provenance::Fractured;
        }
        let Ok((pool_frac, cfg_frac)) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base_id,
            Some(82),
            &catalog,
            &weights,
            &prices,
            &dto,
        ) else {
            panic!("fractured roll=90 request must build");
        };
        assert!(
            matches!(
                solve_wand_craft_min_cost_info(&pool_frac, &cfg_frac),
                Err(poe2_solver::SolverError::GoalUnreachable)
            ),
            "fractured roll=90 with target >= 120 must be GoalUnreachable"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_3_sanctify_registers_min_roll_eq_tier_min_exact_probability() {
        // Fixed rolls `4` (4..=4, target >= 5 -> 10/45) and `50` (50..=50, target >= 50 -> 24/45),
        // plus a 3rd mod with NO min_roll bound (keeps tier with prob 1.0).
        // Joint Sanctification hit probability = (10/45) * (24/45) = 16/135 ≈ 11.85185%, NOT GoalUnreachable!
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        catalog.base_items.truncate(1);
        catalog.mods = vec![
            ModRecord {
                id: "TestPlusSkillsT1".to_owned(),
                name_en: "Test Plus Skills".to_owned(),
                name_ru: Some("+ к уровню умений".to_owned()),
                domain: DOMAIN_ITEM,
                generation_type: GEN_PREFIX,
                level: 1,
                families: vec!["TestPlusSkills".to_owned()],
                tags: Vec::new(),
                stats: vec![ModStatBound {
                    stat_id: "all_spell_skill_gem_level_+".to_owned(),
                    min: 4,
                    max: 4,
                }],
                spawn_weights: vec![poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "TestFixed50T1".to_owned(),
                name_en: "Test Fixed 50".to_owned(),
                name_ru: Some("Фикс 50".to_owned()),
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 1,
                families: vec!["TestFixed50".to_owned()],
                tags: Vec::new(),
                stats: vec![ModStatBound {
                    stat_id: "cast_speed_+%".to_owned(),
                    min: 50,
                    max: 50,
                }],
                spawn_weights: vec![poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "TestUnboundedT1".to_owned(),
                name_en: "Test Unbounded".to_owned(),
                name_ru: Some("Без порога".to_owned()),
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 1,
                families: vec!["TestUnbounded".to_owned()],
                tags: Vec::new(),
                stats: vec![ModStatBound {
                    stat_id: "mana_regeneration_rate_+%".to_owned(),
                    min: 10,
                    max: 20,
                }],
                spawn_weights: vec![poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
        ];
        catalog.essences.clear();
        catalog.essence_mods.clear();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let find_mg = |stat_id: &str| -> u16 {
            dto.families
                .iter()
                .find(|f| {
                    f.tiers
                        .iter()
                        .any(|t| t.stats.iter().any(|s| s.stat_id == stat_id))
                })
                .map_or(0, |f| f.mod_group)
        };
        let mg_4 = find_mg("all_spell_skill_gem_level_+");
        let mg_50 = find_mg("cast_speed_+%");
        let mg_unb = find_mg("mana_regeneration_rate_+%");
        assert!(mg_4 > 0 && mg_50 > 0 && mg_unb > 0);

        let mut req: SolveRequest = match serde_json::from_str("{}") {
            Ok(r) => r,
            Err(e) => panic!("SolveRequest serde failed: {e}"),
        };
        req.item_class = Some("Wand".to_owned());
        req.allowed_base_ids = vec![base_id];
        req.ilvl = 82;
        req.auto_base = false;
        req.auto_ilvl = false;
        req.allow_sanctification = false; // auto-enabled by `4 -> >=5`, must STILL register `50 -> >=50`!
        req.required = vec![
            SolveModReqInput {
                mod_group: mg_4,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(5),
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: mg_50,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(50),
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: mg_unb,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];
        req.current_item = Some(CurrentItemInput {
            base_id: Some(base_id),
            ilvl: Some(82),
            rarity: Rarity::Rare,
            corrupted: false,
            mirrored: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
            astrid_socketed: false,
            affixes: vec![
                CurrentAffixInput {
                    mod_group: mg_4,
                    tier: 1,
                    roll_class: 0,
                    rolled_value: Some(4),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    slot: None,
                    special: AffixSpecial::None,
                },
                CurrentAffixInput {
                    mod_group: mg_50,
                    tier: 1,
                    roll_class: 0,
                    rolled_value: Some(50),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    slot: None,
                    special: AffixSpecial::None,
                },
                CurrentAffixInput {
                    mod_group: mg_unb,
                    tier: 1,
                    roll_class: 0,
                    rolled_value: Some(12),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    slot: None,
                    special: AffixSpecial::None,
                },
            ],
        });

        let Ok((pool, cfg)) = build_solve_inputs_for_base_at_ilvl(
            &req,
            base_id,
            Some(82),
            &catalog,
            &weights,
            &prices,
            &dto,
        ) else {
            panic!("fixed-roll 4 & 50 Sanctification request must build cleanly");
        };
        assert!(
            pool.sanctify_targets
                .iter()
                .any(|st| st.mod_group == mg_50 && st.target_min_roll == 50),
            "pool.sanctify_targets must register min_roll_value == tier_min (50 in 50..=50)"
        );
        let Ok(built) = poe2_solver::build_wand_craft_graph(&pool, &cfg) else {
            panic!("graph build must succeed");
        };
        let Some(curr_key) = pool.current_item else {
            panic!("expected pool.current_item");
        };
        let Some(cur_sid) = built.lookup_canonical_state(curr_key, &pool.current_item_affixes)
        else {
            panic!("expected current_item canonical state");
        };
        let start_act = built.graph.state_action_offsets[cur_sid as usize] as usize;
        let end_act = built.graph.state_action_offsets[(cur_sid + 1) as usize] as usize;
        let Some(sanc_idx) =
            (start_act..end_act).find(|&i| built.action_id(i) == Some("sanctify_divine"))
        else {
            panic!("expected sanctify_divine on current_item_state");
        };
        let p_goal = built
            .graph
            .action_outcomes(&built.graph.actions[sanc_idx])
            .iter()
            .find(|o| o.next_state == 2) // GOAL_STATE = 2
            .map_or(0.0, |o| o.weight);
        let expected_p = (10.0 / 45.0) * (24.0 / 45.0);
        assert!(
            (p_goal - expected_p).abs() < 1e-12,
            "expected exact joint Sanctification prob {expected_p:.8} (~11.85%), got {p_goal:.8}"
        );
        let Ok(sol) = solve_wand_craft_min_cost_info(&pool, &cfg) else {
            panic!("Sanctification with min_roll == tier_min must succeed, NOT GoalUnreachable");
        };
        assert!(sol.expected_cost.is_finite() && sol.expected_cost > 0.0);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_1_sanctification_exact_known_roll_singleton_98_vs_109() {
        // Mod A has natural roll range `90..=109`, goal target `>= 120` (needs Sanctification).
        // `current_item` with roll `98` must yield exact `1/45`; roll `109` must yield exact `13/45`
        // (NEVER averaged to `7/45`), while `Divine Orb` re-rolls across `90..=109` in exact proportion.
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        catalog.base_items.truncate(1);
        catalog.mods = vec![ModRecord {
            id: "SpellDamage90To109".to_owned(),
            name_en: "Runic".to_owned(),
            name_ru: None,
            domain: DOMAIN_ITEM,
            generation_type: GEN_PREFIX,
            level: 1,
            families: vec!["SpellDamage".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "spell_damage_+%".to_owned(),
                min: 90,
                max: 109,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 1000,
            }],
            is_essence_only: false,
            spawn_level_override: 0,
        }];
        catalog.essences.clear();
        catalog.essence_mods.clear();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let mg_a = dto.families[0].mod_group;

        let check_roll = |rolled: i32, expected_p: f64| {
            let mut req: SolveRequest = match serde_json::from_str("{}") {
                Ok(r) => r,
                Err(e) => panic!("SolveRequest serde failed: {e}"),
            };
            req.item_class = Some("Wand".to_owned());
            req.allowed_base_ids = vec![base_id];
            req.ilvl = 82;
            req.auto_base = false;
            req.auto_ilvl = false;
            req.allow_sanctification = true;
            req.required = vec![SolveModReqInput {
                mod_group: mg_a,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(120),
                allow_essence_equivalents: false,
            }];
            req.current_item = Some(CurrentItemInput {
                base_id: Some(base_id),
                ilvl: Some(82),
                rarity: Rarity::Rare,
                corrupted: false,
                mirrored: false,
                has_open_augment_socket: false,
                can_add_augment_socket: false,
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
                astrid_socketed: false,
                affixes: vec![CurrentAffixInput {
                    mod_group: mg_a,
                    tier: 1,
                    roll_class: 0,
                    rolled_value: Some(rolled),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    slot: None,
                    special: AffixSpecial::None,
                }],
            });

            let Ok((pool, cfg)) = build_solve_inputs_for_base_at_ilvl(
                &req,
                base_id,
                Some(82),
                &catalog,
                &weights,
                &prices,
                &dto,
            ) else {
                panic!("build_solve_inputs failed for roll {rolled}");
            };
            let Ok(built) = poe2_solver::build_wand_craft_graph(&pool, &cfg) else {
                panic!("graph build failed for roll {rolled}");
            };
            let Some(curr_key) = pool.current_item else {
                panic!("missing pool.current_item");
            };
            let Some(cur_sid) = built.lookup_canonical_state(curr_key, &pool.current_item_affixes)
            else {
                panic!("missing canonical state for roll {rolled}");
            };
            let start_act = built.graph.state_action_offsets[cur_sid as usize] as usize;
            let end_act = built.graph.state_action_offsets[(cur_sid + 1) as usize] as usize;
            let Some(sanc_idx) =
                (start_act..end_act).find(|&i| built.action_id(i) == Some("sanctify_divine"))
            else {
                panic!("expected sanctify_divine action for roll {rolled}");
            };
            let p_goal = built
                .graph
                .action_outcomes(&built.graph.actions[sanc_idx])
                .iter()
                .find(|o| o.next_state == 2)
                .map_or(0.0, |o| o.weight);
            assert!(
                (p_goal - expected_p).abs() < 1e-12,
                "roll {rolled} on [90..=109] targeting >= 120: expected exact {expected_p:.10}, got {p_goal:.10}"
            );
            // Verify Divine Orb roll_class_weights sum to 20 (`90..=109`) with singleton weight 1.0!
            let fam = pool.families.iter().find(|f| f.mod_group == mg_a);
            let Some(tier) = fam.and_then(|f| f.tiers.first()) else {
                panic!("expected tier spec for mod_group {mg_a}");
            };
            let w_sum: f64 = tier.roll_class_weights.iter().sum();
            assert!(
                (w_sum - 20.0).abs() < 1e-12,
                "expected weight sum 20.0, got {w_sum}"
            );
            let cur_rc = usize::from(pool.current_item_affixes[1].roll_class);
            assert!(
                (tier.roll_class_weights[cur_rc] - 1.0).abs() < 1e-12,
                "singleton roll class {cur_rc} for roll {rolled} must have exact Divine weight 1/20, got {}",
                tier.roll_class_weights[cur_rc]
            );
        };

        check_roll(98, 1.0 / 45.0);
        check_roll(109, 13.0 / 45.0);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_2_sanctification_optional_kofn_does_not_override_required_threshold() {
        // Codex's exact case:
        // Mod A (`90..=109`, current roll `100`), Mod B (`10..=20`, tier-only).
        // Goal: `required: [A >= 105]`, `groups: [1-of(A >= 115, B)]`.
        // - With B already present: Sanctification only needs `A >= 105` -> exact `18/45` (NOT `8/45`!).
        // - Without B present: Sanctification needs `A >= 115` -> exact `8/45`!
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        catalog.base_items.truncate(1);
        catalog.mods = vec![
            ModRecord {
                id: "ModA90To109".to_owned(),
                name_en: "Runic".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_PREFIX,
                level: 1,
                families: vec!["SpellDamage".to_owned()],
                tags: Vec::new(),
                stats: vec![ModStatBound {
                    stat_id: "spell_damage_+%".to_owned(),
                    min: 90,
                    max: 109,
                }],
                spawn_weights: vec![poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "ModBCastSpeed".to_owned(),
                name_en: "of Finesse".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 1,
                families: vec!["CastSpeed".to_owned()],
                tags: Vec::new(),
                stats: vec![ModStatBound {
                    stat_id: "cast_speed_+%".to_owned(),
                    min: 10,
                    max: 20,
                }],
                spawn_weights: vec![poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
        ];
        catalog.essences.clear();
        catalog.essence_mods.clear();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let find_mg = |stat_id: &str| -> u16 {
            dto.families
                .iter()
                .find(|f| {
                    f.tiers
                        .iter()
                        .any(|t| t.stats.iter().any(|s| s.stat_id == stat_id))
                })
                .map_or(0, |f| f.mod_group)
        };
        let mg_a = find_mg("spell_damage_+%");
        let mg_b = find_mg("cast_speed_+%");
        assert!(mg_a > 0 && mg_b > 0);

        let eval_case = |include_b: bool, expected_p: f64| {
            let mut req: SolveRequest = match serde_json::from_str("{}") {
                Ok(r) => r,
                Err(e) => panic!("SolveRequest serde failed: {e}"),
            };
            req.item_class = Some("Wand".to_owned());
            req.allowed_base_ids = vec![base_id];
            req.ilvl = 82;
            req.auto_base = false;
            req.auto_ilvl = false;
            req.allow_sanctification = true;
            req.required = vec![SolveModReqInput {
                mod_group: mg_a,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(105),
                allow_essence_equivalents: false,
            }];
            req.groups = vec![SolveGroupReqInput {
                required_count: 1,
                requirements: vec![
                    SolveModReqInput {
                        mod_group: mg_a,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_value: Some(115),
                        allow_essence_equivalents: false,
                    },
                    SolveModReqInput {
                        mod_group: mg_b,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_value: None,
                        allow_essence_equivalents: false,
                    },
                ],
            }];
            let mut affixes = vec![CurrentAffixInput {
                mod_group: mg_a,
                tier: 1,
                roll_class: 0,
                rolled_value: Some(100),
                provenance: Provenance::Normal,
                is_crafted: false,
                slot: None,
                special: AffixSpecial::None,
            }];
            if include_b {
                affixes.push(CurrentAffixInput {
                    mod_group: mg_b,
                    tier: 1,
                    roll_class: 0,
                    rolled_value: Some(15),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    slot: None,
                    special: AffixSpecial::None,
                });
            }
            req.current_item = Some(CurrentItemInput {
                base_id: Some(base_id),
                ilvl: Some(82),
                rarity: Rarity::Rare,
                corrupted: false,
                mirrored: false,
                has_open_augment_socket: false,
                can_add_augment_socket: false,
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
                astrid_socketed: false,
                affixes,
            });

            let Ok((pool, cfg)) = build_solve_inputs_for_base_at_ilvl(
                &req,
                base_id,
                Some(82),
                &catalog,
                &weights,
                &prices,
                &dto,
            ) else {
                panic!("build_solve_inputs failed (include_b={include_b})");
            };
            let Ok(built) = poe2_solver::build_wand_craft_graph(&pool, &cfg) else {
                panic!("graph build failed (include_b={include_b})");
            };
            let Some(curr_key) = pool.current_item else {
                panic!("missing pool.current_item");
            };
            let Some(cur_sid) = built.lookup_canonical_state(curr_key, &pool.current_item_affixes)
            else {
                panic!("missing canonical state (include_b={include_b})");
            };
            let start_act = built.graph.state_action_offsets[cur_sid as usize] as usize;
            let end_act = built.graph.state_action_offsets[(cur_sid + 1) as usize] as usize;
            let Some(sanc_idx) =
                (start_act..end_act).find(|&i| built.action_id(i) == Some("sanctify_divine"))
            else {
                panic!("expected sanctify_divine action (include_b={include_b})");
            };
            let p_goal = built
                .graph
                .action_outcomes(&built.graph.actions[sanc_idx])
                .iter()
                .find(|o| o.next_state == 2)
                .map_or(0.0, |o| o.weight);
            assert!(
                (p_goal - expected_p).abs() < 1e-12,
                "include_b={include_b}: expected exact Sanctification prob {expected_p:.10}, got {p_goal:.10}"
            );
        };

        eval_case(true, 18.0 / 45.0);
        eval_case(false, 8.0 / 45.0);
    }

    #[test]
    fn poe2_1_0_shield_split_aliases_and_legacy_shield_compat() {
        for (raw, expected_id) in [
            ("TowerShield", "TowerShield"),
            ("Tower Shields", "TowerShield"),
            ("Ростовой щит", "TowerShield"),
            ("Ростовые щиты", "TowerShield"),
            ("CrestShield", "CrestShield"),
            ("Crest Shields", "CrestShield"),
            ("Гербовые щиты", "CrestShield"),
            ("Targe", "Targe"),
            ("Targes", "Targe"),
            ("Тарджеты", "Targe"),
            ("Buckler", "Buckler"),
            ("Bucklers", "Buckler"),
            ("Баклеры", "Buckler"),
            // Legacy pre-1.0.0.1 Shield aliases still resolve safely.
            ("Shield", "TowerShield"),
            ("Shields", "TowerShield"),
            ("Щит", "TowerShield"),
            ("Щиты", "TowerShield"),
        ] {
            let spec =
                find_item_class_spec(raw).unwrap_or_else(|| panic!("expected spec for {raw:?}"));
            assert_eq!(spec.id, expected_id, "mismatch for {raw:?}");
            assert_eq!(item_class_max_augment_sockets(spec.id), 1);
            assert!(item_class_supports_astrid(spec.id));
        }
        assert_eq!(item_class_max_augment_sockets("Shield"), 1);

        // Legacy `Item Class: Shields` clipboard text disambiguates to the exact split class via
        // base-type lookup when the 1.0.0.1 catalog is loaded.
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        catalog.base_items.push(poe2_data::BaseItemRecord {
            id: "Metadata/Items/Armours/Shields/FourShieldDex1".to_owned(),
            item_class_id: "Buckler".to_owned(),
            name_en: "Leather Buckler".to_owned(),
            name_ru: Some("Кожаный баклер".to_owned()),
            inherits_from: "Metadata/Items/Armours/Shields/AbstractBuckler".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec![
                "shield".to_owned(),
                "buckler".to_owned(),
                "default".to_owned(),
            ],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        let legacy_clip =
            "Item Class: Shields\nRarity: Normal\nLeather Buckler\n--------\nItem Level: 80";
        let parsed = poe2_core::parse_clipboard_item(legacy_clip).unwrap();
        let detected = detect_clipboard_item_class(&parsed, &catalog).unwrap();
        assert_eq!(detected.id, "Buckler");

        // Pre-1.0.0.1 snapshot containing legacy `item_class_id = "Shield"` bases still surfaces
        // under `TowerShield` fallback.
        let mut old_catalog = poe2_data::build_fallback_wand_catalog();
        old_catalog.base_items.push(poe2_data::BaseItemRecord {
            id: "Metadata/Items/Armours/Shields/FourShieldStr1".to_owned(),
            item_class_id: "Shield".to_owned(),
            name_en: "Splintered Tower Shield".to_owned(),
            name_ru: None,
            inherits_from: "Metadata/Items/Armours/Shields/AbstractShield".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec!["shield".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        assert_eq!(bases_sorted_for_class(&old_catalog, "TowerShield").len(), 1);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn poe2_1_0_tags_essences_sceptres_and_more_spell_clipboard() {
        // 1. Projectile "fire 2 additional projectiles" must NOT receive Fire or Elemental tags.
        let proj_fam = WandModFamilyDto {
            mod_group: 1,
            exclusion_groups: vec![1],
            family_key: "SpellsFire2AdditionalProjectileChance:spell_skills_fire_2_additional_projectiles_final_chance_%".to_owned(),
            label_en: "Chance for Spells to Fire 2 Additional Projectiles".to_owned(),
            label_ru: "Шанс чар выпустить 2 доп. снаряда".to_owned(),
            slot: AffixSlot::Suffix,
            tags: Vec::new(),
            is_desecrated: false,
            can_desecrate: false,
            primary_stat_id: "spell_skills_fire_2_additional_projectiles_final_chance_%".to_owned(),
            compatible_base_ids: Vec::new(),
            tiers: Vec::new(),
        };
        let proj_mask = infer_stat_tag_mask(&proj_fam);
        assert_ne!(proj_mask & (1 << 0), 0, "should still have caster tag");
        assert_eq!(
            proj_mask & ((1 << 2) | (1 << 5)),
            0,
            "projectile verb `fire` must not set Elemental or Fire tags (mask={proj_mask:#x})"
        );

        // 2. Multi-outcome Essence mod filter rejects pure dex_armour evasion on str_int_armour
        //    Crest Shield, while still allowing pure essence-only (`default = 0` only) mods.
        let dex_only_mod = poe2_data::ModRecord {
            id: "LocalIncreasedEvasionRatingPercent1".to_owned(),
            name_en: "Shade's".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 1,
            families: vec!["DefencesPercent".to_owned()],
            tags: Vec::new(),
            stats: Vec::new(),
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "dex_armour".to_owned(),
                    weight: 1,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        };
        let pure_essence_mod = poe2_data::ModRecord {
            id: "EssenceGlobalDefences1".to_owned(),
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            }],
            is_essence_only: true,
            ..dex_only_mod.clone()
        };
        let str_int_tags = vec![
            "str_int_armour".to_owned(),
            "shield".to_owned(),
            "default".to_owned(),
        ];
        assert!(is_essence_mod_banned_on_base(
            &dex_only_mod,
            &str_int_tags,
            true
        ));
        assert!(!is_essence_mod_banned_on_base(
            &dex_only_mod,
            &str_int_tags,
            false
        ));
        assert!(!is_essence_mod_banned_on_base(
            &pure_essence_mod,
            &str_int_tags,
            true
        ));

        // 3. Bases sharing name_en with distinct implicit mods (e.g. 3 Shrine Sceptres) are all kept.
        let mut cat = poe2_data::build_fallback_wand_catalog();
        for (suffix, aura) in [
            ("6a", "Grants Skill: Purity of Fire"),
            ("6b", "Grants Skill: Purity of Ice"),
            ("6c", "Grants Skill: Purity of Lightning"),
        ] {
            cat.base_items.push(poe2_data::BaseItemRecord {
                id: format!("Metadata/Items/Weapons/OneHandWeapons/Sceptres/FourSceptre{suffix}"),
                item_class_id: "Sceptre".to_owned(),
                name_en: "Shrine Sceptre".to_owned(),
                name_ru: Some("Скипетр святилища".to_owned()),
                inherits_from: String::new(),
                drop_level: 45,
                mod_domain: 1,
                tags: vec!["sceptre".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: vec![aura.to_owned()],
                implicit_mods_ru: Vec::new(),
            });
        }
        assert_eq!(bases_sorted_for_class(&cat, "Sceptre").len(), 3);

        // 4. PoE 2 1.0 `more Spell Damage` clipboard matching stays separate from `increased`.
        assert_eq!(
            infer_stat_ids_from_mod_line("55% more Spell Damage"),
            &[
                "wand_mod_all_spell_damage_+%_final",
                "staff_mod_all_spell_damage_+%_final",
                "foci_mod_all_spell_damage_+%_final",
            ]
        );
        assert_eq!(
            infer_stat_ids_from_mod_line("55% больше урона от чар"),
            &[
                "wand_mod_all_spell_damage_+%_final",
                "staff_mod_all_spell_damage_+%_final",
                "foci_mod_all_spell_damage_+%_final",
            ]
        );
        assert_eq!(
            infer_stat_ids_from_mod_line("95% increased Spell Damage"),
            &["spell_damage_+%"]
        );

        // 5. End-to-end `parse_and_match_clipboard` disambiguates Shrine Sceptres by `Grants Skill:`.
        let prices = poe2_market::default_fallback_prices("Standard");
        let clip_ice = "Item Class: Sceptres\nRarity: Normal\nShrine Sceptre\n--------\nItem Level: 75\n--------\nGrants Skill: Level 18 Purity of Ice\n";
        let res_ice =
            parse_and_match_clipboard(clip_ice, &cat, &[], &prices, std::path::Path::new("."))
                .unwrap();
        let clip_light = "Item Class: Sceptres\nRarity: Normal\nShrine Sceptre\n--------\nItem Level: 75\n--------\nGrants Skill: Level 18 Purity of Lightning\n";
        let res_light =
            parse_and_match_clipboard(clip_light, &cat, &[], &prices, std::path::Path::new("."))
                .unwrap();
        assert_ne!(
            res_ice.matched_base_id, res_light.matched_base_id,
            "Purity of Ice vs Purity of Lightning Shrine Sceptres must resolve to distinct base_ids"
        );
        assert_eq!(res_ice.matched_base_id, Some(2));
        assert_eq!(res_light.matched_base_id, Some(3));

        // 6. Hybrid `(more Spell Damage, +maximum Mana)` ambiguity respects `ilvl`:
        //    at ilvl 30 (`MoreSpellDamageAndManaOnWeapon7` needs ilvl 80), 2 separate prefixes are
        //    unambiguous; at ilvl 80, the same pair is flagged ambiguous.
        let mut wand_cat = poe2_data::build_fallback_wand_catalog();
        wand_cat.mods.push(poe2_data::ModRecord {
            id: "MoreSpellDamageOnWeapon2".to_owned(),
            name_en: "Adept's".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 8,
            families: vec!["WeaponCasterDamagePrefix".to_owned()],
            tags: Vec::new(),
            stats: vec![poe2_data::ModStatBound {
                stat_id: "wand_mod_all_spell_damage_+%_final".to_owned(),
                min: 24,
                max: 26,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        wand_cat.mods.push(poe2_data::ModRecord {
            id: "IncreasedMana4".to_owned(),
            name_en: "Sapphire".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 25,
            families: vec!["IncreasedMana".to_owned()],
            tags: Vec::new(),
            stats: vec![poe2_data::ModStatBound {
                stat_id: "base_maximum_mana".to_owned(),
                min: 35,
                max: 54,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        wand_cat.mods.push(poe2_data::ModRecord {
            id: "MoreSpellDamageAndManaOnWeapon7".to_owned(),
            name_en: "Lich's".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 80,
            families: vec!["SpellDamageAndMana".to_owned()],
            tags: Vec::new(),
            stats: vec![
                poe2_data::ModStatBound {
                    stat_id: "wand_mod_all_spell_damage_+%_final".to_owned(),
                    min: 25,
                    max: 28,
                },
                poe2_data::ModStatBound {
                    stat_id: "base_maximum_mana".to_owned(),
                    min: 42,
                    max: 45,
                },
            ],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        let clip_lv30 = "Item Class: Wands\nRarity: Rare\nTest Wand\nAttuned Wand\n--------\nItem Level: 30\n--------\n25% more Spell Damage\n+42 to maximum Mana\n";
        let res_lv30 = parse_and_match_clipboard(
            clip_lv30,
            &wand_cat,
            &[],
            &prices,
            std::path::Path::new("."),
        )
        .unwrap();
        assert!(
            res_lv30.ambiguous_mods.is_empty(),
            "ilvl 30 wand cannot roll ilvl 80 hybrid -> must not be ambiguous, got {:?}",
            res_lv30.ambiguous_mods
        );
        let clip_lv80 = "Item Class: Wands\nRarity: Rare\nTest Wand\nAttuned Wand\n--------\nItem Level: 80\n--------\n25% more Spell Damage\n+42 to maximum Mana\n";
        let res_lv80 = parse_and_match_clipboard(
            clip_lv80,
            &wand_cat,
            &[],
            &prices,
            std::path::Path::new("."),
        )
        .unwrap();
        assert!(
            !res_lv80.ambiguous_mods.is_empty(),
            "ilvl 80 wand matches both 1 hybrid and 2 separate prefixes -> must be ambiguous"
        );
        let hybrid = clip_lv80.replace("25%", "{ Fractured Prefix Modifier }\n25%");
        let result =
            parse_and_match_clipboard(&hybrid, &wand_cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(result.matched_affixes.len(), 1);
        assert_eq!(
            result.matched_affixes[0].mod_id,
            "MoreSpellDamageAndManaOnWeapon7"
        );
        assert_eq!(result.matched_affixes[0].provenance, Provenance::Fractured);
        let distinct = hybrid.replace("+42", "{ Fractured Prefix Modifier }\n+42");
        let result =
            parse_and_match_clipboard(&distinct, &wand_cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(result.starting_item.unwrap().affixes.len(), 2);
        let sanctified = format!("{clip_lv30}--------\nSanctified\n");
        let result =
            parse_and_match_clipboard(&sanctified, &wand_cat, &[], &prices, Path::new("."))
                .unwrap();
        assert!(result.parsed.corrupted && result.starting_item.is_none());
    }

    #[test]
    fn forgemark_prices_and_icons_use_the_selected_material() {
        assert_eq!(
            craft_currency_slug_for_class(CraftCurrency::UpgradingForgemark, "Wand"),
            "sanguar-resin"
        );
        assert_eq!(
            craft_currency_slug_for_class(CraftCurrency::UpgradingForgemark, "Quiver"),
            "sanguar-resin"
        );
        assert_eq!(
            craft_currency_slug_for_class(CraftCurrency::UpgradingForgemark, "Body Armour"),
            "sanguar-thread"
        );
        assert_eq!(
            craft_currency_slug_for_class(CraftCurrency::UpgradingForgemark, "Belt"),
            "sanguar-thread"
        );
        assert_eq!(
            craft_currency_slug_for_class(CraftCurrency::UpgradingForgemark, "Ring"),
            "sanguar-oil"
        );
        assert_eq!(
            craft_currency_slug_for_class(CraftCurrency::UpgradingForgemark, "Amulet"),
            "sanguar-oil"
        );

        let mut prices = poe2_market::default_fallback_prices("Standard");
        let base_table = market_to_price_table_for_class(&prices, "Wand");
        assert!(
            base_table
                .forgemarks
                .iter()
                .all(|&p| p.is_finite() && p > 0.0),
            "unquoted Forgemarks must use conservative positive fallback prices: {:?}",
            base_table.forgemarks
        );

        for (class, slug, cost) in [
            ("Quiver", "sovereign-iron", 2.0),
            ("Belt", "undying-hide", 3.0),
            ("Amulet", "eternal-gold", 4.0),
        ] {
            let mut entry = prices.items["divine"].clone();
            entry.id = slug.to_owned();
            entry.name = slug.to_owned();
            entry.exalted_value = cost;
            prices.items.insert(slug.to_owned(), entry);
            let table = market_to_price_table_for_class(&prices, class);
            assert!(
                (table.forgemarks[2] - cost).abs() < 1e-9,
                "live quote must override fallback for {slug}"
            );
            assert!(
                table.forgemarks[0] > 0.0 && table.forgemarks[1] > 0.0 && table.forgemarks[3] > 0.0,
                "unquoted Forgemark tiers must stay active with positive fallbacks"
            );
            let icons = HashMap::from([(slug.to_owned(), "icon.png".to_owned())]);
            assert_eq!(
                resolve_action_icons_for_class("perfect_forgemark_42", class, &icons, None),
                ["icon.png"]
            );
        }
    }

    #[test]
    fn poe2_1_0_forgemark_wallet_weight_quality_and_crafted_compat() {
        // 1. Legacy ParsedModLine JSON without `is_crafted` deserializes cleanly.
        let legacy: poe2_core::ParsedModLine =
            serde_json::from_str(r#"{"text":"+50 to maximum Mana","kind":"Explicit"}"#).unwrap();
        assert!(!legacy.is_crafted);

        // 2. Tradeable 1.0 Forgemark / Bloodmark currencies are included; Quest copy excluded.
        assert!(is_relevant_crafting_currency(
            "Sovereign Iron",
            "Metadata/Items/Currency/ConquerorsReforgeWeaponHigh"
        ));
        assert!(is_relevant_crafting_currency(
            "Crimson Copper",
            "Metadata/Items/Currency/ConquerorsReforgeWeaponModTier"
        ));
        assert!(!is_relevant_crafting_currency(
            "Crimson Copper",
            "Metadata/Items/Currency/ConquerorsReforgeWeaponLowQuest"
        ));

        // 3. `compute_weight_quality_for_base` counts eligible estimated tiers & modeled Desecration.
        let cat = poe2_data::build_fallback_wand_catalog();
        let weights = poe2_data::default_wand_weight_overlay().entries;
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto =
            build_item_catalog_dto("Wand", &cat, &weights, &prices, std::path::Path::new("."));
        let wq = compute_weight_quality_for_base(&dto, 1, 82, true, &cat, &weights);
        assert!(
            wq.estimated_tiers > 0,
            "fallback wand overlay uses calibrated estimates"
        );
        assert!(
            wq.modeled_desecration,
            "desecration enabled -> modeled_desecration=true"
        );
        let wq_no_desec = compute_weight_quality_for_base(&dto, 1, 82, false, &cat, &weights);
        assert!(!wq_no_desec.modeled_desecration);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn csd_backed_catalog_dto_formats_labels_rolls_and_sign_aware_tiers() {
        const TEST_CSD: &str = r#"
description
	1 energy_shield_recharge_rate_+%
	1
		1|# "{0}% increased Energy Shield Recharge Rate"
	lang "Russian"
	1
		1|# "{0}% повышение скорости перезарядки энергетического щита"

description
	1 essence_abyss_guaranteed_pick
	1
		# "Bears the Mark of the Abyssal Lord"
	lang "Russian"
	1
		# "Носит Метку Владыки Бездны"

description
	1 offering_spells_effect_+%
	1
		1|# "Offering Skills have {0}% increased Buff effect"
	lang "Russian"
	1
		1|# "{0}% усиление эффекта Подношений"

description
	1 charm_charges_used_+%
	2
		1|# "{0}% increased Charm Charges used"
		#|-1 "{0}% reduced Charm Charges used" negate 1
	lang "Russian"
	2
		1|# "{0}% увеличение количества используемых зарядов оберегов"
		#|-1 "{0}% снижение количества используемых зарядов оберегов" negate 1

description
	1 local_life_leech_from_physical_damage_permyriad
	1
		1|# "Leeches {0}% of Physical Damage as Life" divide_by_one_hundred 1
	lang "Russian"
	1
		1|# "Похищает {0}% физического урона в виде здоровья" divide_by_one_hundred 1

description
	2 local_minimum_added_lightning_damage local_maximum_added_lightning_damage
	1
		# # "Adds {0} to {1} Lightning damage to Attacks"
	lang "Russian"
	1
		# # "Добавляет от {0} до {1} урона молнией к атакам"

description
	2 local_physical_damage_+% local_weapon_no_physical_damage
	1
		1|# 0 "{0}% increased Physical Damage"
	lang "Russian"
	1
		1|# 0 "{0}% увеличение физического урона"
"#;

        let mut cat = build_fallback_wand_catalog();
        cat.mods.clear();
        let wand_spawn = vec![
            poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 1000,
            },
            poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            },
        ];
        let mk_mod = |id: &str,
                      name_en: &str,
                      name_ru: &str,
                      domain: i32,
                      gen_type: i32,
                      level: i32,
                      fam: &str,
                      stats: Vec<ModStatBound>| {
            ModRecord {
                id: id.to_owned(),
                name_en: name_en.to_owned(),
                name_ru: Some(name_ru.to_owned()),
                domain,
                generation_type: gen_type,
                level,
                spawn_level_override: 0,
                families: vec![fam.to_owned()],
                tags: Vec::new(),
                stats,
                spawn_weights: wand_spawn.clone(),
                is_essence_only: false,
            }
        };

        cat.mods.push(mk_mod(
            "EsRechargeRate1",
            "of Infusion",
            "пропитки",
            1,
            2,
            30,
            "EsRecharge",
            vec![ModStatBound {
                stat_id: "energy_shield_recharge_rate_+%".to_owned(),
                min: 20,
                max: 25,
            }],
        ));
        cat.mods.push(mk_mod(
            "EssenceAbyssSuffix",
            "of the Abyss",
            "Бездны",
            1,
            2,
            1,
            "EssenceAbyss",
            vec![ModStatBound {
                stat_id: "essence_abyss_guaranteed_pick".to_owned(),
                min: 1,
                max: 1,
            }],
        ));
        cat.mods.push(mk_mod(
            "OfferingEffect1",
            "Amanamu's",
            "Аманаму",
            28,
            2,
            60,
            "OfferingEffect",
            vec![ModStatBound {
                stat_id: "offering_spells_effect_+%".to_owned(),
                min: 20,
                max: 30,
            }],
        ));
        // Negative-stat series: T1 (-25..-23) must sort BEFORE weaker tier (-8..-5).
        cat.mods.push(mk_mod(
            "BeltReducedCharmChargesUsed1",
            "of Frugality",
            "бережливости",
            1,
            2,
            10,
            "CharmChargesUsed",
            vec![ModStatBound {
                stat_id: "charm_charges_used_+%".to_owned(),
                min: -8,
                max: -5,
            }],
        ));
        cat.mods.push(mk_mod(
            "BeltReducedCharmChargesUsed6",
            "of Thrift",
            "экономии",
            1,
            2,
            75,
            "CharmChargesUsed",
            vec![ModStatBound {
                stat_id: "charm_charges_used_+%".to_owned(),
                min: -25,
                max: -23,
            }],
        ));
        cat.mods.push(mk_mod(
            "LifeLeech2",
            "of the Lamprey",
            "миноги",
            1,
            2,
            40,
            "LifeLeech",
            vec![ModStatBound {
                stat_id: "local_life_leech_from_physical_damage_permyriad".to_owned(),
                min: 600,
                max: 690,
            }],
        ));
        // AddedLightningDamage: lower tier (1..1, 4..6) vs higher tier (1..2, 33..40) at same level.
        cat.mods.push(mk_mod(
            "AddedLightningDamage1",
            "Humming",
            "гудящий",
            1,
            1,
            50,
            "AddedLightning",
            vec![
                ModStatBound {
                    stat_id: "local_minimum_added_lightning_damage".to_owned(),
                    min: 1,
                    max: 1,
                },
                ModStatBound {
                    stat_id: "local_maximum_added_lightning_damage".to_owned(),
                    min: 4,
                    max: 6,
                },
            ],
        ));
        cat.mods.push(mk_mod(
            "AddedLightningDamage5",
            "Crackling",
            "трескучий",
            1,
            1,
            50,
            "AddedLightning",
            vec![
                ModStatBound {
                    stat_id: "local_minimum_added_lightning_damage".to_owned(),
                    min: 1,
                    max: 2,
                },
                ModStatBound {
                    stat_id: "local_maximum_added_lightning_damage".to_owned(),
                    min: 33,
                    max: 40,
                },
            ],
        ));
        cat.mods.push(mk_mod(
            "LocalIncreasedPhysicalDamagePercent1",
            "Heavy",
            "тяжёлый",
            1,
            1,
            1,
            "LocalPhysicalDamagePercent",
            vec![ModStatBound {
                stat_id: "local_physical_damage_+%".to_owned(),
                min: 40,
                max: 49,
            }],
        ));
        // Multi-stat mod whose first stat is curated: must NOT silently drop the 2nd stat!
        cat.mods.push(mk_mod(
            "HybridPhysAndEsRecharge1",
            "Hybrid",
            "пропитки",
            1,
            1,
            30,
            "HybridPhysEs",
            vec![
                ModStatBound {
                    stat_id: "local_physical_damage_+%".to_owned(),
                    min: 50,
                    max: 60,
                },
                ModStatBound {
                    stat_id: "energy_shield_recharge_rate_+%".to_owned(),
                    min: 10,
                    max: 15,
                },
            ],
        ));
        // Same-slot collision test: Desecrated duplicate of LocalIncreasedPhysicalDamagePercent1.
        cat.mods.push(mk_mod(
            "DesecratedPhysicalDamagePercent1",
            "Amanamu's",
            "Аманаму",
            28,
            1,
            60,
            "DesecratedPhys",
            vec![ModStatBound {
                stat_id: "local_physical_damage_+%".to_owned(),
                min: 60,
                max: 79,
            }],
        ));

        cat.mod_descriptions = poe2_data::StatDescriptionCatalog::parse_and_build_for_mods(
            TEST_CSD.as_bytes(),
            &cat.mods,
        );

        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &cat, &[], &prices, Path::new("."));

        // No family label or primary_stat_label may leak raw GGG flavor titles.
        for fam in &dto.families {
            assert!(
                fam.label_ru != "Бездны"
                    && fam.label_en != "of the Abyss"
                    && !fam.label_ru.contains("Аманаму")
                    && !fam.label_ru.contains("пропитки")
                    && !fam.label_en.contains("Amanamu")
                    && !fam.label_en.contains("of Infusion"),
                "family `{}` leaked flavor title: ru=`{}`, en=`{}`",
                fam.family_key,
                fam.label_ru,
                fam.label_en
            );
            for t in &fam.tiers {
                assert!(
                    t.primary_stat_label_ru != "Бездны"
                        && t.stat_text_ru != "Бездны"
                        && !t.primary_stat_label_ru.contains("Аманаму")
                        && !t.primary_stat_label_ru.contains("пропитки")
                        && !t.stat_text_ru.contains("Аманаму")
                        && !t.stat_text_ru.contains("пропитки"),
                    "tier `{}` leaked flavor title: primary=`{}`, text=`{}`",
                    t.mod_id,
                    t.primary_stat_label_ru,
                    t.stat_text_ru
                );
                assert!(
                    !t.roll_summary.contains("--") && !t.roll_summary.contains("–-"),
                    "tier `{}` has malformed roll_summary `{}`",
                    t.mod_id,
                    t.roll_summary
                );
            }
        }

        let find_tier = |mod_id: &str| {
            dto.families
                .iter()
                .find_map(|f| f.tiers.iter().find(|t| t.mod_id == mod_id).map(|t| (f, t)))
                .unwrap_or_else(|| panic!("missing tier {mod_id}"))
        };

        // 1. energy_shield_recharge_rate_+%
        let (es_fam, es_t) = find_tier("EsRechargeRate1");
        assert_eq!(
            es_fam.label_ru,
            "#% повышение скорости перезарядки энергетического щита"
        );
        assert_eq!(es_t.roll_summary, "20–25%");
        assert_eq!(
            es_t.stat_text_ru,
            "20–25% повышение скорости перезарядки энергетического щита"
        );
        assert_eq!(es_t.name_ru, "пропитки"); // raw flavor preserved on tier for search/tooltip

        // 2. EssenceAbyssSuffix
        let (ab_fam, ab_t) = find_tier("EssenceAbyssSuffix");
        assert_eq!(ab_fam.label_ru, "Носит Метку Владыки Бездны");
        assert_eq!(ab_fam.label_en, "Bears the Mark of the Abyssal Lord");
        assert_eq!(ab_t.roll_summary, "");
        assert!(ab_t.stats_display.first().is_some_and(|s| s.is_flag));

        // 3. offering_spells_effect_+%
        let (off_fam, off_t) = find_tier("OfferingEffect1");
        assert_eq!(off_fam.label_ru, "#% усиление эффекта Подношений");
        assert_eq!(
            off_t.stat_text_en,
            "Offering Skills have 20–30% increased Buff effect"
        );
        assert_eq!(off_t.roll_summary, "20–30%");

        // 4. BeltReducedCharmChargesUsed6 sorts as T1 ahead of BeltReducedCharmChargesUsed1.
        let (charm_fam, charm_t1) = find_tier("BeltReducedCharmChargesUsed6");
        assert_eq!(charm_t1.tier, 1);
        assert_eq!(charm_fam.tiers[1].mod_id, "BeltReducedCharmChargesUsed1");
        assert_eq!(charm_t1.roll_summary, "23–25%");
        assert_eq!(
            charm_t1.stat_text_ru,
            "23–25% снижение количества используемых зарядов оберегов"
        );
        assert!(charm_t1.stats_display.first().is_some_and(|s| s.negated));

        // 5. LifeLeech2: curated label + `.csd` permyriad roll_summary (6–6.9%, no raw 600).
        let (leech_fam, leech_t) = find_tier("LifeLeech2");
        assert_eq!(leech_fam.label_ru, "Похищение здоровья от физ. урона");
        assert_eq!(leech_t.roll_summary, "6–6.9%");
        assert!(!leech_t.stat_text_ru.contains("600"));

        // 6. AddedLightningDamage5 sorts as T1 ahead of AddedLightningDamage1.
        let (light_fam, light_t1) = find_tier("AddedLightningDamage5");
        assert_eq!(light_t1.tier, 1);
        assert_eq!(light_fam.tiers[1].mod_id, "AddedLightningDamage1");
        assert_eq!(light_t1.roll_summary, "1–2 → 33–40");
        assert_eq!(
            light_t1.stat_text_ru,
            "Добавляет от 1–2 до 33–40 урона молнией к атакам"
        );

        // 7. LocalIncreasedPhysicalDamagePercent1 keeps curated label + `.csd` stat_text/display.
        let (phys_fam, phys_t) = find_tier("LocalIncreasedPhysicalDamagePercent1");
        assert_eq!(phys_fam.label_ru, "Увеличение физического урона");
        assert_eq!(phys_t.stat_text_en, "40–49% increased Physical Damage");
        assert_eq!(phys_t.stat_text_ru, "40–49% увеличение физического урона");
        assert_eq!(phys_t.roll_summary, "40–49%");
        assert_eq!(phys_t.stats_display.len(), 1);

        // 8. Hybrid Phys + ES Recharge does NOT drop the 2nd stat.
        let (hyb_fam, _) = find_tier("HybridPhysAndEsRecharge1");
        assert!(
            hyb_fam.label_ru.contains("энергетического щита")
                && hyb_fam.label_en.contains("Energy Shield Recharge Rate"),
            "hybrid label dropped 2nd stat: en=`{}`, ru=`{}`",
            hyb_fam.label_en,
            hyb_fam.label_ru
        );

        // 9. Same-slot collision between Natural and Desecrated Phys% is disambiguated.
        let (desec_phys_fam, _) = find_tier("DesecratedPhysicalDamagePercent1");
        assert_ne!(phys_fam.label_ru, desec_phys_fam.label_ru);
        assert_ne!(phys_fam.label_en, desec_phys_fam.label_en);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn legacy_empty_mod_descriptions_uses_humanized_fallback_and_clean_rolls() {
        let mut cat = build_fallback_wand_catalog();
        cat.mods.clear();
        cat.mod_descriptions.clear();
        let wand_spawn = vec![poe2_data::SpawnWeightRule {
            tag_id: "wand".to_owned(),
            weight: 1000,
        }];
        cat.mods.push(ModRecord {
            id: "LegacyNegativeMod".to_owned(),
            name_en: "Amanamu's".to_owned(),
            name_ru: Some("Аманаму".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 50,
            spawn_level_override: 0,
            families: vec!["LegacyNeg".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "base_self_ignite_duration_-%".to_owned(),
                min: -20,
                max: -10,
            }],
            spawn_weights: wand_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "LegacyPermyriadMod".to_owned(),
            name_en: "of Leech".to_owned(),
            name_ru: Some("пропитки".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 40,
            spawn_level_override: 0,
            families: vec!["LegacyLeech".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "custom_leech_permyriad".to_owned(),
                min: 500,
                max: 690,
            }],
            spawn_weights: wand_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "LegacyFlagMod".to_owned(),
            name_en: "of the Abyss".to_owned(),
            name_ru: Some("Бездны".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 1,
            spawn_level_override: 0,
            families: vec!["LegacyFlag".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "local_some_passive_hash".to_owned(),
                min: 12345,
                max: 12345,
            }],
            spawn_weights: wand_spawn,
            is_essence_only: false,
        });

        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &cat, &[], &prices, Path::new("."));

        let neg_fam = dto
            .families
            .iter()
            .find(|f| f.tiers.iter().any(|t| t.mod_id == "LegacyNegativeMod"))
            .unwrap();
        assert_eq!(neg_fam.label_en, "Self Ignite Duration (%)");
        assert_eq!(neg_fam.label_ru, "Self Ignite Duration (%)");
        assert_eq!(neg_fam.tiers[0].roll_summary, "-20…-10%");
        assert!(!neg_fam.tiers[0].stat_text_ru.contains("Аманаму"));

        let perm_fam = dto
            .families
            .iter()
            .find(|f| f.tiers.iter().any(|t| t.mod_id == "LegacyPermyriadMod"))
            .unwrap();
        assert_eq!(perm_fam.tiers[0].roll_summary, "5–6.9%");
        assert!(!perm_fam.label_ru.contains("пропитки"));

        let flag_fam = dto
            .families
            .iter()
            .find(|f| f.tiers.iter().any(|t| t.mod_id == "LegacyFlagMod"))
            .unwrap();
        assert_eq!(flag_fam.tiers[0].roll_summary, "");
        assert!(!flag_fam.label_ru.contains("Бездны"));

        // Direct fallback roll_summary edge cases: no `+-`, no `–-`, min+max arrow, 0..0 empty.
        assert_eq!(
            format_roll_summary(&[ModStatBound {
                stat_id: "some_negative_stat_+".to_owned(),
                min: -15,
                max: -10,
            }]),
            "-15…-10"
        );
        assert_eq!(
            format_roll_summary(&[
                ModStatBound {
                    stat_id: "local_minimum_added_lightning_damage".to_owned(),
                    min: 1,
                    max: 2,
                },
                ModStatBound {
                    stat_id: "local_maximum_added_lightning_damage".to_owned(),
                    min: 33,
                    max: 40,
                },
            ]),
            "1–2 → 33–40"
        );
        assert_eq!(
            format_roll_summary(&[ModStatBound {
                stat_id: "some_boolean_stat".to_owned(),
                min: 0,
                max: 0,
            }]),
            ""
        );
    }

    #[test]
    fn clipboard_blocks_start_when_base_or_ilvl_missing() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");

        // 1. Unknown base (`base_id = None`), valid ilvl -> blocked with base warning.
        let unknown_base_clip = "\
Item Class: Wands
Rarity: Rare
Mystery Name
Unrecognized Future Wand Base
--------
Item Level: 82
";
        let res_no_base =
            parse_and_match_clipboard(unknown_base_clip, &catalog, &[], &prices, Path::new("."))
                .unwrap();
        assert!(res_no_base.matched_base_id.is_none());
        assert!(!res_no_base.can_use_as_start);
        assert!(res_no_base.starting_item.is_none());
        assert!(
            res_no_base
                .block_reason
                .as_deref()
                .is_some_and(|r| r.contains("База")),
            "expected base blocker, got {:?}",
            res_no_base.block_reason
        );

        // 2. Valid base, missing ilvl (`ilvl = None`) -> blocked with ilvl warning.
        let missing_ilvl_clip = "\
Item Class: Wands
Rarity: Rare
Mystery Name
Withered Wand
";
        let res_no_ilvl =
            parse_and_match_clipboard(missing_ilvl_clip, &catalog, &[], &prices, Path::new("."))
                .unwrap();
        assert!(res_no_ilvl.matched_base_id.is_some());
        assert!(res_no_ilvl.parsed.item_level.is_none());
        assert!(!res_no_ilvl.can_use_as_start);
        assert!(res_no_ilvl.starting_item.is_none());
        assert!(
            res_no_ilvl
                .block_reason
                .as_deref()
                .is_some_and(|r| r.contains("ilvl") || r.contains("уровень")),
            "expected ilvl blocker, got {:?}",
            res_no_ilvl.block_reason
        );

        // 3. Both missing -> blocked with combined warning.
        let missing_both_clip = "\
Item Class: Wands
Rarity: Rare
Mystery Name
Unrecognized Future Wand Base
";
        let res_both =
            parse_and_match_clipboard(missing_both_clip, &catalog, &[], &prices, Path::new("."))
                .unwrap();
        assert!(!res_both.can_use_as_start);
        assert!(res_both.starting_item.is_none());
        assert!(
            res_both
                .block_reason
                .as_deref()
                .is_some_and(|r| r.contains("База") && r.contains("ilvl")),
            "expected combined base+ilvl blocker, got {:?}",
            res_both.block_reason
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn clipboard_two_stone_ring_disambiguates_rolled_implicit_and_blocks_ambiguous() {
        let mut cat = build_fallback_wand_catalog();
        cat.item_classes.push(poe2_data::ItemClassRecord {
            id: "Ring".to_owned(),
            name_en: "Rings".to_owned(),
            name_ru: Some("Кольца".to_owned()),
        });
        let mk_ring = |id: &str, imp_en: &str, imp_ru: &str| BaseItemRecord {
            id: id.to_owned(),
            item_class_id: "Ring".to_owned(),
            name_en: "Two-Stone Ring".to_owned(),
            name_ru: Some("Кольцо с двумя камнями".to_owned()),
            inherits_from: "Metadata/Items/Rings/AbstractRing".to_owned(),
            drop_level: 20,
            mod_domain: 1,
            tags: vec!["ring".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: vec![imp_en.to_owned()],
            implicit_mods_ru: vec![imp_ru.to_owned()],
        };
        cat.base_items.push(mk_ring(
            "Metadata/Items/Rings/FourRing13a",
            "+12–16% to Fire and Cold Resistances",
            "+12–16% к сопротивлению огню и холоду",
        ));
        cat.base_items.push(mk_ring(
            "Metadata/Items/Rings/FourRing13b",
            "+12–16% to Fire and Lightning Resistances",
            "+12–16% к сопротивлению огню и молнии",
        ));
        cat.base_items.push(mk_ring(
            "Metadata/Items/Rings/FourRing13c",
            "+12–16% to Cold and Lightning Resistances",
            "+12–16% к сопротивлению холоду и молнии",
        ));
        let prices = default_fallback_prices("Standard");
        let ring_dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        let cold_light_id = ring_dto
            .bases
            .iter()
            .find(|b| b.id == "Metadata/Items/Rings/FourRing13c")
            .unwrap()
            .base_id;
        let fire_cold_id = ring_dto
            .bases
            .iter()
            .find(|b| b.id == "Metadata/Items/Rings/FourRing13a")
            .unwrap()
            .base_id;
        assert_ne!(cold_light_id, fire_cold_id);

        // 1. Rolled EN implicit `+14%` inside `12–16%` selects exact Cold+Lightning base.
        let clip_en = "\
Item Class: Rings
Rarity: Rare
Storm Band
Two-Stone Ring
--------
Item Level: 82
--------
+14% to Cold and Lightning Resistances (implicit)
";
        let res_en =
            parse_and_match_clipboard(clip_en, &cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(res_en.matched_base_id, Some(cold_light_id));
        assert_eq!(
            res_en.matched_base_key.as_deref(),
            Some("Metadata/Items/Rings/FourRing13c")
        );
        assert!(res_en.can_use_as_start, "block={:?}", res_en.block_reason);

        // 2. Rolled RU implicit `+15%` inside `12–16%` selects exact Cold+Lightning base.
        let clip_ru = "\
Класс предмета: Кольца
Редкость: Редкий
Перстень бури
Кольцо с двумя камнями
--------
Уровень предмета: 82
--------
+15% к сопротивлению холоду и молнии (собственный)
";
        let res_ru =
            parse_and_match_clipboard(clip_ru, &cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(res_ru.matched_base_id, Some(cold_light_id));
        assert_eq!(
            res_ru.matched_base_key.as_deref(),
            Some("Metadata/Items/Rings/FourRing13c")
        );
        assert!(res_ru.can_use_as_start, "block={:?}", res_ru.block_reason);

        // 3. Ambiguous Two-Stone Ring without matching implicit MUST NOT pick candidate #1!
        let clip_ambig = "\
Item Class: Rings
Rarity: Rare
Mystery Band
Two-Stone Ring
--------
Item Level: 82
";
        let res_ambig =
            parse_and_match_clipboard(clip_ambig, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            res_ambig.matched_base_id.is_none(),
            "ambiguous Two-Stone Ring must not silently resolve to {:?}",
            res_ambig.matched_base_id
        );
        assert!(
            res_ambig.matched_base_key.is_none(),
            "ambiguous Two-Stone Ring must expose matched_base_key=None, got {:?}",
            res_ambig.matched_base_key
        );
        assert!(!res_ambig.can_use_as_start);
        assert!(res_ambig.starting_item.is_none());
        assert!(
            res_ambig
                .block_reason
                .as_deref()
                .is_some_and(|r| r.contains("несколько вариантов базы")),
            "expected ambiguous base RU blocker, got {:?}",
            res_ambig.block_reason
        );

        // 4. Legacy pre-`.csd` implicit format (`12–16 cold and lightning damage resistance%`) also resolves.
        let mut legacy_cat = cat.clone();
        for b in &mut legacy_cat.base_items {
            match b.id.as_str() {
                "Metadata/Items/Rings/FourRing13a" => {
                    b.implicit_mods_en = vec!["12–16 fire and cold damage resistance%".to_owned()];
                    b.implicit_mods_ru = b.implicit_mods_en.clone();
                }
                "Metadata/Items/Rings/FourRing13b" => {
                    b.implicit_mods_en =
                        vec!["12–16 fire and lightning damage resistance%".to_owned()];
                    b.implicit_mods_ru = b.implicit_mods_en.clone();
                }
                "Metadata/Items/Rings/FourRing13c" => {
                    b.implicit_mods_en =
                        vec!["12–16 cold and lightning damage resistance%".to_owned()];
                    b.implicit_mods_ru = b.implicit_mods_en.clone();
                }
                _ => {}
            }
        }
        let res_legacy =
            parse_and_match_clipboard(clip_en, &legacy_cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(res_legacy.matched_base_id, Some(cold_light_id));
        assert!(res_legacy.can_use_as_start);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn clipboard_matches_csd_permyriad_minmax_and_negated_affixes() {
        let mut cat = build_fallback_wand_catalog();
        cat.item_classes.push(poe2_data::ItemClassRecord {
            id: "Ring".to_owned(),
            name_en: "Rings".to_owned(),
            name_ru: Some("Кольца".to_owned()),
        });
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Rings/Ring1".to_owned(),
            item_class_id: "Ring".to_owned(),
            name_en: "Iron Ring".to_owned(),
            name_ru: Some("Железное кольцо".to_owned()),
            inherits_from: "Metadata/Items/Rings/AbstractRing".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec!["ring".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });

        let ring_spawn = vec![poe2_data::SpawnWeightRule {
            tag_id: "ring".to_owned(),
            weight: 1000,
        }];
        cat.mods.push(ModRecord {
            id: "LifeLeechRing2".to_owned(),
            name_en: "of the Lamprey".to_owned(),
            name_ru: Some("миноги".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 50,
            spawn_level_override: 0,
            families: vec!["LifeLeech".to_owned()],
            tags: vec!["life".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "base_life_leech_from_physical_attack_damage_permyriad".to_owned(),
                min: 600,
                max: 690,
            }],
            spawn_weights: ring_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "AddedLightningRing4".to_owned(),
            name_en: "Crackling".to_owned(),
            name_ru: Some("Трескучий".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 44,
            spawn_level_override: 0,
            families: vec!["AddedLightningDamage".to_owned()],
            tags: vec!["elemental".to_owned(), "lightning".to_owned()],
            stats: vec![
                ModStatBound {
                    stat_id: "attack_minimum_added_lightning_damage".to_owned(),
                    min: 1,
                    max: 2,
                },
                ModStatBound {
                    stat_id: "attack_maximum_added_lightning_damage".to_owned(),
                    min: 28,
                    max: 35,
                },
            ],
            spawn_weights: ring_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "AddedLightningRing5".to_owned(),
            name_en: "Arcing".to_owned(),
            name_ru: Some("Дуговой".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 60,
            spawn_level_override: 0,
            families: vec!["AddedLightningDamage".to_owned()],
            tags: vec!["elemental".to_owned(), "lightning".to_owned()],
            stats: vec![
                ModStatBound {
                    stat_id: "attack_minimum_added_lightning_damage".to_owned(),
                    min: 1,
                    max: 2,
                },
                ModStatBound {
                    stat_id: "attack_maximum_added_lightning_damage".to_owned(),
                    min: 36,
                    max: 45,
                },
            ],
            spawn_weights: ring_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "ReducedCharmChargesUsed6".to_owned(),
            name_en: "of Conservation".to_owned(),
            name_ru: Some("бережливости".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 81,
            spawn_level_override: 0,
            families: vec!["BeltCharmChargesUsed".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "charm_charges_used_+%".to_owned(),
                min: -25,
                max: -23,
            }],
            spawn_weights: ring_spawn,
            is_essence_only: false,
        });

        let csd = r#"
description
	1 base_life_leech_from_physical_attack_damage_permyriad
	1
		1|# "[LifeLeech|Leech] {0}% of [Physical] [Attack] Damage as Life" divide_by_one_hundred 1
	lang "Russian"
	1
		1|# "{0}% [Physical|физического] урона от [Attack|атак] [LifeLeech|похищается] в виде здоровья" divide_by_one_hundred 1

description
	2 attack_minimum_added_lightning_damage attack_maximum_added_lightning_damage
	1
		# # "Adds {0} to {1} [Lightning] damage to [Attack|Attacks]"
	lang "Russian"
	1
		# # "Добавляет от {0} до {1} урона молнией к [Attack|атакам]"

description
	1 charm_charges_used_+%
	2
		1|# "{0}% increased [Charm] Charges used"
		#|-1 "{0}% reduced [Charm] Charges used" negate 1 canonical_line
	lang "Russian"
	2
		1|# "{0}% увеличение количества используемых зарядов [Charm|оберегов]"
		#|-1 "{0}% снижение количества используемых зарядов [Charm|оберегов]" negate 1 canonical_line
"#;
        cat.mod_descriptions =
            poe2_data::StatDescriptionCatalog::parse_and_build_for_mods(csd.as_bytes(), &cat.mods);

        let prices = default_fallback_prices("Standard");
        let clip = "\
Item Class: Rings
Rarity: Rare
Tempest Loop
Iron Ring
--------
Item Level: 82
--------
Leech 6.5% of Physical Attack Damage as Life
Adds 1 to 30 Lightning damage to Attacks
24% reduced Charm Charges used
";
        let res = parse_and_match_clipboard(clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            res.unmatched_mods.is_empty(),
            "unexpected unmatched mods: {:?}",
            res.unmatched_mods
        );
        assert!(
            res.ambiguous_mods.is_empty(),
            "unexpected ambiguous mods: {:?}",
            res.ambiguous_mods
        );
        assert!(res.can_use_as_start, "block={:?}", res.block_reason);
        assert_eq!(res.matched_affixes.len(), 3);

        let leech = res
            .matched_affixes
            .iter()
            .find(|a| a.mod_id == "LifeLeechRing2")
            .unwrap();
        assert_eq!(leech.tier, 1);
        assert_eq!(leech.rolled_values, vec![650]);

        let light = res
            .matched_affixes
            .iter()
            .find(|a| a.mod_id == "AddedLightningRing4")
            .unwrap();
        assert_eq!(light.tier, 2);
        assert_eq!(light.rolled_values, vec![1, 30]);

        let charm = res
            .matched_affixes
            .iter()
            .find(|a| a.mod_id == "ReducedCharmChargesUsed6")
            .unwrap();
        assert_eq!(charm.tier, 1);
        assert_eq!(charm.rolled_values, vec![-24]);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn clipboard_shortbow_hybrid_phys_accuracy_ambiguity_and_unmatched_resolution() {
        let mut cat = build_fallback_wand_catalog();
        cat.item_classes.push(poe2_data::ItemClassRecord {
            id: "Bow".to_owned(),
            name_en: "Bows".to_owned(),
            name_ru: Some("Луки".to_owned()),
        });
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Weapons/TwoHandWeapons/Bows/Bow1".to_owned(),
            item_class_id: "Bow".to_owned(),
            name_en: "Shortbow".to_owned(),
            name_ru: Some("Короткий лук".to_owned()),
            inherits_from: "Metadata/Items/Weapons/TwoHandWeapons/Bows/AbstractBow".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec![
                "bow".to_owned(),
                "two_hand_weapon".to_owned(),
                "weapon".to_owned(),
                "default".to_owned(),
            ],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });

        let bow_spawn = vec![
            poe2_data::SpawnWeightRule {
                tag_id: "bow".to_owned(),
                weight: 1000,
            },
            poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            },
        ];
        cat.mods.push(ModRecord {
            id: "LocalIncreasedPhysicalDamagePercent2".to_owned(),
            name_en: "Serrated".to_owned(),
            name_ru: Some("Зазубренный".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 11,
            spawn_level_override: 0,
            families: vec!["LocalPhysicalDamagePercent".to_owned()],
            tags: vec!["physical".to_owned(), "damage".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "local_physical_damage_+%".to_owned(),
                min: 35,
                max: 49,
            }],
            spawn_weights: bow_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "LocalAccuracyRating3".to_owned(),
            name_en: "of Precision".to_owned(),
            name_ru: Some("точности".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 16,
            spawn_level_override: 0,
            families: vec!["LocalAccuracyRating".to_owned()],
            tags: vec!["attack".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "local_accuracy_rating".to_owned(),
                min: 60,
                max: 99,
            }],
            spawn_weights: bow_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "LocalIncreasedPhysicalDamagePercentAndAccuracyRating4".to_owned(),
            name_en: "Wicked".to_owned(),
            name_ru: Some("Порочный".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 33,
            spawn_level_override: 0,
            families: vec!["LocalPhysicalDamagePercent".to_owned()],
            tags: vec![
                "physical".to_owned(),
                "damage".to_owned(),
                "attack".to_owned(),
            ],
            stats: vec![
                ModStatBound {
                    stat_id: "local_physical_damage_+%".to_owned(),
                    min: 35,
                    max: 44,
                },
                ModStatBound {
                    stat_id: "local_accuracy_rating".to_owned(),
                    min: 73,
                    max: 97,
                },
            ],
            spawn_weights: bow_spawn,
            is_essence_only: false,
        });

        let csd = r#"
description
	1 local_physical_damage_+%
	1
		1|# "{0}% increased [Physical] Damage"
	lang "Russian"
	1
		1|# "{0}% увеличение [Physical|физического] урона"

description
	1 local_accuracy_rating
	1
		1|# "+{0} to [Accuracy] Rating"
	lang "Russian"
	1
		1|# "+{0} к [Accuracy|меткости]"
"#;
        cat.mod_descriptions =
            poe2_data::StatDescriptionCatalog::parse_and_build_for_mods(csd.as_bytes(), &cat.mods);

        let prices = default_fallback_prices("Standard");
        // 1. Both 2-single-mods (Prefix Phys% + Suffix Accuracy) AND 1-hybrid-mod
        //    (`LocalIncreasedPhysicalDamagePercentAndAccuracyRating4`, 35-44 / 73-97) are valid ->
        //    MUST be flagged ambiguous (`can_use_as_start == false`) with RU hybrid blocker!
        let ambig_clip = "\
Item Class: Bows
Rarity: Rare
Hawk String
Shortbow
--------
Item Level: 50
--------
40% increased Physical Damage
+80 to Accuracy Rating
";
        let res_ambig =
            parse_and_match_clipboard(ambig_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(
            res_ambig.matched_base_key.as_deref(),
            Some("Metadata/Items/Weapons/TwoHandWeapons/Bows/Bow1")
        );
        assert!(
            !res_ambig.can_use_as_start,
            "Shortbow 40% Phys + +80 Accuracy must block auto-start due to hybrid ambiguity"
        );
        assert!(res_ambig.starting_item.is_none());
        assert!(
            !res_ambig.ambiguous_mods.is_empty(),
            "expected hybrid ambiguity entry, got {:?}",
            res_ambig.ambiguous_mods
        );
        assert!(
            res_ambig
                .block_reason
                .as_deref()
                .is_some_and(|r| r.contains("гибрид")),
            "expected RU hybrid ambiguity blocker, got {:?}",
            res_ambig.block_reason
        );

        // 2. Roll outside hybrid range (`48%` Phys > `44%` max hybrid) resolves cleanly as 2 mods.
        let clear_two_clip = ambig_clip.replace("40%", "48%");
        let res_two =
            parse_and_match_clipboard(&clear_two_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(res_two.can_use_as_start, "block={:?}", res_two.block_reason);
        assert!(res_two.ambiguous_mods.is_empty());
        assert_eq!(res_two.matched_affixes.len(), 2);

        // 3. When one line cannot match as a single mod (remove single Accuracy range overlap),
        //    the pair resolves directly as the 1 hybrid mod.
        let mut hybrid_only_cat = cat.clone();
        for m in &mut hybrid_only_cat.mods {
            if m.id == "LocalAccuracyRating3" {
                m.stats[0].min = 100;
                m.stats[0].max = 150;
            }
        }
        let res_hyb =
            parse_and_match_clipboard(ambig_clip, &hybrid_only_cat, &[], &prices, Path::new("."))
                .unwrap();
        assert!(res_hyb.can_use_as_start, "block={:?}", res_hyb.block_reason);
        assert!(res_hyb.ambiguous_mods.is_empty());
        assert!(
            res_hyb.unmatched_mods.is_empty(),
            "unexpected unmatched: {:?}",
            res_hyb.unmatched_mods
        );
        assert_eq!(res_hyb.matched_affixes.len(), 1);
        assert_eq!(
            res_hyb.matched_affixes[0].mod_id,
            "LocalIncreasedPhysicalDamagePercentAndAccuracyRating4"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn clipboard_magic_slot_capacity_disambiguates_hybrids() {
        let prices = default_fallback_prices("Standard");

        // 1. Magic Attuned Wand (ilvl 82): `25% more Spell Damage` + `+42 to maximum Mana`.
        //    Two separate prefixes exceed Magic's 1-prefix cap, so the ONLY legal interpretation
        //    is the single hybrid prefix `MoreSpellDamageAndManaOnWeapon7`.
        let mut wand_cat = build_fallback_wand_catalog();
        let wand_spawn = vec![
            poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 1,
            },
            poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            },
        ];
        wand_cat.mods.push(ModRecord {
            id: "MoreSpellDamageOnWeapon2".to_owned(),
            name_en: "Adept's".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 8,
            families: vec!["WeaponCasterDamagePrefix".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "wand_mod_all_spell_damage_+%_final".to_owned(),
                min: 24,
                max: 26,
            }],
            spawn_weights: wand_spawn.clone(),
            is_essence_only: false,
            spawn_level_override: 0,
        });
        wand_cat.mods.push(ModRecord {
            id: "IncreasedMana4".to_owned(),
            name_en: "Sapphire".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 25,
            families: vec!["IncreasedMana".to_owned()],
            tags: Vec::new(),
            stats: vec![ModStatBound {
                stat_id: "base_maximum_mana".to_owned(),
                min: 35,
                max: 54,
            }],
            spawn_weights: wand_spawn.clone(),
            is_essence_only: false,
            spawn_level_override: 0,
        });
        wand_cat.mods.push(ModRecord {
            id: "MoreSpellDamageAndManaOnWeapon7".to_owned(),
            name_en: "Lich's".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 80,
            families: vec!["SpellDamageAndMana".to_owned()],
            tags: Vec::new(),
            stats: vec![
                ModStatBound {
                    stat_id: "wand_mod_all_spell_damage_+%_final".to_owned(),
                    min: 25,
                    max: 28,
                },
                ModStatBound {
                    stat_id: "base_maximum_mana".to_owned(),
                    min: 42,
                    max: 45,
                },
            ],
            spawn_weights: wand_spawn,
            is_essence_only: false,
            spawn_level_override: 0,
        });
        let magic_wand_clip = "\
Item Class: Wands
Rarity: Magic
Lich's Attuned Wand
--------
Item Level: 82
--------
25% more Spell Damage
+42 to maximum Mana
";
        let res_wand =
            parse_and_match_clipboard(magic_wand_clip, &wand_cat, &[], &prices, Path::new("."))
                .unwrap();
        assert!(
            res_wand.can_use_as_start,
            "Magic Attuned Wand must disambiguate to 1 hybrid prefix, block={:?}",
            res_wand.block_reason
        );
        assert!(res_wand.ambiguous_mods.is_empty());
        assert_eq!(res_wand.matched_affixes.len(), 1);
        assert_eq!(res_wand.matched_affixes[0].slot, AffixSlot::Prefix);
        assert_eq!(
            res_wand.matched_affixes[0].mod_id,
            "MoreSpellDamageAndManaOnWeapon7"
        );

        // 2. Magic Shortbow: `40% increased Physical Damage` (P) + `+80 to Accuracy Rating` (S)
        //    + `12% increased Attack Speed` (S). Two suffixes exceed Magic's 1-suffix cap, so
        //    replacing `Phys% + Accuracy` with hybrid `LocalIncreasedPhysicalDamagePercentAndAccuracyRating4`
        //    (P) leaves a legal 1P + 1S Magic Shortbow.
        let mut bow_cat = build_fallback_wand_catalog();
        bow_cat.item_classes.push(poe2_data::ItemClassRecord {
            id: "Bow".to_owned(),
            name_en: "Bows".to_owned(),
            name_ru: Some("Луки".to_owned()),
        });
        bow_cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Weapons/TwoHandWeapons/Bows/Bow1".to_owned(),
            item_class_id: "Bow".to_owned(),
            name_en: "Shortbow".to_owned(),
            name_ru: Some("Короткий лук".to_owned()),
            inherits_from: "Metadata/Items/Weapons/TwoHandWeapons/Bows/AbstractBow".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec![
                "bow".to_owned(),
                "two_hand_weapon".to_owned(),
                "weapon".to_owned(),
                "default".to_owned(),
            ],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        let bow_spawn = vec![
            poe2_data::SpawnWeightRule {
                tag_id: "bow".to_owned(),
                weight: 1000,
            },
            poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            },
        ];
        bow_cat.mods.push(ModRecord {
            id: "LocalIncreasedPhysicalDamagePercent2".to_owned(),
            name_en: "Serrated".to_owned(),
            name_ru: Some("Зазубренный".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 11,
            spawn_level_override: 0,
            families: vec!["LocalPhysicalDamagePercent".to_owned()],
            tags: vec!["physical".to_owned(), "damage".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "local_physical_damage_+%".to_owned(),
                min: 35,
                max: 49,
            }],
            spawn_weights: bow_spawn.clone(),
            is_essence_only: false,
        });
        bow_cat.mods.push(ModRecord {
            id: "LocalAccuracyRating3".to_owned(),
            name_en: "of Precision".to_owned(),
            name_ru: Some("точности".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 16,
            spawn_level_override: 0,
            families: vec!["LocalAccuracyRating".to_owned()],
            tags: vec!["attack".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "local_accuracy_rating".to_owned(),
                min: 60,
                max: 99,
            }],
            spawn_weights: bow_spawn.clone(),
            is_essence_only: false,
        });
        bow_cat.mods.push(ModRecord {
            id: "LocalIncreasedPhysicalDamagePercentAndAccuracyRating4".to_owned(),
            name_en: "Wicked".to_owned(),
            name_ru: Some("Порочный".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 33,
            spawn_level_override: 0,
            families: vec!["LocalPhysicalDamagePercent".to_owned()],
            tags: vec![
                "physical".to_owned(),
                "damage".to_owned(),
                "attack".to_owned(),
            ],
            stats: vec![
                ModStatBound {
                    stat_id: "local_physical_damage_+%".to_owned(),
                    min: 35,
                    max: 44,
                },
                ModStatBound {
                    stat_id: "local_accuracy_rating".to_owned(),
                    min: 73,
                    max: 97,
                },
            ],
            spawn_weights: bow_spawn.clone(),
            is_essence_only: false,
        });
        bow_cat.mods.push(ModRecord {
            id: "LocalIncreasedAttackSpeed2".to_owned(),
            name_en: "of Ease".to_owned(),
            name_ru: Some("лёгкости".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 11,
            spawn_level_override: 0,
            families: vec!["IncreasedAttackSpeed".to_owned()],
            tags: vec!["attack".to_owned(), "speed".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "local_attack_speed_+%".to_owned(),
                min: 10,
                max: 14,
            }],
            spawn_weights: bow_spawn,
            is_essence_only: false,
        });
        let csd = r#"
description
	1 local_physical_damage_+%
	1
		1|# "{0}% increased [Physical] Damage"
	lang "Russian"
	1
		1|# "{0}% увеличение [Physical|физического] урона"

description
	1 local_accuracy_rating
	1
		1|# "+{0} to [Accuracy] Rating"
	lang "Russian"
	1
		1|# "+{0} к [Accuracy|меткости]"

description
	1 local_attack_speed_+%
	1
		1|# "{0}% increased Attack Speed"
	lang "Russian"
	1
		1|# "{0}% повышение скорости атаки"
"#;
        bow_cat.mod_descriptions = poe2_data::StatDescriptionCatalog::parse_and_build_for_mods(
            csd.as_bytes(),
            &bow_cat.mods,
        );

        let magic_bow_clip = "\
Item Class: Bows
Rarity: Magic
Wicked Shortbow of Ease
--------
Item Level: 50
--------
40% increased Physical Damage
+80 to Accuracy Rating
12% increased Attack Speed
";
        let res_bow =
            parse_and_match_clipboard(magic_bow_clip, &bow_cat, &[], &prices, Path::new("."))
                .unwrap();
        assert!(
            res_bow.can_use_as_start,
            "Magic Shortbow must disambiguate to 1 hybrid prefix + 1 suffix, block={:?}",
            res_bow.block_reason
        );
        assert!(res_bow.ambiguous_mods.is_empty());
        assert_eq!(res_bow.matched_affixes.len(), 2);
        let prefixes: Vec<&MatchedClipboardAffix> = res_bow
            .matched_affixes
            .iter()
            .filter(|m| m.slot == AffixSlot::Prefix)
            .collect();
        let suffixes: Vec<&MatchedClipboardAffix> = res_bow
            .matched_affixes
            .iter()
            .filter(|m| m.slot == AffixSlot::Suffix)
            .collect();
        assert_eq!(prefixes.len(), 1);
        assert_eq!(suffixes.len(), 1);
        assert_eq!(
            prefixes[0].mod_id,
            "LocalIncreasedPhysicalDamagePercentAndAccuracyRating4"
        );
        assert_eq!(suffixes[0].mod_id, "LocalIncreasedAttackSpeed2");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn clipboard_withered_wand_crafted_origin_and_base_compatibility() {
        let mut cat = build_fallback_wand_catalog();
        cat.mods.clear();
        cat.essence_mods.clear();

        let wand_spawn = vec![
            poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 1000,
            },
            poe2_data::SpawnWeightRule {
                tag_id: "default".to_owned(),
                weight: 0,
            },
        ];
        // Natural +2 Spell Skills (T3) vs Essence-only +2 Spell Skills (T2).
        cat.mods.push(ModRecord {
            id: "GlobalSpellGemsLevelWeaponPrefix2".to_owned(),
            name_en: "Mage's".to_owned(),
            name_ru: Some("Мага".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 25,
            spawn_level_override: 0,
            families: vec!["SpellSkillGemLevel".to_owned()],
            tags: vec!["caster".to_owned(), "gem".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "spell_skill_gem_level_+".to_owned(),
                min: 2,
                max: 2,
            }],
            spawn_weights: wand_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "EssenceSpellSkillLevel1HPrefix1".to_owned(),
            name_en: "of Essence".to_owned(),
            name_ru: Some("эссенции".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 65,
            spawn_level_override: 0,
            families: vec!["SpellSkillGemLevel".to_owned()],
            tags: vec!["caster".to_owned(), "gem".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "spell_skill_gem_level_+".to_owned(),
                min: 2,
                max: 2,
            }],
            spawn_weights: Vec::new(),
            is_essence_only: true,
        });
        cat.essence_mods.push(poe2_data::EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/EssenceSpell".to_owned(),
            target_category_id: "Wand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("EssenceSpellSkillLevel1HPrefix1".to_owned()),
            display_mod_id: None,
            text_en: "+2 to Level of all Spell Skills".to_owned(),
            text_ru: Some("+2 к уровню всех камней умений чар".to_owned()),
            outcome_mod_ids: vec!["EssenceSpellSkillLevel1HPrefix1".to_owned()],
            outcome_mod_weights: None,
        });

        // Natural Exposure Effect (T1) vs Alloy Exposure Effect (T2, `is_essence_only = false`
        // in raw datc64 but zero spawn_weights + EssenceMods -> `effective_essence_only = true`).
        cat.mods.push(ModRecord {
            id: "ExposureEffect2".to_owned(),
            name_en: "of Exposure".to_owned(),
            name_ru: Some("восприимчивости".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 60,
            spawn_level_override: 0,
            families: vec!["ExposureEffect".to_owned()],
            tags: vec!["elemental".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "exposure_effect_+%".to_owned(),
                min: 40,
                max: 50,
            }],
            spawn_weights: wand_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "AlloyExposureEffect1".to_owned(),
            name_en: "of the Alloy".to_owned(),
            name_ru: Some("сплава".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 50,
            spawn_level_override: 0,
            families: vec!["ExposureEffect".to_owned()],
            tags: vec!["elemental".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "exposure_effect_+%".to_owned(),
                min: 40,
                max: 50,
            }],
            spawn_weights: Vec::new(),
            is_essence_only: false,
        });
        cat.essence_mods.push(poe2_data::EssenceModRecord {
            essence_base_item_id: "Metadata/Items/Currency/AlloyExposure".to_owned(),
            target_category_id: "Wand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("AlloyExposureEffect1".to_owned()),
            display_mod_id: None,
            text_en: "(40–50)% increased Exposure Effect".to_owned(),
            text_ru: Some("(40–50)% увеличение эффекта восприимчивости".to_owned()),
            outcome_mod_ids: vec!["AlloyExposureEffect1".to_owned()],
            outcome_mod_weights: None,
        });

        // Base-restricted mod: banned on Bone Wand (`no_lightning_spell_mods = 0`).
        cat.mods.push(ModRecord {
            id: "LightningSpellLevel1".to_owned(),
            name_en: "Tempest".to_owned(),
            name_ru: Some("Бури".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 50,
            spawn_level_override: 0,
            families: vec!["LightningSpellLevel".to_owned()],
            tags: vec!["lightning".to_owned(), "caster".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "lightning_spell_skill_gem_level_+".to_owned(),
                min: 3,
                max: 3,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "no_lightning_spell_mods".to_owned(),
                    weight: 0,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
        });

        // Two overlapping same-origin natural tiers (testing strict tier ambiguity).
        cat.mods.push(ModRecord {
            id: "CastSpeedOverlap1".to_owned(),
            name_en: "of Celerity".to_owned(),
            name_ru: Some("стремительности".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 30,
            spawn_level_override: 0,
            families: vec!["CastSpeed".to_owned()],
            tags: vec!["caster".to_owned(), "speed".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "base_cast_speed_+%".to_owned(),
                min: 15,
                max: 25,
            }],
            spawn_weights: wand_spawn.clone(),
            is_essence_only: false,
        });
        cat.mods.push(ModRecord {
            id: "CastSpeedOverlap2".to_owned(),
            name_en: "of Acclaim".to_owned(),
            name_ru: Some("признания".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 50,
            spawn_level_override: 0,
            families: vec!["CastSpeed".to_owned()],
            tags: vec!["caster".to_owned(), "speed".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "base_cast_speed_+%".to_owned(),
                min: 20,
                max: 30,
            }],
            spawn_weights: wand_spawn,
            is_essence_only: false,
        });

        let csd = r#"
description
	1 spell_skill_gem_level_+
	1
		1|# "+{0} to Level of all [Spell] Skills"
	lang "Russian"
	1
		1|# "+{0} к уровню всех камней умений чар"

description
	1 exposure_effect_+%
	1
		1|# "{0}% increased [Exposure] Effect"
	lang "Russian"
	1
		1|# "{0}% увеличение эффекта [Exposure|восприимчивости]"

description
	1 lightning_spell_skill_gem_level_+
	1
		1|# "+{0} to Level of all [Lightning] [Spell] Skills"
	lang "Russian"
	1
		1|# "+{0} к уровню всех камней умений чар молнии"

description
	1 base_cast_speed_+%
	1
		1|# "{0}% increased [Cast] Speed"
	lang "Russian"
	1
		1|# "{0}% увеличение скорости сотворения чар"
"#;
        cat.mod_descriptions =
            poe2_data::StatDescriptionCatalog::parse_and_build_for_mods(csd.as_bytes(), &cat.mods);

        let prices = default_fallback_prices("Standard");
        // 1. Both Withered Wand `(crafted)` lines MUST match their essence/alloy tiers!
        let crafted_clip = "\
Item Class: Wands
Rarity: Rare
Blight Spire
Withered Wand
--------
Item Level: 81
--------
+2 to Level of all Spell Skills (crafted)
45% increased Exposure Effect (crafted)
";
        let res_crafted =
            parse_and_match_clipboard(crafted_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            res_crafted.can_use_as_start,
            "expected clean crafted match, block={:?}, unmatched={:?}, ambig={:?}",
            res_crafted.block_reason, res_crafted.unmatched_mods, res_crafted.ambiguous_mods
        );
        assert_eq!(res_crafted.matched_affixes.len(), 2);
        let spell_affix = res_crafted
            .matched_affixes
            .iter()
            .find(|a| a.mod_id == "EssenceSpellSkillLevel1HPrefix1")
            .unwrap();
        assert!(spell_affix.is_crafted);
        let exp_affix = res_crafted
            .matched_affixes
            .iter()
            .find(|a| a.mod_id == "AlloyExposureEffect1")
            .unwrap();
        assert!(exp_affix.is_crafted);

        // 2. Untagged lines MUST match natural tiers and NOT crafted/essence tiers!
        let natural_clip = "\
Item Class: Wands
Rarity: Rare
Blight Spire
Withered Wand
--------
Item Level: 81
--------
+2 to Level of all Spell Skills
45% increased Exposure Effect
";
        let res_nat =
            parse_and_match_clipboard(natural_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(res_nat.can_use_as_start, "block={:?}", res_nat.block_reason);
        assert!(
            res_nat
                .matched_affixes
                .iter()
                .any(|a| a.mod_id == "GlobalSpellGemsLevelWeaponPrefix2" && !a.is_crafted)
        );
        assert!(
            res_nat
                .matched_affixes
                .iter()
                .any(|a| a.mod_id == "ExposureEffect2" && !a.is_crafted)
        );

        // 3. `compatible_base_ids` filtering: `LightningSpellLevel1` is banned on `Bone Wand`
        //    (and `Withered Wand`), so it must NOT match on `Bone Wand` while matching on
        //    `Galvanic Wand`.
        let bone_clip = "\
Item Class: Wands
Rarity: Rare
Ivory Spire
Bone Wand
--------
Item Level: 81
--------
+3 to Level of all Lightning Spell Skills
";
        let res_bone =
            parse_and_match_clipboard(bone_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            !res_bone.can_use_as_start && res_bone.unmatched_mods.len() == 1,
            "Bone Wand must reject lightning mod via compatible_base_ids, got matched={:?}",
            res_bone.matched_affixes
        );
        let galvanic_light_clip = bone_clip.replace("Bone Wand", "Galvanic Wand");
        let res_galvanic =
            parse_and_match_clipboard(&galvanic_light_clip, &cat, &[], &prices, Path::new("."))
                .unwrap();
        assert!(
            res_galvanic.can_use_as_start
                && res_galvanic
                    .matched_affixes
                    .iter()
                    .any(|a| a.mod_id == "LightningSpellLevel1"),
            "Galvanic Wand must allow lightning mod, block={:?}",
            res_galvanic.block_reason
        );

        // 4. Same-origin overlapping tiers (`22%` fits both `15..25` and `20..30` at ilvl 81) ->
        //    must flag ambiguity and set `can_use_as_start = false` instead of picking arbitrary tier.
        let overlap_clip = "\
Item Class: Wands
Rarity: Rare
Quick Spire
Withered Wand
--------
Item Level: 81
--------
22% increased Cast Speed
";
        let res_overlap =
            parse_and_match_clipboard(overlap_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            !res_overlap.can_use_as_start,
            "overlapping same-origin tiers must block auto-start"
        );
        assert!(res_overlap.starting_item.is_none());
        assert_eq!(res_overlap.ambiguous_mods.len(), 1);
        assert_eq!(res_overlap.ambiguous_mods[0].candidate_labels.len(), 2);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn allow_essences_and_allow_alloys_filter_craft_pool_independently() {
        use poe2_data::{EssenceModRecord, EssenceRecord, SpawnWeightRule};
        use poe2_market::default_fallback_prices;

        let mut cat = CatalogData::default();
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Armours/Shields/Focus1".to_owned(),
            name_en: "Tattered Focus".to_owned(),
            name_ru: None,
            item_class_id: "Focus".to_owned(),
            inherits_from: String::new(),
            drop_level: 75,
            mod_domain: DOMAIN_ITEM,
            tags: vec![
                "focus".to_owned(),
                "armour".to_owned(),
                "default".to_owned(),
            ],
            dds_icon: None,
            implicit_mods_en: vec![],
            implicit_mods_ru: vec![],
        });
        cat.mods.extend([
            ModRecord {
                id: "FocusSpellDamage1".to_owned(),
                name_en: "Runic".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_PREFIX,
                level: 70,
                families: vec!["SpellDamage".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "spell_damage_+%".to_owned(),
                    min: 60,
                    max: 75,
                }],
                spawn_weights: vec![SpawnWeightRule {
                    tag_id: "focus".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "AlloyCastSpeedDamageAsExtraColdHybridOneHand1".to_owned(),
                name_en: "of the Stars".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 65,
                families: vec!["AlloyCastSpeedExtraCold".to_owned()],
                tags: vec!["caster".to_owned(), "speed".to_owned()],
                stats: vec![
                    ModStatBound {
                        stat_id: "base_cast_speed_+%".to_owned(),
                        min: 16,
                        max: 20,
                    },
                    ModStatBound {
                        stat_id: "damage_+%_as_extra_cold".to_owned(),
                        min: 10,
                        max: 15,
                    },
                ],
                spawn_weights: vec![],
                is_essence_only: true,
                spawn_level_override: 0,
            },
        ]);
        cat.essences.extend([
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyEssenceSorcery3".to_owned(),
                name_en: "Greater Essence of Sorcery".to_owned(),
                name_ru: None,
                tier: 0,
                is_perfect: false,
                dds_icon: None,
            },
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy10".to_owned(),
                name_en: "Transcendent Alloy".to_owned(),
                name_ru: None,
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceAbyss".to_owned(),
                name_en: "Essence of the Abyss".to_owned(),
                name_ru: None,
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
        ]);
        cat.essence_mods.extend([
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyEssenceSorcery3".to_owned(),
                target_category_id: "Focus".to_owned(),
                mod_id: Some("FocusSpellDamage1".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![],
                outcome_mod_weights: None,
                target_item_classes: vec!["Focus".to_owned()],
            },
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy10".to_owned(),
                target_category_id: "Focus".to_owned(),
                mod_id: Some("AlloyCastSpeedDamageAsExtraColdHybridOneHand1".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![],
                outcome_mod_weights: None,
                target_item_classes: vec!["Focus".to_owned()],
            },
        ]);

        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Focus", &cat, &[], &prices, Path::new("."));
        let spell_mg = dto
            .families
            .iter()
            .find(|f| f.tiers.iter().any(|t| t.mod_id == "FocusSpellDamage1"))
            .unwrap()
            .mod_group;
        let base_id = dto.bases[0].base_id;

        let make_req = |allow_essences: bool, allow_alloys: bool| -> SolveRequest {
            let mut r: SolveRequest = serde_json::from_str("{}").unwrap();
            r.item_class = Some("Focus".to_owned());
            r.allowed_base_ids = vec![base_id];
            r.ilvl = 82;
            r.allow_essences = allow_essences;
            r.allow_alloys = allow_alloys;
            r.required = vec![SolveModReqInput {
                mod_group: spell_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }];
            r
        };

        // Default (both enabled): Sorcery + Transcendent Alloy + Abyss are all present.
        let (pool_both, _) = build_solve_inputs_for_base_at_ilvl(
            &make_req(true, true),
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(
            pool_both
                .essences
                .iter()
                .any(|e| e.name_en == "Greater Essence of Sorcery")
        );
        assert!(
            pool_both
                .essences
                .iter()
                .any(|e| e.name_en == "Transcendent Alloy")
        );
        assert!(
            pool_both
                .essences
                .iter()
                .any(|e| e.name_en == "Essence of the Abyss")
        );

        // allow_alloys = false: strips Transcendent Alloy, keeps Greater Essence of Sorcery & Abyss.
        let (pool_no_alloy, _) = build_solve_inputs_for_base_at_ilvl(
            &make_req(true, false),
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(
            !pool_no_alloy
                .essences
                .iter()
                .any(|e| e.name_en == "Transcendent Alloy"),
            "allow_alloys=false must strip Transcendent Alloy"
        );
        assert!(
            pool_no_alloy
                .essences
                .iter()
                .any(|e| e.name_en == "Greater Essence of Sorcery"),
            "allow_alloys=false must keep Greater Essence of Sorcery"
        );
        assert!(
            pool_no_alloy
                .essences
                .iter()
                .any(|e| e.name_en == "Essence of the Abyss")
        );

        // allow_essences = false: strips Greater Essence of Sorcery & Essence of the Abyss, keeps Transcendent Alloy.
        let (pool_no_ess, _) = build_solve_inputs_for_base_at_ilvl(
            &make_req(false, true),
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(
            !pool_no_ess
                .essences
                .iter()
                .any(|e| e.name_en == "Greater Essence of Sorcery"),
            "allow_essences=false must strip Greater Essence of Sorcery"
        );
        assert!(
            !pool_no_ess
                .essences
                .iter()
                .any(|e| e.name_en == "Essence of the Abyss"),
            "allow_essences=false must strip Essence of the Abyss"
        );
        assert!(
            pool_no_ess
                .essences
                .iter()
                .any(|e| e.name_en == "Transcendent Alloy"),
            "allow_essences=false must keep Transcendent Alloy"
        );

        // Both false: no essences or alloys remain.
        let (pool_none, _) = build_solve_inputs_for_base_at_ilvl(
            &make_req(false, false),
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert_eq!(pool_none.essences.len(), 0);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn allow_essence_equivalents_expands_focus_cast_speed_to_alloy_hybrid() {
        use poe2_data::{EssenceModRecord, EssenceRecord, SpawnWeightRule};
        use poe2_market::default_fallback_prices;

        let mut cat = CatalogData::default();
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Armours/Shields/Focus1".to_owned(),
            name_en: "Tattered Focus".to_owned(),
            name_ru: None,
            item_class_id: "Focus".to_owned(),
            inherits_from: String::new(),
            drop_level: 75,
            mod_domain: DOMAIN_ITEM,
            tags: vec![
                "focus".to_owned(),
                "armour".to_owned(),
                "default".to_owned(),
            ],
            dds_icon: None,
            implicit_mods_en: vec![],
            implicit_mods_ru: vec![],
        });
        cat.mods.extend([
            // Target family: IncreasedCastSpeed (Suffix) T1 (20..25), T2 (15..19).
            ModRecord {
                id: "IncreasedCastSpeed1".to_owned(),
                name_en: "of Talent".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 72,
                families: vec!["IncreasedCastSpeed".to_owned()],
                tags: vec!["caster".to_owned(), "speed".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "base_cast_speed_+%".to_owned(),
                    min: 20,
                    max: 25,
                }],
                spawn_weights: vec![SpawnWeightRule {
                    tag_id: "focus".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            ModRecord {
                id: "IncreasedCastSpeed2".to_owned(),
                name_en: "of Nimbleness".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 55,
                families: vec!["IncreasedCastSpeed".to_owned()],
                tags: vec!["caster".to_owned(), "speed".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "base_cast_speed_+%".to_owned(),
                    min: 15,
                    max: 19,
                }],
                spawn_weights: vec![SpawnWeightRule {
                    tag_id: "focus".to_owned(),
                    weight: 1000,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            },
            // Valid Alloy hybrid equivalent in same slot (Suffix): `of the Stars`.
            ModRecord {
                id: "AlloyCastSpeedDamageAsExtraColdHybridOneHand1".to_owned(),
                name_en: "of the Stars".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 65,
                families: vec!["AlloyCastSpeedExtraCold".to_owned()],
                tags: vec!["caster".to_owned(), "speed".to_owned()],
                stats: vec![
                    ModStatBound {
                        stat_id: "base_cast_speed_+%".to_owned(),
                        min: 16,
                        max: 20,
                    },
                    ModStatBound {
                        stat_id: "damage_+%_as_extra_cold".to_owned(),
                        min: 10,
                        max: 15,
                    },
                ],
                spawn_weights: vec![],
                is_essence_only: true,
                spawn_level_override: 0,
            },
            // Opposite slot (Prefix) with exact same stat_id -> MUST NOT match.
            ModRecord {
                id: "AlloyPrefixCastSpeedTrap1".to_owned(),
                name_en: "Stellar".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_PREFIX,
                level: 65,
                families: vec!["AlloyPrefixCastSpeedTrap".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "base_cast_speed_+%".to_owned(),
                    min: 20,
                    max: 25,
                }],
                spawn_weights: vec![],
                is_essence_only: true,
                spawn_level_override: 0,
            },
            // Unrelated substring stat trap in same slot (Suffix) -> MUST NOT match.
            ModRecord {
                id: "AlloyCastSpeedSubstringTrap1".to_owned(),
                name_en: "of Deception".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 65,
                families: vec!["AlloyCastSpeedSubstringTrap".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "base_cast_speed_+%_if_crit_recently".to_owned(),
                    min: 25,
                    max: 30,
                }],
                spawn_weights: vec![],
                is_essence_only: true,
                spawn_level_override: 0,
            },
            // Abyss Mark stat trap -> MUST NOT match.
            ModRecord {
                id: "EssenceAbyssMarkTrap1".to_owned(),
                name_en: "of the Abyssal Lord".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 65,
                families: vec!["EssenceAbyssMarkTrap".to_owned()],
                tags: vec![],
                stats: vec![
                    ModStatBound {
                        stat_id: "essence_abyss_guaranteed_pick".to_owned(),
                        min: 1,
                        max: 1,
                    },
                    ModStatBound {
                        stat_id: "base_cast_speed_+%".to_owned(),
                        min: 20,
                        max: 25,
                    },
                ],
                spawn_weights: vec![],
                is_essence_only: true,
                spawn_level_override: 0,
            },
            // Below-floor Alloy equivalent (`5..8` < T2 floor `15`) -> MUST NOT match.
            ModRecord {
                id: "AlloyCastSpeedLowRoll1".to_owned(),
                name_en: "of Sluggishness".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 10,
                families: vec!["AlloyCastSpeedLowRoll".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![ModStatBound {
                    stat_id: "base_cast_speed_+%".to_owned(),
                    min: 5,
                    max: 8,
                }],
                spawn_weights: vec![],
                is_essence_only: true,
                spawn_level_override: 0,
            },
            // Secondary-position stat equivalent (`base_cast_speed_+%` at index 1, `17..22`).
            ModRecord {
                id: "EssenceSecondaryCastSpeed1".to_owned(),
                name_en: "of Arcane Haste".to_owned(),
                name_ru: None,
                domain: DOMAIN_ITEM,
                generation_type: GEN_SUFFIX,
                level: 65,
                families: vec!["EssenceSecondaryCastSpeed".to_owned()],
                tags: vec!["caster".to_owned()],
                stats: vec![
                    ModStatBound {
                        stat_id: "damage_+%_as_extra_fire".to_owned(),
                        min: 10,
                        max: 15,
                    },
                    ModStatBound {
                        stat_id: "base_cast_speed_+%".to_owned(),
                        min: 17,
                        max: 22,
                    },
                ],
                spawn_weights: vec![],
                is_essence_only: true,
                spawn_level_override: 0,
            },
        ]);
        cat.essences.extend([
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy10".to_owned(),
                name_en: "Transcendent Alloy".to_owned(),
                name_ru: None,
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
            EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyEssenceHaste4".to_owned(),
                name_en: "Perfect Essence of Haste".to_owned(),
                name_ru: None,
                tier: 0,
                is_perfect: true,
                dds_icon: None,
            },
        ]);
        cat.essence_mods.extend([
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy10".to_owned(),
                target_category_id: "Focus".to_owned(),
                mod_id: Some("AlloyCastSpeedDamageAsExtraColdHybridOneHand1".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![
                    "AlloyCastSpeedDamageAsExtraColdHybridOneHand1".to_owned(),
                    "AlloyPrefixCastSpeedTrap1".to_owned(),
                    "AlloyCastSpeedSubstringTrap1".to_owned(),
                    "AlloyCastSpeedLowRoll1".to_owned(),
                ],
                outcome_mod_weights: None,
                target_item_classes: vec!["Focus".to_owned()],
            },
            EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyEssenceHaste4".to_owned(),
                target_category_id: "Focus".to_owned(),
                mod_id: Some("EssenceSecondaryCastSpeed1".to_owned()),
                display_mod_id: None,
                text_en: String::new(),
                text_ru: None,
                outcome_mod_ids: vec![
                    "EssenceSecondaryCastSpeed1".to_owned(),
                    "EssenceAbyssMarkTrap1".to_owned(),
                ],
                outcome_mod_weights: None,
                target_item_classes: vec!["Focus".to_owned()],
            },
        ]);

        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Focus", &cat, &[], &prices, Path::new("."));
        let find_mg = |mod_id: &str| -> u16 {
            dto.families
                .iter()
                .find(|f| f.tiers.iter().any(|t| t.mod_id == mod_id))
                .unwrap_or_else(|| panic!("missing family for {mod_id}"))
                .mod_group
        };
        let cast_mg = find_mg("IncreasedCastSpeed1");
        let stars_mg = find_mg("AlloyCastSpeedDamageAsExtraColdHybridOneHand1");
        let secondary_mg = find_mg("EssenceSecondaryCastSpeed1");

        // 1. allow_alloys = true, allow_essences = false -> K=1 group with IncreasedCastSpeed + of the Stars only.
        let req_cast = SolveModReqInput {
            mod_group: cast_mg,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: None,
            allow_essence_equivalents: true,
        };
        let (out_req, out_groups) =
            expand_essence_equivalent_reqs(std::slice::from_ref(&req_cast), &[], &dto, false, true);
        assert!(
            out_req.is_empty(),
            "expanded required mod must move into a K=1 group"
        );
        assert_eq!(out_groups.len(), 1);
        assert_eq!(out_groups[0].required_count, 1);
        let mgs: Vec<u16> = out_groups[0]
            .requirements
            .iter()
            .map(|r| r.mod_group)
            .collect();
        assert_eq!(
            mgs,
            vec![cast_mg, stars_mg],
            "must include IncreasedCastSpeed + of the Stars and reject opposite-slot/substring/abyss/low-roll"
        );
        assert!(
            out_groups[0]
                .requirements
                .iter()
                .all(|r| !r.allow_essence_equivalents),
            "expansion must clear allow_essence_equivalents for idempotency"
        );

        // 2. allow_alloys = false, allow_essences = false -> does NOT include of the Stars; stays in required.
        let (out_req_no_alloy, out_groups_no_alloy) = expand_essence_equivalent_reqs(
            std::slice::from_ref(&req_cast),
            &[],
            &dto,
            false,
            false,
        );
        assert_eq!(out_req_no_alloy.len(), 1);
        assert_eq!(out_req_no_alloy[0].mod_group, cast_mg);
        assert_eq!(out_groups_no_alloy.len(), 0);

        // 3. Explicit min_roll_value = Some(19):
        //    - `of the Stars` has cast speed at index 0 (`16..20`, max 20 >= 19) -> included with min_roll_value = Some(19).
        //    - `EssenceSecondaryCastSpeed1` has cast speed at index 1 (`17..22`, min 17 < 19) -> excluded!
        let req_roll_19 = SolveModReqInput {
            mod_group: cast_mg,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: Some(19),
            allow_essence_equivalents: true,
        };
        let (_, groups_roll_19) =
            expand_essence_equivalent_reqs(&[req_roll_19], &[], &dto, true, true);
        assert_eq!(groups_roll_19.len(), 1);
        assert_eq!(groups_roll_19[0].requirements.len(), 2);
        let stars_req = groups_roll_19[0]
            .requirements
            .iter()
            .find(|r| r.mod_group == stars_mg)
            .unwrap();
        assert_eq!(stars_req.min_roll_value, Some(19));

        // 4. Explicit min_roll_value = Some(17):
        //    - `EssenceSecondaryCastSpeed1` has min 17 >= 17 at index 1 -> included with min_roll_value = None.
        let req_roll_17 = SolveModReqInput {
            mod_group: cast_mg,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: Some(17),
            allow_essence_equivalents: true,
        };
        let (_, groups_roll_17) =
            expand_essence_equivalent_reqs(&[req_roll_17], &[], &dto, true, true);
        let sec_req = groups_roll_17[0]
            .requirements
            .iter()
            .find(|r| r.mod_group == secondary_mg)
            .unwrap();
        assert_eq!(sec_req.min_roll_value, None);

        // 5. End-to-end `build_solve_inputs_for_base_at_ilvl` builds expanded GoalSpec!
        let base_id = dto.bases[0].base_id;
        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Focus".to_owned());
        solve_req.allowed_base_ids = vec![base_id];
        solve_req.ilvl = 82;
        solve_req.allow_essences = false;
        solve_req.allow_alloys = true;
        solve_req.required = vec![req_cast];
        let (pool, _) = build_solve_inputs_for_base_at_ilvl(
            &solve_req,
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert_eq!(pool.goal.required.len(), 0);
        assert_eq!(pool.goal.groups.len(), 1);
        assert_eq!(pool.goal.groups[0].required_count, 1);
        let goal_mgs: Vec<u16> = pool.goal.groups[0]
            .requirements
            .iter()
            .map(|r| r.mod_group)
            .collect();
        assert_eq!(goal_mgs, vec![cast_mg, stars_mg]);
        assert!(
            pool.entry_bases
                .iter()
                .any(|o| o.id == format!("fractured_mod_{cast_mg}")),
            "symbolic fractured_mod starter offer must survive required->K=1 expansion"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn allow_essence_equivalents_multi_k_exclusion_contiguous_runs_negative_and_dup_req() {
        use poe2_data::ModStatBound;

        let mk_tier = |tier: u8,
                       mod_id: &str,
                       stats: Vec<ModStatBound>,
                       is_essence_only: bool,
                       essence_name_en: Option<&str>|
         -> WandModTierDto {
            WandModTierDto {
                tier,
                mod_id: mod_id.to_owned(),
                name_en: mod_id.to_owned(),
                name_ru: mod_id.to_owned(),
                ilvl_req: 1,
                stats,
                roll_summary: String::new(),
                weight: if is_essence_only { 0.0 } else { 100.0 },
                weight_source: String::new(),
                weight_confidence: String::new(),
                manual_override: false,
                is_unknown_weight: false,
                is_desecrated: false,
                can_desecrate: false,
                is_essence_only,
                essence_name_en: essence_name_en.map(str::to_owned),
                essence_name_ru: None,
                primary_base_tag: "focus".to_owned(),
                primary_roll_min: 0,
                primary_roll_max: 0,
                primary_stat_label_ru: String::new(),
                primary_stat_label_en: String::new(),
                stat_text_en: String::new(),
                stat_text_ru: String::new(),
                stats_display: Vec::new(),
                compatible_base_ids: vec![1],
            }
        };
        let mk_fam = |mod_group: u16,
                      exclusion_groups: Vec<u16>,
                      primary_stat_id: &str,
                      tiers: Vec<WandModTierDto>|
         -> WandModFamilyDto {
            WandModFamilyDto {
                mod_group,
                exclusion_groups,
                family_key: format!("fam_{mod_group}"),
                label_en: format!("Fam {mod_group}"),
                label_ru: format!("Fam {mod_group}"),
                slot: AffixSlot::Suffix,
                tags: vec![],
                is_desecrated: false,
                can_desecrate: false,
                primary_stat_id: primary_stat_id.to_owned(),
                compatible_base_ids: vec![1],
                tiers,
            }
        };

        let dto = WandCatalogDto {
            item_class_id: "Focus".to_owned(),
            item_class_name_en: "Foci".to_owned(),
            item_class_name_ru: "Фокусы".to_owned(),
            trade_category: "armour.focus".to_owned(),
            slot_cols: 2,
            slot_rows: 2,
            max_augment_sockets: 1,
            bases: vec![],
            families: vec![
                // 100: Base cast speed (excl 10), T1 20..25, T2 15..19, T3 10..14.
                mk_fam(
                    100,
                    vec![10],
                    "base_cast_speed_+%",
                    vec![
                        mk_tier(
                            1,
                            "Cast1",
                            vec![ModStatBound {
                                stat_id: "base_cast_speed_+%".to_owned(),
                                min: 20,
                                max: 25,
                            }],
                            false,
                            None,
                        ),
                        mk_tier(
                            2,
                            "Cast2",
                            vec![ModStatBound {
                                stat_id: "base_cast_speed_+%".to_owned(),
                                min: 15,
                                max: 19,
                            }],
                            false,
                            None,
                        ),
                        mk_tier(
                            3,
                            "Cast3",
                            vec![ModStatBound {
                                stat_id: "base_cast_speed_+%".to_owned(),
                                min: 10,
                                max: 14,
                            }],
                            false,
                            None,
                        ),
                    ],
                ),
                // 101: Mutually exclusive with 100 (shares excl 10) AND excl 20.
                mk_fam(
                    101,
                    vec![10, 20],
                    "base_cast_speed_+%",
                    vec![mk_tier(
                        1,
                        "AlloyMutExcl1",
                        vec![ModStatBound {
                            stat_id: "base_cast_speed_+%".to_owned(),
                            min: 18,
                            max: 22,
                        }],
                        true,
                        Some("Transcendent Alloy"),
                    )],
                ),
                // 102: Shares excl 10 with 100 AND excl 20 with 101 -> mutually exclusive with BOTH.
                //Wait: test a family sharing excl 10 with 100 (mutually exclusive with 100 & 101)
                // and another family 103 that does NOT share excl 10 (can coexist with 100!).
                mk_fam(
                    102,
                    vec![10, 30],
                    "base_cast_speed_+%",
                    vec![mk_tier(
                        1,
                        "AlloyMutExcl2",
                        vec![ModStatBound {
                            stat_id: "base_cast_speed_+%".to_owned(),
                            min: 18,
                            max: 22,
                        }],
                        true,
                        Some("Transcendent Alloy"),
                    )],
                ),
                // 103: Non-mutually-exclusive with 100 (excl 99) -> MUST be skipped in K>=2 groups!
                mk_fam(
                    103,
                    vec![99],
                    "base_cast_speed_+%",
                    vec![mk_tier(
                        1,
                        "AlloyNonExcl1",
                        vec![ModStatBound {
                            stat_id: "base_cast_speed_+%".to_owned(),
                            min: 18,
                            max: 22,
                        }],
                        true,
                        Some("Transcendent Alloy"),
                    )],
                ),
                // 104: Unrelated second candidate for K=2 group.
                mk_fam(
                    104,
                    vec![50],
                    "spell_critical_strike_chance_+%",
                    vec![mk_tier(
                        1,
                        "Crit1",
                        vec![ModStatBound {
                            stat_id: "spell_critical_strike_chance_+%".to_owned(),
                            min: 50,
                            max: 60,
                        }],
                        false,
                        None,
                    )],
                ),
                // 105: Non-contiguous qualifying tiers + mixed primary_idx (0 vs 1):
                // T1 (allowed, idx 0, 20..25), T2 (natural disallowed, 18..22),
                // T3 (allowed, idx 0, 18..20), T4 (allowed, idx 1, 18..22).
                mk_fam(
                    105,
                    vec![10],
                    "unrelated_primary_fallback",
                    vec![
                        mk_tier(
                            1,
                            "EssSplit1",
                            vec![ModStatBound {
                                stat_id: "base_cast_speed_+%".to_owned(),
                                min: 20,
                                max: 25,
                            }],
                            true,
                            Some("Greater Essence of Haste"),
                        ),
                        mk_tier(
                            2,
                            "NatGap2",
                            vec![ModStatBound {
                                stat_id: "base_cast_speed_+%".to_owned(),
                                min: 18,
                                max: 22,
                            }],
                            false,
                            None,
                        ),
                        mk_tier(
                            3,
                            "EssSplit3",
                            vec![ModStatBound {
                                stat_id: "base_cast_speed_+%".to_owned(),
                                min: 18,
                                max: 20,
                            }],
                            true,
                            Some("Greater Essence of Haste"),
                        ),
                        mk_tier(
                            4,
                            "EssSplit4",
                            vec![
                                ModStatBound {
                                    stat_id: "damage_+%_as_extra_cold".to_owned(),
                                    min: 10,
                                    max: 15,
                                },
                                ModStatBound {
                                    stat_id: "base_cast_speed_+%".to_owned(),
                                    min: 18,
                                    max: 22,
                                },
                            ],
                            true,
                            Some("Greater Essence of Haste"),
                        ),
                    ],
                ),
                // 200: Negative reduction target: T1 -25..-23, T2 -18..-15.
                mk_fam(
                    200,
                    vec![200],
                    "attribute_requirements_+%",
                    vec![
                        mk_tier(
                            1,
                            "NegRed1",
                            vec![ModStatBound {
                                stat_id: "attribute_requirements_+%".to_owned(),
                                min: -25,
                                max: -23,
                            }],
                            false,
                            None,
                        ),
                        mk_tier(
                            2,
                            "NegRed2",
                            vec![ModStatBound {
                                stat_id: "attribute_requirements_+%".to_owned(),
                                min: -18,
                                max: -15,
                            }],
                            false,
                            None,
                        ),
                    ],
                ),
                // 201: Stronger negative equiv (-24..-20) -> MUST match T1..T2 and min_roll -20.
                mk_fam(
                    201,
                    vec![201],
                    "attribute_requirements_+%",
                    vec![mk_tier(
                        1,
                        "EssNegGood1",
                        vec![ModStatBound {
                            stat_id: "attribute_requirements_+%".to_owned(),
                            min: -24,
                            max: -20,
                        }],
                        true,
                        Some("Greater Essence of Reduction"),
                    )],
                ),
                // 202: Weaker negative equiv (-7..-5) -> MUST NOT match ceiling -15!
                mk_fam(
                    202,
                    vec![202],
                    "attribute_requirements_+%",
                    vec![mk_tier(
                        1,
                        "EssNegWeak1",
                        vec![ModStatBound {
                            stat_id: "attribute_requirements_+%".to_owned(),
                            min: -7,
                            max: -5,
                        }],
                        true,
                        Some("Greater Essence of Reduction"),
                    )],
                ),
            ],
            currencies: vec![],
            divine_to_exalted: 100.0,
            unknown_weight_tiers: 0,
        };

        // A. K=2 group: mutually-exclusive 101 & 102 ARE included; non-mutually-exclusive 103 is SKIPPED!
        let k2_group = SolveGroupReqInput {
            required_count: 2,
            requirements: vec![
                SolveModReqInput {
                    mod_group: 100,
                    min_tier: 1,
                    max_tier: 2,
                    min_roll_value: None,
                    allow_essence_equivalents: true,
                },
                SolveModReqInput {
                    mod_group: 104,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ],
        };
        let (_, expanded_k2) =
            expand_essence_equivalent_reqs(&[], std::slice::from_ref(&k2_group), &dto, false, true);
        let k2_mgs: Vec<u16> = expanded_k2[0]
            .requirements
            .iter()
            .map(|r| r.mod_group)
            .collect();
        assert!(k2_mgs.contains(&100));
        assert!(k2_mgs.contains(&101));
        assert!(k2_mgs.contains(&102));
        assert!(k2_mgs.contains(&104));
        assert!(
            !k2_mgs.contains(&103),
            "non-mutually-exclusive equiv 103 must NOT flat-expand into K>=2 group"
        );

        // B. Contiguous tier run splitting + mixed primary_idx (mod_group 105):
        // With allow_essences=true, allow_alloys=false, min_roll_value=Some(18):
        // T1 (idx 0, Some(18)), gap at T2 (disallowed), T3 (idx 0, Some(18)), T4 (idx 1, None).
        let req_100 = SolveModReqInput {
            mod_group: 100,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: Some(18),
            allow_essence_equivalents: true,
        };
        let (_, expanded_runs) =
            expand_essence_equivalent_reqs(std::slice::from_ref(&req_100), &[], &dto, true, false);
        let runs_105: Vec<(u8, u8, Option<i32>)> = expanded_runs[0]
            .requirements
            .iter()
            .filter(|r| r.mod_group == 105)
            .map(|r| (r.min_tier, r.max_tier, r.min_roll_value))
            .collect();
        assert_eq!(
            runs_105,
            vec![(1, 1, Some(18)), (3, 3, Some(18)), (4, 4, None)],
            "must split non-contiguous tiers and primary_idx transitions without admitting T2 or dropping min_roll_value"
        );

        // C. Negative reduction stat: -25..-23 / -18..-15 matches -24..-20 (201) and rejects -7..-5 (202).
        let req_neg = SolveModReqInput {
            mod_group: 200,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: None,
            allow_essence_equivalents: true,
        };
        let (_, expanded_neg) =
            expand_essence_equivalent_reqs(std::slice::from_ref(&req_neg), &[], &dto, true, false);
        let neg_mgs: Vec<u16> = expanded_neg[0]
            .requirements
            .iter()
            .map(|r| r.mod_group)
            .collect();
        assert_eq!(neg_mgs, vec![200, 201]);

        // D. Duplicate mod_group in req.required:
        // D1. Compatible duplicates merge before expansion (intersect T1..T2 & T2..T3 -> T2..T2, OR flag).
        let dup_compat = vec![
            SolveModReqInput {
                mod_group: 100,
                min_tier: 1,
                max_tier: 2,
                min_roll_value: Some(16),
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: 100,
                min_tier: 2,
                max_tier: 3,
                min_roll_value: Some(18),
                allow_essence_equivalents: true,
            },
        ];
        let (compat_req, compat_groups) =
            expand_essence_equivalent_reqs(&dup_compat, &[], &dto, false, true);
        assert_eq!(compat_req.len(), 0);
        assert_eq!(compat_groups.len(), 1);
        let base_100 = compat_groups[0]
            .requirements
            .iter()
            .find(|r| r.mod_group == 100)
            .unwrap();
        assert_eq!(
            (
                base_100.min_tier,
                base_100.max_tier,
                base_100.min_roll_value
            ),
            (2, 2, Some(18))
        );

        // D2. Contradictory duplicates (T1..T1 and T3..T3) stay unexpanded and fail validation!
        let mut bad_req: SolveRequest = serde_json::from_str("{}").unwrap();
        bad_req.required = vec![
            SolveModReqInput {
                mod_group: 100,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: true,
            },
            SolveModReqInput {
                mod_group: 100,
                min_tier: 3,
                max_tier: 3,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];
        assert!(
            matches!(
                validate_global_required_structure(&bad_req, &dto),
                Err(AppError::Unreachable(_))
            ),
            "contradictory duplicate required mods must fail validation even with allow_essence_equivalents=true"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn clipboard_spirit_grasp_genesis_tree_ring_and_alt_header_matching() {
        let mut cat = build_fallback_wand_catalog();
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Rings/FourRing3".to_owned(),
            item_class_id: "Ring".to_owned(),
            name_en: "Ruby Ring".to_owned(),
            name_ru: Some("Кольцо с рубином".to_owned()),
            inherits_from: "Metadata/Items/Rings/AbstractRing".to_owned(),
            drop_level: 16,
            mod_domain: 1,
            tags: vec!["ring".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: vec!["+20–30% to Fire Resistance".to_owned()],
            implicit_mods_ru: vec!["+20–30% к сопротивлению огню".to_owned()],
        });
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Belts/Belt1".to_owned(),
            item_class_id: "Belt".to_owned(),
            name_en: "Rawhide Belt".to_owned(),
            name_ru: Some("Ремень из сыромятной кожи".to_owned()),
            inherits_from: "Metadata/Items/Belts/AbstractBelt".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec!["belt".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });

        let add_mod = |cat: &mut CatalogData,
                       id: &str,
                       name_en: &str,
                       domain: i32,
                       gen_type: i32,
                       level: i32,
                       fam: &str,
                       stat_id: &str,
                       min: i32,
                       max: i32,
                       weights: &[(&str, i32)],
                       tmpl_en: &str| {
            cat.mods.push(ModRecord {
                id: id.to_owned(),
                name_en: name_en.to_owned(),
                name_ru: None,
                domain,
                generation_type: gen_type,
                level,
                families: vec![fam.to_owned()],
                tags: Vec::new(),
                stats: vec![ModStatBound {
                    stat_id: stat_id.to_owned(),
                    min,
                    max,
                }],
                spawn_weights: weights
                    .iter()
                    .map(|&(t, w)| poe2_data::SpawnWeightRule {
                        tag_id: t.to_owned(),
                        weight: w,
                    })
                    .collect(),
                is_essence_only: false,
                spawn_level_override: 0,
            });
            if !tmpl_en.is_empty() {
                cat.mod_descriptions.insert(
                    id.to_owned(),
                    ModDisplayInfo {
                        template_en: tmpl_en.to_owned(),
                        template_ru: String::new(),
                        text_en: tmpl_en.to_owned(),
                        text_ru: String::new(),
                        roll_summary: format!("{min}–{max}%"),
                        stats_display: vec![StatDisplayTransform {
                            stat_id: stat_id.to_owned(),
                            scale_num: 1,
                            scale_den: 1,
                            divisor: 1.0,
                            offset: 0,
                            negated: false,
                            unit: "%".to_owned(),
                            is_flag: false,
                        }],
                        is_fallback: false,
                    },
                );
            }
        };

        // Exact `.datc64` records for Spirit Grasp's 4 explicit mods + Amanamu unveiled + Belt Genesis mod.
        add_mod(
            &mut cat,
            "CurseEffectiveness4",
            "Dooming",
            1,
            1,
            77,
            "CurseEffectiveness",
            "curse_effect_+%",
            10,
            12,
            &[("belt", 0), ("genesis_tree_caster", 1), ("default", 0)],
            "#% increased Curse Magnitudes",
        );
        // Add an overlapping lower tier to prove Ctrl+Alt+C header name disambiguates exact tier.
        add_mod(
            &mut cat,
            "CurseEffectiveness3",
            "Maledicting",
            1,
            1,
            61,
            "CurseEffectiveness",
            "curse_effect_+%",
            7,
            12,
            &[("belt", 0), ("genesis_tree_caster", 1), ("default", 0)],
            "#% increased Curse Magnitudes",
        );
        add_mod(
            &mut cat,
            "SpellCostEfficiency6",
            "Calculating",
            1,
            1,
            77,
            "SpellManaCostEfficiency",
            "base_spell_mana_cost_efficiency_+%",
            23,
            26,
            &[("belt", 0), ("genesis_tree_caster", 1), ("default", 0)],
            "#% increased Mana Cost Efficiency of Spells",
        );
        add_mod(
            &mut cat,
            "ChaosDamagePercent6",
            "Vile",
            1,
            1,
            75,
            "IncreasedChaosDamage",
            "chaos_damage_+%",
            35,
            40,
            &[("ring", 1), ("default", 0)],
            "#% increased Chaos Damage",
        );
        add_mod(
            &mut cat,
            "RemnantPickupRadiusIncrease1",
            "of Receiving",
            1,
            2,
            26,
            "RemnantPickupRadius",
            "remnant_pickup_range_+%",
            12,
            19,
            &[("belt", 0), ("genesis_tree_caster", 1), ("default", 0)],
            "Remnants can be collected from #% further away",
        );
        add_mod(
            &mut cat,
            "AbyssModRingAmuletAmanamuSuffixRemnantCollectionRange",
            "of Amanamu",
            28,
            2,
            65,
            "RemnantPickupRadius",
            "remnant_pickup_range_+%",
            20,
            30,
            &[("ring", 1), ("amulet", 1), ("default", 0)],
            "Remnants can be collected from #% further away",
        );
        add_mod(
            &mut cat,
            "MinionGemLevelBelt1",
            "of the Taskmaster",
            1,
            2,
            36,
            "IncreaseSocketedGemLevel",
            "minion_skill_gem_level_+",
            1,
            1,
            &[("ring", 0), ("genesis_tree_minion", 1), ("default", 0)],
            "+# to Level of all Minion Skills",
        );
        // Normal suffix with no CSD and non-heuristic stat text to verify Alt+Ctrl+C header-name rescue.
        add_mod(
            &mut cat,
            "ArcaneSurgeEffect4",
            "Passionate",
            1,
            1,
            77,
            "ArcaneSurgeEffect",
            "custom_unmapped_arcane_surge_stat",
            16,
            20,
            &[("belt", 0), ("genesis_tree_caster", 1), ("default", 0)],
            "",
        );

        let prices = default_fallback_prices("Standard");
        let clip = "\
Item Class: Rings
Rarity: Rare
Spirit Grasp
Ruby Ring
--------
Requires: Level 61
--------
Item Level: 81
--------
{ Implicit Modifier — Elemental, Fire, Resistance }
+24(20-30)% to Fire Resistance
--------
{ Prefix Modifier \"Dooming\" (Tier: 1) — Caster, Curse }
12(10-12)% increased Curse Magnitudes
{ Prefix Modifier \"Calculating\" (Tier: 1) — Mana, Caster }
26(23-26)% increased Mana Cost Efficiency of Spells
{ Prefix Modifier \"Vile\" (Tier: 1) — Damage, Chaos }
40(35-40)% increased Chaos Damage
{ Suffix Modifier \"of Receiving\" (Tier: 1) }
Remnants can be collected from 15(12-19)% further away
";

        let res = parse_and_match_clipboard(clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(res.detected_item_class.as_deref(), Some("Ring"));
        assert_eq!(res.matched_base_name_en.as_deref(), Some("Ruby Ring"));
        assert!(
            res.unmatched_mods.is_empty(),
            "expected 0 unmatched mods, got {:?}",
            res.unmatched_mods
        );
        assert!(
            res.ambiguous_mods.is_empty(),
            "expected 0 ambiguous mods, got {:?}",
            res.ambiguous_mods
        );
        assert!(
            res.can_use_as_start,
            "Spirit Grasp must be usable as start, block={:?}",
            res.block_reason
        );
        assert_eq!(res.matched_affixes.len(), 4);
        assert_eq!(
            res.matched_affixes
                .iter()
                .map(|m| (m.mod_id.as_str(), m.slot, m.rolled_values.first().copied()))
                .collect::<Vec<_>>(),
            vec![
                ("CurseEffectiveness4", AffixSlot::Prefix, Some(12)),
                ("SpellCostEfficiency6", AffixSlot::Prefix, Some(26)),
                ("ChaosDamagePercent6", AffixSlot::Prefix, Some(40)),
                ("RemnantPickupRadiusIncrease1", AffixSlot::Suffix, Some(15)),
            ]
        );
        assert!(res.matched_affixes.iter().all(|m| !m.is_crafted));

        // Verify Ring catalog invariants:
        // 1. Amanamu Unveiled Remnant family stays its own T1 Desecrated family sharing exclusion_groups.
        // 2. Genesis Tree mods have weight=0, can_desecrate=false, weight_source="genesis_tree",
        //    and do NOT appear on Belt (`belt: 0`) while `ring: 0` mods stay off Ring.
        let ring_dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        assert!(
            !ring_dto
                .families
                .iter()
                .any(|f| f.tiers.iter().any(|t| t.mod_id == "MinionGemLevelBelt1")),
            "ring: 0 Genesis Tree mod must not appear on Ring"
        );
        let gen_remnant = ring_dto
            .families
            .iter()
            .find(|f| {
                f.tiers
                    .iter()
                    .any(|t| t.mod_id == "RemnantPickupRadiusIncrease1")
            })
            .unwrap();
        let abyss_remnant = ring_dto
            .families
            .iter()
            .find(|f| {
                f.tiers
                    .iter()
                    .any(|t| t.mod_id == "AbyssModRingAmuletAmanamuSuffixRemnantCollectionRange")
            })
            .unwrap();
        assert_ne!(gen_remnant.mod_group, abyss_remnant.mod_group);
        assert_eq!(gen_remnant.exclusion_groups, abyss_remnant.exclusion_groups);
        assert!(abyss_remnant.is_desecrated);
        assert_eq!(abyss_remnant.tiers.len(), 1);
        assert!(!gen_remnant.can_desecrate);
        assert_eq!(gen_remnant.tiers[0].weight, 0.0);
        assert_eq!(gen_remnant.tiers[0].weight_source, "genesis_tree");
        assert!(!gen_remnant.tiers[0].is_unknown_weight);

        let belt_dto = build_item_catalog_dto("Belt", &cat, &[], &prices, Path::new("."));
        assert!(
            !belt_dto
                .families
                .iter()
                .any(|f| f.tiers.iter().any(|t| t.mod_id == "CurseEffectiveness4")),
            "belt: 0 Genesis Tree mod must not appear on Belt"
        );
        assert!(
            belt_dto
                .families
                .iter()
                .any(|f| f.tiers.iter().any(|t| t.mod_id == "MinionGemLevelBelt1")),
            "ring: 0 Genesis Tree mod must appear on Belt"
        );

        // Verify solver integration: Spirit Grasp can enter Continue Craft with CurseEffectiveness
        // as a required mod, while crafting CurseEffectiveness from scratch is rejected as Unreachable.
        let curse_mg = res.matched_affixes[0].mod_group;
        let base_id = res.matched_base_id.unwrap();
        let mut req_cont: SolveRequest = serde_json::from_str("{}").unwrap();
        req_cont.ilvl = 81;
        req_cont.required = vec![SolveModReqInput {
            mod_group: curse_mg,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: Some(12),
            allow_essence_equivalents: false,
        }];
        req_cont.current_item = res.starting_item;
        let (pool, _cfg) = build_solve_inputs_for_base_at_ilvl(
            &req_cont,
            base_id,
            Some(81),
            &cat,
            &[],
            &prices,
            &ring_dto,
        )
        .unwrap();
        assert!(pool.current_item.is_some());
        let solver_curse = pool
            .families
            .iter()
            .find(|f| f.mod_group == curse_mg)
            .unwrap();
        assert!(
            solver_curse
                .tiers
                .iter()
                .all(|t| t.weight == 0.0 && t.desecration_weight == 0.0),
            "Genesis Tree mods must have 0 standard and 0 desecration weight in solver pools"
        );

        let mut req_scratch = req_cont.clone();
        req_scratch.current_item = None;
        assert!(
            matches!(
                build_solve_inputs_for_base_at_ilvl(
                    &req_scratch,
                    base_id,
                    Some(81),
                    &cat,
                    &[],
                    &prices,
                    &ring_dto,
                ),
                Err(AppError::Unreachable(_))
            ),
            "Crafting a drop-only Genesis Tree mod from scratch must be rejected as Unreachable"
        );

        // Verify Alt+Ctrl+C header-name rescue when CSD & heuristic text miss.
        let rescue_clip = "\
Item Class: Rings
Rarity: Rare
Arcane Coil
Ruby Ring
--------
Item Level: 81
--------
{ Prefix Modifier \"Passionate\" (Tier: 1) }
18(16-20)% increased Arcane Surge Effect on You
";
        let res_rescue =
            parse_and_match_clipboard(rescue_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            res_rescue.can_use_as_start,
            "Alt+Ctrl+C header name should rescue mod missing CSD/heuristic: unmatched={:?} block={:?}",
            res_rescue.unmatched_mods, res_rescue.block_reason
        );
        assert_eq!(res_rescue.matched_affixes.len(), 1);
        assert_eq!(res_rescue.matched_affixes[0].mod_id, "ArcaneSurgeEffect4");
        assert_eq!(res_rescue.matched_affixes[0].rolled_values, vec![18]);

        // P1: Unfractured drop-only Genesis Tree mod (`weight == 0.0`) already on `current_item`
        // (Dooming T1 roll 10) targeting roll 12 within T1's [10, 12] range MUST NOT be rejected as
        // Unreachable — Divine Orb can reroll it in place.
        let mut req_divine_genesis = req_cont.clone();
        req_divine_genesis.current_item.as_mut().unwrap().affixes[0].rolled_value = Some(10);
        let (pool_div, _cfg_div) = build_solve_inputs_for_base_at_ilvl(
            &req_divine_genesis,
            base_id,
            Some(81),
            &cat,
            &[],
            &prices,
            &ring_dto,
        )
        .unwrap();
        assert!(pool_div.current_item.is_some());

        // Fractured Dooming roll 10 -> target 12 cannot be Divined and must still fail Unreachable.
        let mut req_frac_genesis = req_divine_genesis.clone();
        req_frac_genesis.current_item.as_mut().unwrap().affixes[0].provenance =
            Provenance::Fractured;
        assert!(
            matches!(
                build_solve_inputs_for_base_at_ilvl(
                    &req_frac_genesis,
                    base_id,
                    Some(81),
                    &cat,
                    &[],
                    &prices,
                    &ring_dto,
                ),
                Err(AppError::Unreachable(_))
            ),
            "fractured Dooming roll 10 -> target 12 cannot be Divined and must be Unreachable"
        );

        // P1: Unfractured drop-only Genesis Tree mod (`weight == 0.0`) already on `current_item`
        // (Dooming T1 roll 12, max 12) targeting roll 13 (> cap, <= sanctify_max_roll(12)=15)
        // MUST auto-enable `allow_sanctification` even when `req.allow_sanctification == false`.
        let mut req_sanc_genesis = req_cont;
        req_sanc_genesis.allow_sanctification = false;
        req_sanc_genesis.current_item.as_mut().unwrap().affixes[0].rolled_value = Some(12);
        req_sanc_genesis.required[0].min_roll_value = Some(13);
        let (pool_sanc, _cfg_sanc) = build_solve_inputs_for_base_at_ilvl(
            &req_sanc_genesis,
            base_id,
            Some(81),
            &cat,
            &[],
            &prices,
            &ring_dto,
        )
        .unwrap();
        assert!(
            pool_sanc.allow_sanctification,
            "drop-only unfractured Dooming roll 12 -> target 13 on current_item must auto-enable allow_sanctification"
        );
        assert!(
            pool_sanc
                .sanctify_targets
                .iter()
                .any(|t| t.mod_group == req_sanc_genesis.required[0].mod_group
                    && t.target_min_roll == 13),
            "expected SanctifyTargetSpec for Dooming targeting 13, got {:?}",
            pool_sanc.sanctify_targets
        );

        // Fractured Dooming roll 12 -> target 13 cannot be Sanctified and must still fail Unreachable.
        let mut req_frac_sanc = req_sanc_genesis.clone();
        req_frac_sanc.current_item.as_mut().unwrap().affixes[0].provenance = Provenance::Fractured;
        assert!(
            matches!(
                build_solve_inputs_for_base_at_ilvl(
                    &req_frac_sanc,
                    base_id,
                    Some(81),
                    &cat,
                    &[],
                    &prices,
                    &ring_dto,
                ),
                Err(AppError::Unreachable(_))
            ),
            "fractured Dooming roll 12 -> target 13 cannot be Sanctified and must be Unreachable"
        );

        // P2: When Alt+Ctrl+C header explicitly names "Dooming" (Tier: 1, [10, 12]), roll 9 MUST
        // fail closed as unmatched and NEVER silently misidentify as "Maledicting" ([7, 12]).
        let contradicting_clip = "\
Item Class: Rings
Rarity: Rare
Spirit Grasp
Ruby Ring
--------
Item Level: 81
--------
{ Prefix Modifier \"Dooming\" (Tier: 1) — Caster, Curse }
9(10-12)% increased Curse Magnitudes
";
        let res_bad =
            parse_and_match_clipboard(contradicting_clip, &cat, &[], &prices, Path::new("."))
                .unwrap();
        assert!(
            res_bad.matched_affixes.is_empty(),
            "header \"Dooming\" with roll 9 must NOT falsely match Maledicting, got {:?}",
            res_bad.matched_affixes
        );
        assert_eq!(res_bad.unmatched_mods.len(), 1);
        assert!(!res_bad.can_use_as_start);
    }

    #[test]
    fn header_name_russian_gender_inflection_matches_masculine_and_english_stays_strict() {
        let mk_tier = |name_en: &str, name_ru: &str| WandModTierDto {
            tier: 1,
            mod_id: "TestMod1".to_owned(),
            name_en: name_en.to_owned(),
            name_ru: name_ru.to_owned(),
            ilvl_req: 77,
            stats: vec![ModStatBound {
                stat_id: "curse_effect_+%".to_owned(),
                min: 10,
                max: 12,
            }],
            roll_summary: "10–12".to_owned(),
            weight: 0.0,
            weight_source: "genesis_tree".to_owned(),
            weight_confidence: "high".to_owned(),
            manual_override: false,
            is_unknown_weight: false,
            is_desecrated: false,
            can_desecrate: false,
            is_essence_only: false,
            essence_name_en: None,
            essence_name_ru: None,
            primary_base_tag: "ring".to_owned(),
            primary_roll_min: 10,
            primary_roll_max: 12,
            primary_stat_label_ru: "Усиление проклятий".to_owned(),
            primary_stat_label_en: "Curse Magnitudes".to_owned(),
            stat_text_en: "#% increased Curse Magnitudes".to_owned(),
            stat_text_ru: "#% усиление эффекта проклятий".to_owned(),
            stats_display: Vec::new(),
            compatible_base_ids: Vec::new(),
        };

        let podlyi = mk_tier("Vile", "Подлый");
        assert!(tier_matches_header_name(&podlyi, "Подлый"));
        assert!(tier_matches_header_name(&podlyi, "Подлая"));
        assert!(tier_matches_header_name(&podlyi, "Подлое"));
        assert!(tier_matches_header_name(&podlyi, "Подлые"));
        assert!(!tier_matches_header_name(&podlyi, "Проклятая"));

        let smertonosnyi = mk_tier("Deadly", "Смертоносный");
        assert!(tier_matches_header_name(&smertonosnyi, "Смертоносная"));
        assert!(tier_matches_header_name(&smertonosnyi, "Смертоносное"));
        assert!(tier_matches_header_name(&smertonosnyi, "Смертоносные"));

        // Short root (< 4 chars) and different suffixes must NOT over-match.
        let zloi = mk_tier("Evil", "Злой");
        assert!(tier_matches_header_name(&zloi, "Злой"));
        assert!(!tier_matches_header_name(&zloi, "Злая"));
        let silnyi = mk_tier("Strong", "Сильный");
        assert!(!tier_matches_header_name(&silnyi, "Сильнейшая"));

        // Latin/English headers remain strictly exact (case-insensitive): Dooming != Maledicting.
        let maledicting = mk_tier("Maledicting", "Maledicting");
        assert!(tier_matches_header_name(&maledicting, "maledicting"));
        assert!(!tier_matches_header_name(&maledicting, "Dooming"));
        let dooming = mk_tier("Dooming", "Dooming");
        assert!(!tier_matches_header_name(&dooming, "Maledicting"));
    }

    #[test]
    fn clipboard_russian_neuter_header_matches_masculine_catalog_entry() {
        // End-to-end Russian clipboard with neuter header ("Подлое") matching masculine catalog ("Подлый").
        let mut cat = build_fallback_wand_catalog();
        cat.base_items.push(BaseItemRecord {
            id: "Metadata/Items/Rings/RingRubyRu".to_owned(),
            item_class_id: "Ring".to_owned(),
            name_en: "Ruby Ring".to_owned(),
            name_ru: Some("Кольцо с рубином".to_owned()),
            inherits_from: "Metadata/Items/Rings/AbstractRing".to_owned(),
            drop_level: 16,
            mod_domain: 1,
            tags: vec!["ring".to_owned(), "default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        cat.mods.push(ModRecord {
            id: "CurseEffectivenessRu4".to_owned(),
            name_en: "Dooming".to_owned(),
            name_ru: Some("<if:MS>{Подлый}<elif:FS>{Подлая}".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 77,
            spawn_level_override: 0,
            families: vec!["CurseEffectivenessRu".to_owned()],
            stats: vec![ModStatBound {
                stat_id: "curse_effect_+%".to_owned(),
                min: 10,
                max: 12,
            }],
            tags: vec!["caster".to_owned()],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "belt".to_owned(),
                    weight: 0,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "genesis_tree_caster".to_owned(),
                    weight: 1,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "default".to_owned(),
                    weight: 0,
                },
            ],
            is_essence_only: false,
        });
        cat.mod_descriptions.insert(
            "CurseEffectivenessRu4".to_owned(),
            ModDisplayInfo {
                template_en: "#% increased Curse Magnitudes".to_owned(),
                template_ru: "Увеличение силы проклятий на #%".to_owned(),
                text_en: "#% increased Curse Magnitudes".to_owned(),
                text_ru: "Увеличение силы проклятий на #%".to_owned(),
                roll_summary: "10–12%".to_owned(),
                stats_display: vec![StatDisplayTransform {
                    stat_id: "curse_effect_+%".to_owned(),
                    scale_num: 1,
                    scale_den: 1,
                    divisor: 1.0,
                    offset: 0,
                    negated: false,
                    unit: "%".to_owned(),
                    is_flag: false,
                }],
                is_fallback: false,
            },
        );
        let prices = poe2_market::default_fallback_prices("Standard");
        let ru_clip = "\
Класс предмета: Кольца
Редкость: Редкий
Духовная хватка
Кольцо с рубином
--------
Уровень предмета: 81
--------
{ Свойство префикса «Подлое» (Уровень: 1) — Чары, Проклятие }
Увеличение силы проклятий на 12(10-12)%
";
        let matched =
            parse_and_match_clipboard(ru_clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert_eq!(
            matched.matched_affixes.len(),
            1,
            "neuter RU header «Подлое» must match masculine catalog «Подлый»: unmatched={:?}",
            matched.unmatched_mods
        );
        assert_eq!(matched.matched_affixes[0].mod_id, "CurseEffectivenessRu4");
    }

    #[test]
    fn encode_current_item_strictly_validates_pending_forgemark_kind_and_policy() {
        let mk_item = |kind: u8| CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: None,
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: u16::MAX - 2,
                tier: 0,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: None,
                is_crafted: false,
                special: AffixSpecial::PendingForgemark { kind },
                slot: Some(AffixSlot::Prefix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };

        for kind in 0..=2u8 {
            let (k, defs) = encode_current_item(
                &mk_item(kind),
                "Wand",
                "Жезлы",
                None,
                &[],
                &HashMap::new(),
                RuleProfile::Patch10,
                true,
            )
            .unwrap_or_else(|e| panic!("kind={kind} must be accepted under Patch10: {e:?}"));
            assert!(k.is_some());
            assert!(
                defs.iter()
                    .any(|d| d.special == AffixSpecial::PendingForgemark { kind })
            );
        }

        for bad_kind in [3u8, 255u8] {
            let err = encode_current_item(
                &mk_item(bad_kind),
                "Wand",
                "Жезлы",
                None,
                &[],
                &HashMap::new(),
                RuleProfile::Patch10,
                true,
            )
            .unwrap_err();
            assert!(
                matches!(err, AppError::BadRequest(_)),
                "unknown PendingForgemark kind={bad_kind} must be rejected with BadRequest, got {err:?}"
            );
        }

        assert!(matches!(
            encode_current_item(
                &mk_item(0),
                "Wand",
                "Жезлы",
                None,
                &[],
                &HashMap::new(),
                RuleProfile::Patch05,
                true,
            ),
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            encode_current_item(
                &mk_item(0),
                "Wand",
                "Жезлы",
                None,
                &[],
                &HashMap::new(),
                RuleProfile::Patch10,
                false,
            ),
            Err(AppError::BadRequest(_))
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn auto_base_dedup_preserves_breach_ring_max_quality_and_essence_breach_bonus() {
        assert!(item_class_supports_quality("Ring"));
        assert!(item_class_supports_quality("Amulet"));
        assert!(item_class_supports_quality("Wand"));
        assert!(!item_class_supports_quality("Belt"));
        assert!(!item_class_supports_quality("Quiver"));

        let cat = CatalogData {
            base_items: vec![
                poe2_data::BaseItemRecord {
                    id: "Metadata/Items/Rings/RingIron".to_owned(),
                    name_en: "Iron Ring".to_owned(),
                    name_ru: Some("Железное кольцо".to_owned()),
                    item_class_id: "Ring".to_owned(),
                    inherits_from: String::new(),
                    drop_level: 1,
                    mod_domain: 1,
                    tags: vec!["ring".to_owned(), "default".to_owned()],
                    dds_icon: None,
                    implicit_mods_en: vec!["Adds 1 to 4 Physical Damage to Attacks".to_owned()],
                    implicit_mods_ru: vec![],
                },
                poe2_data::BaseItemRecord {
                    id: "Metadata/Items/Rings/RingBreach".to_owned(),
                    name_en: "Breach Ring".to_owned(),
                    name_ru: Some("Кольцо Разлома".to_owned()),
                    item_class_id: "Ring".to_owned(),
                    inherits_from: String::new(),
                    drop_level: 1,
                    mod_domain: 1,
                    tags: vec!["ring".to_owned(), "default".to_owned()],
                    dds_icon: None,
                    implicit_mods_en: vec!["+20% to Maximum Quality".to_owned()],
                    implicit_mods_ru: vec![],
                },
                poe2_data::BaseItemRecord {
                    id: "Metadata/Items/Rings/RingRefinedBreach".to_owned(),
                    name_en: "Refined Breach Ring".to_owned(),
                    name_ru: Some("Очищенное кольцо Разлома".to_owned()),
                    item_class_id: "Ring".to_owned(),
                    inherits_from: String::new(),
                    drop_level: 1,
                    mod_domain: 1,
                    tags: vec!["ring".to_owned(), "default".to_owned()],
                    dds_icon: None,
                    implicit_mods_en: vec!["+25% to Maximum Quality".to_owned()],
                    implicit_mods_ru: vec![],
                },
                poe2_data::BaseItemRecord {
                    id: "Metadata/Items/Belts/Belt1".to_owned(),
                    name_en: "Rawhide Belt".to_owned(),
                    name_ru: Some("Сыромятный пояс".to_owned()),
                    item_class_id: "Belt".to_owned(),
                    inherits_from: String::new(),
                    drop_level: 1,
                    mod_domain: 1,
                    tags: vec!["belt".to_owned(), "default".to_owned()],
                    dds_icon: None,
                    implicit_mods_en: vec![],
                    implicit_mods_ru: vec![],
                },
            ],
            mods: vec![
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Крепкий".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 1,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "IncreasedMana1".to_owned(),
                    name_en: "Sapphire".to_owned(),
                    name_ru: Some("Сапфировый".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 1,
                    families: vec!["IncreasedMana".to_owned()],
                    tags: vec!["mana".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_mana".to_owned(),
                        min: 50,
                        max: 60,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "EssenceBreach".to_owned(),
                    name_en: "of the Breach".to_owned(),
                    name_ru: Some("Разлома".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 1,
                    families: vec!["EssenceBreach".to_owned()],
                    tags: vec![],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "default".to_owned(),
                        weight: 0,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "local_maximum_quality_+".to_owned(),
                        min: 20,
                        max: 20,
                    }],
                    is_essence_only: true,
                    spawn_level_override: 0,
                },
            ],
            essences: vec![poe2_data::EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceBreach".to_owned(),
                name_en: "Essence of the Breach".to_owned(),
                name_ru: Some("Сущность Разлома".to_owned()),
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            }],
            essence_mods: vec![poe2_data::EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceBreach"
                    .to_owned(),
                target_category_id: "Ring".to_owned(),
                target_item_classes: vec!["Ring".to_owned()],
                mod_id: Some("EssenceBreach".to_owned()),
                display_mod_id: Some("EssenceBreach".to_owned()),
                text_en: "+20% to Maximum Quality".to_owned(),
                text_ru: None,
                outcome_mod_ids: Vec::new(),
                outcome_mod_weights: None,
            }],
            ..CatalogData::default()
        };

        let prices = poe2_market::default_fallback_prices("Standard");
        let ring_dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        let belt_dto = build_item_catalog_dto("Belt", &cat, &[], &prices, Path::new("."));
        assert_eq!(belt_dto.bases[0].max_quality, 0);

        let iron = ring_dto
            .bases
            .iter()
            .find(|b| b.name_en == "Iron Ring")
            .unwrap();
        let breach = ring_dto
            .bases
            .iter()
            .find(|b| b.name_en == "Breach Ring")
            .unwrap();
        let refined = ring_dto
            .bases
            .iter()
            .find(|b| b.name_en == "Refined Breach Ring")
            .unwrap();
        assert_eq!(iron.max_quality, 20);
        assert_eq!(breach.max_quality, 40);
        assert_eq!(refined.max_quality, 45);

        let life_mg = ring_dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_life")
            .unwrap()
            .mod_group;
        let mut req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        req.item_class = Some("Ring".to_owned());
        req.ilvl = 82;
        req.auto_base = true;
        req.auto_ilvl = false;
        req.allow_catalysing = true;
        req.allow_desecration = false;
        req.allow_fracturing = false;
        req.max_states = 512;
        req.mc_rollouts = 16;
        req.required = vec![SolveModReqInput {
            mod_group: life_mg,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];

        // Archetype dedup MUST keep 20%, 40%, 45% rings distinct even with identical tags!
        let class_spec = find_item_class_spec("Ring").unwrap();
        let mod_by_id: HashMap<&str, &poe2_data::ModRecord> =
            cat.mods.iter().map(|m| (m.id.as_str(), m)).collect();
        let bundle = build_base_families_and_essences(
            &req,
            class_spec,
            &iron.tags,
            &cat,
            &[],
            &prices,
            &ring_dto,
            &mod_by_id,
        );
        let sig_20 = compute_base_archetype_signature(
            &bundle.solver_families,
            &bundle.essences,
            iron.max_quality,
        );
        let sig_40 = compute_base_archetype_signature(
            &bundle.solver_families,
            &bundle.essences,
            breach.max_quality,
        );
        let sig_45 = compute_base_archetype_signature(
            &bundle.solver_families,
            &bundle.essences,
            refined.max_quality,
        );
        assert_ne!(
            sig_20, sig_40,
            "20% Ring and 40% Breach Ring must not merge"
        );
        assert_ne!(
            sig_40, sig_45,
            "40% Breach Ring and 45% Refined Breach Ring must not merge"
        );
        assert_ne!(sig_20, sig_45);

        // EssenceBreach family & essence MUST carry `max_quality_bonus == 20`.
        let Some(breach_fam) = bundle.solver_families.iter().find(|f| {
            ring_dto
                .families
                .iter()
                .find(|df| df.mod_group == f.mod_group)
                .is_some_and(|df| df.primary_stat_id == "local_maximum_quality_+")
        }) else {
            panic!("EssenceBreach family present");
        };
        assert_eq!(breach_fam.max_quality_bonus, 20);
        let Some(breach_ess) = bundle
            .essences
            .iter()
            .find(|e| e.name_en.eq_ignore_ascii_case("Essence of the Breach"))
        else {
            panic!("Essence of the Breach spec present");
        };
        assert_eq!(breach_ess.max_quality_bonus, 20);

        // Auto-base with `starting_quality = 45` MUST filter to Refined Breach Ring (45%).
        req.starting_quality = 45;
        req.starting_catalyst = Some(CatalystKind::Life);
        let auto_sel = select_optimal_base_and_ilvl(&req, &cat, &[], &prices, &ring_dto).unwrap();
        assert_eq!(auto_sel.chosen_base_id, refined.base_id);

        // Explicit 20% base with `starting_quality = 30` keeps base_max_quality=20 & preserves starting_quality=30!
        let mut super_req = req;
        super_req.auto_base = false;
        super_req.allowed_base_ids = vec![iron.base_id];
        super_req.starting_quality = 30;
        let (super_pool, _) = build_solve_inputs_for_base_at_ilvl(
            &super_req,
            iron.base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &ring_dto,
        )
        .unwrap();
        assert_eq!(super_pool.base_max_quality, 20);
        assert_eq!(super_pool.starting_quality, 30);
        assert_eq!(super_pool.starting_catalyst, Some(CatalystKind::Life));

        // Action icon resolution strips `_q40`/`_q45` suffixes cleanly.
        let mut icons = HashMap::new();
        icons.insert(
            "omen-of-catalysing-exaltation".to_owned(),
            "omen_cat.png".to_owned(),
        );
        icons.insert(
            "omen-of-sinistral-exaltation".to_owned(),
            "omen_sin.png".to_owned(),
        );
        icons.insert("flesh-catalyst".to_owned(), "flesh.png".to_owned());
        icons.insert("exalted-orb".to_owned(), "exalt.png".to_owned());
        assert_eq!(
            resolve_action_icons_for_class(
                "catalysing_sinistral_flesh_catalyst_exalt_q45",
                "Ring",
                &icons,
                None,
            ),
            vec![
                "omen_cat.png".to_owned(),
                "omen_sin.png".to_owned(),
                "flesh.png".to_owned(),
                "exalt.png".to_owned(),
            ]
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn catalysed_ring_clipboard_paste_matches_tier_and_validates_scaled_rolls() {
        let mut cat = CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingBreach".to_owned(),
                name_en: "Breach Ring".to_owned(),
                name_ru: Some("Кольцо Разлома".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: vec!["+20% to Maximum Quality".to_owned()],
                implicit_mods_ru: vec![],
            }],
            mods: vec![
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Крепкий".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 70,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "IncreasedLife2".to_owned(),
                    name_en: "Robust".to_owned(),
                    name_ru: Some("Выносливый".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 50,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 80,
                        max: 89,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "IncreasedMana1".to_owned(),
                    name_en: "Sapphire".to_owned(),
                    name_ru: Some("Сапфировый".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 1,
                    families: vec!["IncreasedMana".to_owned()],
                    tags: vec!["mana".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_mana".to_owned(),
                        min: 50,
                        max: 60,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "NegLifeCost1".to_owned(),
                    name_en: "Benevolent".to_owned(),
                    name_ru: Some("Щедрый".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 1,
                    families: vec!["NegLifeCost".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "life_cost_delta".to_owned(),
                        min: -20,
                        max: -10,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            ..CatalogData::default()
        };
        for (mod_id, stat_id, tmpl, roll_summary) in [
            (
                "IncreasedLife1",
                "base_maximum_life",
                "+{0} to maximum Life",
                "90–100",
            ),
            (
                "IncreasedLife2",
                "base_maximum_life",
                "+{0} to maximum Life",
                "80–89",
            ),
            (
                "IncreasedMana1",
                "base_maximum_mana",
                "+{0} to maximum Mana",
                "50–60",
            ),
        ] {
            cat.mod_descriptions.insert(
                mod_id.to_owned(),
                ModDisplayInfo {
                    text_en: tmpl.to_owned(),
                    text_ru: tmpl.to_owned(),
                    template_en: tmpl.to_owned(),
                    template_ru: tmpl.to_owned(),
                    roll_summary: roll_summary.to_owned(),
                    stats_display: vec![StatDisplayTransform {
                        stat_id: stat_id.to_owned(),
                        scale_num: 1,
                        scale_den: 1,
                        divisor: 1.0,
                        offset: 0,
                        negated: false,
                        unit: String::new(),
                        is_flag: false,
                    }],
                    is_fallback: false,
                },
            );
        }

        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));

        // +20% Life catalyst scales T1 max Life (90..=100) to 120; Mana (50..=60) is unscaled (55).
        let clip = "\
Item Class: Rings
Rarity: Rare
Dread Coil
Breach Ring
--------
Quality (Life Modifiers): +20% (augmented)
--------
Item Level: 82
--------
+20% to Maximum Quality (implicit)
--------
+120 to maximum Life
+55 to maximum Mana
";
        let resp = parse_and_match_clipboard(clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            resp.can_use_as_start,
            "catalysed Ring clipboard paste must be usable: block={:?} unmatched={:?} amb={:?}",
            resp.block_reason, resp.unmatched_mods, resp.ambiguous_mods
        );
        let Some(life_match) = resp
            .matched_affixes
            .iter()
            .find(|a| a.mod_id == "IncreasedLife1")
        else {
            panic!("must match T1 IncreasedLife1 at 120 under +20% Life catalyst");
        };
        assert_eq!(life_match.tier, 1);
        assert_eq!(life_match.rolled_values, vec![120]);

        let Some(starting) = resp.starting_item else {
            panic!("starting_item populated for catalysed Ring");
        };
        assert_eq!(starting.quality, 20);
        assert_eq!(starting.catalyst_type, Some(CatalystKind::Life));
        assert!(
            validate_current_item_roll_bounds(&starting, &dto).is_ok(),
            "starting_item with +20% Life catalyst and roll 120 must pass validation"
        );

        // Without catalyst quality, roll 120 exceeds T1 [90..=100] and MUST fail validation.
        let mut uncat = starting.clone();
        uncat.quality = 0;
        uncat.catalyst_type = None;
        assert!(validate_current_item_roll_bounds(&uncat, &dto).is_err());

        // With non-matching Mana catalyst, Life roll 120 MUST fail validation.
        let mut wrong_cat = starting;
        wrong_cat.catalyst_type = Some(CatalystKind::Mana);
        assert!(validate_current_item_roll_bounds(&wrong_cat, &dto).is_err());

        // Negative range [-20..-10] with +20% Life catalyst allows -24 (and rejects -30).
        let neg_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "life_cost_delta")
            .unwrap();
        let mk_neg = |val: i32, corrupted: bool| CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(dto.bases[0].base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: neg_fam.mod_group,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(val),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Suffix),
            }],
            corrupted,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 20,
            catalyst_type: Some(CatalystKind::Life),
            augment_socket_slots: None,
            lock_seed: None,
        };
        assert!(validate_current_item_roll_bounds(&mk_neg(-24, false), &dto).is_ok());
        assert!(validate_current_item_roll_bounds(&mk_neg(-30, false), &dto).is_err());
        // With Sanctification (corrupted) + +20% catalyst: -20 * 1.22 = -24 -> * 1.2 = -29 is allowed!
        assert!(validate_current_item_roll_bounds(&mk_neg(-29, true), &dto).is_ok());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_2_unscales_catalysed_life_roll_so_solver_does_not_falsely_reach_goal() {
        let cat = CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingBreach".to_owned(),
                name_en: "Breach Ring".to_owned(),
                name_ru: Some("Кольцо Разлома".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: vec!["+20% to Maximum Quality".to_owned()],
                implicit_mods_ru: Vec::new(),
            }],
            mods: vec![
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Энергичный".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 75,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "IncreasedMana1".to_owned(),
                    name_en: "Sapphire".to_owned(),
                    name_ru: Some("Сапфировый".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 75,
                    families: vec!["IncreasedMana".to_owned()],
                    tags: vec!["mana".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_mana".to_owned(),
                        min: 50,
                        max: 60,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "FireRes1".to_owned(),
                    name_en: "of the Salamander".to_owned(),
                    name_ru: Some("Саламандры".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 50,
                    families: vec!["FireResistance".to_owned()],
                    tags: vec!["fire".to_owned(), "elemental".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_fire_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 35,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            ..CatalogData::default()
        };
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let life_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_life")
            .unwrap()
            .mod_group;
        let mana_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_mana")
            .unwrap()
            .mod_group;

        // Ring has base 90 Life + 20% Life catalyst -> displays 108 Life.
        // Goal requires base Life >= 95 + T1 Mana.
        let make_req = |life_roll: i32, q: u8, cat_kind: Option<CatalystKind>| {
            let mut req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
            req.item_class = Some("Ring".to_owned());
            req.allowed_base_ids = vec![base_id];
            req.ilvl = 82;
            req.auto_base = false;
            req.auto_ilvl = false;
            req.keep_base = true;
            req.allow_catalysing = true;
            req.allow_desecration = false;
            req.allow_fracturing = false;
            req.allow_hinekora_lock = false;
            req.max_states = 512;
            req.current_item = Some(CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: vec![CurrentAffixInput {
                    mod_group: life_mg,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(life_roll),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                }],
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: false,
                quality: q,
                catalyst_type: cat_kind,
                augment_socket_slots: None,
                lock_seed: None,
            });
            req.required = vec![
                SolveModReqInput {
                    mod_group: life_mg,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: Some(95),
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: mana_mg,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_value: None,
                    allow_essence_equivalents: false,
                },
            ];
            req
        };

        // 108 displayed at +20% Life => base 90 (< 95): MUST encode roll_class=0 and NEVER reach
        // GOAL in 1 step via Catalysing Exalt on Mana!
        let req_108 = make_req(108, 20, Some(CatalystKind::Life));
        let (pool_108, cfg_108) = build_solve_inputs_for_base_at_ilvl(
            &req_108,
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let life_def_108 = pool_108
            .current_item_affixes
            .iter()
            .find(|a| a.mod_group == life_mg)
            .unwrap();
        assert_eq!(
            life_def_108.roll_class, 0,
            "108 displayed Life at +20% (base 90 < 95) MUST encode roll_class = 0"
        );
        let built_108 = poe2_solver::build_wand_craft_graph(&pool_108, &cfg_108).unwrap();
        let Some(start_sid) = built_108.lookup_canonical_state_with_quality(
            pool_108.current_item.unwrap(),
            &pool_108.current_item_affixes,
            true,
        ) else {
            panic!("start state present in init_quality layer");
        };
        let (a0, a1) = built_108.graph.state_action_range(start_sid as usize);
        for ai in (a0 as usize)..(a1 as usize) {
            let aid = built_108.action_id(ai).unwrap_or("");
            if aid.starts_with("catalysing_") || aid.ends_with("exalt") {
                let act = &built_108.graph.actions[ai];
                let outs =
                    &built_108.graph.outcomes[act.outcome_start as usize..act.outcome_end as usize];
                let goal_w: f64 = outs
                    .iter()
                    .filter(|o| built_108.graph.is_goal[o.next_state as usize])
                    .map(|o| o.weight)
                    .sum();
                assert_eq!(
                    goal_w, 0.0,
                    "action `{aid}` from base-90 (displayed 108) Ring MUST NOT reach GOAL directly"
                );
            }
        }

        // 114 displayed at +20% Life => base 95 (>= 95): MUST encode roll_class=1 and reach GOAL.
        let req_114 = make_req(114, 20, Some(CatalystKind::Life));
        let (pool_114, _) = build_solve_inputs_for_base_at_ilvl(
            &req_114,
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let life_def_114 = pool_114
            .current_item_affixes
            .iter()
            .find(|a| a.mod_group == life_mg)
            .unwrap();
        assert_eq!(
            life_def_114.roll_class, 1,
            "114 displayed Life at +20% (base 95 >= 95) MUST encode roll_class = 1"
        );

        // No quality (q=0): 95 stays 95 (roll_class=1), 90 stays 90 (roll_class=0).
        let (pool_q0, _) = build_solve_inputs_for_base_at_ilvl(
            &make_req(95, 0, None),
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert_eq!(
            pool_q0
                .current_item_affixes
                .iter()
                .find(|a| a.mod_group == life_mg)
                .unwrap()
                .roll_class,
            1
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_4_copilot_hinekora_lock_catalysing_clears_quality_on_accept_and_preserves_on_reject() {
        let cat = CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingIron".to_owned(),
                name_en: "Iron Ring".to_owned(),
                name_ru: Some("Железное кольцо".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: vec!["Adds 1 to 4 Physical Damage to Attacks".to_owned()],
                implicit_mods_ru: Vec::new(),
            }],
            mods: vec![
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Энергичный".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 75,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "IncreasedMana1".to_owned(),
                    name_en: "Sapphire".to_owned(),
                    name_ru: Some("Сапфировый".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 75,
                    families: vec!["IncreasedMana".to_owned()],
                    tags: vec!["mana".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_mana".to_owned(),
                        min: 50,
                        max: 60,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "FireRes1".to_owned(),
                    name_en: "of the Salamander".to_owned(),
                    name_ru: Some("Саламандры".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 50,
                    families: vec!["FireResistance".to_owned()],
                    tags: vec!["fire".to_owned(), "elemental".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_fire_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 35,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "ColdRes1".to_owned(),
                    name_en: "of the Yeti".to_owned(),
                    name_ru: Some("Йети".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 50,
                    families: vec!["ColdResistance".to_owned()],
                    tags: vec!["cold".to_owned(), "elemental".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_cold_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 35,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "JunkAccuracy1".to_owned(),
                    name_en: "Sharp".to_owned(),
                    name_ru: Some("Острый".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 50,
                    families: vec!["IncreasedAccuracy".to_owned()],
                    tags: vec!["attack".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 5000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "local_accuracy_rating".to_owned(),
                        min: 100,
                        max: 150,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            ..CatalogData::default()
        };
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        let class_spec = find_item_class_spec("Ring").unwrap();
        let base_id = dto.bases[0].base_id;
        let life_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_life")
            .unwrap()
            .mod_group;
        let mana_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_mana")
            .unwrap()
            .mod_group;
        let fire_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_fire_damage_resistance_%")
            .unwrap()
            .mod_group;

        let cold_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cold_damage_resistance_%")
            .unwrap()
            .mod_group;

        // High-value pre-catalyzed Ring (Fractured Fire Res + Cold Res => 2 useful mods so
        // Hinekora's Lock expands directly at `start_sid`).
        let live_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: fire_mg,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    rolled_value: Some(32),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: cold_mg,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(32),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
            ],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 20,
            catalyst_type: Some(CatalystKind::Life),
            augment_socket_slots: None,
            lock_seed: None,
        };

        let mut req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        req.item_class = Some("Ring".to_owned());
        req.allowed_base_ids = vec![base_id];
        req.ilvl = 82;
        req.auto_base = false;
        req.auto_ilvl = false;
        req.keep_base = true;
        req.allow_catalysing = true;
        req.allow_hinekora_lock = true;
        req.allow_desecration = false;
        req.allow_fracturing = false;
        req.max_states = 4096;
        req.current_item = Some(live_item.clone());
        // Goal requires Fire Res + Cold Res (already on item) + BOTH Life + Mana so accepting
        // `hinekora_lock_catalysing_flesh_catalyst_exalt` hitting Life is non-goal, while
        // rejecting preserves initial quality!
        req.required = vec![
            SolveModReqInput {
                mod_group: fire_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cold_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: life_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: mana_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];

        let (mut pool, cfg) =
            build_solve_inputs_for_base_at_ilvl(&req, base_id, Some(82), &cat, &[], &prices, &dto)
                .unwrap();
        pool.prices.hinekoras_lock = 2.0;
        pool.prices.blessed_orb = 1.0;
        pool.prices.exalted = 50.0;
        pool.prices.omen_catalysing_exalt = 5.0;
        let mut solved = poe2_solver::solve_wand_craft_with_policies(&pool, &cfg, None).unwrap();
        let Some(start_sid) = solved.built.lookup_canonical_state_with_quality(
            pool.current_item.unwrap(),
            &pool.current_item_affixes,
            true,
        ) else {
            panic!("pre-catalyzed start state must exist");
        };
        let (a0, a1) = solved.built.graph.state_action_range(start_sid as usize);
        let Some(lock_cat_act) = ((a0 as usize)..(a1 as usize)).find(|&ai| {
            solved
                .built
                .action_id(ai)
                .is_some_and(|id| id.starts_with("hinekora_lock_catalysing_"))
        }) else {
            panic!("graph must contain hinekora_lock_catalysing_* action on pre-catalyzed Ring");
        };

        // Force the cached policy at `start_sid` to pick `hinekora_lock_catalysing_*` and ensure
        // the preview state accepts the Life-hit branch (non-goal) and rejects misses!
        let policy = solved.policies.get_mut(&StrategyKind::Cheapest).unwrap();
        policy.policy[start_sid as usize] = u32::try_from(lock_cat_act).unwrap();
        let lock_act_ref = &solved.built.graph.actions[lock_cat_act];
        let lock_outs = &solved.built.graph.outcomes
            [lock_act_ref.outcome_start as usize..lock_act_ref.outcome_end as usize];
        for o in lock_outs {
            let preview_sid = o.next_state as usize;
            let (pa0, pa1) = solved.built.graph.state_action_range(preview_sid);
            let mut accept_act = None;
            let mut reject_act = None;
            for pai in (pa0 as usize)..(pa1 as usize) {
                let paid = solved.built.action_id(pai).unwrap_or("");
                if paid.starts_with("lock_accept_") {
                    accept_act = Some(pai);
                } else if paid.starts_with("lock_reject_") {
                    reject_act = Some(pai);
                }
            }
            if let Some(acc) = accept_act {
                let acc_outs = &solved.built.graph.outcomes[solved.built.graph.actions[acc]
                    .outcome_start
                    as usize
                    ..solved.built.graph.actions[acc].outcome_end as usize];
                let hits_life = acc_outs.iter().any(|ao| {
                    let k = solved.built.graph.states[ao.next_state as usize];
                    k.prefixes().iter().chain(k.suffixes().iter()).any(|aid| {
                        !aid.is_empty()
                            && solved.built.affix_defs[aid.as_usize()].mod_group == life_mg
                    })
                });
                if hits_life {
                    policy.policy[preview_sid] = u32::try_from(acc).unwrap();
                } else if let Some(rej) = reject_act {
                    policy.policy[preview_sid] = u32::try_from(rej).unwrap();
                }
            }
        }

        let copilot_req = CopilotStepRequest {
            solve_request: req.clone(),
            live_item,
            desecration_choices: Vec::new(),
            strategy_kind: Some(StrategyKind::Cheapest),
            cached_solve_id: None,
        };
        let Some(resp) = evaluate_copilot_step_cached(
            &copilot_req,
            class_spec,
            &solved.built,
            &pool,
            solved.policies.get(&StrategyKind::Cheapest).unwrap(),
            &dto,
            base_id,
            82,
            pool.prices.divine_to_exalted,
        )
        .unwrap() else {
            panic!("cached copilot response");
        };

        let mut all_next_items: Vec<&CurrentItemInput> = Vec::new();
        for card in &resp.clickable_outcomes {
            if let Some(ref ni) = card.next_item {
                all_next_items.push(ni);
            }
            for sub in &card.sub_outcomes {
                if let Some(ref ni) = sub.next_item {
                    all_next_items.push(ni);
                }
            }
        }
        let Some(accepted_life) = all_next_items
            .iter()
            .find(|ni| ni.affixes.iter().any(|a| a.mod_group == life_mg))
        else {
            panic!("must have accepted non-goal Life outcome");
        };
        assert_eq!(
            accepted_life.quality, 0,
            "accepting hinekora_lock_catalysing_* MUST clear quality to 0"
        );
        assert_eq!(
            accepted_life.catalyst_type, None,
            "accepting hinekora_lock_catalysing_* MUST clear catalyst_type to None"
        );

        let Some(rejected_preserved) = all_next_items
            .iter()
            .find(|ni| !ni.affixes.iter().any(|a| a.mod_group == life_mg))
        else {
            panic!("must have rejected Lock reset outcome");
        };
        assert_eq!(
            rejected_preserved.quality, 20,
            "rejecting hinekora_lock_catalysing_* MUST preserve quality=20"
        );
        assert_eq!(
            rejected_preserved.catalyst_type,
            Some(CatalystKind::Life),
            "rejecting hinekora_lock_catalysing_* MUST preserve catalyst_type=Life"
        );

        // Scratch mode Copilot (`current_item == None`) with `starting_quality = 20, Some(Life)`:
        let mut scratch_req = req;
        scratch_req.current_item = None;
        scratch_req.starting_quality = 20;
        scratch_req.starting_catalyst = Some(CatalystKind::Life);
        let (scratch_pool, scratch_cfg) = build_solve_inputs_for_base_at_ilvl(
            &scratch_req,
            base_id,
            Some(82),
            &cat,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let scratch_solved =
            poe2_solver::solve_wand_craft_with_policies(&scratch_pool, &scratch_cfg, None).unwrap();
        let scratch_live = CurrentItemInput {
            rarity: Rarity::Normal,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 20,
            catalyst_type: Some(CatalystKind::Life),
            augment_socket_slots: None,
            lock_seed: None,
        };
        let Some(scratch_cop) = evaluate_copilot_step_cached(
            &CopilotStepRequest {
                solve_request: scratch_req,
                live_item: scratch_live,
                desecration_choices: Vec::new(),
                strategy_kind: Some(StrategyKind::Cheapest),
                cached_solve_id: None,
            },
            class_spec,
            &scratch_solved.built,
            &scratch_pool,
            scratch_solved
                .policies
                .get(&StrategyKind::Cheapest)
                .unwrap(),
            &dto,
            base_id,
            82,
            scratch_pool.prices.divine_to_exalted,
        )
        .unwrap() else {
            panic!("scratch mode pre-catalyzed white base must hit cached copilot");
        };
        assert!(
            !scratch_cop.clickable_outcomes.is_empty(),
            "scratch mode copilot must return clickable outcomes"
        );
        // Non-catalysing action from Normal white base (e.g. transmute/alchemy) must preserve quality=20.
        let preserved = scratch_cop
            .clickable_outcomes
            .iter()
            .filter_map(|c| c.next_item.as_ref())
            .any(|ni| ni.quality == 20 && ni.catalyst_type == Some(CatalystKind::Life));
        assert!(
            preserved,
            "scratch mode non-catalysing step must preserve starting_quality=20 & Life catalyst"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_5_parse_and_match_clipboard_fractured_essence_of_the_breach_on_breach_ring() {
        let mut cat = CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingBreach".to_owned(),
                name_en: "Breach Ring".to_owned(),
                name_ru: Some("Кольцо Разлома".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: vec!["+20% to Maximum Quality".to_owned()],
                implicit_mods_ru: Vec::new(),
            }],
            mods: vec![
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Энергичный".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 75,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "EssenceBreach".to_owned(),
                    name_en: "of the Breach".to_owned(),
                    name_ru: Some("Разлома".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 1,
                    families: vec!["EssenceBreach".to_owned()],
                    tags: vec![],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "default".to_owned(),
                        weight: 0,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "local_maximum_quality_+".to_owned(),
                        min: 20,
                        max: 20,
                    }],
                    is_essence_only: true,
                    spawn_level_override: 0,
                },
            ],
            essences: vec![poe2_data::EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceBreach".to_owned(),
                name_en: "Essence of the Breach".to_owned(),
                name_ru: Some("Сущность Разлома".to_owned()),
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            }],
            essence_mods: vec![poe2_data::EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceBreach"
                    .to_owned(),
                target_category_id: "Ring".to_owned(),
                target_item_classes: vec!["Ring".to_owned()],
                mod_id: Some("EssenceBreach".to_owned()),
                display_mod_id: Some("EssenceBreach".to_owned()),
                text_en: "+20% to Maximum Quality".to_owned(),
                text_ru: None,
                outcome_mod_ids: Vec::new(),
                outcome_mod_weights: None,
            }],
            ..CatalogData::default()
        };
        cat.mod_descriptions.insert(
            "EssenceBreach".to_owned(),
            ModDisplayInfo {
                text_en: "+20% to Maximum Quality".to_owned(),
                text_ru: "+20% к максимальному качеству".to_owned(),
                template_en: "+{0}% to Maximum Quality".to_owned(),
                template_ru: "+{0}% к максимальному качеству".to_owned(),
                roll_summary: "20".to_owned(),
                stats_display: vec![StatDisplayTransform {
                    stat_id: "local_maximum_quality_+".to_owned(),
                    scale_num: 1,
                    scale_den: 1,
                    divisor: 1.0,
                    offset: 0,
                    negated: false,
                    unit: "%".to_owned(),
                    is_flag: false,
                }],
                is_fallback: false,
            },
        );
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));

        let clip = "\
Item Class: Rings
Rarity: Rare
Dread Coil
Breach Ring
--------
Item Level: 82
--------
+20% to Maximum Quality (implicit)
--------
+20% to Maximum Quality (fractured)
+95 to maximum Life
";
        let resp = parse_and_match_clipboard(clip, &cat, &[], &prices, Path::new(".")).unwrap();
        assert!(
            resp.can_use_as_start,
            "Breach Ring with fractured EssenceBreach must be usable: block={:?} unmatched={:?} amb={:?}",
            resp.block_reason, resp.unmatched_mods, resp.ambiguous_mods
        );
        assert_eq!(resp.unmatched_mods, Vec::<String>::new());
        assert_eq!(resp.ambiguous_mods.len(), 0);
        let Some(breach_affix) = resp
            .matched_affixes
            .iter()
            .find(|a| a.mod_id == "EssenceBreach")
        else {
            panic!("EssenceBreach must be matched");
        };
        assert_eq!(breach_affix.provenance, Provenance::Fractured);
        assert_eq!(breach_affix.rolled_values, vec![20]);
        let Some(starting) = resp.starting_item else {
            panic!("starting_item must be present");
        };
        assert!(validate_current_item_roll_bounds(&starting, &dto).is_ok());
    }

    #[test]
    fn p2_2_sanctified_and_catalysed_max_roll_134_q65_passes_validation() {
        let cat = CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingBreach".to_owned(),
                name_en: "Breach Ring".to_owned(),
                name_ru: Some("Кольцо Разлома".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: vec!["+25% to Maximum Quality".to_owned()],
                implicit_mods_ru: Vec::new(),
            }],
            mods: vec![poe2_data::ModRecord {
                id: "IncreasedLifeHigh".to_owned(),
                name_en: "Rapturous".to_owned(),
                name_ru: Some("Восторженный".to_owned()),
                generation_type: 1,
                domain: 1,
                level: 75,
                families: vec!["IncreasedLife".to_owned()],
                tags: vec!["life".to_owned()],
                spawn_weights: vec![poe2_data::SpawnWeightRule {
                    tag_id: "ring".to_owned(),
                    weight: 1000,
                }],
                stats: vec![ModStatBound {
                    stat_id: "base_maximum_life".to_owned(),
                    min: 100,
                    max: 134,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            }],
            ..CatalogData::default()
        };
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        let life_mg = dto.families[0].mod_group;

        // base_max = 134, sanctify = 1.22 -> 163, quality = 65% -> 163 * 1.65 = 268.95 -> round 269 + 1 = 270.
        assert_eq!(effective_roll_bounds(100, 134, true, Some(65)).1, 270);

        let mk_item = |rolled: i32| CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(dto.bases[0].base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: life_mg,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(rolled),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Prefix),
            }],
            corrupted: true,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 65,
            catalyst_type: Some(CatalystKind::Life),
            augment_socket_slots: None,
            lock_seed: None,
        };
        assert!(
            validate_current_item_roll_bounds(&mk_item(270), &dto).is_ok(),
            "base_max=134 with Sanctification (1.22) + 65% catalyst => 270 MUST pass validation"
        );
        assert!(
            validate_current_item_roll_bounds(&mk_item(271), &dto).is_err(),
            "271 exceeds Sanctified + 65% catalyst ceiling (270)"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_2_sanctification_exact_roll_interval_unscales_catalysed_affix() {
        let cat = CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingIron".to_owned(),
                name_en: "Iron Ring".to_owned(),
                name_ru: Some("Железное кольцо".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: Vec::new(),
                implicit_mods_ru: Vec::new(),
            }],
            mods: vec![poe2_data::ModRecord {
                id: "IncreasedLife1".to_owned(),
                name_en: "Vigorous".to_owned(),
                name_ru: Some("Энергичный".to_owned()),
                generation_type: 1,
                domain: 1,
                level: 75,
                families: vec!["IncreasedLife".to_owned()],
                tags: vec!["life".to_owned()],
                spawn_weights: vec![poe2_data::SpawnWeightRule {
                    tag_id: "ring".to_owned(),
                    weight: 1000,
                }],
                stats: vec![ModStatBound {
                    stat_id: "base_maximum_life".to_owned(),
                    min: 90,
                    max: 100,
                }],
                is_essence_only: false,
                spawn_level_override: 0,
            }],
            ..CatalogData::default()
        };
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let life_mg = dto.families[0].mod_group;

        // Life base 90 displayed as 108 at +20% Life catalyst, targeting Sanctification >= 110.
        let current_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: life_mg,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(108),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Prefix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 20,
            catalyst_type: Some(CatalystKind::Life),
            augment_socket_slots: None,
            lock_seed: None,
        };
        let mut req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        req.item_class = Some("Ring".to_owned());
        req.allowed_base_ids = vec![base_id];
        req.ilvl = 82;
        req.auto_base = false;
        req.auto_ilvl = false;
        req.required = vec![SolveModReqInput {
            mod_group: life_mg,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: Some(110),
            allow_essence_equivalents: false,
        }];
        req.keep_base = false;
        req.allow_sanctification = true;
        req.allow_catalysing = true;
        req.allow_desecration = false;
        req.allow_essences = false;
        req.allow_fracturing = false;
        req.allow_whittling = false;
        req.current_item = Some(current_item);

        let thresholds = collect_roll_thresholds(&req, &dto);
        let Some(ts) = thresholds.get(&life_mg) else {
            panic!("roll_thresholds must contain life_mg");
        };
        assert!(
            ts.contains(&91),
            "catalysed Life 108 (base 90 in 90..=100) must split singleton bucket [90, 90] via threshold 91, got {ts:?}"
        );

        let (pool, cfg) =
            build_solve_inputs_for_base_at_ilvl(&req, base_id, Some(82), &cat, &[], &prices, &dto)
                .unwrap();
        let Some(exact_spec) = pool
            .sanctify_targets
            .iter()
            .find(|st| st.mod_group == life_mg && st.roll_class_range == Some((0, 90, 90)))
        else {
            panic!("sanctify_targets must register exact singleton bucket (0, 90, 90)");
        };
        let exact_hit_prob = sanctify_hit_probability(90, 90, exact_spec.target_min_roll, None);
        let whole_tier_prob = sanctify_hit_probability(90, 100, exact_spec.target_min_roll, None);
        assert!(
            (exact_hit_prob - 1.0 / 45.0).abs() < 1e-9,
            "exact base roll 90 -> >=110 hit prob must be 1/45 (~2.22%), got {exact_hit_prob}"
        );
        assert!(
            (whole_tier_prob - 0.157_575_757_575_757_56).abs() < 1e-6,
            "whole-tier average sanity check (~15.76%), got {whole_tier_prob}"
        );

        // Verify the solved graph's starting state has Sanctify hit probability ~2.22% (NOT 15.76%).
        let solved = poe2_solver::solve_wand_craft_with_policies(&pool, &cfg, None).unwrap();
        let Some(start_u32) = solved.built.lookup_canonical_state_with_quality(
            pool.current_item.unwrap(),
            &pool.current_item_affixes,
            true,
        ) else {
            panic!("pre-catalyzed start state must exist");
        };
        let start = start_u32 as usize;
        let (a0, a1) = solved.built.graph.state_action_range(start);
        let Some(sanc_act) = ((a0 as usize)..(a1 as usize)).find(|&ai| {
            solved
                .built
                .action_id(ai)
                .is_some_and(|id| id == "sanctify_divine")
        }) else {
            panic!("start state must expose sanctify_divine");
        };
        let act_ref = &solved.built.graph.actions[sanc_act];
        let outs = &solved.built.graph.outcomes
            [act_ref.outcome_start as usize..act_ref.outcome_end as usize];
        let total_w: f64 = outs.iter().map(|o| o.weight).sum();
        let goal_prob: f64 = outs
            .iter()
            .filter(|o| solved.built.graph.is_goal[o.next_state as usize])
            .map(|o| o.weight)
            .sum::<f64>()
            / total_w;
        assert!(
            (goal_prob - 1.0 / 45.0).abs() < 1e-9,
            "Sanctify transition from catalysed Life 108 (base 90) must have ~2.22% hit prob, NOT 15.76%, got {goal_prob}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_3_well_of_souls_reveal_next_item_scales_catalysed_roll_and_preserves_threshold() {
        let cat = CatalogData {
            base_items: vec![poe2_data::BaseItemRecord {
                id: "Metadata/Items/Rings/RingIron".to_owned(),
                name_en: "Iron Ring".to_owned(),
                name_ru: Some("Железное кольцо".to_owned()),
                item_class_id: "Ring".to_owned(),
                inherits_from: String::new(),
                drop_level: 1,
                mod_domain: 1,
                tags: vec!["ring".to_owned(), "default".to_owned()],
                dds_icon: None,
                implicit_mods_en: Vec::new(),
                implicit_mods_ru: Vec::new(),
            }],
            mods: vec![
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Энергичный".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 75,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "FireResist1".to_owned(),
                    name_en: "of the Salamander".to_owned(),
                    name_ru: Some("саламандры".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 75,
                    families: vec!["FireResistance".to_owned()],
                    tags: vec![
                        "elemental".to_owned(),
                        "fire".to_owned(),
                        "resistance".to_owned(),
                    ],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![ModStatBound {
                        stat_id: "base_fire_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 40,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            ..CatalogData::default()
        };
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &cat, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let life_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_life")
            .unwrap()
            .mod_group;
        let fire_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_fire_damage_resistance_%")
            .unwrap()
            .mod_group;

        // +20% Life Ring with Fire Res Suffix and PendingDesecrate Prefix.
        let live_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: fire_mg,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(35),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: poe2_core::BoneTier::Preserved,
                        lich: poe2_core::LichTarget::None,
                    },
                    slot: Some(AffixSlot::Prefix),
                },
            ],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 20,
            catalyst_type: Some(CatalystKind::Life),
            augment_socket_slots: None,
            lock_seed: None,
        };
        let mut solve_req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        solve_req.item_class = Some("Ring".to_owned());
        solve_req.allowed_base_ids = vec![base_id];
        solve_req.ilvl = 82;
        solve_req.auto_base = false;
        solve_req.auto_ilvl = false;
        solve_req.required = vec![
            SolveModReqInput {
                mod_group: life_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(95),
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: fire_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];
        solve_req.keep_base = true;
        solve_req.allow_desecration = true;
        solve_req.allow_catalysing = true;
        solve_req.allow_essences = false;
        solve_req.allow_fracturing = false;
        solve_req.allow_whittling = false;
        solve_req.current_item = Some(live_item.clone());

        // Well of Souls offers base Life 100 (90..=100) on the +20% Life Ring.
        let cop_resp = evaluate_copilot_step(
            &CopilotStepRequest {
                solve_request: solve_req.clone(),
                live_item,
                desecration_choices: vec![DesecrationOfferInput {
                    mod_group: life_mg,
                    tier: 1,
                    rolled_value: Some(100),
                }],
                cached_solve_id: None,
                strategy_kind: Some(StrategyKind::Cheapest),
            },
            &cat,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let Some(rank) = cop_resp
            .desecration_rankings
            .iter()
            .find(|r| r.mod_group == life_mg)
        else {
            panic!("desecration_rankings must include Life choice");
        };
        assert!(
            rank.is_goal,
            "base Life 100 (>= 95) + FireRes must be recognized as goal"
        );
        let Some(next_item) = rank.next_item.as_ref() else {
            panic!("Well of Souls choice must synthesize next_item");
        };
        assert_eq!(next_item.quality, 20);
        assert_eq!(next_item.catalyst_type, Some(CatalystKind::Life));
        let Some(revealed_life) = next_item.affixes.iter().find(|a| a.mod_group == life_mg) else {
            panic!("next_item must contain revealed Life affix");
        };
        assert_eq!(
            revealed_life.rolled_value,
            Some(120),
            "Well of Souls Reveal of base Life 100 on +20% Life ring must produce displayed 120 in next_item"
        );

        // Next Copilot lookup with `next_item` must unscale 120 -> 100 and preserve achieved goal!
        let next_cop = evaluate_copilot_step(
            &CopilotStepRequest {
                solve_request: solve_req,
                live_item: next_item.clone(),
                desecration_choices: Vec::new(),
                cached_solve_id: None,
                strategy_kind: Some(StrategyKind::Cheapest),
            },
            &cat,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        assert!(
            next_cop.done,
            "subsequent Copilot lookup on revealed next_item (displayed 120 at +20% -> base 100 >= 95) must preserve achieved threshold and report done=true"
        );
    }

    #[test]
    fn encode_current_item_normalizes_augment_socket_slots() {
        let item = CurrentItemInput {
            rarity: Rarity::Normal,
            affixes: Vec::new(),
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            augment_socket_slots: Some(vec![SandboxSocketSlot::Astrid]),
            quality: 0,
            catalyst_type: None,
            corrupted: false,
            mirrored: false,
            base_id: None,
            ilvl: None,
            lock_seed: None,
        };
        let Ok((Some(key), _defs)) = encode_current_item(
            &item,
            "Wand",
            "Жезл",
            None,
            &[],
            &HashMap::new(),
            RuleProfile::Patch05,
            false,
        ) else {
            panic!("Wand supports Astrid socket via augment_socket_slots");
        };
        assert_eq!(
            key.flags().augment_socket_state(),
            AugmentSocketState::AstridSocketed,
            "encode_current_item must set AstridSocketed from augment_socket_slots"
        );

        let Err(err) = encode_current_item(
            &item,
            "Ring",
            "Кольцо",
            None,
            &[],
            &HashMap::new(),
            RuleProfile::Patch05,
            false,
        ) else {
            panic!("Ring does not support augment sockets");
        };
        assert!(
            matches!(err, AppError::BadRequest(_)),
            "expected BadRequest for Ring with Astrid socket"
        );
    }
}

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use poe2_core::{
    AffixDef, AffixGroupReq, AffixId, AffixSlot, GoalSpec, ItemFlags, ItemKey, ModLineKind,
    ModRequirement, ParsedClipboardItem, Provenance, Rarity, parse_clipboard_item,
};
use poe2_data::{
    BaseItemRecord, CatalogData, ModRecord, ModStatBound, ResolvedWeight, WeightConfidence,
    WeightEntry, calibrated_tier_weight, clean_ggg_ru_text, dds_path_to_png_filename,
    is_craftable_base_item, resolve_effective_weight,
};
use poe2_market::MarketPrices;
use poe2_solver::{
    CraftCurrency, CraftPool, CraftSolveConfig, CurrencyPriceTable, EntryBaseKind, EntryBaseOffer,
    EssenceMode, EssenceSpec, ModFamilySpec, ModTierSpec, StartingAffixSpec,
};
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
    pub white_base_div_est: f64,
    pub clipboard_aliases: &'static [&'static str],
}

const JAWBONE_KEYS: &[&str] = &["preserved-jawbone", "gnawed-jawbone", "ancient-jawbone"];
const RIB_KEYS: &[&str] = &["preserved-rib", "gnawed-rib", "ancient-rib"];
const COLLARBONE_KEYS: &[&str] = &[
    "preserved-collarbone",
    "gnawed-collarbone",
    "ancient-collarbone",
];

/// All 16 supported craftable `PoE` 2 item classes mapped to live `ItemClasses.datc64` IDs,
/// Trade2 categories, Abyssal Bone types, and EN/RU localization.
pub const ITEM_CLASS_SPECS: &[ItemClassSpec] = &[
    ItemClassSpec {
        id: "Wand",
        name_en: "Wands",
        name_ru: "Жезлы",
        trade_category: "weapon.wand",
        primary_base_tag: "wand",
        abyssal_bone_keys: JAWBONE_KEYS,
        white_base_div_est: 0.25,
        clipboard_aliases: &["Wand", "Wands", "Жезл", "Жезлы"],
    },
    ItemClassSpec {
        id: "Staff",
        name_en: "Staves",
        name_ru: "Посохи",
        trade_category: "weapon.staff",
        primary_base_tag: "staff",
        abyssal_bone_keys: JAWBONE_KEYS,
        white_base_div_est: 0.2,
        clipboard_aliases: &["Staff", "Staves", "Посох", "Посохи"],
    },
    ItemClassSpec {
        id: "Sceptre",
        name_en: "Sceptres",
        name_ru: "Скипетры",
        trade_category: "weapon.sceptre",
        primary_base_tag: "sceptre",
        abyssal_bone_keys: JAWBONE_KEYS,
        white_base_div_est: 0.2,
        clipboard_aliases: &["Sceptre", "Sceptres", "Скипетр", "Скипетры"],
    },
    ItemClassSpec {
        id: "Focus",
        name_en: "Foci",
        name_ru: "Фокусы",
        trade_category: "armour.focus",
        primary_base_tag: "focus",
        abyssal_bone_keys: RIB_KEYS,
        white_base_div_est: 0.2,
        clipboard_aliases: &["Focus", "Foci", "Фокус", "Фокусы"],
    },
    ItemClassSpec {
        id: "Ring",
        name_en: "Rings",
        name_ru: "Кольца",
        trade_category: "accessory.ring",
        primary_base_tag: "ring",
        abyssal_bone_keys: COLLARBONE_KEYS,
        white_base_div_est: 0.25,
        clipboard_aliases: &["Ring", "Rings", "Кольцо", "Кольца"],
    },
    ItemClassSpec {
        id: "Amulet",
        name_en: "Amulets",
        name_ru: "Амулеты",
        trade_category: "accessory.amulet",
        primary_base_tag: "amulet",
        abyssal_bone_keys: COLLARBONE_KEYS,
        white_base_div_est: 0.25,
        clipboard_aliases: &["Amulet", "Amulets", "Амулет", "Амулеты"],
    },
    ItemClassSpec {
        id: "Belt",
        name_en: "Belts",
        name_ru: "Пояса",
        trade_category: "accessory.belt",
        primary_base_tag: "belt",
        abyssal_bone_keys: COLLARBONE_KEYS,
        white_base_div_est: 0.15,
        clipboard_aliases: &["Belt", "Belts", "Пояс", "Пояса"],
    },
    ItemClassSpec {
        id: "Bow",
        name_en: "Bows",
        name_ru: "Луки",
        trade_category: "weapon.bow",
        primary_base_tag: "bow",
        abyssal_bone_keys: JAWBONE_KEYS,
        white_base_div_est: 0.25,
        clipboard_aliases: &["Bow", "Bows", "Лук", "Луки"],
    },
    ItemClassSpec {
        id: "Crossbow",
        name_en: "Crossbows",
        name_ru: "Арбалеты",
        trade_category: "weapon.crossbow",
        primary_base_tag: "crossbow",
        abyssal_bone_keys: JAWBONE_KEYS,
        white_base_div_est: 0.2,
        clipboard_aliases: &["Crossbow", "Crossbows", "Арбалет", "Арбалеты"],
    },
    ItemClassSpec {
        id: "Warstaff",
        name_en: "Quarterstaves",
        name_ru: "Боевые посохи",
        trade_category: "weapon.warstaff",
        primary_base_tag: "warstaff",
        abyssal_bone_keys: JAWBONE_KEYS,
        white_base_div_est: 0.2,
        clipboard_aliases: &[
            "Warstaff",
            "Quarterstaff",
            "Quarterstaves",
            "Боевой посох",
            "Боевые посохи",
        ],
    },
    ItemClassSpec {
        id: "Helmet",
        name_en: "Helmets",
        name_ru: "Шлемы",
        trade_category: "armour.helmet",
        primary_base_tag: "helmet",
        abyssal_bone_keys: RIB_KEYS,
        white_base_div_est: 0.15,
        clipboard_aliases: &["Helmet", "Helmets", "Шлем", "Шлемы"],
    },
    ItemClassSpec {
        id: "Body Armour",
        name_en: "Body Armours",
        name_ru: "Доспехи",
        trade_category: "armour.chest",
        primary_base_tag: "body_armour",
        abyssal_bone_keys: RIB_KEYS,
        white_base_div_est: 0.25,
        clipboard_aliases: &[
            "Body Armour",
            "Body Armours",
            "Доспех",
            "Доспехи",
            "Нательные доспехи",
        ],
    },
    ItemClassSpec {
        id: "Gloves",
        name_en: "Gloves",
        name_ru: "Перчатки",
        trade_category: "armour.gloves",
        primary_base_tag: "gloves",
        abyssal_bone_keys: RIB_KEYS,
        white_base_div_est: 0.15,
        clipboard_aliases: &["Gloves", "Перчатки"],
    },
    ItemClassSpec {
        id: "Boots",
        name_en: "Boots",
        name_ru: "Сапоги",
        trade_category: "armour.boots",
        primary_base_tag: "boots",
        abyssal_bone_keys: RIB_KEYS,
        white_base_div_est: 0.15,
        clipboard_aliases: &["Boots", "Сапоги", "Обувь"],
    },
    ItemClassSpec {
        id: "Quiver",
        name_en: "Quivers",
        name_ru: "Колчаны",
        trade_category: "armour.quiver",
        primary_base_tag: "quiver",
        abyssal_bone_keys: JAWBONE_KEYS,
        white_base_div_est: 0.2,
        clipboard_aliases: &["Quiver", "Quivers", "Колчан", "Колчаны"],
    },
    ItemClassSpec {
        id: "Shield",
        name_en: "Shields",
        name_ru: "Щиты",
        trade_category: "armour.shield",
        primary_base_tag: "shield",
        abyssal_bone_keys: RIB_KEYS,
        white_base_div_est: 0.15,
        clipboard_aliases: &["Shield", "Shields", "Щит", "Щиты"],
    },
];

/// Looks up a craftable item class specification by canonical ID, English/Russian name, or alias.
#[must_use]
pub fn find_item_class_spec(raw: &str) -> Option<&'static ItemClassSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    ITEM_CLASS_SPECS.iter().find(|s| {
        s.id.eq_ignore_ascii_case(trimmed)
            || s.name_en.eq_ignore_ascii_case(trimmed)
            || s.name_ru.eq_ignore_ascii_case(trimmed)
            || s.clipboard_aliases
                .iter()
                .any(|a| a.eq_ignore_ascii_case(trimmed))
    })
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
    pub is_essence_only: bool,
    pub essence_name_en: Option<String>,
    pub essence_name_ru: Option<String>,
    pub primary_base_tag: String,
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
    pub primary_stat_id: String,
    pub tiers: Vec<WandModTierDto>,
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
}

/// `K-of-N` optional group requirement from the UI.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SolveGroupReqInput {
    pub required_count: u8,
    pub requirements: Vec<SolveModReqInput>,
}

/// Custom entry base offer supplied by the user (or substituted from Trade2 preview).
#[derive(Clone, Debug, Serialize, Deserialize)]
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
}

/// Optional starting item state (e.g. from `Ctrl+C` clipboard parser).
#[derive(Clone, Debug, Serialize, Deserialize)]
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
}

/// Request body for `POST /api/solve`.
#[derive(Clone, Debug, Serialize, Deserialize)]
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
    #[serde(default = "default_budget_div")]
    pub budget: f64,
    #[serde(default = "default_budget_unit")]
    pub budget_unit: String,
    #[serde(default)]
    pub trade_time_penalty: f64,
    #[serde(default = "default_sensitivity_pct")]
    pub sensitivity_pct: f64,
    #[serde(default)]
    pub salvage_good_miss_ex: f64,
    #[serde(default = "default_true")]
    pub allow_homogenising: bool,
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
    #[serde(default = "default_mc_rollouts")]
    pub mc_rollouts: usize,
    #[serde(default = "default_max_states")]
    pub max_states: usize,
}

const fn default_true() -> bool {
    true
}
const fn default_ilvl() -> u8 {
    82
}
const fn default_budget_div() -> f64 {
    25.0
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
    6_000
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
            _ => 0,
        };
        mask |= bit;
    }
    mask
}

/// Canonicalizes a currency display name into the normalized market key format.
#[must_use]
pub fn normalize_currency_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut last_dash = true;
    for ch in raw.chars() {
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
    let suffix = if stripped.ends_with("_+%") || stripped.ends_with("_%") {
        " (%)"
    } else if stripped.ends_with("_+") {
        " (+)"
    } else {
        ""
    };
    let core = stripped
        .trim_end_matches("_+%")
        .trim_end_matches("_%")
        .trim_end_matches("_+");
    let words: Vec<String> = core
        .split('_')
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "%" => "%".to_owned(),
            "to" | "of" | "as" | "on" | "per" | "with" | "while" | "in" | "for" | "and" => {
                w.to_owned()
            }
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

/// Returns human-readable `(EN, RU)` labels for a mod series based on its primary stats.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn stat_series_labels(
    stats: &[ModStatBound],
    fallback_en: &str,
    fallback_ru: &str,
) -> (String, String) {
    let ids: Vec<&str> = stats.iter().map(|s| s.stat_id.as_str()).collect();
    if ids.len() >= 2 {
        if ids.contains(&"spell_damage_+%") && ids.contains(&"base_maximum_mana") {
            return (
                "Increased Spell Damage & Maximum Mana".to_owned(),
                "Урон от чар и Максимум маны".to_owned(),
            );
        }
        if ids.contains(&"minion_damage_+%") && ids.contains(&"spell_damage_+%") {
            return (
                "Increased Spell & Minion Damage".to_owned(),
                "Урон от чар и урон приспешников".to_owned(),
            );
        }
        if ids.contains(&"light_radius_+%") && ids.contains(&"mana_regeneration_rate_+%") {
            return (
                "Mana Regeneration & Light Radius".to_owned(),
                "Регенерация маны и радиус обзора".to_owned(),
            );
        }
        if ids.contains(&"base_maximum_mana") && ids.contains(&"spell_skill_gem_level_+") {
            return (
                "+Level of Spell Skills & Maximum Mana".to_owned(),
                "+Уровень умений чар и Максимум маны".to_owned(),
            );
        }
        if ids.contains(&"base_cast_speed_+%")
            && ids.contains(&"non_skill_base_elemental_damage_%_to_gain_as_cold")
        {
            return (
                "Cast Speed & Extra Cold Elemental Damage".to_owned(),
                "Скорость чар и доп. урон холодом от стихий".to_owned(),
            );
        }
    }
    if let Some(&first) = ids.first() {
        let known: Option<(&str, &str)> = match first {
            "spell_damage_+%" => Some(("Increased Spell Damage", "Увеличение урона от чар")),
            "spell_damage_+%_with_spells_that_cost_life" => Some((
                "Increased Damage with Life-Cost Spells",
                "Урон чар, расходующих здоровье",
            )),
            "spell_physical_damage_+%" => Some((
                "Increased Physical Spell Damage",
                "Увеличение урона от физ. чар",
            )),
            "lightning_damage_+%" => {
                Some(("Increased Lightning Damage", "Увеличение урона от молнии"))
            }
            "cold_damage_+%" => Some(("Increased Cold Damage", "Увеличение урона от холода")),
            "fire_damage_+%" => Some(("Increased Fire Damage", "Увеличение урона от огня")),
            "chaos_damage_+%" => Some(("Increased Chaos Damage", "Увеличение урона от хаоса")),
            "physical_damage_+%" | "local_physical_damage_+%" => {
                Some(("Increased Physical Damage", "Увеличение физического урона"))
            }
            "elemental_damage_+%" => {
                Some(("Increased Elemental Damage", "Увеличение урона от стихий"))
            }
            "minion_damage_+%" => {
                Some(("Increased Minion Damage", "Увеличение урона приспешников"))
            }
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
            "local_critical_strike_chance" => {
                Some(("Critical Hit Chance", "Шанс критического удара"))
            }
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
            "base_skill_cost_life_instead_of_mana_%" | "spells_cost_life_instead_of_mana_%" => {
                Some((
                    "Spell Costs Converted to Life",
                    "Часть затрат чар за счёт здоровья",
                ))
            }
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
            "gain_%_damage_as_extra_cold_damage"
            | "non_skill_base_all_damage_%_to_gain_as_cold" => {
                Some(("Gain % Damage as Extra Cold", "Доп. урон холодом от урона"))
            }
            "non_skill_base_elemental_damage_%_to_gain_as_cold" => Some((
                "Gain % Elemental Damage as Extra Cold",
                "Доп. урон холодом от стихийного урона",
            )),
            "gain_%_damage_as_extra_fire_damage"
            | "non_skill_base_all_damage_%_to_gain_as_fire" => {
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
            "armour_break_amount_+%" => {
                Some(("Increased Armour Break", "Увеличение разрушения брони"))
            }
            "armour_break_equal_to_%_physical_damage_dealt_on_critical_strike_with_spells" => {
                Some((
                    "Break Armour on Spell Critical Hit",
                    "Разрушение брони от крит. удара чарами",
                ))
            }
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
            "local_cold_penetration_%" => {
                Some(("Cold Penetration", "Пробивание сопротивления холоду"))
            }
            "local_fire_penetration_%" => {
                Some(("Fire Penetration", "Пробивание сопротивления огню"))
            }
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
        };
        if let Some((en, ru)) = known {
            return (en.to_owned(), ru.to_owned());
        }
        let pretty = humanize_stat_id(first);
        let clean_en = fallback_en.trim();
        let clean_ru = clean_ggg_ru_text(fallback_ru);
        let en = if clean_en.is_empty() {
            pretty.clone()
        } else {
            format!("{pretty} ({clean_en})")
        };
        let ru = if clean_ru.is_empty() {
            pretty
        } else {
            clean_ru
        };
        return (en, ru);
    }
    let clean_ru = clean_ggg_ru_text(fallback_ru);
    (
        fallback_en.trim().to_owned(),
        if clean_ru.is_empty() {
            fallback_en.trim().to_owned()
        } else {
            clean_ru
        },
    )
}

fn format_roll_summary(stats: &[ModStatBound]) -> String {
    stats
        .iter()
        .map(|s| {
            let range = if s.min == s.max {
                format!("{}", s.min)
            } else {
                format!("{}–{}", s.min, s.max)
            };
            if s.stat_id.ends_with("+%") {
                format!("{range}%")
            } else if s.stat_id.ends_with("_+") {
                format!("+{range}")
            } else {
                range
            }
        })
        .collect::<Vec<_>>()
        .join(" / ")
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
    bases.sort_by(|a, b| {
        a.drop_level
            .cmp(&b.drop_level)
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut seen_names = HashSet::with_capacity(bases.len());
    bases.retain(|b| seen_names.insert(b.name_en.trim().to_ascii_lowercase()));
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
    em.target_item_classes
        .iter()
        .any(|c| c.eq_ignore_ascii_case(item_class_id))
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

    // Deduplicate unique base tag slices once so multi-base classes check eligibility in O(unique_tag_sets).
    let mut unique_tag_sets: Vec<&[String]> = Vec::new();
    for b in &raw_bases {
        if !unique_tag_sets.contains(&b.tags.as_slice()) {
            unique_tag_sets.push(&b.tags);
        }
    }

    // Group eligible class mods into `(slot, primary_family, stat_sig)` series.
    let mut grouped: BTreeMap<(u8, String, String), Vec<&ModRecord>> = BTreeMap::new();
    for m in &catalog.mods {
        if m.domain != DOMAIN_ITEM && m.domain != DOMAIN_UNVEILED {
            continue;
        }
        if m.generation_type != GEN_PREFIX && m.generation_type != GEN_SUFFIX {
            continue;
        }

        let ess_match = is_class_essence_mod(catalog, spec.id, &m.id);
        let eligible_any_base = if ess_match.is_some() {
            true
        } else if m.is_essence_only {
            false
        } else if unique_tag_sets.is_empty() {
            resolve_item_mod_weight(m, &generic_class_tags, weights).is_eligible()
        } else {
            unique_tag_sets
                .iter()
                .any(|tags| resolve_item_mod_weight(m, tags, weights).is_eligible())
        };
        if !eligible_any_base {
            continue;
        }

        let slot_ord = u8::from(m.generation_type != GEN_PREFIX);
        let key = (slot_ord, primary_family_of(m), stat_signature_of(m));
        grouped.entry(key).or_default().push(m);
    }

    // Assign deterministic exclusion group IDs across ALL declared `ModRecord.families`
    // (so hybrid mods like `HybridSpellAndMinionDamage` properly exclude BOTH families).
    let mut excl_ids: HashMap<(u8, String), u16> = HashMap::new();
    let mut next_excl = 10u16;
    let mut next_mod_group = 100u16;
    let mut unknown_weight_tiers = 0usize;
    let mut families = Vec::with_capacity(grouped.len());

    for ((slot_ord, primary_fam, stat_sig), mut mods) in grouped {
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

        // Sort descending so Tier 1 = strongest mod in series.
        mods.sort_by(|a, b| {
            let a_max = a.stats.first().map_or(0, |s| s.max);
            let b_max = b.stats.first().map_or(0, |s| s.max);
            b_max
                .cmp(&a_max)
                .then_with(|| b.level.cmp(&a.level))
                .then_with(|| a.id.cmp(&b.id))
        });

        let slot = if slot_ord == 0 {
            AffixSlot::Prefix
        } else {
            AffixSlot::Suffix
        };
        let rep = mods[0];
        let rep_ru = rep.name_ru.as_deref().unwrap_or(&rep.name_en);
        let (label_en, label_ru) = stat_series_labels(&rep.stats, &rep.name_en, rep_ru);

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

        let mut tiers = Vec::with_capacity(mods.len());
        for (idx, m) in mods.iter().enumerate() {
            let tier_num = (idx + 1).min(usize::from(u8::MAX)) as u8;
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
                    // Eligible on a specific base (e.g. essence-only or restricted base).
                    let w = if m.is_essence_only {
                        0.0
                    } else {
                        unknown_weight_tiers += 1;
                        calibrated_tier_weight(m, &mods)
                    };
                    (
                        w,
                        if m.is_essence_only {
                            "essence_only".to_owned()
                        } else {
                            "calibrated_curve".to_owned()
                        },
                        WeightConfidence::CalibratedEstimate.as_str().to_owned(),
                        false,
                        !m.is_essence_only,
                    )
                }
            };
            let ess_names = is_class_essence_mod(catalog, spec.id, &m.id);
            let ilvl_req = u8::try_from(m.level.clamp(1, i32::from(u8::MAX))).unwrap_or(1);
            tiers.push(WandModTierDto {
                tier: tier_num,
                mod_id: m.id.clone(),
                name_en: m.name_en.clone(),
                name_ru: m
                    .name_ru
                    .as_deref()
                    .map(clean_ggg_ru_text)
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| m.name_en.clone()),
                ilvl_req,
                stats: m.stats.clone(),
                roll_summary: format_roll_summary(&m.stats),
                weight,
                weight_source: source,
                weight_confidence: confidence,
                manual_override,
                is_unknown_weight: is_unknown,
                is_desecrated: m.domain == DOMAIN_UNVEILED,
                is_essence_only: m.is_essence_only,
                essence_name_en: ess_names.as_ref().map(|(en, _)| en.clone()),
                essence_name_ru: ess_names
                    .map(|(_, ru)| clean_ggg_ru_text(&ru))
                    .filter(|s| !s.is_empty()),
                primary_base_tag: spec.primary_base_tag.to_owned(),
            });
        }

        families.push(WandModFamilyDto {
            mod_group,
            exclusion_groups,
            family_key: format!("{primary_fam}:{stat_sig}"),
            label_en,
            label_ru,
            slot,
            tags: all_tags,
            is_desecrated,
            primary_stat_id: if rep.stats.len() > 1 {
                stat_sig
            } else {
                rep.stats
                    .first()
                    .map_or_else(|| rep.id.clone(), |s| s.stat_id.clone())
            },
            tiers,
        });
    }

    let currencies = build_currency_dtos(catalog, prices, data_dir);

    WandCatalogDto {
        item_class_id: spec.id.to_owned(),
        item_class_name_en: spec.name_en.to_owned(),
        item_class_name_ru: spec.name_ru.to_owned(),
        trade_category: spec.trade_category.to_owned(),
        bases,
        families,
        currencies,
        divine_to_exalted: prices.divine_to_exalted,
        unknown_weight_tiers,
    }
}

fn build_currency_dtos(
    catalog: &CatalogData,
    prices: &MarketPrices,
    data_dir: &Path,
) -> Vec<CatalogCurrencyDto> {
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    let div_rate = prices.divine_to_exalted.max(1.0);

    for c in &catalog.currencies {
        if c.is_gold || !is_relevant_crafting_currency(&c.name_en, &c.base_item_id) {
            continue;
        }
        let slug = normalize_currency_key(&c.name_en);
        if !seen_ids.insert(slug.clone()) {
            continue;
        }
        let price_ex = lookup_currency_price_ex(prices, &slug, &c.name_en).unwrap_or(0.0);
        let category = if c.base_item_id.contains("AbyssalBenchTicket")
            || c.name_en.contains("Jawbone")
            || c.name_en.contains("Collarbone")
            || c.name_en.contains("Rib")
        {
            "Abyss"
        } else {
            "Currency"
        };
        let name_ru = c
            .name_ru
            .as_deref()
            .map(clean_ggg_ru_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| c.name_en.clone());
        out.push(CatalogCurrencyDto {
            id: slug,
            base_item_id: c.base_item_id.clone(),
            name_en: c.name_en.clone(),
            name_ru,
            category: category.to_owned(),
            icon_file: existing_icon_filename(data_dir, c.dds_icon.as_deref()),
            price_ex,
            price_div: price_ex / div_rate,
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
        let price_ex = lookup_currency_price_ex(prices, &slug, &o.name_en).unwrap_or(0.0);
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
            price_div: price_ex / div_rate,
        });
    }

    for e in &catalog.essences {
        let slug = normalize_currency_key(&e.name_en);
        if !seen_ids.insert(slug.clone()) {
            continue;
        }
        let price_ex = lookup_currency_price_ex(prices, &slug, &e.name_en).unwrap_or(0.0);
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
            price_div: price_ex / div_rate,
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
        || lower.contains("hinekora")
        || lower.contains("mirror")
        || lower.contains("incursion")
        || lower.contains("cultivation")
        || lower.contains("siphoner")
        || lower.contains("infuser")
    {
        return false;
    }

    if base_item_id.starts_with("Metadata/Items/Currency/AbyssalBenchTicket") {
        return true;
    }

    matches!(
        lower.as_str(),
        "divine orb"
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
        "omen-of-homogenising-exaltation" => (1, 1),
        "omen-of-sinistral-exaltation" => (1, 2),
        "omen-of-dextral-exaltation" => (1, 3),
        "omen-of-greater-exaltation" => (1, 4),
        "omen-of-whittling" => (1, 5),
        "omen-of-sinistral-annulment" => (1, 6),
        "omen-of-dextral-annulment" => (1, 7),
        "omen-of-greater-annulment" => (1, 8),
        "omen-of-abyssal-echoes" => (1, 9),
        "omen-of-light" => (1, 10),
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
            "Essences" => (3, 100),
            _ => (4, 100),
        },
    }
}

/// Resolves an extracted PNG icon filename for a solver `PlanStep.action_id` for `item_class_id`.
#[must_use]
pub fn resolve_action_icon_for_class<S: std::hash::BuildHasher>(
    action_id: &str,
    item_class_id: &str,
    currency_icons: &HashMap<String, String, S>,
    best_base_icon: Option<&str>,
) -> Option<String> {
    if action_id.starts_with("buy_")
        || matches!(
            action_id,
            "enter_market" | "continue_current" | "restart" | "sell_and_restart"
        )
    {
        return best_base_icon.map(str::to_owned);
    }
    if let Some(ess_slug) = action_id.strip_prefix("essence_") {
        return currency_icons.get(ess_slug).cloned().or_else(|| {
            currency_icons
                .get(&normalize_currency_key(ess_slug))
                .cloned()
        });
    }
    let bone_slug = find_item_class_spec(item_class_id)
        .and_then(|s| s.abyssal_bone_keys.first().copied())
        .unwrap_or("preserved-jawbone");
    let slug = match action_id {
        "transmute" => Some("orb-of-transmutation"),
        "augment" => Some("orb-of-augmentation"),
        "regal" => Some("regal-orb"),
        "alchemy" | "alchemy_magic" => Some("orb-of-alchemy"),
        "exalt" => Some("exalted-orb"),
        "greater_exalt" => Some("greater-exalted-orb"),
        "perfect_exalt" => Some("perfect-exalted-orb"),
        "chaos" => Some("chaos-orb"),
        "whittling_chaos" => Some("omen-of-whittling"),
        "annul" => Some("orb-of-annulment"),
        "sinistral_annul" => Some("omen-of-sinistral-annulment"),
        "dextral_annul" => Some("omen-of-dextral-annulment"),
        "fracturing_orb" => Some("fracturing-orb"),
        "divine" => Some("divine-orb"),
        "abyssal_desecration" | "resolve_desecration_roll" => Some(bone_slug),
        id if id.starts_with("sinistral_") => Some("omen-of-sinistral-exaltation"),
        id if id.starts_with("dextral_") => Some("omen-of-dextral-exaltation"),
        id if id.starts_with("greater_omen_") => Some("omen-of-greater-exaltation"),
        id if id.starts_with("homogenising_") => Some("omen-of-homogenising-exaltation"),
        _ => None,
    };
    slug.and_then(|s| currency_icons.get(s).cloned())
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
            _ => None,
        })
}

/// Converts normalized `MarketPrices` into solver `CurrencyPriceTable` (in Exalted Orbs)
/// using the Abyssal Bone currency matching `item_class_id`.
#[must_use]
pub fn market_to_price_table_for_class(
    prices: &MarketPrices,
    item_class_id: &str,
) -> CurrencyPriceTable {
    let spec = find_item_class_spec(item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    let def = CurrencyPriceTable::default();
    let get = |keys: &[&str], fallback: f64| -> f64 {
        for &k in keys {
            if let Some(v) = prices.price_in_exalted(k)
                && v.is_finite()
                && v > 0.0
            {
                return v;
            }
        }
        fallback
    };
    let div_rate = if prices.divine_to_exalted.is_finite() && prices.divine_to_exalted > 0.0 {
        prices.divine_to_exalted
    } else {
        def.divine_to_exalted
    };

    CurrencyPriceTable {
        divine_to_exalted: div_rate,
        transmute: get(&["transmute", "orb-of-transmutation"], def.transmute),
        augment: get(&["augment", "orb-of-augmentation"], def.augment),
        regal: get(&["regal", "regal-orb"], def.regal),
        alchemy: get(&["alchemy", "orb-of-alchemy"], def.alchemy),
        exalted: get(&["exalted", "exalted-orb"], def.exalted),
        greater_exalted: get(&["greater-exalted-orb"], def.greater_exalted),
        perfect_exalted: get(&["perfect-exalted-orb"], def.perfect_exalted),
        chaos: get(&["chaos", "chaos-orb"], def.chaos),
        annul: get(&["annul", "orb-of-annulment"], def.annul),
        divine: get(&["divine", "divine-orb"], div_rate),
        fracturing: get(&["fracturing-orb"], def.fracturing),
        omen_sinistral_exalt: get(&["omen-of-sinistral-exaltation"], def.omen_sinistral_exalt),
        omen_dextral_exalt: get(&["omen-of-dextral-exaltation"], def.omen_dextral_exalt),
        omen_greater_exalt: get(&["omen-of-greater-exaltation"], def.omen_greater_exalt),
        omen_homogenising_exalt: get(
            &["omen-of-homogenising-exaltation"],
            def.omen_homogenising_exalt,
        ),
        omen_sinistral_annul: get(&["omen-of-sinistral-annulment"], def.omen_sinistral_annul),
        omen_dextral_annul: get(&["omen-of-dextral-annulment"], def.omen_dextral_annul),
        omen_whittling: get(&["omen-of-whittling"], def.omen_whittling),
        abyssal_bone: get(spec.abyssal_bone_keys, def.abyssal_bone),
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
        CraftCurrency::Augment => "orb-of-augmentation",
        CraftCurrency::Regal => "regal-orb",
        CraftCurrency::Alchemy => "orb-of-alchemy",
        CraftCurrency::Exalted => "exalted-orb",
        CraftCurrency::GreaterExalted => "greater-exalted-orb",
        CraftCurrency::PerfectExalted => "perfect-exalted-orb",
        CraftCurrency::Chaos => "chaos-orb",
        CraftCurrency::Annul => "orb-of-annulment",
        CraftCurrency::Divine => "divine-orb",
        CraftCurrency::Fracturing => "fracturing-orb",
        CraftCurrency::OmenSinistralExalt => "omen-of-sinistral-exaltation",
        CraftCurrency::OmenDextralExalt => "omen-of-dextral-exaltation",
        CraftCurrency::OmenGreaterExalt => "omen-of-greater-exaltation",
        CraftCurrency::OmenHomogenisingExalt => "omen-of-homogenising-exaltation",
        CraftCurrency::OmenSinistralAnnul => "omen-of-sinistral-annulment",
        CraftCurrency::OmenDextralAnnul => "omen-of-dextral-annulment",
        CraftCurrency::OmenWhittling => "omen-of-whittling",
        CraftCurrency::AbyssalBone => "preserved-jawbone",
        CraftCurrency::Essence(_) => "essence",
        CraftCurrency::EntryBase(_) => "entry-base",
        CraftCurrency::SalvageCredit => "salvage-credit",
    }
}

/// Maps `CraftCurrency` to its class-appropriate slug (resolving Jawbone / Rib / Collarbone).
#[must_use]
pub fn craft_currency_slug_for_class(c: CraftCurrency, item_class_id: &str) -> &'static str {
    if c == CraftCurrency::AbyssalBone {
        let spec = find_item_class_spec(item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
        return spec
            .abyssal_bone_keys
            .first()
            .copied()
            .unwrap_or("preserved-jawbone");
    }
    craft_currency_slug(c)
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
    ids.truncate(4);
    if ids.is_empty() {
        let fallback = dto
            .bases
            .iter()
            .find(|b| !b.tags.iter().any(|t| t.starts_with("no_")))
            .or_else(|| dto.bases.first())
            .map_or(1, |b| b.base_id);
        ids.push(fallback);
    }
    ids
}

/// Builds a solver-ready [`CraftPool`] and [`CraftSolveConfig`] for one specific Wand base ID.
///
/// # Errors
/// Returns [`AppError::BadRequest`] if goal conditions, base selection, or budget are invalid.
#[allow(clippy::too_many_lines)]
pub fn build_solve_inputs_for_base(
    req: &SolveRequest,
    selected_base_id: u16,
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
    if !req.budget.is_finite() || req.budget <= 0.0 {
        return Err(AppError::BadRequest(
            "budget must be positive and finite".to_owned(),
        ));
    }

    let effective_ilvl = req
        .current_item
        .as_ref()
        .and_then(|c| c.ilvl)
        .unwrap_or(req.ilvl)
        .clamp(1, 100);

    let class_spec = find_item_class_spec(&dto.item_class_id).unwrap_or(&ITEM_CLASS_SPECS[0]);
    let selected_base_tags: Vec<String> = dto
        .bases
        .iter()
        .find(|b| b.base_id == selected_base_id)
        .map_or_else(
            || vec![class_spec.primary_base_tag.to_owned(), "default".to_owned()],
            |b| b.tags.clone(),
        );
    let selected_base_name_en = dto
        .bases
        .iter()
        .find(|b| b.base_id == selected_base_id)
        .map_or_else(|| class_spec.name_en.to_owned(), |b| b.name_en.clone());
    let selected_base_name_ru = dto
        .bases
        .iter()
        .find(|b| b.base_id == selected_base_id)
        .map_or_else(|| class_spec.name_ru.to_owned(), |b| b.name_ru.clone());

    let mod_by_id: HashMap<&str, &ModRecord> =
        catalog.mods.iter().map(|m| (m.id.as_str(), m)).collect();

    // Collect ALL unique per-family `min_roll_value` thresholds so distinct goal requirements on
    // the same family (e.g. required >= 80 and group >= 100) get exact multi-class roll buckets.
    let mut roll_thresholds: HashMap<u16, Vec<i32>> = HashMap::new();
    for r in &req.required {
        if let Some(min_val) = r.min_roll_value {
            roll_thresholds
                .entry(r.mod_group)
                .or_default()
                .push(min_val);
        }
    }
    for g in &req.groups {
        for r in &g.requirements {
            if let Some(min_val) = r.min_roll_value {
                roll_thresholds
                    .entry(r.mod_group)
                    .or_default()
                    .push(min_val);
            }
        }
    }
    for ts in roll_thresholds.values_mut() {
        ts.sort_unstable();
        ts.dedup();
    }

    // Build solver ModFamilySpec list using exact base-specific weights for `selected_base_tags`.
    let mut solver_families = Vec::with_capacity(dto.families.len());
    let mut mod_id_to_group_tier: HashMap<String, (u16, u8)> = HashMap::new();
    let mut split_families: HashSet<u16> = HashSet::new();

    for fam in &dto.families {
        let mut tiers = Vec::with_capacity(fam.tiers.len());
        let thresholds = roll_thresholds.get(&fam.mod_group).map(Vec::as_slice);
        let mut any_split = false;

        // Collect all raw ModRecords in this family once so `calibrated_tier_weight` matches DTO identically.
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
            let resolved = resolve_item_mod_weight(raw_mod, &selected_base_tags, weights);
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

            // Partition `[stat.min..=stat.max]` across ALL thresholds of this family (both ranged
            // and fixed-roll mods so impossible thresholds stay unreachable).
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
            });
        }

        if any_split {
            split_families.insert(fam.mod_group);
        }

        solver_families.push(ModFamilySpec {
            mod_group: fam.mod_group,
            exclusion_groups: fam.exclusion_groups.clone(),
            name_en: fam.label_en.clone(),
            name_ru: fam.label_ru.clone(),
            slot: fam.slot,
            tag_mask: tags_to_mask(&fam.tags),
            tiers,
        });
    }

    // Build Essences targeting mods for this item class, inspecting BOTH `mod_id` and
    // ALL `outcome_mod_ids` so multi-outcome essences preserve their class-specific mod.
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
        let price = lookup_currency_price_ex(prices, &slug, &ess.name_en)
            .filter(|p| p.is_finite() && *p > 0.0)
            .unwrap_or(if ess.is_perfect { 75.0 } else { 25.0 });

        // Collect ALL eligible outcomes for this Essence on this base into a SINGLE EssenceSpec so
        // multi-outcome Essences (e.g. `Essence of the Infinite` on Rings -> Str/Dex/Int) roll
        // uniformly across their valid targets instead of becoming separate guaranteed actions!
        // Essence applicability checks explicit non-`default` base-tag bans (e.g. `no_lightning_spell_mods`),
        // NOT `default = 0` (which Essence-only mods like `EssenceGlobalDefences1` have by design).
        let mut valid_targets: Vec<(u16, u8)> = Vec::new();
        for mid in candidate_mod_ids {
            let Some(&(target_group, target_tier)) = mod_id_to_group_tier.get(mid) else {
                continue;
            };
            if let Some(&raw_mod) = mod_by_id.get(mid)
                && is_essence_mod_banned_on_base(raw_mod, &selected_base_tags)
            {
                continue;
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
            mode: if ess.is_perfect {
                EssenceMode::ReplaceOnRare
            } else {
                EssenceMode::UpgradeMagicToRare
            },
            target_mod_group: primary_group,
            target_tier: primary_tier,
            alt_targets,
            target_roll_class: None,
            price,
        });
    }

    // Validate that every requested required mod can actually roll on this base / ilvl / roll bound
    // (or is already satisfied on `current_item`) instead of silently dropping requirements!
    validate_required_mods_on_base(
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

    // Build GoalSpec with exact per-requirement minimum roll class.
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
            .filter(|g| g.required_count > 0 && !g.requirements.is_empty())
            .map(|g| AffixGroupReq {
                required_count: g.required_count,
                requirements: g.requirements.iter().map(to_mod_req).collect(),
            })
            .collect(),
        allowed_bases: vec![selected_base_id],
    };

    let price_table = market_to_price_table_for_class(prices, class_spec.id);
    let div_rate = price_table.divine_to_exalted.max(1.0);

    // Always keep default baseline offers (White Base + reachable Fractured candidates)
    // and append any custom Trade2 offers that match this base & ilvl with server-classified rolls.
    let mut entry_bases = build_default_entry_offers(
        &selected_base_name_en,
        &selected_base_name_ru,
        effective_ilvl,
        dto,
        &solver_families,
        req,
        &split_families,
        &roll_thresholds,
        div_rate,
        class_spec.white_base_div_est,
    );
    for o in &req.entry_offers {
        if let Some(ref bn) = o.base_name
            && !bn.trim().is_empty()
            && !bn.trim().eq_ignore_ascii_case(&selected_base_name_en)
            && !bn.trim().eq_ignore_ascii_case(&selected_base_name_ru)
        {
            continue;
        }
        if let Some(lot_ilvl) = o.ilvl
            && lot_ilvl < effective_ilvl
        {
            continue;
        }
        let affixes: Vec<StartingAffixSpec> = o
            .affixes
            .iter()
            .map(|a| {
                let rc = if split_families.contains(&a.mod_group) {
                    if let (Some(rolled), Some(ts)) =
                        (a.rolled_value, roll_thresholds.get(&a.mod_group))
                    {
                        roll_class_for_value(rolled, ts)
                    } else {
                        a.roll_class
                    }
                } else {
                    0
                };
                StartingAffixSpec {
                    mod_group: a.mod_group,
                    tier: a.tier,
                    roll_class: rc,
                    provenance: a.provenance,
                }
            })
            .collect();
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
        });
    }

    // Encode optional current item (`Ctrl+C`) into `ItemKey` + `AffixDef` table with exact
    // `roll_class` against goal thresholds and multi-family exclusion validation.
    let (current_item, current_item_affixes) = if let Some(ref cur) = req.current_item {
        encode_current_item(cur, &solver_families, &roll_thresholds)?
    } else {
        (None, Vec::new())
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
        greater_exalt_min_ilvl: 35,
        perfect_exalt_min_ilvl: 50,
        allow_homogenising: req.allow_homogenising,
        allow_fracturing: req.allow_fracturing,
        allow_desecration: req.allow_desecration,
    };

    let budget_ex = if req.budget_unit.eq_ignore_ascii_case("ex") {
        req.budget
    } else {
        req.budget * div_rate
    };
    if !req.salvage_good_miss_ex.is_finite() || req.salvage_good_miss_ex < 0.0 {
        return Err(AppError::BadRequest(
            "salvage_good_miss_ex must be finite and non-negative".to_owned(),
        ));
    }
    let config = CraftSolveConfig {
        budget: budget_ex,
        budget_buckets: 80,
        trade_time_penalty: req.trade_time_penalty.max(0.0),
        max_states: req.max_states.clamp(256, 20_000),
        mc_rollouts: req.mc_rollouts.clamp(500, 30_000),
        mc_seed: 0x5EED_CAFE_1234_5678,
        sensitivity_pct: req.sensitivity_pct.clamp(0.0, 0.50),
        salvage_good_miss_ex: req.salvage_good_miss_ex.max(0.0),
        ..CraftSolveConfig::default()
    };

    Ok((pool, config))
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn validate_required_mods_on_base(
    req: &SolveRequest,
    effective_ilvl: u8,
    base_name_ru: &str,
    base_tags: &[String],
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    essences: &[EssenceSpec],
    mod_by_id: &HashMap<&str, &ModRecord>,
    weights: &[WeightEntry],
) -> Result<(), AppError> {
    for r in &req.required {
        let Some(fam) = dto.families.iter().find(|f| f.mod_group == r.mod_group) else {
            return Err(AppError::BadRequest(format!(
                "Запрошенный мод #{} не найден в текущем каталоге жезлов.",
                r.mod_group
            )));
        };
        let min_t = r.min_tier.max(1);
        let max_t = r.max_tier.max(min_t);

        // Already satisfied on `current_item` -> allowed even if base wouldn't roll it anew.
        let already_on_item = req.current_item.as_ref().is_some_and(|cur| {
            cur.affixes.iter().any(|a| {
                a.mod_group == r.mod_group
                    && a.tier >= min_t
                    && a.tier <= max_t
                    && r.min_roll_value
                        .is_none_or(|min_v| a.rolled_value.is_none_or(|v| v >= min_v))
            })
        });
        if already_on_item {
            continue;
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
            let is_base_forbidden = if let Some(&raw_mod) = mod_by_id.get(dto_tier.mod_id.as_str())
                && let ResolvedWeight::Forbidden { matched_tag } =
                    resolve_item_mod_weight(raw_mod, base_tags, weights)
            {
                forbidden_tag = Some(matched_tag);
                true
            } else {
                false
            };
            // If an Essence explicitly provides this mod on this base (already checked against
            // non-`default` base bans), allow it even when natural spawn weight has `default=0`!
            if is_base_forbidden && !has_essence_source {
                continue;
            }
            let Some(stier) = solver_fam.tiers.iter().find(|t| t.tier == dto_tier.tier) else {
                continue;
            };
            let has_source = has_essence_source
                || (!is_base_forbidden
                    && (stier.weight > 0.0
                        || (req.allow_desecration && stier.desecration_weight > 0.0)));
            if !has_source {
                continue;
            }
            if !has_essence_source && stier.ilvl_req > effective_ilvl {
                min_needed_ilvl =
                    Some(min_needed_ilvl.map_or(stier.ilvl_req, |cur| cur.min(stier.ilvl_req)));
                continue;
            }
            if let Some(min_v) = r.min_roll_value
                && dto_tier.stats.first().is_some_and(|s| min_v > s.max)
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
                return Err(AppError::Unreachable(format!(
                    "Для мода «{}» (T{min_t}–T{max_t}) запрошен ролл ≥ {min_v}, но максимум этих тиров — {max_r}.",
                    fam.label_ru
                )));
            }
            return Err(AppError::Unreachable(format!(
                "Мод «{}» (T{min_t}–T{max_t}) не может выпасть на базе «{base_name_ru}» при текущих настройках.",
                fam.label_ru
            )));
        }
    }
    Ok(())
}

fn roll_class_weights_for_thresholds(stat: &ModStatBound, thresholds: &[i32]) -> Vec<f64> {
    let mut weights = Vec::with_capacity(thresholds.len() + 1);
    for idx in 0..=thresholds.len() {
        let lo = if idx == 0 {
            stat.min
        } else {
            stat.min.max(thresholds[idx - 1])
        };
        let hi = if idx == thresholds.len() {
            stat.max
        } else {
            stat.max.min(thresholds[idx].saturating_sub(1))
        };
        let count = if lo <= hi {
            f64::from(hi.saturating_sub(lo).saturating_add(1))
        } else {
            0.0
        };
        weights.push(count);
    }
    weights
}

fn roll_class_for_value(rolled: i32, thresholds: &[i32]) -> u8 {
    let passed = thresholds.iter().take_while(|&&t| rolled >= t).count();
    u8::try_from(passed).unwrap_or(u8::MAX)
}

fn min_roll_class_for_threshold(min_val: Option<i32>, thresholds: Option<&[i32]>) -> u8 {
    let (Some(v), Some(ts)) = (min_val, thresholds) else {
        return 0;
    };
    ts.iter()
        .position(|&t| t == v)
        .and_then(|pos| u8::try_from(pos + 1).ok())
        .unwrap_or(0)
}

/// Builds the exact Trade2 filter matching each Break-Even offer produced by the solver.
#[must_use]
pub fn build_break_even_trade_filters(
    break_evens: &[poe2_solver::EntryBreakEven],
    best_base_name_en: &str,
    effective_ilvl: u8,
    div_rate: f64,
    dto: &WandCatalogDto,
    req: &SolveRequest,
) -> HashMap<String, BreakEvenTradeFilterDto> {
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
                    max_price_divine,
                },
            );
        } else if let Some(mg_str) = be.offer_id.strip_prefix("fractured_mod_")
            && let Ok(mg) = mg_str.parse::<u16>()
            && let Some(fam) = dto.families.iter().find(|f| f.mod_group == mg)
        {
            let matched_req = req.required.iter().find(|r| r.mod_group == mg);
            let tier_num = matched_req.map_or(1, |r| r.min_tier.max(1));
            let tier_min = fam
                .tiers
                .iter()
                .find(|t| t.tier == tier_num)
                .and_then(|t| t.stats.first())
                .map(|s| s.min);
            let effective_min = match (matched_req.and_then(|r| r.min_roll_value), tier_min) {
                (Some(req_min), Some(t_min)) => Some(f64::from(req_min.max(t_min))),
                (Some(req_min), None) => Some(f64::from(req_min)),
                (None, Some(t_min)) => Some(f64::from(t_min)),
                (None, None) => None,
            };
            let (fractured_mod, fractured_min_value) =
                if poe2_market::map_fractured_mod_to_trade_stat(&fam.primary_stat_id, effective_min)
                    .is_some()
                {
                    (Some(fam.primary_stat_id.clone()), effective_min)
                } else {
                    (None, None)
                };
            map.insert(
                be.offer_id.clone(),
                BreakEvenTradeFilterDto {
                    trade_category: Some(dto.trade_category.clone()),
                    base_name: Some(best_base_name_en.to_owned()),
                    rarity: None,
                    min_ilvl: effective_ilvl,
                    fractured_only: true,
                    fractured_mod,
                    fractured_min_value,
                    max_price_divine,
                },
            );
        } else {
            map.insert(
                be.offer_id.clone(),
                BreakEvenTradeFilterDto {
                    trade_category: Some(dto.trade_category.clone()),
                    base_name: Some(best_base_name_en.to_owned()),
                    rarity: None,
                    min_ilvl: effective_ilvl,
                    fractured_only: be.offer_id.starts_with("fractured_"),
                    fractured_mod: None,
                    fractured_min_value: None,
                    max_price_divine,
                },
            );
        }
    }
    map
}

#[allow(clippy::too_many_arguments)]
fn build_default_entry_offers(
    base_en: &str,
    base_ru: &str,
    effective_ilvl: u8,
    dto: &WandCatalogDto,
    solver_families: &[ModFamilySpec],
    req: &SolveRequest,
    split_families: &HashSet<u16>,
    roll_thresholds: &HashMap<u16, Vec<i32>>,
    div_rate: f64,
    white_base_div_est: f64,
) -> Vec<EntryBaseOffer> {
    let mut offers = vec![EntryBaseOffer {
        id: "white_base".to_owned(),
        name_en: format!("Normal {base_en} (ilvl {effective_ilvl})"),
        name_ru: format!("Обычный {base_ru} (уровень {effective_ilvl})"),
        kind: EntryBaseKind::WhiteBase,
        rarity: Rarity::Normal,
        affixes: Vec::new(),
        price: (white_base_div_est * div_rate).max(10.0),
        repeatable: true,
        requires_trade: true,
    }];

    // Add up to 2 reachable fractured candidate bases for required mods so Break-Even is actionable.
    for (idx, r) in req.required.iter().take(2).enumerate() {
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
        // Only offer fractured candidates that can actually exist on this Wand base.
        let rollable_on_base = solver_families
            .iter()
            .find(|f| f.mod_group == fam.mod_group)
            .and_then(|f| f.tiers.iter().find(|t| t.tier == tier_num))
            .is_some_and(|t| t.weight > 0.0);
        if !rollable_on_base {
            continue;
        }
        // Reject impossible fractured offers whose threshold exceeds the tier's max stat roll.
        if let Some(min_val) = r.min_roll_value
            && tier_dto.stats.first().is_some_and(|s| min_val > s.max)
        {
            continue;
        }
        let offer_rc = if split_families.contains(&fam.mod_group) {
            min_roll_class_for_threshold(
                r.min_roll_value,
                roll_thresholds.get(&fam.mod_group).map(Vec::as_slice),
            )
        } else {
            0
        };
        let price_mult = if idx == 0 { 12.0 } else { 6.0 };
        offers.push(EntryBaseOffer {
            id: format!("fractured_mod_{}", fam.mod_group),
            name_en: format!("Fractured T{tier_num} {} ({base_en})", fam.label_en),
            name_ru: format!("Расколотый T{tier_num} {} ({base_ru})", fam.label_ru),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![StartingAffixSpec {
                mod_group: fam.mod_group,
                tier: tier_num,
                roll_class: offer_rc,
                provenance: Provenance::Fractured,
            }],
            price: price_mult * div_rate,
            repeatable: true,
            requires_trade: true,
        });
    }

    offers
}

fn encode_current_item(
    cur: &CurrentItemInput,
    families: &[ModFamilySpec],
    roll_thresholds: &HashMap<u16, Vec<i32>>,
) -> Result<(Option<ItemKey>, Vec<AffixDef>), AppError> {
    let mut defs = vec![AffixDef::EMPTY];
    let mut prefixes = [AffixId::EMPTY; 3];
    let mut suffixes = [AffixId::EMPTY; 3];
    let mut p_cnt = 0usize;
    let mut s_cnt = 0usize;
    let mut has_fractured = false;
    let mut seen_excl: HashSet<u16> = HashSet::new();

    for a in &cur.affixes {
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
        let ilvl = fam
            .tiers
            .iter()
            .find(|t| t.tier == a.tier)
            .map_or(80, |t| t.ilvl_req);
        let roll_class = if let Some(ts) = roll_thresholds.get(&a.mod_group) {
            if let Some(rolled) = a.rolled_value {
                roll_class_for_value(rolled, ts)
            } else {
                a.roll_class
            }
        } else {
            0
        };
        let raw_id = u32::try_from(defs.len())
            .ok()
            .and_then(AffixId::new)
            .ok_or_else(|| AppError::Internal("affix id overflow".to_owned()))?;
        if a.provenance == Provenance::Fractured {
            has_fractured = true;
        }
        defs.push(AffixDef {
            id: raw_id,
            slot: fam.slot,
            mod_group: a.mod_group,
            tier: a.tier.max(1),
            roll_class,
            ilvl,
            tag_mask: fam.tag_mask,
            provenance: a.provenance,
            locked: a.provenance == Provenance::Fractured,
        });
        match fam.slot {
            AffixSlot::Prefix => {
                if p_cnt < 3 {
                    prefixes[p_cnt] = raw_id;
                    p_cnt += 1;
                }
            }
            AffixSlot::Suffix => {
                if s_cnt < 3 {
                    suffixes[s_cnt] = raw_id;
                    s_cnt += 1;
                }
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
    let key = ItemKey::new(prefixes, suffixes, ItemFlags::from_raw(raw_flags));
    Ok((Some(key), defs))
}

fn detect_clipboard_item_class(
    parsed: &ParsedClipboardItem,
    catalog: &CatalogData,
) -> Option<&'static ItemClassSpec> {
    let raw_class = parsed.item_class.trim();
    if !raw_class.is_empty()
        && let Some(spec) = find_item_class_spec(raw_class)
    {
        return Some(spec);
    }
    // Fallback: match against base item names across all 16 craftable classes.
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
    // Last-resort substring check for Russian/English base types when catalog is minimal fallback.
    let bt_low = parsed.base_type.to_ascii_lowercase();
    if bt_low.contains("wand") || parsed.base_type.contains("жезл") {
        return find_item_class_spec("Wand");
    }
    None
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
    let matched_base = if is_craftable_class {
        parsed
            .resolve_base_type(&en_names)
            .and_then(|n| dto.bases.iter().find(|b| b.name_en == n))
            .or_else(|| {
                parsed
                    .resolve_base_type(&ru_names)
                    .and_then(|n| dto.bases.iter().find(|b| b.name_ru == n))
            })
    } else {
        None
    };

    let mut matched_affixes = Vec::new();
    let mut unmatched_mods = Vec::new();
    let mut ambiguous_mods = Vec::new();

    for line in &parsed.mods {
        // Implicit, enchant, and rune lines do not occupy explicit crafting affix slots.
        if matches!(
            line.kind,
            ModLineKind::Implicit | ModLineKind::Enchant | ModLineKind::Rune
        ) {
            continue;
        }
        let provenance = match line.kind {
            ModLineKind::Fractured => Provenance::Fractured,
            ModLineKind::Desecrated => Provenance::Desecrated,
            _ => Provenance::Normal,
        };
        let nums = extract_integers(&line.text);
        let stat_hints = infer_stat_ids_from_mod_line(&line.text);

        if stat_hints.is_empty() {
            unmatched_mods.push(line.text.clone());
            continue;
        }

        let mut candidates: Vec<(&WandModFamilyDto, &WandModTierDto)> = Vec::new();
        for fam in &dto.families {
            if !stat_hints.contains(&fam.primary_stat_id.as_str()) {
                continue;
            }
            for tier in &fam.tiers {
                // Single-line clipboard text represents a 1-stat mod; never confuse it with
                // a multi-stat hybrid mod (e.g. SpellDamage + Mana).
                if tier.stats.len() != 1 {
                    continue;
                }
                if let Some(st) = tier.stats.first() {
                    if let Some(&v) = nums.first() {
                        if v >= st.min && v <= st.max {
                            candidates.push((fam, tier));
                        }
                    } else {
                        candidates.push((fam, tier));
                    }
                }
            }
        }

        // Only match exact bounds (do not silently force out-of-range rolls into a wrong tier
        // or hybrid mod; unmatched rolls stay explicit in `unmatched_mods`).

        // Deduplicate by `(mod_group, tier)` preferring non-essence normal mods unless essence-only.
        candidates.sort_by_key(|(_, t)| (t.is_essence_only, t.tier));
        let mut distinct_groups: Vec<(&WandModFamilyDto, &WandModTierDto)> = Vec::new();
        for c in candidates {
            if !distinct_groups
                .iter()
                .any(|(f, t)| f.mod_group == c.0.mod_group && t.tier == c.1.tier)
            {
                distinct_groups.push(c);
            }
        }

        match distinct_groups.as_slice() {
            [] => unmatched_mods.push(line.text.clone()),
            [(fam, tier)] => matched_affixes.push(MatchedClipboardAffix {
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
            }),
            many => {
                // If all candidates share the same mod_group (e.g. identical normal & essence tier), pick the first non-essence tier.
                let first_group = many[0].0.mod_group;
                if many.iter().all(|(f, _)| f.mod_group == first_group) {
                    let (fam, tier) = many[0];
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
                    });
                } else {
                    ambiguous_mods.push(AmbiguousClipboardMod {
                        raw_text: line.text.clone(),
                        kind: line.kind,
                        candidate_labels: many
                            .iter()
                            .map(|(f, t)| format!("{} (T{})", f.label_en, t.tier))
                            .collect(),
                    });
                }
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
    } else if !unmatched_mods.is_empty() {
        Some(format!(
            "Не удалось однозначно сопоставить моды ({}): расчёт с этого предмета заблокирован, чтобы не исказить слоты",
            unmatched_mods.len()
        ))
    } else if !ambiguous_mods.is_empty() {
        Some(format!(
            "Неоднозначные моды ({}): требуется уточнение перед стартом с предмета",
            ambiguous_mods.len()
        ))
    } else {
        None
    };

    let can_use_as_start = block_reason.is_none();
    let starting_item = if can_use_as_start {
        Some(CurrentItemInput {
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
                })
                .collect(),
            corrupted: parsed.corrupted,
            mirrored: parsed.mirrored,
        })
    } else {
        None
    };

    Ok(ClipboardMatchResponse {
        parsed,
        is_wand,
        detected_item_class,
        is_craftable_class,
        matched_base_id: matched_base.map(|b| b.base_id),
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

/// Returns `true` iff `m` is explicitly banned on `base_tags` by a non-`default` zero-weight
/// spawn rule (e.g. `no_lightning_spell_mods = 0` on `Bone Wand`), while allowing Essence-only
/// mods whose fallback `default` rule is `0` by design (e.g. `EssenceGlobalDefences1`).
fn is_essence_mod_banned_on_base(m: &ModRecord, base_tags: &[String]) -> bool {
    for rule in &m.spawn_weights {
        if rule.tag_id == "default" {
            break;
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
    if low.contains("to maximum mana") || line.contains("к максимуму маны") {
        return &["base_maximum_mana"];
    }
    if low.contains("increased spell damage")
        || line.contains("увеличение урона от чар")
        || line.contains("повышение урона от чар")
    {
        return &["spell_damage_+%"];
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
            "Future",
            "<if:MS>{Будущий}<elif:FS>{Будущая}",
        );
        assert!(!unmapped.0.contains('[') && !unmapped.1.contains('['));
        assert_eq!(unmapped.1, "Будущий");
        assert!(unmapped.0.contains("Some Future Stat (%)"));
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
            }],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: 25.0,
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.2,
            allow_homogenising: true,
            allow_fracturing: true,
            allow_desecration: true,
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
            }],
            groups: Vec::new(),
            current_item: None,
            entry_offers: Vec::new(),
            budget: 10.0,
            budget_unit: "div".to_owned(),
            salvage_good_miss_ex: 0.0,
            trade_time_penalty: 0.0,
            sensitivity_pct: 0.0,
            allow_homogenising: true,
            allow_fracturing: true,
            allow_desecration: true,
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
}

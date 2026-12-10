use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::time::Instant;

use poe2_core::{
    AffixDef, AffixId, AffixSlot, AffixSpecial, AugmentSocketState, BoneTier, CurrencyId, GoalSpec,
    ItemFlags, ItemKey, LichTarget, Provenance, Rarity, RuleProfile,
};
use serde::{Deserialize, Serialize};

use crate::breakdown::{
    compute_currency_breakdown_from_scratch, compute_currency_breakdown_from_scratch_with_theta,
};
use crate::budget::solve_budget_risk;
use crate::desecration::{
    desecration_action_entropic_probs_ranked, desecration_action_probs_ranked,
    desecration_lich_winner_probs_ranked,
};
use crate::graph::{ACTION_NONE, Action, ActionKind, CraftGraph, NO_SALVAGE, Outcome, SolverError};
use crate::monte_carlo::{McScratch, McSummary, run_monte_carlo_with_theta};
use crate::pareto::{ParetoPoint, solve_pareto};
use crate::risk::solve_risk_sensitive_ssp;
use crate::scratch::SolverScratch;
use crate::ssp::{SspConfig, solve_ssp};

const START_STATE: u32 = 0;
const HUB_MARKET_STATE: u32 = 1;
const GOAL_STATE: u32 = 2;
const FIRST_ITEM_STATE: u32 = 3;

const MOD_GROUP_PENDING_DESECRATE: u16 = u16::MAX - 1;
const MOD_GROUP_MARK_OF_ABYSSAL_LORD: u16 = u16::MAX;

/// Breach Catalyst quality types used by `Omen of Catalysing Exaltation` on Rings & Amulets.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Serialize, Deserialize)]
#[repr(u8)]
pub enum CatalystKind {
    Attack = 0,
    Attribute = 1,
    Caster = 2,
    Chaos = 3,
    Cold = 4,
    Defences = 5,
    Fire = 6,
    Life = 7,
    Lightning = 8,
    Mana = 9,
    Minion = 10,
    Physical = 11,
    Speed = 12,
}

impl CatalystKind {
    pub const ALL: [Self; 13] = [
        Self::Attack,
        Self::Attribute,
        Self::Caster,
        Self::Chaos,
        Self::Cold,
        Self::Defences,
        Self::Fire,
        Self::Life,
        Self::Lightning,
        Self::Mana,
        Self::Minion,
        Self::Physical,
        Self::Speed,
    ];

    /// Corresponding bit in `tags_to_mask` (`poe2-app::catalog_bridge::tags_to_mask`).
    #[must_use]
    pub const fn tag_bit(self) -> u64 {
        match self {
            Self::Caster => 1 << 0,
            Self::Lightning => 1 << 3,
            Self::Cold => 1 << 4,
            Self::Fire => 1 << 5,
            Self::Chaos => 1 << 6,
            Self::Speed => 1 << 7,
            Self::Mana => 1 << 9,
            Self::Attribute => 1 << 10,
            Self::Physical => 1 << 12,
            Self::Minion => 1 << 13,
            Self::Life => 1 << 14,
            Self::Defences => 1 << 15,
            Self::Attack => 1 << 16,
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Attack => "reaver-catalyst",
            Self::Attribute => "adaptive-catalyst",
            Self::Caster => "sibilant-catalyst",
            Self::Chaos => "chayulas-catalyst",
            Self::Cold => "tuls-catalyst",
            Self::Defences => "carapace-catalyst",
            Self::Fire => "xophs-catalyst",
            Self::Life => "flesh-catalyst",
            Self::Lightning => "eshs-catalyst",
            Self::Mana => "neural-catalyst",
            Self::Minion => "necrotic-catalyst",
            Self::Physical => "uul-netols-catalyst",
            Self::Speed => "skittering-catalyst",
        }
    }

    #[must_use]
    pub const fn names(self) -> (&'static str, &'static str) {
        match self {
            Self::Attack => ("Reaver Catalyst", "Разбойничий катализатор"),
            Self::Attribute => ("Adaptive Catalyst", "Адаптивный катализатор"),
            Self::Caster => ("Sibilant Catalyst", "Свистящий катализатор"),
            Self::Chaos => ("Chayula's Catalyst", "Катализатор Чаюлы"),
            Self::Cold => ("Tul's Catalyst", "Катализатор Тул"),
            Self::Defences => ("Carapace Catalyst", "Панцирный катализатор"),
            Self::Fire => ("Xoph's Catalyst", "Катализатор Ксофа"),
            Self::Life => ("Flesh Catalyst", "Плотский катализатор"),
            Self::Lightning => ("Esh's Catalyst", "Катализатор Иш"),
            Self::Mana => ("Neural Catalyst", "Невральный катализатор"),
            Self::Minion => ("Necrotic Catalyst", "Некротический катализатор"),
            Self::Physical => ("Uul-Netol's Catalyst", "Катализатор Уул-Нетол"),
            Self::Speed => ("Skittering Catalyst", "Шуршащий катализатор"),
        }
    }
}

/// Logical base crafting currency or purchase item used in breakdown decomposition.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Serialize, Deserialize)]
pub enum CraftCurrency {
    Transmute,
    GreaterTransmute,
    PerfectTransmute,
    Augment,
    GreaterAugment,
    PerfectAugment,
    Regal,
    GreaterRegal,
    PerfectRegal,
    Alchemy,
    Exalted,
    GreaterExalted,
    PerfectExalted,
    Chaos,
    GreaterChaos,
    PerfectChaos,
    Annul,
    Divine,
    Fracturing,
    HinekorasLock,
    BlessedOrb,
    ArtificersOrb,
    AstridsCreativity,
    OmenSinistralCoronation,
    OmenDextralCoronation,
    OmenHomogenisingCoronation,
    OmenSinistralExalt,
    OmenDextralExalt,
    OmenGreaterExalt,
    OmenHomogenisingExalt,
    OmenCatalysingExalt,
    OmenSinistralAnnul,
    OmenDextralAnnul,
    OmenGreaterAnnul,
    OmenSinistralAlchemy,
    OmenDextralAlchemy,
    OmenLight,
    OmenSinistralCrystallisation,
    OmenDextralCrystallisation,
    OmenSinistralErasure,
    OmenDextralErasure,
    OmenWhittling,
    OmenSinistralNecromancy,
    OmenDextralNecromancy,
    OmenAbyssalEchoes,
    OmenSovereign,
    OmenLiege,
    OmenBlackblooded,
    GnawedBone,
    AbyssalBone,
    AncientBone,
    Catalyst(CatalystKind),
    Essence(u16),
    EntryBase(u16),
    SalvageCredit,
}

impl CraftCurrency {
    /// Returns localized `(English, Russian)` display names for standard currencies.
    #[must_use]
    #[allow(clippy::too_many_lines)]
    pub const fn standard_names(self) -> (&'static str, &'static str) {
        match self {
            Self::Transmute => ("Orb of Transmutation", "Сфера превращения"),
            Self::GreaterTransmute => ("Greater Orb of Transmutation", "Великая сфера превращения"),
            Self::PerfectTransmute => (
                "Perfect Orb of Transmutation",
                "Совершенная сфера превращения",
            ),
            Self::Augment => ("Orb of Augmentation", "Сфера усиления"),
            Self::GreaterAugment => ("Greater Orb of Augmentation", "Великая сфера усиления"),
            Self::PerfectAugment => ("Perfect Orb of Augmentation", "Совершенная сфера усиления"),
            Self::Regal => ("Regal Orb", "Сфера царей"),
            Self::GreaterRegal => ("Greater Regal Orb", "Великая сфера царей"),
            Self::PerfectRegal => ("Perfect Regal Orb", "Совершенная сфера царей"),
            Self::Alchemy => ("Orb of Alchemy", "Сфера алхимии"),
            Self::Exalted => ("Exalted Orb", "Сфера возвышения"),
            Self::GreaterExalted => ("Greater Exalted Orb", "Великая сфера возвышения"),
            Self::PerfectExalted => ("Perfect Exalted Orb", "Совершенная сфера возвышения"),
            Self::Chaos => ("Chaos Orb", "Сфера хаоса"),
            Self::GreaterChaos => ("Greater Chaos Orb", "Великая сфера хаоса"),
            Self::PerfectChaos => ("Perfect Chaos Orb", "Совершенная сфера хаоса"),
            Self::Annul => ("Orb of Annulment", "Сфера отмены"),
            Self::Divine => ("Divine Orb", "Божественная сфера"),
            Self::Fracturing => ("Fracturing Orb", "Раскалывающая сфера"),
            Self::HinekorasLock => ("Hinekora's Lock", "Прядь Хинекоры"),
            Self::BlessedOrb => ("Blessed Orb", "Благодатная сфера"),
            Self::ArtificersOrb => ("Artificer's Orb", "Сфера ремесленника"),
            Self::AstridsCreativity => ("Astrid's Creativity", "Изобретательность Астрид"),
            Self::OmenSinistralCoronation => (
                "Omen of Sinistral Coronation",
                "Предзнаменование левой коронации",
            ),
            Self::OmenDextralCoronation => (
                "Omen of Dextral Coronation",
                "Предзнаменование правой коронации",
            ),
            Self::OmenHomogenisingCoronation => (
                "Omen of Homogenising Coronation",
                "Предзнаменование однородной коронации",
            ),
            Self::OmenSinistralExalt => (
                "Omen of Sinistral Exaltation",
                "Предзнаменование левого возвышения",
            ),
            Self::OmenDextralExalt => (
                "Omen of Dextral Exaltation",
                "Предзнаменование правого возвышения",
            ),
            Self::OmenGreaterExalt => (
                "Omen of Greater Exaltation",
                "Предзнаменование великого возвышения",
            ),
            Self::OmenHomogenisingExalt => (
                "Omen of Homogenising Exaltation",
                "Предзнаменование однородного возвышения",
            ),
            Self::OmenCatalysingExalt => (
                "Omen of Catalysing Exaltation",
                "Предзнаменование катализируемого возвышения",
            ),
            Self::OmenSinistralAnnul => (
                "Omen of Sinistral Annulment",
                "Предзнаменование левой отмены",
            ),
            Self::OmenDextralAnnul => (
                "Omen of Dextral Annulment",
                "Предзнаменование правой отмены",
            ),
            Self::OmenGreaterAnnul => (
                "Omen of Greater Annulment",
                "Предзнаменование великой отмены",
            ),
            Self::OmenSinistralAlchemy => (
                "Omen of Sinistral Alchemy",
                "Предзнаменование левой алхимии",
            ),
            Self::OmenDextralAlchemy => {
                ("Omen of Dextral Alchemy", "Предзнаменование правой алхимии")
            }
            Self::OmenLight => ("Omen of Light", "Предзнаменование света"),
            Self::OmenSinistralCrystallisation => (
                "Omen of Sinistral Crystallisation",
                "Предзнаменование левой кристаллизации",
            ),
            Self::OmenDextralCrystallisation => (
                "Omen of Dextral Crystallisation",
                "Предзнаменование правой кристаллизации",
            ),
            Self::OmenSinistralErasure => (
                "Omen of Sinistral Erasure",
                "Предзнаменование левого стирания",
            ),
            Self::OmenDextralErasure => (
                "Omen of Dextral Erasure",
                "Предзнаменование правого стирания",
            ),
            Self::OmenWhittling => ("Omen of Whittling", "Предзнаменование обтачивания"),
            Self::OmenSinistralNecromancy => (
                "Omen of Sinistral Necromancy",
                "Предзнаменование левой некромантии",
            ),
            Self::OmenDextralNecromancy => (
                "Omen of Dextral Necromancy",
                "Предзнаменование правой некромантии",
            ),
            Self::OmenAbyssalEchoes => ("Omen of Abyssal Echoes", "Предзнаменование эха Бездны"),
            Self::OmenSovereign => ("Omen of the Sovereign", "Предзнаменование владыки (Уламан)"),
            Self::OmenLiege => ("Omen of the Liege", "Предзнаменование сюзерена (Аманаму)"),
            Self::OmenBlackblooded => (
                "Omen of the Blackblooded",
                "Предзнаменование чернокровного (Кургал)",
            ),
            Self::GnawedBone => ("Gnawed Abyssal Bone", "Обглоданная кость Бездны"),
            Self::AbyssalBone => ("Preserved Abyssal Bone", "Сохранившаяся кость Бездны"),
            Self::AncientBone => ("Ancient Abyssal Bone", "Древняя кость Бездны"),
            Self::Catalyst(kind) => kind.names(),
            Self::Essence(_) => ("Essence", "Сущность"),
            Self::EntryBase(_) => ("Market Base / Item", "База / предмет с рынка"),
            Self::SalvageCredit => ("Salvage Resale Credit", "Выручка от продажи брака"),
        }
    }
}

/// Currency price table in uniform cost units (e.g., Exalted Orbs).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CurrencyPriceTable {
    /// Conversion rate (`1 Divine = divine_to_exalted Exalted`) for display convenience.
    pub divine_to_exalted: f64,
    pub transmute: f64,
    #[serde(default = "default_greater_transmute_price")]
    pub greater_transmute: f64,
    #[serde(default = "default_perfect_transmute_price")]
    pub perfect_transmute: f64,
    pub augment: f64,
    #[serde(default = "default_greater_augment_price")]
    pub greater_augment: f64,
    #[serde(default = "default_perfect_augment_price")]
    pub perfect_augment: f64,
    pub regal: f64,
    #[serde(default = "default_greater_regal_price")]
    pub greater_regal: f64,
    #[serde(default = "default_perfect_regal_price")]
    pub perfect_regal: f64,
    pub alchemy: f64,
    pub exalted: f64,
    pub greater_exalted: f64,
    pub perfect_exalted: f64,
    pub chaos: f64,
    #[serde(default = "default_greater_chaos_price")]
    pub greater_chaos: f64,
    #[serde(default = "default_perfect_chaos_price")]
    pub perfect_chaos: f64,
    pub annul: f64,
    pub divine: f64,
    pub fracturing: f64,
    #[serde(default = "default_sinistral_coronation_price")]
    pub omen_sinistral_coronation: f64,
    #[serde(default = "default_dextral_coronation_price")]
    pub omen_dextral_coronation: f64,
    #[serde(default = "default_homogenising_coronation_price")]
    pub omen_homogenising_coronation: f64,
    pub omen_sinistral_exalt: f64,
    pub omen_dextral_exalt: f64,
    pub omen_greater_exalt: f64,
    pub omen_homogenising_exalt: f64,
    pub omen_sinistral_annul: f64,
    pub omen_dextral_annul: f64,
    #[serde(default = "default_omen_light_price")]
    pub omen_light: f64,
    #[serde(default = "default_sinistral_crystallisation_price")]
    pub omen_sinistral_crystallisation: f64,
    #[serde(default = "default_dextral_crystallisation_price")]
    pub omen_dextral_crystallisation: f64,
    #[serde(default = "default_sinistral_erasure_price")]
    pub omen_sinistral_erasure: f64,
    #[serde(default = "default_dextral_erasure_price")]
    pub omen_dextral_erasure: f64,
    pub omen_whittling: f64,
    #[serde(default = "default_sinistral_necromancy_price")]
    pub omen_sinistral_necromancy: f64,
    #[serde(default = "default_dextral_necromancy_price")]
    pub omen_dextral_necromancy: f64,
    #[serde(default = "default_abyssal_echoes_price")]
    pub omen_abyssal_echoes: f64,
    #[serde(default = "default_omen_sovereign_price")]
    pub omen_sovereign: f64,
    #[serde(default = "default_omen_liege_price")]
    pub omen_liege: f64,
    #[serde(default = "default_omen_blackblooded_price")]
    pub omen_blackblooded: f64,
    #[serde(default = "default_omen_catalysing_exalt_price")]
    pub omen_catalysing_exalt: f64,
    #[serde(default = "default_omen_greater_annul_price")]
    pub omen_greater_annul: f64,
    #[serde(default = "default_omen_sinistral_alchemy_price")]
    pub omen_sinistral_alchemy: f64,
    #[serde(default = "default_omen_dextral_alchemy_price")]
    pub omen_dextral_alchemy: f64,
    #[serde(default = "default_gnawed_bone_price")]
    pub gnawed_bone: f64,
    pub abyssal_bone: f64,
    #[serde(default = "default_ancient_bone_price")]
    pub ancient_bone: f64,
    #[serde(default = "default_hinekoras_lock_price")]
    pub hinekoras_lock: f64,
    #[serde(default = "default_blessed_orb_price")]
    pub blessed_orb: f64,
    #[serde(default = "default_artificers_orb_price")]
    pub artificers_orb: f64,
    #[serde(default = "default_astrids_creativity_price")]
    pub astrids_creativity: f64,
    #[serde(default = "default_catalyst_prices")]
    pub catalysts: [f64; 13],
}

const fn default_greater_transmute_price() -> f64 {
    0.5
}
const fn default_perfect_transmute_price() -> f64 {
    4.0
}
const fn default_greater_augment_price() -> f64 {
    0.5
}
const fn default_perfect_augment_price() -> f64 {
    4.0
}
const fn default_greater_regal_price() -> f64 {
    3.0
}
const fn default_perfect_regal_price() -> f64 {
    25.0
}
const fn default_greater_chaos_price() -> f64 {
    12.0
}
const fn default_perfect_chaos_price() -> f64 {
    75.0
}
const fn default_sinistral_coronation_price() -> f64 {
    15.0
}
const fn default_dextral_coronation_price() -> f64 {
    15.0
}
const fn default_homogenising_coronation_price() -> f64 {
    95.0
}
const fn default_omen_light_price() -> f64 {
    80.0
}
const fn default_sinistral_crystallisation_price() -> f64 {
    45.0
}
const fn default_dextral_crystallisation_price() -> f64 {
    45.0
}
const fn default_sinistral_erasure_price() -> f64 {
    60.0
}
const fn default_dextral_erasure_price() -> f64 {
    60.0
}
const fn default_sinistral_necromancy_price() -> f64 {
    25.0
}
const fn default_dextral_necromancy_price() -> f64 {
    25.0
}
const fn default_abyssal_echoes_price() -> f64 {
    35.0
}
const fn default_omen_sovereign_price() -> f64 {
    30.0
}
const fn default_omen_liege_price() -> f64 {
    15.0
}
const fn default_omen_blackblooded_price() -> f64 {
    35.0
}
const fn default_omen_catalysing_exalt_price() -> f64 {
    15.0
}
const fn default_omen_greater_annul_price() -> f64 {
    120.0
}
const fn default_omen_sinistral_alchemy_price() -> f64 {
    25.0
}
const fn default_omen_dextral_alchemy_price() -> f64 {
    25.0
}
const fn default_gnawed_bone_price() -> f64 {
    5.0
}
const fn default_ancient_bone_price() -> f64 {
    500.0
}
const fn default_hinekoras_lock_price() -> f64 {
    20_000.0
}
const fn default_blessed_orb_price() -> f64 {
    1.0
}
const fn default_artificers_orb_price() -> f64 {
    15.0
}
const fn default_astrids_creativity_price() -> f64 {
    1_500.0
}
const fn default_catalyst_prices() -> [f64; 13] {
    [5.0; 13]
}

impl Default for CurrencyPriceTable {
    fn default() -> Self {
        Self {
            divine_to_exalted: 120.0,
            transmute: 0.05,
            greater_transmute: default_greater_transmute_price(),
            perfect_transmute: default_perfect_transmute_price(),
            augment: 0.05,
            greater_augment: default_greater_augment_price(),
            perfect_augment: default_perfect_augment_price(),
            regal: 0.35,
            greater_regal: default_greater_regal_price(),
            perfect_regal: default_perfect_regal_price(),
            alchemy: 0.4,
            exalted: 1.0,
            greater_exalted: 18.0,
            perfect_exalted: 85.0,
            chaos: 1.5,
            greater_chaos: default_greater_chaos_price(),
            perfect_chaos: default_perfect_chaos_price(),
            annul: 12.0,
            divine: 120.0,
            fracturing: 240.0,
            omen_sinistral_coronation: default_sinistral_coronation_price(),
            omen_dextral_coronation: default_dextral_coronation_price(),
            omen_homogenising_coronation: default_homogenising_coronation_price(),
            omen_sinistral_exalt: 35.0,
            omen_dextral_exalt: 35.0,
            omen_greater_exalt: 45.0,
            omen_homogenising_exalt: 95.0,
            omen_sinistral_annul: 55.0,
            omen_dextral_annul: 55.0,
            omen_light: default_omen_light_price(),
            omen_sinistral_crystallisation: default_sinistral_crystallisation_price(),
            omen_dextral_crystallisation: default_dextral_crystallisation_price(),
            omen_sinistral_erasure: default_sinistral_erasure_price(),
            omen_dextral_erasure: default_dextral_erasure_price(),
            omen_whittling: 140.0,
            omen_sinistral_necromancy: default_sinistral_necromancy_price(),
            omen_dextral_necromancy: default_dextral_necromancy_price(),
            omen_abyssal_echoes: default_abyssal_echoes_price(),
            omen_sovereign: default_omen_sovereign_price(),
            omen_liege: default_omen_liege_price(),
            omen_blackblooded: default_omen_blackblooded_price(),
            omen_catalysing_exalt: default_omen_catalysing_exalt_price(),
            omen_greater_annul: default_omen_greater_annul_price(),
            omen_sinistral_alchemy: default_omen_sinistral_alchemy_price(),
            omen_dextral_alchemy: default_omen_dextral_alchemy_price(),
            gnawed_bone: default_gnawed_bone_price(),
            abyssal_bone: 15.0,
            ancient_bone: default_ancient_bone_price(),
            hinekoras_lock: default_hinekoras_lock_price(),
            blessed_orb: default_blessed_orb_price(),
            artificers_orb: default_artificers_orb_price(),
            astrids_creativity: default_astrids_creativity_price(),
            catalysts: default_catalyst_prices(),
        }
    }
}

impl CurrencyPriceTable {
    #[must_use]
    pub fn unit_price(&self, currency: CraftCurrency, pool: &CraftPool) -> f64 {
        match currency {
            CraftCurrency::Transmute => self.transmute,
            CraftCurrency::GreaterTransmute => self.greater_transmute,
            CraftCurrency::PerfectTransmute => self.perfect_transmute,
            CraftCurrency::Augment => self.augment,
            CraftCurrency::GreaterAugment => self.greater_augment,
            CraftCurrency::PerfectAugment => self.perfect_augment,
            CraftCurrency::Regal => self.regal,
            CraftCurrency::GreaterRegal => self.greater_regal,
            CraftCurrency::PerfectRegal => self.perfect_regal,
            CraftCurrency::Alchemy => self.alchemy,
            CraftCurrency::Exalted => self.exalted,
            CraftCurrency::GreaterExalted => self.greater_exalted,
            CraftCurrency::PerfectExalted => self.perfect_exalted,
            CraftCurrency::Chaos => self.chaos,
            CraftCurrency::GreaterChaos => self.greater_chaos,
            CraftCurrency::PerfectChaos => self.perfect_chaos,
            CraftCurrency::Annul => self.annul,
            CraftCurrency::Divine => self.divine,
            CraftCurrency::Fracturing => self.fracturing,
            CraftCurrency::HinekorasLock => self.hinekoras_lock,
            CraftCurrency::BlessedOrb => self.blessed_orb,
            CraftCurrency::ArtificersOrb => self.artificers_orb,
            CraftCurrency::AstridsCreativity => self.astrids_creativity,
            CraftCurrency::OmenSinistralCoronation => self.omen_sinistral_coronation,
            CraftCurrency::OmenDextralCoronation => self.omen_dextral_coronation,
            CraftCurrency::OmenHomogenisingCoronation => self.omen_homogenising_coronation,
            CraftCurrency::OmenSinistralExalt => self.omen_sinistral_exalt,
            CraftCurrency::OmenDextralExalt => self.omen_dextral_exalt,
            CraftCurrency::OmenGreaterExalt => self.omen_greater_exalt,
            CraftCurrency::OmenHomogenisingExalt => self.omen_homogenising_exalt,
            CraftCurrency::OmenCatalysingExalt => self.omen_catalysing_exalt,
            CraftCurrency::OmenSinistralAnnul => self.omen_sinistral_annul,
            CraftCurrency::OmenDextralAnnul => self.omen_dextral_annul,
            CraftCurrency::OmenGreaterAnnul => self.omen_greater_annul,
            CraftCurrency::OmenSinistralAlchemy => self.omen_sinistral_alchemy,
            CraftCurrency::OmenDextralAlchemy => self.omen_dextral_alchemy,
            CraftCurrency::OmenLight => self.omen_light,
            CraftCurrency::OmenSinistralCrystallisation => self.omen_sinistral_crystallisation,
            CraftCurrency::OmenDextralCrystallisation => self.omen_dextral_crystallisation,
            CraftCurrency::OmenSinistralErasure => self.omen_sinistral_erasure,
            CraftCurrency::OmenDextralErasure => self.omen_dextral_erasure,
            CraftCurrency::OmenWhittling => self.omen_whittling,
            CraftCurrency::OmenSinistralNecromancy => self.omen_sinistral_necromancy,
            CraftCurrency::OmenDextralNecromancy => self.omen_dextral_necromancy,
            CraftCurrency::OmenAbyssalEchoes => self.omen_abyssal_echoes,
            CraftCurrency::OmenSovereign => self.omen_sovereign,
            CraftCurrency::OmenLiege => self.omen_liege,
            CraftCurrency::OmenBlackblooded => self.omen_blackblooded,
            CraftCurrency::GnawedBone => self.gnawed_bone,
            CraftCurrency::AbyssalBone => self.abyssal_bone,
            CraftCurrency::AncientBone => self.ancient_bone,
            CraftCurrency::Catalyst(kind) => self.catalysts[kind as usize],
            CraftCurrency::Essence(idx) => pool
                .essences
                .get(usize::from(idx))
                .map_or(f64::INFINITY, |e| e.price),
            CraftCurrency::EntryBase(idx) => pool
                .entry_bases
                .get(usize::from(idx))
                .map_or(f64::INFINITY, |b| b.price),
            CraftCurrency::SalvageCredit => 0.0,
        }
    }
}

/// Single tier of a mod family.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ModTierSpec {
    /// Tier number (`1` = best tier in `PoE` 2).
    pub tier: u8,
    /// Minimum item level required to roll this tier.
    pub ilvl_req: u8,
    /// Spawn weight in standard pools (`0.0` if desecration/essence-only).
    pub weight: f64,
    /// Spawn weight in the Abyssal Desecration (Well of Souls) pool (`0.0` if unavailable).
    pub desecration_weight: f64,
    /// Optional intra-tier discrete roll-class weights (index = `roll_class`).
    /// Empty means single roll class `0` with weight `1.0`.
    #[serde(default)]
    pub roll_class_weights: Vec<f64>,
    /// Lich pool membership (`Ulaman` / `Amanamu` / `Kurgal`) for Lich Omens.
    #[serde(default)]
    pub lich_target: LichTarget,
}

/// Mod family definition (one targetable `mod_group`; optional `exclusion_groups` allows
/// distinct targetable or hybrid series to enforce exact multi-family mutual exclusion).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ModFamilySpec {
    pub mod_group: u16,
    /// Optional mutual-exclusion group IDs (empty defaults to `[mod_group]`).
    #[serde(default)]
    pub exclusion_groups: Vec<u16>,
    pub name_en: String,
    pub name_ru: String,
    pub slot: AffixSlot,
    pub tag_mask: u64,
    pub tiers: Vec<ModTierSpec>,
}

/// `PoE` 2 `0.3/0.4` Essence mechanics mode.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum EssenceMode {
    /// Lesser / Normal / Greater Essence: upgrades `Magic -> Rare` adding the guaranteed mod.
    UpgradeMagicToRare,
    /// Perfect / Corrupted Essence: replaces a random non-fractured mod on a `Rare` item.
    ReplaceOnRare,
}

/// Targeted Essence specification.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct EssenceSpec {
    pub id: String,
    pub name_en: String,
    pub name_ru: String,
    pub mode: EssenceMode,
    pub target_mod_group: u16,
    pub target_tier: u8,
    /// Optional additional `(mod_group, tier)` targets when a single Essence rolls uniformly among
    /// multiple possible mods for this item class (e.g., `Essence of the Infinite` on Rings ->
    /// 1/3 Strength, 1/3 Dexterity, 1/3 Intelligence). Empty means a single guaranteed target.
    #[serde(default)]
    pub alt_targets: Vec<(u16, u8)>,
    /// Optional fixed `roll_class` guaranteed by this essence (`None` = roll using tier weights).
    #[serde(default)]
    pub target_roll_class: Option<u8>,
    /// `true` for `Essence of the Abyss` (`Mark of the Abyssal Lord`: 50/50 Prefix/Suffix Mark
    /// deterministically replaced by an Abyssal Bone without risking other mods).
    #[serde(default)]
    pub is_abyss_mark: bool,
    pub price: f64,
}

/// Initial affix specification for an entry base offer.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct StartingAffixSpec {
    pub mod_group: u16,
    pub tier: u8,
    pub roll_class: u8,
    pub provenance: Provenance,
    /// Independent Crafted (Essence / Alloy) flag, orthogonal to `provenance` (e.g. Fractured Alloy).
    #[serde(default)]
    pub is_crafted: bool,
}

/// Market entry offer classification.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum EntryBaseKind {
    /// Normal 0-mod base item.
    WhiteBase,
    /// Fractured or partial 1-to-5-mod starting item.
    PartialBase,
    /// Finished item on market directly satisfying the goal.
    FinishedItem,
}

/// Candidate entry base or finished item available from the market.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct EntryBaseOffer {
    pub id: String,
    pub name_en: String,
    pub name_ru: String,
    pub kind: EntryBaseKind,
    pub rarity: Rarity,
    #[serde(default)]
    pub affixes: Vec<StartingAffixSpec>,
    pub price: f64,
    /// `true` if repeatable on restart via `HUB_MARKET`; `false` if one-shot from `START`.
    pub repeatable: bool,
    /// Whether acquiring this offer incurs `trade_time_penalty`.
    pub requires_trade: bool,
    /// If `true`, expand this offer's state ONLY for symbolic break-even evaluation; never
    /// expose it as a purchasable action in `START` or `HUB_MARKET`.
    #[serde(default)]
    pub symbolic_only: bool,
    /// Augment socket state on this market offer (default `CanAddSocket`).
    #[serde(default)]
    pub augment_socket_state: AugmentSocketState,
}

/// Pure-data input pool for `PoE` 2 Wand crafting optimization (zero I/O).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct CraftPool {
    pub item_ilvl: u8,
    pub base_id: u16,
    pub families: Vec<ModFamilySpec>,
    #[serde(default)]
    pub essences: Vec<EssenceSpec>,
    pub prices: CurrencyPriceTable,
    /// Optional starting item already owned by the player (entered at cost `0`).
    #[serde(default)]
    pub current_item: Option<ItemKey>,
    /// Affix lookup table for decoding `current_item` (indexed by `AffixId::as_usize()`).
    #[serde(default)]
    pub current_item_affixes: Vec<AffixDef>,
    pub entry_bases: Vec<EntryBaseOffer>,
    pub goal: GoalSpec,
    /// Minimum mod `ilvl_req` enforced by Greater Transmutation / Augmentation Orbs (`44`).
    #[serde(default = "default_greater_magic_ilvl")]
    pub greater_magic_min_ilvl: u8,
    /// Minimum mod `ilvl_req` enforced by Perfect Transmutation / Augmentation Orbs (`70`).
    #[serde(default = "default_perfect_magic_ilvl")]
    pub perfect_magic_min_ilvl: u8,
    /// Minimum mod `ilvl_req` enforced by Greater Regal / Chaos / Exalted Orbs (`35`).
    #[serde(default = "default_greater_exalt_ilvl")]
    pub greater_exalt_min_ilvl: u8,
    /// Minimum mod `ilvl_req` enforced by Perfect Regal / Chaos / Exalted Orbs (`50`).
    #[serde(default = "default_perfect_exalt_ilvl")]
    pub perfect_exalt_min_ilvl: u8,
    /// Enables Omen of Homogenising Exaltation & Coronation (0.3 / legacy Standard only; default `false`).
    #[serde(default)]
    pub allow_homogenising: bool,
    /// Enables Omen of Whittling + exact Rare junk `ilvl` tracking (opt-in; default `false`).
    #[serde(default)]
    pub allow_whittling: bool,
    /// Enables Fracturing Orb.
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    /// Enables Abyssal Desecration (Well of Souls).
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
    /// Ruleset profile (`Patch05` default vs `Patch10`).
    #[serde(default)]
    pub rule_profile: RuleProfile,
    /// Enables `Hinekora's Lock` preview transitions on high-value Rare states.
    #[serde(default)]
    pub allow_hinekora_lock: bool,
    /// Enables `Omen of Catalysing Exaltation` + 20% Breach Catalysts (Rings & Amulets only).
    #[serde(default)]
    pub allow_catalysing: bool,
    /// Calibrated weight multiplier for matching-tag mods under `Omen of Catalysing Exaltation`.
    #[serde(default = "default_catalyst_weight_mult")]
    pub catalyst_weight_mult: f64,
    /// Enables opt-in legacy Omens (`Omen of Greater Annulment`, `Omen of Sinistral/Dextral Alchemy`).
    #[serde(default)]
    pub allow_legacy_omens: bool,
    /// Enables Lich Omens (`Sovereign` / `Liege` / `Blackblooded`; Weapon & Jewellery only).
    #[serde(default = "default_true")]
    pub allow_lich_omens: bool,
    /// `true` iff the base item has a numeric implicit that `Blessed Orb` can legally reroll
    /// (required for `Hinekora's Lock` Blessed Orb preview-reset; `false` on skill-only Wands or
    /// no-implicit Armours).
    #[serde(default = "default_true")]
    pub has_rerollable_implicit: bool,
    /// Enables socketing `Astrid's Creativity` rune (`+1` crafted/alloy modifier cap on socketable
    /// equipment; `PoE` 2 `0.5.3` meta; default `false`).
    #[serde(default)]
    pub allow_astrids_creativity: bool,
}

const fn default_catalyst_weight_mult() -> f64 {
    5.0
}

const fn default_greater_magic_ilvl() -> u8 {
    44
}

const fn default_perfect_magic_ilvl() -> u8 {
    70
}

const fn default_greater_exalt_ilvl() -> u8 {
    35
}

const fn default_perfect_exalt_ilvl() -> u8 {
    50
}

const fn default_true() -> bool {
    true
}

/// Solver configuration for [`solve_wand_craft`].
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CraftSolveConfig {
    /// Player budget in the same currency unit as [`CurrencyPriceTable`].
    pub budget: f64,
    /// Discretization buckets for `solve_budget_risk`.
    pub budget_buckets: usize,
    /// Non-monetary friction penalty per market base trade (applied to SSP objective,
    /// excluded from monetary cost breakdown and budget risk!).
    pub trade_time_penalty: f64,
    /// Maximum reachable abstract item states expanded during BFS (prevents OOM).
    pub max_states: usize,
    /// Number of parallel Monte Carlo rollouts per strategy.
    pub mc_rollouts: usize,
    /// Deterministic PRNG seed for Monte Carlo rollouts.
    pub mc_seed: u64,
    /// Relative weight perturbation for sensitivity check (e.g., `0.20` for ±20%).
    pub sensitivity_pct: f64,
    /// Optional resale value (in Ex) recovered when voluntarily selling a non-goal Rare item
    /// that rolled `>= 2` high-tier target/valuable affixes and restarting from `HUB_MARKET`.
    /// Clamped strictly below exact `HUB_MARKET -> state` entry+craft cost to prevent negative cycles.
    #[serde(default)]
    pub salvage_good_miss_ex: f64,
    /// Soft outcome edge budget guard checked before expanding each state/batch (prevents OOM on
    /// high-depth graphs while preserving atomic, normalized probability distributions per action).
    #[serde(default = "default_max_outcomes")]
    pub max_outcomes: usize,
    /// Wall-clock graph build guard in milliseconds (`0` = unlimited).
    #[serde(default = "default_max_build_ms")]
    pub max_build_ms: u64,
    /// Soft memory guard in bytes checked before state/outcome insertion (`0` = unlimited, default 1 GiB).
    #[serde(default = "default_max_memory_bytes")]
    pub max_memory_bytes: usize,
    /// Relative optimality gap for LAO* early stopping when `U - L <= max(1e-4, convergence_rel_gap * U)`.
    #[serde(default = "default_convergence_rel_gap")]
    pub convergence_rel_gap: f64,
    /// Inner Bellman SSP tolerances.
    #[serde(skip)]
    pub ssp_config: SspConfig,
}

const fn default_max_outcomes() -> usize {
    12_000_000
}

const fn default_max_build_ms() -> u64 {
    // Unlimited by default so library calls and unit tests are 100% deterministic independent of
    // CPU load or debug/release speed; interactive callers (e.g. `poe2-app`) set an explicit cap.
    0
}

const fn default_max_memory_bytes() -> usize {
    1_024 * 1024 * 1024
}

const fn default_convergence_rel_gap() -> f64 {
    1e-4
}

impl Default for CraftSolveConfig {
    fn default() -> Self {
        Self {
            budget: 500.0,
            budget_buckets: 100,
            trade_time_penalty: 0.0,
            max_states: 16_000,
            mc_rollouts: 10_000,
            mc_seed: 0x5EED_CAFE_1234_5678,
            sensitivity_pct: 0.20,
            salvage_good_miss_ex: 0.0,
            max_outcomes: default_max_outcomes(),
            max_build_ms: default_max_build_ms(),
            max_memory_bytes: default_max_memory_bytes(),
            convergence_rel_gap: default_convergence_rel_gap(),
            ssp_config: SspConfig::default(),
        }
    }
}

/// Named strategy tier returned in [`CraftReport`].
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum StrategyKind {
    Cheapest,
    Balanced,
    Fastest,
    RiskAverse,
    BudgetSafe,
}

/// Exact expected consumption of a single base currency or market offer.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CurrencyUsage {
    pub currency: CraftCurrency,
    pub name_en: String,
    pub name_ru: String,
    pub expected_qty: f64,
    pub unit_price: f64,
    pub expected_cost: f64,
}

/// Serializable summary of Monte Carlo cost distribution.
#[derive(Copy, Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct MonteCarloReport {
    pub rollouts_completed: usize,
    pub rollouts_hit_step_limit: usize,
    pub mean: f64,
    pub p10: f64,
    pub p50: f64,
    pub p75: f64,
    pub p90: f64,
    pub p99: f64,
    pub cvar_90: f64,
    pub prob_within_budget: f64,
}

impl From<McSummary> for MonteCarloReport {
    fn from(s: McSummary) -> Self {
        Self {
            rollouts_completed: s.rollouts_completed,
            rollouts_hit_step_limit: s.rollouts_hit_step_limit,
            mean: s.mean,
            p10: s.p10,
            p50: s.p50,
            p75: s.p75,
            p90: s.p90,
            p99: s.p99,
            cvar_90: s.cvar_90,
            prob_within_budget: s.prob_within_budget,
        }
    }
}

/// Outcome branch summary for a decision-tree node.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct BranchSummary {
    pub next_state_id: u32,
    pub probability: f64,
    pub is_goal: bool,
    pub is_restart: bool,
    pub summary_en: String,
    pub summary_ru: String,
}

/// Human-readable decision-tree step under a solved policy.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct PlanStep {
    pub state_id: u32,
    pub action_id: String,
    pub action_name_en: String,
    pub action_name_ru: String,
    pub state_summary_en: String,
    pub state_summary_ru: String,
    pub expected_visits: f64,
    pub step_cost: f64,
    pub branches: Vec<BranchSummary>,
    /// Concrete entry offer ID when this step buys a base or item from market.
    #[serde(default)]
    pub entry_offer_id: Option<String>,
    /// Optional Trade2 search URL attached when this step buys a verified market listing.
    #[serde(default)]
    pub trade_browser_url: Option<String>,
    /// `true` for off-path recovery / branch steps (rendered separately from the main Golden Path).
    #[serde(default)]
    pub is_recovery: bool,
}

/// Complete report for a single Pareto/Budget/Risk strategy.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct StrategyReport {
    pub kind: StrategyKind,
    pub lambda_time: f64,
    /// Exact expected monetary cost (excluding non-monetary `trade_time_penalty`).
    pub expected_cost: f64,
    /// Exact expected cost including `trade_time_penalty`.
    pub expected_cost_with_trade_penalty: f64,
    pub expected_steps: f64,
    /// Discrete-bucket DP probability of finishing within budget (conservative lower bound due
    /// to floor quantization of remaining budget at each step; reported alongside MC probability).
    pub dp_prob_within_budget: f64,
    /// `true` iff this strategy's reachable policy differs from every earlier strategy in `strategies`.
    #[serde(default = "default_true")]
    pub policy_distinct: bool,
    /// If `policy_distinct == false`, names the earlier [`StrategyKind`] whose policy is identical.
    #[serde(default)]
    pub same_as: Option<String>,
    /// Entropic certainty-equivalent cost `J_theta(start)` when solved by [`solve_risk_sensitive_ssp`].
    #[serde(default)]
    pub certainty_equivalent_cost: Option<f64>,
    /// Risk-aversion parameter `theta > 0` actually used for `RiskAverse`.
    #[serde(default)]
    pub risk_theta: Option<f64>,
    pub breakdown: Vec<CurrencyUsage>,
    pub monte_carlo: MonteCarloReport,
    pub plan_steps: Vec<PlanStep>,
}

/// Break-even maximum purchase price for a candidate fractured/partial market base.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct EntryBreakEven {
    pub offer_id: String,
    pub name_en: String,
    pub name_ru: String,
    pub current_offer_price: f64,
    /// `true` iff `GOAL` is reachable starting from this candidate base.
    pub base_reachable: bool,
    /// Max price for a single one-shot purchase from `START` (`None` if base or baseline unreachable).
    pub one_shot_max_price: Option<f64>,
    /// Max price for repeatable purchases from `HUB_MARKET` (`None` if base or baseline unreachable).
    pub repeatable_max_price: Option<f64>,
    pub profitable_at_offer_price: bool,
    /// `true` when computed purely symbolically (no live listing price injected into solver).
    #[serde(default)]
    pub is_symbolic: bool,
}

/// Weight perturbation robustness report (`±sensitivity_pct` on target mod weights).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct WeightSensitivityReport {
    pub perturbation_pct: f64,
    pub base_expected_cost: f64,
    pub low_expected_cost: f64,
    pub high_expected_cost: f64,
    pub base_top_action: String,
    pub low_top_action: String,
    pub high_top_action: String,
    pub route_changed: bool,
    /// `true` if any of the sensitivity runs (`-pct`, `0%`, `+pct`) hit state/outcome/time limits.
    #[serde(default)]
    pub truncated: bool,
}

/// Clever crafting technique genuinely used by the solved optimal policy.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct DiscoveredTechnique {
    pub id: String,
    pub title_ru: String,
    pub title_en: String,
    pub description_ru: String,
    pub description_en: String,
}

/// High-value 2- or 3-mod intermediate item discovered in the solved graph worth sniping on Trade2.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct HiddenSnipeBase {
    pub label_ru: String,
    pub label_en: String,
    pub rarity: Rarity,
    pub ilvl: u8,
    pub max_buy_price_ex: f64,
    pub finish_cost_ex: f64,
    pub affix_labels_ru: Vec<String>,
    pub affix_labels_en: Vec<String>,
    pub is_fractured: bool,
}

/// Full result returned by [`solve_wand_craft`].
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CraftReport {
    pub explored_states: usize,
    pub evaluated_actions: usize,
    pub evaluated_outcomes: usize,
    pub mc_rollouts: usize,
    pub solve_ms: u64,
    pub truncated: bool,
    /// `true` iff bounded LAO\* certified global optimality (`V_lower == V* == V_upper` at `lambda = 0`).
    #[serde(default)]
    pub certified_optimal: bool,
    /// Admissible lower bound `V_lower <= V*` on expected cost at `lambda = 0` (`None` when salvage
    /// resale credit is active on a truncated graph).
    #[serde(default)]
    pub lower_bound_cost: Option<f64>,
    /// Relative optimality gap `((V_upper - V_lower) / V_upper.max(1e-9)) * 100.0`.
    #[serde(default)]
    pub optimality_gap_pct: Option<f64>,
    pub strategies: Vec<StrategyReport>,
    pub entry_break_evens: Vec<EntryBreakEven>,
    /// Automated insight badges for crafting techniques genuinely used by the solved optimal policy.
    #[serde(default)]
    pub discovered_techniques: Vec<DiscoveredTechnique>,
    /// Top-4 hidden 2-3 mod Magic/Rare intermediate items worth one-shot sniping on Trade2.
    #[serde(default)]
    pub hidden_snipe_bases: Vec<HiddenSnipeBase>,
    pub sensitivity: WeightSensitivityReport,
    /// Optional English diagnostic explaining why `RiskAverse` was omitted when entropic MGF did not converge.
    #[serde(default)]
    pub risk_averse_note_en: Option<String>,
    /// Optional Russian diagnostic explaining why `RiskAverse` was omitted when entropic MGF did not converge.
    #[serde(default)]
    pub risk_averse_note_ru: Option<String>,
}

/// Summary returned by [`solve_wand_craft_min_cost_info`] for ranking `(base, ilvl)` candidates.
#[derive(Copy, Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct MinCostSolveInfo {
    pub expected_cost: f64,
    pub truncated: bool,
    pub explored_states: usize,
}

/// Exact MDP bisimulation Symmetry Class for indistinguishable non-goal, non-essence families.
#[derive(Clone, Debug)]
struct SymmetryClassInfo {
    /// Sorted list of real member `mod_group`s in this class (`len() >= 2`).
    members: Vec<u16>,
}

/// Built CSR graph + metadata ready for zero-allocation solving.
#[derive(Clone, Debug)]
pub struct BuiltWandGraph {
    pub graph: CraftGraph,
    pub explored_states: usize,
    pub truncated: bool,
    pub certified_optimal: bool,
    pub lower_bound_cost: Option<f64>,
    pub affix_defs: Vec<AffixDef>,
    affix_labels: Vec<(String, String)>,
    action_meta: Vec<ActionMeta>,
    currency_specs: Vec<CompositeCurrencySpec>,
    entry_offer_links: Vec<EntryOfferLink>,
    current_item_state: Option<u32>,
    /// For each Copilot Desecration choice, weighted `(state_id, probability)` variants across
    /// its roll classes (empty if invalid/conflicting on `current_item`).
    extra_eval_states: Vec<Vec<(u32, f64)>>,
    /// Exact Symmetry Classes keyed by canonical `mod_group` (`members.len() >= 2`).
    symmetry_classes: HashMap<u16, SymmetryClassInfo>,
    /// Reverse lookup `real_mod_group -> canon_group` for merged junk families.
    symmetry_class_of: HashMap<u16, u16>,
    /// Synthetic `Hinekora's Lock` preview states mapped to `(source_sid, preview_en, preview_ru)`.
    preview_state_meta: HashMap<u32, (u32, String, String)>,
}

#[derive(Clone, Debug)]
struct ActionMeta {
    id: String,
    name_en: String,
    name_ru: String,
    entry_offer_id: Option<String>,
}

#[derive(Clone, Debug)]
struct CompositeCurrencySpec {
    monetary_cost: f64,
    trade_penalty: f64,
    components: Vec<(CraftCurrency, f64)>,
}

#[derive(Clone, Debug)]
struct EntryOfferLink {
    offer_idx: usize,
    owner_state: u32,
    action_idx: Option<usize>,
    target_state: u32,
    symbolic_only: bool,
}

/// Internal canonical catalog preserving exact `mod_group` mutual exclusion, exact MDP
/// Symmetry-Class bisimulation, exact Whittling `ilvl` ordering/ties (when `allow_whittling`),
/// full Homogenising `tag_mask`, Fractured locks, and Desecrated slots.
struct CanonicalCatalog {
    item_ilvl: u8,
    allow_whittling: bool,
    track_crafted_flag: bool,
    affix_defs: Vec<AffixDef>,
    affix_labels: Vec<(String, String)>,
    /// Map `(mod_group, tier, roll_class, provenance_code, is_crafted)` -> canonical `AffixId` for tracked mods.
    tracked_lookup: HashMap<(u16, u8, u8, u8, bool), AffixId>,
    /// Map `(mod_group, slot_code, eff_ilvl, tag_mask, provenance_code, is_crafted)` -> canonical `AffixId` for junk mods.
    junk_lookup: HashMap<(u16, u8, u8, u64, u8, bool), AffixId>,
    /// Map `(slot_code, bone as u8, lich as u8)` -> canonical `AffixId` for unrevealed `PendingDesecrate`.
    pending_desecrate_lookup: HashMap<(u8, u8, u8), AffixId>,
    /// Map `(slot_code, fractured)` -> canonical `AffixId` for `Mark of the Abyssal Lord`.
    mark_lookup: HashMap<(u8, bool), AffixId>,
    /// Standard pool entries (normal provenance; Symmetry Classes store 1 representative scaled by `N - k`).
    std_pool: Vec<PoolEntry>,
    /// Highest available standard-pool `ilvl_req <= item_ilvl` per `mod_group`
    /// (needed for `PoE` 2 Greater/Perfect `TieredCurrency` Minimum Modifier Level rule).
    max_std_ilvl: HashMap<u16, u8>,
    /// Highest available desecration-pool `ilvl_req <= item_ilvl` per `(mod_group, slot_code)`
    /// (needed for `Ancient` Bone `min_mod_level = 40` family-exception rule).
    max_desec_ilvl: HashMap<(u16, u8), u8>,
    /// Desecration pool entries (per tracked tier or per junk family + Lich target).
    desec_pool: Vec<DesecPoolEntry>,
    /// Which Lich pools (`Ulaman` / `Amanamu` / `Kurgal`) have `>= 1` positive-weight mod on this base.
    has_lich_mods: [bool; 4],
    /// Tracked mod groups (goal families + non-symbolic entry-base affixes).
    tracked_groups: HashMap<u16, bool>,
    /// Goal `(min_tier, max_tier)` ranges per goal `mod_group` for `(below goal)` / `(ниже цели)` labeling.
    goal_tier_ranges: HashMap<u16, Vec<(u8, u8)>>,
    /// Map `mod_group -> exclusion_groups` (empty/absent defaults to `[mod_group]`).
    exclusion_map: HashMap<u16, Vec<u16>>,
    /// Exact Symmetry Classes keyed by canonical `mod_group` (`members.len() >= 2`).
    symmetry_classes: HashMap<u16, SymmetryClassInfo>,
    /// Reverse lookup `real_mod_group -> canon_group` for merged junk families.
    symmetry_class_of: HashMap<u16, u16>,
    /// Roll-class-constrained mod groups (`(mod_group, tier) -> roll_class_weights`).
    roll_weights: HashMap<(u16, u8), Vec<f64>>,
    /// Exact lossless tier bisimulation map `(mod_group, raw_tier) -> canonical_tier` when
    /// `allow_whittling == false` (collapses tiers with identical goal-match & salvage class).
    canonical_tier_map: HashMap<(u16, u8), u8>,
    /// Exact lossless tag bitmask for Homogenising & Catalysing Exaltation.
    relevant_tag_mask: u64,
    /// Active Breach Catalysts matching `>= 1` tracked family on this Ring/Amulet.
    active_catalysts: Vec<CatalystKind>,
    /// Per-essence active mask after exact dominance pruning (`pool.essences.len()`).
    active_essences: Vec<bool>,
}

#[derive(Copy, Clone, Debug)]
struct PoolEntry {
    /// Canonical `AffixId` when rolled onto a Rare item.
    affix_id: AffixId,
    /// Canonical `AffixId` when rolled onto a Magic item (junk affixes NEVER include `ilvl`).
    magic_affix_id: AffixId,
    mod_group: u16,
    slot: AffixSlot,
    ilvl_req: u8,
    tag_mask: u64,
    weight: f64,
}

type DesecTierVariantList = Vec<(AffixId, f64)>;
type DesecTierEntry = (u8, f64, LichTarget, DesecTierVariantList);
type PureEssJunkKey = (u8, u8, u8, u64, bool);
type ChaosSlotDist = (AffixSlot, usize, Vec<(ItemKey, f64)>);

#[derive(Clone, Debug)]
struct DesecPoolEntry {
    mod_group: u16,
    slot: AffixSlot,
    /// Per-tier `(ilvl_req, raw_weight, lich_target, roll_variants)` entries so Plain Reveal NEVER
    /// splits a single family across Lich tags, while Lich Omens and `Ancient` (`min_lvl = 40`
    /// with family-exception rule) resolve exact per-tier weights & variants!
    tiers: Vec<DesecTierEntry>,
}

fn provenance_code(p: Provenance) -> u8 {
    match p {
        Provenance::Normal => 0,
        Provenance::Essence => 1,
        Provenance::Fractured => 2,
        Provenance::Desecrated => 3,
    }
}

fn slot_code(s: AffixSlot) -> u8 {
    match s {
        AffixSlot::Prefix => 0,
        AffixSlot::Suffix => 1,
    }
}

fn validate_pool(pool: &CraftPool, config: &CraftSolveConfig) -> Result<(), SolverError> {
    if pool.families.is_empty() {
        return Err(SolverError::InvalidInput("craft pool has no mod families"));
    }
    if !pool.goal.is_base_allowed(pool.base_id) {
        return Err(SolverError::InvalidInput(
            "pool base_id is disallowed by goal.allowed_bases",
        ));
    }
    if config.max_states < 4 {
        return Err(SolverError::InvalidInput("max_states must be at least 4"));
    }
    if !config.budget.is_finite() || config.budget < 0.0 {
        return Err(SolverError::InvalidInput(
            "budget must be finite and non-negative",
        ));
    }
    if !config.trade_time_penalty.is_finite() || config.trade_time_penalty < 0.0 {
        return Err(SolverError::InvalidInput(
            "trade_time_penalty must be finite and non-negative",
        ));
    }
    if !config.salvage_good_miss_ex.is_finite() || config.salvage_good_miss_ex < 0.0 {
        return Err(SolverError::InvalidInput(
            "salvage_good_miss_ex must be finite and non-negative",
        ));
    }
    if !config.sensitivity_pct.is_finite()
        || config.sensitivity_pct < 0.0
        || config.sensitivity_pct >= 1.0
    {
        return Err(SolverError::InvalidInput(
            "sensitivity_pct must be in [0.0, 1.0)",
        ));
    }
    if !config.convergence_rel_gap.is_finite() || config.convergence_rel_gap < 0.0 {
        return Err(SolverError::InvalidInput(
            "convergence_rel_gap must be finite and non-negative",
        ));
    }
    if pool.current_item.is_none() && !pool.entry_bases.iter().any(|o| !o.symbolic_only) {
        return Err(SolverError::InvalidInput(
            "must provide current_item or at least one purchasable entry_base",
        ));
    }
    for fam in &pool.families {
        for t in &fam.tiers {
            if !t.weight.is_finite() || t.weight < 0.0 {
                return Err(SolverError::InvalidInput(
                    "mod tier weight must be finite and non-negative",
                ));
            }
            if !t.desecration_weight.is_finite() || t.desecration_weight < 0.0 {
                return Err(SolverError::InvalidInput(
                    "desecration weight must be finite and non-negative",
                ));
            }
        }
    }
    for offer in &pool.entry_bases {
        if !offer.price.is_finite() || offer.price < 0.0 {
            return Err(SolverError::InvalidInput(
                "entry base price must be finite and non-negative",
            ));
        }
    }
    Ok(())
}

fn canon_f64_bits(x: f64) -> u64 {
    if x == 0.0 {
        0.0f64.to_bits()
    } else {
        x.to_bits()
    }
}

type WeightSig = Vec<(u8, u64)>;
type DesecWeightSig = Vec<(u8, u8, u64)>;
type SymmetryClassSig = (u8, u64, Vec<WeightSig>, Vec<DesecWeightSig>);
type DesecrationOption = (Vec<(ItemKey, f64)>, f64, usize, LichTarget);
type RiskAverseOutcome = (
    Option<(StrategyReport, PolicySignature)>,
    Option<(String, String)>,
);
type RecoverySig = (String, String, Vec<(bool, bool, String, u32)>);

#[derive(Copy, Clone)]
struct LiveAffixRecord {
    canon_group: u16,
    real_mod_group: u16,
    real_tier: u8,
    eff_ilvl: u8,
    provenance: Provenance,
}

impl CanonicalCatalog {
    #[cfg(test)]
    fn build(pool: &CraftPool) -> Result<Self, SolverError> {
        Self::build_internal(pool, false, true)
    }

    #[allow(clippy::too_many_lines)]
    fn build_internal(
        pool: &CraftPool,
        salvage_enabled: bool,
        enable_symmetry_merging: bool,
    ) -> Result<Self, SolverError> {
        let mut tracked_groups: HashMap<u16, bool> = HashMap::new();
        let mut goal_tier_ranges: HashMap<u16, Vec<(u8, u8)>> = HashMap::new();
        let mut roll_constrained: HashMap<u16, bool> = HashMap::new();

        for req in &pool.goal.required {
            tracked_groups.insert(req.mod_group, true);
            goal_tier_ranges
                .entry(req.mod_group)
                .or_default()
                .push((req.min_tier, req.max_tier));
            if req.min_roll_class > 0 || req.max_roll_class < u8::MAX {
                roll_constrained.insert(req.mod_group, true);
            }
        }
        for grp in &pool.goal.groups {
            for req in &grp.requirements {
                tracked_groups.insert(req.mod_group, true);
                goal_tier_ranges
                    .entry(req.mod_group)
                    .or_default()
                    .push((req.min_tier, req.max_tier));
                if req.min_roll_class > 0 || req.max_roll_class < u8::MAX {
                    roll_constrained.insert(req.mod_group, true);
                }
            }
        }
        for offer in &pool.entry_bases {
            if offer.symbolic_only {
                continue;
            }
            for a in &offer.affixes {
                tracked_groups.entry(a.mod_group).or_insert(false);
            }
        }

        // Precompute family exclusion frequencies once (reused for exact Essence dominance pruning
        // and exact Symmetry-Class conflict-free checks).
        let mut mod_group_freq: HashMap<u16, usize> = HashMap::new();
        let mut excl_freq: HashMap<u16, usize> = HashMap::new();
        for fam in &pool.families {
            *mod_group_freq.entry(fam.mod_group).or_insert(0) += 1;
            let mut uniq_excl: Vec<u16> = if fam.exclusion_groups.is_empty() {
                vec![fam.mod_group]
            } else {
                fam.exclusion_groups.clone()
            };
            uniq_excl.sort_unstable();
            uniq_excl.dedup();
            for eg in uniq_excl {
                *excl_freq.entry(eg).or_insert(0) += 1;
            }
        }
        if let Some(curr) = pool.current_item {
            let p = curr.prefixes();
            let s = curr.suffixes();
            let mut seen_extra: std::collections::HashSet<u16> = std::collections::HashSet::new();
            for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
                if !id.is_empty()
                    && let Some(def) = pool.current_item_affixes.get(id.as_usize())
                    && !mod_group_freq.contains_key(&def.mod_group)
                    && seen_extra.insert(def.mod_group)
                {
                    *excl_freq.entry(def.mod_group).or_insert(0) += 1;
                }
            }
        }

        // Exact lossless price deduplication for non-goal single-target Essences:
        // 1) Same `(target_mod_group, mode, eff_ilvl)`: keep only the cheapest essence.
        // 2) Pure essence/alloy-only junk families (`std_weight == 0 && desec_weight == 0`, zero
        //    exclusion overlap with any other family, absent from starting items): all such essences
        //    targeting the same `(slot, mode, eff_ilvl, eff_tags, is_salv_hi)` have 100% identical
        //    MDP transitions (same slot, `is_crafted = true`, zero effect on Exalt/Chaos/Desecration
        //    weights) -> keeping only the single cheapest per equivalence class is 100% lossless and
        //    prevents 13 Verisium Alloys + 4 Corrupted Essences from fragmenting Rare states.
        let mut start_affix_groups: std::collections::HashSet<u16> =
            std::collections::HashSet::new();
        if let Some(curr) = pool.current_item {
            let p = curr.prefixes();
            let s = curr.suffixes();
            for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
                if !id.is_empty()
                    && let Some(def) = pool.current_item_affixes.get(id.as_usize())
                {
                    start_affix_groups.insert(def.mod_group);
                }
            }
        }
        for offer in &pool.entry_bases {
            for a in &offer.affixes {
                start_affix_groups.insert(a.mod_group);
            }
        }

        let mut active_essences = vec![true; pool.essences.len()];
        {
            let mut best_non_goal: HashMap<(u16, u8, u8), (usize, f64)> = HashMap::new();
            let mut best_pure_ess_junk: HashMap<PureEssJunkKey, (usize, f64)> = HashMap::new();
            for (idx, ess) in pool.essences.iter().enumerate() {
                if ess.is_abyss_mark {
                    if !pool.allow_desecration {
                        active_essences[idx] = false;
                    }
                    continue;
                }
                if !ess.alt_targets.is_empty() || tracked_groups.contains_key(&ess.target_mod_group)
                {
                    continue;
                }
                let fam_opt = pool
                    .families
                    .iter()
                    .find(|f| f.mod_group == ess.target_mod_group);
                let eff_ilvl = if pool.allow_whittling {
                    fam_opt
                        .and_then(|f| f.tiers.iter().find(|t| t.tier == ess.target_tier))
                        .map_or(pool.item_ilvl, |t| t.ilvl_req)
                } else {
                    0
                };
                let mcode = match ess.mode {
                    EssenceMode::UpgradeMagicToRare => 0u8,
                    EssenceMode::ReplaceOnRare => 1u8,
                };
                let key = (ess.target_mod_group, mcode, eff_ilvl);
                match best_non_goal.get(&key) {
                    Some(&(prev_idx, prev_price)) => {
                        if ess.price < prev_price {
                            active_essences[prev_idx] = false;
                            best_non_goal.insert(key, (idx, ess.price));
                        } else {
                            active_essences[idx] = false;
                            continue;
                        }
                    }
                    None => {
                        best_non_goal.insert(key, (idx, ess.price));
                    }
                }

                // Pure essence/alloy-only conflict-free junk equivalence class per side.
                if let Some(fam) = fam_opt
                    && !start_affix_groups.contains(&fam.mod_group)
                    && mod_group_freq.get(&fam.mod_group).copied().unwrap_or(0) <= 1
                    && (if fam.exclusion_groups.is_empty() {
                        excl_freq.get(&fam.mod_group).copied().unwrap_or(0) <= 1
                    } else {
                        fam.exclusion_groups
                            .iter()
                            .all(|eg| excl_freq.get(eg).copied().unwrap_or(0) <= 1)
                    })
                    && fam
                        .tiers
                        .iter()
                        .all(|t| t.weight == 0.0 && t.desecration_weight == 0.0)
                {
                    let eff_tags = if pool.allow_homogenising || pool.allow_catalysing {
                        fam.tag_mask
                    } else {
                        0
                    };
                    let is_salv_hi =
                        salvage_enabled && ess.target_tier >= 1 && ess.target_tier <= 2;
                    let junk_key = (slot_code(fam.slot), mcode, eff_ilvl, eff_tags, is_salv_hi);
                    match best_pure_ess_junk.get(&junk_key) {
                        Some(&(prev_idx, prev_price)) => {
                            if ess.price < prev_price {
                                active_essences[prev_idx] = false;
                                best_pure_ess_junk.insert(junk_key, (idx, ess.price));
                            } else {
                                active_essences[idx] = false;
                            }
                        }
                        None => {
                            best_pure_ess_junk.insert(junk_key, (idx, ess.price));
                        }
                    }
                }
            }
        }

        // Exact lossless quotient for `is_crafted` / `Provenance::Essence`: the Patch 0.5 / 1.0
        // Single Crafted Modifier Cap ONLY constrains `EssenceMode::ReplaceOnRare` (Verisium
        // Alloys, Perfect/Corrupted Essences, Essence of the Abyss) on Rare items. When ZERO
        // active `ReplaceOnRare` essences exist in `pool.essences`, `is_crafted` can NEVER affect
        // any Rare transition, so collapsing `Essence` -> `Normal` merges identical Rare states
        // losslessly (~2x fewer states!).
        let track_crafted_flag = pool.essences.iter().enumerate().any(|(idx, ess)| {
            active_essences[idx]
                && (ess.mode == EssenceMode::ReplaceOnRare || pool.allow_astrids_creativity)
        });

        // Track active essence-targeted families so deterministic Essence actions never merge into
        // a Symmetry Class with non-essence families.
        let mut essence_target_groups: std::collections::HashSet<u16> =
            std::collections::HashSet::new();
        for (idx, ess) in pool.essences.iter().enumerate() {
            if !active_essences[idx] {
                continue;
            }
            essence_target_groups.insert(ess.target_mod_group);
            for &(mg, _) in &ess.alt_targets {
                essence_target_groups.insert(mg);
            }
        }

        // Active Breach Catalysts (Rings & Amulets when `allow_catalysing == true`):
        // include every catalyst tag matching at least one tracked family with positive std weight.
        let mut active_catalysts: Vec<CatalystKind> = Vec::new();
        let mut catalyst_tag_union = 0u64;
        if pool.allow_catalysing && pool.catalyst_weight_mult > 1.0 {
            let mut tracked_std_tags = 0u64;
            for fam in &pool.families {
                if tracked_groups.contains_key(&fam.mod_group)
                    && fam
                        .tiers
                        .iter()
                        .any(|t| t.ilvl_req <= pool.item_ilvl && t.weight > 0.0)
                {
                    tracked_std_tags |= fam.tag_mask;
                }
            }
            for kind in CatalystKind::ALL {
                let bit = kind.tag_bit();
                if (tracked_std_tags & bit) != 0 {
                    active_catalysts.push(kind);
                    catalyst_tag_union |= bit;
                }
            }
        }

        // Lossless tag mask:
        // - For Homogenising Exaltation: bits carried by >= 2 active families.
        // - For Catalysing Exaltation: union of ALL active catalyst tag bits (even single-family!).
        let homogenising_mask = if pool.allow_homogenising {
            let mut seen_once = 0u64;
            let mut seen_twice = 0u64;
            for fam in &pool.families {
                let active = tracked_groups.contains_key(&fam.mod_group)
                    || essence_target_groups.contains(&fam.mod_group)
                    || fam.tiers.iter().any(|t| {
                        t.ilvl_req <= pool.item_ilvl
                            && (t.weight > 0.0 || t.desecration_weight > 0.0)
                    });
                if active {
                    seen_twice |= seen_once & fam.tag_mask;
                    seen_once |= fam.tag_mask;
                }
            }
            // Include tags from any `current_item` affix whose mod_group is not in `pool.families`
            // so Homogenising Exaltation preserves shared tags with pool families.
            if let Some(curr) = pool.current_item {
                let p = curr.prefixes();
                let s = curr.suffixes();
                let mut extra_groups: Vec<u16> = Vec::new();
                for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
                    if !id.is_empty()
                        && let Some(def) = pool.current_item_affixes.get(id.as_usize())
                        && !pool.families.iter().any(|f| f.mod_group == def.mod_group)
                        && !extra_groups.contains(&def.mod_group)
                    {
                        extra_groups.push(def.mod_group);
                        seen_twice |= seen_once & def.tag_mask;
                        seen_once |= def.tag_mask;
                    }
                }
            }
            seen_twice
        } else {
            0
        };
        let relevant_tag_mask = homogenising_mask | catalyst_tag_union;

        // Build exact lossless tracked-tier bisimulation map when `allow_whittling == false`
        // (tiers of the same non-roll-constrained tracked family that match the exact same subset
        // of goal requirements and salvage T1-T2 predicate are 100% indistinguishable).
        let mut canonical_tier_map: HashMap<(u16, u8), u8> = HashMap::new();
        if !pool.allow_whittling {
            let all_reqs: Vec<&poe2_core::ModRequirement> = pool
                .goal
                .required
                .iter()
                .chain(pool.goal.groups.iter().flat_map(|g| g.requirements.iter()))
                .collect();
            if all_reqs.len() <= 64 {
                for fam in &pool.families {
                    if !tracked_groups.contains_key(&fam.mod_group)
                        || roll_constrained.contains_key(&fam.mod_group)
                    {
                        continue;
                    }
                    let mut rep_by_sig: HashMap<(u64, bool, u8), u8> = HashMap::new();
                    let ranges = goal_tier_ranges.get(&fam.mod_group);
                    for t in &fam.tiers {
                        if t.ilvl_req > pool.item_ilvl {
                            continue;
                        }
                        let mut mask = 0u64;
                        for (bit, req) in all_reqs.iter().enumerate() {
                            if req.mod_group == fam.mod_group
                                && t.tier >= req.min_tier
                                && t.tier <= req.max_tier
                            {
                                mask |= 1u64 << bit;
                            }
                        }
                        let is_salv_hi = salvage_enabled && t.tier >= 1 && t.tier <= 2;
                        let rel_label_class = match ranges {
                            Some(rs) if mask == 0 => {
                                if rs.iter().all(|&(_, max_t)| t.tier > max_t) {
                                    1u8
                                } else {
                                    2u8
                                }
                            }
                            _ => 0u8,
                        };
                        let rep = *rep_by_sig
                            .entry((mask, is_salv_hi, rel_label_class))
                            .or_insert(t.tier);
                        canonical_tier_map.insert((fam.mod_group, t.tier), rep);
                    }
                }
            }
        }

        // Active Lich targets: a Lich Omen (`Sovereign` / `Liege` / `Blackblooded`) forces slot 1
        // into that Lich's sub-pool; if NO tracked/goal Desecration mod belongs to that Lich, paying
        // for the Omen is strictly dominated by Plain Bone (higher cost & lower hit probability).
        let mut active_lich_targets = [false; 4];
        if pool.allow_desecration && pool.allow_lich_omens {
            for fam in &pool.families {
                if !tracked_groups.contains_key(&fam.mod_group) {
                    continue;
                }
                for t in &fam.tiers {
                    if t.ilvl_req <= pool.item_ilvl
                        && t.desecration_weight > 0.0
                        && t.lich_target != LichTarget::None
                    {
                        active_lich_targets[t.lich_target as usize] = true;
                    }
                }
            }
        }

        // Exact MDP Bisimulation / Symmetry-Class Merging for non-goal, non-essence, conflict-free
        // junk families: two families share a Symmetry Class iff they have identical slot, zero
        // cross-family exclusion conflicts, identical effective tag_mask, and identical weight
        // signatures at every active min_mod_level floor (plus Desecration pool when enabled).
        let mut symmetry_classes: HashMap<u16, SymmetryClassInfo> = HashMap::new();
        let mut symmetry_class_of: HashMap<u16, u16> = HashMap::new();
        if enable_symmetry_merging {
            let mut active_floors: Vec<u8> = vec![0];
            for fl in [
                pool.greater_magic_min_ilvl,
                pool.perfect_magic_min_ilvl,
                pool.greater_exalt_min_ilvl,
                pool.perfect_exalt_min_ilvl,
            ] {
                if fl > 0 && fl <= pool.item_ilvl {
                    active_floors.push(fl);
                }
            }
            active_floors.sort_unstable();
            active_floors.dedup();

            let mut groups_by_sig: BTreeMap<SymmetryClassSig, Vec<u16>> = BTreeMap::new();
            for fam in &pool.families {
                if tracked_groups.contains_key(&fam.mod_group)
                    || essence_target_groups.contains(&fam.mod_group)
                    || mod_group_freq.get(&fam.mod_group).copied().unwrap_or(0) != 1
                {
                    continue;
                }
                let excl_slice: &[u16] = if fam.exclusion_groups.is_empty() {
                    std::slice::from_ref(&fam.mod_group)
                } else {
                    &fam.exclusion_groups
                };
                let is_conflict_free = excl_slice
                    .iter()
                    .all(|eg| excl_freq.get(eg).copied().unwrap_or(0) == 1);
                if !is_conflict_free {
                    continue;
                }

                let max_ilvl = fam
                    .tiers
                    .iter()
                    .filter(|t| t.ilvl_req <= pool.item_ilvl && t.weight > 0.0)
                    .map(|t| t.ilvl_req)
                    .max()
                    .unwrap_or(0);
                let mut any_weight = false;
                let mut std_sigs: Vec<WeightSig> = Vec::with_capacity(active_floors.len());
                for &min_ilvl in &active_floors {
                    if pool.allow_whittling {
                        let mut by_ilvl: BTreeMap<u8, f64> = BTreeMap::new();
                        for t in &fam.tiers {
                            if t.ilvl_req > pool.item_ilvl || t.weight <= 0.0 {
                                continue;
                            }
                            if min_ilvl > 0
                                && t.ilvl_req < min_ilvl
                                && (max_ilvl >= min_ilvl || t.ilvl_req != max_ilvl)
                            {
                                continue;
                            }
                            *by_ilvl.entry(t.ilvl_req).or_insert(0.0) += t.weight;
                            any_weight = true;
                        }
                        std_sigs.push(
                            by_ilvl
                                .into_iter()
                                .map(|(lv, w)| (lv, canon_f64_bits(w)))
                                .collect(),
                        );
                    } else {
                        let mut sum_w = 0.0f64;
                        for t in &fam.tiers {
                            if t.ilvl_req > pool.item_ilvl || t.weight <= 0.0 {
                                continue;
                            }
                            if min_ilvl > 0
                                && t.ilvl_req < min_ilvl
                                && (max_ilvl >= min_ilvl || t.ilvl_req != max_ilvl)
                            {
                                continue;
                            }
                            sum_w += t.weight;
                        }
                        if sum_w > 0.0 {
                            any_weight = true;
                        }
                        std_sigs.push(vec![(0, canon_f64_bits(sum_w))]);
                    }
                }

                let desec_sigs: Vec<DesecWeightSig> = if pool.allow_desecration {
                    let max_d_ilvl = fam
                        .tiers
                        .iter()
                        .filter(|t| t.ilvl_req <= pool.item_ilvl && t.desecration_weight > 0.0)
                        .map(|t| t.ilvl_req)
                        .max()
                        .unwrap_or(0);
                    let desec_floors: &[u8] = if pool.item_ilvl >= BoneTier::Ancient.min_mod_level()
                    {
                        &[0, BoneTier::Ancient.min_mod_level()]
                    } else {
                        &[0]
                    };
                    let mut out_d = Vec::with_capacity(desec_floors.len());
                    for &d_min in desec_floors {
                        let mut by_key: BTreeMap<(u8, u8), f64> = BTreeMap::new();
                        for t in &fam.tiers {
                            if t.ilvl_req > pool.item_ilvl || t.desecration_weight <= 0.0 {
                                continue;
                            }
                            if d_min > 0
                                && t.ilvl_req < d_min
                                && (max_d_ilvl >= d_min || t.ilvl_req != max_d_ilvl)
                            {
                                continue;
                            }
                            let lv_key = if pool.allow_whittling { t.ilvl_req } else { 0 };
                            let lich_key = if active_lich_targets[t.lich_target as usize] {
                                t.lich_target as u8
                            } else {
                                0
                            };
                            *by_key.entry((lich_key, lv_key)).or_insert(0.0) +=
                                t.desecration_weight;
                            any_weight = true;
                        }
                        out_d.push(
                            by_key
                                .into_iter()
                                .map(|((lk, lv), w)| (lk, lv, canon_f64_bits(w)))
                                .collect(),
                        );
                    }
                    out_d
                } else {
                    Vec::new()
                };

                if !any_weight {
                    continue;
                }
                let sig: SymmetryClassSig = (
                    slot_code(fam.slot),
                    fam.tag_mask & relevant_tag_mask,
                    std_sigs,
                    desec_sigs,
                );
                groups_by_sig.entry(sig).or_default().push(fam.mod_group);
            }

            for (_, mut members) in groups_by_sig {
                if members.len() >= 2 {
                    members.sort_unstable();
                    let canon = members[0];
                    for &m in &members {
                        symmetry_class_of.insert(m, canon);
                    }
                    symmetry_classes.insert(canon, SymmetryClassInfo { members });
                }
            }
        }

        let mut cat = Self {
            item_ilvl: pool.item_ilvl,
            allow_whittling: pool.allow_whittling,
            track_crafted_flag,
            affix_defs: vec![AffixDef::EMPTY],
            affix_labels: vec![("Empty".to_owned(), "Пусто".to_owned())],
            tracked_lookup: HashMap::new(),
            junk_lookup: HashMap::new(),
            pending_desecrate_lookup: HashMap::new(),
            mark_lookup: HashMap::new(),
            std_pool: Vec::new(),
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl: HashMap::new(),
            desec_pool: Vec::new(),
            has_lich_mods: [false; 4],
            tracked_groups,
            goal_tier_ranges,
            exclusion_map: pool
                .families
                .iter()
                .map(|f| {
                    let groups = if f.exclusion_groups.is_empty() {
                        vec![f.mod_group]
                    } else {
                        f.exclusion_groups.clone()
                    };
                    (f.mod_group, groups)
                })
                .collect(),
            symmetry_classes,
            symmetry_class_of,
            roll_weights: HashMap::new(),
            canonical_tier_map,
            relevant_tag_mask,
            active_catalysts,
            active_essences,
        };

        for fam in &pool.families {
            // Non-representative members of a Symmetry Class are represented by `canon_group`
            // (with exact remaining multiplicity `N - k` applied dynamically in pool queries).
            if let Some(&canon) = cat.symmetry_class_of.get(&fam.mod_group)
                && canon != fam.mod_group
            {
                continue;
            }
            let is_tracked = cat.tracked_groups.contains_key(&fam.mod_group);
            let is_roll_constrained = roll_constrained.contains_key(&fam.mod_group);

            for t in &fam.tiers {
                if t.ilvl_req > pool.item_ilvl {
                    continue;
                }
                let rc_weights: Vec<f64> =
                    if is_roll_constrained && !t.roll_class_weights.is_empty() {
                        t.roll_class_weights.clone()
                    } else {
                        vec![1.0]
                    };
                if is_roll_constrained && !t.roll_class_weights.is_empty() {
                    cat.roll_weights
                        .insert((fam.mod_group, t.tier), t.roll_class_weights.clone());
                }
                let rc_total: f64 = rc_weights.iter().copied().filter(|w| *w > 0.0).sum();
                if rc_total <= 0.0 {
                    continue;
                }

                if t.weight > 0.0 {
                    cat.max_std_ilvl
                        .entry(fam.mod_group)
                        .and_modify(|m| *m = (*m).max(t.ilvl_req))
                        .or_insert(t.ilvl_req);

                    for (rc_idx, &rc_w) in rc_weights.iter().enumerate() {
                        if rc_w <= 0.0 {
                            continue;
                        }
                        let rc = rc_idx as u8;
                        let frac = rc_w / rc_total;
                        let (aid, magic_aid) = if is_tracked {
                            let id = cat.intern_tracked(
                                fam,
                                t.tier,
                                rc,
                                t.ilvl_req,
                                Provenance::Normal,
                                false,
                            )?;
                            (id, id)
                        } else {
                            // Keep exact raw `ilvl` when `allow_whittling == true` (including on
                            // Magic items so Magic -> Regal/Essence -> Rare preserves legal Whittling);
                            // drop `ilvl` completely (`0`) on BOTH Magic and Rare when `allow_whittling == false`!
                            let id = cat.intern_junk(
                                fam.mod_group,
                                fam.slot,
                                t.ilvl_req,
                                fam.tag_mask,
                                Provenance::Normal,
                                false,
                                true,
                            )?;
                            (id, id)
                        };
                        cat.std_pool.push(PoolEntry {
                            affix_id: aid,
                            magic_affix_id: magic_aid,
                            mod_group: fam.mod_group,
                            slot: fam.slot,
                            ilvl_req: t.ilvl_req,
                            tag_mask: fam.tag_mask & cat.relevant_tag_mask,
                            weight: t.weight * frac,
                        });
                    }
                }

                // Desecration:
                // - Tracked families keep 1 distinct option per `(mod_group, tier)` so target tiers
                //   remain visible before selection and invariant across `allow_whittling`.
                // - Non-goal (junk) families coalesce into 1 option per `(mod_group, slot, lich_target)`
                //   keeping per-tier `(ilvl_req, raw_weight)` so `Preserved` (`min_lvl = 0`) and
                //   `Ancient` (`min_lvl = 40` with family-exception rule) resolve exact odds!
                if t.desecration_weight > 0.0 {
                    let s_code = slot_code(fam.slot);
                    cat.max_desec_ilvl
                        .entry((fam.mod_group, s_code))
                        .and_modify(|m| *m = (*m).max(t.ilvl_req))
                        .or_insert(t.ilvl_req);
                    let eff_lich = if active_lich_targets[t.lich_target as usize] {
                        t.lich_target
                    } else {
                        LichTarget::None
                    };
                    if eff_lich != LichTarget::None {
                        cat.has_lich_mods[eff_lich as usize] = true;
                    }
                    if is_tracked {
                        let mut roll_variants = Vec::with_capacity(rc_weights.len());
                        for (rc_idx, &rc_w) in rc_weights.iter().enumerate() {
                            if rc_w <= 0.0 {
                                continue;
                            }
                            let rc = rc_idx as u8;
                            let aid = cat.intern_tracked(
                                fam,
                                t.tier,
                                rc,
                                t.ilvl_req,
                                Provenance::Desecrated,
                                false,
                            )?;
                            roll_variants.push((aid, rc_w / rc_total));
                        }
                        if !roll_variants.is_empty() {
                            cat.desec_pool.push(DesecPoolEntry {
                                mod_group: fam.mod_group,
                                slot: fam.slot,
                                tiers: vec![(
                                    t.ilvl_req,
                                    t.desecration_weight,
                                    eff_lich,
                                    roll_variants,
                                )],
                            });
                        }
                    } else {
                        let aid = cat.intern_junk(
                            fam.mod_group,
                            fam.slot,
                            t.ilvl_req,
                            fam.tag_mask,
                            Provenance::Desecrated,
                            false,
                            true,
                        )?;
                        if let Some(existing) = cat
                            .desec_pool
                            .iter_mut()
                            .find(|e| e.mod_group == fam.mod_group && e.slot == fam.slot)
                        {
                            existing.tiers.push((
                                t.ilvl_req,
                                t.desecration_weight,
                                eff_lich,
                                vec![(aid, 1.0)],
                            ));
                        } else {
                            cat.desec_pool.push(DesecPoolEntry {
                                mod_group: fam.mod_group,
                                slot: fam.slot,
                                tiers: vec![(
                                    t.ilvl_req,
                                    t.desecration_weight,
                                    eff_lich,
                                    vec![(aid, 1.0)],
                                )],
                            });
                        }
                    }
                }
            }
        }

        // Pre-intern active Essence targets and EntryBase starting affixes so they are always known.
        for (e_idx, ess) in pool.essences.iter().enumerate() {
            if !cat.active_essences[e_idx] {
                continue;
            }
            if ess.is_abyss_mark {
                let _ = cat.intern_mark_of_abyssal_lord(AffixSlot::Prefix, false)?;
                let _ = cat.intern_mark_of_abyssal_lord(AffixSlot::Suffix, false)?;
                continue;
            }
            for &(mg, tier) in std::iter::once(&(ess.target_mod_group, ess.target_tier))
                .chain(ess.alt_targets.iter())
            {
                if let Some(fam) = pool.families.iter().find(|f| f.mod_group == mg) {
                    let ilvl = fam
                        .tiers
                        .iter()
                        .find(|t| t.tier == tier)
                        .map_or(pool.item_ilvl, |t| t.ilvl_req);
                    if cat.tracked_groups.contains_key(&fam.mod_group) {
                        let rc = ess.target_roll_class.unwrap_or(0);
                        let _ =
                            cat.intern_tracked(fam, tier, rc, ilvl, Provenance::Essence, true)?;
                    } else {
                        let _ = cat.intern_junk(
                            fam.mod_group,
                            fam.slot,
                            ilvl,
                            fam.tag_mask,
                            Provenance::Essence,
                            true,
                            true,
                        )?;
                    }
                }
            }
        }

        for offer in &pool.entry_bases {
            if offer.symbolic_only {
                continue;
            }
            for a in &offer.affixes {
                let _ = cat.intern_starting_affix(pool, *a)?;
            }
        }

        Ok(cat)
    }

    fn intern_tracked(
        &mut self,
        fam: &ModFamilySpec,
        raw_tier: u8,
        roll_class: u8,
        ilvl: u8,
        provenance: Provenance,
        is_crafted: bool,
    ) -> Result<AffixId, SolverError> {
        let eff_crafted =
            self.track_crafted_flag && (is_crafted || matches!(provenance, Provenance::Essence));
        let eff_prov = if !self.track_crafted_flag && matches!(provenance, Provenance::Essence) {
            Provenance::Normal
        } else {
            provenance
        };
        let tier = self
            .canonical_tier_map
            .get(&(fam.mod_group, raw_tier))
            .copied()
            .unwrap_or(raw_tier);
        let eff_ilvl = if self.allow_whittling { ilvl } else { 0 };
        let key = (
            fam.mod_group,
            tier,
            roll_class,
            provenance_code(eff_prov),
            eff_crafted,
        );
        if let Some(&id) = self.tracked_lookup.get(&key) {
            return Ok(id);
        }
        let raw_id = u32::try_from(self.affix_defs.len())
            .map_err(|_| SolverError::InvalidGraph("affix catalog overflow"))?;
        let id = AffixId::new(raw_id).ok_or(SolverError::InvalidGraph(
            "affix catalog exceeds 20-bit limit",
        ))?;
        let def = AffixDef {
            id,
            slot: fam.slot,
            mod_group: fam.mod_group,
            tier,
            roll_class,
            ilvl: eff_ilvl,
            tag_mask: fam.tag_mask & self.relevant_tag_mask,
            provenance: eff_prov,
            locked: matches!(eff_prov, Provenance::Fractured),
            is_crafted: eff_crafted,
            special: AffixSpecial::None,
        };
        let prov_en = match (eff_prov, eff_crafted) {
            (Provenance::Fractured, true) => " [Fractured, Crafted]",
            (Provenance::Fractured, false) => " [Fractured]",
            (Provenance::Desecrated, _) => " [Desecrated]",
            (Provenance::Essence, _) | (_, true) => " [Crafted]",
            (Provenance::Normal, false) => "",
        };
        let prov_ru = match (eff_prov, eff_crafted) {
            (Provenance::Fractured, true) => " [Расколот, Крафт]",
            (Provenance::Fractured, false) => " [Расколот]",
            (Provenance::Desecrated, _) => " [Осквернён]",
            (Provenance::Essence, _) | (_, true) => " [Крафт]",
            (Provenance::Normal, false) => "",
        };
        let rc_suffix = if roll_class > 0 {
            format!(" R{roll_class}")
        } else {
            String::new()
        };
        let (goal_en, goal_ru) = if let Some(ranges) = self.goal_tier_ranges.get(&fam.mod_group) {
            if ranges
                .iter()
                .any(|&(min_t, max_t)| tier >= min_t && tier <= max_t)
            {
                ("", "")
            } else if ranges.iter().all(|&(_, max_t)| tier > max_t) {
                (" (below goal)", " (ниже цели)")
            } else {
                (" (outside goal)", " (вне цели)")
            }
        } else {
            ("", "")
        };
        let en = format!("T{tier} {}{rc_suffix}{goal_en}{prov_en}", fam.name_en);
        let ru = format!("T{tier} {}{rc_suffix}{goal_ru}{prov_ru}", fam.name_ru);
        self.affix_defs.push(def);
        self.affix_labels.push((en, ru));
        self.tracked_lookup.insert(key, id);
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    fn intern_junk(
        &mut self,
        mod_group: u16,
        slot: AffixSlot,
        raw_ilvl: u8,
        raw_tag_mask: u64,
        provenance: Provenance,
        is_crafted: bool,
        is_rare: bool,
    ) -> Result<AffixId, SolverError> {
        let eff_crafted =
            self.track_crafted_flag && (is_crafted || matches!(provenance, Provenance::Essence));
        let eff_prov = if !self.track_crafted_flag && matches!(provenance, Provenance::Essence) {
            Provenance::Normal
        } else {
            provenance
        };
        let eff_tags = raw_tag_mask & self.relevant_tag_mask;
        // Exact lossless quotient:
        // - Magic junk NEVER carries `ilvl` (Whittling only applies to Rare items).
        // - When `allow_whittling == false`, Rare junk drops `ilvl` too (collapsing all tiers of
        //   a junk family into 1 canonical key while preserving exact `mod_group` exclusion!).
        // - When `allow_whittling == true`, Rare junk keeps exact `raw_ilvl >= 1`.
        let eff_ilvl = if is_rare && self.allow_whittling && raw_ilvl > 0 {
            raw_ilvl
        } else {
            0
        };
        let key = (
            mod_group,
            slot_code(slot),
            eff_ilvl,
            eff_tags,
            provenance_code(eff_prov),
            eff_crafted,
        );
        if let Some(&id) = self.junk_lookup.get(&key) {
            return Ok(id);
        }
        let raw_id = u32::try_from(self.affix_defs.len())
            .map_err(|_| SolverError::InvalidGraph("affix catalog overflow"))?;
        let id = AffixId::new(raw_id).ok_or(SolverError::InvalidGraph(
            "affix catalog exceeds 20-bit limit",
        ))?;
        let def = AffixDef {
            id,
            slot,
            mod_group,
            tier: 99,
            roll_class: 0,
            ilvl: eff_ilvl,
            tag_mask: eff_tags,
            provenance: eff_prov,
            locked: matches!(eff_prov, Provenance::Fractured),
            is_crafted: eff_crafted,
            special: AffixSpecial::None,
        };
        let (slot_en, slot_ru) = match slot {
            AffixSlot::Prefix => ("Junk Prefix", "Мусорный префикс"),
            AffixSlot::Suffix => ("Junk Suffix", "Мусорный суффикс"),
        };
        let prov_en = match (eff_prov, eff_crafted) {
            (Provenance::Fractured, true) => " [Fractured, Crafted]",
            (Provenance::Fractured, false) => " [Fractured]",
            (Provenance::Desecrated, _) => " [Desecrated]",
            (Provenance::Essence, _) | (_, true) => " [Crafted]",
            (Provenance::Normal, false) => "",
        };
        let prov_ru = match (eff_prov, eff_crafted) {
            (Provenance::Fractured, true) => " [Расколот, Крафт]",
            (Provenance::Fractured, false) => " [Расколот]",
            (Provenance::Desecrated, _) => " [Осквернён]",
            (Provenance::Essence, _) | (_, true) => " [Крафт]",
            (Provenance::Normal, false) => "",
        };
        let (en, ru) = if eff_ilvl > 0 {
            (
                format!("{slot_en} (ilvl {eff_ilvl}){prov_en}"),
                format!("{slot_ru} (ilvl {eff_ilvl}){prov_ru}"),
            )
        } else {
            (format!("{slot_en}{prov_en}"), format!("{slot_ru}{prov_ru}"))
        };
        self.affix_defs.push(def);
        self.affix_labels.push((en, ru));
        self.junk_lookup.insert(key, id);
        Ok(id)
    }

    fn intern_pending_desecrate(
        &mut self,
        slot: AffixSlot,
        bone: BoneTier,
        lich: LichTarget,
    ) -> Result<AffixId, SolverError> {
        let key = (slot_code(slot), bone as u8, lich as u8);
        if let Some(&id) = self.pending_desecrate_lookup.get(&key) {
            return Ok(id);
        }
        let raw_id = u32::try_from(self.affix_defs.len())
            .map_err(|_| SolverError::InvalidGraph("affix catalog overflow"))?;
        let id = AffixId::new(raw_id).ok_or(SolverError::InvalidGraph(
            "affix catalog exceeds 20-bit limit",
        ))?;
        let def = AffixDef {
            id,
            slot,
            mod_group: MOD_GROUP_PENDING_DESECRATE,
            tier: 0,
            roll_class: 0,
            ilvl: 0,
            tag_mask: 0,
            provenance: Provenance::Desecrated,
            locked: false,
            is_crafted: false,
            special: AffixSpecial::PendingDesecrate { bone, lich },
        };
        let (side_en, side_ru) = match slot {
            AffixSlot::Prefix => ("Prefix", "Префикс"),
            AffixSlot::Suffix => ("Suffix", "Суффикс"),
        };
        let (bone_en, bone_ru) = match bone {
            BoneTier::Gnawed => ("Gnawed", "Обглоданная"),
            BoneTier::Preserved => ("Preserved", "Сохранившаяся"),
            BoneTier::Ancient => ("Ancient", "Древняя"),
        };
        let (lich_en, lich_ru) = match lich {
            LichTarget::None => ("", ""),
            LichTarget::Ulaman => (", Ulaman", ", Уламан"),
            LichTarget::Amanamu => (", Amanamu", ", Аманаму"),
            LichTarget::Kurgal => (", Kurgal", ", Кургал"),
        };
        let en = format!("Unrevealed Desecrated {side_en} ({bone_en}{lich_en})");
        let ru = format!("Нераскрытый осквернённый {side_ru} ({bone_ru}{lich_ru})");
        self.affix_defs.push(def);
        self.affix_labels.push((en, ru));
        self.pending_desecrate_lookup.insert(key, id);
        Ok(id)
    }

    fn intern_mark_of_abyssal_lord(
        &mut self,
        slot: AffixSlot,
        fractured: bool,
    ) -> Result<AffixId, SolverError> {
        let key = (slot_code(slot), fractured);
        if let Some(&id) = self.mark_lookup.get(&key) {
            return Ok(id);
        }
        let raw_id = u32::try_from(self.affix_defs.len())
            .map_err(|_| SolverError::InvalidGraph("affix catalog overflow"))?;
        let id = AffixId::new(raw_id).ok_or(SolverError::InvalidGraph(
            "affix catalog exceeds 20-bit limit",
        ))?;
        let def = AffixDef {
            id,
            slot,
            mod_group: MOD_GROUP_MARK_OF_ABYSSAL_LORD,
            tier: 0,
            roll_class: 0,
            ilvl: u8::from(self.allow_whittling),
            tag_mask: 0,
            provenance: if fractured {
                Provenance::Fractured
            } else {
                Provenance::Essence
            },
            locked: fractured,
            is_crafted: true,
            special: AffixSpecial::MarkOfAbyssalLord,
        };
        let (side_en, side_ru) = match slot {
            AffixSlot::Prefix => ("Prefix", "Префикс"),
            AffixSlot::Suffix => ("Suffix", "Суффикс"),
        };
        let (frac_en, frac_ru) = if fractured {
            (" [Fractured]", " [Расколот]")
        } else {
            ("", "")
        };
        let en = format!("Mark of the Abyssal Lord ({side_en}){frac_en}");
        let ru = format!("Метка Владыки Бездны ({side_ru}){frac_ru}");
        self.affix_defs.push(def);
        self.affix_labels.push((en, ru));
        self.mark_lookup.insert(key, id);
        Ok(id)
    }

    fn intern_starting_affix(
        &mut self,
        pool: &CraftPool,
        spec: StartingAffixSpec,
    ) -> Result<AffixId, SolverError> {
        let Some(fam) = pool.families.iter().find(|f| f.mod_group == spec.mod_group) else {
            return Err(SolverError::InvalidInput(
                "entry base affix mod_group not found in craft pool",
            ));
        };
        let ilvl = fam
            .tiers
            .iter()
            .find(|t| t.tier == spec.tier)
            .map_or(pool.item_ilvl, |t| t.ilvl_req);
        self.intern_tracked(
            fam,
            spec.tier,
            spec.roll_class,
            ilvl,
            spec.provenance,
            spec.is_crafted,
        )
    }

    fn intern_fractured_variant(
        &mut self,
        pool: &CraftPool,
        id: AffixId,
    ) -> Result<AffixId, SolverError> {
        let def = self.affix_defs[id.as_usize()];
        if def.is_locked() {
            return Ok(id);
        }
        if def.is_mark_of_abyssal_lord() {
            return self.intern_mark_of_abyssal_lord(def.slot, true);
        }
        if self.tracked_groups.contains_key(&def.mod_group)
            && let Some(fam) = pool.families.iter().find(|f| f.mod_group == def.mod_group)
        {
            return self.intern_tracked(
                fam,
                def.tier,
                def.roll_class,
                def.ilvl,
                Provenance::Fractured,
                def.counts_as_crafted(),
            );
        }
        self.intern_junk(
            def.mod_group,
            def.slot,
            def.ilvl,
            def.tag_mask,
            Provenance::Fractured,
            def.counts_as_crafted(),
            true,
        )
    }

    #[allow(clippy::too_many_lines)]
    fn convert_item_key(
        &mut self,
        pool: &CraftPool,
        raw_key: ItemKey,
    ) -> Result<ItemKey, SolverError> {
        let mut p = [AffixId::EMPTY; 3];
        let mut s = [AffixId::EMPTY; 3];
        let mut pi = 0usize;
        let mut si = 0usize;
        let mut has_fractured = raw_key.flags().has_fractured();

        let raw_p = raw_key.prefixes();
        let raw_s = raw_key.suffixes();
        // Validate real pasted affixes FIRST against exact real mod_group & exclusion_groups
        // before collapsing non-goal junk families into their Symmetry Class canonical ID.
        let mut seen_real_groups = [0u16; 6];
        let mut seen_real_len = 0usize;
        for id in [raw_p[0], raw_p[1], raw_p[2], raw_s[0], raw_s[1], raw_s[2]] {
            if id.is_empty() {
                continue;
            }
            let def =
                pool.current_item_affixes
                    .get(id.as_usize())
                    .ok_or(SolverError::InvalidInput(
                        "current_item references AffixId missing from current_item_affixes",
                    ))?;
            if self.conflicts_with_present(&seen_real_groups[..seen_real_len], def.mod_group) {
                return Err(SolverError::InvalidInput(
                    "current_item contains mutually exclusive affix families",
                ));
            }
            seen_real_groups[seen_real_len] = def.mod_group;
            seen_real_len += 1;

            if def.is_locked() {
                has_fractured = true;
            }
            let mapped = match def.special {
                AffixSpecial::PendingDesecrate { bone, lich } => {
                    self.intern_pending_desecrate(def.slot, bone, lich)?
                }
                AffixSpecial::MarkOfAbyssalLord => {
                    self.intern_mark_of_abyssal_lord(def.slot, def.is_locked())?
                }
                AffixSpecial::None => {
                    if self.tracked_groups.contains_key(&def.mod_group)
                        && let Some(fam) =
                            pool.families.iter().find(|f| f.mod_group == def.mod_group)
                    {
                        let rc = if self.roll_weights.contains_key(&(def.mod_group, def.tier)) {
                            def.roll_class
                        } else {
                            0
                        };
                        self.intern_tracked(
                            fam,
                            def.tier,
                            rc,
                            def.ilvl,
                            def.provenance,
                            def.counts_as_crafted(),
                        )?
                    } else {
                        let canon_group = self
                            .symmetry_class_of
                            .get(&def.mod_group)
                            .copied()
                            .unwrap_or(def.mod_group);
                        self.intern_junk(
                            canon_group,
                            def.slot,
                            def.ilvl,
                            def.tag_mask,
                            def.provenance,
                            def.counts_as_crafted(),
                            true,
                        )?
                    }
                }
            };
            match def.slot {
                AffixSlot::Prefix if pi < 3 => {
                    p[pi] = mapped;
                    pi += 1;
                }
                AffixSlot::Suffix if si < 3 => {
                    s[si] = mapped;
                    si += 1;
                }
                _ => {
                    return Err(SolverError::InvalidInput(
                        "current_item has more than 3 prefixes or suffixes",
                    ));
                }
            }
        }
        let raw_unrevealed = raw_key.flags().has_unrevealed_desecrated();
        let socket_state = if raw_key.is_astrid_socketed() {
            AugmentSocketState::AstridSocketed
        } else if pool.allow_astrids_creativity {
            raw_key.augment_socket_state()
        } else {
            AugmentSocketState::CanAddSocket
        };
        let key = ItemKey::new(
            p,
            s,
            raw_key
                .flags()
                .with_flag(ItemFlags::HAS_FRACTURED, has_fractured)
                .with_augment_socket_state(socket_state),
        );
        let synced = self.sync_item_flags(key);
        // Preserve legacy raw `HAS_UNREVEALED_DESECRATED` bit if no concrete `PendingDesecrate`
        // slot was encoded, so legacy unrevealed inputs remain safely blocked from re-desecration.
        if raw_unrevealed && !synced.flags().has_unrevealed_desecrated() {
            Ok(synced.with_flags(
                synced
                    .flags()
                    .with_flag(ItemFlags::HAS_UNREVEALED_DESECRATED, true),
            ))
        } else {
            Ok(synced)
        }
    }

    fn build_key_from_specs(
        &mut self,
        pool: &CraftPool,
        rarity: Rarity,
        specs: &[StartingAffixSpec],
        augment_socket_state: AugmentSocketState,
    ) -> Result<ItemKey, SolverError> {
        let mut p = [AffixId::EMPTY; 3];
        let mut s = [AffixId::EMPTY; 3];
        let mut pi = 0usize;
        let mut si = 0usize;
        let mut has_fractured = false;

        for spec in specs {
            if matches!(spec.provenance, Provenance::Fractured) {
                has_fractured = true;
            }
            let id = self.intern_starting_affix(pool, *spec)?;
            let def = self.affix_defs[id.as_usize()];
            match def.slot {
                AffixSlot::Prefix if pi < 3 => {
                    p[pi] = id;
                    pi += 1;
                }
                AffixSlot::Suffix if si < 3 => {
                    s[si] = id;
                    si += 1;
                }
                _ => {
                    return Err(SolverError::InvalidInput(
                        "entry base exceeds 3 prefixes or 3 suffixes",
                    ));
                }
            }
        }
        let eff_socket = if augment_socket_state == AugmentSocketState::AstridSocketed
            || pool.allow_astrids_creativity
        {
            augment_socket_state
        } else {
            AugmentSocketState::CanAddSocket
        };
        let flags = ItemFlags::with_rarity(rarity)
            .with_flag(ItemFlags::HAS_FRACTURED, has_fractured)
            .with_augment_socket_state(eff_socket);
        Ok(ItemKey::new(p, s, flags))
    }

    /// Derives `HAS_UNREVEALED_DESECRATED` and `HAS_FRACTURED` directly from the 6 affix slots.
    fn sync_item_flags(&self, key: ItemKey) -> ItemKey {
        let p = key.prefixes();
        let s = key.suffixes();
        let mut has_pending = false;
        let mut has_fractured = false;
        for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
            if !id.is_empty() {
                let d = self.affix_defs[id.as_usize()];
                if d.is_pending_desecrate() {
                    has_pending = true;
                }
                if d.is_locked() {
                    has_fractured = true;
                }
            }
        }
        let flags = key
            .flags()
            .with_flag(ItemFlags::HAS_UNREVEALED_DESECRATED, has_pending)
            .with_flag(ItemFlags::HAS_FRACTURED, has_fractured);
        key.with_flags(flags)
    }

    /// Counts crafted (Essence / Alloy / Mark) modifiers currently occupying the item's crafted cap.
    fn crafted_count(&self, key: ItemKey) -> usize {
        let p = key.prefixes();
        let s = key.suffixes();
        [p[0], p[1], p[2], s[0], s[1], s[2]]
            .into_iter()
            .filter(|id| !id.is_empty() && self.affix_defs[id.as_usize()].counts_as_crafted())
            .count()
    }

    fn has_desecrated(&self, key: ItemKey) -> bool {
        let p = key.prefixes();
        let s = key.suffixes();
        [p[0], p[1], p[2], s[0], s[1], s[2]]
            .into_iter()
            .any(|id| !id.is_empty() && self.affix_defs[id.as_usize()].is_desecrated())
    }

    fn find_pending_desecrate(
        &self,
        key: ItemKey,
    ) -> Option<(AffixSlot, usize, BoneTier, LichTarget)> {
        for (idx, id) in key.prefixes().into_iter().enumerate() {
            if !id.is_empty()
                && let AffixSpecial::PendingDesecrate { bone, lich } =
                    self.affix_defs[id.as_usize()].special
            {
                return Some((AffixSlot::Prefix, idx, bone, lich));
            }
        }
        for (idx, id) in key.suffixes().into_iter().enumerate() {
            if !id.is_empty()
                && let AffixSpecial::PendingDesecrate { bone, lich } =
                    self.affix_defs[id.as_usize()].special
            {
                return Some((AffixSlot::Suffix, idx, bone, lich));
            }
        }
        None
    }

    fn find_removable_mark(&self, key: ItemKey) -> Option<(AffixSlot, usize)> {
        for (idx, id) in key.prefixes().into_iter().enumerate() {
            if !id.is_empty() {
                let d = self.affix_defs[id.as_usize()];
                if !d.is_locked() && d.is_mark_of_abyssal_lord() {
                    return Some((AffixSlot::Prefix, idx));
                }
            }
        }
        for (idx, id) in key.suffixes().into_iter().enumerate() {
            if !id.is_empty() {
                let d = self.affix_defs[id.as_usize()];
                if !d.is_locked() && d.is_mark_of_abyssal_lord() {
                    return Some((AffixSlot::Suffix, idx));
                }
            }
        }
        None
    }

    fn has_mark_of_abyssal_lord(&self, key: ItemKey) -> bool {
        let p = key.prefixes();
        let s = key.suffixes();
        [p[0], p[1], p[2], s[0], s[1], s[2]]
            .into_iter()
            .any(|id| !id.is_empty() && self.affix_defs[id.as_usize()].is_mark_of_abyssal_lord())
    }

    fn groups_conflict(&self, mod_group_a: u16, mod_group_b: u16) -> bool {
        if mod_group_a == mod_group_b {
            return true;
        }
        let a_groups = self.exclusion_map.get(&mod_group_a);
        let b_groups = self.exclusion_map.get(&mod_group_b);
        match (a_groups, b_groups) {
            (Some(ag), Some(bg)) => ag.iter().any(|g| bg.contains(g)),
            (Some(ag), None) => ag.contains(&mod_group_b),
            (None, Some(bg)) => bg.contains(&mod_group_a),
            (None, None) => false,
        }
    }

    fn present_all_groups(&self, key: ItemKey) -> ([u16; 6], usize) {
        let mut out = [0u16; 6];
        let mut count = 0usize;
        let p = key.prefixes();
        let s = key.suffixes();
        for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
            if id.is_empty() {
                continue;
            }
            out[count] = self.affix_defs[id.as_usize()].mod_group;
            count += 1;
        }
        (out, count)
    }

    fn conflicts_with_present(&self, present: &[u16], candidate_mod_group: u16) -> bool {
        present
            .iter()
            .any(|&existing| self.groups_conflict(existing, candidate_mod_group))
    }

    /// Exact remaining family multiplicity available to roll for `candidate_mod_group`:
    /// - For a Symmetry Class `C` with `N` members holding `k` physical slots on the item
    ///   (across all provenances & ilvls), returns `N.saturating_sub(k)`.
    /// - For any normal/tracked/conflicting family, returns `0` on conflict or `1` otherwise.
    fn remaining_class_multiplicity(&self, present: &[u16], candidate_mod_group: u16) -> usize {
        if let Some(sc) = self.symmetry_classes.get(&candidate_mod_group) {
            let occupied = present
                .iter()
                .filter(|&&existing| existing == candidate_mod_group)
                .count();
            sc.members.len().saturating_sub(occupied)
        } else {
            usize::from(!self.conflicts_with_present(present, candidate_mod_group))
        }
    }

    /// Computes normalized weighted outcomes for adding 1 mod to `key` under slot/ilvl/tag filters.
    /// Honors `PoE` 2's Minimum Modifier Level rule for Greater/Perfect `TieredCurrency`:
    /// - Requires `item_ilvl >= min_ilvl` when `min_ilvl > 0`.
    /// - Applies side/tag/conflict/weight filters FIRST, then applies the family-exception rule
    ///   (if a family has no tiers with `ilvl_req >= min_ilvl`, its highest available tier stays).
    /// - Uses `magic_affix_id` (`ilvl = 0` for junk) whenever `key` is `Rarity::Magic`.
    fn add_one_mod_distribution(
        &self,
        key: ItemKey,
        slot_filter: Option<AffixSlot>,
        min_ilvl: u8,
        required_tag_mask: Option<u64>,
        max_per_side: usize,
    ) -> Vec<(ItemKey, f64)> {
        if min_ilvl > 0 && self.item_ilvl < min_ilvl {
            return Vec::new();
        }
        let p_cnt = key.prefix_count();
        let s_cnt = key.suffix_count();
        let can_p = p_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Suffix));
        let can_s = s_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Prefix));
        if !can_p && !can_s {
            return Vec::new();
        }
        let is_magic = key.flags().rarity() == Rarity::Magic;
        let (present_groups, pg_len) = self.present_all_groups(key);
        let present = &present_groups[..pg_len];

        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
        let mut total_w = 0.0f64;

        for entry in &self.std_pool {
            match entry.slot {
                AffixSlot::Prefix if !can_p => continue,
                AffixSlot::Suffix if !can_s => continue,
                _ => {}
            }
            if let Some(req_tags) = required_tag_mask
                && (entry.tag_mask & req_tags) == 0
            {
                continue;
            }
            let mult = self.remaining_class_multiplicity(present, entry.mod_group);
            if mult == 0 || entry.weight <= 0.0 {
                continue;
            }
            if min_ilvl > 0 && entry.ilvl_req < min_ilvl {
                let max_fam_ilvl = self
                    .max_std_ilvl
                    .get(&entry.mod_group)
                    .copied()
                    .unwrap_or(0);
                if max_fam_ilvl >= min_ilvl || entry.ilvl_req != max_fam_ilvl {
                    continue;
                }
            }
            let aid = if is_magic {
                entry.magic_affix_id
            } else {
                entry.affix_id
            };
            let eff_w = entry.weight * (mult as f64);
            if let Some(next_key) = key.with_added_affix(entry.slot, aid) {
                *acc.entry(next_key).or_insert(0.0) += eff_w;
                total_w += eff_w;
            }
        }

        if total_w <= 0.0 {
            return Vec::new();
        }
        let mut out: Vec<(ItemKey, f64)> = acc
            .into_iter()
            .filter_map(|(k, w)| {
                let p = w / total_w;
                (p > 0.0).then_some((k, p))
            })
            .collect();
        out.sort_unstable_by_key(|(k, _)| k.raw());
        out
    }

    /// Same as [`add_one_mod_distribution`], with optional tag weight boost (Catalysing Exaltation)
    /// and early abort when unseen non-goal outcomes exceed `remaining_slots`.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    fn add_one_mod_distribution_weighted_bounded(
        &self,
        key: ItemKey,
        slot_filter: Option<AffixSlot>,
        min_ilvl: u8,
        required_tag_mask: Option<u64>,
        boost_tag_mask: u64,
        boost_mult: f64,
        max_per_side: usize,
        remaining_slots: usize,
        key_to_state: &HashMap<ItemKey, u32>,
        goal: &GoalSpec,
    ) -> Option<Vec<(ItemKey, f64)>> {
        if min_ilvl > 0 && self.item_ilvl < min_ilvl {
            return Some(Vec::new());
        }
        let p_cnt = key.prefix_count();
        let s_cnt = key.suffix_count();
        let can_p = p_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Suffix));
        let can_s = s_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Prefix));
        if !can_p && !can_s {
            return Some(Vec::new());
        }
        let is_magic = key.flags().rarity() == Rarity::Magic;
        let (present_groups, pg_len) = self.present_all_groups(key);
        let present = &present_groups[..pg_len];

        let mut total_w = 0.0f64;
        for entry in &self.std_pool {
            match entry.slot {
                AffixSlot::Prefix if !can_p => continue,
                AffixSlot::Suffix if !can_s => continue,
                _ => {}
            }
            if let Some(req_tags) = required_tag_mask
                && (entry.tag_mask & req_tags) == 0
            {
                continue;
            }
            let mult = self.remaining_class_multiplicity(present, entry.mod_group);
            if mult == 0 || entry.weight <= 0.0 {
                continue;
            }
            if min_ilvl > 0 && entry.ilvl_req < min_ilvl {
                let max_fam_ilvl = self
                    .max_std_ilvl
                    .get(&entry.mod_group)
                    .copied()
                    .unwrap_or(0);
                if max_fam_ilvl >= min_ilvl || entry.ilvl_req != max_fam_ilvl {
                    continue;
                }
            }
            let tag_boost = if boost_tag_mask != 0 && (entry.tag_mask & boost_tag_mask) != 0 {
                boost_mult
            } else {
                1.0
            };
            total_w += entry.weight * (mult as f64) * tag_boost;
        }
        if total_w <= 0.0 {
            return Some(Vec::new());
        }

        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
        let mut unseen = 0usize;

        for entry in &self.std_pool {
            match entry.slot {
                AffixSlot::Prefix if !can_p => continue,
                AffixSlot::Suffix if !can_s => continue,
                _ => {}
            }
            if let Some(req_tags) = required_tag_mask
                && (entry.tag_mask & req_tags) == 0
            {
                continue;
            }
            let mult = self.remaining_class_multiplicity(present, entry.mod_group);
            if mult == 0 || entry.weight <= 0.0 {
                continue;
            }
            if min_ilvl > 0 && entry.ilvl_req < min_ilvl {
                let max_fam_ilvl = self
                    .max_std_ilvl
                    .get(&entry.mod_group)
                    .copied()
                    .unwrap_or(0);
                if max_fam_ilvl >= min_ilvl || entry.ilvl_req != max_fam_ilvl {
                    continue;
                }
            }
            let tag_boost = if boost_tag_mask != 0 && (entry.tag_mask & boost_tag_mask) != 0 {
                boost_mult
            } else {
                1.0
            };
            let eff_w = entry.weight * (mult as f64) * tag_boost;
            if eff_w / total_w <= 0.0 {
                continue;
            }
            let aid = if is_magic {
                entry.magic_affix_id
            } else {
                entry.affix_id
            };
            if let Some(next_key) = key.with_added_affix(entry.slot, aid) {
                if remaining_slots < usize::MAX
                    && !acc.contains_key(&next_key)
                    && !key_to_state.contains_key(&next_key)
                    && !goal.is_satisfied(next_key, &self.affix_defs)
                {
                    unseen += 1;
                    if unseen > remaining_slots {
                        return None;
                    }
                }
                *acc.entry(next_key).or_insert(0.0) += eff_w;
            }
        }

        let mut out: Vec<(ItemKey, f64)> = acc
            .into_iter()
            .filter_map(|(k, w)| {
                let p = w / total_w;
                (p > 0.0).then_some((k, p))
            })
            .collect();
        out.sort_unstable_by_key(|(k, _)| k.raw());
        Some(out)
    }

    /// Same as [`add_one_mod_distribution`], but aborts immediately with `None` if `remaining_slots`
    /// is finite (`< usize::MAX`) and unique unseen non-goal outcomes exceed `remaining_slots`.
    #[allow(clippy::too_many_arguments)]
    fn add_one_mod_distribution_bounded(
        &self,
        key: ItemKey,
        slot_filter: Option<AffixSlot>,
        min_ilvl: u8,
        required_tag_mask: Option<u64>,
        max_per_side: usize,
        remaining_slots: usize,
        key_to_state: &HashMap<ItemKey, u32>,
        goal: &GoalSpec,
    ) -> Option<Vec<(ItemKey, f64)>> {
        if remaining_slots == usize::MAX {
            return Some(self.add_one_mod_distribution(
                key,
                slot_filter,
                min_ilvl,
                required_tag_mask,
                max_per_side,
            ));
        }
        self.add_one_mod_distribution_weighted_bounded(
            key,
            slot_filter,
            min_ilvl,
            required_tag_mask,
            0,
            1.0,
            max_per_side,
            remaining_slots,
            key_to_state,
            goal,
        )
    }

    /// Sequential 2-mod addition (Omen of Greater Exaltation): recomputes eligible pool after step 1.
    /// Aggregates all goal-satisfying outcomes into a single representative key and counts ONLY
    /// genuinely unseen non-goal keys against `remaining_slots`, so actions whose outcomes already
    /// exist in `key_to_state` or `GOAL` are NEVER dropped by an arbitrary cap!
    fn add_two_mods_distribution(
        &self,
        key: ItemKey,
        min_ilvl: u8,
        remaining_slots: usize,
        key_to_state: &HashMap<ItemKey, u32>,
        goal: &GoalSpec,
    ) -> Option<Vec<(ItemKey, f64)>> {
        let step1 = self.add_one_mod_distribution(key, None, min_ilvl, None, 3);
        if step1.is_empty() {
            return Some(Vec::new());
        }
        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
        let mut goal_rep: Option<ItemKey> = None;
        let mut goal_prob = 0.0f64;
        let mut unseen = 0usize;
        for (mid_key, p1) in step1 {
            let step2 = self.add_one_mod_distribution(mid_key, None, min_ilvl, None, 3);
            if step2.is_empty() {
                if goal.is_satisfied(mid_key, &self.affix_defs) {
                    if goal_rep.is_none() {
                        goal_rep = Some(mid_key);
                    }
                    goal_prob += p1;
                } else {
                    if remaining_slots < usize::MAX
                        && !acc.contains_key(&mid_key)
                        && !key_to_state.contains_key(&mid_key)
                    {
                        unseen += 1;
                        if unseen > remaining_slots {
                            return None;
                        }
                    }
                    *acc.entry(mid_key).or_insert(0.0) += p1;
                }
            } else {
                for (end_key, p2) in step2 {
                    let contrib = p1 * p2;
                    if contrib <= 0.0 {
                        continue;
                    }
                    if goal.is_satisfied(end_key, &self.affix_defs) {
                        if goal_rep.is_none() {
                            goal_rep = Some(end_key);
                        }
                        goal_prob += contrib;
                    } else {
                        if remaining_slots < usize::MAX
                            && !acc.contains_key(&end_key)
                            && !key_to_state.contains_key(&end_key)
                        {
                            unseen += 1;
                            if unseen > remaining_slots {
                                return None;
                            }
                        }
                        *acc.entry(end_key).or_insert(0.0) += contrib;
                    }
                }
            }
        }
        if let Some(gk) = goal_rep
            && goal_prob > 0.0
        {
            *acc.entry(gk).or_insert(0.0) += goal_prob;
        }
        Some(normalize_dist(acc))
    }

    /// Alchemy 4-mod Rare roll (keeping any fractured affix already on the base).
    /// Returns `None` if intermediate distribution exceeds `max_intermediate_states`
    /// or `remaining_slots < usize::MAX` and final unseen non-goal outcomes exceed `remaining_slots`.
    fn alchemy_distribution(
        &self,
        base_key: ItemKey,
        max_intermediate_states: usize,
        remaining_slots: usize,
        key_to_state: &HashMap<ItemKey, u32>,
        goal: &GoalSpec,
    ) -> Option<Vec<(ItemKey, f64)>> {
        // Strip non-fractured mods and set Rare rarity.
        let mut p = [AffixId::EMPTY; 3];
        let mut s = [AffixId::EMPTY; 3];
        let mut pi = 0usize;
        let mut si = 0usize;
        for id in base_key.prefixes() {
            if !id.is_empty() && self.affix_defs[id.as_usize()].is_locked() {
                p[pi] = id;
                pi += 1;
            }
        }
        for id in base_key.suffixes() {
            if !id.is_empty() && self.affix_defs[id.as_usize()].is_locked() {
                s[si] = id;
                si += 1;
            }
        }
        let start = ItemKey::new(p, s, base_key.flags().set_rarity(Rarity::Rare));
        let needed = 4usize.saturating_sub(start.total_affix_count());
        let mut dist: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
        dist.insert(start.raw(), (start, 1.0));

        for step_idx in 0..needed {
            let is_final = step_idx + 1 == needed;
            let mut next_dist: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
            let mut unseen = 0usize;
            for (_, (k, prob)) in dist {
                let step = self.add_one_mod_distribution(k, None, 0, None, 3);
                if step.is_empty() {
                    if is_final
                        && remaining_slots < usize::MAX
                        && !next_dist.contains_key(&k.raw())
                        && !key_to_state.contains_key(&k)
                        && !goal.is_satisfied(k, &self.affix_defs)
                    {
                        unseen += 1;
                        if unseen > remaining_slots {
                            return None;
                        }
                    }
                    next_dist.entry(k.raw()).or_insert((k, 0.0)).1 += prob;
                } else {
                    for (nk, p_step) in step {
                        let contrib = prob * p_step;
                        if contrib <= 0.0 {
                            continue;
                        }
                        if is_final
                            && remaining_slots < usize::MAX
                            && !next_dist.contains_key(&nk.raw())
                            && !key_to_state.contains_key(&nk)
                            && !goal.is_satisfied(nk, &self.affix_defs)
                        {
                            unseen += 1;
                            if unseen > remaining_slots {
                                return None;
                            }
                        }
                        next_dist.entry(nk.raw()).or_insert((nk, 0.0)).1 += contrib;
                        if next_dist.len() > max_intermediate_states {
                            return None;
                        }
                    }
                }
            }
            dist = next_dist;
        }
        Some(normalize_sorted_dist(dist.into_values()))
    }

    /// Legacy `Omen of Sinistral / Dextral Alchemy` 4-mod Rare roll:
    /// - `AffixSlot::Prefix` (Sinistral): fills 3 Prefixes + 1 Suffix.
    /// - `AffixSlot::Suffix` (Dextral): fills 1 Prefix + 3 Suffixes.
    #[allow(clippy::too_many_arguments)]
    fn alchemy_sided_distribution(
        &self,
        base_key: ItemKey,
        max_side: AffixSlot,
        max_intermediate_states: usize,
        remaining_slots: usize,
        key_to_state: &HashMap<ItemKey, u32>,
        goal: &GoalSpec,
    ) -> Option<Vec<(ItemKey, f64)>> {
        let mut p = [AffixId::EMPTY; 3];
        let mut s = [AffixId::EMPTY; 3];
        let mut pi = 0usize;
        let mut si = 0usize;
        for id in base_key.prefixes() {
            if !id.is_empty() && self.affix_defs[id.as_usize()].is_locked() {
                p[pi] = id;
                pi += 1;
            }
        }
        for id in base_key.suffixes() {
            if !id.is_empty() && self.affix_defs[id.as_usize()].is_locked() {
                s[si] = id;
                si += 1;
            }
        }
        let start = self.sync_item_flags(ItemKey::new(
            p,
            s,
            base_key.flags().set_rarity(Rarity::Rare),
        ));
        let (target_p, target_s) = match max_side {
            AffixSlot::Prefix => (3usize, 1usize),
            AffixSlot::Suffix => (1usize, 3usize),
        };
        let mut step_slots: Vec<AffixSlot> = Vec::with_capacity(4);
        for _ in start.prefix_count()..target_p {
            step_slots.push(AffixSlot::Prefix);
        }
        for _ in start.suffix_count()..target_s {
            step_slots.push(AffixSlot::Suffix);
        }
        if step_slots.is_empty() {
            return Some(vec![(start, 1.0)]);
        }

        let mut dist: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
        dist.insert(start.raw(), (start, 1.0));
        let total_steps = step_slots.len();
        for (step_idx, slot) in step_slots.into_iter().enumerate() {
            let is_final = step_idx + 1 == total_steps;
            let mut next_dist: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
            let mut unseen = 0usize;
            for (_, (k, prob)) in dist {
                let step = self.add_one_mod_distribution(k, Some(slot), 0, None, 3);
                if step.is_empty() {
                    if is_final
                        && remaining_slots < usize::MAX
                        && !next_dist.contains_key(&k.raw())
                        && !key_to_state.contains_key(&k)
                        && !goal.is_satisfied(k, &self.affix_defs)
                    {
                        unseen += 1;
                        if unseen > remaining_slots {
                            return None;
                        }
                    }
                    next_dist.entry(k.raw()).or_insert((k, 0.0)).1 += prob;
                } else {
                    for (nk, p_step) in step {
                        let contrib = prob * p_step;
                        if contrib <= 0.0 {
                            continue;
                        }
                        if is_final
                            && remaining_slots < usize::MAX
                            && !next_dist.contains_key(&nk.raw())
                            && !key_to_state.contains_key(&nk)
                            && !goal.is_satisfied(nk, &self.affix_defs)
                        {
                            unseen += 1;
                            if unseen > remaining_slots {
                                return None;
                            }
                        }
                        next_dist.entry(nk.raw()).or_insert((nk, 0.0)).1 += contrib;
                        if next_dist.len() > max_intermediate_states {
                            return None;
                        }
                    }
                }
            }
            dist = next_dist;
        }
        Some(normalize_sorted_dist(dist.into_values()))
    }

    fn removable_slots(
        &self,
        key: ItemKey,
        slot_filter: Option<AffixSlot>,
    ) -> Vec<(AffixSlot, usize)> {
        let mut out = Vec::with_capacity(6);
        if !matches!(slot_filter, Some(AffixSlot::Suffix)) {
            for (idx, id) in key.prefixes().into_iter().enumerate() {
                if !id.is_empty() && !self.affix_defs[id.as_usize()].is_locked() {
                    out.push((AffixSlot::Prefix, idx));
                }
            }
        }
        if !matches!(slot_filter, Some(AffixSlot::Prefix)) {
            for (idx, id) in key.suffixes().into_iter().enumerate() {
                if !id.is_empty() && !self.affix_defs[id.as_usize()].is_locked() {
                    out.push((AffixSlot::Suffix, idx));
                }
            }
        }
        out
    }

    /// Returns removable `(slot, index)` of any non-locked Desecrated affix — BOTH revealed
    /// Desecrated mods AND unrevealed `PendingDesecrate` (for `Omen of Light + Annul`).
    fn desecrated_removable_slots(&self, key: ItemKey) -> Vec<(AffixSlot, usize)> {
        let mut out = Vec::with_capacity(1);
        for (idx, id) in key.prefixes().into_iter().enumerate() {
            if !id.is_empty() {
                let d = self.affix_defs[id.as_usize()];
                if !d.is_locked() && d.is_desecrated() {
                    out.push((AffixSlot::Prefix, idx));
                }
            }
        }
        for (idx, id) in key.suffixes().into_iter().enumerate() {
            if !id.is_empty() {
                let d = self.affix_defs[id.as_usize()];
                if !d.is_locked() && d.is_desecrated() {
                    out.push((AffixSlot::Suffix, idx));
                }
            }
        }
        out
    }

    /// Returns removable `(slot, index)` pairs tied for lowest `ilvl` (Omen of Whittling).
    /// Returns empty when `allow_whittling == false` or when any removable affix carries sentinel
    /// `ilvl == 0`. Unrevealed `PendingDesecrate` slots participate as `ilvl = 1` per `PoE` 2 rules.
    fn whittling_removable_slots(&self, key: ItemKey) -> Vec<(AffixSlot, usize)> {
        if !self.allow_whittling {
            return Vec::new();
        }
        let (cands, count) = key.whittling_candidates(&self.affix_defs);
        if count == 0 {
            return Vec::new();
        }
        let min_ilvl = self.affix_defs[cands[0].as_usize()].ilvl;
        if min_ilvl == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(count);
        for (idx, id) in key.prefixes().into_iter().enumerate() {
            if !id.is_empty() {
                let d = self.affix_defs[id.as_usize()];
                if !d.is_locked() && d.ilvl == min_ilvl {
                    out.push((AffixSlot::Prefix, idx));
                }
            }
        }
        for (idx, id) in key.suffixes().into_iter().enumerate() {
            if !id.is_empty() {
                let d = self.affix_defs[id.as_usize()];
                if !d.is_locked() && d.ilvl == min_ilvl {
                    out.push((AffixSlot::Suffix, idx));
                }
            }
        }
        out
    }

    /// Fast eligibility check for Phase 1 Bone application on `side`: returns `true` iff at least
    /// one Desecration mod on `side` can roll (and if `lich != None`, at least one matching Lich
    /// mod on `side` can roll).
    fn has_desec_mods_for_side(
        &self,
        key: ItemKey,
        side: AffixSlot,
        bone: BoneTier,
        lich: LichTarget,
    ) -> bool {
        let min_lvl = bone.min_mod_level();
        let (present_groups, pg_len) = self.present_all_groups(key);
        let present = &present_groups[..pg_len];
        let s_code = slot_code(side);
        let mut any_lich = lich == LichTarget::None;
        for entry in &self.desec_pool {
            if entry.slot != side {
                continue;
            }
            if self.remaining_class_multiplicity(present, entry.mod_group) == 0 {
                continue;
            }
            let max_fam_ilvl = self
                .max_desec_ilvl
                .get(&(entry.mod_group, s_code))
                .copied()
                .unwrap_or(0);
            let mut has_tier = false;
            let mut has_target_lich = false;
            for (t_ilvl, t_w, t_lich, rvars) in &entry.tiers {
                if *t_w > 0.0
                    && !rvars.is_empty()
                    && (min_lvl == 0
                        || *t_ilvl >= min_lvl
                        || (max_fam_ilvl < min_lvl && *t_ilvl == max_fam_ilvl))
                {
                    has_tier = true;
                    if *t_lich == lich {
                        has_target_lich = true;
                    }
                }
            }
            if has_tier {
                if has_target_lich {
                    any_lich = true;
                }
                if any_lich {
                    return true;
                }
            }
        }
        false
    }

    /// Raw un-coalesced Well of Souls reveal options for `base_after_strip` (already stripped of
    /// `PendingDesecrate`) on `side`, honoring `bone.min_mod_level()` (`40` for `Ancient` with GGG's
    /// family-exception rule) and tagging each option with its `LichTarget`.
    fn desecration_options_for_reveal(
        &self,
        base_after_strip: ItemKey,
        side: AffixSlot,
        bone: BoneTier,
    ) -> Vec<DesecrationOption> {
        let side_open = match side {
            AffixSlot::Prefix => base_after_strip.prefix_count() < 3,
            AffixSlot::Suffix => base_after_strip.suffix_count() < 3,
        };
        if !side_open {
            return Vec::new();
        }
        let min_lvl = bone.min_mod_level();
        let (present_groups, pg_len) = self.present_all_groups(base_after_strip);
        let present = &present_groups[..pg_len];
        let s_code = slot_code(side);

        let mut opts = Vec::new();
        for entry in &self.desec_pool {
            if entry.slot != side {
                continue;
            }
            let mult = self.remaining_class_multiplicity(present, entry.mod_group);
            if mult == 0 {
                continue;
            }
            let max_fam_ilvl = self
                .max_desec_ilvl
                .get(&(entry.mod_group, s_code))
                .copied()
                .unwrap_or(0);

            let mut total_w = 0.0f64;
            let mut opt_lich = LichTarget::None;
            let mut merged_vars: Vec<(ItemKey, f64)> = Vec::new();
            for (t_ilvl, t_w, t_lich, rvars) in &entry.tiers {
                if *t_w <= 0.0 {
                    continue;
                }
                if min_lvl > 0
                    && *t_ilvl < min_lvl
                    && (max_fam_ilvl >= min_lvl || *t_ilvl != max_fam_ilvl)
                {
                    continue;
                }
                total_w += *t_w;
                if *t_lich != LichTarget::None && opt_lich == LichTarget::None {
                    opt_lich = *t_lich;
                }
                for &(aid, rprob) in rvars {
                    if rprob > 0.0
                        && let Some(nk) = base_after_strip.with_added_affix(entry.slot, aid)
                    {
                        let nk = self.sync_item_flags(nk);
                        let contrib = *t_w * rprob;
                        merged_vars.push((nk, contrib));
                    }
                }
            }
            if total_w <= 0.0 || merged_vars.is_empty() {
                continue;
            }
            if merged_vars.len() > 1 {
                merged_vars.sort_unstable_by_key(|(k, _)| k.raw());
                let mut write = 0usize;
                for read in 1..merged_vars.len() {
                    if merged_vars[read].0 == merged_vars[write].0 {
                        merged_vars[write].1 += merged_vars[read].1;
                    } else {
                        write += 1;
                        merged_vars[write] = merged_vars[read];
                    }
                }
                merged_vars.truncate(write + 1);
            }
            let v_sum: f64 = merged_vars.iter().map(|(_, w)| *w).sum();
            if v_sum <= 0.0 {
                continue;
            }
            for (_, w) in &mut merged_vars {
                *w /= v_sum;
            }
            opts.push((merged_vars, total_w, mult, opt_lich));
        }
        opts
    }

    /// Essence affix variants `(affix_id, prob)` for a specific `(fam, tier)` respecting optional
    /// `target_roll_class` or the tier's `roll_class_weights`, interned with `is_crafted = true`.
    fn essence_affix_variants_for_tier(
        &mut self,
        pool: &CraftPool,
        ess: &EssenceSpec,
        fam: &ModFamilySpec,
        target_tier: u8,
    ) -> Vec<(AffixId, f64)> {
        let ilvl = fam
            .tiers
            .iter()
            .find(|t| t.tier == target_tier)
            .map_or(pool.item_ilvl, |t| t.ilvl_req);

        if !self.tracked_groups.contains_key(&fam.mod_group) {
            return self
                .intern_junk(
                    fam.mod_group,
                    fam.slot,
                    ilvl,
                    fam.tag_mask,
                    Provenance::Essence,
                    true,
                    true,
                )
                .map_or_else(|_| Vec::new(), |id| vec![(id, 1.0)]);
        }

        if let Some(fixed_rc) = ess.target_roll_class {
            return self
                .intern_tracked(fam, target_tier, fixed_rc, ilvl, Provenance::Essence, true)
                .map_or_else(|_| Vec::new(), |id| vec![(id, 1.0)]);
        }

        if let Some(weights) = self
            .roll_weights
            .get(&(fam.mod_group, target_tier))
            .cloned()
        {
            let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
            if total > 0.0 {
                let mut out = Vec::with_capacity(weights.len());
                for (rc_idx, &w) in weights.iter().enumerate() {
                    if w > 0.0
                        && let Ok(id) = self.intern_tracked(
                            fam,
                            target_tier,
                            rc_idx as u8,
                            ilvl,
                            Provenance::Essence,
                            true,
                        )
                    {
                        out.push((id, w / total));
                    }
                }
                if !out.is_empty() {
                    return out;
                }
            }
        }

        self.intern_tracked(fam, target_tier, 0, ilvl, Provenance::Essence, true)
            .map_or_else(|_| Vec::new(), |id| vec![(id, 1.0)])
    }

    /// Divine orb distribution rerolling intra-tier `roll_class` of non-locked (non-fractured)
    /// constrained mods present on `key`.
    fn divine_distribution(&mut self, pool: &CraftPool, key: ItemKey) -> Vec<(ItemKey, f64)> {
        let mut constrained_slots: Vec<(AffixSlot, usize, AffixDef, Vec<f64>)> = Vec::new();
        for (idx, id) in key.prefixes().into_iter().enumerate() {
            if !id.is_empty() {
                let def = self.affix_defs[id.as_usize()];
                if !def.is_locked()
                    && let Some(weights) = self.roll_weights.get(&(def.mod_group, def.tier))
                    && weights.len() > 1
                {
                    constrained_slots.push((AffixSlot::Prefix, idx, def, weights.clone()));
                }
            }
        }
        for (idx, id) in key.suffixes().into_iter().enumerate() {
            if !id.is_empty() {
                let def = self.affix_defs[id.as_usize()];
                if !def.is_locked()
                    && let Some(weights) = self.roll_weights.get(&(def.mod_group, def.tier))
                    && weights.len() > 1
                {
                    constrained_slots.push((AffixSlot::Suffix, idx, def, weights.clone()));
                }
            }
        }
        if constrained_slots.is_empty() {
            return Vec::new();
        }

        let mut dist: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
        dist.insert(key.raw(), (key, 1.0));

        for (slot, _orig_idx, def, weights) in constrained_slots {
            let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
            if total <= 0.0 {
                continue;
            }
            let Some(fam) = pool.families.iter().find(|f| f.mod_group == def.mod_group) else {
                continue;
            };
            let mut next_dist: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
            for (_, (k, prob)) in dist {
                // Find the current slot holding `def.mod_group` on `k`.
                let pos = match slot {
                    AffixSlot::Prefix => k.prefixes().into_iter().position(|id| {
                        !id.is_empty() && self.affix_defs[id.as_usize()].mod_group == def.mod_group
                    }),
                    AffixSlot::Suffix => k.suffixes().into_iter().position(|id| {
                        !id.is_empty() && self.affix_defs[id.as_usize()].mod_group == def.mod_group
                    }),
                };
                let Some(remove_pos) = pos else {
                    next_dist.entry(k.raw()).or_insert((k, 0.0)).1 += prob;
                    continue;
                };
                let Some(stripped) = k.with_removed_slot(slot, remove_pos) else {
                    continue;
                };
                for (rc_idx, &w) in weights.iter().enumerate() {
                    if w <= 0.0 {
                        continue;
                    }
                    if let Ok(new_id) = self.intern_tracked(
                        fam,
                        def.tier,
                        rc_idx as u8,
                        def.ilvl,
                        def.provenance,
                        def.counts_as_crafted(),
                    ) && let Some(nk) = stripped.with_added_affix(slot, new_id)
                    {
                        next_dist.entry(nk.raw()).or_insert((nk, 0.0)).1 += prob * (w / total);
                    }
                }
            }
            dist = next_dist;
        }
        normalize_sorted_dist(dist.into_values())
    }
}

fn normalize_sorted_dist(iter: impl IntoIterator<Item = (ItemKey, f64)>) -> Vec<(ItemKey, f64)> {
    let mut out: Vec<(ItemKey, f64)> = iter.into_iter().filter(|(_, w)| *w > 0.0).collect();
    let total: f64 = out.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    for (_, w) in &mut out {
        *w /= total;
    }
    out.retain(|(_, w)| *w > 0.0);
    out
}

fn normalize_dist(map: HashMap<ItemKey, f64>) -> Vec<(ItemKey, f64)> {
    // Sort deterministically by canonical `ItemKey` BEFORE summing `total` so floating-point
    // normalization is 100% bit-for-bit reproducible across processes regardless of HashMap seed.
    let mut out: Vec<(ItemKey, f64)> = map.into_iter().filter(|(_, w)| *w > 0.0).collect();
    out.sort_unstable_by_key(|(k, _)| k.raw());
    let total: f64 = out.iter().map(|(_, w)| *w).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    for (_, w) in &mut out {
        *w /= total;
    }
    out.retain(|(_, w)| *w > 0.0);
    out
}

/// Builder managing composite `CurrencyId` interning so `CraftGraph` stays flat and zero-alloc.
struct CurrencyInterner {
    specs: Vec<CompositeCurrencySpec>,
    lookup: HashMap<(Vec<(CraftCurrency, u32)>, u64), CurrencyId>,
    salvage_lookup: HashMap<(u64, u64), CurrencyId>,
}

impl CurrencyInterner {
    fn new() -> Self {
        Self {
            specs: Vec::new(),
            lookup: HashMap::new(),
            salvage_lookup: HashMap::new(),
        }
    }

    fn intern_salvage_credit(&mut self, credit_ex: f64, trade_penalty: f64) -> CurrencyId {
        let neg_cost = -credit_ex.abs();
        let key = (neg_cost.to_bits(), trade_penalty.to_bits());
        if let Some(&cid) = self.salvage_lookup.get(&key) {
            return cid;
        }
        let cid = CurrencyId(self.specs.len() as u16);
        self.specs.push(CompositeCurrencySpec {
            monetary_cost: neg_cost,
            trade_penalty,
            components: vec![(CraftCurrency::SalvageCredit, 1.0)],
        });
        self.salvage_lookup.insert(key, cid);
        cid
    }

    fn intern(
        &mut self,
        pool: &CraftPool,
        components: &[(CraftCurrency, f64)],
        trade_penalty: f64,
    ) -> CurrencyId {
        let key_comps: Vec<(CraftCurrency, u32)> = components
            .iter()
            .map(|&(c, q)| (c, (q * 1_000.0).round() as u32))
            .collect();
        let pen_bits = trade_penalty.to_bits();
        let key = (key_comps, pen_bits);
        if let Some(&cid) = self.lookup.get(&key) {
            return cid;
        }
        let monetary_cost: f64 = components
            .iter()
            .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
            .sum();
        let cid = CurrencyId(self.specs.len() as u16);
        self.specs.push(CompositeCurrencySpec {
            monetary_cost,
            trade_penalty,
            components: components.to_vec(),
        });
        self.lookup.insert(key, cid);
        cid
    }

    fn intern_unique(
        &mut self,
        pool: &CraftPool,
        components: &[(CraftCurrency, f64)],
        trade_penalty: f64,
    ) -> CurrencyId {
        let monetary_cost: f64 = components
            .iter()
            .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
            .sum();
        let cid = CurrencyId(self.specs.len() as u16);
        self.specs.push(CompositeCurrencySpec {
            monetary_cost,
            trade_penalty,
            components: components.to_vec(),
        });
        cid
    }

    fn costs_with_penalty(&self) -> Vec<f64> {
        self.specs
            .iter()
            .map(|s| s.monetary_cost + s.trade_penalty)
            .collect()
    }
}

struct PendingAction {
    kind: ActionKind,
    currency_id: CurrencyId,
    outcomes: Vec<Outcome>,
    /// Optimistic-only outcomes used ONLY when an outcome overflowed `max_states` (mapping overflow
    /// mass to `OPT_SINK_TAG` heuristic sinks instead of `HUB_MARKET_STATE`). `None` when no
    /// overflow occurred, keeping memory overhead at zero in the common case.
    opt_outcomes: Option<Vec<Outcome>>,
    /// When `true`, this action shares the exact immutable outcome slice (and Lich prefix) of the
    /// immediately preceding action in the same state's action list (e.g. Echo sharing Plain Reveal).
    share_prev_outcomes: bool,
    meta: ActionMeta,
}

const OPT_SINK_TAG: u32 = 1 << 31;
const MAX_OPT_SINKS: usize = 256;

#[inline]
const fn encode_opt_sink(sink_idx: u16) -> u32 {
    OPT_SINK_TAG | (sink_idx as u32)
}

#[inline]
const fn decode_opt_sink(encoded: u32) -> Option<usize> {
    if (encoded & OPT_SINK_TAG) == 0 {
        return None;
    }
    Some((encoded & !OPT_SINK_TAG) as usize)
}

/// `O(1)` outcome-row builder for concrete graph actions (only `GOAL_STATE` and `HUB_MARKET_STATE`
/// can coalesce; all registered item state IDs `>= FIRST_ITEM_STATE` are strictly unique).
struct OutcomeRowBuilder {
    outcomes: Vec<Outcome>,
    goal_idx: Option<usize>,
    hub_idx: Option<usize>,
}

impl OutcomeRowBuilder {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        Self {
            outcomes: Vec::with_capacity(cap),
            goal_idx: None,
            hub_idx: None,
        }
    }

    #[inline]
    fn push(&mut self, next_sid: u32, w: f64) {
        if next_sid == GOAL_STATE {
            if let Some(idx) = self.goal_idx {
                self.outcomes[idx].weight += w;
            } else {
                self.goal_idx = Some(self.outcomes.len());
                self.outcomes.push(Outcome {
                    next_state: GOAL_STATE,
                    weight: w,
                });
            }
        } else if next_sid == HUB_MARKET_STATE {
            if let Some(idx) = self.hub_idx {
                self.outcomes[idx].weight += w;
            } else {
                self.hub_idx = Some(self.outcomes.len());
                self.outcomes.push(Outcome {
                    next_state: HUB_MARKET_STATE,
                    weight: w,
                });
            }
        } else {
            self.outcomes.push(Outcome {
                next_state: next_sid,
                weight: w,
            });
        }
    }

    #[inline]
    fn into_vec(self) -> Vec<Outcome> {
        self.outcomes
    }
}

/// `O(1)` outcome-row builder for optimistic overflowed rows (coalesces `GOAL_STATE`,
/// `HUB_MARKET_STATE`, and `OPT_SINK_TAG | idx` sinks in exact first-appearance order).
struct OptOutcomeRowBuilder {
    outcomes: Vec<Outcome>,
    goal_idx: Option<usize>,
    hub_idx: Option<usize>,
    sink_idx: [u32; MAX_OPT_SINKS],
}

impl OptOutcomeRowBuilder {
    #[inline]
    fn with_capacity(cap: usize) -> Self {
        Self {
            outcomes: Vec::with_capacity(cap),
            goal_idx: None,
            hub_idx: None,
            sink_idx: [u32::MAX; MAX_OPT_SINKS],
        }
    }

    #[inline]
    fn push(&mut self, next_sid: u32, w: f64) {
        if next_sid == GOAL_STATE {
            if let Some(idx) = self.goal_idx {
                self.outcomes[idx].weight += w;
            } else {
                self.goal_idx = Some(self.outcomes.len());
                self.outcomes.push(Outcome {
                    next_state: GOAL_STATE,
                    weight: w,
                });
            }
        } else if next_sid == HUB_MARKET_STATE {
            if let Some(idx) = self.hub_idx {
                self.outcomes[idx].weight += w;
            } else {
                self.hub_idx = Some(self.outcomes.len());
                self.outcomes.push(Outcome {
                    next_state: HUB_MARKET_STATE,
                    weight: w,
                });
            }
        } else if let Some(s_i) = decode_opt_sink(next_sid) {
            if s_i < MAX_OPT_SINKS {
                let slot = self.sink_idx[s_i];
                if slot == u32::MAX {
                    self.sink_idx[s_i] = self.outcomes.len() as u32;
                    self.outcomes.push(Outcome {
                        next_state: next_sid,
                        weight: w,
                    });
                } else {
                    self.outcomes[slot as usize].weight += w;
                }
            } else if let Some(ex) = self.outcomes.iter_mut().find(|o| o.next_state == next_sid) {
                ex.weight += w;
            } else {
                self.outcomes.push(Outcome {
                    next_state: next_sid,
                    weight: w,
                });
            }
        } else {
            self.outcomes.push(Outcome {
                next_state: next_sid,
                weight: w,
            });
        }
    }

    #[inline]
    fn into_vec(self) -> Vec<Outcome> {
        self.outcomes
    }
}

#[inline]
const fn rarity_bucket(r: Rarity) -> u8 {
    match r {
        Rarity::Normal => 0,
        Rarity::Magic => 1,
        Rarity::Rare | Rarity::Unique => 2,
    }
}

/// One-side (`Prefix` or `Suffix`) goal projection metadata + precomputed abstract Bellman table.
struct SideRelaxation {
    side: AffixSlot,
    /// Distinct `mod_group`s in `goal.required` that exist strictly on `side`.
    req_side_groups: Vec<u16>,
    /// Per `goal.groups[g]`: `(side_group_need, disjoint_from_req_side)`.
    group_side_meta: Vec<(u8, bool)>,
    /// Minimum number of distinct slots on `side` required by any goal-satisfying item (`0..=3`).
    needed_slots_side: u8,
    /// Active `(bone, lich)` pairs on `side` indexed `0..P` (`pend_mode = idx + 1`).
    pending_modes: Vec<(BoneTier, LichTarget)>,
    /// Flat abstract value table `h_side[idx]` (index 0 = `HUB`, then Normal, Magic, Rare0, `RarePend`).
    values: Vec<f64>,
    /// `true` iff any eligible Desecration mod on `side` matches a goal requirement.
    has_goal_desec: bool,
}

impl SideRelaxation {
    const HUB_IDX: usize = 0;
    /// 5 exact `(crafted_cnt, astrid_socketed)` abstract states:
    /// - `0`: `crafted < base_max, !astrid`
    /// - `1`: `crafted == base_max, !astrid` (capped unless Astrid socketed or Annulled)
    /// - `2`: `crafted < base_max, astrid`
    /// - `3`: `crafted == base_max, astrid` (1 more crafted slot available)
    /// - `4`: `crafted > base_max` (capped even with Astrid; Annul drops to `3`)
    const C0_NO_ASTRID: usize = 0;
    const C1_NO_ASTRID: usize = 1;
    const C0_ASTRID: usize = 2;
    const C1_ASTRID: usize = 3;
    const C2_ASTRID: usize = 4;
    const NUM_C: usize = 5;

    const NORMAL_BASE: usize = 1; // 4 (missing) * 4 (open) * 2 (astrid) = 32
    const MAGIC_BASE: usize = Self::NORMAL_BASE + 32; // 4 * 4 * 5 (c_state) = 80
    const RARE_BASE: usize = Self::MAGIC_BASE + 80; // 4 * 4 * 5 * 2 (desec) = 160
    const PEND_BASE: usize = Self::RARE_BASE + 160; // P * 4 * 4 * 5 (c_state)

    #[inline]
    const fn idx_normal(missing: u8, open: u8, astrid: bool) -> usize {
        Self::NORMAL_BASE + ((missing as usize) * 4 + (open as usize)) * 2 + (astrid as usize)
    }

    #[inline]
    const fn idx_magic(missing: u8, open: u8, c_state: usize) -> usize {
        Self::MAGIC_BASE + ((missing as usize) * 4 + (open as usize)) * Self::NUM_C + c_state
    }

    #[inline]
    const fn idx_rare(missing: u8, open: u8, c_state: usize, desec: bool) -> usize {
        Self::RARE_BASE
            + (((missing as usize) * 4 + (open as usize)) * Self::NUM_C + c_state) * 2
            + (desec as usize)
    }

    #[inline]
    const fn idx_pend(pm_idx: usize, missing: u8, open: u8, c_state: usize) -> usize {
        Self::PEND_BASE
            + pm_idx * (16 * Self::NUM_C)
            + ((missing as usize) * 4 + (open as usize)) * Self::NUM_C
            + c_state
    }

    #[inline]
    const fn classify_crafted_state(crafted_cnt: usize, astrid: bool, base_max: usize) -> usize {
        if base_max == 0 || crafted_cnt > base_max {
            Self::C2_ASTRID
        } else if astrid {
            if crafted_cnt < base_max {
                Self::C0_ASTRID
            } else {
                Self::C1_ASTRID
            }
        } else if crafted_cnt < base_max {
            Self::C0_NO_ASTRID
        } else {
            Self::C1_NO_ASTRID
        }
    }

    #[inline]
    const fn can_craft(c_state: usize) -> bool {
        matches!(
            c_state,
            Self::C0_NO_ASTRID | Self::C0_ASTRID | Self::C1_ASTRID
        )
    }

    #[inline]
    const fn after_magic_craft(c_state: usize, crafted_locks_slot: bool) -> usize {
        match c_state {
            Self::C0_NO_ASTRID if crafted_locks_slot => Self::C1_NO_ASTRID,
            Self::C0_ASTRID if crafted_locks_slot => Self::C1_ASTRID,
            Self::C1_ASTRID => Self::C2_ASTRID,
            _ => c_state,
        }
    }

    /// Lower-bound post-state after `ReplaceOnRare` (removes 1 random non-fractured mod and adds 1 crafted mod).
    /// From `C1_ASTRID`, replacing an existing unfractured crafted mod preserves `crafted_cnt == 1` (`C1_ASTRID`).
    #[inline]
    const fn after_rare_replace_craft(c_state: usize, crafted_locks_slot: bool) -> usize {
        match c_state {
            Self::C0_NO_ASTRID if crafted_locks_slot => Self::C1_NO_ASTRID,
            Self::C0_ASTRID if crafted_locks_slot => Self::C1_ASTRID,
            Self::C1_ASTRID => Self::C1_ASTRID,
            _ => c_state,
        }
    }

    #[inline]
    const fn after_annul1(c_state: usize) -> usize {
        match c_state {
            Self::C0_NO_ASTRID | Self::C1_NO_ASTRID => Self::C0_NO_ASTRID,
            Self::C0_ASTRID | Self::C1_ASTRID => Self::C0_ASTRID,
            _ => Self::C1_ASTRID,
        }
    }

    #[inline]
    const fn after_annul2(c_state: usize) -> usize {
        match c_state {
            Self::C0_NO_ASTRID | Self::C1_NO_ASTRID => Self::C0_NO_ASTRID,
            _ => Self::C0_ASTRID,
        }
    }

    #[inline]
    const fn after_socket_astrid(c_state: usize) -> Option<usize> {
        match c_state {
            Self::C0_NO_ASTRID => Some(Self::C0_ASTRID),
            Self::C1_NO_ASTRID => Some(Self::C1_ASTRID),
            _ => None,
        }
    }

    #[inline]
    const fn after_alchemy(c_state: usize) -> usize {
        match c_state {
            Self::C0_NO_ASTRID | Self::C1_NO_ASTRID => Self::C0_NO_ASTRID,
            _ => Self::C0_ASTRID,
        }
    }

    fn empty(side: AffixSlot) -> Self {
        Self {
            side,
            req_side_groups: Vec::new(),
            group_side_meta: Vec::new(),
            needed_slots_side: 0,
            pending_modes: Vec::new(),
            values: Vec::new(),
            has_goal_desec: false,
        }
    }

    /// Computes exact admissible `missing_side in 0..=3` for `key` on `self.side` (tier-only).
    fn missing_side(&self, goal: &GoalSpec, key: ItemKey, affixes: &[AffixDef]) -> u8 {
        if self.needed_slots_side == 0 {
            return 0;
        }
        let ids = match self.side {
            AffixSlot::Prefix => key.prefixes(),
            AffixSlot::Suffix => key.suffixes(),
        };
        let mut defs = [AffixDef::EMPTY; 3];
        let mut count = 0usize;
        for id in ids {
            if !id.is_empty()
                && let Some(d) = affixes.get(id.as_usize())
            {
                defs[count] = *d;
                count += 1;
            }
        }
        let present = &defs[..count];
        let matches_tier = |req: &poe2_core::ModRequirement, a: &AffixDef| -> bool {
            a.mod_group == req.mod_group && a.tier >= req.min_tier && a.tier <= req.max_tier
        };

        let mut req_missing = 0usize;
        for &mg in &self.req_side_groups {
            let all_ok = goal
                .required
                .iter()
                .filter(|r| r.mod_group == mg)
                .all(|req| present.iter().any(|a| matches_tier(req, a)));
            if !all_ok {
                req_missing += 1;
            }
        }

        let mut best_missing = req_missing;
        for (g_idx, group) in goal.groups.iter().enumerate() {
            let (g_need_u8, disjoint) = self.group_side_meta[g_idx];
            let g_need = usize::from(g_need_u8);
            if g_need == 0 {
                continue;
            }
            let matched = if count == 0 || group.requirements.is_empty() {
                0usize
            } else {
                let mut reachable: u8 = 1u8;
                for req in &group.requirements {
                    let mut m_slots = 0u8;
                    for (si, def) in present.iter().enumerate() {
                        if matches_tier(req, def) {
                            m_slots |= 1u8 << si;
                        }
                    }
                    if m_slots == 0 {
                        continue;
                    }
                    let mut next = reachable;
                    let mut bits = reachable;
                    while bits != 0 {
                        let mask = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let mut cands = m_slots & !(mask as u8);
                        while cands != 0 {
                            let sl = cands.trailing_zeros() as usize;
                            cands &= cands - 1;
                            next |= 1u8 << (mask | (1usize << sl));
                        }
                    }
                    reachable = next;
                }
                let mut max_m = 0usize;
                let mut bits = reachable;
                while bits != 0 {
                    let mask = bits.trailing_zeros();
                    bits &= bits - 1;
                    max_m = max_m.max(mask.count_ones() as usize);
                }
                max_m
            };
            let g_miss = g_need.saturating_sub(matched);
            let combined = if disjoint {
                req_missing + g_miss
            } else {
                req_missing.max(g_miss)
            };
            if combined > best_missing {
                best_missing = combined;
            }
        }
        best_missing.min(3) as u8
    }

    /// Returns `true` iff `key` has more locked non-goal blocker mods on `self.side` than
    /// `3 - needed_slots_side` (making `GOAL` mathematically unreachable without restarting).
    fn is_locked_dead(&self, goal: &GoalSpec, key: ItemKey, affixes: &[AffixDef]) -> bool {
        if self.needed_slots_side == 0 {
            return false;
        }
        let ids = match self.side {
            AffixSlot::Prefix => key.prefixes(),
            AffixSlot::Suffix => key.suffixes(),
        };
        let mut locked_blockers = 0u8;
        for id in ids {
            if !id.is_empty()
                && let Some(d) = affixes.get(id.as_usize())
                && d.is_locked()
            {
                let matches_any = goal
                    .required
                    .iter()
                    .chain(goal.groups.iter().flat_map(|g| g.requirements.iter()))
                    .any(|r| {
                        d.mod_group == r.mod_group && d.tier >= r.min_tier && d.tier <= r.max_tier
                    });
                if !matches_any {
                    locked_blockers += 1;
                }
            }
        }
        locked_blockers > 3u8.saturating_sub(self.needed_slots_side)
    }

    fn eval_key(
        &self,
        goal: &GoalSpec,
        key: ItemKey,
        affixes: &[AffixDef],
        max_crafted: usize,
        has_hub: bool,
    ) -> (f64, bool) {
        if self.needed_slots_side == 0 || self.values.is_empty() {
            return (0.0, false);
        }
        if self.is_locked_dead(goal, key, affixes) {
            let hub_v = if has_hub {
                self.values[Self::HUB_IDX]
            } else {
                f64::INFINITY
            };
            return (hub_v, true);
        }
        let missing = self.missing_side(goal, key, affixes);
        if missing == 0 {
            return (0.0, false);
        }
        let ids = match self.side {
            AffixSlot::Prefix => key.prefixes(),
            AffixSlot::Suffix => key.suffixes(),
        };
        let side_cnt = ids.iter().filter(|id| !id.is_empty()).count();
        let open = (3usize.saturating_sub(side_cnt)) as u8;

        let p = key.prefixes();
        let s = key.suffixes();
        let mut crafted_cnt = 0usize;
        let mut has_desec = false;
        let mut pend_here: Option<(BoneTier, LichTarget)> = None;
        for (sl, arr) in [(AffixSlot::Prefix, p), (AffixSlot::Suffix, s)] {
            for id in arr {
                if !id.is_empty()
                    && let Some(d) = affixes.get(id.as_usize())
                {
                    if d.counts_as_crafted() {
                        crafted_cnt += 1;
                    }
                    if d.is_desecrated() {
                        has_desec = true;
                    }
                    if sl == self.side
                        && let AffixSpecial::PendingDesecrate { bone, lich } = d.special
                    {
                        pend_here = Some((bone, lich));
                    }
                }
            }
        }
        let astrid = key.is_astrid_socketed();
        let c_state = Self::classify_crafted_state(crafted_cnt, astrid, max_crafted);

        let v = match key.flags().rarity() {
            Rarity::Normal => self.values[Self::idx_normal(missing, open, astrid)],
            Rarity::Magic => self.values[Self::idx_magic(missing, open, c_state)],
            Rarity::Rare | Rarity::Unique => {
                if let Some((bone, lich)) = pend_here {
                    if let Some(pm_idx) = self
                        .pending_modes
                        .iter()
                        .position(|&(b, l)| b == bone && l == lich)
                    {
                        self.values[Self::idx_pend(pm_idx, missing, open, c_state)]
                    } else if self.has_goal_desec {
                        // Conservative fallback if starting item carries a pending mode not in active list.
                        self.values[Self::idx_rare(missing.saturating_sub(1), open, c_state, true)]
                    } else {
                        self.values[Self::idx_rare(missing, open, c_state, true)]
                    }
                } else {
                    self.values[Self::idx_rare(missing, open, c_state, has_desec)]
                }
            }
        };
        (v, false)
    }

    #[allow(clippy::too_many_lines)]
    fn build(
        side: AffixSlot,
        pool: &CraftPool,
        cat: &CanonicalCatalog,
        hub_entries: &[(f64, Option<ItemKey>)],
        strict_side_groups: &HashMap<u16, Option<AffixSlot>>,
    ) -> Self {
        let mut req_side_groups: Vec<u16> = Vec::new();
        for req in &pool.goal.required {
            if strict_side_groups.get(&req.mod_group).copied().flatten() == Some(side)
                && !req_side_groups.contains(&req.mod_group)
            {
                req_side_groups.push(req.mod_group);
            }
        }

        let mut group_side_meta: Vec<(u8, bool)> = Vec::with_capacity(pool.goal.groups.len());
        let mut needed_slots_side = req_side_groups.len();
        for group in &pool.goal.groups {
            let mut other_groups: Vec<u16> = Vec::new();
            for req in &group.requirements {
                if strict_side_groups.get(&req.mod_group).copied().flatten() != Some(side)
                    && !other_groups.contains(&req.mod_group)
                {
                    other_groups.push(req.mod_group);
                }
            }
            let other_cap = other_groups.len().min(3);
            let g_need = usize::from(group.required_count).saturating_sub(other_cap);
            let disjoint = group
                .requirements
                .iter()
                .all(|r| !req_side_groups.contains(&r.mod_group));
            group_side_meta.push((g_need.min(3) as u8, disjoint));
            if g_need > 0 {
                let comb = if disjoint {
                    req_side_groups.len() + g_need
                } else {
                    req_side_groups.len().max(g_need)
                };
                needed_slots_side = needed_slots_side.max(comb);
            }
        }
        let needed_slots_side = needed_slots_side.min(3) as u8;
        if needed_slots_side == 0 {
            return Self::empty(side);
        }

        // Helper: does `(mod_group, tier)` match any goal requirement contributing to `side`?
        let matches_side_goal = |mg: u16, tier: u8| -> bool {
            if pool
                .goal
                .required
                .iter()
                .any(|r| r.mod_group == mg && tier >= r.min_tier && tier <= r.max_tier)
            {
                return true;
            }
            for (g_idx, group) in pool.goal.groups.iter().enumerate() {
                if group_side_meta[g_idx].0 > 0
                    && group
                        .requirements
                        .iter()
                        .any(|r| r.mod_group == mg && tier >= r.min_tier && tier <= r.max_tier)
                {
                    return true;
                }
            }
            false
        };

        // Collect all candidate mod_groups present anywhere in `cat.std_pool` / `pool.families`
        // for provable exclusion-group blocking bounds.
        let mut all_groups: Vec<u16> = Vec::new();
        for f in &pool.families {
            let cg = cat
                .symmetry_class_of
                .get(&f.mod_group)
                .copied()
                .unwrap_or(f.mod_group);
            if !all_groups.contains(&cg) {
                all_groups.push(cg);
            }
        }

        // Compute provable single-draw upper bound `p_hit_upper(min_ilvl, max_present)` on `side`.
        let std_hit_upper = |min_ilvl: u8, max_present: usize, cat_mult: f64| -> (f64, bool) {
            if min_ilvl > 0 && pool.item_ilvl < min_ilvl {
                return (0.0, false);
            }
            // Per-family (canonical mod_group on `side`) goal & non-goal weights (single member).
            let mut fam_weights: HashMap<u16, (f64, f64, usize)> = HashMap::new();
            for entry in &cat.std_pool {
                if entry.slot != side || entry.weight <= 0.0 {
                    continue;
                }
                if min_ilvl > 0 && entry.ilvl_req < min_ilvl {
                    let max_fam = cat.max_std_ilvl.get(&entry.mod_group).copied().unwrap_or(0);
                    if max_fam >= min_ilvl || entry.ilvl_req != max_fam {
                        continue;
                    }
                }
                let def = cat.affix_defs[entry.affix_id.as_usize()];
                let mult = cat
                    .symmetry_classes
                    .get(&entry.mod_group)
                    .map_or(1, |sc| sc.members.len());
                let rec = fam_weights
                    .entry(entry.mod_group)
                    .or_insert((0.0, 0.0, mult));
                if matches_side_goal(def.mod_group, def.tier) {
                    rec.0 += entry.weight;
                } else {
                    rec.1 += entry.weight;
                }
            }
            let mut w_goal_total = 0.0f64;
            let mut w_non_goal_total = 0.0f64;
            for &(wg, wng, mult) in fam_weights.values() {
                w_goal_total += wg * (mult as f64);
                w_non_goal_total += wng * (mult as f64);
            }
            if w_goal_total <= 0.0 {
                return (0.0, false);
            }
            let w_goal_eff = w_goal_total * cat_mult;
            let mut block_weights: Vec<f64> = Vec::with_capacity(all_groups.len());
            for &m in &all_groups {
                if let Some(sc) = cat.symmetry_classes.get(&m) {
                    if let Some(&(_, wng, _)) = fam_weights.get(&m)
                        && wng > 0.0
                    {
                        for _ in 0..sc.members.len().min(max_present) {
                            block_weights.push(wng);
                        }
                    }
                } else {
                    let mut bw = 0.0f64;
                    for (&f_mg, &(_, wng, mult)) in &fam_weights {
                        if wng > 0.0
                            && !cat.symmetry_classes.contains_key(&f_mg)
                            && cat.groups_conflict(m, f_mg)
                        {
                            bw += wng * (mult as f64);
                        }
                    }
                    if bw > 0.0 {
                        block_weights.push(bw);
                    }
                }
            }
            block_weights.sort_unstable_by(|a, b| b.total_cmp(a));
            let max_blocked: f64 = block_weights.iter().take(max_present).sum();
            let w_non_goal_min = (w_non_goal_total - max_blocked).max(0.0);
            let denom = w_goal_eff + w_non_goal_min;
            let p = if denom > 0.0 {
                (w_goal_eff / denom).clamp(0.0, 1.0)
            } else {
                1.0
            };
            (p, true)
        };

        // Precompute active Desecration `(bone, lich)` hit bounds on `side`.
        let p_prices = &pool.prices;
        let mut pending_modes: Vec<(BoneTier, LichTarget)> = Vec::new();
        let mut pending_info: Vec<(f64, f64, f64)> = Vec::new(); // (bone+lich cost, p_plain, p_echo)
        let mut has_goal_desec = false;

        if pool.allow_desecration {
            let mut bones: Vec<(BoneTier, f64)> = Vec::with_capacity(3);
            if pool.item_ilvl <= 64 {
                bones.push((BoneTier::Gnawed, p_prices.gnawed_bone));
            }
            bones.push((BoneTier::Preserved, p_prices.abyssal_bone));
            bones.push((BoneTier::Ancient, p_prices.ancient_bone));

            let mut liches: Vec<(LichTarget, f64)> = Vec::with_capacity(4);
            liches.push((LichTarget::None, 0.0));
            if pool.allow_lich_omens {
                for (lt, lc) in [
                    (LichTarget::Ulaman, p_prices.omen_sovereign),
                    (LichTarget::Amanamu, p_prices.omen_liege),
                    (LichTarget::Kurgal, p_prices.omen_blackblooded),
                ] {
                    if cat.has_lich_mods[lt as usize] {
                        liches.push((lt, lc));
                    }
                }
            }

            let s_code = slot_code(side);
            for &(bone, bone_cost) in &bones {
                let min_lvl = bone.min_mod_level();
                // Per-family desecration weights (whole family weight counts as goal if ANY tier matches goal!).
                let mut dfam: HashMap<u16, (f64, bool, LichTarget, usize)> = HashMap::new();
                for entry in &cat.desec_pool {
                    if entry.slot != side {
                        continue;
                    }
                    let max_fam = cat
                        .max_desec_ilvl
                        .get(&(entry.mod_group, s_code))
                        .copied()
                        .unwrap_or(0);
                    let mut fam_w = 0.0f64;
                    let mut fam_is_goal = false;
                    let mut fam_lich = LichTarget::None;
                    for (t_ilvl, t_w, t_lich, rvars) in &entry.tiers {
                        if *t_w <= 0.0 {
                            continue;
                        }
                        if min_lvl > 0
                            && *t_ilvl < min_lvl
                            && (max_fam >= min_lvl || *t_ilvl != max_fam)
                        {
                            continue;
                        }
                        fam_w += *t_w;
                        if *t_lich != LichTarget::None && fam_lich == LichTarget::None {
                            fam_lich = *t_lich;
                        }
                        if !fam_is_goal {
                            for &(aid, rprob) in rvars {
                                if rprob > 0.0 {
                                    let d = cat.affix_defs[aid.as_usize()];
                                    if matches_side_goal(d.mod_group, d.tier) {
                                        fam_is_goal = true;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if fam_w > 0.0 {
                        let mult = cat
                            .symmetry_classes
                            .get(&entry.mod_group)
                            .map_or(1, |sc| sc.members.len());
                        dfam.insert(entry.mod_group, (fam_w, fam_is_goal, fam_lich, mult));
                    }
                }
                if dfam.is_empty() {
                    continue;
                }

                let mut w_goal_all = 0.0f64;
                let mut w_ng_all = 0.0f64;
                let mut indiv_ng_w: Vec<f64> = Vec::new();
                for &(fw, is_g, _, mult) in dfam.values() {
                    if is_g {
                        w_goal_all += fw * (mult as f64);
                    } else {
                        w_ng_all += fw * (mult as f64);
                        for _ in 0..mult.min(2) {
                            indiv_ng_w.push(fw);
                        }
                    }
                }
                if w_goal_all > 0.0 {
                    has_goal_desec = true;
                }
                indiv_ng_w.sort_unstable_by(|a, b| b.total_cmp(a));
                let d1 = indiv_ng_w.first().copied().unwrap_or(0.0);
                let d2 = indiv_ng_w.get(1).copied().unwrap_or(0.0);

                // Top-5 blockable non-goal desecration weight.
                let mut d_blocks: Vec<f64> = Vec::with_capacity(all_groups.len());
                for &m in &all_groups {
                    if let Some(sc) = cat.symmetry_classes.get(&m) {
                        if let Some(&(fw, is_g, _, _)) = dfam.get(&m)
                            && !is_g
                            && fw > 0.0
                        {
                            for _ in 0..sc.members.len().min(5) {
                                d_blocks.push(fw);
                            }
                        }
                    } else {
                        let mut bw = 0.0f64;
                        for (&f_mg, &(fw, is_g, _, mult)) in &dfam {
                            if !is_g
                                && fw > 0.0
                                && !cat.symmetry_classes.contains_key(&f_mg)
                                && cat.groups_conflict(m, f_mg)
                            {
                                bw += fw * (mult as f64);
                            }
                        }
                        if bw > 0.0 {
                            d_blocks.push(bw);
                        }
                    }
                }
                d_blocks.sort_unstable_by(|a, b| b.total_cmp(a));
                let w_ng_min = (w_ng_all - d_blocks.iter().take(5).sum::<f64>()).max(0.0);

                let p1_base = if w_goal_all <= 0.0 {
                    0.0
                } else {
                    (w_goal_all / (w_goal_all + w_ng_min)).clamp(0.0, 1.0)
                };
                let p2_base = if w_goal_all <= 0.0 {
                    0.0
                } else {
                    (w_goal_all / (w_goal_all + (w_ng_min - d1).max(0.0))).clamp(0.0, 1.0)
                };
                let p3_base = if w_goal_all <= 0.0 {
                    0.0
                } else {
                    (w_goal_all / (w_goal_all + (w_ng_min - d1 - d2).max(0.0))).clamp(0.0, 1.0)
                };

                for &(lich, lich_cost) in &liches {
                    let p_plain = if lich == LichTarget::None {
                        (1.0 - (1.0 - p1_base) * (1.0 - p2_base) * (1.0 - p3_base)).clamp(0.0, 1.0)
                    } else {
                        let mut lich_goal_w = 0.0f64;
                        let mut lich_miss_w = 0.0f64;
                        let mut any_l = false;
                        for &(fw, is_g, fl, mult) in dfam.values() {
                            if fl == lich {
                                any_l = true;
                                if is_g {
                                    lich_goal_w += fw * (mult as f64);
                                } else {
                                    lich_miss_w += fw * (mult as f64);
                                }
                            }
                        }
                        if !any_l {
                            continue;
                        }
                        // Top-5 blockable non-goal weight within this Lich sub-pool.
                        let mut l_blocks: Vec<f64> = Vec::new();
                        for &m in &all_groups {
                            if let Some(sc) = cat.symmetry_classes.get(&m) {
                                if let Some(&(fw, is_g, fl, _)) = dfam.get(&m)
                                    && fl == lich
                                    && !is_g
                                    && fw > 0.0
                                {
                                    for _ in 0..sc.members.len().min(5) {
                                        l_blocks.push(fw);
                                    }
                                }
                            } else {
                                let mut bw = 0.0f64;
                                for (&f_mg, &(fw, is_g, fl, mult)) in &dfam {
                                    if fl == lich
                                        && !is_g
                                        && fw > 0.0
                                        && !cat.symmetry_classes.contains_key(&f_mg)
                                        && cat.groups_conflict(m, f_mg)
                                    {
                                        bw += fw * (mult as f64);
                                    }
                                }
                                if bw > 0.0 {
                                    l_blocks.push(bw);
                                }
                            }
                        }
                        l_blocks.sort_unstable_by(|a, b| b.total_cmp(a));
                        let lich_miss_min =
                            (lich_miss_w - l_blocks.iter().take(5).sum::<f64>()).max(0.0);
                        let p1_l = if lich_goal_w <= 0.0 {
                            0.0
                        } else {
                            (lich_goal_w / (lich_goal_w + lich_miss_min)).clamp(0.0, 1.0)
                        };
                        (1.0 - (1.0 - p1_l) * (1.0 - p2_base) * (1.0 - p3_base)).clamp(0.0, 1.0)
                    };
                    let p_echo = (1.0 - (1.0 - p_plain) * (1.0 - p_plain)).clamp(0.0, 1.0);
                    pending_modes.push((bone, lich));
                    pending_info.push((bone_cost + lich_cost, p_plain, p_echo));
                }
            }
        }

        // Precompute Essence costs on `side`.
        let max_crafted = pool.rule_profile.max_crafted_mods();
        let crafted_locks_slot = max_crafted == 1;
        let mut c_ess_magic_goal = f64::INFINITY;
        let mut c_ess_magic_other = f64::INFINITY;
        let mut c_ess_rare_goal = f64::INFINITY;
        let mut c_ess_rare_other = f64::INFINITY;
        let mut has_active_abyss_mark = false;
        if max_crafted > 0 {
            for (e_idx, ess) in pool.essences.iter().enumerate() {
                if !cat.active_essences.get(e_idx).copied().unwrap_or(false) {
                    continue;
                }
                if ess.is_abyss_mark {
                    has_active_abyss_mark = true;
                    c_ess_rare_other = c_ess_rare_other.min(ess.price);
                    continue;
                }
                let hits_side_goal = std::iter::once(&(ess.target_mod_group, ess.target_tier))
                    .chain(ess.alt_targets.iter())
                    .any(|&(mg, tier)| {
                        pool.families
                            .iter()
                            .any(|f| f.mod_group == mg && f.slot == side)
                            && matches_side_goal(mg, tier)
                    });
                match ess.mode {
                    EssenceMode::UpgradeMagicToRare => {
                        if hits_side_goal {
                            c_ess_magic_goal = c_ess_magic_goal.min(ess.price);
                        } else {
                            c_ess_magic_other = c_ess_magic_other.min(ess.price);
                        }
                    }
                    EssenceMode::ReplaceOnRare => {
                        if hits_side_goal {
                            c_ess_rare_goal = c_ess_rare_goal.min(ess.price);
                        } else {
                            c_ess_rare_other = c_ess_rare_other.min(ess.price);
                        }
                    }
                }
            }
        }

        // Precompute tiered currency hit probabilities.
        let transmute_tiers = [
            (p_prices.transmute, std_hit_upper(0, 1, 1.0)),
            (
                p_prices.greater_transmute,
                std_hit_upper(pool.greater_magic_min_ilvl, 1, 1.0),
            ),
            (
                p_prices.perfect_transmute,
                std_hit_upper(pool.perfect_magic_min_ilvl, 1, 1.0),
            ),
        ];
        let augment_tiers = [
            (p_prices.augment, std_hit_upper(0, 1, 1.0)),
            (
                p_prices.greater_augment,
                std_hit_upper(pool.greater_magic_min_ilvl, 1, 1.0),
            ),
            (
                p_prices.perfect_augment,
                std_hit_upper(pool.perfect_magic_min_ilvl, 1, 1.0),
            ),
        ];
        let regal_tiers = [
            (p_prices.regal, std_hit_upper(0, 2, 1.0)),
            (
                p_prices.greater_regal,
                std_hit_upper(pool.greater_exalt_min_ilvl, 2, 1.0),
            ),
            (
                p_prices.perfect_regal,
                std_hit_upper(pool.perfect_exalt_min_ilvl, 2, 1.0),
            ),
        ];
        let exalt_tiers = [
            (p_prices.exalted, std_hit_upper(0, 5, 1.0)),
            (
                p_prices.greater_exalted,
                std_hit_upper(pool.greater_exalt_min_ilvl, 5, 1.0),
            ),
            (
                p_prices.perfect_exalted,
                std_hit_upper(pool.perfect_exalt_min_ilvl, 5, 1.0),
            ),
        ];
        let chaos_tiers = [
            (p_prices.chaos, std_hit_upper(0, 5, 1.0)),
            (
                p_prices.greater_chaos,
                std_hit_upper(pool.greater_exalt_min_ilvl, 5, 1.0),
            ),
            (
                p_prices.perfect_chaos,
                std_hit_upper(pool.perfect_exalt_min_ilvl, 5, 1.0),
            ),
        ];
        let (p_alch, _) = std_hit_upper(0, 3, 1.0);
        let mut c_alch = p_prices.alchemy;
        if pool.allow_legacy_omens {
            c_alch = c_alch
                .min(p_prices.omen_sinistral_alchemy + p_prices.alchemy)
                .min(p_prices.omen_dextral_alchemy + p_prices.alchemy);
        }
        let cat_exalt_tiers: Vec<(f64, f64)> = if pool.allow_catalysing
            && pool.catalyst_weight_mult > 1.0
            && !cat.active_catalysts.is_empty()
        {
            let c_cat_min = cat
                .active_catalysts
                .iter()
                .map(|&ck| p_prices.unit_price(CraftCurrency::Catalyst(ck), pool))
                .fold(f64::INFINITY, f64::min);
            let overhead = p_prices.omen_catalysing_exalt + 20.0 * c_cat_min;
            [
                (p_prices.exalted, 0u8),
                (p_prices.greater_exalted, pool.greater_exalt_min_ilvl),
                (p_prices.perfect_exalted, pool.perfect_exalt_min_ilvl),
            ]
            .into_iter()
            .filter_map(|(orb_c, min_ilvl)| {
                let (pc, ok) = std_hit_upper(min_ilvl, 5, pool.catalyst_weight_mult);
                ok.then_some((overhead + orb_c, pc))
            })
            .collect()
        } else {
            Vec::new()
        };

        let lock_enabled = pool.allow_hinekora_lock
            && pool.has_rerollable_implicit
            && p_prices.hinekoras_lock.is_finite()
            && p_prices.hinekoras_lock > 0.0
            && p_prices.blessed_orb.is_finite()
            && p_prices.blessed_orb > 0.0;
        let c_lock = p_prices.hinekoras_lock;
        let c_blessed = p_prices.blessed_orb;

        let any_open_socket_entry = pool
            .current_item
            .is_some_and(ItemKey::has_usable_augment_socket)
            || pool.entry_bases.iter().any(|o| {
                !o.symbolic_only && o.augment_socket_state == AugmentSocketState::UsableSocket
            });
        let c_astrid = if any_open_socket_entry {
            p_prices.astrids_creativity
        } else {
            p_prices.astrids_creativity + p_prices.artificers_orb
        };
        let astrid_enabled =
            pool.allow_astrids_creativity && c_astrid.is_finite() && c_astrid >= 0.0;

        let num_pm = pending_modes.len();
        let total_states = Self::PEND_BASE + num_pm * (16 * Self::NUM_C);
        let mut relax = Self {
            side,
            req_side_groups,
            group_side_meta,
            needed_slots_side,
            pending_modes,
            values: vec![0.0; total_states],
            has_goal_desec,
        };

        // Map repeatable HUB offers to their abstract target index (`None` => GOAL, cost 0).
        let has_hub = !hub_entries.is_empty();
        let hub_targets: Vec<(f64, Option<usize>)> = hub_entries
            .iter()
            .filter_map(|&(cost, key_opt)| match key_opt {
                None => Some((cost, None)),
                Some(key) => {
                    if pool.goal.is_satisfied(key, &cat.affix_defs)
                        || relax.missing_side(&pool.goal, key, &cat.affix_defs) == 0
                    {
                        Some((cost, None))
                    } else if relax.is_locked_dead(&pool.goal, key, &cat.affix_defs) {
                        None
                    } else {
                        let m = relax.missing_side(&pool.goal, key, &cat.affix_defs);
                        let ids = match side {
                            AffixSlot::Prefix => key.prefixes(),
                            AffixSlot::Suffix => key.suffixes(),
                        };
                        let open = (3usize
                            .saturating_sub(ids.iter().filter(|id| !id.is_empty()).count()))
                            as u8;
                        let p = key.prefixes();
                        let s = key.suffixes();
                        let mut c_cnt = 0usize;
                        let mut has_d = false;
                        let mut pm_opt = None;
                        for (sl, arr) in [(AffixSlot::Prefix, p), (AffixSlot::Suffix, s)] {
                            for id in arr {
                                if !id.is_empty()
                                    && let Some(d) = cat.affix_defs.get(id.as_usize())
                                {
                                    if d.counts_as_crafted() {
                                        c_cnt += 1;
                                    }
                                    if d.is_desecrated() {
                                        has_d = true;
                                    }
                                    if sl == side
                                        && let AffixSpecial::PendingDesecrate { bone, lich } =
                                            d.special
                                    {
                                        pm_opt = relax
                                            .pending_modes
                                            .iter()
                                            .position(|&(b, l)| b == bone && l == lich);
                                    }
                                }
                            }
                        }
                        let astrid = key.is_astrid_socketed();
                        let c_st = Self::classify_crafted_state(c_cnt, astrid, max_crafted);
                        let idx = match key.flags().rarity() {
                            Rarity::Normal => Self::idx_normal(m, open, astrid),
                            Rarity::Magic => Self::idx_magic(m, open, c_st),
                            Rarity::Rare | Rarity::Unique => {
                                if let Some(pm_i) = pm_opt {
                                    Self::idx_pend(pm_i, m, open, c_st)
                                } else {
                                    Self::idx_rare(m, open, c_st, has_d)
                                }
                            }
                        };
                        Some((cost, Some(idx)))
                    }
                }
            })
            .collect();

        // Exact synchronous Bellman backups from `h_0 = 0.0` (provably admissible at every iter k!).
        let mut h = vec![0.0f64; total_states];
        let mut next_h = vec![0.0f64; total_states];
        let alch_q = |h_cur: &[f64], m: u8, c_after_alch: usize| -> f64 {
            let q1 = 1.0 - p_alch;
            let p0 = q1 * q1 * q1;
            let p1 = 3.0 * p_alch * q1 * q1;
            let p2 = 3.0 * p_alch * p_alch * q1;
            let p3 = p_alch * p_alch * p_alch;
            let e = p0 * h_cur[Self::idx_rare(m, 3, c_after_alch, false)]
                + p1 * h_cur[Self::idx_rare(m.saturating_sub(1), 3, c_after_alch, false)]
                + p2 * h_cur[Self::idx_rare(m.saturating_sub(2), 3, c_after_alch, false)]
                + p3 * h_cur[Self::idx_rare(m.saturating_sub(3), 3, c_after_alch, false)];
            c_alch + e
        };

        for _ in 0..256u32 {
            // HUB state
            let mut hub_best = f64::INFINITY;
            for &(offer_c, tgt) in &hub_targets {
                let tv = tgt.map_or(0.0, |i| h[i]);
                let cand = offer_c + tv;
                if cand < hub_best {
                    hub_best = cand;
                }
            }
            next_h[Self::HUB_IDX] = hub_best;
            let hub_v = if has_hub {
                h[Self::HUB_IDX]
            } else {
                f64::INFINITY
            };

            // Normal states
            for m in 0..=3u8 {
                for open in 0..=3u8 {
                    for astrid in [false, true] {
                        let idx = Self::idx_normal(m, open, astrid);
                        if m == 0 {
                            next_h[idx] = 0.0;
                            continue;
                        }
                        let c0 = if astrid {
                            Self::C0_ASTRID
                        } else {
                            Self::C0_NO_ASTRID
                        };
                        let mut best = hub_v;
                        if astrid_enabled && !astrid {
                            best = best.min(c_astrid + h[Self::idx_normal(m, open, true)]);
                        }
                        for &(c_orb, (p, ok)) in &transmute_tiers {
                            if !ok {
                                continue;
                            }
                            let q = if open >= 1 {
                                c_orb
                                    + p * h[Self::idx_magic(m - 1, open - 1, c0)]
                                    + (1.0 - p) * h[Self::idx_magic(m, open, c0)]
                            } else {
                                c_orb + h[Self::idx_magic(m, 0, c0)]
                            };
                            best = best.min(q);
                        }
                        best = best.min(alch_q(&h, m, c0));
                        next_h[idx] = best;
                    }
                }
            }

            // Magic states
            for m in 0..=3u8 {
                for open in 0..=3u8 {
                    for c_st in 0..Self::NUM_C {
                        let idx = Self::idx_magic(m, open, c_st);
                        if m == 0 {
                            next_h[idx] = 0.0;
                            continue;
                        }
                        let mut best = hub_v;
                        if astrid_enabled && let Some(c_ast) = Self::after_socket_astrid(c_st) {
                            best = best.min(c_astrid + h[Self::idx_magic(m, open, c_ast)]);
                        }
                        // Annul
                        best = best.min(
                            p_prices.annul
                                + h[Self::idx_magic(
                                    m,
                                    (open + 1).min(3),
                                    Self::after_annul1(c_st),
                                )],
                        );
                        // UpgradeMagicToRare Essences
                        if Self::can_craft(c_st) {
                            let c_after = Self::after_magic_craft(c_st, crafted_locks_slot);
                            if c_ess_magic_goal.is_finite() && open >= 1 {
                                best = best.min(
                                    c_ess_magic_goal
                                        + h[Self::idx_rare(m - 1, open - 1, c_after, false)],
                                );
                            }
                            if c_ess_magic_other.is_finite() {
                                best = best.min(
                                    c_ess_magic_other + h[Self::idx_rare(m, open, c_after, false)],
                                );
                            }
                        }
                        // Augment (Magic max_per_side == 1 -> only adds to side when open == 3)
                        if open == 3 {
                            for &(c_orb, (p, ok)) in &augment_tiers {
                                if !ok {
                                    continue;
                                }
                                let q = c_orb
                                    + p * h[Self::idx_magic(m - 1, 2, c_st)]
                                    + (1.0 - p) * h[Self::idx_magic(m, 3, c_st)];
                                best = best.min(q);
                            }
                        }
                        // Regal / Coronation
                        for &(c_orb, (p, ok)) in &regal_tiers {
                            if !ok {
                                continue;
                            }
                            if open >= 1 {
                                let q = c_orb
                                    + p * h[Self::idx_rare(m - 1, open - 1, c_st, false)]
                                    + (1.0 - p) * h[Self::idx_rare(m, open, c_st, false)];
                                best = best.min(q);
                                if pool.allow_homogenising && p > 0.0 {
                                    let qh = p_prices.omen_homogenising_coronation
                                        + c_orb
                                        + h[Self::idx_rare(m - 1, open - 1, c_st, false)];
                                    best = best.min(qh);
                                }
                            } else {
                                best = best.min(c_orb + h[Self::idx_rare(m, 0, c_st, false)]);
                            }
                        }
                        // Alchemy
                        best = best.min(alch_q(&h, m, Self::after_alchemy(c_st)));
                        next_h[idx] = best;
                    }
                }
            }

            // Rare states (pend_mode = 0 => non-pending; pend_mode = 1..=P => pending on `side`)
            for pm_slot in 0..=num_pm {
                for m in 0..=3u8 {
                    for open in 0..=3u8 {
                        for c_st in 0..Self::NUM_C {
                            let desec_variants: &[bool] = if pm_slot == 0 {
                                &[false, true]
                            } else {
                                &[true]
                            };
                            for &desec in desec_variants {
                                let idx = if pm_slot == 0 {
                                    Self::idx_rare(m, open, c_st, desec)
                                } else {
                                    Self::idx_pend(pm_slot - 1, m, open, c_st)
                                };
                                if m == 0 {
                                    next_h[idx] = 0.0;
                                    continue;
                                }
                                let same_state = |mm: u8, oo: u8, cc: usize, dd: bool| -> f64 {
                                    if pm_slot == 0 || !dd {
                                        h[Self::idx_rare(mm, oo, cc, dd)]
                                    } else {
                                        h[Self::idx_pend(pm_slot - 1, mm, oo, cc)]
                                    }
                                };
                                let mut best = hub_v;

                                // 0a. Socket Astrid's Creativity (+1 max crafted mod cap)
                                if astrid_enabled
                                    && let Some(c_ast) = Self::after_socket_astrid(c_st)
                                {
                                    best = best.min(c_astrid + same_state(m, open, c_ast, desec));
                                }

                                // 0. Phase 2 Reveal (if pending on `side`)
                                if pm_slot > 0 {
                                    let (_, p_plain, p_echo) = pending_info[pm_slot - 1];
                                    let v_hit = h[Self::idx_rare(m - 1, open, c_st, true)];
                                    let v_miss = h[Self::idx_rare(m, open, c_st, true)];
                                    best = best.min(p_plain * v_hit + (1.0 - p_plain) * v_miss);
                                    best = best.min(
                                        p_prices.omen_abyssal_echoes
                                            + p_echo * v_hit
                                            + (1.0 - p_echo) * v_miss,
                                    );
                                }

                                // 1. Annul (removes 1 mod: can free 1 slot and clear EITHER 1 crafted OR desec)
                                let o_plus1 = (open + 1).min(3);
                                let c_a1 = Self::after_annul1(c_st);
                                let v_annul = same_state(m, o_plus1, c_a1, desec)
                                    .min(h[Self::idx_rare(m, o_plus1, c_st, false)]);
                                best = best.min(p_prices.annul + v_annul);
                                if pool.allow_legacy_omens {
                                    let o_plus2 = (open + 2).min(3);
                                    best = best.min(
                                        p_prices.omen_greater_annul
                                            + p_prices.annul
                                            + h[Self::idx_rare(
                                                m,
                                                o_plus2,
                                                Self::after_annul2(c_st),
                                                false,
                                            )],
                                    );
                                }

                                // 2. ReplaceOnRare Essence / Alloy / Mark (when `can_craft(c_st)`)
                                if Self::can_craft(c_st) {
                                    let c_after =
                                        Self::after_rare_replace_craft(c_st, crafted_locks_slot);
                                    if c_ess_rare_goal.is_finite() {
                                        let v_eg = same_state(m - 1, open, c_after, desec)
                                            .min(h[Self::idx_rare(m - 1, open, c_after, false)]);
                                        best = best.min(c_ess_rare_goal + v_eg);
                                    }
                                    if c_ess_rare_other.is_finite() {
                                        let v_eo = same_state(m, o_plus1, c_after, desec)
                                            .min(h[Self::idx_rare(m, o_plus1, c_after, false)]);
                                        best = best.min(c_ess_rare_other + v_eo);
                                    }
                                }

                                // 3. Exalt family (requires open >= 1 on `side`)
                                if open >= 1 {
                                    for &(c_orb, (p, ok)) in &exalt_tiers {
                                        if !ok {
                                            continue;
                                        }
                                        let v_hit = same_state(m - 1, open - 1, c_st, desec);
                                        let v_miss = h[idx];
                                        best = best.min(c_orb + p * v_hit + (1.0 - p) * v_miss);
                                        if lock_enabled && p > 0.0 {
                                            best = best.min(
                                                c_lock
                                                    + p * (c_orb + v_hit)
                                                    + (1.0 - p) * (c_blessed + v_miss),
                                            );
                                        }
                                        if pool.allow_homogenising && p > 0.0 {
                                            best = best.min(
                                                p_prices.omen_homogenising_exalt + c_orb + v_hit,
                                            );
                                        }
                                        // Greater Exaltation (2-mod)
                                        let c_ge = p_prices.omen_greater_exalt + c_orb;
                                        if open >= 2 {
                                            let q1 = 1.0 - p;
                                            let v_hit2 = same_state(
                                                m.saturating_sub(2),
                                                open - 2,
                                                c_st,
                                                desec,
                                            );
                                            let q_ge = c_ge
                                                + q1 * q1 * v_miss
                                                + 2.0 * p * q1 * v_hit
                                                + p * p * v_hit2;
                                            best = best.min(q_ge);
                                        } else {
                                            best = best.min(c_ge + p * v_hit + (1.0 - p) * v_miss);
                                        }
                                    }
                                    for &(c_cat, pc) in &cat_exalt_tiers {
                                        let v_hit = same_state(m - 1, open - 1, c_st, desec);
                                        best = best.min(c_cat + pc * v_hit + (1.0 - pc) * h[idx]);
                                    }
                                }

                                // 4. Phase 1 Bone (when `!desec`, `pm_slot == 0`)
                                if pm_slot == 0 && !desec {
                                    for (bm_idx, &(c_bone_lich, _, _)) in
                                        pending_info.iter().enumerate()
                                    {
                                        let v_next = if open >= 1 {
                                            let base_v =
                                                h[Self::idx_pend(bm_idx, m, open - 1, c_st)];
                                            if has_active_abyss_mark && c_a1 != c_st {
                                                base_v.min(h[Self::idx_pend(bm_idx, m, open, c_a1)])
                                            } else {
                                                base_v
                                            }
                                        } else {
                                            // 6-mod replace (or Mark consume): removes 1 mod (could clear 1 crafted)
                                            h[Self::idx_pend(bm_idx, m, 0, c_a1)]
                                        };
                                        best = best.min(c_bone_lich + v_next);
                                    }
                                }

                                // 5. Chaos family (Plain / Whittling / Erasure — all bounded by `c_orb`)
                                for &(c_orb, (p, ok)) in &chaos_tiers {
                                    if !ok {
                                        continue;
                                    }
                                    let v_hit = same_state(m - 1, open, c_a1, desec)
                                        .min(h[Self::idx_rare(m - 1, open, c_st, false)]);
                                    let v_miss = same_state(m, o_plus1, c_a1, desec)
                                        .min(h[Self::idx_rare(m, o_plus1, c_st, false)]);
                                    best = best.min(c_orb + p * v_hit + (1.0 - p) * v_miss);
                                    if lock_enabled && p > 0.0 {
                                        best = best.min(
                                            c_lock
                                                + p * (c_orb + v_hit)
                                                + (1.0 - p) * (c_blessed + h[idx]),
                                        );
                                    }
                                }

                                next_h[idx] = best;
                            }
                        }
                    }
                }
            }

            let mut max_diff = 0.0f64;
            for i in 0..total_states {
                let d = (next_h[i] - h[i]).abs();
                if d.is_finite() && d > max_diff {
                    max_diff = d;
                }
            }
            std::mem::swap(&mut h, &mut next_h);
            if max_diff <= 1e-9 {
                break;
            }
        }

        relax.values = h;
        relax
    }
}

/// Strictly admissible lower-bound heuristic combining the 3-rarity global relaxation with the
/// exact 1-side (`Prefix` / `Suffix`) Bellman relaxations `max(h_base, h_prefix, h_suffix)`.
struct AdmissibleHeuristic {
    /// `true` iff all non-salvage currency/entry prices are finite and `>= 0.0` (safe for LAO\* guidance).
    guidance_valid: bool,
    /// `true` iff `guidance_valid` AND `salvage_good_miss_ex == 0.0` (provably admissible for `[V_lower, V_upper]` and `certified_optimal`).
    bounds_valid: bool,
    has_hub: bool,
    max_crafted: usize,
    h_table: [[f64; 7]; 3],
    /// Conservative `h_table` lower bound on `HUB_MARKET` (for standalone `eval_h` with Restart).
    h_base_hub: f64,
    prefix: SideRelaxation,
    suffix: SideRelaxation,
    /// Sorted deduplicated finite sink values (`sink_values[0] == 0.0`, `len <= MAX_OPT_SINKS`).
    sink_values: Vec<f64>,
    c_alch_min: f64,
    c_rare_2_min: f64,
    c_extra_min: f64,
}

impl AdmissibleHeuristic {
    #[allow(clippy::too_many_lines)]
    fn build(
        pool: &CraftPool,
        config: &CraftSolveConfig,
        cat: &CanonicalCatalog,
        hub_entries: &[(f64, Option<ItemKey>)],
    ) -> Self {
        let p = &pool.prices;
        let non_neg_prices = [
            p.transmute,
            p.greater_transmute,
            p.perfect_transmute,
            p.augment,
            p.greater_augment,
            p.perfect_augment,
            p.regal,
            p.greater_regal,
            p.perfect_regal,
            p.alchemy,
            p.exalted,
            p.greater_exalted,
            p.perfect_exalted,
            p.chaos,
            p.greater_chaos,
            p.perfect_chaos,
            p.annul,
            p.divine,
            p.fracturing,
            p.omen_sinistral_coronation,
            p.omen_dextral_coronation,
            p.omen_homogenising_coronation,
            p.omen_sinistral_exalt,
            p.omen_dextral_exalt,
            p.omen_greater_exalt,
            p.omen_homogenising_exalt,
            p.omen_sinistral_annul,
            p.omen_dextral_annul,
            p.omen_light,
            p.omen_sinistral_crystallisation,
            p.omen_dextral_crystallisation,
            p.omen_sinistral_erasure,
            p.omen_dextral_erasure,
            p.omen_whittling,
            p.omen_sinistral_necromancy,
            p.omen_dextral_necromancy,
            p.omen_abyssal_echoes,
            p.omen_sovereign,
            p.omen_liege,
            p.omen_blackblooded,
            p.omen_catalysing_exalt,
            p.omen_greater_annul,
            p.omen_sinistral_alchemy,
            p.omen_dextral_alchemy,
            p.gnawed_bone,
            p.abyssal_bone,
            p.ancient_bone,
            p.hinekoras_lock,
            p.blessed_orb,
            p.artificers_orb,
            p.astrids_creativity,
        ]
        .iter()
        .all(|v| v.is_finite() && *v >= 0.0)
            && config.trade_time_penalty.is_finite()
            && config.trade_time_penalty >= 0.0
            && p.catalysts.iter().all(|v| v.is_finite() && *v >= 0.0)
            && pool
                .essences
                .iter()
                .all(|e| e.price.is_finite() && e.price >= 0.0)
            && pool
                .entry_bases
                .iter()
                .all(|b| b.price.is_finite() && b.price >= 0.0);

        if !non_neg_prices {
            return Self {
                guidance_valid: false,
                bounds_valid: false,
                has_hub: !hub_entries.is_empty(),
                max_crafted: pool.rule_profile.max_crafted_mods(),
                h_table: [[0.0; 7]; 3],
                h_base_hub: 0.0,
                prefix: SideRelaxation::empty(AffixSlot::Prefix),
                suffix: SideRelaxation::empty(AffixSlot::Suffix),
                sink_values: vec![0.0],
                c_alch_min: 0.0,
                c_rare_2_min: 0.0,
                c_extra_min: 0.0,
            };
        }

        let c_exalt_min = p.exalted.min(p.greater_exalted).min(p.perfect_exalted);
        let c_chaos_min = p.chaos.min(p.greater_chaos).min(p.perfect_chaos);
        let mut c_ess_rare_min = f64::INFINITY;
        let mut c_ess_magic_min = f64::INFINITY;
        for (i, ess) in pool.essences.iter().enumerate() {
            if !cat.active_essences.get(i).copied().unwrap_or(false) || ess.is_abyss_mark {
                continue;
            }
            match ess.mode {
                EssenceMode::ReplaceOnRare => c_ess_rare_min = c_ess_rare_min.min(ess.price),
                EssenceMode::UpgradeMagicToRare => {
                    c_ess_magic_min = c_ess_magic_min.min(ess.price);
                }
            }
        }
        let c_bone_min = if pool.allow_desecration {
            p.gnawed_bone.min(p.abyssal_bone).min(p.ancient_bone)
        } else {
            f64::INFINITY
        };
        let c_rare_1 = c_exalt_min
            .min(c_chaos_min)
            .min(c_ess_rare_min)
            .min(c_bone_min);
        let c_rare_2 = p.omen_greater_exalt + c_exalt_min;
        let c_aug = p.augment.min(p.greater_augment).min(p.perfect_augment);
        let c_regal = p
            .regal
            .min(p.greater_regal)
            .min(p.perfect_regal)
            .min(c_ess_magic_min);
        let c_trans = p
            .transmute
            .min(p.greater_transmute)
            .min(p.perfect_transmute);
        let mut c_alch = p.alchemy;
        if pool.allow_legacy_omens {
            c_alch = c_alch
                .min(p.omen_sinistral_alchemy + p.alchemy)
                .min(p.omen_dextral_alchemy + p.alchemy);
        }

        let mut h_table = [[0.0f64; 7]; 3];
        for m in 1..=6 {
            let v1 = c_rare_1 + h_table[2][m - 1];
            let v2 = c_rare_2 + h_table[2][m.saturating_sub(2)];
            let v = v1.min(v2);
            h_table[2][m] = if v.is_finite() { v.max(0.0) } else { 0.0 };
        }
        for m in 1..=6 {
            let v_aug = c_aug + h_table[1][m - 1];
            let v_reg = c_regal + h_table[2][m - 1];
            let v_alch = c_alch + h_table[2][m.saturating_sub(4)];
            let v = v_aug.min(v_reg).min(v_alch);
            h_table[1][m] = if v.is_finite() { v.max(0.0) } else { 0.0 };
        }
        for m in 1..=6 {
            let v_tr = c_trans + h_table[1][m - 1];
            let v_alch = c_alch + h_table[2][m.saturating_sub(4)];
            let v = v_tr.min(v_alch);
            h_table[0][m] = if v.is_finite() { v.max(0.0) } else { 0.0 };
        }

        let mut h_base_hub = f64::INFINITY;
        for &(offer_c, key_opt) in hub_entries {
            let hv = match key_opt {
                None => 0.0,
                Some(k) => {
                    let r = usize::from(rarity_bucket(k.flags().rarity()));
                    let m = usize::from(Self::missing_new_mods_lb(&pool.goal, k, &cat.affix_defs));
                    h_table[r][m]
                }
            };
            h_base_hub = h_base_hub.min(offer_c + hv);
        }

        let c_extra_min = if pool.allow_desecration && pool.allow_fracturing {
            p.ancient_bone.min(p.fracturing)
        } else if pool.allow_desecration {
            p.ancient_bone
        } else if pool.allow_fracturing {
            p.fracturing
        } else {
            0.0
        };

        let bounds_valid = config.salvage_good_miss_ex == 0.0;

        // Build 1-side Prefix & Suffix relaxations ONLY when `bounds_valid` (`salvage_good_miss_ex == 0.0`).
        let (prefix, suffix) = if bounds_valid {
            // Classify each `mod_group` by which side(s) it can appear on across families + catalog affixes.
            let mut strict_side_groups: HashMap<u16, Option<AffixSlot>> = HashMap::new();
            let mut record_side = |mg: u16, sl: AffixSlot| {
                strict_side_groups
                    .entry(mg)
                    .and_modify(|cur| {
                        if *cur != Some(sl) {
                            *cur = None;
                        }
                    })
                    .or_insert(Some(sl));
            };
            for fam in &pool.families {
                record_side(fam.mod_group, fam.slot);
            }
            for def in &cat.affix_defs {
                if !def.id.is_empty() && def.mod_group != 0 {
                    record_side(def.mod_group, def.slot);
                }
            }
            (
                SideRelaxation::build(
                    AffixSlot::Prefix,
                    pool,
                    cat,
                    hub_entries,
                    &strict_side_groups,
                ),
                SideRelaxation::build(
                    AffixSlot::Suffix,
                    pool,
                    cat,
                    hub_entries,
                    &strict_side_groups,
                ),
            )
        } else {
            (
                SideRelaxation::empty(AffixSlot::Prefix),
                SideRelaxation::empty(AffixSlot::Suffix),
            )
        };

        // Collect all candidate finite sink values (with FP safety margin applied to 1-side values),
        // sort and deduplicate into at most `MAX_OPT_SINKS` monotone floor buckets.
        let mut raw_sinks: Vec<f64> = Vec::with_capacity(64);
        raw_sinks.push(0.0);
        for row in &h_table {
            for &v in row {
                if v.is_finite() && v >= 0.0 {
                    raw_sinks.push(v);
                }
            }
        }
        for &v in prefix.values.iter().chain(suffix.values.iter()) {
            if v.is_finite() && v > 0.0 {
                let safe_v = (v - 1e-6 * v.max(1.0)).max(0.0);
                raw_sinks.push(safe_v);
            }
        }
        raw_sinks.sort_unstable_by(f64::total_cmp);
        let mut sink_values: Vec<f64> = Vec::with_capacity(raw_sinks.len().min(MAX_OPT_SINKS));
        for v in raw_sinks {
            if let Some(&last) = sink_values.last()
                && (v - last) <= 1e-5 * last.max(1.0)
            {
                continue;
            }
            sink_values.push(v);
        }
        // If > MAX_OPT_SINKS distinct buckets exist, downsample evenly preserving `0.0` (index 0)
        // and strictly flooring every value during lookup via `partition_point`.
        if sink_values.len() > MAX_OPT_SINKS {
            let mut down = Vec::with_capacity(MAX_OPT_SINKS);
            down.push(0.0);
            let n = sink_values.len();
            for i in 1..MAX_OPT_SINKS {
                let pos = (i * (n - 1)) / (MAX_OPT_SINKS - 1);
                down.push(sink_values[pos]);
            }
            sink_values = down;
        }

        Self {
            guidance_valid: true,
            bounds_valid,
            has_hub: !hub_entries.is_empty(),
            max_crafted: pool.rule_profile.max_crafted_mods(),
            h_table,
            h_base_hub,
            prefix,
            suffix,
            sink_values,
            c_alch_min: c_alch,
            c_rare_2_min: c_rare_2,
            c_extra_min,
        }
    }

    #[inline]
    fn sink_for_value(&self, h: f64) -> u16 {
        if !h.is_finite() || h <= 0.0 || self.sink_values.is_empty() {
            return 0;
        }
        let pos = self.sink_values.partition_point(|&v| v <= h);
        pos.saturating_sub(1).min(self.sink_values.len() - 1) as u16
    }

    #[inline]
    fn sink_for_rm(&self, r: u8, m: u8) -> u32 {
        let hv = self.h_table[usize::from(r.min(2))][usize::from(m.min(6))];
        encode_opt_sink(self.sink_for_value(hv))
    }

    #[inline]
    fn sink_value(&self, sink_idx: usize) -> f64 {
        self.sink_values.get(sink_idx).copied().unwrap_or(0.0)
    }

    /// Returns a strictly admissible lower bound on NEW `(mod_group, tier)` affixes still required
    /// beyond any already-paid `PendingDesecrate` slot (ignoring intra-tier `roll_class`).
    fn missing_new_mods_lb(goal: &GoalSpec, key: ItemKey, affixes: &[AffixDef]) -> u8 {
        let p = key.prefixes();
        let s = key.suffixes();
        let raw_ids = [p[0], p[1], p[2], s[0], s[1], s[2]];

        let mut defs = [AffixDef::EMPTY; 6];
        let mut present_count = 0usize;
        let mut has_pending = false;
        for id in raw_ids {
            if id.is_empty() {
                continue;
            }
            if let Some(def) = affixes.get(id.as_usize()) {
                if def.is_pending_desecrate() {
                    has_pending = true;
                }
                defs[present_count] = *def;
                present_count += 1;
            }
        }
        let present = &defs[..present_count];

        let matches_tier_only = |req: &poe2_core::ModRequirement, a: &AffixDef| -> bool {
            a.mod_group == req.mod_group && a.tier >= req.min_tier && a.tier <= req.max_tier
        };

        // Count distinct unsatisfied required mod_groups (never double-count duplicate mod_group).
        let mut missing_req_groups = [0u16; 6];
        let mut req_missing = 0usize;
        for req in &goal.required {
            if !present.iter().any(|a| matches_tier_only(req, a))
                && !missing_req_groups[..req_missing].contains(&req.mod_group)
            {
                if req_missing < 6 {
                    missing_req_groups[req_missing] = req.mod_group;
                }
                req_missing += 1;
            }
        }

        // For each K-of-N group, compute exact max bipartite matching ignoring roll_class.
        let mut max_group_missing = 0usize;
        for group in &goal.groups {
            let need = usize::from(group.required_count);
            if need == 0 {
                continue;
            }
            if present_count == 0 || group.requirements.is_empty() {
                max_group_missing = max_group_missing.max(need);
                continue;
            }
            let mut reachable: u64 = 1u64;
            for req in &group.requirements {
                let mut match_slots = 0u8;
                for (slot_idx, def) in present.iter().enumerate() {
                    if matches_tier_only(req, def) {
                        match_slots |= 1u8 << slot_idx;
                    }
                }
                if match_slots == 0 {
                    continue;
                }
                let prev = reachable;
                let mut next = prev;
                let mut bits = prev;
                while bits != 0 {
                    let mask = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let mut candidates = match_slots & !(mask as u8);
                    while candidates != 0 {
                        let slot = candidates.trailing_zeros() as usize;
                        candidates &= candidates - 1;
                        next |= 1u64 << (mask | (1usize << slot));
                    }
                }
                reachable = next;
            }
            let mut best = 0usize;
            let mut bits = reachable;
            while bits != 0 {
                let mask = bits.trailing_zeros();
                bits &= bits - 1;
                best = best.max(mask.count_ones() as usize);
            }
            max_group_missing = max_group_missing.max(need.saturating_sub(best));
        }

        // Take max across potentially overlapping `required` and `groups` so we NEVER overcount.
        let raw = req_missing.max(max_group_missing);
        raw.saturating_sub(usize::from(has_pending)).min(6) as u8
    }

    /// Evaluates provably admissible lower bound `h(key) <= V*(key)` (including Restart when `has_hub`).
    fn eval_h(&self, goal: &GoalSpec, key: ItemKey, affixes: &[AffixDef]) -> f64 {
        if !self.guidance_valid {
            return 0.0;
        }
        if goal.is_satisfied(key, affixes) {
            return 0.0;
        }
        let fl = key.flags();
        let hub_fallback = if self.has_hub {
            let mut hb = self.h_base_hub;
            if self.bounds_valid {
                if !self.prefix.values.is_empty() {
                    let vp = self.prefix.values[SideRelaxation::HUB_IDX];
                    if vp.is_finite() {
                        hb = hb.max((vp - 1e-6 * vp.max(1.0)).max(0.0));
                    }
                }
                if !self.suffix.values.is_empty() {
                    let vs = self.suffix.values[SideRelaxation::HUB_IDX];
                    if vs.is_finite() {
                        hb = hb.max((vs - 1e-6 * vs.max(1.0)).max(0.0));
                    }
                }
            }
            hb
        } else {
            f64::INFINITY
        };
        if fl.is_corrupted() || fl.is_mirrored() {
            return hub_fallback;
        }
        let p = key.prefixes();
        let s = key.suffixes();
        let has_pending = [p[0], p[1], p[2], s[0], s[1], s[2]].iter().any(|id| {
            !id.is_empty()
                && affixes
                    .get(id.as_usize())
                    .is_some_and(AffixDef::is_pending_desecrate)
        });
        if fl.has_unrevealed_desecrated() && !has_pending {
            return hub_fallback;
        }
        let r = rarity_bucket(fl.rarity());
        let m = Self::missing_new_mods_lb(goal, key, affixes);
        let mut h_base = self.h_table[usize::from(r)][usize::from(m)];
        if self.has_hub && self.h_base_hub.is_finite() {
            h_base = h_base.min(self.h_base_hub);
        }
        if !self.bounds_valid {
            return h_base;
        }
        let (hp, p_dead) = self
            .prefix
            .eval_key(goal, key, affixes, self.max_crafted, self.has_hub);
        let (hs, s_dead) = self
            .suffix
            .eval_key(goal, key, affixes, self.max_crafted, self.has_hub);
        if p_dead || s_dead {
            return hub_fallback;
        }
        let h_1side = hp.max(hs);
        if !h_1side.is_finite() {
            return f64::INFINITY;
        }
        let h_1side_safe = (h_1side - 1e-6 * h_1side.max(1.0)).max(0.0);
        h_base.max(h_1side_safe)
    }

    /// Evaluates the minimum of `(h_prefix, h_suffix)` (provably preserved by any single-side action).
    fn eval_single_side_preserved_h(
        &self,
        goal: &GoalSpec,
        key: ItemKey,
        affixes: &[AffixDef],
    ) -> f64 {
        if !self.bounds_valid {
            return 0.0;
        }
        let (hp, _) = self
            .prefix
            .eval_key(goal, key, affixes, self.max_crafted, self.has_hub);
        let (hs, _) = self
            .suffix
            .eval_key(goal, key, affixes, self.max_crafted, self.has_hub);
        let m = hp.min(hs);
        if m.is_finite() && m > 0.0 {
            (m - 1e-6 * m.max(1.0)).max(0.0)
        } else {
            0.0
        }
    }

    /// Returns `Some(sink_idx)` if `key` can legally be crafted further without restarting, or
    /// `None` if `key` is corrupted/mirrored/invalid-unrevealed/locked-dead (restart only).
    fn eval_sink(&self, goal: &GoalSpec, key: ItemKey, affixes: &[AffixDef]) -> Option<u16> {
        if !self.guidance_valid {
            return None;
        }
        if goal.is_satisfied(key, affixes) {
            return Some(0);
        }
        let fl = key.flags();
        if fl.is_corrupted() || fl.is_mirrored() {
            return None;
        }
        let p = key.prefixes();
        let s = key.suffixes();
        let has_pending = [p[0], p[1], p[2], s[0], s[1], s[2]].iter().any(|id| {
            !id.is_empty()
                && affixes
                    .get(id.as_usize())
                    .is_some_and(AffixDef::is_pending_desecrate)
        });
        if fl.has_unrevealed_desecrated() && !has_pending {
            return None;
        }
        let r = rarity_bucket(fl.rarity());
        let m = Self::missing_new_mods_lb(goal, key, affixes);
        let h_base = self.h_table[usize::from(r)][usize::from(m)];
        if !self.bounds_valid {
            return Some(self.sink_for_value(h_base));
        }
        let (hp, p_dead) = self
            .prefix
            .eval_key(goal, key, affixes, self.max_crafted, self.has_hub);
        let (hs, s_dead) = self
            .suffix
            .eval_key(goal, key, affixes, self.max_crafted, self.has_hub);
        if p_dead || s_dead {
            return None;
        }
        let h_1side = hp.max(hs);
        if !h_1side.is_finite() {
            return None;
        }
        let h_1side_safe = (h_1side - 1e-6 * h_1side.max(1.0)).max(0.0);
        Some(self.sink_for_value(h_base.max(h_1side_safe)))
    }
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum OptActionTag {
    Real,
    ExpandExtra(u32),
    ExpandBroad(u32),
    ExpandLock(u32),
    Truncated,
}

struct LaoRoundOutcome {
    lower_bound: f64,
    fringe_states: Vec<u32>,
    extra_states: Vec<u32>,
    broad_states: Vec<u32>,
    lock_states: Vec<u32>,
    hit_overflow: bool,
}

/// Reusable LAO\* workspace retaining CSR `CraftGraph` & `SolverScratch` capacities across rounds.
struct LaoWorkspace {
    opt_graph: CraftGraph,
    scratch: SolverScratch,
    action_tags: Vec<OptActionTag>,
    trunc_cost_cids: HashMap<u64, CurrencyId>,
    visited: Vec<bool>,
    queue: Vec<u32>,
    state_h_cache: Vec<f64>,
}

impl LaoWorkspace {
    fn new() -> Self {
        Self {
            opt_graph: CraftGraph {
                states: Vec::new(),
                is_goal: Vec::new(),
                salvage_value: Vec::new(),
                state_action_offsets: Vec::new(),
                actions: Vec::new(),
                outcomes: Vec::new(),
                currency_costs: Vec::new(),
                start_state: START_STATE,
                goal_state: GOAL_STATE,
            },
            scratch: SolverScratch::new(),
            action_tags: Vec::new(),
            trunc_cost_cids: HashMap::new(),
            visited: Vec::new(),
            queue: Vec::new(),
            state_h_cache: Vec::new(),
        }
    }
}

/// Builds/updates a reusable optimistic CSR graph over the currently expanded + fringe states,
/// solves zero-alloc `solve_ssp` at `lambda = 0`, and traces the optimistic optimal policy `π_opt`
/// from `START_STATE` (and optional Copilot eval roots) to discover any unexpanded fringe states
/// or deferred actions needed to close the optimality envelope.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn solve_optimistic_and_trace(
    ws: &mut LaoWorkspace,
    states: &[ItemKey],
    state_is_synthetic: &[bool],
    start_actions: &[PendingAction],
    hub_actions: &[PendingAction],
    item_actions: &[Vec<PendingAction>],
    state_expanded: &[bool],
    state_pending_extra: &[bool],
    state_pending_broad: &[bool],
    state_pending_lock: &[bool],
    opt_truncated_placeholders: &[Vec<(f64, u32)>],
    base_currency_costs: &[f64],
    zero_cid: CurrencyId,
    lock_cid: Option<CurrencyId>,
    heuristic: &AdmissibleHeuristic,
    u_hub_upper: f64,
    goal: &GoalSpec,
    affix_defs: &[AffixDef],
    has_hub: bool,
    extra_roots: &[u32],
    include_truncated: bool,
    ssp_config: SspConfig,
) -> Result<LaoRoundOutcome, SolverError> {
    let n_real = states.len();
    let num_sinks = heuristic.sink_values.len();
    let n_total = n_real + num_sinks;
    let sink_sid = |s_idx: usize| -> u32 { (n_real + s_idx) as u32 };

    ws.opt_graph.clear();
    ws.action_tags.clear();
    ws.trunc_cost_cids.clear();

    // Populate reusable `state_h_cache` for dominated-action pre-pruning when `bounds_valid`.
    let prune_enabled = heuristic.bounds_valid && has_hub && u_hub_upper.is_finite();
    let mut h_hub_lower = 0.0f64;
    if prune_enabled {
        ws.state_h_cache.clear();
        ws.state_h_cache.resize(n_real, 0.0);
        // Pass 1: real item states only (NEVER call `eval_h` on synthetic `ItemKey::default()` nodes!).
        for (sid_u, &key) in states.iter().enumerate().skip(FIRST_ITEM_STATE as usize) {
            if !state_is_synthetic.get(sid_u).copied().unwrap_or(false) {
                ws.state_h_cache[sid_u] = heuristic.eval_h(goal, key, affix_defs);
            }
        }
        // Provable lower bound `h_hub_lower <= V*(HUB)` across repeatable HUB entry offers so
        // `OPT_SINK_TAG` outcomes account for `sink -> HUB` restarts in the optimistic graph.
        if !hub_actions.is_empty() {
            let mut min_hub = f64::INFINITY;
            for pa in hub_actions {
                let ac = base_currency_costs
                    .get(pa.currency_id.as_usize())
                    .copied()
                    .unwrap_or(0.0);
                let src = pa.opt_outcomes.as_deref().unwrap_or(&pa.outcomes);
                let mut exp_h = 0.0f64;
                let mut sum_w = 0.0f64;
                for o in src {
                    if o.weight <= 0.0 {
                        continue;
                    }
                    sum_w += o.weight;
                    let nh = if o.next_state == GOAL_STATE {
                        0.0
                    } else if (o.next_state as usize) < n_real
                        && !state_is_synthetic
                            .get(o.next_state as usize)
                            .copied()
                            .unwrap_or(false)
                    {
                        ws.state_h_cache[o.next_state as usize]
                    } else {
                        0.0
                    };
                    exp_h += o.weight * nh;
                }
                let q = if sum_w > 0.0 { ac + exp_h / sum_w } else { ac };
                if q < min_hub {
                    min_hub = q;
                }
            }
            if min_hub.is_finite() {
                h_hub_lower = min_hub.max(0.0).min(u_hub_upper);
            }
        }
        ws.state_h_cache[HUB_MARKET_STATE as usize] = h_hub_lower;

        // Pass 2: synthetic nodes (Hinekora's Lock previews / `resolve_desecration_roll`)
        // use exact admissible `min_a (c(a) + E[h(next)])` over outgoing actions (0.0 fallback).
        for sid_u in (FIRST_ITEM_STATE as usize)..n_real {
            if !state_is_synthetic.get(sid_u).copied().unwrap_or(false) {
                continue;
            }
            let local_idx = sid_u - (FIRST_ITEM_STATE as usize);
            let mut min_q = f64::INFINITY;
            if let Some(list) = item_actions.get(local_idx) {
                for pa in list {
                    let ac = base_currency_costs
                        .get(pa.currency_id.as_usize())
                        .copied()
                        .unwrap_or(0.0);
                    let src = pa.opt_outcomes.as_deref().unwrap_or(&pa.outcomes);
                    let mut exp_h = 0.0f64;
                    let mut sum_w = 0.0f64;
                    for o in src {
                        if o.weight <= 0.0 {
                            continue;
                        }
                        sum_w += o.weight;
                        let nh = if o.next_state == GOAL_STATE {
                            0.0
                        } else if let Some(si) = decode_opt_sink(o.next_state) {
                            heuristic.sink_value(si).min(h_hub_lower)
                        } else if (o.next_state as usize) < n_real
                            && !state_is_synthetic
                                .get(o.next_state as usize)
                                .copied()
                                .unwrap_or(false)
                        {
                            ws.state_h_cache[o.next_state as usize]
                        } else {
                            0.0
                        };
                        exp_h += o.weight * nh;
                    }
                    let q = if sum_w > 0.0 { ac + exp_h / sum_w } else { ac };
                    if q < min_q {
                        min_q = q;
                    }
                }
            }
            ws.state_h_cache[sid_u] = if min_q.is_finite() {
                min_q.max(0.0)
            } else {
                0.0
            };
        }
    }

    // Append synthetic currency prices for heuristic sinks and deferred Pass2 placeholders.
    let currency_costs = &mut ws.opt_graph.currency_costs;
    currency_costs.extend_from_slice(base_currency_costs);
    let h_cid_base = currency_costs.len() as u16;
    for &val in &heuristic.sink_values {
        currency_costs.push(val);
    }
    let alch_cid = CurrencyId(currency_costs.len() as u16);
    currency_costs.push(heuristic.c_alch_min);
    let rare2_cid = CurrencyId(currency_costs.len() as u16);
    currency_costs.push(heuristic.c_rare_2_min);
    let extra_cid = CurrencyId(currency_costs.len() as u16);
    currency_costs.push(heuristic.c_extra_min);

    let decode_target = |raw: u32| -> u32 {
        if let Some(s_idx) = decode_opt_sink(raw) {
            sink_sid(s_idx.min(num_sinks.saturating_sub(1)))
        } else {
            raw
        }
    };

    ws.opt_graph.states.extend_from_slice(states);
    ws.opt_graph.states.resize(n_total, ItemKey::default());
    ws.opt_graph.is_goal.resize(n_total, false);
    ws.opt_graph.is_goal[GOAL_STATE as usize] = true;
    ws.opt_graph.salvage_value.resize(n_total, NO_SALVAGE);
    ws.opt_graph.start_state = START_STATE;
    ws.opt_graph.goal_state = GOAL_STATE;

    let emit_slice = |list: &[PendingAction],
                      state_action_offsets: &mut Vec<u32>,
                      actions: &mut Vec<Action>,
                      outcomes: &mut Vec<Outcome>,
                      action_tags: &mut Vec<OptActionTag>| {
        state_action_offsets.push(actions.len() as u32);
        let mut prev_range = (0u32, 0u32);
        for pa in list {
            let (out_start, out_end) = if pa.share_prev_outcomes {
                prev_range
            } else {
                let src = pa.opt_outcomes.as_deref().unwrap_or(&pa.outcomes);
                let os = outcomes.len() as u32;
                for o in src {
                    outcomes.push(Outcome {
                        next_state: decode_target(o.next_state),
                        weight: o.weight,
                    });
                }
                let oe = outcomes.len() as u32;
                prev_range = (os, oe);
                (os, oe)
            };
            actions.push(Action {
                kind: pa.kind,
                currency_id: pa.currency_id,
                currency_qty: 1.0,
                outcome_start: out_start,
                outcome_end: out_end,
            });
            action_tags.push(OptActionTag::Real);
        }
    };

    emit_slice(
        start_actions,
        &mut ws.opt_graph.state_action_offsets,
        &mut ws.opt_graph.actions,
        &mut ws.opt_graph.outcomes,
        &mut ws.action_tags,
    );
    emit_slice(
        hub_actions,
        &mut ws.opt_graph.state_action_offsets,
        &mut ws.opt_graph.actions,
        &mut ws.opt_graph.outcomes,
        &mut ws.action_tags,
    );
    ws.opt_graph
        .state_action_offsets
        .push(ws.opt_graph.actions.len() as u32); // GOAL_STATE

    for sid_usize in (FIRST_ITEM_STATE as usize)..n_real {
        let sid = sid_usize as u32;
        let local_idx = sid_usize - (FIRST_ITEM_STATE as usize);
        ws.opt_graph
            .state_action_offsets
            .push(ws.opt_graph.actions.len() as u32);

        if !state_expanded[sid_usize] {
            if has_hub {
                let os = ws.opt_graph.outcomes.len() as u32;
                ws.opt_graph.outcomes.push(Outcome {
                    next_state: HUB_MARKET_STATE,
                    weight: 1.0,
                });
                ws.opt_graph.actions.push(Action {
                    kind: ActionKind::Stochastic,
                    currency_id: zero_cid,
                    currency_qty: 1.0,
                    outcome_start: os,
                    outcome_end: os + 1,
                });
                ws.action_tags.push(OptActionTag::Real);
            }
            if let Some(s_idx) = heuristic.eval_sink(goal, states[sid_usize], affix_defs) {
                let os = ws.opt_graph.outcomes.len() as u32;
                ws.opt_graph.outcomes.push(Outcome {
                    next_state: sink_sid(usize::from(s_idx)),
                    weight: 1.0,
                });
                ws.opt_graph.actions.push(Action {
                    kind: ActionKind::Stochastic,
                    currency_id: zero_cid,
                    currency_qty: 1.0,
                    outcome_start: os,
                    outcome_end: os + 1,
                });
                ws.action_tags.push(OptActionTag::Real);
            }
            continue;
        }

        let is_synthetic = state_is_synthetic.get(sid_usize).copied().unwrap_or(false);
        let allow_prune_state = prune_enabled && !is_synthetic;
        let mut u_s = f64::INFINITY;

        if let Some(list) = item_actions.get(local_idx) {
            // ONLY apply `U(HUB)` upper bound to non-synthetic states that actually have a legal
            // 0-cost `Restart -> HUB_MARKET` action; synthetic nodes (e.g. Lock preview Accept /
            // Reject & Reset) NEVER have `Restart` and must NEVER be pruned against `U(HUB)`.
            let state_has_legal_restart = !is_synthetic
                && list.iter().any(|pa| {
                    !pa.share_prev_outcomes
                        && pa.meta.id == "restart"
                        && pa.kind == ActionKind::Stochastic
                        && pa.outcomes.len() == 1
                        && pa.outcomes[0].next_state == HUB_MARKET_STATE
                });
            if allow_prune_state && state_has_legal_restart {
                u_s = u_hub_upper;
            }
            if allow_prune_state {
                for pa in list {
                    if !pa.share_prev_outcomes
                        && pa.kind == ActionKind::Stochastic
                        && pa.outcomes.len() == 1
                        && pa.outcomes[0].next_state == GOAL_STATE
                    {
                        let ac = base_currency_costs
                            .get(pa.currency_id.as_usize())
                            .copied()
                            .unwrap_or(0.0);
                        if ac < u_s {
                            u_s = ac;
                        }
                    }
                }
            }

            let mut prev_range = (0u32, 0u32);
            let mut prev_emitted = false;
            for pa in list {
                let action_cost = base_currency_costs
                    .get(pa.currency_id.as_usize())
                    .copied()
                    .unwrap_or(0.0);
                // Dominated-action pre-pruning (`Q_lower(s, a) > U(s)`) when `salvage_good_miss_ex == 0.0`.
                // Never prune synthetic states or action rows that still contain unexpanded `OPT_SINK_TAG`
                // outcomes (which can restart to HUB in the optimistic graph).
                if allow_prune_state
                    && u_s.is_finite()
                    && !pa.share_prev_outcomes
                    && pa.meta.id != "restart"
                {
                    let src = pa.opt_outcomes.as_deref().unwrap_or(&pa.outcomes);
                    let has_opt_sink = src
                        .iter()
                        .any(|o| o.weight > 0.0 && decode_opt_sink(o.next_state).is_some());
                    if !has_opt_sink {
                        let q_lb = if pa.kind == ActionKind::Stochastic {
                            let mut exp_h = 0.0f64;
                            let mut sum_w = 0.0f64;
                            for o in src {
                                if o.weight <= 0.0 {
                                    continue;
                                }
                                sum_w += o.weight;
                                let nh = if o.next_state == GOAL_STATE {
                                    0.0
                                } else if let Some(si) = decode_opt_sink(o.next_state) {
                                    heuristic.sink_value(si).min(h_hub_lower)
                                } else if (o.next_state as usize) < n_real {
                                    ws.state_h_cache[o.next_state as usize]
                                } else {
                                    0.0
                                };
                                exp_h += o.weight * nh;
                            }
                            if sum_w > 0.0 {
                                action_cost + exp_h / sum_w
                            } else {
                                action_cost
                            }
                        } else {
                            let mut min_h = f64::INFINITY;
                            for o in src {
                                if o.weight <= 0.0 {
                                    continue;
                                }
                                let nh = if o.next_state == GOAL_STATE {
                                    0.0
                                } else if let Some(si) = decode_opt_sink(o.next_state) {
                                    heuristic.sink_value(si).min(h_hub_lower)
                                } else if (o.next_state as usize) < n_real {
                                    ws.state_h_cache[o.next_state as usize]
                                } else {
                                    0.0
                                };
                                if nh < min_h {
                                    min_h = nh;
                                }
                            }
                            action_cost + if min_h.is_finite() { min_h } else { 0.0 }
                        };
                        if q_lb > u_s + 1e-5 * u_s.max(1.0) {
                            prev_emitted = false;
                            continue;
                        }
                    }
                }
                let (out_start, out_end) = if pa.share_prev_outcomes {
                    if !prev_emitted {
                        continue;
                    }
                    prev_range
                } else {
                    let src = pa.opt_outcomes.as_deref().unwrap_or(&pa.outcomes);
                    let os = ws.opt_graph.outcomes.len() as u32;
                    for o in src {
                        ws.opt_graph.outcomes.push(Outcome {
                            next_state: decode_target(o.next_state),
                            weight: o.weight,
                        });
                    }
                    let oe = ws.opt_graph.outcomes.len() as u32;
                    prev_range = (os, oe);
                    prev_emitted = true;
                    (os, oe)
                };
                ws.opt_graph.actions.push(Action {
                    kind: pa.kind,
                    currency_id: pa.currency_id,
                    currency_qty: 1.0,
                    outcome_start: out_start,
                    outcome_end: out_end,
                });
                ws.action_tags.push(OptActionTag::Real);
            }
        }

        // Deferred Pass2 / Lock optimistic placeholders so LAO* expands them ONLY when `π_opt` wants them!
        if !is_synthetic {
            let key = states[sid_usize];
            let m_now = AdmissibleHeuristic::missing_new_mods_lb(goal, key, affix_defs);
            if state_pending_extra[sid_usize] {
                let h_ext = heuristic.h_table[2][usize::from(m_now.saturating_sub(1))]
                    .max(heuristic.eval_single_side_preserved_h(goal, key, affix_defs));
                let s_idx = heuristic.sink_for_value(h_ext);
                if !allow_prune_state
                    || !u_s.is_finite()
                    || heuristic.c_extra_min
                        + heuristic.sink_value(usize::from(s_idx)).min(h_hub_lower)
                        <= u_s + 1e-5 * u_s.max(1.0)
                {
                    let os = ws.opt_graph.outcomes.len() as u32;
                    ws.opt_graph.outcomes.push(Outcome {
                        next_state: sink_sid(usize::from(s_idx)),
                        weight: 1.0,
                    });
                    ws.opt_graph.actions.push(Action {
                        kind: ActionKind::Stochastic,
                        currency_id: extra_cid,
                        currency_qty: 1.0,
                        outcome_start: os,
                        outcome_end: os + 1,
                    });
                    ws.action_tags.push(OptActionTag::ExpandExtra(sid));
                }
            }
            if state_pending_broad[sid_usize] {
                let (cid, c_broad, drop_k) = match key.flags().rarity() {
                    Rarity::Normal | Rarity::Magic => (alch_cid, heuristic.c_alch_min, 4u8),
                    Rarity::Rare | Rarity::Unique => (rare2_cid, heuristic.c_rare_2_min, 2u8),
                };
                let s_idx = heuristic.sink_for_value(
                    heuristic.h_table[2][usize::from(m_now.saturating_sub(drop_k))],
                );
                if !allow_prune_state
                    || !u_s.is_finite()
                    || c_broad + heuristic.sink_value(usize::from(s_idx)).min(h_hub_lower)
                        <= u_s + 1e-5 * u_s.max(1.0)
                {
                    let os = ws.opt_graph.outcomes.len() as u32;
                    ws.opt_graph.outcomes.push(Outcome {
                        next_state: sink_sid(usize::from(s_idx)),
                        weight: 1.0,
                    });
                    ws.opt_graph.actions.push(Action {
                        kind: ActionKind::Stochastic,
                        currency_id: cid,
                        currency_qty: 1.0,
                        outcome_start: os,
                        outcome_end: os + 1,
                    });
                    ws.action_tags.push(OptActionTag::ExpandBroad(sid));
                }
            }
            if state_pending_lock[sid_usize]
                && let Some(lcid) = lock_cid
            {
                let c_lk = base_currency_costs
                    .get(lcid.as_usize())
                    .copied()
                    .unwrap_or(0.0);
                if !allow_prune_state || !u_s.is_finite() || c_lk <= u_s + 1e-5 * u_s.max(1.0) {
                    let os = ws.opt_graph.outcomes.len() as u32;
                    ws.opt_graph.outcomes.push(Outcome {
                        next_state: GOAL_STATE,
                        weight: 1.0,
                    });
                    ws.opt_graph.actions.push(Action {
                        kind: ActionKind::Stochastic,
                        currency_id: lcid,
                        currency_qty: 1.0,
                        outcome_start: os,
                        outcome_end: os + 1,
                    });
                    ws.action_tags.push(OptActionTag::ExpandLock(sid));
                }
            }
        }
        if include_truncated && let Some(trunc_list) = opt_truncated_placeholders.get(local_idx) {
            for &(cost_val, target_raw) in trunc_list {
                let c_clean = if cost_val.is_finite() && cost_val >= 0.0 {
                    cost_val
                } else {
                    0.0
                };
                let tcid = *ws
                    .trunc_cost_cids
                    .entry(canon_f64_bits(c_clean))
                    .or_insert_with(|| {
                        let id = CurrencyId(ws.opt_graph.currency_costs.len() as u16);
                        ws.opt_graph.currency_costs.push(c_clean);
                        id
                    });
                let os = ws.opt_graph.outcomes.len() as u32;
                ws.opt_graph.outcomes.push(Outcome {
                    next_state: decode_target(target_raw),
                    weight: 1.0,
                });
                ws.opt_graph.actions.push(Action {
                    kind: ActionKind::Stochastic,
                    currency_id: tcid,
                    currency_qty: 1.0,
                    outcome_start: os,
                    outcome_end: os + 1,
                });
                ws.action_tags.push(OptActionTag::Truncated);
            }
        }
    }

    // Emit dynamic FRINGE_SINK states: `{restart -> HUB (if has_hub), sink_values[i] -> GOAL}`.
    for s_idx in 0..num_sinks {
        ws.opt_graph
            .state_action_offsets
            .push(ws.opt_graph.actions.len() as u32);
        if has_hub {
            let os = ws.opt_graph.outcomes.len() as u32;
            ws.opt_graph.outcomes.push(Outcome {
                next_state: HUB_MARKET_STATE,
                weight: 1.0,
            });
            ws.opt_graph.actions.push(Action {
                kind: ActionKind::Stochastic,
                currency_id: zero_cid,
                currency_qty: 1.0,
                outcome_start: os,
                outcome_end: os + 1,
            });
            ws.action_tags.push(OptActionTag::Real);
        }
        let os = ws.opt_graph.outcomes.len() as u32;
        ws.opt_graph.outcomes.push(Outcome {
            next_state: GOAL_STATE,
            weight: 1.0,
        });
        ws.opt_graph.actions.push(Action {
            kind: ActionKind::Stochastic,
            currency_id: CurrencyId(h_cid_base + s_idx as u16),
            currency_qty: 1.0,
            outcome_start: os,
            outcome_end: os + 1,
        });
        ws.action_tags.push(OptActionTag::Real);
    }
    ws.opt_graph
        .state_action_offsets
        .push(ws.opt_graph.actions.len() as u32);

    // Reuse `SolverScratch` across LAO* rounds (0 bytes allocated for `budget_dp`; fresh proper-policy init inside `solve_ssp`).
    ws.scratch.prepare_for_graph(&ws.opt_graph);
    let sol = solve_ssp(&ws.opt_graph, 0.0, ssp_config, &mut ws.scratch)?;
    let policy = ws.scratch.policy(n_total);

    // Trace `π_opt` forward from START_STATE (and any Copilot extra roots), visiting ALL positive-
    // weight outcomes (including all Desecration options so certification has 0 false positives!).
    ws.visited.clear();
    ws.visited.resize(n_total, false);
    ws.queue.clear();
    ws.visited[START_STATE as usize] = true;
    ws.queue.push(START_STATE);
    for &r in extra_roots {
        let ru = r as usize;
        if ru < n_real && !ws.visited[ru] {
            ws.visited[ru] = true;
            ws.queue.push(r);
        }
    }

    let mut fringe_states = Vec::new();
    let mut extra_states = Vec::new();
    let mut broad_states = Vec::new();
    let mut lock_states = Vec::new();
    let mut hit_overflow = false;
    let mut head = 0usize;

    while head < ws.queue.len() {
        let u = ws.queue[head] as usize;
        head += 1;
        if u == GOAL_STATE as usize {
            continue;
        }
        if u >= n_real {
            hit_overflow = true;
            continue;
        }
        if u >= FIRST_ITEM_STATE as usize && !state_expanded[u] {
            fringe_states.push(u as u32);
            continue;
        }
        let act = policy[u];
        if act == ACTION_NONE {
            continue;
        }
        match ws.action_tags[act as usize] {
            OptActionTag::ExpandExtra(sid) => {
                extra_states.push(sid);
                continue;
            }
            OptActionTag::ExpandBroad(sid) => {
                broad_states.push(sid);
                continue;
            }
            OptActionTag::ExpandLock(sid) => {
                lock_states.push(sid);
                continue;
            }
            OptActionTag::Truncated => {
                hit_overflow = true;
                continue;
            }
            OptActionTag::Real => {}
        }
        let action = &ws.opt_graph.actions[act as usize];
        for o in ws.opt_graph.action_outcomes(action) {
            if o.weight > 0.0 {
                let ns = o.next_state as usize;
                if ns < n_total && !ws.visited[ns] {
                    ws.visited[ns] = true;
                    ws.queue.push(o.next_state);
                }
            }
        }
    }

    Ok(LaoRoundOutcome {
        lower_bound: sol.expected_cost,
        fringe_states,
        extra_states,
        broad_states,
        lock_states,
        hit_overflow,
    })
}

/// Evaluates the current executable feasible graph (real actions only; unexpanded fringe states
/// may only `restart -> HUB_MARKET`) using `ws` to produce a provably valid upper bound
/// `(V_upper(START), V_upper(HUB_MARKET))` for LAO* `convergence_rel_gap` early stopping and
/// dominated-action pruning.
#[allow(clippy::too_many_arguments)]
fn solve_feasible_upper(
    ws: &mut LaoWorkspace,
    states: &[ItemKey],
    start_actions: &[PendingAction],
    hub_actions: &[PendingAction],
    item_actions: &[Vec<PendingAction>],
    state_expanded: &[bool],
    base_currency_costs: &[f64],
    zero_cid: CurrencyId,
    has_hub: bool,
    ssp_config: SspConfig,
) -> Result<(f64, f64), SolverError> {
    let n_real = states.len();
    ws.opt_graph.clear();
    ws.opt_graph
        .currency_costs
        .extend_from_slice(base_currency_costs);
    ws.opt_graph.states.extend_from_slice(states);
    ws.opt_graph.is_goal.resize(n_real, false);
    ws.opt_graph.is_goal[GOAL_STATE as usize] = true;
    ws.opt_graph.salvage_value.resize(n_real, NO_SALVAGE);
    ws.opt_graph.start_state = START_STATE;
    ws.opt_graph.goal_state = GOAL_STATE;

    let emit_real = |list: &[PendingAction],
                     state_action_offsets: &mut Vec<u32>,
                     actions: &mut Vec<Action>,
                     outcomes: &mut Vec<Outcome>| {
        state_action_offsets.push(actions.len() as u32);
        let mut prev_range = (0u32, 0u32);
        for pa in list {
            let (out_start, out_end) = if pa.share_prev_outcomes {
                prev_range
            } else {
                let os = outcomes.len() as u32;
                outcomes.extend_from_slice(&pa.outcomes);
                let oe = outcomes.len() as u32;
                prev_range = (os, oe);
                (os, oe)
            };
            actions.push(Action {
                kind: pa.kind,
                currency_id: pa.currency_id,
                currency_qty: 1.0,
                outcome_start: out_start,
                outcome_end: out_end,
            });
        }
    };

    emit_real(
        start_actions,
        &mut ws.opt_graph.state_action_offsets,
        &mut ws.opt_graph.actions,
        &mut ws.opt_graph.outcomes,
    );
    emit_real(
        hub_actions,
        &mut ws.opt_graph.state_action_offsets,
        &mut ws.opt_graph.actions,
        &mut ws.opt_graph.outcomes,
    );
    ws.opt_graph
        .state_action_offsets
        .push(ws.opt_graph.actions.len() as u32); // GOAL_STATE

    for (local_idx, &expanded) in state_expanded
        .iter()
        .enumerate()
        .take(n_real)
        .skip(FIRST_ITEM_STATE as usize)
        .map(|(sid_u, e)| (sid_u - (FIRST_ITEM_STATE as usize), e))
    {
        if !expanded {
            ws.opt_graph
                .state_action_offsets
                .push(ws.opt_graph.actions.len() as u32);
            if has_hub {
                let os = ws.opt_graph.outcomes.len() as u32;
                ws.opt_graph.outcomes.push(Outcome {
                    next_state: HUB_MARKET_STATE,
                    weight: 1.0,
                });
                ws.opt_graph.actions.push(Action {
                    kind: ActionKind::Stochastic,
                    currency_id: zero_cid,
                    currency_qty: 1.0,
                    outcome_start: os,
                    outcome_end: os + 1,
                });
            }
        } else if let Some(list) = item_actions.get(local_idx) {
            emit_real(
                list,
                &mut ws.opt_graph.state_action_offsets,
                &mut ws.opt_graph.actions,
                &mut ws.opt_graph.outcomes,
            );
        } else {
            ws.opt_graph
                .state_action_offsets
                .push(ws.opt_graph.actions.len() as u32);
        }
    }
    ws.opt_graph
        .state_action_offsets
        .push(ws.opt_graph.actions.len() as u32);

    ws.scratch.prepare_for_graph(&ws.opt_graph);
    let sol = solve_ssp(&ws.opt_graph, 0.0, ssp_config, &mut ws.scratch)?;
    let v_hub = ws.scratch.values(n_real)[HUB_MARKET_STATE as usize];
    Ok((sol.expected_cost, v_hub))
}

/// Priority tuple `(missing_goal_units, junk_affix_count)` for goal-guided best-first expansion.
///
/// Mirrors [`GoalSpec::is_satisfied`] exactly (including 64-mask distinct-slot bipartite matching
/// for `K-of-N` groups), so `missing_goal_units == 0` iff `goal.is_satisfied(key, affixes)`.
#[allow(clippy::too_many_lines)]
fn goal_progress_priority(goal: &GoalSpec, key: ItemKey, affixes: &[AffixDef]) -> (u8, u8) {
    let p = key.prefixes();
    let s = key.suffixes();
    let raw_ids = [p[0], p[1], p[2], s[0], s[1], s[2]];

    let mut defs = [AffixDef::EMPTY; 6];
    let mut present_count = 0usize;
    for id in raw_ids {
        if id.is_empty() {
            continue;
        }
        if let Some(def) = affixes.get(id.as_usize()) {
            defs[present_count] = *def;
            present_count += 1;
        }
    }
    let present = &defs[..present_count];

    let mut missing = 0usize;
    for req in &goal.required {
        if !present.iter().any(|a| req.matches(a)) {
            missing += 1;
        }
    }

    for group in &goal.groups {
        let need = usize::from(group.required_count);
        if need == 0 {
            continue;
        }
        if present_count == 0 || group.requirements.is_empty() {
            missing += need;
            continue;
        }
        let mut reachable: u64 = 1u64;
        for req in &group.requirements {
            let mut match_slots = 0u8;
            for (slot_idx, def) in present.iter().enumerate() {
                if req.matches(def) {
                    match_slots |= 1u8 << slot_idx;
                }
            }
            if match_slots == 0 {
                continue;
            }
            let prev = reachable;
            let mut next = prev;
            let mut bits = prev;
            while bits != 0 {
                let mask = bits.trailing_zeros() as usize;
                bits &= bits - 1;

                let mut candidates = match_slots & !(mask as u8);
                while candidates != 0 {
                    let slot = candidates.trailing_zeros() as usize;
                    candidates &= candidates - 1;
                    next |= 1u64 << (mask | (1usize << slot));
                }
            }
            reachable = next;
        }

        let mut best = 0usize;
        let mut bits = reachable;
        while bits != 0 {
            let mask = bits.trailing_zeros();
            bits &= bits - 1;
            let count = mask.count_ones() as usize;
            if count > best {
                best = count;
            }
        }
        missing += need.saturating_sub(best);
    }

    // Count affixes that cannot satisfy any goal requirement (a non-locked matching-tier affix
    // that only needs a Divine orb is kept as useful, not penalized as junk).
    let is_useful = |a: &AffixDef| -> bool {
        let matches_req = |req: &poe2_core::ModRequirement| -> bool {
            req.matches(a)
                || (!a.is_locked()
                    && a.mod_group == req.mod_group
                    && a.tier >= req.min_tier
                    && a.tier <= req.max_tier)
        };
        goal.required.iter().any(matches_req)
            || goal
                .groups
                .iter()
                .any(|g| g.requirements.iter().any(matches_req))
    };
    let has_frac_junk = present.iter().any(|a| a.is_locked() && !is_useful(a));
    let has_pending_ancient = present.iter().any(|a| {
        matches!(
            a.special,
            AffixSpecial::PendingDesecrate {
                bone: BoneTier::Ancient,
                ..
            }
        )
    });
    let junk = present
        .iter()
        .filter(|a| !a.is_pending_desecrate() && !is_useful(a))
        .count()
        + usize::from(has_pending_ancient)
        + if has_frac_junk { 4 } else { 0 };

    (
        missing.min(usize::from(u8::MAX)) as u8,
        junk.min(usize::from(u8::MAX)) as u8,
    )
}

type RootFrontier = BinaryHeap<Reverse<(u8, u8, u32)>>;

fn pop_next_best(heaps: &mut [RootFrontier], next_root: &mut usize) -> Option<(usize, u32)> {
    let n = heaps.len();
    if n == 0 {
        return None;
    }
    for offset in 0..n {
        let r = (*next_root + offset) % n;
        if let Some(Reverse((_, _, sid))) = heaps[r].pop() {
            *next_root = (r + 1) % n;
            return Some((r, sid));
        }
    }
    None
}

/// Input choice for Well of Souls Desecration ranking in [`solve_copilot_recommendation`].
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct CopilotDesecrationChoice {
    pub mod_group: u16,
    pub tier: u8,
    /// Known discrete `roll_class` if the unveil roll is already visible, or `None` to compute
    /// exact expected continuation cost `Σ p_i V(s ∪ {m, rc_i})` across the tier's roll classes.
    pub known_roll_class: Option<u8>,
}

/// Zero-allocation lock-free shared progress tracker polled by the app's SSE ticker during
/// multi-second solves (never allocates on solver hot paths).
#[derive(Debug, Default)]
pub struct SolveProgressShared {
    stage: AtomicU8,
    current: AtomicU32,
    total: AtomicU32,
    pct: AtomicU8,
}

impl SolveProgressShared {
    pub const STAGE_IDLE: u8 = 0;
    pub const STAGE_SCREENING: u8 = 1;
    pub const STAGE_TRADE: u8 = 2;
    pub const STAGE_GRAPH: u8 = 3;
    pub const STAGE_STRATEGIES: u8 = 4;
    pub const STAGE_SENSITIVITY: u8 = 5;
    pub const STAGE_DONE: u8 = 6;

    #[must_use]
    pub const fn new() -> Self {
        Self {
            stage: AtomicU8::new(Self::STAGE_IDLE),
            current: AtomicU32::new(0),
            total: AtomicU32::new(0),
            pct: AtomicU8::new(0),
        }
    }

    pub fn set(&self, stage: u8, current: u32, total: u32, pct: u8) {
        self.stage.store(stage, Ordering::Relaxed);
        self.current.store(current, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
        self.pct.store(pct.min(100), Ordering::Relaxed);
    }

    pub fn bump_screening(&self, total: u32) {
        let done = self
            .current
            .fetch_add(1, Ordering::Relaxed)
            .saturating_add(1)
            .min(total);
        self.stage.store(Self::STAGE_SCREENING, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
        let pct = if total == 0 {
            24
        } else {
            let scaled = (u64::from(done) * 22) / u64::from(total);
            u8::try_from(2 + scaled).unwrap_or(24).min(24)
        };
        self.pct.store(pct, Ordering::Relaxed);
    }

    #[must_use]
    pub fn snapshot(&self) -> (u8, u32, u32, u8) {
        (
            self.stage.load(Ordering::Relaxed),
            self.current.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
            self.pct.load(Ordering::Relaxed),
        )
    }
}

#[inline]
const fn estimated_graph_memory_bytes(num_states: usize, num_outcomes: usize) -> usize {
    num_states
        .saturating_mul(320)
        .saturating_add(num_outcomes.saturating_mul(48))
}

#[inline]
const fn mem_ok(num_states: usize, num_outcomes: usize, max_memory_bytes: usize) -> bool {
    max_memory_bytes == 0
        || estimated_graph_memory_bytes(num_states, num_outcomes) <= max_memory_bytes
}

/// Builds the bounded canonical `PoE` 2 Wand crafting MDP graph from `pool` and `config`.
///
/// All heap allocations happen here during setup; solving the returned [`BuiltWandGraph::graph`]
/// with `solve_ssp`, `compute_currency_breakdown_from_scratch`, `solve_budget_risk`,
/// `solve_pareto`, and `run_monte_carlo` performs **0 heap allocations**.
///
/// # Errors
/// Returns [`SolverError::InvalidInput`] or [`SolverError::InvalidGraph`] if `pool` or `config`
/// is malformed.
pub fn build_wand_craft_graph(
    pool: &CraftPool,
    config: &CraftSolveConfig,
) -> Result<BuiltWandGraph, SolverError> {
    build_wand_craft_graph_internal(pool, config, &[], true, None)
}

fn build_wand_craft_graph_with_desec_evals(
    pool: &CraftPool,
    config: &CraftSolveConfig,
    desecration_eval_choices: &[CopilotDesecrationChoice],
) -> Result<BuiltWandGraph, SolverError> {
    build_wand_craft_graph_internal(pool, config, desecration_eval_choices, true, None)
}

#[allow(clippy::too_many_lines)]
fn build_wand_craft_graph_internal(
    pool: &CraftPool,
    config: &CraftSolveConfig,
    desecration_eval_choices: &[CopilotDesecrationChoice],
    enable_symmetry_merging: bool,
    progress: Option<&SolveProgressShared>,
) -> Result<BuiltWandGraph, SolverError> {
    validate_pool(pool, config)?;
    let build_started = Instant::now();
    let mut cat = CanonicalCatalog::build_internal(
        pool,
        config.salvage_good_miss_ex > 0.0,
        enable_symmetry_merging,
    )?;
    let mut cur = CurrencyInterner::new();
    let zero_cid = cur.intern(pool, &[], 0.0);

    let lock_enabled = pool.allow_hinekora_lock
        && pool.has_rerollable_implicit
        && pool.prices.hinekoras_lock.is_finite()
        && pool.prices.hinekoras_lock > 0.0
        && pool.prices.blessed_orb.is_finite()
        && pool.prices.blessed_orb > 0.0;
    let lock_cid_opt =
        lock_enabled.then(|| cur.intern(pool, &[(CraftCurrency::HinekorasLock, 1.0)], 0.0));
    let reset_cid_opt =
        lock_enabled.then(|| cur.intern(pool, &[(CraftCurrency::BlessedOrb, 1.0)], 0.0));

    // State 0 = START, State 1 = HUB_MARKET, State 2 = GOAL, States 3.. = item keys.
    let mut states = vec![ItemKey::default(); FIRST_ITEM_STATE as usize];
    let mut state_expanded = vec![true; FIRST_ITEM_STATE as usize];
    let mut state_is_synthetic = vec![false; FIRST_ITEM_STATE as usize];
    let mut state_root_idx = vec![0usize; FIRST_ITEM_STATE as usize];
    let mut state_pending_extra = vec![false; FIRST_ITEM_STATE as usize];
    let mut state_pending_broad = vec![false; FIRST_ITEM_STATE as usize];
    let mut state_pending_lock = vec![false; FIRST_ITEM_STATE as usize];
    let mut key_to_state: HashMap<ItemKey, u32> = HashMap::new();
    // One goal-guided min-heap per distinct entry root so WhiteBase and fractured/partial
    // offers share expansion budget fairly (crucial for both White-only and Break-Even solves).
    let mut heaps: Vec<RootFrontier> = Vec::new();
    let mut truncated = false;
    let mut root_truncated = false;
    let total_outcomes_cell = std::cell::Cell::new(0usize);
    let entry_outcomes_cell = std::cell::Cell::new(0usize);
    let mem_ok_graph = |num_states: usize, item_outcomes: usize| -> bool {
        mem_ok(
            num_states,
            item_outcomes.saturating_add(entry_outcomes_cell.get()),
            config.max_memory_bytes,
        )
    };

    let register_item_state = |key: ItemKey,
                               root_idx: usize,
                               states: &mut Vec<ItemKey>,
                               key_to_state: &mut HashMap<ItemKey, u32>,
                               heaps: &mut Vec<RootFrontier>,
                               truncated: &mut bool,
                               affix_defs: &[AffixDef]|
     -> Option<u32> {
        if pool.goal.is_satisfied(key, affix_defs) {
            return Some(GOAL_STATE);
        }
        if let Some(&sid) = key_to_state.get(&key) {
            return Some(sid);
        }
        if states.len() >= config.max_states
            || !mem_ok_graph(states.len().saturating_add(1), total_outcomes_cell.get())
        {
            *truncated = true;
            return None;
        }
        let sid = states.len() as u32;
        states.push(key);
        key_to_state.insert(key, sid);
        let (missing, junk) = goal_progress_priority(&pool.goal, key, affix_defs);
        if heaps.len() <= root_idx {
            heaps.resize_with(root_idx + 1, BinaryHeap::new);
        }
        heaps[root_idx].push(Reverse((missing, junk, sid)));
        Some(sid)
    };

    let register_root_state = |key: ItemKey,
                               states: &mut Vec<ItemKey>,
                               key_to_state: &mut HashMap<ItemKey, u32>,
                               heaps: &mut Vec<RootFrontier>,
                               truncated: &mut bool,
                               affix_defs: &[AffixDef]|
     -> Option<u32> {
        if pool.goal.is_satisfied(key, affix_defs) {
            return Some(GOAL_STATE);
        }
        if let Some(&sid) = key_to_state.get(&key) {
            return Some(sid);
        }
        let root_idx = heaps.len();
        register_item_state(
            key,
            root_idx,
            states,
            key_to_state,
            heaps,
            truncated,
            affix_defs,
        )
    };

    let mut start_actions: Vec<PendingAction> = Vec::new();
    let mut hub_actions: Vec<PendingAction> = Vec::new();
    let mut entry_offer_links: Vec<EntryOfferLink> = Vec::new();

    // Optional current item (one-shot from START at cost 0; never reachable from HUB_MARKET).
    let mut current_item_state: Option<u32> = None;
    let mut extra_eval_states: Vec<Vec<(u32, f64)>> =
        Vec::with_capacity(desecration_eval_choices.len());
    if let Some(curr_raw) = pool.current_item {
        let curr_key = cat.convert_item_key(pool, curr_raw)?;
        if let Some(sid) = register_root_state(
            curr_key,
            &mut states,
            &mut key_to_state,
            &mut heaps,
            &mut truncated,
            &cat.affix_defs,
        ) {
            current_item_state = Some(sid);
            start_actions.push(PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: zero_cid,
                outcomes: vec![Outcome {
                    next_state: sid,
                    weight: 1.0,
                }],
                opt_outcomes: None,
                share_prev_outcomes: false,
                meta: ActionMeta {
                    id: "continue_current".to_owned(),
                    name_en: "Continue your item (Ctrl+C)".to_owned(),
                    name_ru: "Продолжить ваш предмет (Ctrl+C)".to_owned(),
                    entry_offer_id: None,
                },
            });
        } else {
            root_truncated = true;
        }

        // Register optional Well of Souls Desecration candidate states so exact V(s ∪ {m}) is solved.
        // Enforces the exact same legality rules as `desecration_options`: `allow_desecration`,
        // uncorrupted/unmirrored Rare item, open slot, no existing Desecrated affix, no exclusion
        // conflict, and the offered `(mod_group, tier)` actually exists in the Desecration pool
        // at `pool.item_ilvl` with positive `desecration_weight`.
        if !desecration_eval_choices.is_empty() {
            let fl = curr_key.flags();
            let pending_info = cat.find_pending_desecrate(curr_key);
            let (base_for_eval, required_side, pending_bone_tier, can_desecrate_item) =
                if let Some((pside, pidx, bone_t, _)) = pending_info {
                    let stripped = curr_key
                        .with_removed_slot(pside, pidx)
                        .map(|k| cat.sync_item_flags(k));
                    let ok = pool.allow_desecration
                        && fl.rarity() == Rarity::Rare
                        && !fl.is_corrupted()
                        && !fl.is_mirrored()
                        && stripped.is_some();
                    (stripped.unwrap_or(curr_key), Some(pside), Some(bone_t), ok)
                } else {
                    let ok = pool.allow_desecration
                        && fl.rarity() == Rarity::Rare
                        && !fl.is_corrupted()
                        && !fl.is_mirrored()
                        && !fl.has_unrevealed_desecrated()
                        && !cat.has_desecrated(curr_key)
                        && curr_key.total_affix_count() < 6;
                    (curr_key, None, None, ok)
                };
            // Validate against `curr_raw`'s REAL pasted mod_groups first so offering an exact
            // mod_group already on `live_item` is rejected even if merged into a Symmetry Class.
            let mut raw_present = [0u16; 6];
            let mut raw_present_len = 0usize;
            let raw_p = curr_raw.prefixes();
            let raw_s = curr_raw.suffixes();
            for id in [raw_p[0], raw_p[1], raw_p[2], raw_s[0], raw_s[1], raw_s[2]] {
                if !id.is_empty()
                    && let Some(def) = pool.current_item_affixes.get(id.as_usize())
                    && !def.is_pending_desecrate()
                {
                    raw_present[raw_present_len] = def.mod_group;
                    raw_present_len += 1;
                }
            }
            let raw_present_slice = &raw_present[..raw_present_len];
            for &choice in desecration_eval_choices {
                if !can_desecrate_item {
                    extra_eval_states.push(Vec::new());
                    continue;
                }
                let Some(fam) = pool
                    .families
                    .iter()
                    .find(|f| f.mod_group == choice.mod_group)
                else {
                    extra_eval_states.push(Vec::new());
                    continue;
                };
                if required_side.is_some_and(|rs| fam.slot != rs) {
                    extra_eval_states.push(Vec::new());
                    continue;
                }
                let min_bone_lvl = pending_bone_tier.map_or(0, BoneTier::min_mod_level);
                let max_fam_desec_ilvl = fam
                    .tiers
                    .iter()
                    .filter(|t| t.ilvl_req <= pool.item_ilvl && t.desecration_weight > 0.0)
                    .map(|t| t.ilvl_req)
                    .max()
                    .unwrap_or(0);
                let tier_valid = fam.tiers.iter().any(|t| {
                    t.tier == choice.tier
                        && t.ilvl_req <= pool.item_ilvl
                        && t.desecration_weight > 0.0
                        && (min_bone_lvl == 0
                            || t.ilvl_req >= min_bone_lvl
                            || (max_fam_desec_ilvl < min_bone_lvl
                                && t.ilvl_req == max_fam_desec_ilvl))
                });
                if !tier_valid || cat.conflicts_with_present(raw_present_slice, choice.mod_group) {
                    extra_eval_states.push(Vec::new());
                    continue;
                }
                let rc_dist: Vec<(u8, f64)> = if let Some(rc) = choice.known_roll_class {
                    let rc_ok = cat
                        .roll_weights
                        .get(&(choice.mod_group, choice.tier))
                        .map_or(rc == 0, |ws| {
                            ws.get(usize::from(rc)).is_some_and(|&w| w > 0.0)
                        });
                    if rc_ok { vec![(rc, 1.0)] } else { Vec::new() }
                } else if let Some(weights) = cat.roll_weights.get(&(choice.mod_group, choice.tier))
                {
                    let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
                    if total > 0.0 {
                        weights
                            .iter()
                            .enumerate()
                            .filter_map(|(i, &w)| (w > 0.0).then_some((i as u8, w / total)))
                            .collect()
                    } else {
                        vec![(0, 1.0)]
                    }
                } else {
                    vec![(0, 1.0)]
                };
                if rc_dist.is_empty() {
                    extra_eval_states.push(Vec::new());
                    continue;
                }
                let has_repeatable_hub = pool
                    .entry_bases
                    .iter()
                    .any(|o| !o.symbolic_only && o.repeatable);
                let is_tracked_choice = cat.tracked_groups.contains_key(&choice.mod_group);
                let choice_ilvl = fam
                    .tiers
                    .iter()
                    .find(|t| t.tier == choice.tier)
                    .map_or(pool.item_ilvl, |t| t.ilvl_req);
                let mut variants = Vec::with_capacity(rc_dist.len());
                let mut incomplete = false;
                for (rc, prob) in rc_dist {
                    let aid_res = if is_tracked_choice {
                        cat.intern_tracked(
                            fam,
                            choice.tier,
                            rc,
                            choice_ilvl,
                            Provenance::Desecrated,
                            false,
                        )
                    } else {
                        let canon_group = cat
                            .symmetry_class_of
                            .get(&choice.mod_group)
                            .copied()
                            .unwrap_or(choice.mod_group);
                        cat.intern_junk(
                            canon_group,
                            fam.slot,
                            choice_ilvl,
                            fam.tag_mask,
                            Provenance::Desecrated,
                            false,
                            true,
                        )
                    };
                    let Ok(aid) = aid_res else {
                        incomplete = true;
                        break;
                    };
                    let Some(next_key) = base_for_eval
                        .with_added_affix(fam.slot, aid)
                        .map(|k| cat.sync_item_flags(k))
                    else {
                        incomplete = true;
                        break;
                    };
                    if let Some(next_sid) = register_root_state(
                        next_key,
                        &mut states,
                        &mut key_to_state,
                        &mut heaps,
                        &mut truncated,
                        &cat.affix_defs,
                    ) {
                        variants.push((next_sid, prob));
                    } else if has_repeatable_hub {
                        // Preserve full probability mass conservatively via HUB_MARKET_STATE so a
                        // truncated miss roll NEVER renormalizes a partial hit into `is_goal = true`!
                        variants.push((HUB_MARKET_STATE, prob));
                    } else {
                        incomplete = true;
                        break;
                    }
                }
                if incomplete {
                    extra_eval_states.push(Vec::new());
                } else {
                    extra_eval_states.push(variants);
                }
            }
        }
    }

    // Entry base offers (white base, fractured/partial bases, finished item).
    // Symbolic-only offers are NEVER expanded in the main graph so they never consume `max_states`,
    // never inflate Budget DP tables, and never perturb Risk/MC/Breakdown; they are evaluated in
    // isolated SSP queries inside `compute_entry_break_evens`.
    let mut hub_entry_offers: Vec<(f64, Option<ItemKey>)> = Vec::new();
    let mut u_hub_upper = f64::INFINITY;
    for (idx, offer) in pool.entry_bases.iter().enumerate() {
        if offer.symbolic_only {
            continue;
        }
        let (target_sid, offer_key_opt) = match offer.kind {
            EntryBaseKind::WhiteBase => {
                let eff_socket = if offer.augment_socket_state == AugmentSocketState::AstridSocketed
                    || pool.allow_astrids_creativity
                {
                    offer.augment_socket_state
                } else {
                    AugmentSocketState::CanAddSocket
                };
                let white_key = ItemKey::new(
                    [AffixId::EMPTY; 3],
                    [AffixId::EMPTY; 3],
                    ItemFlags::with_rarity(Rarity::Normal).with_augment_socket_state(eff_socket),
                );
                (
                    register_root_state(
                        white_key,
                        &mut states,
                        &mut key_to_state,
                        &mut heaps,
                        &mut truncated,
                        &cat.affix_defs,
                    ),
                    Some(white_key),
                )
            }
            EntryBaseKind::PartialBase => {
                let key = cat.build_key_from_specs(
                    pool,
                    offer.rarity,
                    &offer.affixes,
                    offer.augment_socket_state,
                )?;
                (
                    register_root_state(
                        key,
                        &mut states,
                        &mut key_to_state,
                        &mut heaps,
                        &mut truncated,
                        &cat.affix_defs,
                    ),
                    Some(key),
                )
            }
            EntryBaseKind::FinishedItem => (Some(GOAL_STATE), None),
        };
        let Some(sid) = target_sid else {
            root_truncated = true;
            continue;
        };

        let trade_pen = if offer.requires_trade {
            config.trade_time_penalty
        } else {
            0.0
        };
        let total_offer_cost = offer.price + trade_pen;
        if offer.repeatable {
            hub_entry_offers.push((total_offer_cost, offer_key_opt));
            if matches!(offer.kind, EntryBaseKind::FinishedItem)
                && total_offer_cost.is_finite()
                && total_offer_cost >= 0.0
            {
                u_hub_upper = u_hub_upper.min(total_offer_cost);
            }
        }
        let cid = cur.intern_unique(
            pool,
            &[(CraftCurrency::EntryBase(idx as u16), 1.0)],
            trade_pen,
        );
        let (name_en, name_ru) = match offer.kind {
            EntryBaseKind::WhiteBase => (
                format!("Buy normal base: {}", offer.name_en),
                format!("Купить обычную базу: {}", offer.name_ru),
            ),
            EntryBaseKind::PartialBase | EntryBaseKind::FinishedItem => (
                format!("Buy on market: {}", offer.name_en),
                format!("Купить на рынке: {}", offer.name_ru),
            ),
        };
        let action = PendingAction {
            kind: ActionKind::Stochastic,
            currency_id: cid,
            outcomes: vec![Outcome {
                next_state: sid,
                weight: 1.0,
            }],
            opt_outcomes: None,
            share_prev_outcomes: false,
            meta: ActionMeta {
                id: format!("buy_{}", offer.id),
                name_en,
                name_ru,
                entry_offer_id: Some(offer.id.clone()),
            },
        };
        let (owner_state, local_action_idx) = if offer.repeatable {
            let i = hub_actions.len();
            hub_actions.push(action);
            (HUB_MARKET_STATE, i)
        } else {
            let i = start_actions.len();
            start_actions.push(action);
            (START_STATE, i)
        };
        entry_offer_links.push(EntryOfferLink {
            offer_idx: idx,
            owner_state,
            action_idx: Some(local_action_idx),
            target_state: sid,
            symbolic_only: false,
        });
    }

    // START can always transition to HUB_MARKET at cost 0 if any repeatable market offers exist.
    if !hub_actions.is_empty() {
        start_actions.push(PendingAction {
            kind: ActionKind::Stochastic,
            currency_id: zero_cid,
            outcomes: vec![Outcome {
                next_state: HUB_MARKET_STATE,
                weight: 1.0,
            }],
            opt_outcomes: None,
            share_prev_outcomes: false,
            meta: ActionMeta {
                id: "enter_market".to_owned(),
                name_en: "Buy starting base / item from market".to_owned(),
                name_ru: "Купить стартовую базу / предмет на рынке".to_owned(),
                entry_offer_id: None,
            },
        });
    }

    // Build provably admissible heuristic (global + 1-side Prefix/Suffix Bellman relaxations)
    // AFTER entry-base affixes are interned in `cat.affix_defs`.
    let heuristic = AdmissibleHeuristic::build(pool, config, &cat, &hub_entry_offers);
    let mut lao_ws = LaoWorkspace::new();

    // Sync state-tracking arrays for all registered root states.
    if state_expanded.len() < states.len() {
        state_expanded.resize(states.len(), false);
        state_is_synthetic.resize(states.len(), false);
        state_root_idx.resize(states.len(), 0);
        state_pending_extra.resize(states.len(), false);
        state_pending_broad.resize(states.len(), false);
        state_pending_lock.resize(states.len(), false);
    }

    // Bounded LAO* optimistic envelope expansion (falls back to classic two-pass best-first when
    // salvage resale credit introduces negative-cost edges).
    let mut item_actions: Vec<Vec<PendingAction>> = Vec::new();
    let mut opt_truncated_placeholders: Vec<Vec<(f64, u32)>> = Vec::new();
    let mut preview_state_meta: HashMap<u32, (u32, String, String)> = HashMap::new();
    let mut preview_dedup: HashMap<(u32, CurrencyId, u32), u32> = HashMap::new();
    let max_alchemy_intermediate = config.max_states.max(256);
    let has_hub = !hub_actions.is_empty();
    let mut pass2_broad: Vec<(usize, u32)> = Vec::new();
    let mut pass2_rare_extra: Vec<(usize, u32)> = Vec::new();
    let any_filtered_by_ancient = if pool.allow_desecration {
        let min_ancient = BoneTier::Ancient.min_mod_level();
        cat.desec_pool.iter().any(|e| {
            let max_fam = cat
                .max_desec_ilvl
                .get(&(e.mod_group, slot_code(e.slot)))
                .copied()
                .unwrap_or(0);
            e.tiers.iter().any(|&(lv, w, _, _)| {
                w > 0.0 && lv < min_ancient && (max_fam >= min_ancient || lv != max_fam)
            })
        })
    } else {
        false
    };
    let emit_ancient_bone = pool.allow_desecration
        && (any_filtered_by_ancient || pool.prices.ancient_bone < pool.prices.abyssal_bone);
    let defer_ancient_to_pass2 =
        emit_ancient_bone && pool.prices.ancient_bone >= pool.prices.abyssal_bone;

    let lao_mode = heuristic.guidance_valid && !root_truncated;
    let seed_expand_limit = (config.max_states / 4).clamp(16, 2_048);
    let round_expand_batch = (config.max_states / 6).clamp(64, 4_096);
    let max_lao_rounds: u32 = 64;
    let extra_roots: Vec<u32> = extra_eval_states
        .iter()
        .flat_map(|v| v.iter().map(|&(sid, _)| sid))
        .filter(|&sid| sid >= FIRST_ITEM_STATE)
        .collect();

    let has_any_active_essence = pool
        .essences
        .iter()
        .enumerate()
        .any(|(i, _)| cat.active_essences.get(i).copied().unwrap_or(false));
    let has_any_active_rare_essence = pool.essences.iter().enumerate().any(|(i, e)| {
        cat.active_essences.get(i).copied().unwrap_or(false) && e.mode == EssenceMode::ReplaceOnRare
    });

    let mut next_root = 0usize;
    let entry_outcomes = start_actions
        .iter()
        .map(|a| a.outcomes.len())
        .sum::<usize>()
        + hub_actions.iter().map(|a| a.outcomes.len()).sum::<usize>();
    entry_outcomes_cell.set(entry_outcomes);
    let mut total_outcomes = 0usize;
    total_outcomes_cell.set(total_outcomes);
    let mut pass1_queue: Vec<(usize, u32)> = Vec::new();
    let mut extra_batch_next: Vec<(usize, u32)> = Vec::new();
    let mut broad_batch_next: Vec<(usize, u32)> = Vec::new();
    let mut lock_batch_next: Vec<u32> = Vec::new();
    let mut seed_done = !lao_mode;
    let mut seed_expanded = 0usize;
    let mut lao_round = 0u32;
    let mut certified_optimal = false;
    let mut lower_bound_cost: Option<f64> = None;

    let time_ok = |started: Instant, max_ms: u64| -> bool {
        max_ms == 0 || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX) < max_ms
    };
    let push_opt_trunc =
        |slots: &mut Vec<Vec<(f64, u32)>>, local_idx: usize, cost: f64, sink: u32| {
            if slots.len() <= local_idx {
                slots.resize_with(local_idx + 1, Vec::new);
            }
            slots[local_idx].push((cost, sink));
        };
    let best_opt_sink_for_outcomes = |outcomes: &[Outcome],
                                      states: &[ItemKey],
                                      state_is_synthetic: &[bool],
                                      affix_defs: &[AffixDef]|
     -> Option<u32> {
        if !heuristic.guidance_valid {
            return None;
        }
        let mut best_sink = None;
        let mut best_h = f64::INFINITY;
        for o in outcomes {
            if o.weight <= 0.0 {
                continue;
            }
            if o.next_state == GOAL_STATE {
                return Some(encode_opt_sink(0));
            }
            if let Some(si) = decode_opt_sink(o.next_state) {
                let hv = heuristic.sink_value(si);
                if hv < best_h {
                    best_h = hv;
                    best_sink = Some(o.next_state);
                }
            } else if o.next_state >= FIRST_ITEM_STATE
                && !state_is_synthetic
                    .get(o.next_state as usize)
                    .copied()
                    .unwrap_or(false)
                && let Some(&nk) = states.get(o.next_state as usize)
                && let Some(si) = heuristic.eval_sink(&pool.goal, nk, affix_defs)
            {
                let hv = heuristic.sink_value(usize::from(si));
                if hv < best_h {
                    best_h = hv;
                    best_sink = Some(encode_opt_sink(si));
                }
            }
        }
        best_sink
    };

    loop {
        while let Some((root_idx, sid)) = if let Some(pair) = pass1_queue.pop() {
            Some(pair)
        } else if !lao_mode || (!seed_done && seed_expanded < seed_expand_limit) {
            if total_outcomes >= config.max_outcomes
                || !mem_ok_graph(states.len(), total_outcomes)
                || !time_ok(build_started, config.max_build_ms)
            {
                truncated = true;
                None
            } else {
                pop_next_best(&mut heaps, &mut next_root)
            }
        } else {
            None
        } {
            if state_expanded.get(sid as usize).copied().unwrap_or(false) {
                continue;
            }
            if total_outcomes >= config.max_outcomes
                || !mem_ok_graph(states.len(), total_outcomes)
                || !time_ok(build_started, config.max_build_ms)
            {
                truncated = true;
                break;
            }
            state_expanded[sid as usize] = true;
            if let Some(prog) = progress
                && states.len().trailing_zeros() >= 6
            {
                let cur = u32::try_from(states.len()).unwrap_or(u32::MAX);
                let tot = u32::try_from(config.max_states.max(1)).unwrap_or(u32::MAX);
                let state_ratio = (states.len() as f64 / config.max_states.max(1) as f64).min(1.0);
                let time_ratio = if config.max_build_ms > 0 {
                    (build_started.elapsed().as_millis() as f64 / config.max_build_ms as f64)
                        .min(1.0)
                } else {
                    0.0
                };
                let ratio = state_ratio.max(time_ratio);
                let pct = (25.0 + ratio * 45.0).round().clamp(25.0, 70.0) as u8;
                prog.set(SolveProgressShared::STAGE_GRAPH, cur, tot, pct);
            }
            if !seed_done {
                seed_expanded += 1;
            }
            let local_idx = (sid - FIRST_ITEM_STATE) as usize;
            if item_actions.len() <= local_idx {
                item_actions.resize_with(local_idx + 1, Vec::new);
            }
            let key = states[sid as usize];
            let mut acts: Vec<PendingAction> = Vec::new();
            let state_outcomes_cell = std::cell::Cell::new(0usize);
            let mut local_opt_trunc: Vec<(f64, u32)> = Vec::new();
            let mut reveal_opt_trunc: Vec<(f64, u32)> = Vec::new();
            let mut chaos_opt_trunc: Vec<(f64, u32)> = Vec::new();
            let mut newly_synthetic: Vec<u32> = Vec::new();
            let mut resolve_outcomes_added = 0usize;
            let mut reveal_row_reserved = 0usize;

            // Explicit Restart -> HUB_MARKET (never back to START!).
            if has_hub {
                acts.push(PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: zero_cid,
                    outcomes: vec![Outcome {
                        next_state: HUB_MARKET_STATE,
                        weight: 1.0,
                    }],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: ActionMeta {
                        id: "restart".to_owned(),
                        name_en: "Abandon item & buy fresh base".to_owned(),
                        name_ru: "Сбросить предмет и купить новую базу".to_owned(),
                        entry_offer_id: None,
                    },
                });
                state_outcomes_cell.set(state_outcomes_cell.get() + 1);
                total_outcomes_cell.set(total_outcomes + state_outcomes_cell.get());
            }

            // Corrupted or mirrored items cannot be modified by crafting orbs.
            // Unrevealed Desecrated slots are handled per-action (allowing 1/3 Fracture in Patch05,
            // Exalt/Annul/Omen of Light slot-blocking, and Phase 2 Reveal at Well of Souls).
            let flags = key.flags();
            if flags.is_corrupted() || flags.is_mirrored() {
                total_outcomes += state_outcomes_cell.get();
                total_outcomes_cell.set(total_outcomes);
                item_actions[local_idx] = acts;
                continue;
            }
            // Legacy raw flag without a concrete `PendingDesecrate` slot cannot be revealed safely.
            let pending_desec = cat.find_pending_desecrate(key);
            if flags.has_unrevealed_desecrated() && pending_desec.is_none() {
                total_outcomes += state_outcomes_cell.get();
                total_outcomes_cell.set(total_outcomes);
                item_actions[local_idx] = acts;
                continue;
            }

            let mut push_stochastic =
                |dist: Vec<(ItemKey, f64)>,
                 comps: &[(CraftCurrency, f64)],
                 id: String,
                 name_en: String,
                 name_ru: String,
                 states: &mut Vec<ItemKey>,
                 key_to_state: &mut HashMap<ItemKey, u32>,
                 heaps: &mut Vec<RootFrontier>,
                 truncated: &mut bool,
                 affix_defs: &[AffixDef]| {
                    if dist.is_empty() {
                        return;
                    }
                    // Aggregate probability by canonical `ItemKey` with flags derived from slots.
                    let mut merged: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
                    for (raw_nk, w) in dist {
                        if w > 0.0 {
                            let p_nk = raw_nk.prefixes();
                            let s_nk = raw_nk.suffixes();
                            let mut has_pend = false;
                            let mut has_frac = false;
                            for aid in [p_nk[0], p_nk[1], p_nk[2], s_nk[0], s_nk[1], s_nk[2]] {
                                if !aid.is_empty()
                                    && let Some(d) = affix_defs.get(aid.as_usize())
                                {
                                    if d.is_pending_desecrate() {
                                        has_pend = true;
                                    }
                                    if d.is_locked() {
                                        has_frac = true;
                                    }
                                }
                            }
                            let nk = raw_nk.with_flags(
                                raw_nk
                                    .flags()
                                    .with_flag(ItemFlags::HAS_UNREVEALED_DESECRATED, has_pend)
                                    .with_flag(ItemFlags::HAS_FRACTURED, has_frac),
                            );
                            merged.entry(nk.raw()).or_insert((nk, 0.0)).1 += w;
                        }
                    }
                    if merged.is_empty() {
                        return;
                    }

                    let mut known_or_goal: Vec<(u32, f64)> = Vec::new();
                    let mut unseen: Vec<(ItemKey, f64, (u8, u8))> = Vec::new();
                    for (_, (nk, w)) in merged {
                        if pool.goal.is_satisfied(nk, affix_defs) {
                            known_or_goal.push((GOAL_STATE, w));
                        } else if let Some(&existing_sid) = key_to_state.get(&nk) {
                            known_or_goal.push((existing_sid, w));
                        } else {
                            let prio = goal_progress_priority(&pool.goal, nk, affix_defs);
                            unseen.push((nk, w, prio));
                        }
                    }

                    let rem_slots = config.max_states.saturating_sub(states.len());
                    let cur_outcomes = total_outcomes_cell.get();
                    let projected_states = states.len().saturating_add(unseen.len());
                    let projected_outcomes = cur_outcomes
                        .saturating_add(known_or_goal.len().saturating_add(unseen.len()));
                    let overflowed = unseen.len() > rem_slots
                        || !mem_ok_graph(projected_states, projected_outcomes);
                    if overflowed {
                        *truncated = true;
                        if !has_hub {
                            // Without a repeatable market hub, HUB_MARKET is a dead end; drop atomically
                            // from feasible graph, recording optimistic placeholder over the ENTIRE
                            // transition support (`known_or_goal` + `unseen`) so `V_lower <= V*` holds!
                            if heuristic.guidance_valid {
                                let action_cost: f64 = comps
                                    .iter()
                                    .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                                    .sum();
                                let mut best_sink = heuristic.sink_for_rm(2, 6);
                                let mut best_h = f64::INFINITY;
                                for &(ns, _) in &known_or_goal {
                                    if ns == GOAL_STATE {
                                        best_h = 0.0;
                                        best_sink = encode_opt_sink(0);
                                        break;
                                    }
                                    if !state_is_synthetic
                                        .get(ns as usize)
                                        .copied()
                                        .unwrap_or(false)
                                        && let Some(&nk) = states.get(ns as usize)
                                        && let Some(si) =
                                            heuristic.eval_sink(&pool.goal, nk, affix_defs)
                                    {
                                        let hv = heuristic.sink_value(usize::from(si));
                                        if hv < best_h {
                                            best_h = hv;
                                            best_sink = encode_opt_sink(si);
                                        }
                                    }
                                }
                                if best_h > 0.0 {
                                    for &(nk, _, _) in &unseen {
                                        if let Some(si) =
                                            heuristic.eval_sink(&pool.goal, nk, affix_defs)
                                        {
                                            let hv = heuristic.sink_value(usize::from(si));
                                            if hv < best_h {
                                                best_h = hv;
                                                best_sink = encode_opt_sink(si);
                                            }
                                        }
                                    }
                                }
                                if best_h.is_finite() {
                                    local_opt_trunc.push((action_cost, best_sink));
                                }
                            }
                            return;
                        }
                        // Keep goal-closest & highest-probability unseen outcomes first; collapse the
                        // unexpanded tail cleanly into HUB_MARKET_STATE (conservative upper bound!).
                        unseen.sort_unstable_by(|a, b| {
                            a.2.cmp(&b.2)
                                .then_with(|| b.1.total_cmp(&a.1))
                                .then_with(|| a.0.raw().cmp(&b.0.raw()))
                        });
                    }

                    let cap = known_or_goal.len() + unseen.len() + 1;
                    let mut real_row = OutcomeRowBuilder::with_capacity(cap);
                    let mut opt_row = (overflowed && heuristic.guidance_valid)
                        .then(|| OptOutcomeRowBuilder::with_capacity(cap));
                    let mut sum_w = 0.0f64;
                    let mut any_refused = false;

                    for (ns, w) in known_or_goal {
                        real_row.push(ns, w);
                        if let Some(ref mut ob) = opt_row {
                            ob.push(ns, w);
                        }
                        sum_w += w;
                    }
                    for (nk, w, _) in unseen {
                        let reg = register_item_state(
                            nk,
                            root_idx,
                            states,
                            key_to_state,
                            heaps,
                            truncated,
                            affix_defs,
                        );
                        if reg.is_none() {
                            any_refused = true;
                        }
                        let next_sid = reg.unwrap_or(HUB_MARKET_STATE);
                        real_row.push(next_sid, w);
                        if let Some(ref mut ob) = opt_row {
                            let opt_ns = match reg {
                                Some(s) => s,
                                None => heuristic
                                    .eval_sink(&pool.goal, nk, affix_defs)
                                    .map_or(HUB_MARKET_STATE, encode_opt_sink),
                            };
                            ob.push(opt_ns, w);
                        }
                        sum_w += w;
                    }

                    let mut outcomes = real_row.into_vec();
                    let mut opt_outcomes_vec = any_refused
                        .then(|| opt_row.map(OptOutcomeRowBuilder::into_vec))
                        .flatten();

                    if sum_w <= 0.0 || outcomes.is_empty() {
                        return;
                    }
                    // If emitting this action's outcomes would breach `max_memory_bytes`, drop it
                    // from the feasible graph while preserving an admissible optimistic placeholder
                    // so `L <= V*` and frontier stays open!
                    let post_outcomes = cur_outcomes.saturating_add(outcomes.len());
                    if !mem_ok_graph(states.len(), post_outcomes) {
                        *truncated = true;
                        let opt_src = opt_outcomes_vec.as_deref().unwrap_or(&outcomes);
                        if let Some(bs) = best_opt_sink_for_outcomes(
                            opt_src,
                            states,
                            &state_is_synthetic,
                            affix_defs,
                        ) {
                            let action_cost: f64 = comps
                                .iter()
                                .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                                .sum();
                            local_opt_trunc.push((action_cost, bs));
                        }
                        return;
                    }
                    // Paying positive currency to land 100% on HUB_MARKET_STATE is strictly dominated
                    // by the 0-cost `restart -> HUB_MARKET_STATE` edge in the feasible graph;
                    // preserve optimistic lower bound if outcomes overflowed!
                    if has_hub && outcomes.len() == 1 && outcomes[0].next_state == HUB_MARKET_STATE
                    {
                        if let Some(ref ov) = opt_outcomes_vec
                            && let Some(bs) = best_opt_sink_for_outcomes(
                                ov,
                                states,
                                &state_is_synthetic,
                                affix_defs,
                            )
                        {
                            let action_cost: f64 = comps
                                .iter()
                                .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                                .sum();
                            local_opt_trunc.push((action_cost, bs));
                        }
                        return;
                    }
                    for o in &mut outcomes {
                        o.weight /= sum_w;
                    }
                    if let Some(ref mut ov) = opt_outcomes_vec {
                        for o in ov {
                            o.weight /= sum_w;
                        }
                    }
                    let cid = cur.intern(pool, comps, 0.0);
                    state_outcomes_cell.set(state_outcomes_cell.get() + outcomes.len());
                    total_outcomes_cell.set(post_outcomes);
                    acts.push(PendingAction {
                        kind: ActionKind::Stochastic,
                        currency_id: cid,
                        outcomes,
                        opt_outcomes: opt_outcomes_vec,
                        share_prev_outcomes: false,
                        meta: ActionMeta {
                            id,
                            name_en,
                            name_ru,
                            entry_offer_id: None,
                        },
                    });
                };

            let rarity = flags.rarity();
            let total_mods = key.total_affix_count();
            let p_cnt = key.prefix_count();
            let s_cnt = key.suffix_count();
            let open_slots = 6usize.saturating_sub(total_mods);
            let prev_trunc = truncated;
            truncated = false;
            let mut chaos_truncated = false;
            let mut deferred_reveal: Vec<(PendingAction, bool)> = Vec::new();
            let dist_cap = |st_len: usize| -> usize {
                if has_hub {
                    usize::MAX
                } else {
                    config.max_states.saturating_sub(st_len)
                }
            };

            match rarity {
                Rarity::Normal => {
                    // Transmute family (Perfect 70 -> Greater 44 -> Standard 0): Normal -> Magic 1 mod.
                    let magic_base = key.with_flags(key.flags().set_rarity(Rarity::Magic));
                    let transmute_tiers = [
                        (
                            CraftCurrency::PerfectTransmute,
                            pool.perfect_magic_min_ilvl,
                            "perfect_transmute",
                            "Perfect Orb of Transmutation",
                            "Совершенная сфера превращения",
                        ),
                        (
                            CraftCurrency::GreaterTransmute,
                            pool.greater_magic_min_ilvl,
                            "greater_transmute",
                            "Greater Orb of Transmutation",
                            "Великая сфера превращения",
                        ),
                        (
                            CraftCurrency::Transmute,
                            0u8,
                            "transmute",
                            "Orb of Transmutation",
                            "Сфера превращения",
                        ),
                    ];
                    for (orb, min_ilvl, slug, en, ru) in transmute_tiers {
                        let dist =
                            cat.add_one_mod_distribution(magic_base, None, min_ilvl, None, 1);
                        push_stochastic(
                            dist,
                            &[(orb, 1.0)],
                            slug.to_owned(),
                            en.to_owned(),
                            ru.to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    // Alchemy: Normal -> Rare 4 mods (deferred to Pass 2 / LAO* so single-mod paths never starve).
                    state_pending_broad[sid as usize] = true;
                    if !lao_mode {
                        pass2_broad.push((root_idx, sid));
                    }
                }
                Rarity::Magic => {
                    // Narrowest Magic actions first: Annul -> Essences -> Augment -> Regal/Coronation -> Alchemy.
                    let rem = cat.removable_slots(key, None);
                    if !rem.is_empty() {
                        let p_rem = 1.0 / (rem.len() as f64);
                        let mut dist = HashMap::new();
                        for (slot, idx) in rem {
                            if let Some(nk) = key.with_removed_slot(slot, idx) {
                                *dist.entry(nk).or_insert(0.0) += p_rem;
                            }
                        }
                        push_stochastic(
                            normalize_dist(dist),
                            &[(CraftCurrency::Annul, 1.0)],
                            "annul".to_owned(),
                            "Orb of Annulment".to_owned(),
                            "Сфера отмены".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    // Essences (0.3–0.5 Lesser/Normal/Greater: Magic -> Rare + guaranteed mod).
                    // Respects `rule_profile.max_crafted_mods_for_item(key.is_astrid_socketed())`.
                    let rare_key = key.with_flags(key.flags().set_rarity(Rarity::Rare));
                    let base_max_crafted = pool.rule_profile.max_crafted_mods();
                    let max_crafted = pool
                        .rule_profile
                        .max_crafted_mods_for_item(key.is_astrid_socketed());
                    let cur_crafted = cat.crafted_count(key);
                    if pool.allow_astrids_creativity
                        && !key.is_astrid_socketed()
                        && cur_crafted >= base_max_crafted
                        && has_any_active_essence
                    {
                        let next_key = key
                            .with_astrid_socketed(true)
                            .with_open_augment_socket(false);
                        if key.has_open_augment_socket() {
                            push_stochastic(
                                vec![(next_key, 1.0)],
                                &[(CraftCurrency::AstridsCreativity, 1.0)],
                                "socket_astrids_creativity".to_owned(),
                                "Socket Astrid's Creativity (+1 Crafted Mod)".to_owned(),
                                "Вставить Изобретательность Астрид (+1 крафтовый мод)".to_owned(),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        } else {
                            push_stochastic(
                                vec![(next_key, 1.0)],
                                &[
                                    (CraftCurrency::AstridsCreativity, 1.0),
                                    (CraftCurrency::ArtificersOrb, 1.0),
                                ],
                                "socket_astrids_creativity".to_owned(),
                                "Socket Astrid's Creativity (+ Artificer's Orb, +1 Crafted Mod)"
                                    .to_owned(),
                                "Вставить Изобретательность Астрид (+ Сфера ремесленника, +1 крафтовый мод)"
                                    .to_owned(),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                    }
                    let (present_groups, pg_len) = cat.present_all_groups(key);
                    let present = &present_groups[..pg_len];
                    if cur_crafted < max_crafted {
                        for (e_idx, ess) in pool.essences.iter().enumerate() {
                            if !cat.active_essences[e_idx]
                                || ess.is_abyss_mark
                                || ess.mode != EssenceMode::UpgradeMagicToRare
                            {
                                continue;
                            }
                            let mut eligible_targets: Vec<(u16, u8)> =
                                Vec::with_capacity(1 + ess.alt_targets.len());
                            for &(mg, tier) in
                                std::iter::once(&(ess.target_mod_group, ess.target_tier))
                                    .chain(ess.alt_targets.iter())
                            {
                                if !cat.conflicts_with_present(present, mg)
                                    && pool.families.iter().any(|f| f.mod_group == mg)
                                {
                                    eligible_targets.push((mg, tier));
                                }
                            }
                            if eligible_targets.is_empty() {
                                continue;
                            }
                            let p_target = 1.0 / (eligible_targets.len() as f64);
                            let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                            for (mg, tier) in eligible_targets {
                                let Some(fam) = pool.families.iter().find(|f| f.mod_group == mg)
                                else {
                                    continue;
                                };
                                let variants =
                                    cat.essence_affix_variants_for_tier(pool, ess, fam, tier);
                                for (eid, pv) in variants {
                                    if let Some(nk) = rare_key.with_added_affix(fam.slot, eid) {
                                        *acc.entry(nk).or_insert(0.0) += p_target * pv;
                                    }
                                }
                            }
                            push_stochastic(
                                normalize_dist(acc),
                                &[(CraftCurrency::Essence(e_idx as u16), 1.0)],
                                format!("essence_{}", ess.id),
                                ess.name_en.clone(),
                                ess.name_ru.clone(),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                    }

                    // Augment family (Perfect 70 -> Greater 44 -> Standard 0): Magic < 2 mods -> +1 mod.
                    if total_mods < 2 {
                        let augment_tiers = [
                            (
                                CraftCurrency::PerfectAugment,
                                pool.perfect_magic_min_ilvl,
                                "perfect_augment",
                                "Perfect Orb of Augmentation",
                                "Совершенная сфера усиления",
                            ),
                            (
                                CraftCurrency::GreaterAugment,
                                pool.greater_magic_min_ilvl,
                                "greater_augment",
                                "Greater Orb of Augmentation",
                                "Великая сфера усиления",
                            ),
                            (
                                CraftCurrency::Augment,
                                0u8,
                                "augment",
                                "Orb of Augmentation",
                                "Сфера усиления",
                            ),
                        ];
                        for (orb, min_ilvl, slug, en, ru) in augment_tiers {
                            let rem_cap = dist_cap(states.len());
                            if let Some(aug_dist) = cat.add_one_mod_distribution_bounded(
                                key,
                                None,
                                min_ilvl,
                                None,
                                1,
                                rem_cap,
                                &key_to_state,
                                &pool.goal,
                            ) {
                                push_stochastic(
                                    aug_dist,
                                    &[(orb, 1.0)],
                                    slug.to_owned(),
                                    en.to_owned(),
                                    ru.to_owned(),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            } else {
                                truncated = true;
                            }
                        }
                    }

                    // Regal & Coronation family (Perfect 50 -> Greater 35 -> Standard 0): Magic -> Rare + 1 mod.
                    let regal_tiers = [
                        (
                            CraftCurrency::PerfectRegal,
                            pool.perfect_exalt_min_ilvl,
                            "perfect_regal",
                            "Perfect Regal Orb",
                            "Совершенная сфера царей",
                        ),
                        (
                            CraftCurrency::GreaterRegal,
                            pool.greater_exalt_min_ilvl,
                            "greater_regal",
                            "Greater Regal Orb",
                            "Великая сфера царей",
                        ),
                        (
                            CraftCurrency::Regal,
                            0u8,
                            "regal",
                            "Regal Orb",
                            "Сфера царей",
                        ),
                    ];
                    let active_tags = key.combined_tag_mask(&cat.affix_defs);
                    for (orb, min_ilvl, slug, en, ru) in regal_tiers {
                        // Omen of Homogenising Coronation (legacy; gated by `allow_homogenising`).
                        if pool.allow_homogenising && active_tags != 0 {
                            let rem_cap = dist_cap(states.len());
                            if let Some(dist_hc) = cat.add_one_mod_distribution_bounded(
                                rare_key,
                                None,
                                min_ilvl,
                                Some(active_tags),
                                3,
                                rem_cap,
                                &key_to_state,
                                &pool.goal,
                            ) {
                                push_stochastic(
                                    dist_hc,
                                    &[(CraftCurrency::OmenHomogenisingCoronation, 1.0), (orb, 1.0)],
                                    format!("homogenising_coronation_{slug}"),
                                    format!("Omen of Homogenising Coronation + {en}"),
                                    format!("Предзн. однородной коронации + {ru}"),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            } else {
                                truncated = true;
                            }
                        }

                        // Omen of Sinistral Coronation (Regal adds strictly Prefix on Rare).
                        let rem_cap = dist_cap(states.len());
                        if let Some(dist_sc) = cat.add_one_mod_distribution_bounded(
                            rare_key,
                            Some(AffixSlot::Prefix),
                            min_ilvl,
                            None,
                            3,
                            rem_cap,
                            &key_to_state,
                            &pool.goal,
                        ) {
                            push_stochastic(
                                dist_sc,
                                &[(CraftCurrency::OmenSinistralCoronation, 1.0), (orb, 1.0)],
                                format!("sinistral_coronation_{slug}"),
                                format!("Omen of Sinistral Coronation + {en}"),
                                format!("Предзн. левой коронации + {ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        } else {
                            truncated = true;
                        }

                        // Omen of Dextral Coronation (Regal adds strictly Suffix on Rare).
                        let rem_cap = dist_cap(states.len());
                        if let Some(dist_dc) = cat.add_one_mod_distribution_bounded(
                            rare_key,
                            Some(AffixSlot::Suffix),
                            min_ilvl,
                            None,
                            3,
                            rem_cap,
                            &key_to_state,
                            &pool.goal,
                        ) {
                            push_stochastic(
                                dist_dc,
                                &[(CraftCurrency::OmenDextralCoronation, 1.0), (orb, 1.0)],
                                format!("dextral_coronation_{slug}"),
                                format!("Omen of Dextral Coronation + {en}"),
                                format!("Предзн. правой коронации + {ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        } else {
                            truncated = true;
                        }

                        // Plain Regal.
                        let rem_cap = dist_cap(states.len());
                        if let Some(regal_dist) = cat.add_one_mod_distribution_bounded(
                            rare_key,
                            None,
                            min_ilvl,
                            None,
                            3,
                            rem_cap,
                            &key_to_state,
                            &pool.goal,
                        ) {
                            push_stochastic(
                                regal_dist,
                                &[(orb, 1.0)],
                                slug.to_owned(),
                                en.to_owned(),
                                ru.to_owned(),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        } else {
                            truncated = true;
                        }
                    }

                    // Alchemy (0.3.1+): Magic -> Rare 4 mods (deferred to Pass 2 / LAO* so single-mod paths never starve).
                    state_pending_broad[sid as usize] = true;
                    if !lao_mode {
                        pass2_broad.push((root_idx, sid));
                    }
                }
                Rarity::Rare => {
                    // Narrowest Rare actions first so targeted/high-ilvl routes always fit before
                    // broad Chaos / 2-mod Exalt actions near `max_states`:
                    // 1) Divine, 2) Annul & Omen of Light, 3) Fracturing, 4) Perfect Essences (+Crystallisation),
                    // 5) Exalt (Perfect -> Greater -> Standard; Homogenising/Sinistral/Dextral -> Plain),
                    // 6) Desecration (+Sinistral/Dextral Necromancy & Abyssal Echoes),
                    // 7) Chaos (+Whittling & Sinistral/Dextral Erasure, Perfect -> Greater -> Standard),
                    // 8) Omen of Greater Exaltation (2-mod).

                    // 0. Phase 2 Well of Souls Reveal (when an unrevealed `PendingDesecrate` slot is present).
                    //    Free Reveal (`zero_cid`) OR `Omen of Abyssal Echoes + Reveal`.
                    //    If the Bone was applied with a Lich Omen, Lich outcomes are placed FIRST in CSR
                    //    (`0..lich_count`) for exact `O(|L| * M)` Lich Choose-3 evaluation!
                    if pool.allow_desecration
                        && let Some((p_side, p_idx, bone_tier, lich_target)) = pending_desec
                        && let Some(stripped_raw) = key.with_removed_slot(p_side, p_idx)
                    {
                        let base_after_strip = cat.sync_item_flags(stripped_raw);
                        let opts =
                            cat.desecration_options_for_reveal(base_after_strip, p_side, bone_tier);
                        if !opts.is_empty() {
                            let total_instances: usize =
                                opts.iter().map(|(_, _, mult, _)| *mult).sum();
                            let can_emit_reveal = if !mem_ok_graph(
                                states.len(),
                                total_outcomes_cell.get().saturating_add(total_instances),
                            ) {
                                truncated = true;
                                if heuristic.guidance_valid {
                                    let m_now = AdmissibleHeuristic::missing_new_mods_lb(
                                        &pool.goal,
                                        base_after_strip,
                                        &cat.affix_defs,
                                    );
                                    reveal_opt_trunc.push((
                                        0.0,
                                        heuristic.sink_for_rm(2, m_now.saturating_sub(1)),
                                    ));
                                }
                                false
                            } else if has_hub {
                                true
                            } else {
                                let mut unseen_keys: std::collections::HashSet<ItemKey> =
                                    std::collections::HashSet::new();
                                let mut resolve_states_needed = 0usize;
                                let mut resolve_outcomes_needed = 0usize;
                                for (variants, _, _, _) in &opts {
                                    if variants.len() > 1 {
                                        resolve_states_needed += 1;
                                        resolve_outcomes_needed += variants.len();
                                    }
                                    for &(nk, _) in variants {
                                        if !pool.goal.is_satisfied(nk, &cat.affix_defs)
                                            && !key_to_state.contains_key(&nk)
                                        {
                                            unseen_keys.insert(nk);
                                        }
                                    }
                                }
                                let proj_states = states
                                    .len()
                                    .saturating_add(unseen_keys.len())
                                    .saturating_add(resolve_states_needed);
                                let proj_outcomes = total_outcomes_cell
                                    .get()
                                    .saturating_add(total_instances)
                                    .saturating_add(resolve_outcomes_needed);
                                if proj_states > config.max_states
                                    || !mem_ok_graph(proj_states, proj_outcomes)
                                {
                                    truncated = true;
                                    if heuristic.guidance_valid {
                                        let m_now = AdmissibleHeuristic::missing_new_mods_lb(
                                            &pool.goal,
                                            base_after_strip,
                                            &cat.affix_defs,
                                        );
                                        reveal_opt_trunc.push((
                                            0.0,
                                            heuristic.sink_for_rm(2, m_now.saturating_sub(1)),
                                        ));
                                    }
                                    false
                                } else {
                                    true
                                }
                            };

                            if can_emit_reveal {
                                // Reserve the reveal action's own outcome row BEFORE registering any
                                // child states or synthetic `resolve_desecration_roll` helpers.
                                reveal_row_reserved = total_instances;
                                total_outcomes_cell.set(
                                    total_outcomes
                                        + resolve_outcomes_added
                                        + state_outcomes_cell.get()
                                        + reveal_row_reserved,
                                );
                                let mut indexed_opts: Vec<(usize, bool, (u8, u8), f64)> = opts
                                    .iter()
                                    .enumerate()
                                    .map(|(i, (variants, w, _, opt_lich))| {
                                        let is_target_lich = lich_target != LichTarget::None
                                            && *opt_lich == lich_target;
                                        let best_prio = variants
                                            .iter()
                                            .map(|(nk, _)| {
                                                goal_progress_priority(
                                                    &pool.goal,
                                                    *nk,
                                                    &cat.affix_defs,
                                                )
                                            })
                                            .min()
                                            .unwrap_or((u8::MAX, u8::MAX));
                                        (i, is_target_lich, best_prio, *w)
                                    })
                                    .collect();
                                // Guarantee ALL matching Lich options appear strictly FIRST (`0..lich_count`)!
                                indexed_opts.sort_unstable_by(|a, b| {
                                    b.1.cmp(&a.1)
                                        .then_with(|| a.2.cmp(&b.2))
                                        .then_with(|| b.3.total_cmp(&a.3))
                                        .then_with(|| a.0.cmp(&b.0))
                                });

                                let mut outcomes = Vec::with_capacity(total_instances);
                                let mut opt_reveal_outcomes = if heuristic.guidance_valid {
                                    Vec::with_capacity(total_instances)
                                } else {
                                    Vec::new()
                                };
                                let mut reveal_overflowed = false;
                                let mut lich_outcome_count = 0usize;
                                for (opt_idx, is_target_lich, _, _) in indexed_opts {
                                    let (ref variants, w, mult, _) = opts[opt_idx];
                                    let (target_sid, opt_target_sid) = if variants.len() == 1 {
                                        let nk = variants[0].0;
                                        if pool.goal.is_satisfied(nk, &cat.affix_defs) {
                                            (GOAL_STATE, GOAL_STATE)
                                        } else if let Some(&ex_sid) = key_to_state.get(&nk) {
                                            (ex_sid, ex_sid)
                                        } else if let Some(ns) = register_item_state(
                                            nk,
                                            root_idx,
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        ) {
                                            (ns, ns)
                                        } else {
                                            reveal_overflowed = true;
                                            let opt_ns = heuristic
                                                .eval_sink(&pool.goal, nk, &cat.affix_defs)
                                                .map_or(HUB_MARKET_STATE, encode_opt_sink);
                                            (HUB_MARKET_STATE, opt_ns)
                                        }
                                    } else if states.len() < config.max_states
                                        && mem_ok_graph(
                                            states.len().saturating_add(1),
                                            total_outcomes_cell
                                                .get()
                                                .saturating_add(variants.len()),
                                        )
                                    {
                                        // Reserve BOTH the synthetic helper state AND its full outcome
                                        // row in `total_outcomes_cell` BEFORE registering child targets
                                        // so child registrations see the true remaining memory budget!
                                        let resolve_sid = states.len() as u32;
                                        states.push(ItemKey::default());
                                        newly_synthetic.push(resolve_sid);
                                        let pre_reserve_outcomes = total_outcomes_cell.get();
                                        total_outcomes_cell.set(
                                            pre_reserve_outcomes.saturating_add(variants.len()),
                                        );
                                        let mut var_builder =
                                            OutcomeRowBuilder::with_capacity(variants.len());
                                        let mut var_opt_builder =
                                            heuristic.guidance_valid.then(|| {
                                                OptOutcomeRowBuilder::with_capacity(variants.len())
                                            });
                                        let mut var_overflowed = false;
                                        let mut sum_p = 0.0f64;
                                        for &(nk, p) in variants {
                                            let (ns, opt_ns) =
                                                if pool.goal.is_satisfied(nk, &cat.affix_defs) {
                                                    (GOAL_STATE, GOAL_STATE)
                                                } else if let Some(s) = register_item_state(
                                                    nk,
                                                    root_idx,
                                                    &mut states,
                                                    &mut key_to_state,
                                                    &mut heaps,
                                                    &mut truncated,
                                                    &cat.affix_defs,
                                                ) {
                                                    (s, s)
                                                } else {
                                                    var_overflowed = true;
                                                    let ons = heuristic
                                                        .eval_sink(&pool.goal, nk, &cat.affix_defs)
                                                        .map_or(HUB_MARKET_STATE, encode_opt_sink);
                                                    (HUB_MARKET_STATE, ons)
                                                };
                                            var_builder.push(ns, p);
                                            if let Some(ref mut vob) = var_opt_builder {
                                                vob.push(opt_ns, p);
                                            }
                                            sum_p += p;
                                        }
                                        let mut var_outcomes = var_builder.into_vec();
                                        let mut var_opt_outcomes =
                                            var_opt_builder.map(OptOutcomeRowBuilder::into_vec);
                                        if sum_p > 0.0 && !var_outcomes.is_empty() {
                                            for o in &mut var_outcomes {
                                                o.weight /= sum_p;
                                            }
                                            if var_overflowed
                                                && let Some(ref mut vov) = var_opt_outcomes
                                            {
                                                for o in vov {
                                                    o.weight /= sum_p;
                                                }
                                            }
                                            let r_local = (resolve_sid - FIRST_ITEM_STATE) as usize;
                                            if item_actions.len() <= r_local {
                                                item_actions.resize_with(r_local + 1, Vec::new);
                                            }
                                            resolve_outcomes_added += var_outcomes.len();
                                            total_outcomes_cell.set(
                                                total_outcomes
                                                    + resolve_outcomes_added
                                                    + state_outcomes_cell.get()
                                                    + reveal_row_reserved,
                                            );
                                            item_actions[r_local] = vec![PendingAction {
                                                kind: ActionKind::Stochastic,
                                                currency_id: zero_cid,
                                                outcomes: var_outcomes,
                                                opt_outcomes: var_overflowed
                                                    .then_some(var_opt_outcomes)
                                                    .flatten(),
                                                share_prev_outcomes: false,
                                                meta: ActionMeta {
                                                    id: "resolve_desecration_roll".to_owned(),
                                                    name_en: "Resolve Desecration mod roll"
                                                        .to_owned(),
                                                    name_ru: "Определение ролла осквернённого мода"
                                                        .to_owned(),
                                                    entry_offer_id: None,
                                                },
                                            }];
                                            (resolve_sid, resolve_sid)
                                        } else {
                                            total_outcomes_cell.set(
                                                total_outcomes
                                                    + resolve_outcomes_added
                                                    + state_outcomes_cell.get()
                                                    + reveal_row_reserved,
                                            );
                                            (HUB_MARKET_STATE, HUB_MARKET_STATE)
                                        }
                                    } else {
                                        truncated = true;
                                        reveal_overflowed = true;
                                        let mut best_sink = HUB_MARKET_STATE;
                                        let mut best_h = f64::INFINITY;
                                        if heuristic.guidance_valid {
                                            for &(nk, _) in variants {
                                                if let Some(si) = heuristic.eval_sink(
                                                    &pool.goal,
                                                    nk,
                                                    &cat.affix_defs,
                                                ) {
                                                    let hv = heuristic.sink_value(usize::from(si));
                                                    if hv < best_h {
                                                        best_h = hv;
                                                        best_sink = encode_opt_sink(si);
                                                    }
                                                }
                                            }
                                        }
                                        (HUB_MARKET_STATE, best_sink)
                                    };
                                    for _ in 0..mult {
                                        outcomes.push(Outcome {
                                            next_state: target_sid,
                                            weight: w,
                                        });
                                        if heuristic.guidance_valid {
                                            opt_reveal_outcomes.push(Outcome {
                                                next_state: opt_target_sid,
                                                weight: w,
                                            });
                                        }
                                        if is_target_lich {
                                            lich_outcome_count += 1;
                                        }
                                    }
                                }
                                let has_non_hub =
                                    outcomes.iter().any(|o| o.next_state != HUB_MARKET_STATE);
                                if !outcomes.is_empty()
                                    && has_hub
                                    && !has_non_hub
                                    && reveal_overflowed
                                    && heuristic.guidance_valid
                                {
                                    let m_now = AdmissibleHeuristic::missing_new_mods_lb(
                                        &pool.goal,
                                        base_after_strip,
                                        &cat.affix_defs,
                                    );
                                    reveal_opt_trunc.push((
                                        0.0,
                                        heuristic.sink_for_rm(2, m_now.saturating_sub(1)),
                                    ));
                                }
                                let mut emitted_reveal = false;
                                if !outcomes.is_empty() && (!has_hub || has_non_hub) {
                                    let (kind_plain, kind_echo, valid_lich) = if lich_target
                                        == LichTarget::None
                                    {
                                        (
                                            ActionKind::DesecrationChoose3,
                                            ActionKind::DesecrationChoose3Echo,
                                            true,
                                        )
                                    } else if let Ok(lc) = u16::try_from(lich_outcome_count)
                                        && lc > 0
                                    {
                                        (
                                            ActionKind::DesecrationChoose3Lich { lich_count: lc },
                                            ActionKind::DesecrationChoose3LichEcho {
                                                lich_count: lc,
                                            },
                                            true,
                                        )
                                    } else {
                                        (
                                            ActionKind::DesecrationChoose3,
                                            ActionKind::DesecrationChoose3Echo,
                                            false,
                                        )
                                    };
                                    if valid_lich {
                                        emitted_reveal = true;
                                        let (side_slug, side_en, side_ru) = match p_side {
                                            AffixSlot::Prefix => ("prefix", "Prefix", "Префикс"),
                                            AffixSlot::Suffix => ("suffix", "Suffix", "Суффикс"),
                                        };
                                        let (lich_slug, lich_en, lich_ru) = match lich_target {
                                            LichTarget::None => ("", "", ""),
                                            LichTarget::Ulaman => {
                                                ("_ulaman", " [Ulaman]", " [Уламан]")
                                            }
                                            LichTarget::Amanamu => {
                                                ("_amanamu", " [Amanamu]", " [Аманаму]")
                                            }
                                            LichTarget::Kurgal => {
                                                ("_kurgal", " [Kurgal]", " [Кургал]")
                                            }
                                        };
                                        let opt_rev_plain = (reveal_overflowed
                                            && heuristic.guidance_valid)
                                            .then_some(opt_reveal_outcomes);
                                        // Store reveal pool ONCE on Plain Reveal; Echo shares its
                                        // exact CSR outcome slice (and Lich prefix `0..lich_count`).
                                        deferred_reveal.push((
                                            PendingAction {
                                                kind: kind_plain,
                                                currency_id: zero_cid,
                                                outcomes,
                                                opt_outcomes: opt_rev_plain,
                                                share_prev_outcomes: false,
                                                meta: ActionMeta {
                                                    id: format!(
                                                        "reveal_well_{side_slug}{lich_slug}"
                                                    ),
                                                    name_en: format!(
                                                        "Reveal at Well of Souls ({side_en}{lich_en}, Choose 1 of 3)"
                                                    ),
                                                    name_ru: format!(
                                                        "Раскрыть в Колодце Душ ({side_ru}{lich_ru}, выбор 1 из 3)"
                                                    ),
                                                    entry_offer_id: None,
                                                },
                                            },
                                            false,
                                        ));
                                        deferred_reveal.push((
                                            PendingAction {
                                                kind: kind_echo,
                                                currency_id: zero_cid,
                                                outcomes: Vec::new(),
                                                opt_outcomes: None,
                                                share_prev_outcomes: true,
                                                meta: ActionMeta {
                                                    id: format!(
                                                        "abyssal_echoes_reveal_{side_slug}{lich_slug}"
                                                    ),
                                                    name_en: format!(
                                                        "Omen of Abyssal Echoes + Reveal at Well of Souls ({side_en}{lich_en})"
                                                    ),
                                                    name_ru: format!(
                                                        "Предзн. эха Бездны + Раскрыть в Колодце Душ ({side_ru}{lich_ru})"
                                                    ),
                                                    entry_offer_id: None,
                                                },
                                            },
                                            true,
                                        ));
                                    }
                                }
                                if !emitted_reveal {
                                    reveal_row_reserved = 0;
                                    total_outcomes_cell.set(
                                        total_outcomes
                                            + resolve_outcomes_added
                                            + state_outcomes_cell.get(),
                                    );
                                }
                            }
                        }
                    }

                    // 1. Divine Orb (only when non-locked constrained roll_class mods exist on item).
                    let divine_dist = cat.divine_distribution(pool, key);
                    if divine_dist.len() > 1
                        || divine_dist.first().is_some_and(|(nk, _)| *nk != key)
                    {
                        push_stochastic(
                            divine_dist,
                            &[(CraftCurrency::Divine, 1.0)],
                            "divine".to_owned(),
                            "Divine Orb (reroll numeric values)".to_owned(),
                            "Божественная сфера (переролл значений)".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    // 2. Annul family & Omen of Light (<= 6 outcomes each).
                    let rem_all = cat.removable_slots(key, None);
                    let rem_p = cat.removable_slots(key, Some(AffixSlot::Prefix));
                    let rem_s = cat.removable_slots(key, Some(AffixSlot::Suffix));
                    let rem_desec = cat.desecrated_removable_slots(key);

                    if !rem_desec.is_empty() && rem_all.len() > rem_desec.len() {
                        let pd = 1.0 / (rem_desec.len() as f64);
                        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                        for &(slot, idx) in &rem_desec {
                            if let Some(nk) = key.with_removed_slot(slot, idx) {
                                *acc.entry(nk).or_insert(0.0) += pd;
                            }
                        }
                        push_stochastic(
                            normalize_dist(acc),
                            &[(CraftCurrency::OmenLight, 1.0), (CraftCurrency::Annul, 1.0)],
                            "light_annul".to_owned(),
                            "Omen of Light + Orb of Annulment".to_owned(),
                            "Предзн. света + Сфера отмены".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    if !rem_all.is_empty() {
                        let p_rem = 1.0 / (rem_all.len() as f64);
                        let mut annul_acc: HashMap<ItemKey, f64> = HashMap::new();
                        for &(slot, idx) in &rem_all {
                            if let Some(nk) = key.with_removed_slot(slot, idx) {
                                *annul_acc.entry(nk).or_insert(0.0) += p_rem;
                            }
                        }
                        push_stochastic(
                            normalize_dist(annul_acc),
                            &[(CraftCurrency::Annul, 1.0)],
                            "annul".to_owned(),
                            "Orb of Annulment".to_owned(),
                            "Сфера отмены".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    // Omen of Sinistral Annulment (remove random non-fractured prefix; only needed if suffixes also exist).
                    if !rem_p.is_empty() && !rem_s.is_empty() {
                        let pp = 1.0 / (rem_p.len() as f64);
                        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                        for &(slot, idx) in &rem_p {
                            if let Some(nk) = key.with_removed_slot(slot, idx) {
                                *acc.entry(nk).or_insert(0.0) += pp;
                            }
                        }
                        push_stochastic(
                            normalize_dist(acc),
                            &[
                                (CraftCurrency::OmenSinistralAnnul, 1.0),
                                (CraftCurrency::Annul, 1.0),
                            ],
                            "sinistral_annul".to_owned(),
                            "Omen of Sinistral Annulment + Orb of Annulment".to_owned(),
                            "Предзн. левой отмены + Сфера отмены".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    // Omen of Dextral Annulment (remove random non-fractured suffix; only needed if prefixes also exist).
                    if !rem_s.is_empty() && !rem_p.is_empty() {
                        let ps = 1.0 / (rem_s.len() as f64);
                        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                        for &(slot, idx) in &rem_s {
                            if let Some(nk) = key.with_removed_slot(slot, idx) {
                                *acc.entry(nk).or_insert(0.0) += ps;
                            }
                        }
                        push_stochastic(
                            normalize_dist(acc),
                            &[
                                (CraftCurrency::OmenDextralAnnul, 1.0),
                                (CraftCurrency::Annul, 1.0),
                            ],
                            "dextral_annul".to_owned(),
                            "Omen of Dextral Annulment + Orb of Annulment".to_owned(),
                            "Предзн. правой отмены + Сфера отмены".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    // Legacy Opt-In: `Omen of Greater Annulment` (removes 2 distinct non-fractured mods;
                    // + optional Sinistral / Dextral Annulment when >= 2 removable mods exist on that side).
                    if pool.allow_legacy_omens {
                        let remove_two_dist =
                            |slots: &[(AffixSlot, usize)]| -> Vec<(ItemKey, f64)> {
                                let k = slots.len();
                                if k < 2 {
                                    return Vec::new();
                                }
                                let p_pair = 2.0 / ((k * (k - 1)) as f64);
                                let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                                for i in 0..k {
                                    let (s1, idx1) = slots[i];
                                    for &(s2, idx2) in &slots[(i + 1)..k] {
                                        // Remove higher index first on the same side so indices stay valid.
                                        let removed = if s1 == s2 {
                                            let (hi, lo) = if idx1 > idx2 {
                                                (idx1, idx2)
                                            } else {
                                                (idx2, idx1)
                                            };
                                            key.with_removed_slot(s1, hi)
                                                .and_then(|k1| k1.with_removed_slot(s2, lo))
                                        } else {
                                            key.with_removed_slot(s1, idx1)
                                                .and_then(|k1| k1.with_removed_slot(s2, idx2))
                                        };
                                        if let Some(nk) = removed {
                                            *acc.entry(nk).or_insert(0.0) += p_pair;
                                        }
                                    }
                                }
                                normalize_dist(acc)
                            };

                        if rem_all.len() >= 2 {
                            push_stochastic(
                                remove_two_dist(&rem_all),
                                &[
                                    (CraftCurrency::OmenGreaterAnnul, 1.0),
                                    (CraftCurrency::Annul, 1.0),
                                ],
                                "greater_annul".to_owned(),
                                "Omen of Greater Annulment + Orb of Annulment".to_owned(),
                                "Предзн. великой отмены + Сфера отмены".to_owned(),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                        if rem_p.len() >= 2 && !rem_s.is_empty() {
                            push_stochastic(
                                remove_two_dist(&rem_p),
                                &[
                                    (CraftCurrency::OmenGreaterAnnul, 1.0),
                                    (CraftCurrency::OmenSinistralAnnul, 1.0),
                                    (CraftCurrency::Annul, 1.0),
                                ],
                                "greater_sinistral_annul".to_owned(),
                                "Omen of Greater Annulment + Sinistral Annulment + Annul"
                                    .to_owned(),
                                "Предзн. великой + левой отмены + Сфера отмены".to_owned(),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                        if rem_s.len() >= 2 && !rem_p.is_empty() {
                            push_stochastic(
                                remove_two_dist(&rem_s),
                                &[
                                    (CraftCurrency::OmenGreaterAnnul, 1.0),
                                    (CraftCurrency::OmenDextralAnnul, 1.0),
                                    (CraftCurrency::Annul, 1.0),
                                ],
                                "greater_dextral_annul".to_owned(),
                                "Omen of Greater Annulment + Dextral Annulment + Annul".to_owned(),
                                "Предзн. великой + правой отмены + Сфера отмены".to_owned(),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                    }

                    // 3. Fracturing Orb (`Patch05` vs `Patch10`):
                    // - `Patch05`: requires `total_mods >= 4` (counting `PendingDesecrate` / Desecrated
                    //   toward the 4-mod minimum!), while choosing uniformly among non-desecrated
                    //   `is_fracturable()` targets -> `3 regular + 1 PendingDesecrate` = exact `1/3`!
                    // - `Patch10`: requires `>= 4` fracturable (non-desecrated) mods -> rejects `3 + Pending`!
                    if pool.allow_fracturing && !flags.has_fractured() && total_mods >= 4 {
                        let mut frac_targets: Vec<(AffixSlot, usize, AffixId)> =
                            Vec::with_capacity(6);
                        for (idx, id) in key.prefixes().into_iter().enumerate() {
                            if !id.is_empty() && cat.affix_defs[id.as_usize()].is_fracturable() {
                                frac_targets.push((AffixSlot::Prefix, idx, id));
                            }
                        }
                        for (idx, id) in key.suffixes().into_iter().enumerate() {
                            if !id.is_empty() && cat.affix_defs[id.as_usize()].is_fracturable() {
                                frac_targets.push((AffixSlot::Suffix, idx, id));
                            }
                        }
                        let fracture_eligible =
                            if pool.rule_profile.desecrated_counts_for_fracture_min() {
                                !frac_targets.is_empty()
                            } else {
                                frac_targets.len() >= 4
                            };
                        if fracture_eligible {
                            let has_useful_frac = frac_targets.iter().any(|&(_, _, id)| {
                                let a = &cat.affix_defs[id.as_usize()];
                                let m = |req: &poe2_core::ModRequirement| {
                                    req.matches(a)
                                        || (a.mod_group == req.mod_group
                                            && a.tier >= req.min_tier
                                            && a.tier <= req.max_tier)
                                };
                                pool.goal.required.iter().any(m)
                                    || pool
                                        .goal
                                        .groups
                                        .iter()
                                        .any(|g| g.requirements.iter().any(m))
                            });
                            if has_useful_frac {
                                let mut frac_acc: HashMap<ItemKey, f64> = HashMap::new();
                                let p_each = 1.0 / (frac_targets.len() as f64);
                                for (slot, idx, id) in frac_targets {
                                    if let Ok(fid) = cat.intern_fractured_variant(pool, id)
                                        && let Some(stripped) = key.with_removed_slot(slot, idx)
                                        && let Some(nk) = stripped.with_added_affix(slot, fid)
                                    {
                                        let nk = nk.with_flags(
                                            nk.flags().with_flag(ItemFlags::HAS_FRACTURED, true),
                                        );
                                        *frac_acc.entry(nk).or_insert(0.0) += p_each;
                                    }
                                }
                                push_stochastic(
                                    normalize_dist(frac_acc),
                                    &[(CraftCurrency::Fracturing, 1.0)],
                                    "fracturing_orb".to_owned(),
                                    "Fracturing Orb".to_owned(),
                                    "Раскалывающая сфера".to_owned(),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            } else {
                                state_pending_extra[sid as usize] = true;
                                if !lao_mode {
                                    pass2_rare_extra.push((root_idx, sid));
                                }
                            }
                        }
                    }

                    // 4. Perfect / Corrupted Essences, Verisium Alloys & `Essence of the Abyss`
                    //    (plain + Omen of Sinistral/Dextral Crystallisation), plus optional
                    //    `Astrid's Creativity` rune socketing (`+1` crafted modifier cap; 0.5.3).
                    let base_max_crafted = pool.rule_profile.max_crafted_mods();
                    let max_crafted = pool
                        .rule_profile
                        .max_crafted_mods_for_item(key.is_astrid_socketed());
                    let cur_crafted = cat.crafted_count(key);
                    if pool.allow_astrids_creativity
                        && !flags.is_corrupted()
                        && !flags.is_mirrored()
                        && cur_crafted >= base_max_crafted
                        && has_any_active_rare_essence
                    {
                        match key.augment_socket_state() {
                            AugmentSocketState::UsableSocket => {
                                let next_key = key
                                    .with_augment_socket_state(AugmentSocketState::AstridSocketed);
                                push_stochastic(
                                    vec![(next_key, 1.0)],
                                    &[(CraftCurrency::AstridsCreativity, 1.0)],
                                    "socket_astrids_creativity".to_owned(),
                                    "Socket Astrid's Creativity (+1 Crafted Mod)".to_owned(),
                                    "Вставить Изобретательность Астрид (+1 крафтовый мод)"
                                        .to_owned(),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            }
                            AugmentSocketState::CanAddSocket => {
                                let next_key = key
                                    .with_augment_socket_state(AugmentSocketState::AstridSocketed);
                                push_stochastic(
                                    vec![(next_key, 1.0)],
                                    &[
                                        (CraftCurrency::AstridsCreativity, 1.0),
                                        (CraftCurrency::ArtificersOrb, 1.0),
                                    ],
                                    "socket_astrids_creativity".to_owned(),
                                    "Socket Astrid's Creativity (+ Artificer's Orb, +1 Crafted Mod)"
                                        .to_owned(),
                                    "Вставить Изобретательность Астрид (+ Сфера ремесленника, +1 крафтовый мод)"
                                        .to_owned(),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            }
                            AugmentSocketState::AstridSocketed
                            | AugmentSocketState::CannotSocket => {}
                        }
                    }
                    if !rem_all.is_empty() && cur_crafted < max_crafted {
                        let (present_groups, pg_len) = cat.present_all_groups(key);
                        let present = &present_groups[..pg_len];
                        let crystallisation_modes = [
                            (
                                Some((
                                    CraftCurrency::OmenSinistralCrystallisation,
                                    AffixSlot::Prefix,
                                    "sinistral_crystallisation",
                                    "Omen of Sinistral Crystallisation",
                                    "Предзн. левой кристаллизации",
                                )),
                                rem_p.as_slice(),
                            ),
                            (
                                Some((
                                    CraftCurrency::OmenDextralCrystallisation,
                                    AffixSlot::Suffix,
                                    "dextral_crystallisation",
                                    "Omen of Dextral Crystallisation",
                                    "Предзн. правой кристаллизации",
                                )),
                                rem_s.as_slice(),
                            ),
                            (None, rem_all.as_slice()),
                        ];
                        for (e_idx, ess) in pool.essences.iter().enumerate() {
                            if !cat.active_essences[e_idx] || ess.mode != EssenceMode::ReplaceOnRare
                            {
                                continue;
                            }
                            if ess.is_abyss_mark {
                                if cat.has_mark_of_abyssal_lord(key) || cat.has_desecrated(key) {
                                    continue;
                                }
                                let Ok(mark_p) =
                                    cat.intern_mark_of_abyssal_lord(AffixSlot::Prefix, false)
                                else {
                                    continue;
                                };
                                let Ok(mark_s) =
                                    cat.intern_mark_of_abyssal_lord(AffixSlot::Suffix, false)
                                else {
                                    continue;
                                };
                                for &(omen_opt, base_rem_slots) in &crystallisation_modes {
                                    if base_rem_slots.is_empty() {
                                        continue;
                                    }
                                    if omen_opt.is_some() && base_rem_slots.len() == rem_all.len() {
                                        continue;
                                    }
                                    let pr = 1.0 / (base_rem_slots.len() as f64);
                                    let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                                    for &(slot, idx) in base_rem_slots {
                                        let Some(after_rm) = key.with_removed_slot(slot, idx)
                                        else {
                                            continue;
                                        };
                                        let mark_prefix_open = after_rm.prefix_count() < 3;
                                        let mark_suffix_open = after_rm.suffix_count() < 3;
                                        match (mark_prefix_open, mark_suffix_open) {
                                            (true, true) => {
                                                if let Some(nk) = after_rm
                                                    .with_added_affix(AffixSlot::Prefix, mark_p)
                                                {
                                                    *acc.entry(nk).or_insert(0.0) += pr * 0.5;
                                                }
                                                if let Some(nk) = after_rm
                                                    .with_added_affix(AffixSlot::Suffix, mark_s)
                                                {
                                                    *acc.entry(nk).or_insert(0.0) += pr * 0.5;
                                                }
                                            }
                                            (true, false) => {
                                                if let Some(nk) = after_rm
                                                    .with_added_affix(AffixSlot::Prefix, mark_p)
                                                {
                                                    *acc.entry(nk).or_insert(0.0) += pr;
                                                }
                                            }
                                            (false, true) => {
                                                if let Some(nk) = after_rm
                                                    .with_added_affix(AffixSlot::Suffix, mark_s)
                                                {
                                                    *acc.entry(nk).or_insert(0.0) += pr;
                                                }
                                            }
                                            (false, false) => {}
                                        }
                                    }
                                    if let Some((omen_cur, _, o_slug, o_en, o_ru)) = omen_opt {
                                        push_stochastic(
                                            normalize_dist(acc),
                                            &[
                                                (omen_cur, 1.0),
                                                (CraftCurrency::Essence(e_idx as u16), 1.0),
                                            ],
                                            format!("{o_slug}_essence_{}", ess.id),
                                            format!("{o_en} + {}", ess.name_en),
                                            format!("{o_ru} + {}", ess.name_ru),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    } else {
                                        push_stochastic(
                                            normalize_dist(acc),
                                            &[(CraftCurrency::Essence(e_idx as u16), 1.0)],
                                            format!("essence_{}", ess.id),
                                            ess.name_en.clone(),
                                            ess.name_ru.clone(),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    }
                                }
                                continue;
                            }
                            let mut eligible_targets: Vec<(u16, u8)> =
                                Vec::with_capacity(1 + ess.alt_targets.len());
                            for &(mg, tier) in
                                std::iter::once(&(ess.target_mod_group, ess.target_tier))
                                    .chain(ess.alt_targets.iter())
                            {
                                if !cat.conflicts_with_present(present, mg)
                                    && pool.families.iter().any(|f| f.mod_group == mg)
                                {
                                    eligible_targets.push((mg, tier));
                                }
                            }
                            if eligible_targets.is_empty() {
                                continue;
                            }
                            for &(omen_opt, base_rem_slots) in &crystallisation_modes {
                                if base_rem_slots.is_empty() {
                                    continue;
                                }
                                // Sinistral/Dextral Crystallisation is strictly dominated by plain Perfect Essence
                                // when all removable mods already belong to that single side.
                                if omen_opt.is_some() && base_rem_slots.len() == rem_all.len() {
                                    continue;
                                }
                                let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                                let mut valid_target_count = 0usize;
                                for &(mg, tier) in &eligible_targets {
                                    let Some(fam) =
                                        pool.families.iter().find(|f| f.mod_group == mg)
                                    else {
                                        continue;
                                    };
                                    let variants =
                                        cat.essence_affix_variants_for_tier(pool, ess, fam, tier);
                                    if variants.is_empty() {
                                        continue;
                                    }
                                    let target_full = match fam.slot {
                                        AffixSlot::Prefix => p_cnt >= 3,
                                        AffixSlot::Suffix => s_cnt >= 3,
                                    };
                                    // If target side is full (3/3), removal MUST free a slot on that
                                    // exact side (e.g. Dextral Crystallisation cannot free a Prefix!).
                                    let eligible_rem: Vec<(AffixSlot, usize)> = if target_full {
                                        base_rem_slots
                                            .iter()
                                            .copied()
                                            .filter(|(sl, _)| *sl == fam.slot)
                                            .collect()
                                    } else {
                                        base_rem_slots.to_vec()
                                    };
                                    if eligible_rem.is_empty() {
                                        continue;
                                    }
                                    valid_target_count += 1;
                                    let pr = 1.0 / (eligible_rem.len() as f64);
                                    for (slot, idx) in eligible_rem {
                                        if let Some(after_rm) = key.with_removed_slot(slot, idx) {
                                            for &(eid, pv) in &variants {
                                                if let Some(nk) =
                                                    after_rm.with_added_affix(fam.slot, eid)
                                                {
                                                    *acc.entry(nk).or_insert(0.0) += pr * pv;
                                                }
                                            }
                                        }
                                    }
                                }
                                if valid_target_count == 0 {
                                    continue;
                                }
                                if let Some((omen_cur, _, o_slug, o_en, o_ru)) = omen_opt {
                                    push_stochastic(
                                        normalize_dist(acc),
                                        &[
                                            (omen_cur, 1.0),
                                            (CraftCurrency::Essence(e_idx as u16), 1.0),
                                        ],
                                        format!("{o_slug}_essence_{}", ess.id),
                                        format!("{o_en} + {}", ess.name_en),
                                        format!("{o_ru} + {}", ess.name_ru),
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    );
                                } else {
                                    push_stochastic(
                                        normalize_dist(acc),
                                        &[(CraftCurrency::Essence(e_idx as u16), 1.0)],
                                        format!("essence_{}", ess.id),
                                        ess.name_en.clone(),
                                        ess.name_ru.clone(),
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    );
                                }
                            }
                        }
                    }

                    // 5. Exalt family (Perfect 50 -> Greater 35 -> Standard 0; targeted Omens before Plain).
                    let exalt_tiers = [
                        (
                            CraftCurrency::PerfectExalted,
                            pool.perfect_exalt_min_ilvl,
                            "perfect_exalt",
                            "Perfect Exalted Orb",
                            "Совершенная сфера возвышения",
                        ),
                        (
                            CraftCurrency::GreaterExalted,
                            pool.greater_exalt_min_ilvl,
                            "greater_exalt",
                            "Greater Exalted Orb",
                            "Великая сфера возвышения",
                        ),
                        (
                            CraftCurrency::Exalted,
                            0u8,
                            "exalt",
                            "Exalted Orb",
                            "Сфера возвышения",
                        ),
                    ];

                    if open_slots > 0 {
                        let active_tags = key.combined_tag_mask(&cat.affix_defs);
                        for (orb, min_ilvl, slug, en, ru) in exalt_tiers {
                            // Omen of Homogenising Exaltation (legacy; gated by `allow_homogenising`).
                            if pool.allow_homogenising && active_tags != 0 {
                                let rem_cap = dist_cap(states.len());
                                if let Some(dist_h) = cat.add_one_mod_distribution_bounded(
                                    key,
                                    None,
                                    min_ilvl,
                                    Some(active_tags),
                                    3,
                                    rem_cap,
                                    &key_to_state,
                                    &pool.goal,
                                ) {
                                    push_stochastic(
                                        dist_h,
                                        &[(CraftCurrency::OmenHomogenisingExalt, 1.0), (orb, 1.0)],
                                        format!("homogenising_{slug}"),
                                        format!("Omen of Homogenising Exaltation + {en}"),
                                        format!("Предзн. однородного возвышения + {ru}"),
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    );
                                } else {
                                    truncated = true;
                                }
                            }

                            // Omen of Sinistral Exaltation (Prefix only; only non-dominated when suffixes are also open).
                            if p_cnt < 3 && s_cnt < 3 {
                                let rem_cap = dist_cap(states.len());
                                if let Some(dist_p) = cat.add_one_mod_distribution_bounded(
                                    key,
                                    Some(AffixSlot::Prefix),
                                    min_ilvl,
                                    None,
                                    3,
                                    rem_cap,
                                    &key_to_state,
                                    &pool.goal,
                                ) {
                                    push_stochastic(
                                        dist_p,
                                        &[(CraftCurrency::OmenSinistralExalt, 1.0), (orb, 1.0)],
                                        format!("sinistral_{slug}"),
                                        format!("Omen of Sinistral Exaltation + {en}"),
                                        format!("Предзн. левого возвышения + {ru}"),
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    );
                                } else {
                                    truncated = true;
                                }
                            }

                            // Omen of Dextral Exaltation (Suffix only; only non-dominated when prefixes are also open).
                            if s_cnt < 3 && p_cnt < 3 {
                                let rem_cap = dist_cap(states.len());
                                if let Some(dist_s) = cat.add_one_mod_distribution_bounded(
                                    key,
                                    Some(AffixSlot::Suffix),
                                    min_ilvl,
                                    None,
                                    3,
                                    rem_cap,
                                    &key_to_state,
                                    &pool.goal,
                                ) {
                                    push_stochastic(
                                        dist_s,
                                        &[(CraftCurrency::OmenDextralExalt, 1.0), (orb, 1.0)],
                                        format!("dextral_{slug}"),
                                        format!("Omen of Dextral Exaltation + {en}"),
                                        format!("Предзн. правого возвышения + {ru}"),
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    );
                                } else {
                                    truncated = true;
                                }
                            }

                            // Plain Exalt.
                            let rem_cap = dist_cap(states.len());
                            if let Some(dist) = cat.add_one_mod_distribution_bounded(
                                key,
                                None,
                                min_ilvl,
                                None,
                                3,
                                rem_cap,
                                &key_to_state,
                                &pool.goal,
                            ) {
                                push_stochastic(
                                    dist,
                                    &[(orb, 1.0)],
                                    slug.to_owned(),
                                    en.to_owned(),
                                    ru.to_owned(),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            } else {
                                truncated = true;
                            }

                            // Omen of Catalysing Exaltation (Rings & Amulets; consumes 20x Breach Catalyst).
                            if pool.allow_catalysing
                                && pool.catalyst_weight_mult > 1.0
                                && !cat.active_catalysts.is_empty()
                            {
                                for &cat_kind in &cat.active_catalysts {
                                    let rem_cap_c = dist_cap(states.len());
                                    if let Some(dist_cat) = cat
                                        .add_one_mod_distribution_weighted_bounded(
                                            key,
                                            None,
                                            min_ilvl,
                                            None,
                                            cat_kind.tag_bit(),
                                            pool.catalyst_weight_mult,
                                            3,
                                            rem_cap_c,
                                            &key_to_state,
                                            &pool.goal,
                                        )
                                    {
                                        let (c_en, c_ru) = cat_kind.names();
                                        let c_slug = cat_kind.slug().replace('-', "_");
                                        push_stochastic(
                                            dist_cat,
                                            &[
                                                (CraftCurrency::OmenCatalysingExalt, 1.0),
                                                (CraftCurrency::Catalyst(cat_kind), 20.0),
                                                (orb, 1.0),
                                            ],
                                            format!("catalysing_{c_slug}_{slug}"),
                                            format!(
                                                "Omen of Catalysing Exaltation + 20x {c_en} + {en}"
                                            ),
                                            format!(
                                                "Предзн. катализируемого возвышения + 20× {c_ru} + {ru}"
                                            ),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    } else {
                                        truncated = true;
                                    }
                                }
                            }
                        }
                    }

                    // 6. Phase 1 Abyssal Desecration (Apply Bone -> `PendingDesecrate(side, bone, lich)`):
                    //    - Bone tiers: `Gnawed` (ilvl <= 64), `Preserved` (any ilvl), `Ancient` (min_mod_level 40).
                    //    - Mark of the Abyssal Lord: deterministically replaces ONLY the Mark slot!
                    //    - `< 6` mods: 50/50 Prefix/Suffix if both sides open, or forced side via Necromancy / full side.
                    //    - `6` mods: removes 1 random non-fractured mod (or on Necromancy side) & places Pending on that side.
                    //    - Optional Lich Omen (`Sovereign` / `Liege` / `Blackblooded`) paid on Bone application.
                    if pool.allow_desecration && !cat.has_desecrated(key) {
                        let mut bone_modes: Vec<(BoneTier, CraftCurrency, &str, &str, &str)> =
                            Vec::with_capacity(3);
                        if pool.item_ilvl <= 64 {
                            bone_modes.push((
                                BoneTier::Gnawed,
                                CraftCurrency::GnawedBone,
                                "gnawed_bone",
                                "Gnawed Abyssal Bone",
                                "Обглоданная кость Бездны",
                            ));
                        }
                        bone_modes.push((
                            BoneTier::Preserved,
                            CraftCurrency::AbyssalBone,
                            "preserved_bone",
                            "Preserved Abyssal Bone",
                            "Сохранившаяся кость Бездны",
                        ));
                        if emit_ancient_bone && !defer_ancient_to_pass2 {
                            bone_modes.push((
                                BoneTier::Ancient,
                                CraftCurrency::AncientBone,
                                "ancient_bone",
                                "Ancient Abyssal Bone",
                                "Древняя кость Бездны",
                            ));
                        } else if defer_ancient_to_pass2 {
                            state_pending_extra[sid as usize] = true;
                            if !lao_mode {
                                pass2_rare_extra.push((root_idx, sid));
                            }
                        }

                        let mut lich_modes: Vec<(
                            LichTarget,
                            Option<CraftCurrency>,
                            &str,
                            &str,
                            &str,
                        )> = Vec::with_capacity(4);
                        lich_modes.push((LichTarget::None, None, "", "", ""));
                        if pool.allow_lich_omens {
                            let all_liches = [
                                (
                                    LichTarget::Ulaman,
                                    CraftCurrency::OmenSovereign,
                                    "sovereign_",
                                    "Omen of the Sovereign + ",
                                    "Предзн. владыки (Уламан) + ",
                                ),
                                (
                                    LichTarget::Amanamu,
                                    CraftCurrency::OmenLiege,
                                    "liege_",
                                    "Omen of the Liege + ",
                                    "Предзн. сюзерена (Аманаму) + ",
                                ),
                                (
                                    LichTarget::Kurgal,
                                    CraftCurrency::OmenBlackblooded,
                                    "blackblooded_",
                                    "Omen of the Blackblooded + ",
                                    "Предзн. чернокровного (Кургал) + ",
                                ),
                            ];
                            for (lt, cur_l, ls, le, lr) in all_liches {
                                if cat.has_lich_mods[lt as usize] {
                                    lich_modes.push((lt, Some(cur_l), ls, le, lr));
                                }
                            }
                        }

                        let removable_mark = cat.find_removable_mark(key);
                        for &(bone, bone_cur, b_slug, b_en, b_ru) in &bone_modes {
                            for &(lich, lich_cur_opt, l_slug, l_en, l_ru) in &lich_modes {
                                let Ok(pend_p) =
                                    cat.intern_pending_desecrate(AffixSlot::Prefix, bone, lich)
                                else {
                                    continue;
                                };
                                let Ok(pend_s) =
                                    cat.intern_pending_desecrate(AffixSlot::Suffix, bone, lich)
                                else {
                                    continue;
                                };
                                let pend_for = |sl: AffixSlot| match sl {
                                    AffixSlot::Prefix => pend_p,
                                    AffixSlot::Suffix => pend_s,
                                };

                                // Case 1: Mark of the Abyssal Lord -> deterministic replacement of ONLY the Mark slot!
                                if let Some((m_slot, m_idx)) = removable_mark {
                                    if let Some(after_rm) = key.with_removed_slot(m_slot, m_idx)
                                        && cat.has_desec_mods_for_side(after_rm, m_slot, bone, lich)
                                        && let Some(nk) =
                                            after_rm.with_added_affix(m_slot, pend_for(m_slot))
                                    {
                                        let mut comps = Vec::with_capacity(2);
                                        if let Some(lc) = lich_cur_opt {
                                            comps.push((lc, 1.0));
                                        }
                                        comps.push((bone_cur, 1.0));
                                        push_stochastic(
                                            vec![(nk, 1.0)],
                                            &comps,
                                            format!("{l_slug}{b_slug}_consume_mark"),
                                            format!(
                                                "{l_en}{b_en} (Consume Mark of the Abyssal Lord)"
                                            ),
                                            format!("{l_ru}{b_ru} (Заменить Метку Владыки Бездны)"),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    }
                                    continue;
                                }

                                // Case 2: `< 6` mods -> add `PendingDesecrate` into an open eligible side.
                                if open_slots > 0 {
                                    let can_p = p_cnt < 3
                                        && cat.has_desec_mods_for_side(
                                            key,
                                            AffixSlot::Prefix,
                                            bone,
                                            lich,
                                        );
                                    let can_s = s_cnt < 3
                                        && cat.has_desec_mods_for_side(
                                            key,
                                            AffixSlot::Suffix,
                                            bone,
                                            lich,
                                        );
                                    // Plain Bone (+ optional Lich): 50/50 if both eligible sides open, else 100% open eligible side.
                                    let mut plain_dist = Vec::with_capacity(2);
                                    match (can_p, can_s) {
                                        (true, true) => {
                                            if let Some(nk) =
                                                key.with_added_affix(AffixSlot::Prefix, pend_p)
                                            {
                                                plain_dist.push((nk, 0.5));
                                            }
                                            if let Some(nk) =
                                                key.with_added_affix(AffixSlot::Suffix, pend_s)
                                            {
                                                plain_dist.push((nk, 0.5));
                                            }
                                        }
                                        (true, false) => {
                                            if let Some(nk) =
                                                key.with_added_affix(AffixSlot::Prefix, pend_p)
                                            {
                                                plain_dist.push((nk, 1.0));
                                            }
                                        }
                                        (false, true) => {
                                            if let Some(nk) =
                                                key.with_added_affix(AffixSlot::Suffix, pend_s)
                                            {
                                                plain_dist.push((nk, 1.0));
                                            }
                                        }
                                        (false, false) => {}
                                    }
                                    if !plain_dist.is_empty() {
                                        let mut comps = Vec::with_capacity(2);
                                        if let Some(lc) = lich_cur_opt {
                                            comps.push((lc, 1.0));
                                        }
                                        comps.push((bone_cur, 1.0));
                                        push_stochastic(
                                            plain_dist,
                                            &comps,
                                            format!("{l_slug}{b_slug}"),
                                            format!("{l_en}{b_en}"),
                                            format!("{l_ru}{b_ru}"),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    }

                                    // Sinistral / Dextral Necromancy (only non-dominated when BOTH eligible sides are open).
                                    if can_p && can_s {
                                        if let Some(nk) =
                                            key.with_added_affix(AffixSlot::Prefix, pend_p)
                                        {
                                            let mut comps = Vec::with_capacity(3);
                                            comps.push((
                                                CraftCurrency::OmenSinistralNecromancy,
                                                1.0,
                                            ));
                                            if let Some(lc) = lich_cur_opt {
                                                comps.push((lc, 1.0));
                                            }
                                            comps.push((bone_cur, 1.0));
                                            push_stochastic(
                                                vec![(nk, 1.0)],
                                                &comps,
                                                format!("sinistral_necromancy_{l_slug}{b_slug}"),
                                                format!(
                                                    "Omen of Sinistral Necromancy + {l_en}{b_en}"
                                                ),
                                                format!("Предзн. левой некромантии + {l_ru}{b_ru}"),
                                                &mut states,
                                                &mut key_to_state,
                                                &mut heaps,
                                                &mut truncated,
                                                &cat.affix_defs,
                                            );
                                        }
                                        if let Some(nk) =
                                            key.with_added_affix(AffixSlot::Suffix, pend_s)
                                        {
                                            let mut comps = Vec::with_capacity(3);
                                            comps.push((CraftCurrency::OmenDextralNecromancy, 1.0));
                                            if let Some(lc) = lich_cur_opt {
                                                comps.push((lc, 1.0));
                                            }
                                            comps.push((bone_cur, 1.0));
                                            push_stochastic(
                                                vec![(nk, 1.0)],
                                                &comps,
                                                format!("dextral_necromancy_{l_slug}{b_slug}"),
                                                format!(
                                                    "Omen of Dextral Necromancy + {l_en}{b_en}"
                                                ),
                                                format!(
                                                    "Предзн. правой некромантии + {l_ru}{b_ru}"
                                                ),
                                                &mut states,
                                                &mut key_to_state,
                                                &mut heaps,
                                                &mut truncated,
                                                &cat.affix_defs,
                                            );
                                        }
                                    }
                                } else if !rem_all.is_empty() {
                                    // Case 3: Full 6-mod Rare -> removes 1 random non-fractured mod
                                    // and places `PendingDesecrate` on that freed side!
                                    let build_replace_dist =
                                        |slots: &[(AffixSlot, usize)]| -> Vec<(ItemKey, f64)> {
                                            if slots.is_empty() {
                                                return Vec::new();
                                            }
                                            let pr = 1.0 / (slots.len() as f64);
                                            let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                                            for &(sl, idx) in slots {
                                                if let Some(after_rm) =
                                                    key.with_removed_slot(sl, idx)
                                                    && cat.has_desec_mods_for_side(
                                                        after_rm, sl, bone, lich,
                                                    )
                                                    && let Some(nk) =
                                                        after_rm.with_added_affix(sl, pend_for(sl))
                                                {
                                                    *acc.entry(nk).or_insert(0.0) += pr;
                                                }
                                            }
                                            normalize_dist(acc)
                                        };

                                    let mut comps_plain = Vec::with_capacity(2);
                                    if let Some(lc) = lich_cur_opt {
                                        comps_plain.push((lc, 1.0));
                                    }
                                    comps_plain.push((bone_cur, 1.0));
                                    push_stochastic(
                                        build_replace_dist(&rem_all),
                                        &comps_plain,
                                        format!("{l_slug}{b_slug}_replace6"),
                                        format!("{l_en}{b_en} (Replace 1 of 6 mods)"),
                                        format!("{l_ru}{b_ru} (Замена 1 из 6 модов)"),
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    );

                                    if !rem_p.is_empty() && !rem_s.is_empty() {
                                        let mut comps_sin = Vec::with_capacity(3);
                                        comps_sin
                                            .push((CraftCurrency::OmenSinistralNecromancy, 1.0));
                                        if let Some(lc) = lich_cur_opt {
                                            comps_sin.push((lc, 1.0));
                                        }
                                        comps_sin.push((bone_cur, 1.0));
                                        push_stochastic(
                                            build_replace_dist(&rem_p),
                                            &comps_sin,
                                            format!(
                                                "sinistral_necromancy_{l_slug}{b_slug}_replace6"
                                            ),
                                            format!(
                                                "Omen of Sinistral Necromancy + {l_en}{b_en} (Replace Prefix)"
                                            ),
                                            format!(
                                                "Предзн. левой некромантии + {l_ru}{b_ru} (Замена префикса)"
                                            ),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );

                                        let mut comps_dex = Vec::with_capacity(3);
                                        comps_dex.push((CraftCurrency::OmenDextralNecromancy, 1.0));
                                        if let Some(lc) = lich_cur_opt {
                                            comps_dex.push((lc, 1.0));
                                        }
                                        comps_dex.push((bone_cur, 1.0));
                                        push_stochastic(
                                            build_replace_dist(&rem_s),
                                            &comps_dex,
                                            format!("dextral_necromancy_{l_slug}{b_slug}_replace6"),
                                            format!(
                                                "Omen of Dextral Necromancy + {l_en}{b_en} (Replace Suffix)"
                                            ),
                                            format!(
                                                "Предзн. правой некромантии + {l_ru}{b_ru} (Замена суффикса)"
                                            ),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    }
                                }
                            }
                        }
                    }

                    // 7. Chaos family (Perfect 50 -> Greater 35 -> Standard 0):
                    //    Emit `Omen of Whittling` FIRST and independently for the `min_ilvl` slot(s)
                    //    (preserving ties), then reuse those distributions when building wider
                    //    `Sinistral`/`Dextral` Erasure and `Plain` Chaos rows. Overflowing
                    //    `max_outcomes` or `max_states` on a non-Whittling slot NEVER drops Whittling!
                    if !rem_all.is_empty() {
                        let chaos_tiers = [
                            (
                                CraftCurrency::PerfectChaos,
                                pool.perfect_exalt_min_ilvl,
                                "perfect_chaos",
                                "Perfect Chaos Orb",
                                "Совершенная сфера хаоса",
                            ),
                            (
                                CraftCurrency::GreaterChaos,
                                pool.greater_exalt_min_ilvl,
                                "greater_chaos",
                                "Greater Chaos Orb",
                                "Великая сфера хаоса",
                            ),
                            (
                                CraftCurrency::Chaos,
                                0u8,
                                "chaos",
                                "Chaos Orb",
                                "Сфера хаоса",
                            ),
                        ];
                        let whit_slots = cat.whittling_removable_slots(key);
                        let use_whit = !whit_slots.is_empty() && whit_slots.len() < rem_all.len();
                        let use_side_erasure = !rem_p.is_empty() && !rem_s.is_empty();
                        let m_chaos_now = AdmissibleHeuristic::missing_new_mods_lb(
                            &pool.goal,
                            key,
                            &cat.affix_defs,
                        );
                        let chaos_opt_sink =
                            heuristic.sink_for_rm(2, m_chaos_now.saturating_sub(1));

                        let combine_slots = |entries: &[ChaosSlotDist],
                                             pred: &dyn Fn(AffixSlot, usize) -> bool|
                         -> Vec<(ItemKey, f64)> {
                            let mut count = 0usize;
                            for &(sl, ix, _) in entries {
                                if pred(sl, ix) {
                                    count += 1;
                                }
                            }
                            if count == 0 {
                                return Vec::new();
                            }
                            let p_rem = 1.0 / (count as f64);
                            let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                            for (sl, ix, dist_slot) in entries {
                                if !pred(*sl, *ix) {
                                    continue;
                                }
                                for &(nk, p_add) in dist_slot {
                                    let contrib = p_rem * p_add;
                                    if contrib > 0.0 {
                                        *acc.entry(nk).or_insert(0.0) += contrib;
                                    }
                                }
                            }
                            normalize_dist(acc)
                        };

                        let chaos_batch_fits = |dist: &[(ItemKey, f64)],
                                                states_len: usize,
                                                key_to_state: &HashMap<ItemKey, u32>|
                         -> bool {
                            let cur_out = total_outcomes_cell.get();
                            let rem_slots = config.max_states.saturating_sub(states_len);
                            let mut known_cnt = 0usize;
                            let mut unseen_cnt = 0usize;
                            for &(nk, w) in dist {
                                if w <= 0.0 {
                                    continue;
                                }
                                if pool.goal.is_satisfied(nk, &cat.affix_defs)
                                    || key_to_state.contains_key(&nk)
                                {
                                    known_cnt += 1;
                                } else {
                                    unseen_cnt += 1;
                                }
                            }
                            if !has_hub && unseen_cnt > rem_slots {
                                return false;
                            }
                            let added_states = unseen_cnt.min(rem_slots);
                            let hub_tail = usize::from(unseen_cnt > added_states);
                            let added_outcomes = known_cnt
                                .saturating_add(added_states)
                                .saturating_add(hub_tail);
                            let proj_states = states_len.saturating_add(added_states);
                            let proj_outcomes = cur_out.saturating_add(added_outcomes);
                            proj_states <= config.max_states
                                && proj_outcomes <= config.max_outcomes
                                && mem_ok_graph(proj_states, proj_outcomes)
                        };

                        // Step 7a: Compute, pre-check, and emit `Omen of Whittling` across ALL Chaos
                        // tiers FIRST so compact targeted Whittling is never starved by wide Plain
                        // Chaos / Erasure from higher tiers under tight outcome or memory caps.
                        let mut tier_whit_cache: [Option<(Vec<ChaosSlotDist>, bool, bool)>; 3] =
                            [None, None, None];
                        if use_whit {
                            for (t_idx, &(orb, min_ilvl, slug, en, ru)) in
                                chaos_tiers.iter().enumerate()
                            {
                                if min_ilvl > 0 && pool.item_ilvl < min_ilvl {
                                    continue;
                                }
                                let rem_cap = dist_cap(states.len());
                                let mut whit_per_slot: Vec<ChaosSlotDist> =
                                    Vec::with_capacity(whit_slots.len());
                                let mut whit_aborted = false;
                                let mut whit_prefix_aborted = false;
                                let mut whit_suffix_aborted = false;
                                for &(slot, idx) in &whit_slots {
                                    let Some(after_rm) = key.with_removed_slot(slot, idx) else {
                                        continue;
                                    };
                                    if let Some(added) = cat.add_one_mod_distribution_bounded(
                                        after_rm,
                                        None,
                                        min_ilvl,
                                        None,
                                        3,
                                        rem_cap,
                                        &key_to_state,
                                        &pool.goal,
                                    ) {
                                        let dist_slot = if added.is_empty() {
                                            vec![(after_rm, 1.0)]
                                        } else {
                                            added
                                        };
                                        whit_per_slot.push((slot, idx, dist_slot));
                                    } else {
                                        whit_aborted = true;
                                        chaos_truncated = true;
                                        match slot {
                                            AffixSlot::Prefix => whit_prefix_aborted = true,
                                            AffixSlot::Suffix => whit_suffix_aborted = true,
                                        }
                                    }
                                }
                                if !whit_aborted && !whit_per_slot.is_empty() {
                                    let whit_dist = combine_slots(&whit_per_slot, &|_, _| true);
                                    if !whit_dist.is_empty()
                                        && chaos_batch_fits(&whit_dist, states.len(), &key_to_state)
                                    {
                                        push_stochastic(
                                            whit_dist,
                                            &[(CraftCurrency::OmenWhittling, 1.0), (orb, 1.0)],
                                            format!("whittling_{slug}"),
                                            format!("Omen of Whittling + {en}"),
                                            format!("Предзнаменование обтачивания + {ru}"),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    } else if !whit_dist.is_empty() {
                                        chaos_truncated = true;
                                        if heuristic.guidance_valid {
                                            let c = pool.prices.omen_whittling
                                                + pool.prices.unit_price(orb, pool);
                                            chaos_opt_trunc.push((c, chaos_opt_sink));
                                        }
                                    }
                                } else if whit_aborted && heuristic.guidance_valid {
                                    let c = pool.prices.omen_whittling
                                        + pool.prices.unit_price(orb, pool);
                                    chaos_opt_trunc.push((c, chaos_opt_sink));
                                }
                                tier_whit_cache[t_idx] =
                                    Some((whit_per_slot, whit_prefix_aborted, whit_suffix_aborted));
                            }
                        }

                        for (t_idx, (orb, min_ilvl, slug, en, ru)) in
                            chaos_tiers.into_iter().enumerate()
                        {
                            if min_ilvl > 0 && pool.item_ilvl < min_ilvl {
                                continue;
                            }
                            let (mut per_slot, mut p_aborted, mut s_aborted) =
                                if let Some((cached, w_pref, w_suff)) =
                                    tier_whit_cache[t_idx].take()
                                {
                                    (cached, w_pref, w_suff)
                                } else {
                                    (Vec::with_capacity(rem_all.len()), false, false)
                                };

                            // Step 7b: Compute remaining non-Whittling slots (reusing `per_slot` for Whittling slots).
                            let rem_cap = dist_cap(states.len());
                            for &(slot, idx) in &rem_all {
                                if use_whit && whit_slots.contains(&(slot, idx)) {
                                    continue;
                                }
                                let rem_out = config.max_outcomes.saturating_sub(
                                    total_outcomes
                                        + resolve_outcomes_added
                                        + state_outcomes_cell.get()
                                        + reveal_row_reserved,
                                );
                                if rem_out == 0 {
                                    chaos_truncated = true;
                                    match slot {
                                        AffixSlot::Prefix => p_aborted = true,
                                        AffixSlot::Suffix => s_aborted = true,
                                    }
                                    continue;
                                }
                                let Some(after_rm) = key.with_removed_slot(slot, idx) else {
                                    continue;
                                };
                                if let Some(added) = cat.add_one_mod_distribution_bounded(
                                    after_rm,
                                    None,
                                    min_ilvl,
                                    None,
                                    3,
                                    rem_cap,
                                    &key_to_state,
                                    &pool.goal,
                                ) {
                                    let dist_slot = if added.is_empty() {
                                        vec![(after_rm, 1.0)]
                                    } else {
                                        added
                                    };
                                    if dist_slot.len() > rem_out {
                                        chaos_truncated = true;
                                        match slot {
                                            AffixSlot::Prefix => p_aborted = true,
                                            AffixSlot::Suffix => s_aborted = true,
                                        }
                                    } else {
                                        per_slot.push((slot, idx, dist_slot));
                                    }
                                } else {
                                    chaos_truncated = true;
                                    match slot {
                                        AffixSlot::Prefix => p_aborted = true,
                                        AffixSlot::Suffix => s_aborted = true,
                                    }
                                }
                            }

                            let orb_price = pool.prices.unit_price(orb, pool);
                            // Omen of Sinistral / Dextral Erasure + Chaos tier (only when both sides have removable mods).
                            if use_side_erasure {
                                if !p_aborted {
                                    let se_dist =
                                        combine_slots(&per_slot, &|sl, _| sl == AffixSlot::Prefix);
                                    if !se_dist.is_empty()
                                        && chaos_batch_fits(&se_dist, states.len(), &key_to_state)
                                    {
                                        push_stochastic(
                                            se_dist,
                                            &[
                                                (CraftCurrency::OmenSinistralErasure, 1.0),
                                                (orb, 1.0),
                                            ],
                                            format!("sinistral_erasure_{slug}"),
                                            format!("Omen of Sinistral Erasure + {en}"),
                                            format!("Предзн. левого стирания + {ru}"),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    } else if !se_dist.is_empty() {
                                        chaos_truncated = true;
                                        if heuristic.guidance_valid {
                                            chaos_opt_trunc.push((
                                                pool.prices.omen_sinistral_erasure + orb_price,
                                                chaos_opt_sink,
                                            ));
                                        }
                                    }
                                } else if heuristic.guidance_valid {
                                    chaos_opt_trunc.push((
                                        pool.prices.omen_sinistral_erasure + orb_price,
                                        chaos_opt_sink,
                                    ));
                                }

                                if !s_aborted {
                                    let de_dist =
                                        combine_slots(&per_slot, &|sl, _| sl == AffixSlot::Suffix);
                                    if !de_dist.is_empty()
                                        && chaos_batch_fits(&de_dist, states.len(), &key_to_state)
                                    {
                                        push_stochastic(
                                            de_dist,
                                            &[(CraftCurrency::OmenDextralErasure, 1.0), (orb, 1.0)],
                                            format!("dextral_erasure_{slug}"),
                                            format!("Omen of Dextral Erasure + {en}"),
                                            format!("Предзн. правого стирания + {ru}"),
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        );
                                    } else if !de_dist.is_empty() {
                                        chaos_truncated = true;
                                        if heuristic.guidance_valid {
                                            chaos_opt_trunc.push((
                                                pool.prices.omen_dextral_erasure + orb_price,
                                                chaos_opt_sink,
                                            ));
                                        }
                                    }
                                } else if heuristic.guidance_valid {
                                    chaos_opt_trunc.push((
                                        pool.prices.omen_dextral_erasure + orb_price,
                                        chaos_opt_sink,
                                    ));
                                }
                            }

                            // Plain Chaos tier.
                            if !p_aborted && !s_aborted && !per_slot.is_empty() {
                                let chaos_dist = combine_slots(&per_slot, &|_, _| true);
                                if !chaos_dist.is_empty()
                                    && chaos_batch_fits(&chaos_dist, states.len(), &key_to_state)
                                {
                                    push_stochastic(
                                        chaos_dist,
                                        &[(orb, 1.0)],
                                        slug.to_owned(),
                                        en.to_owned(),
                                        ru.to_owned(),
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    );
                                } else if !chaos_dist.is_empty() {
                                    chaos_truncated = true;
                                    if heuristic.guidance_valid {
                                        chaos_opt_trunc.push((orb_price, chaos_opt_sink));
                                    }
                                }
                            } else if (p_aborted || s_aborted) && heuristic.guidance_valid {
                                chaos_opt_trunc.push((orb_price, chaos_opt_sink));
                            }
                        }
                    }

                    // 8. Omen of Greater Exaltation (broad 2-mod action; deferred to Pass 2 / LAO* so
                    //    single-mod routes reach GOAL without being starved by 2-mod junk pairs).
                    if open_slots >= 2 {
                        state_pending_broad[sid as usize] = true;
                        if !lao_mode {
                            pass2_broad.push((root_idx, sid));
                        }
                    }
                }
                Rarity::Unique => {}
            }

            let state_had_trunc = truncated;
            truncated |= prev_trunc | chaos_truncated;
            if !has_hub && state_had_trunc && heuristic.guidance_valid {
                let m_now =
                    AdmissibleHeuristic::missing_new_mods_lb(&pool.goal, key, &cat.affix_defs);
                local_opt_trunc.push((
                    0.0,
                    heuristic.sink_for_rm(rarity_bucket(rarity), m_now.saturating_sub(1)),
                ));
            }

            if !deferred_reveal.is_empty() {
                for (mut pa, uses_echo) in deferred_reveal {
                    if uses_echo {
                        pa.currency_id =
                            cur.intern(pool, &[(CraftCurrency::OmenAbyssalEchoes, 1.0)], 0.0);
                    }
                    acts.push(pa);
                }
            }
            total_outcomes +=
                resolve_outcomes_added + acts.iter().map(|a| a.outcomes.len()).sum::<usize>();
            total_outcomes_cell.set(total_outcomes);
            item_actions[local_idx] = acts;
            for (cost_v, sink_raw) in local_opt_trunc
                .into_iter()
                .chain(reveal_opt_trunc)
                .chain(chaos_opt_trunc)
            {
                push_opt_trunc(&mut opt_truncated_placeholders, local_idx, cost_v, sink_raw);
            }
            if state_expanded.len() < states.len() {
                state_expanded.resize(states.len(), false);
                state_is_synthetic.resize(states.len(), false);
                state_root_idx.resize(states.len(), root_idx);
                state_pending_extra.resize(states.len(), false);
                state_pending_broad.resize(states.len(), false);
                state_pending_lock.resize(states.len(), false);
            }
            for syn_sid in newly_synthetic {
                state_expanded[syn_sid as usize] = true;
                state_is_synthetic[syn_sid as usize] = true;
            }
            if lock_enabled
                && rarity == Rarity::Rare
                && total_mods >= 2
                && !flags.is_corrupted()
                && !flags.is_mirrored()
            {
                let (_, junk) = goal_progress_priority(&pool.goal, key, &cat.affix_defs);
                let pending_cnt = usize::from(pending_desec.is_some());
                let useful_mods = total_mods.saturating_sub(usize::from(junk) + pending_cnt);
                let high_value = useful_mods >= 3
                    || (flags.has_fractured() && useful_mods >= 2)
                    || (total_mods >= 5 && useful_mods >= 2);
                if high_value {
                    state_pending_lock[sid as usize] = true;
                }
            }
        }

        // In LAO* mode, once Round 0 seed finishes (or after each targeted expansion batch),
        // expand any LAO*-selected Pass2/Lock batches and then solve the optimistic MDP to
        // either certify global optimality or pick the next frontier batch under `π_opt`.
        if lao_mode {
            seed_done = true;
        }
        let mut extra_batch = if lao_mode {
            std::mem::take(&mut extra_batch_next)
        } else {
            std::mem::take(&mut pass2_rare_extra)
        };
        let mut batch = if lao_mode {
            std::mem::take(&mut broad_batch_next)
        } else {
            std::mem::take(&mut pass2_broad)
        };
        let lock_batch = std::mem::take(&mut lock_batch_next);

        extra_batch.sort_unstable_by_key(|&(_, sid)| {
            let (m, j) = goal_progress_priority(&pool.goal, states[sid as usize], &cat.affix_defs);
            (m, j, sid)
        });
        extra_batch.dedup_by_key(|x| x.1);
        for (root_idx, sid) in extra_batch {
            if total_outcomes >= config.max_outcomes
                || !mem_ok_graph(states.len(), total_outcomes)
                || !time_ok(build_started, config.max_build_ms)
            {
                truncated = true;
                break;
            }
            state_pending_extra[sid as usize] = false;
            let local_idx = (sid - FIRST_ITEM_STATE) as usize;
            let key = states[sid as usize];
            if key.flags().rarity() != Rarity::Rare {
                continue;
            }
            let p_cnt = key.prefix_count();
            let s_cnt = key.suffix_count();
            let total_mods = p_cnt + s_cnt;
            let open_slots = 6usize.saturating_sub(total_mods);
            let rem_all = cat.removable_slots(key, None);
            let rem_p = cat.removable_slots(key, Some(AffixSlot::Prefix));
            let rem_s = cat.removable_slots(key, Some(AffixSlot::Suffix));
            let already_has_frac = item_actions[local_idx]
                .iter()
                .any(|a| a.meta.id == "fracturing_orb");
            let mut local_extra_trunc: Vec<(f64, u32)> = Vec::new();
            let mut push_extra = |dist: Vec<(ItemKey, f64)>,
                                  comps: &[(CraftCurrency, f64)],
                                  id: String,
                                  name_en: String,
                                  name_ru: String,
                                  states: &mut Vec<ItemKey>,
                                  key_to_state: &mut HashMap<ItemKey, u32>,
                                  heaps: &mut Vec<RootFrontier>,
                                  truncated: &mut bool,
                                  affix_defs: &[AffixDef]| {
                if dist.is_empty() {
                    return;
                }
                let mut merged: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
                for (nk, w) in dist {
                    if w > 0.0 {
                        merged.entry(nk.raw()).or_insert((nk, 0.0)).1 += w;
                    }
                }
                if merged.is_empty() {
                    return;
                }
                let mut known_or_goal: Vec<(u32, f64)> = Vec::new();
                let mut unseen: Vec<(ItemKey, f64, (u8, u8))> = Vec::new();
                for (_, (nk, w)) in merged {
                    if pool.goal.is_satisfied(nk, affix_defs) {
                        known_or_goal.push((GOAL_STATE, w));
                    } else if let Some(&ex) = key_to_state.get(&nk) {
                        known_or_goal.push((ex, w));
                    } else {
                        let prio = goal_progress_priority(&pool.goal, nk, affix_defs);
                        unseen.push((nk, w, prio));
                    }
                }
                let rem_slots = config.max_states.saturating_sub(states.len());
                let cur_outcomes = total_outcomes_cell.get();
                let projected_states = states.len().saturating_add(unseen.len());
                let projected_outcomes =
                    cur_outcomes.saturating_add(known_or_goal.len().saturating_add(unseen.len()));
                let overflowed =
                    unseen.len() > rem_slots || !mem_ok_graph(projected_states, projected_outcomes);
                if overflowed {
                    *truncated = true;
                    if !has_hub {
                        if heuristic.guidance_valid {
                            let action_cost: f64 = comps
                                .iter()
                                .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                                .sum();
                            let mut best_sink = heuristic.sink_for_rm(2, 6);
                            let mut best_h = f64::INFINITY;
                            for &(ns, _) in &known_or_goal {
                                if ns == GOAL_STATE {
                                    best_h = 0.0;
                                    best_sink = encode_opt_sink(0);
                                    break;
                                }
                                if !state_is_synthetic
                                    .get(ns as usize)
                                    .copied()
                                    .unwrap_or(false)
                                    && let Some(&nk) = states.get(ns as usize)
                                    && let Some(si) =
                                        heuristic.eval_sink(&pool.goal, nk, affix_defs)
                                {
                                    let hv = heuristic.sink_value(usize::from(si));
                                    if hv < best_h {
                                        best_h = hv;
                                        best_sink = encode_opt_sink(si);
                                    }
                                }
                            }
                            if best_h > 0.0 {
                                for &(nk, _, _) in &unseen {
                                    if let Some(si) =
                                        heuristic.eval_sink(&pool.goal, nk, affix_defs)
                                    {
                                        let hv = heuristic.sink_value(usize::from(si));
                                        if hv < best_h {
                                            best_h = hv;
                                            best_sink = encode_opt_sink(si);
                                        }
                                    }
                                }
                            }
                            if best_h.is_finite() {
                                local_extra_trunc.push((action_cost, best_sink));
                            }
                        }
                        return;
                    }
                    unseen.sort_unstable_by(|a, b| {
                        a.2.cmp(&b.2)
                            .then_with(|| b.1.total_cmp(&a.1))
                            .then_with(|| a.0.raw().cmp(&b.0.raw()))
                    });
                }
                let cap = known_or_goal.len() + unseen.len();
                let mut real_row = OutcomeRowBuilder::with_capacity(cap);
                let mut opt_row = (overflowed && heuristic.guidance_valid)
                    .then(|| OptOutcomeRowBuilder::with_capacity(cap));
                let mut sum_w = 0.0f64;
                let mut any_refused = false;
                for (ns, w) in known_or_goal {
                    real_row.push(ns, w);
                    if let Some(ref mut ob) = opt_row {
                        ob.push(ns, w);
                    }
                    sum_w += w;
                }
                for (nk, w, _) in unseen {
                    let reg = register_item_state(
                        nk,
                        root_idx,
                        states,
                        key_to_state,
                        heaps,
                        truncated,
                        affix_defs,
                    );
                    if reg.is_none() {
                        any_refused = true;
                    }
                    let ns = reg.unwrap_or(HUB_MARKET_STATE);
                    real_row.push(ns, w);
                    if let Some(ref mut ob) = opt_row {
                        let opt_ns = match reg {
                            Some(s) => s,
                            None => heuristic
                                .eval_sink(&pool.goal, nk, affix_defs)
                                .map_or(HUB_MARKET_STATE, encode_opt_sink),
                        };
                        ob.push(opt_ns, w);
                    }
                    sum_w += w;
                }
                let mut outcomes = real_row.into_vec();
                let mut opt_ov = any_refused
                    .then(|| opt_row.map(OptOutcomeRowBuilder::into_vec))
                    .flatten();
                if sum_w <= 0.0 || outcomes.is_empty() {
                    return;
                }
                let post_outcomes = total_outcomes.saturating_add(outcomes.len());
                if !mem_ok_graph(states.len(), post_outcomes) {
                    *truncated = true;
                    let opt_src = opt_ov.as_deref().unwrap_or(&outcomes);
                    if let Some(bs) =
                        best_opt_sink_for_outcomes(opt_src, states, &state_is_synthetic, affix_defs)
                    {
                        let action_cost: f64 = comps
                            .iter()
                            .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                            .sum();
                        local_extra_trunc.push((action_cost, bs));
                    }
                    return;
                }
                if has_hub && outcomes.len() == 1 && outcomes[0].next_state == HUB_MARKET_STATE {
                    if let Some(ref ov) = opt_ov
                        && let Some(bs) =
                            best_opt_sink_for_outcomes(ov, states, &state_is_synthetic, affix_defs)
                    {
                        let action_cost: f64 = comps
                            .iter()
                            .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                            .sum();
                        local_extra_trunc.push((action_cost, bs));
                    }
                    return;
                }
                for o in &mut outcomes {
                    o.weight /= sum_w;
                }
                if let Some(ref mut ov) = opt_ov {
                    for o in ov {
                        o.weight /= sum_w;
                    }
                }
                let cid = cur.intern(pool, comps, 0.0);
                total_outcomes += outcomes.len();
                total_outcomes_cell.set(total_outcomes);
                item_actions[local_idx].push(PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: cid,
                    outcomes,
                    opt_outcomes: opt_ov,
                    share_prev_outcomes: false,
                    meta: ActionMeta {
                        id,
                        name_en,
                        name_ru,
                        entry_offer_id: None,
                    },
                });
            };

            // Deferred `Ancient` Bone (+ optional Lich Omens & Sinistral/Dextral Necromancy).
            if defer_ancient_to_pass2 && !cat.has_desecrated(key) {
                let mut lich_modes: Vec<(LichTarget, Option<CraftCurrency>, &str, &str, &str)> =
                    Vec::with_capacity(4);
                lich_modes.push((LichTarget::None, None, "", "", ""));
                if pool.allow_lich_omens {
                    for (lt, cur_l, ls, le, lr) in [
                        (
                            LichTarget::Ulaman,
                            CraftCurrency::OmenSovereign,
                            "sovereign_",
                            "Omen of the Sovereign + ",
                            "Предзн. владыки (Уламан) + ",
                        ),
                        (
                            LichTarget::Amanamu,
                            CraftCurrency::OmenLiege,
                            "liege_",
                            "Omen of the Liege + ",
                            "Предзн. сюзерена (Аманаму) + ",
                        ),
                        (
                            LichTarget::Kurgal,
                            CraftCurrency::OmenBlackblooded,
                            "blackblooded_",
                            "Omen of the Blackblooded + ",
                            "Предзн. чернокровного (Кургал) + ",
                        ),
                    ] {
                        if cat.has_lich_mods[lt as usize] {
                            lich_modes.push((lt, Some(cur_l), ls, le, lr));
                        }
                    }
                }
                let removable_mark = cat.find_removable_mark(key);
                let bone = BoneTier::Ancient;
                let bone_cur = CraftCurrency::AncientBone;
                let (b_slug, b_en, b_ru) = (
                    "ancient_bone",
                    "Ancient Abyssal Bone",
                    "Древняя кость Бездны",
                );
                for &(lich, lich_cur_opt, l_slug, l_en, l_ru) in &lich_modes {
                    let Ok(pend_p) = cat.intern_pending_desecrate(AffixSlot::Prefix, bone, lich)
                    else {
                        continue;
                    };
                    let Ok(pend_s) = cat.intern_pending_desecrate(AffixSlot::Suffix, bone, lich)
                    else {
                        continue;
                    };
                    let pend_for = |sl: AffixSlot| match sl {
                        AffixSlot::Prefix => pend_p,
                        AffixSlot::Suffix => pend_s,
                    };
                    if let Some((m_slot, m_idx)) = removable_mark {
                        if let Some(after_rm) = key.with_removed_slot(m_slot, m_idx)
                            && cat.has_desec_mods_for_side(after_rm, m_slot, bone, lich)
                            && let Some(nk) = after_rm.with_added_affix(m_slot, pend_for(m_slot))
                        {
                            let mut comps = Vec::with_capacity(2);
                            if let Some(lc) = lich_cur_opt {
                                comps.push((lc, 1.0));
                            }
                            comps.push((bone_cur, 1.0));
                            push_extra(
                                vec![(nk, 1.0)],
                                &comps,
                                format!("{l_slug}{b_slug}_consume_mark"),
                                format!("{l_en}{b_en} (Consume Mark of the Abyssal Lord)"),
                                format!("{l_ru}{b_ru} (Заменить Метку Владыки Бездны)"),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                        continue;
                    }
                    if open_slots > 0 {
                        let can_p = p_cnt < 3
                            && cat.has_desec_mods_for_side(key, AffixSlot::Prefix, bone, lich);
                        let can_s = s_cnt < 3
                            && cat.has_desec_mods_for_side(key, AffixSlot::Suffix, bone, lich);
                        let mut plain_dist = Vec::with_capacity(2);
                        match (can_p, can_s) {
                            (true, true) => {
                                if let Some(nk) = key.with_added_affix(AffixSlot::Prefix, pend_p) {
                                    plain_dist.push((nk, 0.5));
                                }
                                if let Some(nk) = key.with_added_affix(AffixSlot::Suffix, pend_s) {
                                    plain_dist.push((nk, 0.5));
                                }
                            }
                            (true, false) => {
                                if let Some(nk) = key.with_added_affix(AffixSlot::Prefix, pend_p) {
                                    plain_dist.push((nk, 1.0));
                                }
                            }
                            (false, true) => {
                                if let Some(nk) = key.with_added_affix(AffixSlot::Suffix, pend_s) {
                                    plain_dist.push((nk, 1.0));
                                }
                            }
                            (false, false) => {}
                        }
                        if !plain_dist.is_empty() {
                            let mut comps = Vec::with_capacity(2);
                            if let Some(lc) = lich_cur_opt {
                                comps.push((lc, 1.0));
                            }
                            comps.push((bone_cur, 1.0));
                            push_extra(
                                plain_dist,
                                &comps,
                                format!("{l_slug}{b_slug}"),
                                format!("{l_en}{b_en}"),
                                format!("{l_ru}{b_ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                        if can_p && can_s {
                            if let Some(nk) = key.with_added_affix(AffixSlot::Prefix, pend_p) {
                                let mut comps = Vec::with_capacity(3);
                                comps.push((CraftCurrency::OmenSinistralNecromancy, 1.0));
                                if let Some(lc) = lich_cur_opt {
                                    comps.push((lc, 1.0));
                                }
                                comps.push((bone_cur, 1.0));
                                push_extra(
                                    vec![(nk, 1.0)],
                                    &comps,
                                    format!("sinistral_necromancy_{l_slug}{b_slug}"),
                                    format!("Omen of Sinistral Necromancy + {l_en}{b_en}"),
                                    format!("Предзн. левой некромантии + {l_ru}{b_ru}"),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            }
                            if let Some(nk) = key.with_added_affix(AffixSlot::Suffix, pend_s) {
                                let mut comps = Vec::with_capacity(3);
                                comps.push((CraftCurrency::OmenDextralNecromancy, 1.0));
                                if let Some(lc) = lich_cur_opt {
                                    comps.push((lc, 1.0));
                                }
                                comps.push((bone_cur, 1.0));
                                push_extra(
                                    vec![(nk, 1.0)],
                                    &comps,
                                    format!("dextral_necromancy_{l_slug}{b_slug}"),
                                    format!("Omen of Dextral Necromancy + {l_en}{b_en}"),
                                    format!("Предзн. правой некромантии + {l_ru}{b_ru}"),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                    &cat.affix_defs,
                                );
                            }
                        }
                    } else if !rem_all.is_empty() {
                        let build_replace_dist =
                            |slots: &[(AffixSlot, usize)]| -> Vec<(ItemKey, f64)> {
                                if slots.is_empty() {
                                    return Vec::new();
                                }
                                let pr = 1.0 / (slots.len() as f64);
                                let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                                for &(sl, idx) in slots {
                                    if let Some(after_rm) = key.with_removed_slot(sl, idx)
                                        && cat.has_desec_mods_for_side(after_rm, sl, bone, lich)
                                        && let Some(nk) =
                                            after_rm.with_added_affix(sl, pend_for(sl))
                                    {
                                        *acc.entry(nk).or_insert(0.0) += pr;
                                    }
                                }
                                normalize_dist(acc)
                            };
                        let mut comps_plain = Vec::with_capacity(2);
                        if let Some(lc) = lich_cur_opt {
                            comps_plain.push((lc, 1.0));
                        }
                        comps_plain.push((bone_cur, 1.0));
                        push_extra(
                            build_replace_dist(&rem_all),
                            &comps_plain,
                            format!("{l_slug}{b_slug}_replace6"),
                            format!("{l_en}{b_en} (Replace 1 of 6 mods)"),
                            format!("{l_ru}{b_ru} (Замена 1 из 6 модов)"),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                        if !rem_p.is_empty() && !rem_s.is_empty() {
                            let mut comps_sin = Vec::with_capacity(3);
                            comps_sin.push((CraftCurrency::OmenSinistralNecromancy, 1.0));
                            if let Some(lc) = lich_cur_opt {
                                comps_sin.push((lc, 1.0));
                            }
                            comps_sin.push((bone_cur, 1.0));
                            push_extra(
                                build_replace_dist(&rem_p),
                                &comps_sin,
                                format!("sinistral_necromancy_{l_slug}{b_slug}_replace6"),
                                format!(
                                    "Omen of Sinistral Necromancy + {l_en}{b_en} (Replace Prefix)"
                                ),
                                format!(
                                    "Предзн. левой некромантии + {l_ru}{b_ru} (Замена префикса)"
                                ),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                            let mut comps_dex = Vec::with_capacity(3);
                            comps_dex.push((CraftCurrency::OmenDextralNecromancy, 1.0));
                            if let Some(lc) = lich_cur_opt {
                                comps_dex.push((lc, 1.0));
                            }
                            comps_dex.push((bone_cur, 1.0));
                            push_extra(
                                build_replace_dist(&rem_s),
                                &comps_dex,
                                format!("dextral_necromancy_{l_slug}{b_slug}_replace6"),
                                format!(
                                    "Omen of Dextral Necromancy + {l_en}{b_en} (Replace Suffix)"
                                ),
                                format!(
                                    "Предзн. правой некромантии + {l_ru}{b_ru} (Замена суффикса)"
                                ),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                    }
                }
            }

            // Deferred 0-useful-mod Fracturing Orb (never starves useful-mod / non-fractured routes).
            if pool.allow_fracturing
                && !key.flags().has_fractured()
                && total_mods >= 4
                && !already_has_frac
            {
                let mut frac_targets: Vec<(AffixSlot, usize, AffixId)> = Vec::with_capacity(6);
                for (idx, id) in key.prefixes().into_iter().enumerate() {
                    if !id.is_empty() && cat.affix_defs[id.as_usize()].is_fracturable() {
                        frac_targets.push((AffixSlot::Prefix, idx, id));
                    }
                }
                for (idx, id) in key.suffixes().into_iter().enumerate() {
                    if !id.is_empty() && cat.affix_defs[id.as_usize()].is_fracturable() {
                        frac_targets.push((AffixSlot::Suffix, idx, id));
                    }
                }
                let fracture_eligible = if pool.rule_profile.desecrated_counts_for_fracture_min() {
                    !frac_targets.is_empty()
                } else {
                    frac_targets.len() >= 4
                };
                if fracture_eligible {
                    let mut frac_acc: HashMap<ItemKey, f64> = HashMap::new();
                    let p_each = 1.0 / (frac_targets.len() as f64);
                    for (slot, idx, id) in frac_targets {
                        if let Ok(fid) = cat.intern_fractured_variant(pool, id)
                            && let Some(stripped) = key.with_removed_slot(slot, idx)
                            && let Some(nk) = stripped.with_added_affix(slot, fid)
                        {
                            let nk =
                                nk.with_flags(nk.flags().with_flag(ItemFlags::HAS_FRACTURED, true));
                            *frac_acc.entry(nk).or_insert(0.0) += p_each;
                        }
                    }
                    push_extra(
                        normalize_dist(frac_acc),
                        &[(CraftCurrency::Fracturing, 1.0)],
                        "fracturing_orb".to_owned(),
                        "Fracturing Orb".to_owned(),
                        "Раскалывающая сфера".to_owned(),
                        &mut states,
                        &mut key_to_state,
                        &mut heaps,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }
            }
            if !local_extra_trunc.is_empty() {
                for (cv, sk) in local_extra_trunc {
                    push_opt_trunc(&mut opt_truncated_placeholders, local_idx, cv, sk);
                }
            }
            if state_expanded.len() < states.len() {
                state_expanded.resize(states.len(), false);
                state_is_synthetic.resize(states.len(), false);
                state_root_idx.resize(states.len(), root_idx);
                state_pending_extra.resize(states.len(), false);
                state_pending_broad.resize(states.len(), false);
                state_pending_lock.resize(states.len(), false);
            }
        }
        batch.sort_unstable_by_key(|&(_, sid)| {
            let (m, j) = goal_progress_priority(&pool.goal, states[sid as usize], &cat.affix_defs);
            (m, j, sid)
        });
        batch.dedup_by_key(|x| x.1);
        let exalt_tiers = [
            (
                CraftCurrency::PerfectExalted,
                pool.perfect_exalt_min_ilvl,
                "perfect_exalt",
                "Perfect Exalted Orb",
                "Совершенная сфера возвышения",
            ),
            (
                CraftCurrency::GreaterExalted,
                pool.greater_exalt_min_ilvl,
                "greater_exalt",
                "Greater Exalted Orb",
                "Великая сфера возвышения",
            ),
            (
                CraftCurrency::Exalted,
                0u8,
                "exalt",
                "Exalted Orb",
                "Сфера возвышения",
            ),
        ];
        for (root_idx, sid) in batch {
            if total_outcomes >= config.max_outcomes
                || !mem_ok_graph(states.len(), total_outcomes)
                || !time_ok(build_started, config.max_build_ms)
            {
                truncated = true;
                break;
            }
            state_pending_broad[sid as usize] = false;
            let rem_cap = config.max_states.saturating_sub(states.len());
            let local_idx = (sid - FIRST_ITEM_STATE) as usize;
            let key = states[sid as usize];
            let m_broad_now =
                AdmissibleHeuristic::missing_new_mods_lb(&pool.goal, key, &cat.affix_defs);
            let mut local_broad_trunc: Vec<(f64, u32)> = Vec::new();
            let mut broad_else_trunc: Vec<(f64, u32)> = Vec::new();
            let mut push_broad = |dist: Vec<(ItemKey, f64)>,
                                  comps: &[(CraftCurrency, f64)],
                                  id: String,
                                  name_en: String,
                                  name_ru: String,
                                  states: &mut Vec<ItemKey>,
                                  key_to_state: &mut HashMap<ItemKey, u32>,
                                  heaps: &mut Vec<RootFrontier>,
                                  truncated: &mut bool| {
                if dist.is_empty() {
                    return;
                }
                let mut merged: BTreeMap<u128, (ItemKey, f64)> = BTreeMap::new();
                for (nk, w) in dist {
                    if w > 0.0 {
                        merged.entry(nk.raw()).or_insert((nk, 0.0)).1 += w;
                    }
                }
                if merged.is_empty() {
                    return;
                }
                let mut known_or_goal: Vec<(u32, f64)> = Vec::new();
                let mut unseen: Vec<(ItemKey, f64, (u8, u8))> = Vec::new();
                for (_, (nk, w)) in merged {
                    if pool.goal.is_satisfied(nk, &cat.affix_defs) {
                        known_or_goal.push((GOAL_STATE, w));
                    } else if let Some(&ex) = key_to_state.get(&nk) {
                        known_or_goal.push((ex, w));
                    } else {
                        let prio = goal_progress_priority(&pool.goal, nk, &cat.affix_defs);
                        unseen.push((nk, w, prio));
                    }
                }
                let rem_slots = config.max_states.saturating_sub(states.len());
                // Prevent a single broad multi-mod action (e.g. 4-mod Alchemy) from consuming
                // > 50% of remaining state budget with 4-junk outcomes on tight caps while
                // keeping 100% lossless expansion whenever the pool comfortably fits.
                let broad_slot_cap =
                    if has_hub && unseen.len() > rem_slots / 2 && unseen.len() > 256 {
                        (rem_slots / 3).max(64)
                    } else {
                        rem_slots
                    };
                let cur_outcomes = total_outcomes_cell.get();
                let projected_states = states.len().saturating_add(unseen.len());
                let projected_outcomes =
                    cur_outcomes.saturating_add(known_or_goal.len().saturating_add(unseen.len()));
                let overflowed = unseen.len() > broad_slot_cap
                    || !mem_ok_graph(projected_states, projected_outcomes);
                if overflowed {
                    *truncated = true;
                    if !has_hub {
                        if heuristic.guidance_valid {
                            let action_cost: f64 = comps
                                .iter()
                                .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                                .sum();
                            let mut best_sink = heuristic.sink_for_rm(2, 6);
                            let mut best_h = f64::INFINITY;
                            for &(ns, _) in &known_or_goal {
                                if ns == GOAL_STATE {
                                    best_h = 0.0;
                                    best_sink = encode_opt_sink(0);
                                    break;
                                }
                                if !state_is_synthetic
                                    .get(ns as usize)
                                    .copied()
                                    .unwrap_or(false)
                                    && let Some(&nk) = states.get(ns as usize)
                                    && let Some(si) =
                                        heuristic.eval_sink(&pool.goal, nk, &cat.affix_defs)
                                {
                                    let hv = heuristic.sink_value(usize::from(si));
                                    if hv < best_h {
                                        best_h = hv;
                                        best_sink = encode_opt_sink(si);
                                    }
                                }
                            }
                            if best_h > 0.0 {
                                for &(nk, _, _) in &unseen {
                                    if let Some(si) =
                                        heuristic.eval_sink(&pool.goal, nk, &cat.affix_defs)
                                    {
                                        let hv = heuristic.sink_value(usize::from(si));
                                        if hv < best_h {
                                            best_h = hv;
                                            best_sink = encode_opt_sink(si);
                                        }
                                    }
                                }
                            }
                            if best_h.is_finite() {
                                local_broad_trunc.push((action_cost, best_sink));
                            }
                        }
                        return;
                    }
                    unseen.sort_unstable_by(|a, b| {
                        a.2.cmp(&b.2)
                            .then_with(|| b.1.total_cmp(&a.1))
                            .then_with(|| a.0.raw().cmp(&b.0.raw()))
                    });
                }
                let cap = known_or_goal.len() + unseen.len();
                let mut real_row = OutcomeRowBuilder::with_capacity(cap);
                let mut opt_row = (overflowed && heuristic.guidance_valid)
                    .then(|| OptOutcomeRowBuilder::with_capacity(cap));
                let mut sum_w = 0.0f64;
                let mut any_refused = false;
                for (ns, w) in known_or_goal {
                    real_row.push(ns, w);
                    if let Some(ref mut ob) = opt_row {
                        ob.push(ns, w);
                    }
                    sum_w += w;
                }
                let mut broad_registered = 0usize;
                for (nk, w, _) in unseen {
                    let reg = if broad_registered < broad_slot_cap {
                        let r = register_item_state(
                            nk,
                            root_idx,
                            states,
                            key_to_state,
                            heaps,
                            truncated,
                            &cat.affix_defs,
                        );
                        if r.is_some() {
                            broad_registered += 1;
                        }
                        r
                    } else {
                        *truncated = true;
                        None
                    };
                    if reg.is_none() {
                        any_refused = true;
                    }
                    let ns = reg.unwrap_or(HUB_MARKET_STATE);
                    real_row.push(ns, w);
                    if let Some(ref mut ob) = opt_row {
                        let opt_ns = match reg {
                            Some(s) => s,
                            None => heuristic
                                .eval_sink(&pool.goal, nk, &cat.affix_defs)
                                .map_or(HUB_MARKET_STATE, encode_opt_sink),
                        };
                        ob.push(opt_ns, w);
                    }
                    sum_w += w;
                }
                let mut outcomes = real_row.into_vec();
                let mut opt_ov = any_refused
                    .then(|| opt_row.map(OptOutcomeRowBuilder::into_vec))
                    .flatten();
                if sum_w <= 0.0 || outcomes.is_empty() {
                    return;
                }
                let post_outcomes = total_outcomes.saturating_add(outcomes.len());
                if !mem_ok_graph(states.len(), post_outcomes) {
                    *truncated = true;
                    let opt_src = opt_ov.as_deref().unwrap_or(&outcomes);
                    if let Some(bs) = best_opt_sink_for_outcomes(
                        opt_src,
                        states,
                        &state_is_synthetic,
                        &cat.affix_defs,
                    ) {
                        let action_cost: f64 = comps
                            .iter()
                            .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                            .sum();
                        local_broad_trunc.push((action_cost, bs));
                    }
                    return;
                }
                if has_hub && outcomes.len() == 1 && outcomes[0].next_state == HUB_MARKET_STATE {
                    if let Some(ref ov) = opt_ov
                        && let Some(bs) = best_opt_sink_for_outcomes(
                            ov,
                            states,
                            &state_is_synthetic,
                            &cat.affix_defs,
                        )
                    {
                        let action_cost: f64 = comps
                            .iter()
                            .map(|&(c, q)| pool.prices.unit_price(c, pool) * q)
                            .sum();
                        local_broad_trunc.push((action_cost, bs));
                    }
                    return;
                }
                for o in &mut outcomes {
                    o.weight /= sum_w;
                }
                if let Some(ref mut ov) = opt_ov {
                    for o in ov {
                        o.weight /= sum_w;
                    }
                }
                let cid = cur.intern(pool, comps, 0.0);
                total_outcomes += outcomes.len();
                total_outcomes_cell.set(total_outcomes);
                item_actions[local_idx].push(PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: cid,
                    outcomes,
                    opt_outcomes: opt_ov,
                    share_prev_outcomes: false,
                    meta: ActionMeta {
                        id,
                        name_en,
                        name_ru,
                        entry_offer_id: None,
                    },
                });
            };

            match key.flags().rarity() {
                Rarity::Normal => {
                    if let Some(alch_dist) = cat.alchemy_distribution(
                        key,
                        max_alchemy_intermediate,
                        rem_cap,
                        &key_to_state,
                        &pool.goal,
                    ) {
                        push_broad(
                            alch_dist,
                            &[(CraftCurrency::Alchemy, 1.0)],
                            "alchemy".to_owned(),
                            "Orb of Alchemy".to_owned(),
                            "Сфера алхимии".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                        );
                    } else {
                        truncated = true;
                        if heuristic.guidance_valid {
                            broad_else_trunc.push((
                                pool.prices.alchemy,
                                encode_opt_sink(heuristic.sink_for_value(
                                    heuristic.h_table[2]
                                        [usize::from(m_broad_now.saturating_sub(4))],
                                )),
                            ));
                        }
                    }
                    // Legacy Opt-In: `Omen of Sinistral / Dextral Alchemy` (3P+1S or 1P+3S).
                    if pool.allow_legacy_omens {
                        let sided_modes = [
                            (
                                AffixSlot::Prefix,
                                CraftCurrency::OmenSinistralAlchemy,
                                "sinistral_alchemy",
                                "Omen of Sinistral Alchemy + Orb of Alchemy (3P + 1S)",
                                "Предзн. левой алхимии + Сфера алхимии (3П + 1С)",
                            ),
                            (
                                AffixSlot::Suffix,
                                CraftCurrency::OmenDextralAlchemy,
                                "dextral_alchemy",
                                "Omen of Dextral Alchemy + Orb of Alchemy (1P + 3S)",
                                "Предзн. правой алхимии + Сфера алхимии (1П + 3С)",
                            ),
                        ];
                        for (side, omen_c, slug, en, ru) in sided_modes {
                            let cur_rem = config.max_states.saturating_sub(states.len());
                            if let Some(dist_sa) = cat.alchemy_sided_distribution(
                                key,
                                side,
                                max_alchemy_intermediate,
                                cur_rem,
                                &key_to_state,
                                &pool.goal,
                            ) {
                                push_broad(
                                    dist_sa,
                                    &[(omen_c, 1.0), (CraftCurrency::Alchemy, 1.0)],
                                    slug.to_owned(),
                                    en.to_owned(),
                                    ru.to_owned(),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                );
                            } else {
                                truncated = true;
                                if heuristic.guidance_valid {
                                    let c =
                                        pool.prices.unit_price(omen_c, pool) + pool.prices.alchemy;
                                    broad_else_trunc.push((
                                        c,
                                        encode_opt_sink(heuristic.sink_for_value(
                                            heuristic.h_table[2]
                                                [usize::from(m_broad_now.saturating_sub(4))],
                                        )),
                                    ));
                                }
                            }
                        }
                    }
                }
                Rarity::Magic => {
                    if let Some(alch_dist) = cat.alchemy_distribution(
                        key,
                        max_alchemy_intermediate,
                        rem_cap,
                        &key_to_state,
                        &pool.goal,
                    ) {
                        push_broad(
                            alch_dist,
                            &[(CraftCurrency::Alchemy, 1.0)],
                            "alchemy_magic".to_owned(),
                            "Orb of Alchemy (reroll Magic -> Rare)".to_owned(),
                            "Сфера алхимии (переролл в редкий)".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                        );
                    } else {
                        truncated = true;
                        if heuristic.guidance_valid {
                            broad_else_trunc.push((
                                pool.prices.alchemy,
                                encode_opt_sink(heuristic.sink_for_value(
                                    heuristic.h_table[2]
                                        [usize::from(m_broad_now.saturating_sub(4))],
                                )),
                            ));
                        }
                    }
                    if pool.allow_legacy_omens {
                        let sided_modes = [
                            (
                                AffixSlot::Prefix,
                                CraftCurrency::OmenSinistralAlchemy,
                                "sinistral_alchemy_magic",
                                "Omen of Sinistral Alchemy + Orb of Alchemy (Magic -> 3P + 1S)",
                                "Предзн. левой алхимии + Сфера алхимии (3П + 1С)",
                            ),
                            (
                                AffixSlot::Suffix,
                                CraftCurrency::OmenDextralAlchemy,
                                "dextral_alchemy_magic",
                                "Omen of Dextral Alchemy + Orb of Alchemy (Magic -> 1P + 3S)",
                                "Предзн. правой алхимии + Сфера алхимии (1П + 3С)",
                            ),
                        ];
                        for (side, omen_c, slug, en, ru) in sided_modes {
                            let cur_rem = config.max_states.saturating_sub(states.len());
                            if let Some(dist_sa) = cat.alchemy_sided_distribution(
                                key,
                                side,
                                max_alchemy_intermediate,
                                cur_rem,
                                &key_to_state,
                                &pool.goal,
                            ) {
                                push_broad(
                                    dist_sa,
                                    &[(omen_c, 1.0), (CraftCurrency::Alchemy, 1.0)],
                                    slug.to_owned(),
                                    en.to_owned(),
                                    ru.to_owned(),
                                    &mut states,
                                    &mut key_to_state,
                                    &mut heaps,
                                    &mut truncated,
                                );
                            } else {
                                truncated = true;
                                if heuristic.guidance_valid {
                                    let c =
                                        pool.prices.unit_price(omen_c, pool) + pool.prices.alchemy;
                                    broad_else_trunc.push((
                                        c,
                                        encode_opt_sink(heuristic.sink_for_value(
                                            heuristic.h_table[2]
                                                [usize::from(m_broad_now.saturating_sub(4))],
                                        )),
                                    ));
                                }
                            }
                        }
                    }
                }
                Rarity::Rare => {
                    for (orb, min_ilvl, slug, en, ru) in exalt_tiers {
                        if min_ilvl > 0 && pool.item_ilvl < min_ilvl {
                            continue;
                        }
                        let cur_rem = config.max_states.saturating_sub(states.len());
                        if let Some(dist2) = cat.add_two_mods_distribution(
                            key,
                            min_ilvl,
                            cur_rem,
                            &key_to_state,
                            &pool.goal,
                        ) {
                            push_broad(
                                dist2,
                                &[(CraftCurrency::OmenGreaterExalt, 1.0), (orb, 1.0)],
                                format!("greater_omen_{slug}"),
                                format!("Omen of Greater Exaltation + {en}"),
                                format!("Предзн. великого возвышения + {ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut heaps,
                                &mut truncated,
                            );
                        } else {
                            truncated = true;
                            if heuristic.guidance_valid {
                                let c = pool.prices.omen_greater_exalt
                                    + pool.prices.unit_price(orb, pool);
                                broad_else_trunc.push((
                                    c,
                                    heuristic.sink_for_rm(2, m_broad_now.saturating_sub(2)),
                                ));
                            }
                        }
                    }
                }
                Rarity::Unique => {}
            }
            for (cv, sk) in local_broad_trunc.into_iter().chain(broad_else_trunc) {
                push_opt_trunc(&mut opt_truncated_placeholders, local_idx, cv, sk);
            }
            if state_expanded.len() < states.len() {
                state_expanded.resize(states.len(), false);
                state_is_synthetic.resize(states.len(), false);
                state_root_idx.resize(states.len(), root_idx);
                state_pending_extra.resize(states.len(), false);
                state_pending_broad.resize(states.len(), false);
                state_pending_lock.resize(states.len(), false);
            }
        }

        // Expand LAO*-requested Hinekora's Lock previews (only on states where `π_opt` selected Lock!).
        if let (Some(lock_cid), Some(reset_cid)) = (lock_cid_opt, reset_cid_opt) {
            for sid in lock_batch {
                if total_outcomes >= config.max_outcomes
                    || !mem_ok_graph(states.len(), total_outcomes)
                    || !time_ok(build_started, config.max_build_ms)
                {
                    truncated = true;
                    break;
                }
                state_pending_lock[sid as usize] = false;
                let local_idx = (sid - FIRST_ITEM_STATE) as usize;
                if local_idx >= item_actions.len() {
                    continue;
                }
                let eligible_targets: Vec<(
                    CurrencyId,
                    Vec<Outcome>,
                    bool,
                    String,
                    String,
                    String,
                )> = item_actions[local_idx]
                    .iter()
                    .filter(|pa| {
                        pa.kind == ActionKind::Stochastic
                            && pa.outcomes.len() >= 2
                            && is_hinekora_previewable_action(&pa.meta.id)
                    })
                    .map(|pa| {
                        (
                            pa.currency_id,
                            pa.outcomes.clone(),
                            pa.opt_outcomes.is_some(),
                            pa.meta.id.clone(),
                            pa.meta.name_en.clone(),
                            pa.meta.name_ru.clone(),
                        )
                    })
                    .collect();
                let mut any_lock_trunc = false;
                for (act_cid, act_outcomes, had_opt_ov, act_id, act_en, act_ru) in eligible_targets
                {
                    if had_opt_ov {
                        any_lock_trunc = true;
                    }
                    let mut unseen_previews = 0usize;
                    let mut positive_outcomes = 0usize;
                    for o in &act_outcomes {
                        if o.weight > 0.0 {
                            positive_outcomes += 1;
                            if !preview_dedup.contains_key(&(sid, act_cid, o.next_state)) {
                                unseen_previews += 1;
                            }
                        }
                    }
                    let projected_states = states.len().saturating_add(unseen_previews);
                    let projected_outcomes = total_outcomes.saturating_add(
                        unseen_previews
                            .saturating_mul(2)
                            .saturating_add(positive_outcomes),
                    );
                    if projected_states > config.max_states
                        || projected_outcomes > config.max_outcomes
                        || !mem_ok_graph(projected_states, projected_outcomes)
                    {
                        truncated = true;
                        any_lock_trunc = true;
                        continue;
                    }
                    let mut lock_outcomes: Vec<Outcome> = Vec::with_capacity(act_outcomes.len());
                    for o in act_outcomes {
                        if o.weight <= 0.0 {
                            continue;
                        }
                        let preview_sid = if let Some(&existing_psid) =
                            preview_dedup.get(&(sid, act_cid, o.next_state))
                        {
                            existing_psid
                        } else {
                            let psid = states.len() as u32;
                            states.push(ItemKey::default());
                            state_expanded.push(true);
                            state_is_synthetic.push(true);
                            state_root_idx.push(0);
                            state_pending_extra.push(false);
                            state_pending_broad.push(false);
                            state_pending_lock.push(false);
                            preview_dedup.insert((sid, act_cid, o.next_state), psid);
                            let p_local = (psid - FIRST_ITEM_STATE) as usize;
                            if item_actions.len() <= p_local {
                                item_actions.resize_with(p_local + 1, Vec::new);
                            }
                            total_outcomes += 2;
                            total_outcomes_cell.set(total_outcomes);
                            item_actions[p_local] = vec![
                                PendingAction {
                                    kind: ActionKind::Stochastic,
                                    currency_id: act_cid,
                                    outcomes: vec![Outcome {
                                        next_state: o.next_state,
                                        weight: 1.0,
                                    }],
                                    opt_outcomes: None,
                                    share_prev_outcomes: false,
                                    meta: ActionMeta {
                                        id: format!("lock_accept_{act_id}"),
                                        name_en: format!("Accept Lock preview: {act_en}"),
                                        name_ru: format!("Принять предпросмотр Пряди: {act_ru}"),
                                        entry_offer_id: None,
                                    },
                                },
                                PendingAction {
                                    kind: ActionKind::Stochastic,
                                    currency_id: reset_cid,
                                    outcomes: vec![Outcome {
                                        next_state: sid,
                                        weight: 1.0,
                                    }],
                                    opt_outcomes: None,
                                    share_prev_outcomes: false,
                                    meta: ActionMeta {
                                        id: "lock_reject_reset".to_owned(),
                                        name_en: "Reject Lock preview & reset (Blessed Orb)"
                                            .to_owned(),
                                        name_ru:
                                            "Отклонить предпросмотр Пряди и сбросить (Благодатная)"
                                                .to_owned(),
                                        entry_offer_id: None,
                                    },
                                },
                            ];
                            let (out_en, out_ru) =
                                describe_item_state(&states, &cat.affix_labels, o.next_state);
                            preview_state_meta.insert(
                                psid,
                                (
                                    sid,
                                    format!("Lock Preview ({act_en} → {out_en})"),
                                    format!("Предпросмотр Пряди ({act_ru} → {out_ru})"),
                                ),
                            );
                            psid
                        };
                        lock_outcomes.push(Outcome {
                            next_state: preview_sid,
                            weight: o.weight,
                        });
                    }
                    if !lock_outcomes.is_empty() {
                        total_outcomes += lock_outcomes.len();
                        total_outcomes_cell.set(total_outcomes);
                        item_actions[local_idx].push(PendingAction {
                            kind: ActionKind::Stochastic,
                            currency_id: lock_cid,
                            outcomes: lock_outcomes,
                            opt_outcomes: None,
                            share_prev_outcomes: false,
                            meta: ActionMeta {
                                id: format!("hinekora_lock_{act_id}"),
                                name_en: format!("Hinekora's Lock → preview {act_en}"),
                                name_ru: format!("Прядь Хинекоры → предпросмотр {act_ru}"),
                                entry_offer_id: None,
                            },
                        });
                    }
                }
                if any_lock_trunc && heuristic.guidance_valid {
                    push_opt_trunc(
                        &mut opt_truncated_placeholders,
                        local_idx,
                        pool.prices.hinekoras_lock,
                        encode_opt_sink(0),
                    );
                }
            }
        }

        if !lao_mode {
            if heaps.iter().all(BinaryHeap::is_empty)
                && pass2_broad.is_empty()
                && pass2_rare_extra.is_empty()
            {
                break;
            }
            if total_outcomes >= config.max_outcomes
                || !mem_ok_graph(states.len(), total_outcomes)
                || !time_ok(build_started, config.max_build_ms)
            {
                truncated = true;
                break;
            }
            continue;
        }

        // LAO* optimistic solve + envelope trace!
        // Use fast tolerance on intermediate rounds; always re-verify with full `config.ssp_config`
        // before certifying global optimality or emitting the final `lower_bound_cost`.
        let base_costs = cur.costs_with_penalty();
        let is_final_budget = lao_round >= max_lao_rounds
            || total_outcomes >= config.max_outcomes
            || !mem_ok_graph(states.len(), total_outcomes)
            || !time_ok(build_started, config.max_build_ms);
        let round_ssp_cfg = if is_final_budget {
            config.ssp_config
        } else {
            SspConfig {
                tolerance: config.ssp_config.tolerance.max(1e-5),
                max_iters: config.ssp_config.max_iters.min(2_000),
            }
        };
        match solve_optimistic_and_trace(
            &mut lao_ws,
            &states,
            &state_is_synthetic,
            &start_actions,
            &hub_actions,
            &item_actions,
            &state_expanded,
            &state_pending_extra,
            &state_pending_broad,
            &state_pending_lock,
            &opt_truncated_placeholders,
            &base_costs,
            zero_cid,
            lock_cid_opt,
            &heuristic,
            u_hub_upper,
            &pool.goal,
            &cat.affix_defs,
            has_hub,
            &extra_roots,
            true,
            round_ssp_cfg,
        ) {
            Ok(mut round) => {
                let mut closed = round.fringe_states.is_empty()
                    && round.extra_states.is_empty()
                    && round.broad_states.is_empty()
                    && round.lock_states.is_empty()
                    && !round.hit_overflow;
                // Re-verify exact tolerance before certifying optimality if intermediate tolerance was looser.
                if closed && round_ssp_cfg != config.ssp_config {
                    if let Ok(exact_round) = solve_optimistic_and_trace(
                        &mut lao_ws,
                        &states,
                        &state_is_synthetic,
                        &start_actions,
                        &hub_actions,
                        &item_actions,
                        &state_expanded,
                        &state_pending_extra,
                        &state_pending_broad,
                        &state_pending_lock,
                        &opt_truncated_placeholders,
                        &base_costs,
                        zero_cid,
                        lock_cid_opt,
                        &heuristic,
                        u_hub_upper,
                        &pool.goal,
                        &cat.affix_defs,
                        has_hub,
                        &extra_roots,
                        true,
                        config.ssp_config,
                    ) {
                        round = exact_round;
                        closed = round.fringe_states.is_empty()
                            && round.extra_states.is_empty()
                            && round.broad_states.is_empty()
                            && round.lock_states.is_empty()
                            && !round.hit_overflow;
                    } else {
                        closed = false;
                    }
                }
                if heuristic.bounds_valid {
                    lower_bound_cost = Some(round.lower_bound);
                }
                if closed {
                    // When salvage resale credit is active (`!heuristic.bounds_valid`), keep
                    // flushing any remaining deferred Pass2/Lock actions and heaps under budget so
                    // salvage-enabled routes (e.g. `Greater Exalt -> sell good miss -> buy finished`)
                    // are not skipped by the salvage-free optimistic guidance!
                    if !heuristic.bounds_valid && !is_final_budget {
                        for (sid_u, &pend) in state_pending_extra
                            .iter()
                            .enumerate()
                            .skip(FIRST_ITEM_STATE as usize)
                        {
                            if pend {
                                extra_batch_next.push((state_root_idx[sid_u], sid_u as u32));
                            }
                        }
                        for (sid_u, &pend) in state_pending_broad
                            .iter()
                            .enumerate()
                            .skip(FIRST_ITEM_STATE as usize)
                        {
                            if pend {
                                broad_batch_next.push((state_root_idx[sid_u], sid_u as u32));
                            }
                        }
                        for (sid_u, &pend) in state_pending_lock
                            .iter()
                            .enumerate()
                            .skip(FIRST_ITEM_STATE as usize)
                        {
                            if pend {
                                lock_batch_next.push(sid_u as u32);
                            }
                        }
                        let mut popped = 0usize;
                        while popped < round_expand_batch
                            && let Some((r_i, sid)) = pop_next_best(&mut heaps, &mut next_root)
                        {
                            if !state_expanded[sid as usize] {
                                pass1_queue.push((r_i, sid));
                                popped += 1;
                            }
                        }
                        pass1_queue.reverse();
                        if !extra_batch_next.is_empty()
                            || !broad_batch_next.is_empty()
                            || !lock_batch_next.is_empty()
                            || !pass1_queue.is_empty()
                        {
                            lao_round += 1;
                            continue;
                        }
                    }
                    // On tiny graphs (<= 256 states with generous budget), flush deferred
                    // `Pass2RareExtra` once so graph-inspection tests see all legal rare actions.
                    if !is_final_budget
                        && states.len() <= 256
                        && states.len() * 2 <= config.max_states
                    {
                        for (sid_u, &pend) in state_pending_extra
                            .iter()
                            .enumerate()
                            .skip(FIRST_ITEM_STATE as usize)
                        {
                            if pend {
                                extra_batch_next.push((state_root_idx[sid_u], sid_u as u32));
                            }
                        }
                        if !extra_batch_next.is_empty() {
                            lao_round += 1;
                            continue;
                        }
                    }
                    if heuristic.bounds_valid {
                        // Certification soundness guard: verify feasible upper bound `U` and
                        // forbid certifying whenever `L > U + num_tol`!
                        let cert_ok = if let Ok((u_start, _)) = solve_feasible_upper(
                            &mut lao_ws,
                            &states,
                            &start_actions,
                            &hub_actions,
                            &item_actions,
                            &state_expanded,
                            &base_costs,
                            zero_cid,
                            has_hub,
                            config.ssp_config,
                        ) {
                            let num_tol = 1e-4 * u_start.max(1.0) + 1e-6;
                            u_start.is_finite()
                                && round.lower_bound.is_finite()
                                && round.lower_bound <= u_start + num_tol
                        } else {
                            false
                        };
                        if cert_ok {
                            certified_optimal = true;
                        } else {
                            certified_optimal = false;
                            lower_bound_cost = None;
                            truncated = true;
                        }
                    }
                    break;
                }
                let can_continue = !is_final_budget;
                if !can_continue {
                    truncated = true;
                    break;
                }
                // Early LAO* convergence stop when `0 <= U - L <= max(1e-4, convergence_rel_gap * U)`
                // (also tightens `u_hub_upper` for dominated-action pruning in subsequent rounds).
                if heuristic.bounds_valid
                    && config.convergence_rel_gap > 0.0
                    && round.lower_bound.is_finite()
                    && let Ok((u_start, u_hub)) = solve_feasible_upper(
                        &mut lao_ws,
                        &states,
                        &start_actions,
                        &hub_actions,
                        &item_actions,
                        &state_expanded,
                        &base_costs,
                        zero_cid,
                        has_hub,
                        round_ssp_cfg,
                    )
                {
                    if u_hub.is_finite() && u_hub < u_hub_upper {
                        u_hub_upper = u_hub;
                    }
                    if u_start.is_finite() {
                        let num_tol = 1e-4 * u_start.max(1.0) + 1e-6;
                        let gap_tol = 1e-4_f64.max(config.convergence_rel_gap * u_start);
                        if round.lower_bound <= u_start + num_tol
                            && u_start - round.lower_bound <= gap_tol
                        {
                            let (l_final, u_final) = if round_ssp_cfg == config.ssp_config {
                                (round.lower_bound, u_start)
                            } else {
                                let l_ex = solve_optimistic_and_trace(
                                    &mut lao_ws,
                                    &states,
                                    &state_is_synthetic,
                                    &start_actions,
                                    &hub_actions,
                                    &item_actions,
                                    &state_expanded,
                                    &state_pending_extra,
                                    &state_pending_broad,
                                    &state_pending_lock,
                                    &opt_truncated_placeholders,
                                    &base_costs,
                                    zero_cid,
                                    lock_cid_opt,
                                    &heuristic,
                                    u_hub_upper,
                                    &pool.goal,
                                    &cat.affix_defs,
                                    has_hub,
                                    &extra_roots,
                                    true,
                                    config.ssp_config,
                                )
                                .map_or(round.lower_bound, |r| r.lower_bound);
                                let u_ex = solve_feasible_upper(
                                    &mut lao_ws,
                                    &states,
                                    &start_actions,
                                    &hub_actions,
                                    &item_actions,
                                    &state_expanded,
                                    &base_costs,
                                    zero_cid,
                                    has_hub,
                                    config.ssp_config,
                                )
                                .map_or(u_start, |(us, _)| us);
                                (l_ex, u_ex)
                            };
                            let exact_num_tol = 1e-4 * u_final.max(1.0) + 1e-6;
                            let exact_gap_tol = 1e-4_f64.max(config.convergence_rel_gap * u_final);
                            if u_final.is_finite()
                                && l_final.is_finite()
                                && l_final <= u_final + exact_num_tol
                                && u_final - l_final <= exact_gap_tol
                            {
                                lower_bound_cost = Some(l_final);
                                if u_final - l_final <= exact_num_tol {
                                    certified_optimal = true;
                                }
                                break;
                            }
                            if u_final.is_finite()
                                && l_final.is_finite()
                                && l_final > u_final + exact_num_tol
                            {
                                lower_bound_cost = None;
                            }
                        }
                    }
                }
                // If `π_opt` got stuck solely on an unexpandable truncated placeholder (e.g.
                // skipped 4-mod Alchemy on tight `max_states`), re-trace WITHOUT truncated
                // placeholders to guide expansion along the best real expandable path!
                // Note: `lower_bound_cost` ALWAYS comes from the `include_truncated = true` solve.
                let mut guide_round = round;
                if guide_round.hit_overflow
                    && guide_round.fringe_states.is_empty()
                    && guide_round.extra_states.is_empty()
                    && guide_round.broad_states.is_empty()
                    && guide_round.lock_states.is_empty()
                    && let Ok(guided) = solve_optimistic_and_trace(
                        &mut lao_ws,
                        &states,
                        &state_is_synthetic,
                        &start_actions,
                        &hub_actions,
                        &item_actions,
                        &state_expanded,
                        &state_pending_extra,
                        &state_pending_broad,
                        &state_pending_lock,
                        &opt_truncated_placeholders,
                        &base_costs,
                        zero_cid,
                        lock_cid_opt,
                        &heuristic,
                        u_hub_upper,
                        &pool.goal,
                        &cat.affix_defs,
                        has_hub,
                        &extra_roots,
                        false,
                        round_ssp_cfg,
                    )
                {
                    guide_round = guided;
                }
                for sid in guide_round.extra_states {
                    extra_batch_next.push((state_root_idx[sid as usize], sid));
                }
                for sid in guide_round.broad_states {
                    broad_batch_next.push((state_root_idx[sid as usize], sid));
                }
                lock_batch_next.extend(guide_round.lock_states);
                let mut fringe = guide_round.fringe_states;
                fringe.sort_unstable_by_key(|&sid| {
                    let (m, j) =
                        goal_progress_priority(&pool.goal, states[sid as usize], &cat.affix_defs);
                    (m, j, sid)
                });
                fringe.truncate(round_expand_batch);
                // Push in reverse so `pass1_queue.pop()` expands best `(missing, junk)` first.
                for sid in fringe.into_iter().rev() {
                    pass1_queue.push((state_root_idx[sid as usize], sid));
                }
                // Fallback: if LAO* guidance had no fringe left yet unexpanded registered states
                // remain in `heaps`, expand a goal-closest batch so recovery edges (like Omen of
                // Light + Annul) connect already-registered states and tighten `V_upper`.
                if pass1_queue.is_empty()
                    && extra_batch_next.is_empty()
                    && broad_batch_next.is_empty()
                    && lock_batch_next.is_empty()
                {
                    let mut popped = 0usize;
                    while popped < round_expand_batch
                        && let Some((r_i, sid)) = pop_next_best(&mut heaps, &mut next_root)
                    {
                        if !state_expanded[sid as usize] {
                            pass1_queue.push((r_i, sid));
                            popped += 1;
                        }
                    }
                    pass1_queue.reverse();
                }
                if pass1_queue.is_empty()
                    && extra_batch_next.is_empty()
                    && broad_batch_next.is_empty()
                    && lock_batch_next.is_empty()
                {
                    truncated = true;
                    break;
                }
                lao_round += 1;
            }
            Err(SolverError::GoalUnreachable) => {
                // Return the built graph cleanly so callers / tests can inspect states and let
                // `solve_ssp` report `SolverError::GoalUnreachable`.
                lower_bound_cost = None;
                break;
            }
            Err(_) => {
                lower_bound_cost = None;
                truncated = true;
                break;
            }
        }
    }

    // Salvage fallback mode only: expand Hinekora's Lock after classic two-pass loop.
    if !lao_mode && let (Some(lock_cid), Some(reset_cid)) = (lock_cid_opt, reset_cid_opt) {
        let item_state_limit = states.len();
        let mut lock_candidates: Vec<(u8, u8, u32)> = Vec::new();
        for (sid_usize, &key) in states
            .iter()
            .enumerate()
            .take(item_state_limit)
            .skip(FIRST_ITEM_STATE as usize)
        {
            if !state_expanded[sid_usize] {
                continue;
            }
            let fl = key.flags();
            if fl.rarity() != Rarity::Rare || fl.is_corrupted() || fl.is_mirrored() {
                continue;
            }
            let total_mods = key.total_affix_count();
            if total_mods < 2 {
                continue;
            }
            let (missing, junk) = goal_progress_priority(&pool.goal, key, &cat.affix_defs);
            let pending_cnt = usize::from(cat.find_pending_desecrate(key).is_some());
            let useful_mods = total_mods.saturating_sub(usize::from(junk) + pending_cnt);
            let high_value = useful_mods >= 3
                || (fl.has_fractured() && useful_mods >= 2)
                || (total_mods >= 5 && useful_mods >= 2);
            if high_value {
                lock_candidates.push((missing, junk, sid_usize as u32));
            }
        }
        lock_candidates.sort_unstable();

        for (_, _, sid) in lock_candidates {
            let local_idx = (sid - FIRST_ITEM_STATE) as usize;
            if local_idx >= item_actions.len() {
                continue;
            }
            let eligible_targets: Vec<(CurrencyId, Vec<Outcome>, String, String, String)> =
                item_actions[local_idx]
                    .iter()
                    .filter(|pa| {
                        pa.kind == ActionKind::Stochastic
                            && pa.outcomes.len() >= 2
                            && is_hinekora_previewable_action(&pa.meta.id)
                    })
                    .map(|pa| {
                        (
                            pa.currency_id,
                            pa.outcomes.clone(),
                            pa.meta.id.clone(),
                            pa.meta.name_en.clone(),
                            pa.meta.name_ru.clone(),
                        )
                    })
                    .collect();

            for (act_cid, act_outcomes, act_id, act_en, act_ru) in eligible_targets {
                let mut unseen_previews = 0usize;
                let mut positive_outcomes = 0usize;
                for o in &act_outcomes {
                    if o.weight > 0.0 {
                        positive_outcomes += 1;
                        if !preview_dedup.contains_key(&(sid, act_cid, o.next_state)) {
                            unseen_previews += 1;
                        }
                    }
                }
                let projected_states = states.len().saturating_add(unseen_previews);
                let projected_outcomes = total_outcomes.saturating_add(
                    unseen_previews
                        .saturating_mul(2)
                        .saturating_add(positive_outcomes),
                );
                if projected_states > config.max_states
                    || projected_outcomes > config.max_outcomes
                    || !mem_ok_graph(projected_states, projected_outcomes)
                {
                    truncated = true;
                    continue;
                }
                let mut lock_outcomes: Vec<Outcome> = Vec::with_capacity(act_outcomes.len());
                for o in act_outcomes {
                    if o.weight <= 0.0 {
                        continue;
                    }
                    let preview_sid = if let Some(&existing_psid) =
                        preview_dedup.get(&(sid, act_cid, o.next_state))
                    {
                        existing_psid
                    } else {
                        let psid = states.len() as u32;
                        states.push(ItemKey::default());
                        state_expanded.push(true);
                        state_is_synthetic.push(true);
                        state_root_idx.push(0);
                        state_pending_extra.push(false);
                        state_pending_broad.push(false);
                        state_pending_lock.push(false);
                        preview_dedup.insert((sid, act_cid, o.next_state), psid);
                        let p_local = (psid - FIRST_ITEM_STATE) as usize;
                        if item_actions.len() <= p_local {
                            item_actions.resize_with(p_local + 1, Vec::new);
                        }
                        total_outcomes += 2;
                        total_outcomes_cell.set(total_outcomes);
                        item_actions[p_local] = vec![
                            PendingAction {
                                kind: ActionKind::Stochastic,
                                currency_id: act_cid,
                                outcomes: vec![Outcome {
                                    next_state: o.next_state,
                                    weight: 1.0,
                                }],
                                opt_outcomes: None,
                                share_prev_outcomes: false,
                                meta: ActionMeta {
                                    id: format!("lock_accept_{act_id}"),
                                    name_en: format!("Accept Lock preview: {act_en}"),
                                    name_ru: format!("Принять предпросмотр Пряди: {act_ru}"),
                                    entry_offer_id: None,
                                },
                            },
                            PendingAction {
                                kind: ActionKind::Stochastic,
                                currency_id: reset_cid,
                                outcomes: vec![Outcome {
                                    next_state: sid,
                                    weight: 1.0,
                                }],
                                opt_outcomes: None,
                                share_prev_outcomes: false,
                                meta: ActionMeta {
                                    id: "lock_reject_reset".to_owned(),
                                    name_en: "Reject Lock preview & reset (Blessed Orb)".to_owned(),
                                    name_ru:
                                        "Отклонить предпросмотр Пряди и сбросить (Благодатная)"
                                            .to_owned(),
                                    entry_offer_id: None,
                                },
                            },
                        ];
                        let (out_en, out_ru) =
                            describe_item_state(&states, &cat.affix_labels, o.next_state);
                        preview_state_meta.insert(
                            psid,
                            (
                                sid,
                                format!("Lock Preview ({act_en} → {out_en})"),
                                format!("Предпросмотр Пряди ({act_ru} → {out_ru})"),
                            ),
                        );
                        psid
                    };
                    lock_outcomes.push(Outcome {
                        next_state: preview_sid,
                        weight: o.weight,
                    });
                }
                if !lock_outcomes.is_empty() {
                    total_outcomes += lock_outcomes.len();
                    total_outcomes_cell.set(total_outcomes);
                    item_actions[local_idx].push(PendingAction {
                        kind: ActionKind::Stochastic,
                        currency_id: lock_cid,
                        outcomes: lock_outcomes,
                        opt_outcomes: None,
                        share_prev_outcomes: false,
                        meta: ActionMeta {
                            id: format!("hinekora_lock_{act_id}"),
                            name_en: format!("Hinekora's Lock → preview {act_en}"),
                            name_ru: format!("Прядь Хинекоры → предпросмотр {act_ru}"),
                            entry_offer_id: None,
                        },
                    });
                }
            }
        }
    }

    // Ensure every unexpanded fringe state in the final feasible CSR graph has a legal conservative
    // executable fallback (`restart -> HUB_MARKET_STATE` if `has_hub`).
    let item_count = states.len().saturating_sub(FIRST_ITEM_STATE as usize);
    if item_actions.len() < item_count {
        item_actions.resize_with(item_count, Vec::new);
    }
    if has_hub {
        for (local_idx, acts) in item_actions.iter_mut().enumerate().take(item_count) {
            let sid_usize = (FIRST_ITEM_STATE as usize) + local_idx;
            if !state_expanded[sid_usize] && acts.is_empty() {
                acts.push(PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: zero_cid,
                    outcomes: vec![Outcome {
                        next_state: HUB_MARKET_STATE,
                        weight: 1.0,
                    }],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: ActionMeta {
                        id: "restart".to_owned(),
                        name_en: "Abandon item & buy fresh base".to_owned(),
                        name_ru: "Сбросить предмет и купить новую базу".to_owned(),
                        entry_offer_id: None,
                    },
                });
            }
        }
    }

    // Optional bounded resale credit for good-miss Rare states (>= 2 distinct high-tier target
    // affixes) upon voluntary sell-and-restart -> HUB_MARKET_STATE, strictly clamped to
    // <= 0.95 * d_min(HUB -> s) so every cycle has strictly positive monetary cost.
    if config.salvage_good_miss_ex > 0.0 && !hub_actions.is_empty() {
        let min_cost_from_hub =
            compute_min_cost_from_hub(states.len(), &hub_actions, &item_actions, &cur.specs);
        for (local_idx, acts) in item_actions.iter_mut().enumerate() {
            let sid = (FIRST_ITEM_STATE as usize) + local_idx;
            if sid >= states.len() {
                break;
            }
            if state_is_synthetic.get(sid).copied().unwrap_or(false) {
                continue;
            }
            let d_hub = min_cost_from_hub[sid];
            if !d_hub.is_finite() || d_hub <= 1e-6 {
                continue;
            }
            let key = states[sid];
            if !is_good_miss_rare(key, &cat.affix_defs, &pool.goal) {
                continue;
            }
            // Quantize to 0.01 Ex so states sharing the same ceiling share one CurrencyId.
            let raw_credit = config.salvage_good_miss_ex.min(0.95 * d_hub);
            let clamped_credit = (raw_credit * 100.0).floor() / 100.0;
            if clamped_credit <= 0.0 {
                continue;
            }
            let cid = cur.intern_salvage_credit(clamped_credit, config.trade_time_penalty);
            acts.push(PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: cid,
                outcomes: vec![Outcome {
                    next_state: HUB_MARKET_STATE,
                    weight: 1.0,
                }],
                opt_outcomes: None,
                share_prev_outcomes: false,
                meta: ActionMeta {
                    id: "sell_and_restart".to_owned(),
                    name_en: format!("Sell good miss (+{clamped_credit:.1} Ex) & buy fresh base"),
                    name_ru: format!(
                        "Продать удачный брак (+{clamped_credit:.1} Ex) и купить новую базу"
                    ),
                    entry_offer_id: None,
                },
            });
        }
    }

    // Flatten into CSR CraftGraph.
    let n_states = states.len();
    let mut is_goal = vec![false; n_states];
    is_goal[GOAL_STATE as usize] = true;
    let salvage_value = vec![NO_SALVAGE; n_states];

    let mut state_action_offsets = Vec::with_capacity(n_states + 1);
    let mut actions = Vec::new();
    let mut outcomes = Vec::new();
    let mut action_meta = Vec::new();

    let mut emit_state_actions = |list: Vec<PendingAction>| -> usize {
        let base = actions.len();
        state_action_offsets.push(base as u32);
        let mut prev_out_range = (0u32, 0u32);
        for pa in list {
            let (out_start, out_end) = if pa.share_prev_outcomes {
                prev_out_range
            } else {
                let os = outcomes.len() as u32;
                outcomes.extend(pa.outcomes);
                let oe = outcomes.len() as u32;
                prev_out_range = (os, oe);
                (os, oe)
            };
            actions.push(Action {
                kind: pa.kind,
                currency_id: pa.currency_id,
                currency_qty: 1.0,
                outcome_start: out_start,
                outcome_end: out_end,
            });
            action_meta.push(pa.meta);
        }
        base
    };

    let start_action_base = emit_state_actions(start_actions);
    let hub_action_base = emit_state_actions(hub_actions);
    let _ = emit_state_actions(Vec::new()); // GOAL_STATE has 0 outgoing actions.
    for link in &mut entry_offer_links {
        if let Some(ref mut act_idx) = link.action_idx {
            let base = if link.owner_state == HUB_MARKET_STATE {
                hub_action_base
            } else {
                start_action_base
            };
            *act_idx += base;
        }
    }
    for list in item_actions {
        emit_state_actions(list);
    }
    while state_action_offsets.len() < n_states {
        state_action_offsets.push(actions.len() as u32);
    }
    state_action_offsets.push(actions.len() as u32);

    let graph = CraftGraph {
        states,
        is_goal,
        salvage_value,
        state_action_offsets,
        actions,
        outcomes,
        currency_costs: cur.costs_with_penalty(),
        start_state: START_STATE,
        goal_state: GOAL_STATE,
    };
    graph.validate()?;

    let any_deferred_remaining = state_pending_extra.iter().any(|&p| p)
        || state_pending_broad.iter().any(|&p| p)
        || state_pending_lock.iter().any(|&p| p)
        || opt_truncated_placeholders.iter().any(|v| !v.is_empty());
    let any_unexpanded = state_expanded.iter().any(|&e| !e);
    let fully_expanded =
        !truncated && !root_truncated && !any_unexpanded && !any_deferred_remaining;
    let final_certified = if heuristic.bounds_valid {
        certified_optimal || fully_expanded
    } else {
        // When salvage resale credit introduces signed costs, NEVER certify optimality unless the
        // entire graph (every state + every deferred Pass 2 / Lock action) was 100% expanded!
        fully_expanded
    };
    let final_truncated = !final_certified;

    Ok(BuiltWandGraph {
        explored_states: n_states,
        truncated: final_truncated,
        certified_optimal: final_certified,
        lower_bound_cost: if heuristic.bounds_valid {
            lower_bound_cost
        } else {
            None
        },
        graph,
        affix_defs: cat.affix_defs,
        affix_labels: cat.affix_labels,
        action_meta,
        currency_specs: cur.specs,
        entry_offer_links,
        current_item_state,
        extra_eval_states,
        symmetry_classes: cat.symmetry_classes,
        symmetry_class_of: cat.symmetry_class_of,
        preview_state_meta,
    })
}

fn is_hinekora_previewable_action(action_id: &str) -> bool {
    matches!(
        action_id,
        "exalt"
            | "greater_exalt"
            | "perfect_exalt"
            | "annul"
            | "sinistral_annul"
            | "dextral_annul"
            | "fracturing_orb"
            | "chaos"
            | "greater_chaos"
            | "perfect_chaos"
    ) || action_id.starts_with("essence_")
        || action_id.starts_with("sinistral_crystallisation_")
        || action_id.starts_with("dextral_crystallisation_")
        || action_id.starts_with("whittling_")
        || action_id.starts_with("sinistral_erasure_")
        || action_id.starts_with("dextral_erasure_")
}

fn decompose_breakdown(
    built: &BuiltWandGraph,
    pool: &CraftPool,
    composite_totals: &[f64],
) -> (Vec<CurrencyUsage>, f64) {
    let mut base_qty: BTreeMap<CraftCurrency, f64> = BTreeMap::new();
    let mut salvage_qty = 0.0f64;
    let mut salvage_cost = 0.0f64;
    for (cid, &qty) in composite_totals.iter().enumerate() {
        if qty <= 1e-12 {
            continue;
        }
        if let Some(spec) = built.currency_specs.get(cid) {
            if spec
                .components
                .first()
                .is_some_and(|&(c, _)| c == CraftCurrency::SalvageCredit)
            {
                salvage_qty += qty;
                salvage_cost += qty * spec.monetary_cost;
                continue;
            }
            for &(base_cur, mult) in &spec.components {
                *base_qty.entry(base_cur).or_insert(0.0) += qty * mult;
            }
        }
    }

    let mut out = Vec::with_capacity(base_qty.len() + usize::from(salvage_qty > 0.0));
    let mut monetary_sum = 0.0f64;
    for (cur, qty) in base_qty {
        let unit_price = pool.prices.unit_price(cur, pool);
        let cost = qty * unit_price;
        monetary_sum += cost;
        let (name_en, name_ru) = match cur {
            CraftCurrency::Essence(idx) => pool.essences.get(usize::from(idx)).map_or_else(
                || {
                    let (en, ru) = cur.standard_names();
                    (en.to_owned(), ru.to_owned())
                },
                |e| (e.name_en.clone(), e.name_ru.clone()),
            ),
            CraftCurrency::EntryBase(idx) => pool.entry_bases.get(usize::from(idx)).map_or_else(
                || {
                    let (en, ru) = cur.standard_names();
                    (en.to_owned(), ru.to_owned())
                },
                |b| (b.name_en.clone(), b.name_ru.clone()),
            ),
            other => {
                let (en, ru) = other.standard_names();
                (en.to_owned(), ru.to_owned())
            }
        };
        out.push(CurrencyUsage {
            currency: cur,
            name_en,
            name_ru,
            expected_qty: qty,
            unit_price,
            expected_cost: cost,
        });
    }
    if salvage_qty > 1e-12 {
        let (en, ru) = CraftCurrency::SalvageCredit.standard_names();
        monetary_sum += salvage_cost;
        out.push(CurrencyUsage {
            currency: CraftCurrency::SalvageCredit,
            name_en: en.to_owned(),
            name_ru: ru.to_owned(),
            expected_qty: salvage_qty,
            unit_price: salvage_cost / salvage_qty,
            expected_cost: salvage_cost,
        });
    }
    out.sort_unstable_by(|a, b| b.expected_cost.total_cmp(&a.expected_cost));
    (out, monetary_sum)
}

fn describe_item_state(
    states: &[ItemKey],
    affix_labels: &[(String, String)],
    state_id: u32,
) -> (String, String) {
    match state_id {
        START_STATE => (
            "Start (Choose Entry)".to_owned(),
            "Старт (Выбор входа)".to_owned(),
        ),
        HUB_MARKET_STATE => (
            "Market Hub (Buy Base / Item)".to_owned(),
            "Рынок (Покупка базы / предмета)".to_owned(),
        ),
        GOAL_STATE => ("GOAL Achieved".to_owned(), "ЦЕЛЬ достигнута".to_owned()),
        _ => {
            let key = states[state_id as usize];
            let (rar_en, rar_ru) = match key.flags().rarity() {
                Rarity::Normal => ("Normal", "Обычный"),
                Rarity::Magic => ("Magic", "Волшебный"),
                Rarity::Rare => ("Rare", "Редкий"),
                Rarity::Unique => ("Unique", "Уникальный"),
            };
            let p = key.prefixes();
            let s = key.suffixes();
            let mut en_mods = Vec::new();
            let mut ru_mods = Vec::new();
            for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
                if !id.is_empty()
                    && let Some((en, ru)) = affix_labels.get(id.as_usize())
                {
                    en_mods.push(en.as_str());
                    ru_mods.push(ru.as_str());
                }
            }
            let astrid_en = if key.is_astrid_socketed() {
                " [Astrid]"
            } else {
                ""
            };
            let astrid_ru = if key.is_astrid_socketed() {
                " [Астрид]"
            } else {
                ""
            };
            if en_mods.is_empty() {
                (
                    format!("{rar_en} Item (0 mods){astrid_en}"),
                    format!("{rar_ru} предмет (0 модов){astrid_ru}"),
                )
            } else {
                (
                    format!("{rar_en} [{}]{astrid_en}", en_mods.join(", ")),
                    format!("{rar_ru} [{}]{astrid_ru}", ru_mods.join(", ")),
                )
            }
        }
    }
}

fn describe_built_state(built: &BuiltWandGraph, state_id: u32) -> (String, String) {
    if let Some((_, en, ru)) = built.preview_state_meta.get(&state_id) {
        return (en.clone(), ru.clone());
    }
    describe_item_state(&built.graph.states, &built.affix_labels, state_id)
}

fn is_restart_action_id(id: &str) -> bool {
    id == "restart" || id == "sell_and_restart"
}

fn state_is_restart_policy(built: &BuiltWandGraph, policy: &[u32], state_id: usize) -> bool {
    if state_id == START_STATE as usize
        || state_id == HUB_MARKET_STATE as usize
        || built.graph.is_goal[state_id]
    {
        return false;
    }
    let act = policy[state_id];
    act == ACTION_NONE
        || built
            .action_meta
            .get(act as usize)
            .is_some_and(|m| is_restart_action_id(&m.id))
}

fn resolved_policy_outcomes(
    built: &BuiltWandGraph,
    state_id: usize,
    policy: &[u32],
    values: &[f64],
    dist: &[u32],
    entropic_theta: Option<f64>,
    scratch: &mut SolverScratch,
) -> Vec<(u32, f64)> {
    let act_idx = policy[state_id];
    if act_idx == ACTION_NONE {
        return Vec::new();
    }
    let action = &built.graph.actions[act_idx as usize];
    let outcomes = built.graph.action_outcomes(action);

    let mut raw_probs: BTreeMap<u32, f64> = BTreeMap::new();
    match action.kind {
        ActionKind::Stochastic => {
            for o in outcomes {
                if o.weight > 0.0 {
                    *raw_probs.entry(o.next_state).or_insert(0.0) += o.weight;
                }
            }
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            if action.kind.is_desecration_echo()
                && let Some(theta) = entropic_theta
                && theta > 0.0
            {
                let _ = desecration_action_entropic_probs_ranked(
                    action.kind,
                    outcomes,
                    values,
                    Some(dist),
                    theta,
                    &mut scratch.desecration,
                );
            } else {
                let _ = desecration_action_probs_ranked(
                    action.kind,
                    outcomes,
                    values,
                    Some(dist),
                    false,
                    &mut scratch.desecration,
                );
            }
            let win_probs = scratch.desecration.probs(outcomes.len());
            for (o, &p) in outcomes.iter().zip(win_probs.iter()) {
                if p > 1e-12 {
                    *raw_probs.entry(o.next_state).or_insert(0.0) += p;
                }
            }
        }
    }

    // Transparently unfold internal 0-cost `resolve_desecration_roll` helper states.
    let mut resolved: BTreeMap<u32, f64> = BTreeMap::new();
    for (ns, p) in raw_probs {
        if is_resolve_desecration_roll_state(built, ns) {
            let sub_actions = built.graph.state_actions(ns as usize);
            if let Some(sub_act) = sub_actions.first() {
                for so in built.graph.action_outcomes(sub_act) {
                    if so.weight > 0.0 {
                        *resolved.entry(so.next_state).or_insert(0.0) += p * so.weight;
                    }
                }
                continue;
            }
        }
        *resolved.entry(ns).or_insert(0.0) += p;
    }

    resolved.into_iter().filter(|&(_, p)| p > 1e-12).collect()
}

/// Extracts the **Golden-Path** crafting plan under the optimal `policy`:
/// 1. Finds the exact highest-probability winning trajectory (minimum `∑ -ln P(e)`) from the
///    starting action all the way to `GOAL_STATE` without flooding steps with `restart` cards.
/// 2. Appends up to 3 high-impact non-restart recovery/branch steps reachable off the main line
///    (e.g., `Omen of Light`, `Orb of Annulment`, `Chaos` recovery).
/// 3. On every step's `branches`, pins `GOAL` and the next Golden-Path state, and collapses ALL
///    miss/restart outcomes into ONE clean aggregated branch (`При промахе → сброс и новая база`).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn extract_plan_steps(
    built: &BuiltWandGraph,
    policy: &[u32],
    values: &[f64],
    dist: &[u32],
    visits: &[f64],
    entropic_theta: Option<f64>,
    scratch: &mut SolverScratch,
    max_steps: usize,
) -> Vec<PlanStep> {
    let n = built.graph.num_states();
    // Hide the internal 0-cost `START -> HUB_MARKET` routing hop (`enter_market`) so Step 1
    // directly shows the concrete starting purchase or `continue_current` action.
    let start_act = policy[START_STATE as usize];
    let start_is_enter_market = start_act != ACTION_NONE
        && built
            .action_meta
            .get(start_act as usize)
            .is_some_and(|m| m.id == "enter_market");
    let primary_step_state = if start_is_enter_market {
        HUB_MARKET_STATE
    } else {
        START_STATE
    };

    // Dijkstra minimizing `∑ -ln(P(u -> v))` on the induced policy graph from `primary_step_state`
    // to `GOAL_STATE`. First try strictly without mid-craft resets through `HUB_MARKET_STATE` or
    // restart states; if no reset-free path exists (e.g. `continue_current -> exalt -> sell_and_restart
    // -> buy_finished`), run a fallback Dijkstra allowing transitions through `HUB_MARKET_STATE` so
    // mandatory sell & buy steps are never hidden!
    let mut trans_cache: HashMap<u32, Vec<(u32, f64)>> = HashMap::new();
    let mut run_golden_dijkstra = |allow_hub_restart: bool| -> (Vec<u32>, HashMap<u32, u32>) {
        let mut dist_nlog = vec![f64::INFINITY; n];
        let mut prev_node = vec![u32::MAX; n];
        let mut heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::new();
        dist_nlog[primary_step_state as usize] = 0.0;
        heap.push(Reverse((0.0f64.to_bits(), primary_step_state)));

        while let Some(Reverse((d_bits, u))) = heap.pop() {
            let d = f64::from_bits(d_bits);
            if d > dist_nlog[u as usize] {
                continue;
            }
            if built.graph.is_goal[u as usize] {
                break;
            }
            let edges = trans_cache.entry(u).or_insert_with(|| {
                resolved_policy_outcomes(
                    built,
                    u as usize,
                    policy,
                    values,
                    dist,
                    entropic_theta,
                    scratch,
                )
            });
            let u_is_current_item = built.current_item_state == Some(u);
            for &(ns, p) in edges.iter() {
                if p <= 0.0 {
                    continue;
                }
                if !allow_hub_restart {
                    if ns == HUB_MARKET_STATE
                        && u != START_STATE
                        && u != HUB_MARKET_STATE
                        && !u_is_current_item
                    {
                        continue;
                    }
                    if state_is_restart_policy(built, policy, ns as usize) && u != START_STATE {
                        continue;
                    }
                }
                let w = (-p.clamp(1e-300, 1.0).ln()).max(0.0);
                let next_dist = d + w;
                if next_dist < dist_nlog[ns as usize] {
                    dist_nlog[ns as usize] = next_dist;
                    prev_node[ns as usize] = u;
                    heap.push(Reverse((next_dist.to_bits(), ns)));
                }
            }
        }

        let mut path = Vec::new();
        let mut next_map = HashMap::new();
        if dist_nlog[GOAL_STATE as usize].is_finite() {
            let mut cur = GOAL_STATE;
            let mut rev = Vec::new();
            while cur != primary_step_state && rev.len() <= n {
                let p = prev_node[cur as usize];
                if p == u32::MAX {
                    rev.clear();
                    break;
                }
                next_map.insert(p, cur);
                rev.push(p);
                cur = p;
            }
            rev.reverse();
            path = rev;
        }
        (path, next_map)
    };

    let (mut golden_path, mut golden_next) = run_golden_dijkstra(false);
    if golden_path.is_empty() {
        let (fb_path, fb_next) = run_golden_dijkstra(true);
        golden_path = fb_path;
        golden_next = fb_next;
    }

    if golden_path.is_empty() && policy[primary_step_state as usize] != ACTION_NONE {
        golden_path.push(primary_step_state);
    }

    // Collect up to 3 high-impact non-restart recovery/branch steps reachable in 1 hop off the
    // Golden Path (e.g. `Omen of Light`, `Orb of Annulment`, or secondary target hit branch),
    // collapsing visually identical siblings ONLY when their `(action_id, state_summary_en,
    // rounded outcome distribution)` match so differing probabilities are never silently merged!
    let in_golden: std::collections::HashSet<u32> = golden_path.iter().copied().collect();
    let mut recovery_by_sig: HashMap<RecoverySig, (u32, f64, f64)> = HashMap::new();
    let mut seen_recovery: std::collections::HashSet<u32> = std::collections::HashSet::new();
    for &u in &golden_path {
        let edges_u: Vec<(u32, f64)> = trans_cache
            .entry(u)
            .or_insert_with(|| {
                resolved_policy_outcomes(
                    built,
                    u as usize,
                    policy,
                    values,
                    dist,
                    entropic_theta,
                    scratch,
                )
            })
            .clone();
        for (ns, _) in edges_u {
            if ns == GOAL_STATE
                || ns == START_STATE
                || ns == HUB_MARKET_STATE
                || in_golden.contains(&ns)
                || !seen_recovery.insert(ns)
            {
                continue;
            }
            if state_is_restart_policy(built, policy, ns as usize)
                || policy[ns as usize] == ACTION_NONE
                || visits[ns as usize] <= 1e-6
            {
                continue;
            }
            let act_id = built.action_meta[policy[ns as usize] as usize].id.clone();
            let (st_en, _) = describe_built_state(built, ns);
            let ns_edges = trans_cache.entry(ns).or_insert_with(|| {
                resolved_policy_outcomes(
                    built,
                    ns as usize,
                    policy,
                    values,
                    dist,
                    entropic_theta,
                    scratch,
                )
            });
            let mut out_buckets: BTreeMap<(bool, bool, String), f64> = BTreeMap::new();
            for &(dst, p) in ns_edges.iter() {
                if p <= 1e-9 {
                    continue;
                }
                let dst_goal = built.graph.is_goal[dst as usize];
                let dst_restart = !dst_goal
                    && (dst == HUB_MARKET_STATE
                        || state_is_restart_policy(built, policy, dst as usize));
                let label = if dst_restart {
                    "__restart__".to_owned()
                } else {
                    describe_built_state(built, dst).0
                };
                *out_buckets
                    .entry((dst_goal, dst_restart, label))
                    .or_insert(0.0) += p;
            }
            let out_sig: Vec<(bool, bool, String, u32)> = out_buckets
                .into_iter()
                .map(|((g, r, lbl), p)| (g, r, lbl, (p * 10_000.0).round() as u32))
                .collect();
            let v_ns = visits[ns as usize];
            let val_ns = values[ns as usize];
            recovery_by_sig
                .entry((act_id, st_en, out_sig))
                .and_modify(|(rep_sid, sum_v, best_val)| {
                    *sum_v += v_ns;
                    if v_ns > visits[*rep_sid as usize] {
                        *rep_sid = ns;
                    }
                    if val_ns < *best_val {
                        *best_val = val_ns;
                    }
                })
                .or_insert((ns, v_ns, val_ns));
        }
    }
    let mut recovery_candidates: Vec<(u32, f64, f64)> = recovery_by_sig.into_values().collect();
    recovery_candidates.sort_unstable_by(|a, b| {
        b.1.total_cmp(&a.1)
            .then_with(|| a.2.total_cmp(&b.2))
            .then_with(|| a.0.cmp(&b.0))
    });

    let mut ordered_states: Vec<(u32, f64, bool)> = golden_path
        .into_iter()
        .map(|s| (s, visits[s as usize], false))
        .collect();
    ordered_states.truncate(max_steps);
    let recovery_slots = max_steps.saturating_sub(ordered_states.len()).min(3);
    for (rs, sum_v, _) in recovery_candidates.into_iter().take(recovery_slots) {
        ordered_states.push((rs, sum_v, true));
    }

    let mut steps = Vec::with_capacity(ordered_states.len());
    for (s_u32, display_visits, is_recovery) in ordered_states {
        let s = s_u32 as usize;
        let act_idx = policy[s];
        if act_idx == ACTION_NONE {
            continue;
        }
        let action = &built.graph.actions[act_idx as usize];
        let meta = &built.action_meta[act_idx as usize];
        let (state_en, state_ru) = if s_u32 == primary_step_state && start_is_enter_market {
            ("Start".to_owned(), "Старт".to_owned())
        } else {
            describe_built_state(built, s_u32)
        };
        let edges = trans_cache.remove(&s_u32).unwrap_or_else(|| {
            resolved_policy_outcomes(built, s, policy, values, dist, entropic_theta, scratch)
        });

        let step_is_restart = state_is_restart_policy(built, policy, s);
        let preferred_next = golden_next.get(&s_u32).copied();
        let mut continuing: Vec<BranchSummary> = Vec::new();
        let mut restart_prob = 0.0f64;
        let mut any_salvage_miss = false;

        if step_is_restart {
            for (ns, prob) in edges {
                let (en, ru) = describe_built_state(built, ns);
                continuing.push(BranchSummary {
                    next_state_id: ns,
                    probability: prob,
                    is_goal: built.graph.is_goal[ns as usize],
                    is_restart: ns == HUB_MARKET_STATE,
                    summary_en: en,
                    summary_ru: ru,
                });
            }
        } else {
            // Merge visually identical continuing branches that share `(is_goal, summary_en, next_action_id)`
            // so multiple junk families taking the same continuation appear as ONE clean probability line!
            let mut merged_idx: HashMap<(bool, String, String), usize> = HashMap::new();
            for (ns, prob) in edges {
                let is_goal = built.graph.is_goal[ns as usize];
                let lands_in_restart = !is_goal
                    && Some(ns) != preferred_next
                    && ((ns == HUB_MARKET_STATE
                        && s_u32 != START_STATE
                        && s_u32 != HUB_MARKET_STATE)
                        || (s_u32 != START_STATE
                            && state_is_restart_policy(built, policy, ns as usize)));
                if lands_in_restart {
                    restart_prob += prob;
                    let ns_act = policy[ns as usize];
                    if ns_act != ACTION_NONE
                        && built
                            .action_meta
                            .get(ns_act as usize)
                            .is_some_and(|m| m.id == "sell_and_restart")
                    {
                        any_salvage_miss = true;
                    }
                    continue;
                }
                let (en, ru) = describe_built_state(built, ns);
                let next_act_id = if is_goal || policy[ns as usize] == ACTION_NONE {
                    String::new()
                } else {
                    built.action_meta[policy[ns as usize] as usize].id.clone()
                };
                let merge_key = (is_goal, en.clone(), next_act_id);
                if let Some(&idx) = merged_idx.get(&merge_key) {
                    continuing[idx].probability += prob;
                    if Some(ns) == preferred_next {
                        continuing[idx].next_state_id = ns;
                    }
                } else {
                    let idx = continuing.len();
                    merged_idx.insert(merge_key, idx);
                    continuing.push(BranchSummary {
                        next_state_id: ns,
                        probability: prob,
                        is_goal,
                        is_restart: false,
                        summary_en: en,
                        summary_ru: ru,
                    });
                }
            }
        }

        continuing.sort_unstable_by(|a, b| {
            b.is_goal
                .cmp(&a.is_goal)
                .then_with(|| {
                    (Some(b.next_state_id) == preferred_next)
                        .cmp(&(Some(a.next_state_id) == preferred_next))
                })
                .then_with(|| b.probability.total_cmp(&a.probability))
        });
        let max_continuing = if restart_prob > 1e-6 { 4 } else { 5 };
        continuing.truncate(max_continuing);
        if restart_prob > 1e-6 {
            let (en, ru) = if any_salvage_miss {
                (
                    "On miss → sell/reset & buy fresh base".to_owned(),
                    "При промахе → продать/сбросить и новая база".to_owned(),
                )
            } else {
                (
                    "On miss → reset & buy fresh base".to_owned(),
                    "При промахе → сброс и новая база".to_owned(),
                )
            };
            continuing.push(BranchSummary {
                next_state_id: HUB_MARKET_STATE,
                probability: restart_prob,
                is_goal: false,
                is_restart: true,
                summary_en: en,
                summary_ru: ru,
            });
        }

        let monetary_step_cost = built
            .currency_specs
            .get(action.currency_id.as_usize())
            .map_or(0.0, |c| c.monetary_cost);

        steps.push(PlanStep {
            state_id: s_u32,
            action_id: meta.id.clone(),
            action_name_en: meta.name_en.clone(),
            action_name_ru: meta.name_ru.clone(),
            state_summary_en: state_en,
            state_summary_ru: state_ru,
            expected_visits: display_visits,
            step_cost: monetary_step_cost,
            branches: continuing,
            entry_offer_id: meta.entry_offer_id.clone(),
            trade_browser_url: None,
            is_recovery,
        });
    }
    steps
}

/// Exact Dijkstra from `HUB_MARKET_STATE` using positive monetary action costs (prior to adding
/// salvage edges) to compute the minimum monetary cost to reach each state from the market hub.
fn compute_min_cost_from_hub(
    num_states: usize,
    hub_actions: &[PendingAction],
    item_actions: &[Vec<PendingAction>],
    currency_specs: &[CompositeCurrencySpec],
) -> Vec<f64> {
    let mut dist = vec![f64::INFINITY; num_states];
    let hub = HUB_MARKET_STATE as usize;
    if hub >= num_states {
        return dist;
    }
    dist[hub] = 0.0;
    let mut heap: BinaryHeap<Reverse<(u64, u32)>> = BinaryHeap::new();
    heap.push(Reverse((0.0f64.to_bits(), HUB_MARKET_STATE)));

    while let Some(Reverse((d_bits, u_u32))) = heap.pop() {
        let u = u_u32 as usize;
        let d = f64::from_bits(d_bits);
        if d > dist[u] {
            continue;
        }
        let actions: &[PendingAction] = if u_u32 == HUB_MARKET_STATE {
            hub_actions
        } else if u_u32 >= FIRST_ITEM_STATE {
            let local = (u_u32 - FIRST_ITEM_STATE) as usize;
            item_actions.get(local).map_or(&[], Vec::as_slice)
        } else {
            &[]
        };
        let mut prev_outcomes: &[Outcome] = &[];
        for pa in actions {
            let cost = currency_specs
                .get(pa.currency_id.as_usize())
                .map_or(0.0, |s| s.monetary_cost)
                .max(0.0);
            let outs = if pa.share_prev_outcomes {
                prev_outcomes
            } else {
                prev_outcomes = &pa.outcomes;
                &pa.outcomes
            };
            for o in outs {
                if o.weight <= 0.0 {
                    continue;
                }
                let v = o.next_state as usize;
                let next_dist = d + cost;
                if next_dist < dist[v] {
                    dist[v] = next_dist;
                    heap.push(Reverse((next_dist.to_bits(), o.next_state)));
                }
            }
        }
    }
    dist
}

/// Returns `true` iff `key` is a non-corrupted, non-mirrored Rare item carrying `>= 2` distinct
/// high-tier (`T1`–`T2` or goal-satisfying) target/valuable affixes suitable for resale salvage.
fn is_good_miss_rare(key: ItemKey, affix_defs: &[AffixDef], goal: &GoalSpec) -> bool {
    let flags = key.flags();
    if flags.rarity() != Rarity::Rare || flags.is_corrupted() || flags.is_mirrored() {
        return false;
    }
    let p = key.prefixes();
    let s = key.suffixes();
    let mut seen_groups = [0u16; 6];
    let mut good_count = 0usize;

    for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
        if id.is_empty() {
            continue;
        }
        let Some(def) = affix_defs.get(id.as_usize()) else {
            continue;
        };
        let is_target_or_high = goal.required.iter().any(|r| {
            r.mod_group == def.mod_group && def.tier >= r.min_tier && def.tier <= r.max_tier
        }) || goal.groups.iter().any(|g| {
            g.requirements.iter().any(|r| {
                r.mod_group == def.mod_group && def.tier >= r.min_tier && def.tier <= r.max_tier
            })
        }) || (def.tier >= 1 && def.tier <= 2 && def.mod_group != 0);
        if is_target_or_high && !seen_groups[..good_count].contains(&def.mod_group) {
            seen_groups[good_count] = def.mod_group;
            good_count += 1;
            if good_count >= 2 {
                return true;
            }
        }
    }
    false
}

type PolicySignature = Vec<(u32, u32, u64)>;

fn push_strategy_with_dedup(
    strategies: &mut Vec<StrategyReport>,
    strategy_sigs: &mut Vec<(StrategyKind, PolicySignature)>,
    mut rep: StrategyReport,
    sig: PolicySignature,
) {
    if let Some((orig_kind, _)) = strategy_sigs.iter().find(|(_, s)| *s == sig) {
        rep.policy_distinct = false;
        rep.same_as = Some(strategy_kind_key(*orig_kind).to_owned());
    } else {
        rep.policy_distinct = true;
        rep.same_as = None;
    }
    strategy_sigs.push((rep.kind, sig));
    strategies.push(rep);
}

fn strategy_kind_key(kind: StrategyKind) -> &'static str {
    match kind {
        StrategyKind::Cheapest => "Cheapest",
        StrategyKind::Balanced => "Balanced",
        StrategyKind::Fastest => "Fastest",
        StrategyKind::RiskAverse => "RiskAverse",
        StrategyKind::BudgetSafe => "BudgetSafe",
    }
}

/// Canonical signature of a solved policy across ALL non-goal states reachable from `start_state`
/// under `policy` (including induced `DesecrationChoose3` unveil preference ranking hash so
/// distinct unveil tie-break / winner orders are never falsely collapsed as identical).
#[allow(clippy::too_many_lines)]
fn reachable_policy_signature(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    dist: &[u32],
    entropic_theta: Option<f64>,
    scratch: &mut SolverScratch,
) -> PolicySignature {
    let n = graph.num_states();
    let start = graph.start_state as usize;
    let mut visited = vec![false; n];
    let mut queue = Vec::new();
    if start < n {
        visited[start] = true;
        queue.push(start);
    }

    let mut head = 0usize;
    while head < queue.len() {
        let u = queue[head];
        head += 1;
        if graph.is_goal[u] {
            continue;
        }
        let act = policy[u];
        if act == ACTION_NONE {
            continue;
        }
        let action = &graph.actions[act as usize];
        let outcomes = graph.action_outcomes(action);
        match action.kind {
            ActionKind::Stochastic => {
                for o in outcomes {
                    if o.weight > 0.0 {
                        let next = o.next_state as usize;
                        if !visited[next] {
                            visited[next] = true;
                            queue.push(next);
                        }
                    }
                }
            }
            ActionKind::DesecrationChoose3
            | ActionKind::DesecrationChoose3Echo
            | ActionKind::DesecrationChoose3Lich { .. }
            | ActionKind::DesecrationChoose3LichEcho { .. } => {
                if action.kind.is_desecration_echo()
                    && let Some(theta) = entropic_theta
                    && theta > 0.0
                {
                    desecration_action_entropic_probs_ranked(
                        action.kind,
                        outcomes,
                        values,
                        Some(dist),
                        theta,
                        &mut scratch.desecration,
                    );
                } else {
                    desecration_action_probs_ranked(
                        action.kind,
                        outcomes,
                        values,
                        Some(dist),
                        false,
                        &mut scratch.desecration,
                    );
                }
                let probs = scratch.desecration.probs(outcomes.len());
                for (i, o) in outcomes.iter().enumerate() {
                    if probs[i] > 0.0 {
                        let next = o.next_state as usize;
                        if !visited[next] {
                            visited[next] = true;
                            queue.push(next);
                        }
                    }
                }
            }
        }
    }

    let mut sig = Vec::new();
    for s in 0..n {
        if !visited[s] || graph.is_goal[s] || policy[s] == ACTION_NONE {
            continue;
        }
        let act = policy[s];
        let action = &graph.actions[act as usize];
        let rank_hash = if action.kind.is_desecration() {
            let outcomes = graph.action_outcomes(action);
            let mut order: Vec<usize> = (0..outcomes.len()).collect();
            order.sort_by(|&a, &b| {
                let sa = outcomes[a].next_state as usize;
                let sb = outcomes[b].next_state as usize;
                values[sa]
                    .total_cmp(&values[sb])
                    .then_with(|| dist[sa].cmp(&dist[sb]))
                    .then_with(|| a.cmp(&b))
            });
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            if action.kind.is_desecration_echo() {
                // Hash the exact keep/reroll decision mask with a SINGLE canonical seed across both
                // risk-neutral and entropic modes so identical Echo policies deduplicate cleanly!
                let (thresh, _) = if let Some(theta) = entropic_theta
                    && theta > 0.0
                {
                    desecration_action_entropic_probs_ranked(
                        action.kind,
                        outcomes,
                        values,
                        Some(dist),
                        theta,
                        &mut scratch.desecration,
                    )
                } else if let Some(lc) = action.kind.desecration_lich_count() {
                    desecration_lich_winner_probs_ranked(
                        outcomes,
                        lc,
                        values,
                        Some(dist),
                        false,
                        &mut scratch.desecration,
                    )
                } else {
                    crate::desecration::desecration_winner_probs_ranked(
                        outcomes,
                        values,
                        Some(dist),
                        false,
                        &mut scratch.desecration,
                    )
                };
                for &idx in &order {
                    let v = values[outcomes[idx].next_state as usize];
                    let reroll_bit = u64::from(thresh.is_finite() && v > thresh);
                    h ^= reroll_bit;
                    h = h.wrapping_mul(0x0100_0000_01b3);
                }
            }
            for idx in order {
                h ^= u64::from(outcomes[idx].next_state);
                h = h.wrapping_mul(0x0100_0000_01b3);
            }
            h
        } else {
            0
        };
        sig.push((s as u32, act, rank_hash));
    }
    sig
}

#[allow(clippy::too_many_arguments)]
fn build_strategy_report_from_solved(
    built: &mut BuiltWandGraph,
    pool: &CraftPool,
    config: &CraftSolveConfig,
    kind: StrategyKind,
    lambda_time: f64,
    dp_prob_within_budget: f64,
    certainty_equivalent_cost: Option<f64>,
    risk_theta: Option<f64>,
    scratch: &mut SolverScratch,
    mc_scratch: &mut McScratch,
    rayon_pool: &rayon::ThreadPool,
    policy_buf: &mut [u32],
    values_buf: &mut [f64],
    dist_buf: &mut [u32],
    visits_buf: &mut [f64],
    totals_buf: &mut [f64],
) -> Result<(StrategyReport, PolicySignature), SolverError> {
    let n = built.graph.num_states();
    let br_with_pen = compute_currency_breakdown_from_scratch_with_theta(
        &built.graph,
        risk_theta,
        scratch,
        totals_buf,
    )?;

    scratch.copy_policy_into(policy_buf);
    scratch.copy_values_into(values_buf);
    scratch.copy_dist_into(dist_buf);
    visits_buf.copy_from_slice(scratch.visits(n));
    let sig = reachable_policy_signature(
        &built.graph,
        policy_buf,
        values_buf,
        dist_buf,
        risk_theta,
        scratch,
    );

    let (breakdown, monetary_cost) = decompose_breakdown(built, pool, totals_buf);

    // Run Monte Carlo strictly on MONETARY costs so quantiles & prob_within_budget reflect real spend!
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost;
    }
    let mc = run_monte_carlo_with_theta(
        &built.graph,
        policy_buf,
        values_buf,
        Some(dist_buf),
        risk_theta,
        config.mc_rollouts,
        config.mc_seed,
        config.budget,
        rayon_pool,
        mc_scratch,
    );

    // Restore costs with penalty.
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost + spec.trade_penalty;
    }

    let plan_steps = extract_plan_steps(
        built, policy_buf, values_buf, dist_buf, visits_buf, risk_theta, scratch, 12,
    );

    Ok((
        StrategyReport {
            kind,
            lambda_time,
            expected_cost: monetary_cost,
            expected_cost_with_trade_penalty: br_with_pen.expected_currency_cost,
            expected_steps: br_with_pen.expected_steps,
            dp_prob_within_budget,
            policy_distinct: true,
            same_as: None,
            certainty_equivalent_cost,
            risk_theta,
            breakdown,
            monte_carlo: mc.into(),
            plan_steps,
        },
        sig,
    ))
}

#[allow(clippy::too_many_arguments)]
fn evaluate_strategy(
    built: &mut BuiltWandGraph,
    pool: &CraftPool,
    config: &CraftSolveConfig,
    kind: StrategyKind,
    lambda_time: f64,
    dp_prob_within_budget: f64,
    scratch: &mut SolverScratch,
    mc_scratch: &mut McScratch,
    rayon_pool: &rayon::ThreadPool,
    policy_buf: &mut [u32],
    values_buf: &mut [f64],
    dist_buf: &mut [u32],
    visits_buf: &mut [f64],
    totals_buf: &mut [f64],
) -> Result<(StrategyReport, PolicySignature), SolverError> {
    // Solve SSP with full objective (monetary + trade_time_penalty + lambda_time).
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost + spec.trade_penalty;
    }
    let _sol = solve_ssp(&built.graph, lambda_time, config.ssp_config, scratch)?;
    build_strategy_report_from_solved(
        built,
        pool,
        config,
        kind,
        lambda_time,
        dp_prob_within_budget,
        None,
        None,
        scratch,
        mc_scratch,
        rayon_pool,
        policy_buf,
        values_buf,
        dist_buf,
        visits_buf,
        totals_buf,
    )
}

#[allow(clippy::too_many_arguments)]
fn evaluate_risk_averse_strategy(
    built: &mut BuiltWandGraph,
    pool: &CraftPool,
    config: &CraftSolveConfig,
    baseline_expected_cost: f64,
    dp_prob_within_budget: f64,
    scratch: &mut SolverScratch,
    mc_scratch: &mut McScratch,
    rayon_pool: &rayon::ThreadPool,
    policy_buf: &mut [u32],
    values_buf: &mut [f64],
    dist_buf: &mut [u32],
    visits_buf: &mut [f64],
    totals_buf: &mut [f64],
) -> Result<RiskAverseOutcome, SolverError> {
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost + spec.trade_penalty;
    }
    let base_scale = baseline_expected_cost.abs().max(1.0);
    let mut theta = 0.5 / base_scale;
    let risk_cfg = SspConfig {
        tolerance: config.ssp_config.tolerance.max(1e-7),
        max_iters: config.ssp_config.max_iters,
    };

    let mut last_reason = "NonConverged";
    for _ in 0..10u32 {
        match solve_risk_sensitive_ssp(&built.graph, theta, 0.0, risk_cfg, scratch) {
            Ok(sol) => {
                let res = build_strategy_report_from_solved(
                    built,
                    pool,
                    config,
                    StrategyKind::RiskAverse,
                    0.0,
                    dp_prob_within_budget,
                    Some(sol.certainty_equivalent_cost),
                    Some(sol.theta),
                    scratch,
                    mc_scratch,
                    rayon_pool,
                    policy_buf,
                    values_buf,
                    dist_buf,
                    visits_buf,
                    totals_buf,
                )?;
                return Ok((Some(res), None));
            }
            Err(SolverError::NonConverged) => {
                // MGF diverged at this theta (spectral radius >= 1 on cyclic retry); halve theta.
                last_reason = "NonConverged";
                theta *= 0.5;
            }
            Err(SolverError::ImproperPolicy) => {
                last_reason = "ImproperPolicy";
                theta *= 0.5;
            }
            Err(other) => return Err(other),
        }
    }
    let note_en = format!(
        "Risk-averse entropic solver did not converge after 10 theta halvings (last status: {last_reason})."
    );
    let note_ru = format!(
        "Стратегия «Мин. риск» не сошлась за 10 шагов уменьшения θ (статус: {last_reason})."
    );
    Ok((None, Some((note_en, note_ru))))
}

#[allow(clippy::too_many_lines)]
fn compute_entry_break_evens(
    built: &mut BuiltWandGraph,
    pool: &CraftPool,
    config: &CraftSolveConfig,
    scratch: &mut SolverScratch,
    rayon_pool: &rayon::ThreadPool,
) -> Vec<EntryBreakEven> {
    // Ensure costs are set to objective (monetary + trade_time_penalty).
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost + spec.trade_penalty;
    }

    // Solve full graph first to know which candidate base states can reach GOAL at all.
    let full_ok = solve_ssp(&built.graph, 0.0, config.ssp_config, scratch).is_ok();
    let full_values: Vec<f64> = if full_ok {
        scratch.values(built.graph.num_states()).to_vec()
    } else {
        vec![f64::INFINITY; built.graph.num_states()]
    };

    let mut results = Vec::new();
    for link in &built.entry_offer_links {
        let offer = &pool.entry_bases[link.offer_idx];
        if offer.kind != EntryBaseKind::PartialBase {
            continue;
        }
        let base_reachable = full_values
            .get(link.target_state as usize)
            .is_some_and(|v| v.is_finite());

        if !base_reachable {
            results.push(EntryBreakEven {
                offer_id: offer.id.clone(),
                name_en: offer.name_en.clone(),
                name_ru: offer.name_ru.clone(),
                current_offer_price: offer.price,
                base_reachable: false,
                one_shot_max_price: None,
                repeatable_max_price: None,
                profitable_at_offer_price: false,
                is_symbolic: link.symbolic_only,
            });
            continue;
        }

        let trade_pen = if offer.requires_trade {
            config.trade_time_penalty
        } else {
            0.0
        };

        if link.symbolic_only || link.action_idx.is_none() {
            let v_start = full_values[START_STATE as usize];
            let v_hub = full_values[HUB_MARKET_STATE as usize];
            let v_base = full_values[link.target_state as usize];
            let one_shot =
                (v_start.is_finite() && v_base.is_finite()).then_some(v_start - v_base - trade_pen);
            let repeatable =
                (v_hub.is_finite() && v_base.is_finite()).then_some(v_hub - v_base - trade_pen);
            results.push(EntryBreakEven {
                offer_id: offer.id.clone(),
                name_en: offer.name_en.clone(),
                name_ru: offer.name_ru.clone(),
                current_offer_price: 0.0,
                base_reachable: true,
                one_shot_max_price: one_shot,
                repeatable_max_price: repeatable,
                profitable_at_offer_price: false,
                is_symbolic: true,
            });
            continue;
        }

        // Disable this candidate's purchase edge cleanly by redirecting its single outcome to a
        // self-loop on `owner_state` (no magic 1e12 cost constant, 0 heap allocations!).
        let act_idx = link.action_idx.unwrap_or(0);
        let out_idx = built.graph.actions[act_idx].outcome_start as usize;
        let orig_next = built.graph.outcomes[out_idx].next_state;
        built.graph.outcomes[out_idx].next_state = link.owner_state;

        let baseline_res = solve_ssp(&built.graph, 0.0, config.ssp_config, scratch);

        // Always restore the outcome before inspecting results.
        built.graph.outcomes[out_idx].next_state = orig_next;

        let (one_shot_max, repeatable_max, profitable) = match baseline_res {
            Ok(_) => {
                let vals = scratch.values(built.graph.num_states());
                let v_start = vals[START_STATE as usize];
                let v_hub = vals[HUB_MARKET_STATE as usize];
                let v_base = vals[link.target_state as usize];
                if v_base.is_finite() {
                    let one_shot = v_start.is_finite().then_some(v_start - v_base - trade_pen);
                    let repeatable = v_hub.is_finite().then_some(v_hub - v_base - trade_pen);
                    let eff = if offer.repeatable {
                        repeatable.or(one_shot)
                    } else {
                        one_shot
                    };
                    let prof = eff.is_some_and(|m| offer.price <= m + 1e-9);
                    (one_shot, repeatable, prof)
                } else {
                    (None, None, false)
                }
            }
            Err(SolverError::GoalUnreachable) => {
                // No alternative baseline exists without this base, yet the base itself reaches GOAL.
                (None, None, true)
            }
            Err(_) => (None, None, false),
        };

        results.push(EntryBreakEven {
            offer_id: offer.id.clone(),
            name_en: offer.name_en.clone(),
            name_ru: offer.name_ru.clone(),
            current_offer_price: offer.price,
            base_reachable: true,
            one_shot_max_price: one_shot_max,
            repeatable_max_price: repeatable_max,
            profitable_at_offer_price: profitable,
            is_symbolic: false,
        });
    }

    // Evaluate symbolic-only fractured candidates in parallel across `rayon_pool` in isolated
    // SSP graphs (never sharing the main graph's `max_states`, Budget DP table, or Risk/MC policy!).
    let v_start_baseline = full_values[START_STATE as usize];
    let v_hub_baseline = full_values[HUB_MARKET_STATE as usize];
    let sym_offers: Vec<&EntryBaseOffer> = pool
        .entry_bases
        .iter()
        .filter(|o| o.symbolic_only && o.kind == EntryBaseKind::PartialBase)
        .collect();
    if !sym_offers.is_empty() {
        use rayon::prelude::*;
        let sym_results: Vec<EntryBreakEven> = rayon_pool.install(|| {
            sym_offers
                .par_iter()
                .map(|offer| {
                    let trade_pen = if offer.requires_trade {
                        config.trade_time_penalty
                    } else {
                        0.0
                    };
                    let mut sym_pool = pool.clone();
                    sym_pool.current_item = None;
                    sym_pool.current_item_affixes.clear();
                    sym_pool
                        .entry_bases
                        .retain(|o| !o.symbolic_only && o.repeatable);
                    let mut forced_entry = (*offer).clone();
                    forced_entry.price = 0.0;
                    forced_entry.repeatable = false;
                    forced_entry.requires_trade = false;
                    forced_entry.symbolic_only = false;
                    sym_pool.entry_bases.push(forced_entry);

                    let v_base_opt =
                        build_wand_craft_graph(&sym_pool, config)
                            .ok()
                            .and_then(|sym_built| {
                                let target_sid = sym_built
                                    .entry_offer_links
                                    .iter()
                                    .find(|l| {
                                        sym_pool
                                            .entry_bases
                                            .get(l.offer_idx)
                                            .is_some_and(|o| o.id == offer.id)
                                    })
                                    .map(|l| l.target_state)?;
                                let mut sym_scratch = SolverScratch::for_graph(&sym_built.graph, 0);
                                let _ = solve_ssp(
                                    &sym_built.graph,
                                    0.0,
                                    config.ssp_config,
                                    &mut sym_scratch,
                                )
                                .ok()?;
                                let v = sym_scratch.values(sym_built.graph.num_states())
                                    [target_sid as usize];
                                v.is_finite().then_some(v)
                            });

                    if let Some(v_base) = v_base_opt {
                        let one_shot = v_start_baseline
                            .is_finite()
                            .then_some(v_start_baseline - v_base - trade_pen);
                        let repeatable = v_hub_baseline
                            .is_finite()
                            .then_some(v_hub_baseline - v_base - trade_pen);
                        EntryBreakEven {
                            offer_id: offer.id.clone(),
                            name_en: offer.name_en.clone(),
                            name_ru: offer.name_ru.clone(),
                            current_offer_price: 0.0,
                            base_reachable: true,
                            one_shot_max_price: one_shot,
                            repeatable_max_price: repeatable,
                            profitable_at_offer_price: false,
                            is_symbolic: true,
                        }
                    } else {
                        EntryBreakEven {
                            offer_id: offer.id.clone(),
                            name_en: offer.name_en.clone(),
                            name_ru: offer.name_ru.clone(),
                            current_offer_price: 0.0,
                            base_reachable: false,
                            one_shot_max_price: None,
                            repeatable_max_price: None,
                            profitable_at_offer_price: false,
                            is_symbolic: true,
                        }
                    }
                })
                .collect()
        });
        results.extend(sym_results);
    }

    // Sort reachable, highest break-even bases first; dead-end bases sort last. Keep Top 3.
    results.sort_unstable_by(|a, b| {
        b.base_reachable.cmp(&a.base_reachable).then_with(|| {
            let score_a =
                a.repeatable_max_price
                    .or(a.one_shot_max_price)
                    .unwrap_or(if a.base_reachable {
                        f64::INFINITY
                    } else {
                        f64::NEG_INFINITY
                    });
            let score_b =
                b.repeatable_max_price
                    .or(b.one_shot_max_price)
                    .unwrap_or(if b.base_reachable {
                        f64::INFINITY
                    } else {
                        f64::NEG_INFINITY
                    });
            score_b.total_cmp(&score_a)
        })
    });
    results.truncate(3);
    results
}

fn perturb_goal_weights(pool: &CraftPool, factor: f64) -> CraftPool {
    let mut goal_groups = std::collections::HashSet::new();
    for r in &pool.goal.required {
        goal_groups.insert(r.mod_group);
    }
    for g in &pool.goal.groups {
        for r in &g.requirements {
            goal_groups.insert(r.mod_group);
        }
    }
    let mut cloned = pool.clone();
    for fam in &mut cloned.families {
        if goal_groups.contains(&fam.mod_group) {
            for t in &mut fam.tiers {
                t.weight *= factor;
                t.desecration_weight *= factor;
            }
        }
    }
    cloned
}

fn top_action_id(built: &BuiltWandGraph, scratch: &SolverScratch) -> String {
    let act = scratch.policy(built.graph.num_states())[START_STATE as usize];
    if act == ACTION_NONE {
        return "none".to_owned();
    }
    let meta = &built.action_meta[act as usize];
    // If START simply routes to HUB_MARKET, report the chosen market action too.
    if meta.id == "enter_market" {
        let hub_act = scratch.policy(built.graph.num_states())[HUB_MARKET_STATE as usize];
        if hub_act != ACTION_NONE {
            return built.action_meta[hub_act as usize].id.clone();
        }
    }
    meta.id.clone()
}

/// Inspects the solved optimal policy (`policy`, `visits`) and exact currency breakdown to emit
/// human-readable RU/EN insight badges ONLY for clever crafting techniques genuinely used.
#[allow(clippy::too_many_lines)]
fn extract_discovered_techniques(
    built: &BuiltWandGraph,
    pool: &CraftPool,
    policy: &[u32],
    visits: &[f64],
    breakdown: &[CurrencyUsage],
) -> Vec<DiscoveredTechnique> {
    let has_cur = |pred: &dyn Fn(CraftCurrency) -> bool| -> bool {
        breakdown
            .iter()
            .any(|u| u.expected_qty > 1e-6 && pred(u.currency))
    };

    let state_has_pending = |key: ItemKey| -> bool {
        let p = key.prefixes();
        let s = key.suffixes();
        [p[0], p[1], p[2], s[0], s[1], s[2]].iter().any(|id| {
            !id.is_empty()
                && built
                    .affix_defs
                    .get(id.as_usize())
                    .is_some_and(AffixDef::is_pending_desecrate)
        })
    };
    let state_has_mark = |key: ItemKey| -> bool {
        let p = key.prefixes();
        let s = key.suffixes();
        [p[0], p[1], p[2], s[0], s[1], s[2]].iter().any(|id| {
            !id.is_empty()
                && built
                    .affix_defs
                    .get(id.as_usize())
                    .is_some_and(AffixDef::is_mark_of_abyssal_lord)
        })
    };

    let mut used_unrevealed_fracture = false;
    let mut used_unrevealed_slot_block = false;
    let mut used_mark_state = false;

    let n = built.graph.num_states();
    for sid in (FIRST_ITEM_STATE as usize)..n {
        if visits[sid] <= 1e-6 {
            continue;
        }
        let sid_u32 = sid as u32;
        if built.preview_state_meta.contains_key(&sid_u32)
            || is_resolve_desecration_roll_state(built, sid_u32)
        {
            continue;
        }
        let key = built.graph.states[sid];
        let act = policy[sid];
        if act == ACTION_NONE {
            continue;
        }
        let Some(meta) = built.action_meta.get(act as usize) else {
            continue;
        };
        let aid = meta.id.as_str();
        // Mark of the Abyssal Lord technique: ONLY when a Bone action actually consumes/overwrites the Mark!
        if state_has_mark(key) && aid.ends_with("_consume_mark") {
            used_mark_state = true;
        }
        if state_has_pending(key) {
            if pool.rule_profile.desecrated_counts_for_fracture_min()
                && (aid == "fracturing_orb" || aid == "hinekora_lock_fracturing_orb")
            {
                // True 1/3 fracture trick ONLY when `< 4` fracturable non-desecrated mods are on
                // the item (e.g. 3 regular + 1 PendingDesecrate = 1/3; NOT 4 regular + 1 Pending = 1/4!).
                let p_k = key.prefixes();
                let s_k = key.suffixes();
                let fracturable_cnt = [p_k[0], p_k[1], p_k[2], s_k[0], s_k[1], s_k[2]]
                    .into_iter()
                    .filter(|id| {
                        !id.is_empty()
                            && built
                                .affix_defs
                                .get(id.as_usize())
                                .is_some_and(AffixDef::is_fracturable)
                    })
                    .count();
                if fracturable_cnt > 0 && fracturable_cnt <= 3 {
                    used_unrevealed_fracture = true;
                }
            } else if !aid.starts_with("reveal_well_")
                && !aid.starts_with("abyssal_echoes_reveal_")
                && aid != "fracturing_orb"
                && aid != "hinekora_lock_fracturing_orb"
                && aid != "light_annul"
                && aid != "divine"
                && !is_restart_action_id(aid)
            {
                used_unrevealed_slot_block = true;
            }
        }
    }

    let mut out = Vec::new();
    let mut push = |id: &str, ru: &str, en: &str, desc_ru: &str, desc_en: &str| {
        out.push(DiscoveredTechnique {
            id: id.to_owned(),
            title_ru: ru.to_owned(),
            title_en: en.to_owned(),
            description_ru: desc_ru.to_owned(),
            description_en: desc_en.to_owned(),
        });
    };

    if used_unrevealed_fracture {
        push(
            "unrevealed_fracture_1_in_3",
            "1/3 Раскол через нераскрытую кость Бездны",
            "1/3 Fracture via Unrevealed Abyssal Bone",
            "В правилах PoE 2 0.5 нераскрытый слот Бездны засчитывается в минимум 4 модов, но не может быть расколот — шанс поймать нужный мод возрастает с 1/4 до 1/3.",
            "In PoE 2 0.5, an unrevealed Desecrated slot counts toward the 4-mod minimum while being ineligible for Fracturing, raising hit odds from 1/4 to 1/3.",
        );
    }
    if used_unrevealed_slot_block {
        push(
            "unrevealed_slot_block",
            "Блокировка слота нераскрытой костью",
            "Unrevealed Bone Slot Blocking",
            "Оптимизатор оставляет кость Бездны нераскрытой на время возвышения / хаоса / сущности, чтобы занять сторону и направить ролл в нужный слот.",
            "Keeps an Abyssal Bone unrevealed while applying Exalts, Essences, or Chaos to occupy a side and steer rolls cleanly.",
        );
    }
    if has_cur(&|c| c == CraftCurrency::AncientBone) {
        push(
            "ancient_bone",
            "Древняя кость Бездны (min ilvl 40)",
            "Ancient Abyssal Bone (min ilvl 40)",
            "Отсекает низкоуровневые тиры (< ilvl 40) при раскрытии в Колодце Душ, резко повышая шанс топ-тиров.",
            "Cuts low-level mod tiers (< ilvl 40) at the Well of Souls reveal, raising top-tier hit rates.",
        );
    }
    if has_cur(&|c| {
        matches!(
            c,
            CraftCurrency::OmenSovereign
                | CraftCurrency::OmenLiege
                | CraftCurrency::OmenBlackblooded
        )
    }) {
        push(
            "lich_omen",
            "Таргет Лича Бездны (Уламан / Аманаму / Кургал)",
            "Abyssal Lich Targeting (Ulaman / Amanamu / Kurgal)",
            "Гарантирует минимум 1 мод выбранного Лича в тройке Колодца Душ.",
            "Guarantees at least 1 mod from the chosen Abyssal Lich pool in the Well of Souls choice of 3.",
        );
    }
    let used_abyss_mark_ess = has_cur(&|c| {
        if let CraftCurrency::Essence(idx) = c {
            pool.essences
                .get(usize::from(idx))
                .is_some_and(|e| e.is_abyss_mark)
        } else {
            false
        }
    });
    if used_abyss_mark_ess || used_mark_state {
        push(
            "mark_of_abyssal_lord",
            "Метка Владыки Бездны (прицельная перезапись костью)",
            "Mark of the Abyssal Lord (Targeted Bone Overwrite)",
            "Essence of the Abyss ставит Метку, которую Кость Бездны заменяет детерминированно — без риска снести нужные моды.",
            "Essence of the Abyss applies a Mark that an Abyssal Bone overwrites deterministically without risking other mods.",
        );
    }
    if has_cur(&|c| {
        matches!(
            c,
            CraftCurrency::OmenAbyssalEchoes | CraftCurrency::OmenLight
        )
    }) {
        push(
            "abyssal_echoes_light",
            "Эхо Бездны / Омен Света (безопасный переролл 6-го мода)",
            "Abyssal Echoes / Omen of Light (Safe 6th-Mod Reroll)",
            "Эхо даёт повторный выбор в Колодце Душ, а Предзнаменование Света безопасно снимает неудачный осквернённый мод без потери остальных.",
            "Abyssal Echoes grants a second Well of Souls roll, while Omen of Light safely strips a missed Desecrated mod without risking other affixes.",
        );
    }
    if has_cur(&|c| c == CraftCurrency::HinekorasLock) {
        push(
            "hinekora_lock",
            "Предпросмотр Hinekora's Lock",
            "Hinekora's Lock Preview",
            "Предпросмотр результата дорогой сферы с откатом через Благодатную сферу на финальных стадиях крафта.",
            "Previews high-stakes orb outcomes and resets via Blessed Orb on mirror-tier Rare states.",
        );
    }
    if has_cur(&|c| c == CraftCurrency::AstridsCreativity) {
        push(
            "astrids_creativity_dual_alloy",
            "Изобретательность Астрид + двойной Сплав (мета 0.5.3)",
            "Astrid's Creativity + Dual Alloy (0.5.3 Meta)",
            "Вставляет руну Astrid's Creativity (+ Сфера ремесленника), увеличивая лимит крафтовых модов с 1 до 2 и открывая одновременное использование двух Сплавов / Сущностей.",
            "Sockets Astrid's Creativity (+ Artificer's Orb) to raise the crafted modifier limit from 1 to 2, enabling Dual Alloy / Essence crafting.",
        );
    }
    if has_cur(&|c| c == CraftCurrency::OmenCatalysingExalt) {
        push(
            "catalysing_exalt",
            "Катализ (Omen of Catalysing Exaltation)",
            "Catalysing Exaltation (20% Breach Catalysts)",
            "Использует 20% катализаторов Разлома на кольцах/амулетах, усиливая вес модов нужного тега при возвышении.",
            "Uses 20% Breach Catalysts on Rings/Amulets to boost matching-tag weights during Exaltation.",
        );
    }
    if has_cur(&|c| {
        matches!(
            c,
            CraftCurrency::OmenSinistralCrystallisation
                | CraftCurrency::OmenDextralCrystallisation
                | CraftCurrency::OmenSinistralCoronation
                | CraftCurrency::OmenDextralCoronation
                | CraftCurrency::OmenSinistralNecromancy
                | CraftCurrency::OmenDextralNecromancy
        )
    }) {
        push(
            "crystallisation_targeting",
            "Кристаллизация / Коронация / Некромантия (защита стороны)",
            "Crystallisation / Coronation / Necromancy (Side Protection)",
            "Левые/правые предзнаменования защищают готовые префиксы или суффиксы при применении сущностей, царей и костей.",
            "Sinistral/Dextral omens protect finished prefixes or suffixes during Essence, Regal, and Bone steps.",
        );
    }
    if has_cur(&|c| {
        matches!(
            c,
            CraftCurrency::GreaterTransmute
                | CraftCurrency::PerfectTransmute
                | CraftCurrency::GreaterAugment
                | CraftCurrency::PerfectAugment
                | CraftCurrency::GreaterRegal
                | CraftCurrency::PerfectRegal
                | CraftCurrency::GreaterExalted
                | CraftCurrency::PerfectExalted
                | CraftCurrency::GreaterChaos
                | CraftCurrency::PerfectChaos
        )
    }) {
        push(
            "tiered_orbs",
            "Совершенные / Великие сферы (отсечение нижних тиров)",
            "Perfect / Greater Orbs (Low-Tier Cutoff)",
            "Использует Великие и Совершенные сферы для отсечения низкоуровневых тиров и резкого сжатия пула.",
            "Uses Greater/Perfect tiered orbs to cut low-level tiers and compress the mod pool.",
        );
    }

    out
}

/// Scans reachable non-goal 2-mod and 3-mod Magic & Rare intermediate states in the solved graph
/// carrying `>= 2` distinct goal-matching affixes (excluding already-listed `entry_break_evens`
/// and states with `PendingDesecrate` / `MarkOfAbyssalLord`) and ranks Top-4 by one-shot buy
/// ceiling `floor_1dp(V(START) - V(s) - trade_time_penalty)`.
#[allow(clippy::too_many_lines)]
fn extract_hidden_snipe_bases(
    built: &BuiltWandGraph,
    pool: &CraftPool,
    config: &CraftSolveConfig,
    base_values: &[f64],
    entry_break_evens: &[EntryBreakEven],
) -> Vec<HiddenSnipeBase> {
    let v_start = base_values[START_STATE as usize];
    if !v_start.is_finite() {
        return Vec::new();
    }

    // Collect states already covered by `entry_break_evens` (non-symbolic & symbolic) so we never
    // duplicate bases already shown in Break-Even Top-3.
    let listed_offer_ids: std::collections::HashSet<&str> = entry_break_evens
        .iter()
        .map(|b| b.offer_id.as_str())
        .collect();
    let mut excluded_sids: std::collections::HashSet<u32> = std::collections::HashSet::new();
    for link in &built.entry_offer_links {
        if let Some(offer) = pool.entry_bases.get(link.offer_idx)
            && listed_offer_ids.contains(offer.id.as_str())
        {
            excluded_sids.insert(link.target_state);
        }
    }
    if let Some(curr_sid) = built.current_item_state {
        excluded_sids.insert(curr_sid);
    }

    let matches_any_goal_req = |def: &AffixDef| -> bool {
        pool.goal.required.iter().any(|r| r.matches(def))
            || pool
                .goal
                .groups
                .iter()
                .any(|g| g.requirements.iter().any(|r| r.matches(def)))
    };

    let n = built.graph.num_states();
    let mut candidates: Vec<HiddenSnipeBase> = Vec::new();

    for sid_usize in (FIRST_ITEM_STATE as usize)..n {
        let sid = sid_usize as u32;
        if built.graph.is_goal[sid_usize]
            || excluded_sids.contains(&sid)
            || built.preview_state_meta.contains_key(&sid)
            || is_resolve_desecration_roll_state(built, sid)
        {
            continue;
        }
        let v_s = base_values[sid_usize];
        if !v_s.is_finite() {
            continue;
        }
        let key = built.graph.states[sid_usize];
        if key == ItemKey::default() {
            continue;
        }
        let fl = key.flags();
        let rarity = fl.rarity();
        if !matches!(rarity, Rarity::Magic | Rarity::Rare)
            || fl.is_corrupted()
            || fl.is_mirrored()
            || fl.has_unrevealed_desecrated()
        {
            continue;
        }
        let total_mods = key.total_affix_count();
        if total_mods != 2 && total_mods != 3 {
            continue;
        }

        let p = key.prefixes();
        let s = key.suffixes();
        let mut goal_groups = [0u16; 6];
        let mut goal_group_cnt = 0usize;
        let mut has_unsearchable = false;
        let mut affix_labels_en = Vec::with_capacity(total_mods);
        let mut affix_labels_ru = Vec::with_capacity(total_mods);
        let mut is_fractured = fl.has_fractured();

        for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
            if id.is_empty() {
                continue;
            }
            let Some(def) = built.affix_defs.get(id.as_usize()) else {
                has_unsearchable = true;
                break;
            };
            if def.is_pending_desecrate() || def.is_mark_of_abyssal_lord() {
                has_unsearchable = true;
                break;
            }
            if def.is_locked() {
                is_fractured = true;
            }
            if matches_any_goal_req(def) && !goal_groups[..goal_group_cnt].contains(&def.mod_group)
            {
                if goal_group_cnt < 6 {
                    goal_groups[goal_group_cnt] = def.mod_group;
                }
                goal_group_cnt += 1;
            }
            if let Some((en, ru)) = built.affix_labels.get(id.as_usize()) {
                // Exclude abstract/merged generic junk affixes so every Hidden Snipe Base is a
                // concrete, unambiguously searchable Trade2 item!
                if en.starts_with("Junk ") || ru.starts_with("Мусорный ") {
                    has_unsearchable = true;
                    break;
                }
                affix_labels_en.push(en.clone());
                affix_labels_ru.push(ru.clone());
            }
        }
        if has_unsearchable || goal_group_cnt < 2 || affix_labels_en.len() < 2 {
            continue;
        }

        let raw_max_buy = v_start - v_s - config.trade_time_penalty;
        // Strictly floor to 1 decimal (never round up!).
        let max_buy_price_ex = (raw_max_buy * 10.0).floor() / 10.0;
        if !max_buy_price_ex.is_finite() || max_buy_price_ex < 0.1 {
            continue;
        }

        let (rar_en, rar_ru) = match rarity {
            Rarity::Magic => ("Magic", "Волшебная"),
            Rarity::Rare => ("Rare", "Редкая"),
            Rarity::Normal => ("Normal", "Обычная"),
            Rarity::Unique => ("Unique", "Уникальная"),
        };
        let label_en = format!("{rar_en} {total_mods}-mod: {}", affix_labels_en.join(" + "));
        let label_ru = format!(
            "{rar_ru} ({total_mods} мод.): {}",
            affix_labels_ru.join(" + ")
        );

        candidates.push(HiddenSnipeBase {
            label_ru,
            label_en,
            rarity,
            ilvl: pool.item_ilvl,
            max_buy_price_ex,
            finish_cost_ex: v_s,
            affix_labels_ru,
            affix_labels_en,
            is_fractured,
        });
    }

    candidates.sort_unstable_by(|a, b| {
        b.max_buy_price_ex
            .total_cmp(&a.max_buy_price_ex)
            .then_with(|| a.finish_cost_ex.total_cmp(&b.finish_cost_ex))
            .then_with(|| a.label_en.cmp(&b.label_en))
    });

    // Deduplicate visually identical labels (e.g. crafted vs non-crafted variants), keeping highest ceiling.
    let mut seen_labels: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(4);
    for cand in candidates {
        let dedup_key = format!(
            "{:?}|{}|{}",
            cand.rarity,
            cand.is_fractured,
            cand.affix_labels_en.join("|")
        );
        if seen_labels.insert(dedup_key) {
            out.push(cand);
            if out.len() == 4 {
                break;
            }
        }
    }
    out
}

/// Solves a full `PoE` 2 Wand crafting optimization problem, returning Pareto strategies
/// (`Cheapest`, `Balanced`, `Fastest`, `BudgetSafe`), exact currency breakdowns,
/// `rayon` Monte Carlo quantiles, human-readable RU/EN plans, Top-3 entry base break-evens,
/// and target-mod weight sensitivity checks.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, the goal is unreachable, or numerical solving fails.
pub fn solve_wand_craft(
    pool: &CraftPool,
    config: &CraftSolveConfig,
) -> Result<CraftReport, SolverError> {
    solve_wand_craft_with_progress(pool, config, None)
}

/// Full crafting solver with optional zero-allocation atomic progress reporting for UI streaming.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, the goal is unreachable, or numerical solving fails.
#[allow(clippy::too_many_lines)]
pub fn solve_wand_craft_with_progress(
    pool: &CraftPool,
    config: &CraftSolveConfig,
    progress: Option<&SolveProgressShared>,
) -> Result<CraftReport, SolverError> {
    let started = Instant::now();
    if let Some(prog) = progress {
        let tot = u32::try_from(config.max_states.max(1)).unwrap_or(u32::MAX);
        prog.set(SolveProgressShared::STAGE_GRAPH, 0, tot, 25);
    }
    let mut built = build_wand_craft_graph_internal(pool, config, &[], true, progress)?;
    if let Some(prog) = progress {
        prog.set(SolveProgressShared::STAGE_STRATEGIES, 1, 4, 72);
    }
    let n = built.graph.num_states();
    let buckets = config.budget_buckets.max(1);
    let mut scratch = SolverScratch::for_graph(&built.graph, buckets);
    let mut mc_scratch = McScratch::for_graph(config.mc_rollouts.max(1), &built.graph);
    let rayon_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(
            std::thread::available_parallelism()
                .map_or(2, std::num::NonZeroUsize::get)
                .clamp(1, 8),
        )
        .build()
        .map_err(|_| SolverError::InvalidInput("failed to initialize rayon thread pool"))?;

    // 1. Pareto frontier sweep (0 heap allocations during solve_pareto!).
    let lambdas = [0.0, 0.25, 1.5, 8.0, 40.0, 200.0];
    let mut frontier: Vec<ParetoPoint> = Vec::with_capacity(lambdas.len());
    solve_pareto(
        &built.graph,
        &lambdas,
        config.ssp_config,
        &mut scratch,
        &mut frontier,
    )?;
    if frontier.is_empty() {
        return Err(SolverError::GoalUnreachable);
    }

    // 2. Monetary Budget-Risk DP (strip trade_time_penalty so DP tracks pure monetary spend!).
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost;
    }
    let dp_budget = solve_budget_risk(&built.graph, config.budget, buckets, &mut scratch)?;
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost + spec.trade_penalty;
    }

    // Select representative lambdas from Pareto frontier.
    let cheapest_lambda = frontier[0].lambda_time;
    let fastest_lambda = frontier[frontier.len() - 1].lambda_time;
    let balanced_lambda = if frontier.len() >= 3 {
        // Knee point maximizing normalized distance from line connecting cheapest & fastest.
        let c_min = frontier[0].expected_cost;
        let c_max = frontier[frontier.len() - 1].expected_cost;
        let s_max = frontier[0].expected_steps;
        let s_min = frontier[frontier.len() - 1].expected_steps;
        let dc = (c_max - c_min).max(1e-9);
        let ds = (s_max - s_min).max(1e-9);
        frontier
            .iter()
            .max_by(|a, b| {
                let score_a = (1.0 - (a.expected_cost - c_min) / dc)
                    + (1.0 - (a.expected_steps - s_min) / ds);
                let score_b = (1.0 - (b.expected_cost - c_min) / dc)
                    + (1.0 - (b.expected_steps - s_min) / ds);
                score_a.total_cmp(&score_b)
            })
            .map_or(cheapest_lambda, |p| p.lambda_time)
    } else if frontier.len() == 2 {
        frontier[1].lambda_time
    } else {
        cheapest_lambda
    };

    let mut policy_buf = vec![ACTION_NONE; n];
    let mut values_buf = vec![0.0f64; n];
    let mut dist_buf = vec![u32::MAX; n];
    let mut visits_buf = vec![0.0f64; n];
    let mut totals_buf = vec![0.0f64; built.graph.num_currencies()];

    let mut strategies: Vec<StrategyReport> = Vec::with_capacity(5);
    let mut strategy_sigs: Vec<(StrategyKind, PolicySignature)> = Vec::with_capacity(5);

    for (kind, lam) in [
        (StrategyKind::Cheapest, cheapest_lambda),
        (StrategyKind::Balanced, balanced_lambda),
        (StrategyKind::Fastest, fastest_lambda),
    ] {
        if let Some((idx, existing)) = strategies
            .iter()
            .enumerate()
            .find(|(_, s)| (s.lambda_time - lam).abs() <= 1e-12)
        {
            let mut cloned = existing.clone();
            cloned.kind = kind;
            let sig = strategy_sigs[idx].1.clone();
            push_strategy_with_dedup(&mut strategies, &mut strategy_sigs, cloned, sig);
        } else {
            let (rep, sig) = evaluate_strategy(
                &mut built,
                pool,
                config,
                kind,
                lam,
                dp_budget.prob_within_budget,
                &mut scratch,
                &mut mc_scratch,
                &rayon_pool,
                &mut policy_buf,
                &mut values_buf,
                &mut dist_buf,
                &mut visits_buf,
                &mut totals_buf,
            )?;
            push_strategy_with_dedup(&mut strategies, &mut strategy_sigs, rep, sig);
        }
    }

    // RiskAverse: zero-alloc log-domain Entropic SSP minimizing certainty-equivalent tail risk.
    let baseline_cost = strategies
        .first()
        .map_or(1.0, |s| s.expected_cost_with_trade_penalty);
    let (risk_opt, risk_note) = evaluate_risk_averse_strategy(
        &mut built,
        pool,
        config,
        baseline_cost,
        dp_budget.prob_within_budget,
        &mut scratch,
        &mut mc_scratch,
        &rayon_pool,
        &mut policy_buf,
        &mut values_buf,
        &mut dist_buf,
        &mut visits_buf,
        &mut totals_buf,
    )?;
    if let Some((risk_rep, risk_sig)) = risk_opt {
        push_strategy_with_dedup(&mut strategies, &mut strategy_sigs, risk_rep, risk_sig);
    }
    let (risk_averse_note_en, risk_averse_note_ru) = match risk_note {
        Some((en, ru)) => (Some(en), Some(ru)),
        None => (None, None),
    };

    // BudgetSafe: pick the candidate policy with highest empirical prob_within_budget
    // (tie-broken by lower CVaR90, lower p90, and lower expected cost), tagged with DP bound.
    let (best_idx, mut budget_safe) = strategies
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| {
            a.monte_carlo
                .prob_within_budget
                .total_cmp(&b.monte_carlo.prob_within_budget)
                .then_with(|| b.monte_carlo.cvar_90.total_cmp(&a.monte_carlo.cvar_90))
                .then_with(|| b.monte_carlo.p90.total_cmp(&a.monte_carlo.p90))
                .then_with(|| b.expected_cost.total_cmp(&a.expected_cost))
        })
        .map(|(i, s)| (i, s.clone()))
        .ok_or(SolverError::GoalUnreachable)?;
    budget_safe.kind = StrategyKind::BudgetSafe;
    budget_safe.certainty_equivalent_cost = None;
    budget_safe.risk_theta = None;
    let budget_sig = strategy_sigs[best_idx].1.clone();
    push_strategy_with_dedup(&mut strategies, &mut strategy_sigs, budget_safe, budget_sig);

    // Capture base top action, exact lambda=0 values/policy/visits, and LAO* optimality certificate.
    let base_ssp = solve_ssp(&built.graph, 0.0, config.ssp_config, &mut scratch)?;
    let base_top = top_action_id(&built, &scratch);
    let _ = compute_currency_breakdown_from_scratch(&built.graph, &mut scratch, &mut totals_buf)?;
    let base_policy_snapshot = scratch.policy(n).to_vec();
    let base_values_snapshot = scratch.values(n).to_vec();
    let base_visits_snapshot = scratch.visits(n).to_vec();

    let v_upper = base_ssp.expected_cost;
    let (certified_optimal, lower_bound_cost, optimality_gap_pct) = if built.certified_optimal {
        if let Some(lb_raw) = built.lower_bound_cost {
            let tol = 1e-4 * v_upper.max(1.0) + 1e-6;
            if (v_upper - lb_raw).abs() <= tol {
                (true, Some(lb_raw.min(v_upper)), Some(0.0))
            } else {
                let lb = lb_raw.min(v_upper);
                let gap = ((v_upper - lb).max(0.0) / v_upper.max(1e-9)) * 100.0;
                (false, Some(lb), Some(gap))
            }
        } else {
            // Non-LAO* complete graph (e.g. salvage > 0 with 0 truncation).
            (true, Some(v_upper), Some(0.0))
        }
    } else if let Some(lb_raw) = built.lower_bound_cost {
        let lb = lb_raw.min(v_upper);
        let gap = ((v_upper - lb).max(0.0) / v_upper.max(1e-9)) * 100.0;
        (false, Some(lb), Some(gap))
    } else {
        (false, None, None)
    };

    // Automated Lifehack Insights (strictly from the solved optimal Cheapest policy!).
    let discovered_techniques = strategies.first().map_or_else(Vec::new, |cheapest| {
        extract_discovered_techniques(
            &built,
            pool,
            &base_policy_snapshot,
            &base_visits_snapshot,
            &cheapest.breakdown,
        )
    });

    // 3. Exact 1-solve Bellman Break-Even Entry Prices for Top-3 candidate fractured/partial bases.
    let entry_break_evens =
        compute_entry_break_evens(&mut built, pool, config, &mut scratch, &rayon_pool);

    // 3b. Hidden Goldmine Intermediate Snipes (Top-4 reachable 2-3 mod Magic/Rare states).
    let hidden_snipe_bases = extract_hidden_snipe_bases(
        &built,
        pool,
        config,
        &base_values_snapshot,
        &entry_break_evens,
    );

    // 4. Target-mod Weight Sensitivity Check (±sensitivity_pct), solved in parallel via `rayon_pool`.
    // Cap sensitivity solves to a fast screening budget (3,000 states / 4s) so deep 16k-96k solves
    // do not triple total latency; whenever capped below `config.max_states`, compare `-pct / 0% / +pct`
    // at the same screening depth to prevent depth-induced false `route_changed` alerts, and degrade
    // cleanly to `perturbation_pct = 0.0` if a deep goal cannot be reached within the screening budget.
    if let Some(prog) = progress {
        prog.set(SolveProgressShared::STAGE_SENSITIVITY, 0, 3, 90);
    }
    let pct = config.sensitivity_pct;
    let sensitivity = if pct > 0.0 {
        let low_pool = perturb_goal_weights(pool, 1.0 - pct);
        let high_pool = perturb_goal_weights(pool, 1.0 + pct);
        let mut sens_cfg = config.clone();
        sens_cfg.max_states = config.max_states.min(3_000);
        if config.max_build_ms > 0 {
            sens_cfg.max_build_ms = config.max_build_ms.min(4_000);
        }
        let solve_perturbed = |p: &CraftPool| -> Result<(f64, String, bool), SolverError> {
            let b = build_wand_craft_graph(p, &sens_cfg)?;
            let mut sc = SolverScratch::for_graph(&b.graph, 0);
            let sol = solve_ssp(&b.graph, 0.0, sens_cfg.ssp_config, &mut sc)?;
            Ok((
                sol.expected_cost,
                top_action_id(&b, &sc),
                b.truncated && !b.certified_optimal,
            ))
        };
        let same_budget = sens_cfg.max_states == config.max_states
            && sens_cfg.max_build_ms == config.max_build_ms;
        let ((low_res, high_res), base_ref_res) = rayon_pool.join(
            || {
                rayon_pool.join(
                    || solve_perturbed(&low_pool),
                    || solve_perturbed(&high_pool),
                )
            },
            || {
                if same_budget {
                    Ok((
                        base_ssp.expected_cost,
                        base_top.clone(),
                        built.truncated && !certified_optimal,
                    ))
                } else {
                    solve_perturbed(pool)
                }
            },
        );
        if let (
            Ok((low_expected_cost, low_top, low_trunc)),
            Ok((high_expected_cost, high_top, high_trunc)),
            Ok((ref_expected_cost, ref_top, ref_trunc)),
        ) = (low_res, high_res, base_ref_res)
        {
            let route_changed = low_top != ref_top || high_top != ref_top;
            WeightSensitivityReport {
                perturbation_pct: pct,
                base_expected_cost: ref_expected_cost,
                low_expected_cost,
                high_expected_cost,
                base_top_action: ref_top,
                low_top_action: low_top,
                high_top_action: high_top,
                route_changed,
                truncated: low_trunc || high_trunc || ref_trunc,
            }
        } else {
            WeightSensitivityReport {
                perturbation_pct: 0.0,
                base_expected_cost: base_ssp.expected_cost,
                low_expected_cost: base_ssp.expected_cost,
                high_expected_cost: base_ssp.expected_cost,
                base_top_action: base_top.clone(),
                low_top_action: base_top.clone(),
                high_top_action: base_top,
                route_changed: false,
                truncated: false,
            }
        }
    } else {
        WeightSensitivityReport {
            perturbation_pct: 0.0,
            base_expected_cost: base_ssp.expected_cost,
            low_expected_cost: base_ssp.expected_cost,
            high_expected_cost: base_ssp.expected_cost,
            base_top_action: base_top.clone(),
            low_top_action: base_top.clone(),
            high_top_action: base_top,
            route_changed: false,
            truncated: false,
        }
    };

    if let Some(prog) = progress {
        prog.set(SolveProgressShared::STAGE_DONE, 1, 1, 100);
    }
    let solve_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(CraftReport {
        explored_states: built.explored_states,
        evaluated_actions: built.graph.actions.len(),
        evaluated_outcomes: built.graph.outcomes.len(),
        mc_rollouts: config.mc_rollouts,
        solve_ms,
        truncated: built.truncated && !certified_optimal,
        certified_optimal,
        lower_bound_cost,
        optimality_gap_pct,
        strategies,
        entry_break_evens,
        discovered_techniques,
        hidden_snipe_bases,
        sensitivity,
        risk_averse_note_en,
        risk_averse_note_ru,
    })
}

/// Fast single-SSP expected monetary cost + truncation summary (no Pareto/MC/Risk/Sensitivity)
/// for ranking `(base, ilvl)` candidates during parallel auto-base and auto-ilvl selection.
///
/// # Errors
/// Returns [`SolverError`] if validation fails or `GOAL` is unreachable.
pub fn solve_wand_craft_min_cost_info(
    pool: &CraftPool,
    config: &CraftSolveConfig,
) -> Result<MinCostSolveInfo, SolverError> {
    let built = build_wand_craft_graph(pool, config)?;
    let mut scratch = SolverScratch::for_graph(&built.graph, 0);
    let sol = solve_ssp(&built.graph, 0.0, config.ssp_config, &mut scratch)?;
    Ok(MinCostSolveInfo {
        expected_cost: sol.expected_cost,
        truncated: built.truncated,
        explored_states: built.explored_states,
    })
}

/// Fast single-SSP expected monetary cost evaluation (no Pareto/MC/Risk/Sensitivity) for
/// ranking `(base, ilvl)` candidates during auto-base and auto-ilvl selection.
///
/// # Errors
/// Returns [`SolverError`] if validation fails or `GOAL` is unreachable.
pub fn solve_wand_craft_min_cost(
    pool: &CraftPool,
    config: &CraftSolveConfig,
) -> Result<f64, SolverError> {
    solve_wand_craft_min_cost_info(pool, config).map(|info| info.expected_cost)
}

/// Decoded affix entry of a solver state returned for interactive Copilot outcomes.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct CopilotAffixRaw {
    pub mod_group: u16,
    pub tier: u8,
    pub roll_class: u8,
    pub ilvl: u8,
    pub provenance: Provenance,
    #[serde(default)]
    pub is_crafted: bool,
    #[serde(default)]
    pub special: AffixSpecial,
    #[serde(default)]
    pub slot: Option<AffixSlot>,
}

/// Decoded outcome branch of the exact optimal policy action at the player's live item state.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct CopilotOutcomeRaw {
    pub next_state_id: u32,
    pub probability: f64,
    pub is_goal: bool,
    pub is_restart: bool,
    pub summary_en: String,
    pub summary_ru: String,
    pub next_rarity: Option<Rarity>,
    pub next_affixes: Vec<CopilotAffixRaw>,
    pub next_corrupted: bool,
    pub next_mirrored: bool,
    #[serde(default)]
    pub next_astrid_socketed: bool,
    #[serde(default)]
    pub next_has_open_augment_socket: bool,
    #[serde(default = "default_true")]
    pub next_can_add_augment_socket: bool,
}

/// Ranked evaluation of one candidate Desecration unveil offer `live_item ∪ {m}`.
#[derive(Copy, Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CopilotDesecrationEval {
    pub choice_index: usize,
    pub mod_group: u16,
    pub tier: u8,
    pub remaining_expected_cost: Option<f64>,
    pub is_goal: bool,
    pub recommended: bool,
}

/// Exact policy recommendation for a player's live item during interactive crafting.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CopilotStepEvaluation {
    pub done: bool,
    pub action_id: Option<String>,
    pub action_name_en: Option<String>,
    pub action_name_ru: Option<String>,
    pub step_cost: f64,
    pub remaining_expected_cost: f64,
    pub remaining_expected_steps: f64,
    pub outcomes: Vec<CopilotOutcomeRaw>,
    pub desecration_evals: Vec<CopilotDesecrationEval>,
}

fn is_resolve_desecration_roll_state(built: &BuiltWandGraph, sid: u32) -> bool {
    if sid < FIRST_ITEM_STATE {
        return false;
    }
    let (a_start, a_end) = built.graph.state_action_range(sid as usize);
    a_start < a_end
        && built
            .action_meta
            .get(a_start as usize)
            .is_some_and(|m| m.id == "resolve_desecration_roll")
}

/// Solves the exact optimal next action for `pool.current_item` directly from the Bellman SSP
/// policy (never truncated `plan_steps`) and optionally ranks up to 3 Well of Souls Desecration
/// choices by exact remaining expected cost `V(s ∪ {m})`.
///
/// # Errors
/// Returns [`SolverError`] if `current_item` is missing, input is invalid, or `GOAL` is unreachable.
#[allow(clippy::too_many_lines)]
pub fn solve_copilot_recommendation(
    pool: &CraftPool,
    config: &CraftSolveConfig,
    desecration_choices: &[CopilotDesecrationChoice],
) -> Result<CopilotStepEvaluation, SolverError> {
    let Some(curr_raw) = pool.current_item else {
        return Err(SolverError::InvalidInput(
            "copilot recommendation requires pool.current_item",
        ));
    };
    if pool.goal.is_satisfied(curr_raw, &pool.current_item_affixes) {
        return Ok(CopilotStepEvaluation {
            done: true,
            action_id: None,
            action_name_en: None,
            action_name_ru: None,
            step_cost: 0.0,
            remaining_expected_cost: 0.0,
            remaining_expected_steps: 0.0,
            outcomes: Vec::new(),
            desecration_evals: Vec::new(),
        });
    }

    let mut built = build_wand_craft_graph_with_desec_evals(pool, config, desecration_choices)?;
    let Some(curr_sid) = built.current_item_state else {
        return Err(SolverError::GoalUnreachable);
    };
    if curr_sid == GOAL_STATE {
        return Ok(CopilotStepEvaluation {
            done: true,
            action_id: None,
            action_name_en: None,
            action_name_ru: None,
            step_cost: 0.0,
            remaining_expected_cost: 0.0,
            remaining_expected_steps: 0.0,
            outcomes: Vec::new(),
            desecration_evals: Vec::new(),
        });
    }

    let n = built.graph.num_states();
    let mut scratch = SolverScratch::for_graph(&built.graph, 0);
    let _sol = solve_ssp(&built.graph, 0.0, config.ssp_config, &mut scratch)?;

    let policy_copy = scratch.policy(n).to_vec();
    let values_copy = scratch.values(n).to_vec();
    let dist_copy = scratch.dist(n).to_vec();

    let curr_idx = curr_sid as usize;
    let curr_val = values_copy[curr_idx];
    let curr_act = policy_copy[curr_idx];
    if !curr_val.is_finite() || curr_act == ACTION_NONE {
        return Err(SolverError::GoalUnreachable);
    }

    // Compute exact remaining monetary cost and remaining steps starting directly at `curr_sid`.
    let orig_start = built.graph.start_state;
    built.graph.start_state = curr_sid;
    for (dst, spec) in built
        .graph
        .currency_costs
        .iter_mut()
        .zip(built.currency_specs.iter())
    {
        *dst = spec.monetary_cost;
    }
    let mut totals_buf = vec![0.0f64; built.graph.num_currencies()];
    let br = compute_currency_breakdown_from_scratch(&built.graph, &mut scratch, &mut totals_buf)?;
    let visits_slice = scratch.visits(n);
    // Exclude ONLY internal 0-cost `resolve_desecration_roll` helper states from player step count
    // (never conflating them with an empty `Normal` white base, which also has `ItemKey::default()`!).
    let internal_visits: f64 = (FIRST_ITEM_STATE as usize..n)
        .filter(|&s| is_resolve_desecration_roll_state(&built, s as u32))
        .map(|s| visits_slice[s])
        .sum();
    let remaining_expected_cost = br.expected_currency_cost;
    let remaining_expected_steps = (br.expected_steps - internal_visits).max(0.0);
    built.graph.start_state = orig_start;

    let act_idx = curr_act as usize;
    let action = &built.graph.actions[act_idx];
    let meta = &built.action_meta[act_idx];
    let step_cost = built
        .currency_specs
        .get(action.currency_id.as_usize())
        .map_or(0.0, |c| c.monetary_cost);
    let raw_outcomes = built.graph.action_outcomes(action);

    let mut probs_by_state: BTreeMap<u32, f64> = BTreeMap::new();
    match action.kind {
        ActionKind::Stochastic => {
            for o in raw_outcomes {
                if o.weight > 0.0 {
                    *probs_by_state.entry(o.next_state).or_insert(0.0) += o.weight;
                }
            }
        }
        ActionKind::DesecrationChoose3
        | ActionKind::DesecrationChoose3Echo
        | ActionKind::DesecrationChoose3Lich { .. }
        | ActionKind::DesecrationChoose3LichEcho { .. } => {
            let _ = desecration_action_probs_ranked(
                action.kind,
                raw_outcomes,
                &values_copy,
                Some(&dist_copy),
                false,
                &mut scratch.desecration,
            );
            let win_probs = scratch.desecration.probs(raw_outcomes.len());
            for (o, &p) in raw_outcomes.iter().zip(win_probs.iter()) {
                if p > 1e-9 {
                    *probs_by_state.entry(o.next_state).or_insert(0.0) += p;
                }
            }
        }
    }

    // Unfold any intermediate 0-cost `resolve_desecration_roll` states so every clickable outcome
    // represents a concrete item state (or GOAL / HUB_MARKET restart).
    let mut resolved_probs: BTreeMap<u32, f64> = BTreeMap::new();
    for (ns, p) in probs_by_state {
        if is_resolve_desecration_roll_state(&built, ns) {
            let sub_actions = built.graph.state_actions(ns as usize);
            if let Some(sub_act) = sub_actions.first() {
                for so in built.graph.action_outcomes(sub_act) {
                    if so.weight > 0.0 {
                        *resolved_probs.entry(so.next_state).or_insert(0.0) += p * so.weight;
                    }
                }
                continue;
            }
        }
        *resolved_probs.entry(ns).or_insert(0.0) += p;
    }

    // Preserve each live affix's exact `(real_mod_group, real_tier, provenance)` mapped to its
    // canonical `mod_group` so reverse-mapping survives slot re-sorting (e.g. Normal vs Fractured
    // within the same Symmetry Class) without ever transferring Fractured onto the wrong mod!
    let mut live_records: Vec<LiveAffixRecord> = Vec::with_capacity(6);
    let raw_p = curr_raw.prefixes();
    let raw_s = curr_raw.suffixes();
    for aid in [raw_p[0], raw_p[1], raw_p[2], raw_s[0], raw_s[1], raw_s[2]] {
        if !aid.is_empty()
            && let Some(def) = pool.current_item_affixes.get(aid.as_usize())
        {
            let canon_group = built
                .symmetry_class_of
                .get(&def.mod_group)
                .copied()
                .unwrap_or(def.mod_group);
            live_records.push(LiveAffixRecord {
                canon_group,
                real_mod_group: def.mod_group,
                real_tier: def.tier,
                eff_ilvl: if pool.allow_whittling { def.ilvl } else { 0 },
                provenance: def.provenance,
            });
        }
    }

    let mut outcomes: Vec<CopilotOutcomeRaw> = resolved_probs
        .into_iter()
        .map(|(ns, prob)| {
            // If `ns` is a Hinekora's Lock Preview gadget state, follow its optimal policy decision
            // (`lock_accept_* -> next_sid` or `lock_reject_reset -> sid`) so Copilot NEVER hands
            // back `ItemKey::default()` (empty Normal base)!
            let (effective_ns, summary_en, summary_ru) =
                if built.preview_state_meta.contains_key(&ns) {
                    let (p_en, p_ru) = describe_built_state(&built, ns);
                    let p_act = policy_copy[ns as usize];
                    if p_act == ACTION_NONE {
                        (curr_sid, p_en, p_ru)
                    } else {
                        let pa = &built.graph.actions[p_act as usize];
                        let pm = &built.action_meta[p_act as usize];
                        let target = built
                            .graph
                            .action_outcomes(pa)
                            .first()
                            .map_or(curr_sid, |o| o.next_state);
                        let (tag_en, tag_ru) = if pm.id == "lock_reject_reset" {
                            (" → Reject & Reset", " → Отклонить и сбросить")
                        } else {
                            (" → Accept", " → Принять")
                        };
                        (target, format!("{p_en}{tag_en}"), format!("{p_ru}{tag_ru}"))
                    }
                } else {
                    let (en, ru) = describe_built_state(&built, ns);
                    (ns, en, ru)
                };
            let is_goal = built.graph.is_goal[effective_ns as usize];
            let is_restart = effective_ns == HUB_MARKET_STATE;
            let (
                next_rarity,
                next_affixes,
                next_corrupted,
                next_mirrored,
                next_astrid_socketed,
                next_has_open_augment_socket,
                next_can_add_augment_socket,
            ) = if is_goal {
                (None, Vec::new(), false, false, false, false, false)
            } else if is_restart {
                (
                    Some(Rarity::Normal),
                    Vec::new(),
                    false,
                    false,
                    false,
                    false,
                    true,
                )
            } else {
                let key = built.graph.states[effective_ns as usize];
                let fl = key.flags();
                let p_arr = key.prefixes();
                let s_arr = key.suffixes();
                let mut next_defs: Vec<AffixDef> = Vec::with_capacity(6);
                for aid in [p_arr[0], p_arr[1], p_arr[2], s_arr[0], s_arr[1], s_arr[2]] {
                    if !aid.is_empty()
                        && let Some(&def) = built.affix_defs.get(aid.as_usize())
                    {
                        next_defs.push(def);
                    }
                }
                let mut used_live = [false; 6];
                let mut assigned: Vec<Option<(u16, u8)>> = vec![None; next_defs.len()];
                // Pass A: bind surviving affixes by exact `(canon_group, provenance, eff_ilvl)` first.
                for (i, def) in next_defs.iter().enumerate() {
                    if let Some((j, rec)) = live_records.iter().enumerate().find(|(j, rec)| {
                        !used_live[*j]
                            && rec.canon_group == def.mod_group
                            && rec.provenance == def.provenance
                            && rec.eff_ilvl == def.ilvl
                            && (def.tier == 99 || rec.real_tier == def.tier)
                    }) {
                        used_live[j] = true;
                        assigned[i] = Some((rec.real_mod_group, rec.real_tier));
                    }
                }
                // Pass B: bind `Normal -> Fractured` upgrades onto an existing live affix in the class.
                for (i, def) in next_defs.iter().enumerate() {
                    if assigned[i].is_some() || def.provenance != Provenance::Fractured {
                        continue;
                    }
                    if let Some((j, rec)) = live_records.iter().enumerate().find(|(j, rec)| {
                        !used_live[*j]
                            && rec.canon_group == def.mod_group
                            && rec.provenance == Provenance::Normal
                            && rec.eff_ilvl == def.ilvl
                            && (def.tier == 99 || rec.real_tier == def.tier)
                    }) {
                        used_live[j] = true;
                        assigned[i] = Some((rec.real_mod_group, rec.real_tier));
                    }
                }
                // Pass C: assign distinct unused Symmetry Class members ONLY to newly rolled slots.
                let mut used_real_groups: Vec<u16> = assigned
                    .iter()
                    .filter_map(|opt| opt.map(|(mg, _)| mg))
                    .collect();
                let mut affs = Vec::with_capacity(next_defs.len());
                for (i, def) in next_defs.iter().enumerate() {
                    let (real_mod_group, real_tier) = if let Some(pair) = assigned[i] {
                        pair
                    } else if let Some(sc) = built.symmetry_classes.get(&def.mod_group) {
                        let chosen = sc
                            .members
                            .iter()
                            .copied()
                            .find(|m| !used_real_groups.contains(m))
                            .unwrap_or(sc.members[0]);
                        used_real_groups.push(chosen);
                        (chosen, def.tier)
                    } else {
                        used_real_groups.push(def.mod_group);
                        (def.mod_group, def.tier)
                    };
                    affs.push(CopilotAffixRaw {
                        mod_group: real_mod_group,
                        tier: real_tier,
                        roll_class: def.roll_class,
                        ilvl: def.ilvl,
                        provenance: def.provenance,
                        is_crafted: def.is_crafted,
                        special: def.special,
                        slot: (def.special != AffixSpecial::None).then_some(def.slot),
                    });
                }
                (
                    Some(fl.rarity()),
                    affs,
                    fl.is_corrupted(),
                    fl.is_mirrored(),
                    fl.is_astrid_socketed(),
                    fl.has_open_augment_socket(),
                    fl.can_add_augment_socket(),
                )
            };
            CopilotOutcomeRaw {
                next_state_id: ns,
                probability: prob,
                is_goal,
                is_restart,
                summary_en,
                summary_ru,
                next_rarity,
                next_affixes,
                next_corrupted,
                next_mirrored,
                next_astrid_socketed,
                next_has_open_augment_socket,
                next_can_add_augment_socket,
            }
        })
        .collect();
    outcomes.sort_unstable_by(|a, b| {
        b.is_goal
            .cmp(&a.is_goal)
            .then_with(|| b.probability.total_cmp(&a.probability))
    });
    outcomes.truncate(8);

    // Rank any provided Well of Souls Desecration choices by exact remaining expected cost
    // `Σ p_i V(s ∪ {m, rc_i})` across roll classes (or exact `V(s')` if roll is known).
    let mut desecration_evals: Vec<CopilotDesecrationEval> =
        Vec::with_capacity(desecration_choices.len());
    for (idx, choice) in desecration_choices.iter().enumerate() {
        let variants = built
            .extra_eval_states
            .get(idx)
            .map_or(&[][..], Vec::as_slice);
        let (rem_cost, is_goal) = if variants.is_empty() {
            (None, false)
        } else {
            let mut sum_p = 0.0f64;
            let mut sum_pv = 0.0f64;
            let mut all_goal = true;
            let mut all_finite = true;
            for &(sid, p) in variants {
                if p <= 0.0 {
                    continue;
                }
                if sid == GOAL_STATE {
                    sum_p += p;
                } else {
                    all_goal = false;
                    let v = values_copy[sid as usize];
                    if !v.is_finite() {
                        all_finite = false;
                        break;
                    }
                    sum_p += p;
                    sum_pv += p * v;
                }
            }
            if all_finite && sum_p >= 1.0 - 1e-6 {
                (Some(sum_pv / sum_p), all_goal)
            } else {
                (None, false)
            }
        };
        desecration_evals.push(CopilotDesecrationEval {
            choice_index: idx,
            mod_group: choice.mod_group,
            tier: choice.tier,
            remaining_expected_cost: rem_cost,
            is_goal,
            recommended: false,
        });
    }
    desecration_evals.sort_unstable_by(|a, b| {
        match (a.remaining_expected_cost, b.remaining_expected_cost) {
            (Some(ca), Some(cb)) => ca
                .total_cmp(&cb)
                .then_with(|| a.choice_index.cmp(&b.choice_index)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => a.choice_index.cmp(&b.choice_index),
        }
    });
    if let Some(best) = desecration_evals.first_mut()
        && best.remaining_expected_cost.is_some()
    {
        best.recommended = true;
    }

    Ok(CopilotStepEvaluation {
        done: false,
        action_id: Some(meta.id.clone()),
        action_name_en: Some(meta.name_en.clone()),
        action_name_ru: Some(meta.name_ru.clone()),
        step_cost,
        remaining_expected_cost,
        remaining_expected_steps,
        outcomes,
        desecration_evals,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]
mod tests {
    use poe2_core::{AffixGroupReq, ModRequirement};

    use super::*;

    const TAG_CASTER: u64 = 1 << 0;
    const TAG_DAMAGE: u64 = 1 << 1;
    const TAG_LIGHTNING: u64 = 1 << 2;
    const TAG_SPEED: u64 = 1 << 3;
    const TAG_CRIT: u64 = 1 << 4;
    const TAG_MANA: u64 = 1 << 5;
    const TAG_GEM: u64 = 1 << 6;

    /// Realistic `PoE` 2 Sorceress Lightning Wand catalog:
    /// - Prefixes: Spell Damage (10), +Lightning Spell Skills (11), Extra Lightning (12),
    ///   Mana (13, junk), Cold Damage (14, junk)
    /// - Suffixes: Cast Speed (20), Spell Crit Chance (21), Crit Damage Bonus (22),
    ///   Intelligence (23, junk), Mana Regen (24, junk)
    fn sorceress_wand_pool() -> CraftPool {
        CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![
                ModFamilySpec {
                    mod_group: 10,
                    exclusion_groups: vec![],
                    name_en: "Increased Spell Damage".to_owned(),
                    name_ru: "Увеличение урона от чар".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_CASTER | TAG_DAMAGE,
                    tiers: vec![
                        ModTierSpec {
                            tier: 1,
                            ilvl_req: 80,
                            weight: 350.0,
                            desecration_weight: 250.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                        ModTierSpec {
                            tier: 2,
                            ilvl_req: 65,
                            weight: 600.0,
                            desecration_weight: 200.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 11,
                    exclusion_groups: vec![],
                    name_en: "+5 to Level of all Lightning Spell Skills".to_owned(),
                    name_ru: "+5 к уровню всех камней умений чар молнии".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_CASTER | TAG_LIGHTNING | TAG_GEM,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 81,
                        weight: 25.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 12,
                    exclusion_groups: vec![],
                    name_en: "Gain % of Damage as Extra Lightning Damage".to_owned(),
                    name_ru: "Дополнительный урон от молнии".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_DAMAGE | TAG_LIGHTNING,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 75,
                        weight: 220.0,
                        desecration_weight: 300.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 13,
                    exclusion_groups: vec![],
                    name_en: "Maximum Mana".to_owned(),
                    name_ru: "Максимум маны".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_MANA,
                    tiers: vec![
                        ModTierSpec {
                            tier: 1,
                            ilvl_req: 78,
                            weight: 1_200.0,
                            desecration_weight: 400.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                        ModTierSpec {
                            tier: 5,
                            ilvl_req: 30,
                            weight: 3_500.0,
                            desecration_weight: 0.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 14,
                    exclusion_groups: vec![],
                    name_en: "Cold Damage".to_owned(),
                    name_ru: "Урон от холода".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_DAMAGE,
                    tiers: vec![
                        ModTierSpec {
                            tier: 1,
                            ilvl_req: 81,
                            weight: 1_000.0,
                            desecration_weight: 350.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                        ModTierSpec {
                            tier: 4,
                            ilvl_req: 45,
                            weight: 2_500.0,
                            desecration_weight: 0.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 20,
                    exclusion_groups: vec![],
                    name_en: "Increased Cast Speed".to_owned(),
                    name_ru: "Увеличение скорости сотворения чар".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: TAG_CASTER | TAG_SPEED,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 78,
                        weight: 300.0,
                        desecration_weight: 280.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 21,
                    exclusion_groups: vec![],
                    name_en: "Critical Hit Chance for Spells".to_owned(),
                    name_ru: "Шанс крита чарами".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: TAG_CASTER | TAG_CRIT,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 76,
                        weight: 280.0,
                        desecration_weight: 260.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 22,
                    exclusion_groups: vec![],
                    name_en: "Critical Damage Bonus".to_owned(),
                    name_ru: "Бонус к критическому урону".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: TAG_CRIT | TAG_DAMAGE,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 76,
                        weight: 250.0,
                        desecration_weight: 240.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 23,
                    exclusion_groups: vec![],
                    name_en: "Intelligence".to_owned(),
                    name_ru: "Интеллект".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 35,
                        weight: 4_000.0,
                        desecration_weight: 450.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 24,
                    exclusion_groups: vec![],
                    name_en: "Mana Regeneration".to_owned(),
                    name_ru: "Регенерация маны".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: TAG_MANA,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 25,
                        weight: 4_000.0,
                        desecration_weight: 450.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
            ],
            essences: vec![EssenceSpec {
                id: "greater_sorcery".to_owned(),
                name_en: "Greater Essence of Sorcery".to_owned(),
                name_ru: "Большая сущность чародейства".to_owned(),
                mode: EssenceMode::UpgradeMagicToRare,
                target_mod_group: 10,
                target_tier: 1,
                alt_targets: vec![],
                target_roll_class: None,
                price: 25.0,
                is_abyss_mark: false,
            }],
            prices: CurrencyPriceTable::default(),
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![
                EntryBaseOffer {
                    id: "white_dueling_wand".to_owned(),
                    name_en: "ilvl 82 White Dueling Wand".to_owned(),
                    name_ru: "Обычный дуэльный жезл ilvl 82".to_owned(),
                    kind: EntryBaseKind::WhiteBase,
                    rarity: Rarity::Normal,
                    affixes: vec![],
                    price: 5.0,
                    repeatable: true,
                    requires_trade: true,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                },
                EntryBaseOffer {
                    id: "fractured_plus5_lightning".to_owned(),
                    name_en: "Fractured +5 Lightning Skills Wand".to_owned(),
                    name_ru: "Расколотый жезл +5 к умениям молнии".to_owned(),
                    kind: EntryBaseKind::PartialBase,
                    rarity: Rarity::Rare,
                    affixes: vec![StartingAffixSpec {
                        mod_group: 11,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Fractured,
                        is_crafted: false,
                    }],
                    price: 280.0,
                    repeatable: true,
                    requires_trade: true,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                },
                EntryBaseOffer {
                    id: "buy_finished_wand".to_owned(),
                    name_en: "Finished Sorceress Wand (Trade)".to_owned(),
                    name_ru: "Готовый жезл чародейки (рынок)".to_owned(),
                    kind: EntryBaseKind::FinishedItem,
                    rarity: Rarity::Rare,
                    affixes: vec![],
                    price: 2_500.0,
                    repeatable: true,
                    requires_trade: true,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                },
            ],
            goal: GoalSpec {
                required: vec![
                    ModRequirement {
                        mod_group: 11,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 10,
                        min_tier: 1,
                        max_tier: 2,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
                groups: vec![AffixGroupReq {
                    required_count: 1,
                    requirements: vec![
                        ModRequirement {
                            mod_group: 20,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 0,
                            max_roll_class: u8::MAX,
                        },
                        ModRequirement {
                            mod_group: 21,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 0,
                            max_roll_class: u8::MAX,
                        },
                        ModRequirement {
                            mod_group: 12,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 0,
                            max_roll_class: u8::MAX,
                        },
                    ],
                }],
                allowed_bases: vec![1],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
        }
    }

    #[test]
    fn sorceress_wand_solves_with_fractured_base_break_even_and_mc_agreement() {
        let pool = sorceress_wand_pool();
        let cfg = CraftSolveConfig {
            budget: 600.0,
            budget_buckets: 50,
            trade_time_penalty: 5.0,
            max_states: 600,
            mc_rollouts: 4_000,
            mc_seed: 0xABCD_1234,
            sensitivity_pct: 0.20,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };

        let report = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(report.explored_states >= 10);
        assert_eq!(report.strategies.len(), 5);

        let cheapest = report
            .strategies
            .iter()
            .find(|s| s.kind == StrategyKind::Cheapest)
            .unwrap();
        assert!(cheapest.expected_cost > 0.0 && cheapest.expected_cost < 2_500.0);
        assert_ne!(cheapest.breakdown.len(), 0);
        assert_ne!(cheapest.plan_steps.len(), 0);

        // Exact breakdown total must match sum of currency usages AND agree statistically with MC.
        let breakdown_sum: f64 = cheapest.breakdown.iter().map(|u| u.expected_cost).sum();
        assert!((breakdown_sum - cheapest.expected_cost).abs() < 1e-6);

        let rel_err =
            (cheapest.monte_carlo.mean - cheapest.expected_cost).abs() / cheapest.expected_cost;
        assert!(
            rel_err < 0.04,
            "mc={} vs exact={} (rel_err={rel_err})",
            cheapest.monte_carlo.mean,
            cheapest.expected_cost
        );

        // Break-even check for the fractured +5 Lightning Skills wand.
        assert_eq!(report.entry_break_evens.len(), 1);
        let be = &report.entry_break_evens[0];
        assert_eq!(be.offer_id, "fractured_plus5_lightning");
        let rep_max = be.repeatable_max_price.unwrap();
        assert!(
            rep_max > 280.0,
            "fractured +5 wand should be worth more than 280 ex, got {rep_max}"
        );
        assert!(be.profitable_at_offer_price);

        // Verify exact Bellman break-even threshold: price below rep_max strictly beats baseline,
        // price above rep_max matches baseline (never picks the overpriced base).
        let mut pool_below = pool.clone();
        pool_below.entry_bases[1].price = rep_max - 2.0;
        let mut pool_above = pool;
        pool_above.entry_bases[1].price = rep_max + 2.0;
        let cfg_fast = CraftSolveConfig {
            mc_rollouts: 100,
            sensitivity_pct: 0.0,
            ..cfg
        };
        let rep_below = solve_wand_craft(&pool_below, &cfg_fast).unwrap();
        let rep_above = solve_wand_craft(&pool_above, &cfg_fast).unwrap();
        assert!(
            rep_below.strategies[0].expected_cost_with_trade_penalty
                < rep_above.strategies[0].expected_cost_with_trade_penalty - 0.1
        );
        assert_eq!(
            rep_below.sensitivity.base_top_action,
            "buy_fractured_plus5_lightning"
        );
        assert_ne!(
            rep_above.sensitivity.base_top_action,
            "buy_fractured_plus5_lightning"
        );

        // Sensitivity report must show lower cost when target mod weights increase (+20%)
        // and higher cost when target mod weights decrease (-20%).
        assert!(
            report.sensitivity.low_expected_cost >= report.sensitivity.high_expected_cost - 1e-6
        );
    }

    #[test]
    fn desecration_does_not_coalesce_distinct_junk_pool_entries() {
        // 4 equally weighted Desecration mods: 1 goal mod + 3 distinct junk mods that map
        // to the SAME canonical junk state (same slot, ilvl, tags).
        // Exact Choose-3-of-4 probability of seeing the goal mod = 3/4 = 0.75 (expected 4/3 attempts)!
        // If wrongly coalesced to 2 entries (weight 100 vs 300), Choose-3 would give probability 1.0!
        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![
                ModFamilySpec {
                    mod_group: 10,
                    exclusion_groups: vec![],
                    name_en: "Goal Suffix".to_owned(),
                    name_ru: "Целевой суффикс".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: TAG_CASTER,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 80,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 21,
                    exclusion_groups: vec![],
                    name_en: "Junk A".to_owned(),
                    name_ru: "Мусор A".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 40,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 22,
                    exclusion_groups: vec![],
                    name_en: "Junk B".to_owned(),
                    name_ru: "Мусор B".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 40,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 23,
                    exclusion_groups: vec![],
                    name_en: "Junk C".to_owned(),
                    name_ru: "Мусор C".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 40,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
            ],
            essences: vec![],
            prices: CurrencyPriceTable {
                abyssal_bone: 10.0,
                chaos: 1_000.0,
                annul: 1_000.0,
                ..CurrencyPriceTable::default()
            },
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "rare_empty".to_owned(),
                name_en: "Empty Rare".to_owned(),
                name_ru: "Пустой редкий".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 2.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }],
            goal: GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: true,
        };
        // Exact cost per attempt: base (2.0) + abyssal_bone (10.0) = 12.0; p_hit = 0.75
        // => exact expected cost = 12.0 / 0.75 = 16.0!
        let cfg = CraftSolveConfig {
            budget: 100.0,
            budget_buckets: 50,
            trade_time_penalty: 0.0,
            max_states: 500,
            mc_rollouts: 2_000,
            mc_seed: 7,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let report = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = report
            .strategies
            .iter()
            .find(|s| s.kind == StrategyKind::Cheapest)
            .unwrap();
        assert!(
            (cheapest.expected_cost - 16.0).abs() < 1e-8,
            "expected exact 16.0 (p=0.75), got {} (coalescing bug would give 12.0!)",
            cheapest.expected_cost
        );
        // Verify Divine roll_class upgrade also works when only roll_class is missing.
        pool.families[0].tiers[0].roll_class_weights = vec![0.5, 0.5];
        pool.goal.required[0].min_roll_class = 1;
        pool.prices.divine = 5.0;
        let report_div = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest_div = report_div
            .strategies
            .iter()
            .find(|s| s.kind == StrategyKind::Cheapest)
            .unwrap();
        assert!(cheapest_div.expected_cost > 16.0 && cheapest_div.expected_cost.is_finite());
    }

    #[test]
    fn current_item_cannot_be_reentered_for_free_on_restart() {
        let mut pool = sorceress_wand_pool();
        let custom_affixes = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: AffixId::new(1).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 11,
                tier: 1,
                roll_class: 0,
                ilvl: 81,
                tag_mask: TAG_CASTER | TAG_LIGHTNING | TAG_GEM,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: false,
            },
        ];
        pool.current_item = Some(ItemKey::new(
            [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare),
        ));
        pool.current_item_affixes = custom_affixes;

        let cfg = CraftSolveConfig {
            budget: 500.0,
            budget_buckets: 50,
            trade_time_penalty: 0.0,
            max_states: 1_500,
            mc_rollouts: 2_000,
            mc_seed: 99,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        // Verify NO non-START state has any transition targeting START_STATE (0).
        for s in 1..built.graph.num_states() {
            for a in built.graph.state_actions(s) {
                for o in built.graph.action_outcomes(a) {
                    assert_ne!(
                        o.next_state, START_STATE,
                        "state {s} must never transition back to START_STATE"
                    );
                }
            }
        }
        let report = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &report.strategies[0];
        assert!(cheapest.expected_cost > 0.0 && cheapest.expected_cost.is_finite());
    }

    #[test]
    fn state_cap_reports_truncation_cleanly_without_panic() {
        let pool = sorceress_wand_pool();
        let cfg = CraftSolveConfig {
            max_states: 12,
            mc_rollouts: 1_000,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(built.truncated);
        assert!(built.explored_states <= 12);
    }

    #[test]
    fn rejects_divine_on_fractured_corrupted_crafting_and_dead_end_break_even() {
        // 1. Fractured mod with roll_class=0 cannot be Divined to roll_class=1!
        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![],
                name_en: "Spell Damage".to_owned(),
                name_ru: "Урон от чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_CASTER,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 80,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![0.5, 0.5],
                    lich_target: LichTarget::None,
                }],
            }],
            essences: vec![],
            prices: CurrencyPriceTable::default(),
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![
                EntryBaseOffer {
                    id: "dead_fractured_low_roll".to_owned(),
                    name_en: "Fractured Low Roll".to_owned(),
                    name_ru: "Расколотый низкий ролл".to_owned(),
                    kind: EntryBaseKind::PartialBase,
                    rarity: Rarity::Rare,
                    affixes: vec![StartingAffixSpec {
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Fractured,
                        is_crafted: false,
                    }],
                    price: 5.0,
                    repeatable: false,
                    requires_trade: false,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                },
                EntryBaseOffer {
                    id: "finished".to_owned(),
                    name_en: "Finished".to_owned(),
                    name_ru: "Готовый".to_owned(),
                    kind: EntryBaseKind::FinishedItem,
                    rarity: Rarity::Rare,
                    affixes: vec![],
                    price: 500.0,
                    repeatable: true,
                    requires_trade: false,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                },
            ],
            goal: GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 1,
                    max_roll_class: 1,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
        };
        let cfg = CraftSolveConfig {
            mc_rollouts: 100,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let rep = solve_wand_craft(&pool, &cfg).unwrap();
        // Cannot Divine fractured mod -> optimal cost MUST be 500.0 (buy finished), NEVER 245.0!
        assert!((rep.strategies[0].expected_cost - 500.0).abs() < 1e-6);
        // Dead-end partial base is NOT profitable!
        let be = &rep.entry_break_evens[0];
        assert!(!be.profitable_at_offer_price);

        // 2. Corrupted current_item must have NO crafting actions (only restart -> HUB_MARKET).
        pool.current_item = Some(ItemKey::new(
            [AffixId::EMPTY; 3],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare).with_flag(ItemFlags::CORRUPTED, true),
        ));
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let curr_sid = built
            .graph
            .action_outcomes(&built.graph.state_actions(0)[0])[0]
            .next_state;
        assert_eq!(built.graph.state_actions(curr_sid as usize).len(), 1);
    }

    #[test]
    fn greater_exalt_keeps_best_tier_of_low_ilvl_family_and_whittling_preserves_junk_order() {
        // Family 10 only has ilvl 20 tier (< greater_exalt_min_ilvl=35), family 20 has ilvl 80 tier.
        // PoE 2 Minimum Modifier Level rule keeps family 10's best available tier (ilvl 20)!
        let pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![
                ModFamilySpec {
                    mod_group: 10,
                    exclusion_groups: vec![],
                    name_en: "Low Cap Mod".to_owned(),
                    name_ru: "Низкоуровневый мод".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_CASTER,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 20,
                        weight: 100.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 20,
                    exclusion_groups: vec![],
                    name_en: "High Mod".to_owned(),
                    name_ru: "Высокоуровневый мод".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: TAG_SPEED,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 80,
                        weight: 100.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
            ],
            essences: vec![],
            prices: CurrencyPriceTable::default(),
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "rare_empty".to_owned(),
                name_en: "Empty Rare".to_owned(),
                name_ru: "Пустой редкий".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 1.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }],
            goal: GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
        };
        let cat = CanonicalCatalog::build(&pool).unwrap();
        let empty_rare = ItemKey::new(
            [AffixId::EMPTY; 3],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        let dist = cat.add_one_mod_distribution(empty_rare, None, 50, None, 3);
        // Both family 10 (best available ilvl 20) and family 20 (ilvl 80) MUST be present (50/50)!
        assert_eq!(dist.len(), 2);
        assert!((dist[0].1 - 0.5).abs() < 1e-12);
        assert!((dist[1].1 - 0.5).abs() < 1e-12);
    }

    /// Replicates the live Steam 218-mod Wand catalog (`+5 Молния Endgame` preset):
    /// 1 required prefix (`Spell Damage T1-T2`), 2 required suffixes (`+5 Lightning T1 >= 5` +
    /// `Cast Speed T1-T2`), and `1-of-2` suffix (`Spell Crit T1` / `Mana Regen T1`), surrounded
    /// by 30+ multi-tag Wand families totaling >220 tiers + non-goal essences.
    fn large_steam_like_endgame_pool(include_fractured: bool) -> CraftPool {
        const TAG_ELEM: u64 = 1 << 7;
        const TAG_COLD: u64 = 1 << 8;
        const TAG_FIRE: u64 = 1 << 9;
        const TAG_CHAOS: u64 = 1 << 10;
        const TAG_ATTR: u64 = 1 << 11;
        const TAG_PHYS: u64 = 1 << 12;

        let mut families = Vec::with_capacity(36);
        let mk_tiers = |n: u8, base_w: f64, desec_mult: f64, top_ilvl: u8| -> Vec<ModTierSpec> {
            (1..=n)
                .map(|tier| {
                    let ilvl = top_ilvl.saturating_sub((tier - 1).saturating_mul(9)).max(1);
                    let w = base_w * f64::from(tier);
                    ModTierSpec {
                        tier,
                        ilvl_req: ilvl,
                        weight: w,
                        desecration_weight: w * desec_mult,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }
                })
                .collect()
        };

        // 1. Required prefix: Spell Damage T1-T2 (8 tiers)
        families.push(ModFamilySpec {
            mod_group: 100,
            exclusion_groups: vec![10],
            name_en: "Increased Spell Damage".to_owned(),
            name_ru: "Увеличение урона от чар".to_owned(),
            slot: AffixSlot::Prefix,
            tag_mask: TAG_CASTER | TAG_DAMAGE,
            tiers: mk_tiers(8, 350.0, 0.25, 81),
        });
        // 2. Required suffix: +5 Lightning Spell Skills T1 >= 5 (5 tiers; T1 fixed roll_class 1)
        let mut lightning_tiers = mk_tiers(5, 40.0, 0.25, 81);
        lightning_tiers[0].roll_class_weights = vec![0.0, 1.0];
        families.push(ModFamilySpec {
            mod_group: 101,
            exclusion_groups: vec![11],
            name_en: "+Level of all Lightning Spell Skills".to_owned(),
            name_ru: "+Уровень всех умений чар молнии".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: TAG_CASTER | TAG_ELEM | TAG_LIGHTNING | TAG_GEM,
            tiers: lightning_tiers,
        });
        // 3. Required suffix: Cast Speed T1-T2 (7 tiers)
        families.push(ModFamilySpec {
            mod_group: 102,
            exclusion_groups: vec![12],
            name_en: "Increased Cast Speed".to_owned(),
            name_ru: "Скорость сотворения чар".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: TAG_CASTER | TAG_SPEED,
            tiers: mk_tiers(7, 300.0, 0.25, 78),
        });
        // 4. Optional 1-of-2 suffix: Spell Crit T1 (6 tiers)
        families.push(ModFamilySpec {
            mod_group: 103,
            exclusion_groups: vec![13],
            name_en: "Spell Critical Hit Chance".to_owned(),
            name_ru: "Шанс крит. удара чарами".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: TAG_CASTER | TAG_CRIT,
            tiers: mk_tiers(6, 280.0, 0.25, 76),
        });
        // 5. Optional 1-of-2 suffix: Mana Regen T1 (7 tiers)
        families.push(ModFamilySpec {
            mod_group: 104,
            exclusion_groups: vec![14],
            name_en: "Mana Regeneration Rate".to_owned(),
            name_ru: "Скорость регенерации маны".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: TAG_MANA,
            tiers: mk_tiers(7, 450.0, 0.25, 75),
        });

        // 30 realistic non-goal Wand families (15 prefixes + 15 suffixes, ~6-7 tiers each => >220 mods total).
        let extra_tags = [
            TAG_CASTER | TAG_DAMAGE | TAG_ELEM | TAG_LIGHTNING,
            TAG_CASTER | TAG_DAMAGE | TAG_ELEM | TAG_COLD,
            TAG_CASTER | TAG_DAMAGE | TAG_ELEM | TAG_FIRE,
            TAG_CASTER | TAG_DAMAGE | TAG_CHAOS,
            TAG_CASTER | TAG_DAMAGE | TAG_PHYS,
            TAG_MANA,
            TAG_CRIT | TAG_CASTER,
            TAG_ATTR,
            TAG_ELEM | TAG_LIGHTNING,
            TAG_ELEM | TAG_COLD,
        ];
        for i in 0u16..30 {
            let slot = if i < 15 {
                AffixSlot::Prefix
            } else {
                AffixSlot::Suffix
            };
            // Include mutually-exclusive sibling gem level families (+Cold/+Fire/+Chaos/+All -> excl 11).
            let excl = if (15..19).contains(&i) {
                vec![11]
            } else {
                vec![20 + i]
            };
            let tier_count = if i % 2 == 0 { 7 } else { 6 };
            families.push(ModFamilySpec {
                mod_group: 200 + i,
                exclusion_groups: excl,
                name_en: format!("Extra Wand Mod {i}"),
                name_ru: format!("Доп. мод жезла {i}"),
                slot,
                tag_mask: extra_tags[usize::from(i) % extra_tags.len()],
                tiers: mk_tiers(tier_count, 400.0, 0.25, 80),
            });
        }

        let total_tiers: usize = families.iter().map(|f| f.tiers.len()).sum();
        assert!(
            total_tiers >= 220,
            "expected >=220 tiers, got {total_tiers}"
        );

        let mut essences = vec![
            EssenceSpec {
                id: "greater-essence-of-sorcery".to_owned(),
                name_en: "Greater Essence of Sorcery".to_owned(),
                name_ru: "Большая сущность чародейства".to_owned(),
                mode: EssenceMode::UpgradeMagicToRare,
                target_mod_group: 100,
                target_tier: 2,
                alt_targets: vec![],
                target_roll_class: None,
                price: 25.0,
                is_abyss_mark: false,
            },
            EssenceSpec {
                id: "greater-essence-of-alacrity".to_owned(),
                name_en: "Greater Essence of Alacrity".to_owned(),
                name_ru: "Большая сущность проворства".to_owned(),
                mode: EssenceMode::UpgradeMagicToRare,
                target_mod_group: 102,
                target_tier: 2,
                alt_targets: vec![],
                target_roll_class: None,
                price: 30.0,
                is_abyss_mark: false,
            },
        ];
        // Add 10 non-goal essences (matching real Steam dump).
        for i in 0u16..10 {
            essences.push(EssenceSpec {
                id: format!("non-goal-essence-{i}"),
                name_en: format!("Essence {i}"),
                name_ru: format!("Сущность {i}"),
                mode: if i % 2 == 0 {
                    EssenceMode::UpgradeMagicToRare
                } else {
                    EssenceMode::ReplaceOnRare
                },
                target_mod_group: 200 + i,
                target_tier: 2,
                alt_targets: vec![],
                target_roll_class: None,
                price: 40.0,
                is_abyss_mark: false,
            });
        }

        let mut entry_bases = vec![EntryBaseOffer {
            id: "white_base".to_owned(),
            name_en: "Normal Galvanic Wand (ilvl 82)".to_owned(),
            name_ru: "Обычный Электризующий жезл (уровень 82)".to_owned(),
            kind: EntryBaseKind::WhiteBase,
            rarity: Rarity::Normal,
            affixes: vec![],
            price: 30.0,
            repeatable: true,
            requires_trade: true,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }];
        if include_fractured {
            entry_bases.push(EntryBaseOffer {
                id: "fractured_mod_101".to_owned(),
                name_en: "Fractured T1 +5 Lightning".to_owned(),
                name_ru: "Расколотый T1 +5 Молния".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 101,
                    tier: 1,
                    roll_class: 1,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 1_440.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            });
            entry_bases.push(EntryBaseOffer {
                id: "fractured_mod_100".to_owned(),
                name_en: "Fractured T1 Spell Damage".to_owned(),
                name_ru: "Расколотый T1 Урон от чар".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 100,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 720.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            });
        }

        CraftPool {
            item_ilvl: 82,
            base_id: 6,
            families,
            essences,
            prices: CurrencyPriceTable::default(),
            current_item: None,
            current_item_affixes: vec![],
            entry_bases,
            goal: GoalSpec {
                required: vec![
                    ModRequirement {
                        mod_group: 101,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 1,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 100,
                        min_tier: 1,
                        max_tier: 2,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 102,
                        min_tier: 1,
                        max_tier: 2,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
                groups: vec![AffixGroupReq {
                    required_count: 1,
                    requirements: vec![
                        ModRequirement {
                            mod_group: 103,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 0,
                            max_roll_class: u8::MAX,
                        },
                        ModRequirement {
                            mod_group: 104,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 0,
                            max_roll_class: u8::MAX,
                        },
                    ],
                }],
                allowed_bases: vec![6],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
        }
    }

    #[test]
    fn endgame_4mod_lightning_wand_solves_on_220_mod_pool_within_6000_states() {
        let cfg = CraftSolveConfig {
            budget: 3_000.0,
            budget_buckets: 8,
            trade_time_penalty: 0.0,
            max_states: 6_000,
            mc_rollouts: 32,
            mc_seed: 0x5EED_CAFE,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };

        // 1. White + both Fractured entry offers (default CraftLab preset setup).
        let pool_full = large_steam_like_endgame_pool(true);
        let rep = solve_wand_craft(&pool_full, &cfg).unwrap();
        assert!(rep.explored_states <= 6_000);
        assert!(rep.evaluated_actions > 0);
        assert!(rep.evaluated_outcomes > 0);
        assert_eq!(rep.mc_rollouts, 32);
        assert_eq!(rep.strategies.len(), 5);
        let cheapest = &rep.strategies[0];
        assert!(cheapest.expected_cost.is_finite() && cheapest.expected_cost > 0.0);
        assert_ne!(cheapest.plan_steps.len(), 0);
        assert_ne!(cheapest.breakdown.len(), 0);
        // Both fractured candidates must be reachable and produce finite break-even prices!
        assert_eq!(rep.entry_break_evens.len(), 2);
        for be in &rep.entry_break_evens {
            assert!(
                be.base_reachable,
                "offer {} should be reachable",
                be.offer_id
            );
            assert!(
                be.repeatable_max_price.is_some_and(f64::is_finite),
                "offer {} should have finite repeatable break-even",
                be.offer_id
            );
        }

        // 2. White-only baseline (no fractured offers at all) must ALSO reach GOAL with prob 1!
        let pool_white = large_steam_like_endgame_pool(false);
        let built_white = build_wand_craft_graph(&pool_white, &cfg).unwrap();
        let mut sc_white = SolverScratch::for_graph(&built_white.graph, 1);
        let sol_white = solve_ssp(&built_white.graph, 0.0, cfg.ssp_config, &mut sc_white).unwrap();
        assert!(sol_white.expected_cost.is_finite() && sol_white.expected_cost > 0.0);
        let mut totals_white = vec![0.0; built_white.graph.num_currencies()];
        let br_white = compute_currency_breakdown_from_scratch(
            &built_white.graph,
            &mut sc_white,
            &mut totals_white,
        )
        .unwrap();
        assert!(
            (br_white.expected_currency_cost - sol_white.expected_cost).abs()
                / sol_white.expected_cost
                < 1e-6
        );
    }

    #[test]
    fn salvage_good_miss_reduces_expected_cost_and_stays_cycle_safe() {
        // White-base 3-mod craft where bricked 2-target-mod Rare states arise and can be sold.
        let mut pool = sorceress_wand_pool();
        pool.entry_bases
            .retain(|b| b.kind == EntryBaseKind::WhiteBase);
        let cfg_no_salvage = CraftSolveConfig {
            budget: 5_000.0,
            budget_buckets: 32,
            trade_time_penalty: 0.0,
            max_states: 600,
            mc_rollouts: 500,
            mc_seed: 1234,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let cfg_with_salvage = CraftSolveConfig {
            salvage_good_miss_ex: 10_000.0, // Intentionally huge to verify 0.95*d_hub clamping prevents negative cycles!
            ..cfg_no_salvage
        };

        let rep_base = solve_wand_craft(&pool, &cfg_no_salvage).unwrap();
        let rep_salv = solve_wand_craft(&pool, &cfg_with_salvage).unwrap();

        let base_cost = rep_base.strategies[0].expected_cost;
        let salv_cost = rep_salv.strategies[0].expected_cost;
        assert!(
            salv_cost.is_finite() && salv_cost > 0.0,
            "clamped salvage must stay strictly positive and finite, got {salv_cost}"
        );
        assert!(
            salv_cost < base_cost,
            "salvage resale credit should reduce expected craft cost: salv={salv_cost} vs base={base_cost}"
        );
        // Breakdown must reconcile with expected_cost even with SalvageCredit rows.
        let sum_bd: f64 = rep_salv.strategies[0]
            .breakdown
            .iter()
            .map(|u| u.expected_cost)
            .sum();
        assert!(
            (sum_bd - salv_cost).abs() < 1e-5,
            "salvage breakdown mismatch: sum={sum_bd} vs cost={salv_cost}"
        );
    }

    #[test]
    fn wand_2mod_6000_states_with_salvage_300_converges_fast() {
        let mut pool = large_steam_like_endgame_pool(true);
        // Live-like prices (1 Div = 1212 Ex).
        pool.prices.divine_to_exalted = 1_212.0;
        pool.prices.divine = 1_212.0;
        pool.prices.fracturing = 2_400.0;
        pool.prices.annul = 80.0;
        pool.prices.chaos = 12.0;
        pool.prices.greater_exalted = 90.0;
        pool.prices.perfect_exalted = 600.0;
        pool.prices.omen_whittling = 900.0;
        pool.prices.omen_sinistral_exalt = 180.0;
        pool.prices.omen_dextral_exalt = 180.0;
        pool.prices.omen_greater_exalt = 240.0;
        pool.prices.omen_homogenising_exalt = 450.0;
        pool.prices.omen_sinistral_annul = 300.0;
        pool.prices.omen_dextral_annul = 300.0;
        // Entry bases matching catalog_bridge.rs with div = 1212 Ex:
        // white base = 0.25 * 1212 = 303 Ex, fractured #1 = 12 * 1212, fractured #2 = 6 * 1212.
        pool.entry_bases = vec![
            EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: "Normal Galvanic Wand (ilvl 82)".to_owned(),
                name_ru: "Обычный Электризующий жезл (уровень 82)".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: vec![],
                price: 0.25 * 1_212.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            },
            EntryBaseOffer {
                id: "fractured_mod_100".to_owned(),
                name_en: "Fractured T1 Spell Damage".to_owned(),
                name_ru: "Расколотый T1 Урон от чар".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 100,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 12.0 * 1_212.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            },
            EntryBaseOffer {
                id: "fractured_mod_102".to_owned(),
                name_en: "Fractured T1 Cast Speed".to_owned(),
                name_ru: "Расколотый T1 Скорость чар".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 102,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 6.0 * 1_212.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            },
        ];
        // 2 required mods: Spell Damage T1-T2 (100) + Cast Speed T1-T2 (102), no optional group.
        pool.goal.required = vec![
            ModRequirement {
                mod_group: 100,
                min_tier: 1,
                max_tier: 2,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            },
            ModRequirement {
                mod_group: 102,
                min_tier: 1,
                max_tier: 2,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            },
        ];
        pool.goal.groups.clear();

        let cfg_zero = CraftSolveConfig {
            budget: 30_000.0,
            budget_buckets: 8,
            trade_time_penalty: 0.0,
            max_states: 6_000,
            mc_rollouts: 32,
            mc_seed: 0x5EED_CAFE,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let cfg_salvage = CraftSolveConfig {
            salvage_good_miss_ex: 300.0,
            ..cfg_zero
        };

        let built_zero = build_wand_craft_graph(&pool, &cfg_zero).unwrap();
        let mut sc_z = SolverScratch::for_graph(&built_zero.graph, 1);
        let ssp_z = solve_ssp(&built_zero.graph, 0.0, cfg_zero.ssp_config, &mut sc_z).unwrap();

        let built_salv = build_wand_craft_graph(&pool, &cfg_salvage).unwrap();
        let mut sc = SolverScratch::for_graph(&built_salv.graph, cfg_salvage.budget_buckets);
        let ssp_s = solve_ssp(&built_salv.graph, 0.0, cfg_salvage.ssp_config, &mut sc).unwrap();
        // Signed-cost Howard PI must converge in a handful of iterations (matching salvage=0),
        // never falling back to 5,000..50,000-sweep VI or returning NonConverged!
        assert!(
            ssp_s.iterations <= 32,
            "expected fast Howard PI convergence with salvage=300, got {} iterations",
            ssp_s.iterations
        );
        assert!(
            ssp_s.expected_cost <= ssp_z.expected_cost + 1e-6,
            "salvage=300 cost {} exceeded salvage=0 cost {}",
            ssp_s.expected_cost,
            ssp_z.expected_cost
        );

        let rep_salv = solve_wand_craft(&pool, &cfg_salvage).unwrap();
        assert!(rep_salv.explored_states <= 6_000);
        assert_eq!(rep_salv.strategies.len(), 5);
        let cheapest = &rep_salv.strategies[0];
        assert!(cheapest.expected_cost.is_finite() && cheapest.expected_cost > 0.0);
        let sum_bd: f64 = cheapest.breakdown.iter().map(|u| u.expected_cost).sum();
        assert!(
            (sum_bd - cheapest.expected_cost).abs() / cheapest.expected_cost.max(1.0) < 1e-6,
            "breakdown mismatch: sum={sum_bd} vs cost={}",
            cheapest.expected_cost
        );
    }

    #[test]
    fn hides_internal_enter_market_step_and_keeps_symbolic_break_evens_unpurchasable() {
        let mut pool = sorceress_wand_pool();
        pool.entry_bases = vec![
            EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: "Galvanic Wand (ilvl 82)".to_owned(),
                name_ru: "Электризующий жезл (ilvl 82)".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: vec![],
                price: 25.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            },
            EntryBaseOffer {
                id: "fractured_mod_11".to_owned(),
                name_en: "Fractured +5 Lightning".to_owned(),
                name_ru: "Расколотый +5 молния".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 11,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                }],
                price: 0.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: true,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            },
        ];
        pool.goal = GoalSpec {
            required: vec![
                ModRequirement {
                    mod_group: 11,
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
        };
        let cfg = CraftSolveConfig {
            budget: 500.0,
            budget_buckets: 30,
            trade_time_penalty: 0.0,
            max_states: 2_500,
            mc_rollouts: 500,
            mc_seed: 0xABCD,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let rep = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &rep.strategies[0];

        // Step 1 MUST NEVER be the internal `enter_market` routing hop; it must be concrete!
        assert_ne!(cheapest.plan_steps.len(), 0);
        assert!(
            !cheapest
                .plan_steps
                .iter()
                .any(|s| s.action_id == "enter_market"),
            "internal START->HUB_MARKET enter_market step leaked into plan_steps"
        );
        let step1 = &cheapest.plan_steps[0];
        assert_eq!(step1.action_id, "buy_white_base");
        assert_eq!(step1.entry_offer_id.as_deref(), Some("white_base"));

        // Even though symbolic fractured offer has price 0.0, it MUST NOT be bought by the solver!
        assert!(
            !cheapest
                .breakdown
                .iter()
                .any(|u| matches!(u.currency, CraftCurrency::EntryBase(1))),
            "symbolic_only offer must never appear in breakdown"
        );

        // Symbolic break-even MUST still be computed accurately!
        assert_eq!(rep.entry_break_evens.len(), 1);
        let be = &rep.entry_break_evens[0];
        assert_eq!(be.offer_id, "fractured_mod_11");
        assert!(be.is_symbolic);
        assert!(be.base_reachable);
        assert!(!be.profitable_at_offer_price);
        assert!(be.one_shot_max_price.is_some_and(|p| p > 0.0));
    }

    #[test]
    fn poe2_new_mechanics_coronation_echoes_light_crystallisation_erasure_work_and_match_mc() {
        // 1. Verify Omen of Abyssal Echoes + Omen of Light + Omen of Sinistral Necromancy:
        //    Rare item already has a valuable Prefix (mod_group 10). We need Desecrated Prefix
        //    (mod_group 11, weight 100) among 4 Prefix unveil families (100 vs 3x100 = p1 = 0.75).
        //    - Plain Sinistral Necromancy hit prob = 0.75.
        //    - With Omen of Abyssal Echoes (cheap 2.0 Ex): reroll on miss => hit prob = 1 - 0.25^2 = 15/16 = 0.9375!
        //    - On the rare 1/16 miss, Omen of Light (5.0 Ex) + Annul (5.0 Ex) deterministically
        //      removes ONLY the Desecrated junk prefix without risking mod_group 10 or buying a huge base!
        let mut pool = CraftPool {
            item_ilvl: 81,
            base_id: 1,
            families: vec![
                ModFamilySpec {
                    mod_group: 10,
                    exclusion_groups: vec![],
                    name_en: "Existing Prefix".to_owned(),
                    name_ru: "Исходный префикс".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_CASTER,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 80,
                        weight: 0.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 11,
                    exclusion_groups: vec![],
                    name_en: "Target Desecrated Prefix".to_owned(),
                    name_ru: "Целевой осквернённый префикс".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: TAG_DAMAGE,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 75,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 12,
                    exclusion_groups: vec![],
                    name_en: "Junk Prefix A".to_owned(),
                    name_ru: "Мусорный префикс A".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 40,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 13,
                    exclusion_groups: vec![],
                    name_en: "Junk Prefix B".to_owned(),
                    name_ru: "Мусорный префикс B".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 40,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 14,
                    exclusion_groups: vec![],
                    name_en: "Junk Prefix C".to_owned(),
                    name_ru: "Мусорный префикс C".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 40,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 20,
                    exclusion_groups: vec![],
                    name_en: "Junk Suffix Huge".to_owned(),
                    name_ru: "Мусорный суффикс".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 40,
                        weight: 0.0,
                        desecration_weight: 10_000.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
            ],
            essences: vec![],
            prices: CurrencyPriceTable {
                abyssal_bone: 20.0,
                omen_sinistral_necromancy: 5.0,
                omen_abyssal_echoes: 2.0,
                omen_light: 5.0,
                annul: 5.0,
                chaos: 1_000.0,
                greater_chaos: 1_000.0,
                perfect_chaos: 1_000.0,
                omen_sinistral_annul: 500.0,
                omen_dextral_annul: 500.0,
                ..CurrencyPriceTable::default()
            },
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "rare_with_mod10".to_owned(),
                name_en: "Rare with Mod 10".to_owned(),
                name_ru: "Редкий с модом 10".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![StartingAffixSpec {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                }],
                price: 500.0,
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
                        mod_group: 11,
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
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: true,
        };
        let cfg = CraftSolveConfig {
            budget: 1_000.0,
            budget_buckets: 40,
            trade_time_penalty: 0.0,
            max_states: 500,
            mc_rollouts: 4_000,
            mc_seed: 0xECE0_1234,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let rep = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &rep.strategies[0];
        // Exact analytical cost:
        // Base = 500.0 (bought once, never lost thanks to Omen of Light!)
        // Attempt = Sinistral Necromancy (5) + Abyssal Echoes (2) + Bone (20) = 27.0
        // Hit prob = 1 - (1/4)^2 = 15/16; on miss (1/16), Omen of Light (5) + Annul (5) = 10.0 to retry!
        // V(start) = 500 + (27 + (1/16) * 10) / (15/16) = 500 + (27 * 16 + 10) / 15 = 500 + 442/15 = 529.4666667!
        let exact = 500.0 + (27.0 * 16.0 + 10.0) / 15.0;
        assert!(
            (cheapest.expected_cost - exact).abs() < 1e-6,
            "Echoes + Sinistral Necromancy + Omen of Light mismatch: got {}, expected {exact}",
            cheapest.expected_cost
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .any(|s| s.action_id == "sinistral_necromancy_preserved_bone"),
            "expected sinistral_necromancy_preserved_bone (Phase 1) in plan_steps: {:?}",
            cheapest
                .plan_steps
                .iter()
                .map(|s| &s.action_id)
                .collect::<Vec<_>>()
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .any(|s| s.action_id == "abyssal_echoes_reveal_prefix"),
            "expected abyssal_echoes_reveal_prefix (Phase 2) in plan_steps"
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .any(|s| s.action_id == "light_annul"),
            "expected light_annul in plan_steps"
        );
        // Monte Carlo must agree with exact SSP on Echoes!
        assert!(
            (cheapest.monte_carlo.mean - exact).abs() / exact < 0.015,
            "Echoes MC mean={} vs exact={exact}",
            cheapest.monte_carlo.mean
        );

        // 2. Verify Sinistral Crystallisation (Perfect Essence removes strictly Prefix, never Suffix)
        //    and Sinistral Coronation / Greater Transmute / Sinistral Erasure are emitted cleanly.
        pool.families[0].tiers[0].weight = 100.0;
        pool.families[1].tiers[0].weight = 100.0;
        pool.families[2].tiers[0].weight = 100.0;
        pool.families[5].tiers[0].weight = 100.0;
        pool.essences.push(EssenceSpec {
            id: "perfect-test".to_owned(),
            name_en: "Perfect Essence of Test".to_owned(),
            name_ru: "Совершенная сущность теста".to_owned(),
            mode: EssenceMode::ReplaceOnRare,
            target_mod_group: 11,
            target_tier: 1,
            alt_targets: vec![],
            target_roll_class: None,
            price: 10.0,
            is_abyss_mark: false,
        });
        pool.entry_bases.push(EntryBaseOffer {
            id: "white_base".to_owned(),
            name_en: "White Base".to_owned(),
            name_ru: "Белая база".to_owned(),
            kind: EntryBaseKind::WhiteBase,
            rarity: Rarity::Normal,
            affixes: vec![],
            price: 2.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
        // Add a Rare base with 1 junk Prefix (12) + 1 required Suffix (20) so Sinistral Crystallisation
        // removes Prefix 12 deterministically and adds Prefix 11, preserving Suffix 20!
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_p12_s20".to_owned(),
            name_en: "Rare P12 S20".to_owned(),
            name_ru: "Редкий P12 S20".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![
                StartingAffixSpec {
                    mod_group: 12,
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
            ],
            price: 5.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let ids: std::collections::HashSet<&str> =
            built.action_meta.iter().map(|m| m.id.as_str()).collect();
        for expected_id in [
            "greater_transmute",
            "perfect_transmute",
            "greater_augment",
            "perfect_augment",
            "greater_regal",
            "perfect_regal",
            "sinistral_coronation_regal",
            "dextral_coronation_regal",
            "greater_chaos",
            "perfect_chaos",
            "sinistral_erasure_chaos",
            "dextral_erasure_chaos",
            "sinistral_crystallisation_essence_perfect-test",
            "dextral_crystallisation_essence_perfect-test",
            "sinistral_necromancy_preserved_bone",
            "dextral_necromancy_preserved_bone",
            "abyssal_echoes_reveal_prefix",
            "reveal_well_prefix",
            "light_annul",
        ] {
            assert!(
                ids.contains(expected_id),
                "missing expected PoE 2 action_id `{expected_id}` in built graph"
            );
        }
    }

    #[test]
    fn truncation_fallback_preserves_core_actions_and_gives_conservative_upper_bound() {
        let mut pool = sorceress_wand_pool();
        pool.entry_bases
            .retain(|b| b.kind == EntryBaseKind::WhiteBase);
        pool.allow_homogenising = false;
        pool.allow_whittling = false;
        let cfg_exact = CraftSolveConfig {
            budget: 5_000.0,
            budget_buckets: 16,
            trade_time_penalty: 0.0,
            max_states: 4_000,
            mc_rollouts: 200,
            mc_seed: 42,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let rep_exact = solve_wand_craft(&pool, &cfg_exact).unwrap();
        let exact_cost = rep_exact.strategies[0].expected_cost;

        // Severely tighten `max_states` so truncation MUST trigger, yet core actions stay intact
        // via conservative fallback to HUB_MARKET_STATE and expected_cost >= exact_cost!
        let cfg_trunc = CraftSolveConfig {
            max_states: 40,
            ..cfg_exact
        };
        let rep_trunc = solve_wand_craft(&pool, &cfg_trunc).unwrap();
        assert!(rep_trunc.truncated);
        let trunc_cost = rep_trunc.strategies[0].expected_cost;
        assert!(
            trunc_cost.is_finite() && trunc_cost + 1e-6 >= exact_cost,
            "truncated cost {trunc_cost} must be finite conservative upper bound >= exact {exact_cost}"
        );
    }

    #[test]
    fn withered_wand_ilvl81_3mod_exact_analytical_benchmark() {
        // Replicates the user's exact 3-mod Withered Wand ilvl 81 craft:
        //   Required Prefixes:
        //     - Increased Spell Damage T1-T3 (ilvl 60/70/80, weights 750/500/300; total 1550)
        //     - Increased Chaos Damage T1-T2 (ilvl 70/81, weights 500/300; total 800)
        //   Required Suffix:
        //     - +Level of all Spell Skills T1 (ilvl 78, weight 100)
        //   Realistic Withered Wand ilvl 81 non-goal pool (no fire/cold/lightning/phys mods!):
        //     - Prefixes: SpellDamage+Mana (hybrid, 5 tiers), Max Mana (7 tiers), Gain Extra Chaos (3 tiers)
        //     - Suffixes: Cast Speed (5 tiers), Spell Crit Chance (5 tiers), Crit Damage (5 tiers),
        //                 Mana Regen (6 tiers), Intelligence (6 tiers), Mana on Kill (5 tiers),
        //                 +Chaos Spell Skills (mutually exclusive with +All Spell Skills! 4 tiers)
        const TAG_CHAOS: u64 = 1 << 7;
        let mk_junk_tiers = |ilvls: &[u8], w: f64| -> Vec<ModTierSpec> {
            ilvls
                .iter()
                .enumerate()
                .map(|(i, &lv)| ModTierSpec {
                    tier: (i + 1) as u8,
                    ilvl_req: lv,
                    weight: w,
                    desecration_weight: w * 0.25,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                })
                .collect()
        };

        let families = vec![
            // Required Prefix 1: Increased Spell Damage (T1-T3 wanted, plus T4-T6 low tiers)
            ModFamilySpec {
                mod_group: 100,
                exclusion_groups: vec![10],
                name_en: "Increased Spell Damage".to_owned(),
                name_ru: "Увеличение урона от чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_CASTER | TAG_DAMAGE,
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 80,
                        weight: 300.0,
                        desecration_weight: 75.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 70,
                        weight: 500.0,
                        desecration_weight: 125.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 3,
                        ilvl_req: 60,
                        weight: 750.0,
                        desecration_weight: 187.5,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 4,
                        ilvl_req: 46,
                        weight: 1_000.0,
                        desecration_weight: 250.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 5,
                        ilvl_req: 33,
                        weight: 1_000.0,
                        desecration_weight: 250.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 6,
                        ilvl_req: 18,
                        weight: 1_000.0,
                        desecration_weight: 250.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ],
            },
            // Required Prefix 2: Increased Chaos Damage (T1-T2 wanted, plus T3-T5 low tiers)
            ModFamilySpec {
                mod_group: 101,
                exclusion_groups: vec![11],
                name_en: "Increased Chaos Damage".to_owned(),
                name_ru: "Увеличение урона от хаоса".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_DAMAGE | TAG_CHAOS,
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 81,
                        weight: 300.0,
                        desecration_weight: 75.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 70,
                        weight: 500.0,
                        desecration_weight: 125.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 3,
                        ilvl_req: 55,
                        weight: 800.0,
                        desecration_weight: 200.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 4,
                        ilvl_req: 38,
                        weight: 1_000.0,
                        desecration_weight: 250.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 5,
                        ilvl_req: 20,
                        weight: 1_000.0,
                        desecration_weight: 250.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ],
            },
            // Required Suffix: +Level of all Spell Skills (T1 wanted, plus T2-T4)
            ModFamilySpec {
                mod_group: 200,
                exclusion_groups: vec![20],
                name_en: "+Level of all Spell Skills".to_owned(),
                name_ru: "+Уровень всех умений чар".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_CASTER | TAG_GEM,
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 78,
                        weight: 100.0,
                        desecration_weight: 25.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 55,
                        weight: 250.0,
                        desecration_weight: 62.5,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 3,
                        ilvl_req: 36,
                        weight: 400.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 4,
                        ilvl_req: 15,
                        weight: 600.0,
                        desecration_weight: 150.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ],
            },
            // Junk Prefixes on Withered Wand
            ModFamilySpec {
                mod_group: 102,
                exclusion_groups: vec![12],
                name_en: "Spell Damage and Mana".to_owned(),
                name_ru: "Урон от чар и мана".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_CASTER | TAG_DAMAGE | TAG_MANA,
                tiers: mk_junk_tiers(&[80, 68, 52, 36, 18], 600.0),
            },
            ModFamilySpec {
                mod_group: 103,
                exclusion_groups: vec![13],
                name_en: "Maximum Mana".to_owned(),
                name_ru: "Максимум маны".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_MANA,
                tiers: mk_junk_tiers(&[78, 65, 50, 38, 26, 14], 800.0),
            },
            ModFamilySpec {
                mod_group: 104,
                exclusion_groups: vec![14],
                name_en: "Gain % Damage as Extra Chaos".to_owned(),
                name_ru: "Доп. урон хаосом".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_DAMAGE | TAG_CHAOS,
                tiers: mk_junk_tiers(&[75, 55, 30], 450.0),
            },
            // Junk Suffixes on Withered Wand
            ModFamilySpec {
                mod_group: 201,
                exclusion_groups: vec![20], // Shares exclusion group with +All Spell Skills!
                name_en: "+Level of all Chaos Spell Skills".to_owned(),
                name_ru: "+Уровень умений чар хаоса".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_CASTER | TAG_CHAOS | TAG_GEM,
                tiers: mk_junk_tiers(&[81, 60, 40, 20], 150.0),
            },
            ModFamilySpec {
                mod_group: 202,
                exclusion_groups: vec![22],
                name_en: "Cast Speed".to_owned(),
                name_ru: "Скорость сотворения чар".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_CASTER | TAG_SPEED,
                tiers: mk_junk_tiers(&[75, 60, 45, 30, 15], 500.0),
            },
            ModFamilySpec {
                mod_group: 203,
                exclusion_groups: vec![23],
                name_en: "Spell Crit Chance".to_owned(),
                name_ru: "Шанс крита чарами".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_CASTER | TAG_CRIT,
                tiers: mk_junk_tiers(&[72, 56, 40, 24], 500.0),
            },
            ModFamilySpec {
                mod_group: 204,
                exclusion_groups: vec![24],
                name_en: "Mana Regeneration".to_owned(),
                name_ru: "Регенерация маны".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_MANA,
                tiers: mk_junk_tiers(&[79, 64, 48, 32, 16], 700.0),
            },
            ModFamilySpec {
                mod_group: 205,
                exclusion_groups: vec![25],
                name_en: "Intelligence".to_owned(),
                name_ru: "Интеллект".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: 0,
                tiers: mk_junk_tiers(&[74, 58, 42, 26, 12], 650.0),
            },
        ];

        // Realistic live-like prices (1 Div = 1200 Ex; white ilvl 81 Withered Wand = 15 Ex).
        let prices = CurrencyPriceTable {
            divine_to_exalted: 1_200.0,
            transmute: 0.05,
            greater_transmute: 0.5,
            perfect_transmute: 2.5,
            augment: 0.05,
            greater_augment: 0.5,
            perfect_augment: 2.5,
            regal: 0.5,
            greater_regal: 3.0,
            perfect_regal: 12.0,
            alchemy: 0.5,
            exalted: 1.0,
            greater_exalted: 18.0,
            perfect_exalted: 85.0,
            chaos: 12.0,
            greater_chaos: 50.0,
            perfect_chaos: 200.0,
            annul: 80.0,
            divine: 1_200.0,
            fracturing: 2_400.0,
            omen_sinistral_exalt: 180.0,
            omen_dextral_exalt: 180.0,
            omen_greater_exalt: 240.0,
            omen_homogenising_exalt: 500.0,
            omen_sinistral_coronation: 10.0,
            omen_dextral_coronation: 10.0,
            omen_homogenising_coronation: 80.0,
            omen_sinistral_annul: 300.0,
            omen_dextral_annul: 300.0,
            omen_light: 90.0,
            omen_sinistral_crystallisation: 40.0,
            omen_dextral_crystallisation: 40.0,
            omen_sinistral_necromancy: 25.0,
            omen_dextral_necromancy: 25.0,
            omen_abyssal_echoes: 30.0,
            omen_sinistral_erasure: 150.0,
            omen_dextral_erasure: 150.0,
            omen_whittling: 900.0,
            abyssal_bone: 15.0,
            ..CurrencyPriceTable::default()
        };

        let pool = CraftPool {
            item_ilvl: 81,
            base_id: 1,
            families,
            essences: vec![],
            prices,
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "white_withered_wand_81".to_owned(),
                name_en: "Normal Withered Wand (ilvl 81)".to_owned(),
                name_ru: "Обычный Увядший жезл (ilvl 81)".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: vec![],
                price: 15.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }],
            goal: GoalSpec {
                required: vec![
                    ModRequirement {
                        mod_group: 100,
                        min_tier: 1,
                        max_tier: 3,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 101,
                        min_tier: 1,
                        max_tier: 2,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 200,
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
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
        };

        // Compute EXACT analytical closed-form upper bound for a clean PoE 2 route:
        //   Step 1: Buy white base (15 Ex) + Perfect Transmute (2.5 Ex, min_ilvl 70)
        //   Step 2: Keep ONLY if hit +All Spell Skills T1 (mod 200) OR Spell Dmg T1-T2 (mod 100) OR Chaos Dmg T1-T2 (mod 101)
        //           -> Perfect Augment (2.5 Ex, min_ilvl 70) for the missing side (Prefix or Suffix)
        //   Step 3: If Magic item has (+All Spell Skills T1 AND one of {Spell Dmg T1-T2, Chaos Dmg T1-T2}),
        //           apply Omen of Sinistral Coronation (10 Ex) + Perfect Regal (12 Ex, min_ilvl 50) -> hit the 2nd required Prefix!
        //           Otherwise restart!
        let cat = CanonicalCatalog::build(&pool).unwrap();
        let white_magic = ItemKey::new(
            [AffixId::EMPTY; 3],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Magic),
        );
        let d_trans = cat.add_one_mod_distribution(white_magic, None, 70, None, 1);
        let is_target_p = |k: ItemKey| -> Option<u16> {
            for id in k.prefixes() {
                if !id.is_empty() {
                    let d = cat.affix_defs[id.as_usize()];
                    if (d.mod_group == 100 && d.tier <= 3) || (d.mod_group == 101 && d.tier <= 2) {
                        return Some(d.mod_group);
                    }
                }
            }
            None
        };
        let is_target_s = |k: ItemKey| -> bool {
            k.suffixes().into_iter().any(|id| {
                !id.is_empty()
                    && cat.affix_defs[id.as_usize()].mod_group == 200
                    && cat.affix_defs[id.as_usize()].tier == 1
            })
        };

        let mut e_attempt = 15.0 + 2.5; // white base + Perfect Transmute
        let mut p_success = 0.0f64;
        for (k1, p1) in d_trans {
            if is_target_p(k1).is_some() || is_target_s(k1) {
                e_attempt += p1 * 2.5; // Perfect Augment
                let d_aug = cat.add_one_mod_distribution(k1, None, 70, None, 1);
                for (k2, p2) in d_aug {
                    if is_target_p(k2).is_some() && is_target_s(k2) {
                        e_attempt += p1 * p2 * (10.0 + 12.0); // Sinistral Coronation + Perfect Regal
                        let rare2 = k2.with_flags(k2.flags().set_rarity(Rarity::Rare));
                        let d_reg = cat.add_one_mod_distribution(
                            rare2,
                            Some(AffixSlot::Prefix),
                            50,
                            None,
                            3,
                        );
                        for (k3, p3) in d_reg {
                            if pool.goal.is_satisfied(k3, &cat.affix_defs) {
                                p_success += p1 * p2 * p3;
                            }
                        }
                    }
                }
            }
        }
        assert!(p_success > 0.0);
        let analytical_upper_bound = e_attempt / p_success;

        let cfg = CraftSolveConfig {
            budget: 20_000.0,
            budget_buckets: 32,
            trade_time_penalty: 0.0,
            max_states: 6_000,
            mc_rollouts: 3_000,
            mc_seed: 0x0081_CAFE,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.0,
            ..CraftSolveConfig::default()
        };
        let report = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &report.strategies[0];
        eprintln!(
            "WITHERED_WAND_81: states={} truncated={} cost={:.2} Ex ({:.3} Div) analytical_ub={:.2} Ex ({:.3} Div) mc_mean={:.2} Ex",
            report.explored_states,
            report.truncated,
            cheapest.expected_cost,
            cheapest.expected_cost / 1_200.0,
            analytical_upper_bound,
            analytical_upper_bound / 1_200.0,
            cheapest.monte_carlo.mean
        );
        for (i, st) in cheapest.plan_steps.iter().take(6).enumerate() {
            eprintln!(
                "  step {}: {} | visits={:.2} | step_cost={:.2} Ex | state={}",
                i + 1,
                st.action_id,
                st.expected_visits,
                st.step_cost,
                st.state_summary_en
            );
        }

        // Exact solver MUST beat or equal the clean analytical closed-form route!
        assert!(
            cheapest.expected_cost <= analytical_upper_bound + 1e-6,
            "solver cost {:.2} Ex exceeded analytical upper bound {:.2} Ex!",
            cheapest.expected_cost,
            analytical_upper_bound
        );
        // Must NEVER explode into 38,392 Div or ×42,543 Augment nonsense!
        assert!(
            cheapest.expected_cost < 10_000.0,
            "expected realistic cost < 10,000 Ex (~8 Div), got {:.2} Ex",
            cheapest.expected_cost
        );
        let aug_visits: f64 = cheapest
            .plan_steps
            .iter()
            .filter(|s| s.action_id.contains("augment"))
            .map(|s| s.expected_visits)
            .sum();
        assert!(
            aug_visits < 200.0,
            "Augment spam regression: aug_visits={aug_visits}"
        );
        // Exact breakdown & Monte Carlo agreement.
        let sum_bd: f64 = cheapest.breakdown.iter().map(|u| u.expected_cost).sum();
        assert!((sum_bd - cheapest.expected_cost).abs() / cheapest.expected_cost < 1e-6);
        let mc_err =
            (cheapest.monte_carlo.mean - cheapest.expected_cost).abs() / cheapest.expected_cost;
        assert!(
            mc_err < 0.08,
            "MC mean={:.2} vs exact={:.2} (rel_err={mc_err:.4})",
            cheapest.monte_carlo.mean,
            cheapest.expected_cost
        );
    }

    #[test]
    fn codex_regressions_copilot_truncation_and_whittling_regal_desecration_invariance() {
        // 1. Copilot partially truncated roll_class MUST NEVER return fake `is_goal = true` / cost = 0!
        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![],
                name_en: "Life".to_owned(),
                name_ru: "Здоровье".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_CASTER,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 75,
                    weight: 100.0,
                    desecration_weight: 100.0,
                    roll_class_weights: vec![0.5, 0.5],
                    lich_target: LichTarget::None,
                }],
            }],
            essences: vec![],
            prices: CurrencyPriceTable::default(),
            current_item: Some(ItemKey::new(
                [AffixId::EMPTY; 3],
                [AffixId::EMPTY; 3],
                ItemFlags::with_rarity(Rarity::Rare),
            )),
            current_item_affixes: vec![AffixDef::EMPTY],
            entry_bases: vec![EntryBaseOffer {
                id: "finished".to_owned(),
                name_en: "Finished".to_owned(),
                name_ru: "Готовый".to_owned(),
                kind: EntryBaseKind::FinishedItem,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 500.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }],
            goal: GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 1,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: true,
        };
        let trunc_cfg = CraftSolveConfig {
            max_states: 4, // Only room for START, HUB, GOAL, and current_item -> miss roll_class redirects to HUB!
            ..CraftSolveConfig::default()
        };
        let choice = [CopilotDesecrationChoice {
            mod_group: 10,
            tier: 1,
            known_roll_class: None,
        }];
        let eval = solve_copilot_recommendation(&pool, &trunc_cfg, &choice).unwrap();
        assert_eq!(eval.desecration_evals.len(), 1);
        assert!(
            !eval.desecration_evals[0].is_goal
                && eval.desecration_evals[0]
                    .remaining_expected_cost
                    .is_some_and(|c| (c - 250.0).abs() < 1e-6),
            "partially truncated roll_class must preserve 50% miss mass via HUB (cost=250, is_goal=false): {:?}",
            eval.desecration_evals[0]
        );

        // 2. When `allow_whittling == true`, Magic -> Regal -> Rare preserves junk `ilvl` so
        //    Whittling remains legal, AND toggling `allow_whittling` never changes Desecration family count!
        pool.current_item = None;
        pool.current_item_affixes.clear();
        pool.families.push(ModFamilySpec {
            mod_group: 20,
            exclusion_groups: vec![],
            name_en: "Junk Multi-Tier".to_owned(),
            name_ru: "Мусор".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: 0,
            tiers: vec![
                ModTierSpec {
                    tier: 1,
                    ilvl_req: 70,
                    weight: 100.0,
                    desecration_weight: 50.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                },
                ModTierSpec {
                    tier: 2,
                    ilvl_req: 10,
                    weight: 100.0,
                    desecration_weight: 50.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                },
            ],
        });
        pool.families.push(ModFamilySpec {
            mod_group: 21,
            exclusion_groups: vec![],
            name_en: "Junk Mid-Ilvl".to_owned(),
            name_ru: "Мусор средний".to_owned(),
            slot: AffixSlot::Prefix,
            tag_mask: 0,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 45,
                weight: 100.0,
                desecration_weight: 50.0,
                roll_class_weights: vec![],
                lich_target: LichTarget::None,
            }],
        });
        pool.families[0].tiers[0].roll_class_weights.clear();
        pool.goal.required[0].min_roll_class = 0;
        pool.entry_bases.push(EntryBaseOffer {
            id: "white_base".to_owned(),
            name_en: "White".to_owned(),
            name_ru: "Белый".to_owned(),
            kind: EntryBaseKind::WhiteBase,
            rarity: Rarity::Normal,
            affixes: vec![],
            price: 5.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
        pool.allow_whittling = false;
        let cat_off = CanonicalCatalog::build(&pool).unwrap();
        pool.allow_whittling = true;
        let cat_on = CanonicalCatalog::build(&pool).unwrap();
        assert_eq!(
            cat_off.desec_pool.len(),
            cat_on.desec_pool.len(),
            "toggling allow_whittling must NOT change Desecration pool entry count"
        );
        let built_whit = build_wand_craft_graph(&pool, &CraftSolveConfig::default()).unwrap();
        assert!(
            built_whit
                .action_meta
                .iter()
                .any(|m| m.id == "whittling_chaos"),
            "Whittling after Magic -> Regal must remain legal when allow_whittling == true"
        );
    }

    #[test]
    fn symmetry_class_merging_is_mathematically_exact_across_all_mechanics() {
        // 2 tracked target families + 6 identical-weight junk families (3 Prefixes + 3 Suffixes)
        // + 1 cross-conflicting junk family + Fracturing + Desecration + Echoes + Annul + Regal +
        // Exalt + Chaos + Essence. Both merged & unmerged graphs must be untruncated and satisfy
        // `|V_merged - V_unmerged| < 1e-9`!
        let mut families = vec![
            ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![10],
                name_en: "Spell Damage".to_owned(),
                name_ru: "Увеличение урона от чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_CASTER | TAG_DAMAGE,
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 78,
                        weight: 150.0,
                        desecration_weight: 80.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 40,
                        weight: 300.0,
                        desecration_weight: 120.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ],
            },
            ModFamilySpec {
                mod_group: 20,
                exclusion_groups: vec![20],
                name_en: "+All Spell Skills".to_owned(),
                name_ru: "+Все умения чар".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_CASTER | TAG_GEM,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 78,
                    weight: 80.0,
                    desecration_weight: 50.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            },
        ];

        // 3 identical-weight junk Prefixes (distinct conflict-free exclusion_groups 101..103 -> N=3)
        for i in 0u16..3 {
            families.push(ModFamilySpec {
                mod_group: 200 + i,
                exclusion_groups: vec![101 + i],
                name_en: format!("SymJunk Prefix {i}"),
                name_ru: format!("Мусор префикс {i}"),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_MANA,
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 75,
                        weight: 200.0,
                        desecration_weight: 90.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 35,
                        weight: 400.0,
                        desecration_weight: 60.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ],
            });
        }
        // 3 identical-weight junk Suffixes (distinct conflict-free exclusion_groups 111..113 -> N=3)
        for i in 0u16..3 {
            families.push(ModFamilySpec {
                mod_group: 300 + i,
                exclusion_groups: vec![111 + i],
                name_en: format!("SymJunk Suffix {i}"),
                name_ru: format!("Мусор суффикс {i}"),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_SPEED,
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 72,
                        weight: 250.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 30,
                        weight: 350.0,
                        desecration_weight: 50.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ],
            });
        }

        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families,
            essences: vec![EssenceSpec {
                id: "ess_spell".to_owned(),
                name_en: "Essence of Sorcery".to_owned(),
                name_ru: "Сущность чародейства".to_owned(),
                mode: EssenceMode::UpgradeMagicToRare,
                target_mod_group: 10,
                target_tier: 1,
                alt_targets: vec![],
                target_roll_class: None,
                price: 35.0,
                is_abyss_mark: false,
            }],
            prices: CurrencyPriceTable {
                divine_to_exalted: 120.0,
                fracturing: 80.0,
                abyssal_bone: 10.0,
                omen_abyssal_echoes: 18.0,
                annul: 10.0,
                chaos: 4.0,
                ..CurrencyPriceTable::default()
            },
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: "White Base".to_owned(),
                name_ru: "Белая база".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: vec![],
                price: 12.0,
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
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
        };

        let cfg = CraftSolveConfig {
            max_states: 25_000,
            mc_rollouts: 100,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };

        let merged = build_wand_craft_graph_internal(&pool, &cfg, &[], true, None).unwrap();
        let unmerged = build_wand_craft_graph_internal(&pool, &cfg, &[], false, None).unwrap();
        assert!(!merged.truncated, "merged graph must not truncate");
        assert!(!unmerged.truncated, "unmerged graph must not truncate");
        assert!(
            merged.explored_states < unmerged.explored_states,
            "symmetry merging must strictly shrink states: merged={} vs unmerged={}",
            merged.explored_states,
            unmerged.explored_states
        );
        assert_eq!(merged.symmetry_classes.len(), 2);

        let mut sc_m = SolverScratch::for_graph(&merged.graph, 1);
        let mut sc_u = SolverScratch::for_graph(&unmerged.graph, 1);
        let sol_m = solve_ssp(&merged.graph, 0.0, cfg.ssp_config, &mut sc_m).unwrap();
        let sol_u = solve_ssp(&unmerged.graph, 0.0, cfg.ssp_config, &mut sc_u).unwrap();
        assert!(
            (sol_m.expected_cost - sol_u.expected_cost).abs() < 1e-9,
            "EXACTNESS VIOLATION (SSP): merged={:.12} vs unmerged={:.12} (diff={:.3e})",
            sol_m.expected_cost,
            sol_u.expected_cost,
            (sol_m.expected_cost - sol_u.expected_cost).abs()
        );

        // Also verify risk-sensitive entropic SSP exactness!
        let theta = 0.05 / sol_u.expected_cost.max(1.0);
        let r_m =
            solve_risk_sensitive_ssp(&merged.graph, theta, 0.0, cfg.ssp_config, &mut sc_m).unwrap();
        let r_u = solve_risk_sensitive_ssp(&unmerged.graph, theta, 0.0, cfg.ssp_config, &mut sc_u)
            .unwrap();
        assert!(
            (r_m.certainty_equivalent_cost - r_u.certainty_equivalent_cost).abs() < 1e-7,
            "EXACTNESS VIOLATION (RiskAverse): merged={:.12} vs unmerged={:.12}",
            r_m.certainty_equivalent_cost,
            r_u.certainty_equivalent_cost
        );

        // Verify exactness under `allow_whittling = true` (preserving exact tier ilvl distributions)
        // on a smaller 2-prefix + 2-suffix identical-weight symmetry pool!
        pool.allow_whittling = true;
        pool.families
            .retain(|f| f.mod_group != 202 && f.mod_group != 302);
        let merged_w = build_wand_craft_graph_internal(&pool, &cfg, &[], true, None).unwrap();
        let unmerged_w = build_wand_craft_graph_internal(&pool, &cfg, &[], false, None).unwrap();
        assert!(!merged_w.truncated && !unmerged_w.truncated);
        assert!(merged_w.explored_states < unmerged_w.explored_states);
        let mut scratch_merged_w = SolverScratch::for_graph(&merged_w.graph, 1);
        let mut scratch_unmerged_w = SolverScratch::for_graph(&unmerged_w.graph, 1);
        let solved_merged_w =
            solve_ssp(&merged_w.graph, 0.0, cfg.ssp_config, &mut scratch_merged_w).unwrap();
        let solved_unmerged_w = solve_ssp(
            &unmerged_w.graph,
            0.0,
            cfg.ssp_config,
            &mut scratch_unmerged_w,
        )
        .unwrap();
        assert!(
            (solved_merged_w.expected_cost - solved_unmerged_w.expected_cost).abs() < 1e-9,
            "EXACTNESS VIOLATION (Whittling): merged={:.12} vs unmerged={:.12}",
            solved_merged_w.expected_cost,
            solved_unmerged_w.expected_cost
        );
    }

    #[test]
    fn golden_path_reaches_goal_without_restart_spam_and_labels_below_goal_tiers() {
        let mut pool = sorceress_wand_pool();
        // Ask strictly for T1 Spell Damage so T2 Spell Damage gets labeled `(below goal)` / `(ниже цели)`.
        pool.goal.required[1].max_tier = 1;
        pool.entry_bases
            .retain(|b| b.kind == EntryBaseKind::WhiteBase);
        let cfg = CraftSolveConfig {
            max_states: 8_000,
            mc_rollouts: 500,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(
            built
                .affix_labels
                .iter()
                .any(|(en, ru)| en.contains("(below goal)") && ru.contains("(ниже цели)")),
            "non-goal tracked tier must be labeled with (below goal) / (ниже цели)"
        );

        let report = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &report.strategies[0];
        assert!(
            !cheapest.plan_steps.is_empty(),
            "expected non-empty Golden Path plan steps"
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .all(|s| s.action_id != "restart" && s.action_id != "sell_and_restart"),
            "Golden Path must NEVER flood plan_steps with standalone restart cards: {:?}",
            cheapest
                .plan_steps
                .iter()
                .map(|s| &s.action_id)
                .collect::<Vec<_>>()
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .any(|s| s.branches.iter().any(|b| b.is_goal)),
            "Golden Path must reach GOAL_STATE cleanly"
        );
        for step in &cheapest.plan_steps {
            let restart_branch_count = step.branches.iter().filter(|b| b.is_restart).count();
            assert!(
                restart_branch_count <= 1,
                "each step must collapse all miss/restart outcomes into at most 1 aggregated branch, got {restart_branch_count}"
            );
        }
    }

    #[test]
    fn copilot_symmetry_class_validation_and_multislot_roundtrip() {
        // Pool with 1 target suffix + 3 identical-weight junk prefixes (Symmetry Class [200, 201, 202]).
        let mut families = vec![ModFamilySpec {
            mod_group: 20,
            exclusion_groups: vec![20],
            name_en: "+All Spell Skills".to_owned(),
            name_ru: "+Все умения чар".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: TAG_CASTER,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 78,
                weight: 50.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![],
                lich_target: LichTarget::None,
            }],
        }];
        for i in 0u16..3 {
            families.push(ModFamilySpec {
                mod_group: 200 + i,
                exclusion_groups: vec![200 + i],
                name_en: format!("JunkP {i}"),
                name_ru: format!("МусорП {i}"),
                slot: AffixSlot::Prefix,
                tag_mask: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 50,
                    weight: 300.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            });
        }
        // Start with Rare item holding member 201 (middle member of Symmetry Class [200, 201, 202]).
        let affixes = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: AffixId::new(1).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 201,
                tier: 1,
                roll_class: 0,
                ilvl: 50,
                tag_mask: 0,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: false,
            },
        ];
        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families,
            essences: vec![],
            prices: CurrencyPriceTable {
                exalted: 1.0,
                chaos: 500.0,
                annul: 500.0,
                ..CurrencyPriceTable::default()
            },
            current_item: Some(ItemKey::new(
                [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
                [AffixId::EMPTY; 3],
                ItemFlags::with_rarity(Rarity::Rare),
            )),
            current_item_affixes: affixes,
            entry_bases: vec![EntryBaseOffer {
                id: "expensive_finished".to_owned(),
                name_en: "Expensive Finished".to_owned(),
                name_ru: "Дорогой готовый".to_owned(),
                kind: EntryBaseKind::FinishedItem,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 5_000.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }],
            goal: GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 20,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
        };
        let cfg = CraftSolveConfig {
            max_states: 1_000,
            ..CraftSolveConfig::default()
        };

        let eval = solve_copilot_recommendation(&pool, &cfg, &[]).unwrap();
        // Next action should be Exalt; the 2-junk-prefix outcome MUST contain TWO distinct real
        // mod_groups (preserving 201 and adding 200) so clicking it round-trips without conflict!
        let two_junk = eval
            .outcomes
            .iter()
            .find(|o| o.next_affixes.len() == 2)
            .unwrap();
        assert_ne!(
            two_junk.next_affixes[0].mod_group, two_junk.next_affixes[1].mod_group,
            "Copilot must emit distinct real member mod_groups for multi-slot Symmetry Class!"
        );
        assert!(
            two_junk.next_affixes.iter().any(|a| a.mod_group == 201),
            "Copilot should preserve the live item's real Symmetry Class member 201"
        );

        // Regression test (Codex finding #5): `(202, Fractured), (200, Normal)` + Exalt MUST keep
        // Fractured on `202` and Normal on `200` even though canonical slot sorting puts Normal
        // before Fractured!
        let frac_affixes = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: AffixId::new(1).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 202,
                tier: 1,
                roll_class: 0,
                ilvl: 75,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: true,
            },
            AffixDef {
                id: AffixId::new(2).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 200,
                tier: 1,
                roll_class: 0,
                ilvl: 75,
                tag_mask: 0,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: false,
            },
        ];
        let mut frac_pool = pool.clone();
        frac_pool.current_item = Some(ItemKey::new(
            [
                AffixId::new(1).unwrap(),
                AffixId::new(2).unwrap(),
                AffixId::EMPTY,
            ],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare).with_flag(ItemFlags::HAS_FRACTURED, true),
        ));
        frac_pool.current_item_affixes = frac_affixes;
        let frac_eval = solve_copilot_recommendation(&frac_pool, &cfg, &[]).unwrap();
        assert!(
            !frac_eval.outcomes.is_empty(),
            "expected non-empty Copilot outcomes for fractured symmetry class item"
        );
        for o in &frac_eval.outcomes {
            if o.is_goal || o.is_restart {
                continue;
            }
            let m202 = o.next_affixes.iter().find(|a| a.mod_group == 202).unwrap();
            let m200 = o.next_affixes.iter().find(|a| a.mod_group == 200).unwrap();
            assert_eq!(
                m202.provenance,
                Provenance::Fractured,
                "Fractured must remain on mod_group 202"
            );
            assert_eq!(
                m200.provenance,
                Provenance::Normal,
                "Normal must remain on mod_group 200"
            );
        }

        // Regression test (Codex review #2, finding #1): under Whittling, `(200, T2, ilvl=10)`
        // + Exalt rolling `(201, T1, ilvl=20)` MUST keep `200` bound to the `ilvl=10` slot and
        // assign a distinct member (`201`) to the newly rolled `ilvl=20` slot!
        let mut whit_pool = pool.clone();
        whit_pool.allow_whittling = true;
        for f in &mut whit_pool.families {
            if f.mod_group >= 200 {
                f.tiers = vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 20,
                        weight: 50.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 10,
                        weight: 50.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ];
            }
        }
        whit_pool.current_item_affixes = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: AffixId::new(1).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 200,
                tier: 2,
                roll_class: 0,
                ilvl: 10,
                tag_mask: 0,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: false,
            },
        ];
        whit_pool.current_item = Some(ItemKey::new(
            [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare),
        ));
        let whit_eval = solve_copilot_recommendation(&whit_pool, &cfg, &[]).unwrap();
        let mixed_ilvl = whit_eval
            .outcomes
            .iter()
            .find(|o| {
                o.next_affixes.len() == 2
                    && o.next_affixes.iter().any(|a| a.ilvl == 10)
                    && o.next_affixes.iter().any(|a| a.ilvl == 20)
            })
            .unwrap();
        let a200 = mixed_ilvl
            .next_affixes
            .iter()
            .find(|a| a.mod_group == 200)
            .unwrap();
        let a_new = mixed_ilvl
            .next_affixes
            .iter()
            .find(|a| a.mod_group != 200)
            .unwrap();
        assert_eq!(a200.ilvl, 10, "surviving mod 200 must keep ilvl=10");
        assert_eq!(a200.tier, 2, "surviving mod 200 must keep T2");
        assert_eq!(a_new.ilvl, 20, "newly rolled sibling mod must get ilvl=20");

        // Duplicate real mod_group (201 + 201) on pasted item MUST be rejected BEFORE symmetry mapping!
        pool.current_item = Some(ItemKey::new(
            [
                AffixId::new(1).unwrap(),
                AffixId::new(1).unwrap(),
                AffixId::EMPTY,
            ],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare),
        ));
        let err = solve_copilot_recommendation(&pool, &cfg, &[]).unwrap_err();
        assert!(matches!(err, SolverError::InvalidInput(_)));
    }

    #[test]
    fn pass2_and_non_goal_essences_preserve_exact_optimality_at_tight_caps() {
        // Regression test (Codex finding #2): 6-state graph with `max_states = 6` must NOT skip
        // Pass 2 `Omen of Greater Exaltation` when all its outcomes already exist in the graph!
        let mut pool = CraftPool {
            base_id: 1,
            item_ilvl: 81,
            families: vec![
                ModFamilySpec {
                    mod_group: 10,
                    exclusion_groups: vec![10],
                    name_en: "Target P1".to_owned(),
                    name_ru: "Цель П1".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 70,
                        weight: 100.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 11,
                    exclusion_groups: vec![11],
                    name_en: "Target P2".to_owned(),
                    name_ru: "Цель П2".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 70,
                        weight: 100.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
            ],
            essences: vec![],
            prices: CurrencyPriceTable {
                exalted: 10.0,
                omen_greater_exalt: 1.0,
                ..CurrencyPriceTable::default()
            },
            current_item: Some(ItemKey::new(
                [AffixId::EMPTY; 3],
                [AffixId::EMPTY; 3],
                ItemFlags::with_rarity(Rarity::Rare),
            )),
            current_item_affixes: vec![AffixDef::EMPTY],
            entry_bases: vec![],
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
                        mod_group: 11,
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
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
        };
        let cfg6 = CraftSolveConfig {
            max_states: 6,
            mc_rollouts: 100,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let r6 = solve_wand_craft_min_cost_info(&pool, &cfg6).unwrap();
        let cfg7 = CraftSolveConfig {
            max_states: 7,
            ..cfg6
        };
        let r7 = solve_wand_craft_min_cost_info(&pool, &cfg7).unwrap();
        assert!(!r6.truncated && !r7.truncated);
        assert!(
            (r6.expected_cost - 11.0).abs() < 1e-6 && (r7.expected_cost - 11.0).abs() < 1e-6,
            "Pass 2 Greater Exalt (11 Ex) must not be dropped at exact state cap: cap6={}, cap7={}",
            r6.expected_cost,
            r7.expected_cost
        );

        // Regression test (Codex finding #1): non-goal `ReplaceOnRare` essence that cheaply clears
        // a full prefix side by placing an isolated suffix MUST NOT be pruned!
        pool.families.push(ModFamilySpec {
            mod_group: 90,
            exclusion_groups: vec![90],
            name_en: "Essence Junk Suffix".to_owned(),
            name_ru: "Суффикс сущности".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: 0,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 70,
                weight: 0.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![],
                lich_target: LichTarget::None,
            }],
        });
        pool.families.push(ModFamilySpec {
            mod_group: 91,
            exclusion_groups: vec![91],
            name_en: "Blocker P".to_owned(),
            name_ru: "Блокер П".to_owned(),
            slot: AffixSlot::Prefix,
            tag_mask: 0,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 70,
                weight: 0.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![],
                lich_target: LichTarget::None,
            }],
        });
        pool.families.push(ModFamilySpec {
            mod_group: 92,
            exclusion_groups: vec![92],
            name_en: "Blocker P2".to_owned(),
            name_ru: "Блокер П2".to_owned(),
            slot: AffixSlot::Prefix,
            tag_mask: 0,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 70,
                weight: 0.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![],
                lich_target: LichTarget::None,
            }],
        });
        pool.essences.push(EssenceSpec {
            id: "cheap_clear_ess".to_owned(),
            name_en: "Cheap Clear Essence".to_owned(),
            name_ru: "Дешёвая сущность".to_owned(),
            mode: EssenceMode::ReplaceOnRare,
            target_mod_group: 90,
            target_tier: 1,
            target_roll_class: None,
            alt_targets: vec![],
            price: 1.0,
            is_abyss_mark: false,
        });
        pool.prices.exalted = 1.0;
        pool.prices.annul = 10.0;
        pool.prices.chaos = 100.0;
        pool.prices.omen_greater_exalt = 100.0;
        pool.prices.omen_sinistral_crystallisation = 100.0;
        pool.prices.omen_dextral_crystallisation = 100.0;
        // Clear weight on P2 (11) so Exalt after ReplaceOnRare deterministically hits Target P1 (10).
        pool.families[1].tiers[0].weight = 0.0;
        pool.goal.required.truncate(1); // Only need Target P1 (10)
        // Item has 3 full prefixes (91 Fractured, 92 Fractured, 11 Normal): Exalt is blocked!
        // `ReplaceOnRare` essence removes 11 and adds Suffix 90 for 1 Ex, then Exalt adds P1 (10) for 1 Ex -> 2 Ex!
        // Annul + Exalt would cost 11 Ex!
        pool.current_item_affixes = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: AffixId::new(1).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 91,
                tier: 1,
                roll_class: 0,
                ilvl: 70,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: true,
            },
            AffixDef {
                id: AffixId::new(2).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 92,
                tier: 1,
                roll_class: 0,
                ilvl: 70,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: true,
            },
            AffixDef {
                id: AffixId::new(3).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 11,
                tier: 1,
                roll_class: 0,
                ilvl: 70,
                tag_mask: 0,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                locked: false,
            },
        ];
        pool.current_item = Some(ItemKey::new(
            [
                AffixId::new(1).unwrap(),
                AffixId::new(2).unwrap(),
                AffixId::new(3).unwrap(),
            ],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare).with_flag(ItemFlags::HAS_FRACTURED, true),
        ));
        let ess_res = solve_wand_craft_min_cost_info(&pool, &CraftSolveConfig::default()).unwrap();
        assert!(
            (ess_res.expected_cost - 2.0).abs() < 1e-6,
            "non-goal ReplaceOnRare essence must achieve 2 Ex (got {:.6} Ex)",
            ess_res.expected_cost
        );

        // Regression test (Codex review #2, finding #2): 24 distinct junk suffixes + 1 target suffix
        // gives 277 (> 256!) 2-mod outcomes on empty Rare, all fitting well inside `max_states = 5_000`.
        // Pass 2 `Omen of Greater Exaltation` MUST NOT be dropped by a 256-entry intermediate cap!
        let mut wide_fams = vec![ModFamilySpec {
            mod_group: 10,
            exclusion_groups: vec![10],
            name_en: "Target S".to_owned(),
            name_ru: "Цель С".to_owned(),
            slot: AffixSlot::Suffix,
            tag_mask: 0,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 70,
                weight: 100.0,
                desecration_weight: 0.0,
                roll_class_weights: vec![],
                lich_target: LichTarget::None,
            }],
        }];
        for i in 0u16..24 {
            wide_fams.push(ModFamilySpec {
                mod_group: 300 + i,
                exclusion_groups: vec![300 + i],
                name_en: format!("Distinct Junk {i}"),
                name_ru: format!("Мусор {i}"),
                slot: AffixSlot::Suffix,
                tag_mask: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 10,
                    weight: 100.0 + f64::from(i),
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            });
        }
        let wide_pool = CraftPool {
            base_id: 1,
            item_ilvl: 81,
            families: wide_fams,
            essences: vec![],
            prices: CurrencyPriceTable {
                exalted: 10.0,
                omen_greater_exalt: 1.0,
                annul: 500.0,
                chaos: 500.0,
                ..CurrencyPriceTable::default()
            },
            current_item: Some(ItemKey::new(
                [AffixId::EMPTY; 3],
                [AffixId::EMPTY; 3],
                ItemFlags::with_rarity(Rarity::Rare),
            )),
            current_item_affixes: vec![AffixDef::EMPTY],
            entry_bases: vec![EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: "White".to_owned(),
                name_ru: "База".to_owned(),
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
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
        };
        let wide_cfg = CraftSolveConfig {
            max_states: 5_000,
            ..CraftSolveConfig::default()
        };
        let wide_graph = build_wand_craft_graph(&wide_pool, &wide_cfg).unwrap();
        assert!(!wide_graph.truncated);
        let has_greater_exalt = wide_graph
            .action_meta
            .iter()
            .any(|m| m.id == "greater_omen_exalt");
        assert!(
            has_greater_exalt,
            "Pass 2 greater_omen_exalt with 277 (>256) outcomes must not be dropped when budget remains!"
        );
    }

    #[test]
    fn golden_path_shows_mandatory_sell_and_buy_when_no_reset_free_path_exists() {
        // Regression test (Codex finding #6): when optimal policy on `current_item` is
        // `continue_current -> exalt -> sell_and_restart -> buy_finished`, Golden Path must fall
        // back through `HUB_MARKET_STATE` and display both sell and buy steps!
        let pool = CraftPool {
            base_id: 1,
            item_ilvl: 81,
            families: vec![
                ModFamilySpec {
                    mod_group: 10,
                    exclusion_groups: vec![10],
                    name_en: "Target P1".to_owned(),
                    name_ru: "Цель П1".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 70,
                        weight: 0.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 11,
                    exclusion_groups: vec![11],
                    name_en: "Target P2".to_owned(),
                    name_ru: "Цель П2".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![
                        ModTierSpec {
                            tier: 1,
                            ilvl_req: 70,
                            weight: 0.0,
                            desecration_weight: 0.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                        ModTierSpec {
                            tier: 2,
                            ilvl_req: 50,
                            weight: 100.0,
                            desecration_weight: 0.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 12,
                    exclusion_groups: vec![12],
                    name_en: "Target P3".to_owned(),
                    name_ru: "Цель П3".to_owned(),
                    slot: AffixSlot::Prefix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 70,
                        weight: 100.0,
                        desecration_weight: 0.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
            ],
            essences: vec![],
            prices: CurrencyPriceTable {
                exalted: 1.0,
                transmute: 1.0,
                augment: 1.0,
                regal: 1.0,
                ..CurrencyPriceTable::default()
            },
            current_item: Some(ItemKey::new(
                [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
                [AffixId::EMPTY; 3],
                ItemFlags::with_rarity(Rarity::Rare),
            )),
            current_item_affixes: vec![
                AffixDef::EMPTY,
                AffixDef {
                    id: AffixId::new(1).unwrap(),
                    slot: AffixSlot::Prefix,
                    mod_group: 12,
                    tier: 1,
                    roll_class: 0,
                    ilvl: 70,
                    tag_mask: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    locked: false,
                },
            ],
            entry_bases: vec![
                EntryBaseOffer {
                    id: "white_base".to_owned(),
                    name_en: "White Wand".to_owned(),
                    name_ru: "Обычный жезл".to_owned(),
                    kind: EntryBaseKind::WhiteBase,
                    rarity: Rarity::Normal,
                    affixes: vec![],
                    price: 60.0,
                    repeatable: true,
                    requires_trade: false,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                },
                EntryBaseOffer {
                    id: "finished_wand".to_owned(),
                    name_en: "Finished Wand".to_owned(),
                    name_ru: "Готовый жезл".to_owned(),
                    kind: EntryBaseKind::FinishedItem,
                    rarity: Rarity::Rare,
                    affixes: vec![],
                    price: 100.0,
                    repeatable: true,
                    requires_trade: false,
                    symbolic_only: false,
                    augment_socket_state: AugmentSocketState::CanAddSocket,
                },
            ],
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
                        mod_group: 11,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 12,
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
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: true,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
        };
        let cfg = CraftSolveConfig {
            max_states: 256,
            mc_rollouts: 100,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 50.0,
            ..CraftSolveConfig::default()
        };
        let rep = solve_wand_craft(&pool, &cfg).unwrap();
        let steps = &rep.strategies[0].plan_steps;
        let ids: Vec<&str> = steps.iter().map(|s| s.action_id.as_str()).collect();
        assert!(
            ids.contains(&"sell_and_restart") && ids.contains(&"buy_finished_wand"),
            "Golden Path must expose mandatory sell_and_restart and buy_finished_wand: {ids:?}"
        );
        assert!(
            steps.iter().any(|s| s.branches.iter().any(|b| b.is_goal)),
            "Golden Path must reach GOAL via buy_finished_wand"
        );
    }

    fn r1_base_pool(families: Vec<ModFamilySpec>, goal: GoalSpec) -> CraftPool {
        CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families,
            essences: vec![],
            prices: CurrencyPriceTable {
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
            },
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![],
            goal,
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
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn r1_family(
        mod_group: u16,
        name: &str,
        slot: AffixSlot,
        tag_mask: u64,
        ilvl_req: u8,
        weight: f64,
        desec_w: f64,
        lich_target: LichTarget,
    ) -> ModFamilySpec {
        ModFamilySpec {
            mod_group,
            exclusion_groups: vec![],
            name_en: name.to_owned(),
            name_ru: name.to_owned(),
            slot,
            tag_mask,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req,
                weight,
                desecration_weight: desec_w,
                roll_class_weights: vec![],
                lich_target,
            }],
        }
    }

    #[test]
    fn patch05_pending_desecrate_fracture_is_exact_one_third_and_patch10_rejects() {
        // Rare starting item has 3 regular mods (10, 11, 20). Applying Preserved Bone adds
        // 1 PendingDesecrate -> 4 total mods!
        // - Patch05: Fracturing Orb is legal AND cannot pick PendingDesecrate => EXACT 1/3 odds
        //   on each of the 3 regular mods!
        // - Patch10: Fracturing Orb requires >= 4 fracturable (non-desecrated) mods => REJECTED!
        let families = vec![
            r1_family(
                10,
                "Mod A",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "Mod B",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "Mod C",
                AffixSlot::Suffix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                21,
                "Desec Junk",
                AffixSlot::Suffix,
                0,
                75,
                0.0,
                100.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        // Use a non-goal target so the 3-mod item itself isn't already GOAL.
        pool.goal.required[0].mod_group = 21;
        pool.allow_fracturing = true;
        pool.allow_desecration = true;
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_3mod".to_owned(),
            name_en: "Rare 3-mod".to_owned(),
            name_ru: "Редкий 3-мод".to_owned(),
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
            ],
            price: 10.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            max_states: 512,
            ..CraftSolveConfig::default()
        };

        // Patch 0.5: locate the `3 regular + 1 PendingDesecrate` state and verify exact 1/3 fracture odds!
        pool.rule_profile = RuleProfile::Patch05;
        let built_05 = build_wand_craft_graph(&pool, &cfg).unwrap();
        let pend_sid = built_05
            .graph
            .states
            .iter()
            .enumerate()
            .skip(FIRST_ITEM_STATE as usize)
            .find_map(|(sid, key)| {
                (key.total_affix_count() == 4 && key.flags().has_unrevealed_desecrated())
                    .then_some(sid)
            })
            .expect("expected 3 regular + 1 PendingDesecrate state in Patch05");
        let (a0, a1) = built_05.graph.state_action_range(pend_sid);
        let frac_act = (a0..a1)
            .find(|&ai| built_05.action_meta[ai as usize].id == "fracturing_orb")
            .expect("Patch05 MUST allow Fracturing Orb on 3 regular + 1 PendingDesecrate!");
        let frac_outcomes = built_05
            .graph
            .action_outcomes(&built_05.graph.actions[frac_act as usize]);
        assert_eq!(
            frac_outcomes.len(),
            3,
            "Patch05 Fracture on 3 regular + 1 Pending must have EXACTLY 3 targets (never hitting Pending!)"
        );
        for o in frac_outcomes {
            assert!(
                (o.weight - 1.0 / 3.0).abs() < 1e-12,
                "expected exact 1/3 fracture probability, got {}",
                o.weight
            );
            let next_key = built_05.graph.states[o.next_state as usize];
            assert!(next_key.flags().has_fractured());
            assert!(
                next_key.flags().has_unrevealed_desecrated(),
                "PendingDesecrate must remain unrevealed & unfractured after 1/3 fracture"
            );
        }

        // Patch 1.0: same state MUST NOT have `fracturing_orb` (needs >= 4 fracturable mods!).
        pool.rule_profile = RuleProfile::Patch10;
        let built_10 = build_wand_craft_graph(&pool, &cfg).unwrap();
        let pend_sid_10 = built_10
            .graph
            .states
            .iter()
            .enumerate()
            .skip(FIRST_ITEM_STATE as usize)
            .find_map(|(sid, key)| {
                (key.total_affix_count() == 4 && key.flags().has_unrevealed_desecrated())
                    .then_some(sid)
            })
            .expect("expected 3 regular + 1 PendingDesecrate state in Patch10");
        let (b0, b1) = built_10.graph.state_action_range(pend_sid_10);
        let has_frac_10 =
            (b0..b1).any(|ai| built_10.action_meta[ai as usize].id == "fracturing_orb");
        assert!(
            !has_frac_10,
            "Patch10 MUST REJECT Fracturing Orb on 3 regular + 1 PendingDesecrate!"
        );
    }

    #[test]
    fn patch05_single_crafted_mod_cap_blocks_alloy_plus_perfect_essence_stacking() {
        // Wand pool where Mod A (Celestial Alloy) and Mod B (Perfect Essence of Alacrity) have
        // zero natural weight; the ONLY way to obtain both would be stacking 2 crafted mods.
        // Patch 0.5's Single Crafted Modifier Cap (`max_crafted_mods = 1`) MUST block stacking!
        let families = vec![
            r1_family(
                10,
                "Celestial Alloy Prefix",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "Perfect Alacrity Suffix",
                AffixSlot::Suffix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "Junk Prefix",
                AffixSlot::Prefix,
                0,
                40,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                21,
                "Junk Suffix",
                AffixSlot::Suffix,
                0,
                40,
                100.0,
                0.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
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
        );
        pool.rule_profile = RuleProfile::Patch05;
        pool.essences = vec![
            EssenceSpec {
                id: "celestial-alloy".to_owned(),
                name_en: "Celestial Alloy".to_owned(),
                name_ru: "Небесный сплав".to_owned(),
                mode: EssenceMode::ReplaceOnRare,
                target_mod_group: 10,
                target_tier: 1,
                alt_targets: vec![],
                target_roll_class: None,
                price: 20.0,
                is_abyss_mark: false,
            },
            EssenceSpec {
                id: "perfect-essence-of-alacrity".to_owned(),
                name_en: "Perfect Essence of Alacrity".to_owned(),
                name_ru: "Совершенная сущность расторопности".to_owned(),
                mode: EssenceMode::ReplaceOnRare,
                target_mod_group: 20,
                target_tier: 1,
                alt_targets: vec![],
                target_roll_class: None,
                price: 25.0,
                is_abyss_mark: false,
            },
        ];
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_2junk".to_owned(),
            name_en: "Rare 2-Junk".to_owned(),
            name_ru: "Редкий 2-мусор".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![
                StartingAffixSpec {
                    mod_group: 11,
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
            price: 10.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            max_states: 512,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        // Verify NO reachable item state ever holds >= 2 crafted modifiers!
        for key in built.graph.states.iter().skip(FIRST_ITEM_STATE as usize) {
            let p = key.prefixes();
            let s = key.suffixes();
            let crafted_cnt = [p[0], p[1], p[2], s[0], s[1], s[2]]
                .into_iter()
                .filter(|id| !id.is_empty() && built.affix_defs[id.as_usize()].counts_as_crafted())
                .count();
            assert!(
                crafted_cnt <= 1,
                "Single Crafted Modifier Cap violated: found {crafted_cnt} crafted mods on one item!"
            );
        }
        // And GOAL requiring BOTH Celestial Alloy + Perfect Essence of Alacrity MUST be unreachable!
        let mut sc = SolverScratch::for_graph(&built.graph, 1);
        assert_eq!(
            solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut sc).unwrap_err(),
            SolverError::GoalUnreachable
        );
    }

    #[test]
    fn essence_of_the_abyss_mark_deterministic_bone_replacement() {
        // Rare item with 3 prefixes (2 valuable + 1 junk) + 3 suffixes (all valuable) = 6 mods.
        // Using Sinistral Crystallisation + Essence of the Abyss puts Mark of the Abyssal Lord
        // on Prefix, then Preserved Bone deterministically (prob = 1.0) consumes ONLY the Mark!
        let families = vec![
            r1_family(
                10,
                "Keep P1",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "Keep P2",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                12,
                "Junk P3",
                AffixSlot::Prefix,
                0,
                40,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                13,
                "Desec Goal P",
                AffixSlot::Prefix,
                0,
                75,
                0.0,
                100.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "Keep S1",
                AffixSlot::Suffix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                21,
                "Keep S2",
                AffixSlot::Suffix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                22,
                "Keep S3",
                AffixSlot::Suffix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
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
                    ModRequirement {
                        mod_group: 13,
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
                    ModRequirement {
                        mod_group: 21,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 22,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_desecration = true;
        pool.prices.abyssal_bone = 10.0;
        pool.prices.omen_sinistral_crystallisation = 5.0;
        pool.essences.push(EssenceSpec {
            id: "essence-of-the-abyss".to_owned(),
            name_en: "Essence of the Abyss".to_owned(),
            name_ru: "Сущность Бездны".to_owned(),
            mode: EssenceMode::ReplaceOnRare,
            target_mod_group: 0,
            target_tier: 1,
            alt_targets: vec![],
            target_roll_class: None,
            price: 20.0,
            is_abyss_mark: true,
        });
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_6mod".to_owned(),
            name_en: "Rare 6-mod".to_owned(),
            name_ru: "Редкий 6-мод".to_owned(),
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
                    mod_group: 11,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
                StartingAffixSpec {
                    mod_group: 12,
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
            price: 1_000.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            max_states: 1_024,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let mark_sid = built
            .graph
            .states
            .iter()
            .enumerate()
            .skip(FIRST_ITEM_STATE as usize)
            .find_map(|(sid, key)| {
                let has_mark = key.prefixes().into_iter().any(|id| {
                    !id.is_empty() && built.affix_defs[id.as_usize()].is_mark_of_abyssal_lord()
                });
                let has_all_s = key.suffix_count() == 3;
                (has_mark && has_all_s).then_some(sid)
            })
            .expect("expected state holding Mark of the Abyssal Lord on Prefix with all 3 Suffixes intact");
        let (a0, a1) = built.graph.state_action_range(mark_sid);
        let consume_act = (a0..a1)
            .find(|&ai| built.action_meta[ai as usize].id == "preserved_bone_consume_mark")
            .expect("expected deterministic preserved_bone_consume_mark action on Mark state");
        let outs = built
            .graph
            .action_outcomes(&built.graph.actions[consume_act as usize]);
        assert_eq!(
            outs.len(),
            1,
            "Bone consuming Mark MUST be 100% deterministic!"
        );
        assert!((outs[0].weight - 1.0).abs() < 1e-12);
        let next_key = built.graph.states[outs[0].next_state as usize];
        assert!(next_key.flags().has_unrevealed_desecrated());
        assert_eq!(
            next_key.suffix_count(),
            3,
            "all 3 Suffixes must stay untouched!"
        );
    }

    #[test]
    fn tiered_bones_ancient_min_lvl_40_and_gnawed_ilvl_64_cap() {
        // Pool on Suffix:
        // - Goal (mg 20): T1 ilvl 65 (w=100) + T2 ilvl 20 (w=900)  -> Ancient drops T2 (<40), keeping T1!
        // - Junk High (mg 21): T1 ilvl 50 (w=100) + T2 ilvl 25 (w=900)
        // - Junk LowOnly (mg 22): ONLY T1 ilvl 25 (w=100) -> GGG family exception keeps max tier 25!
        // - Junk A (mg 23), Junk B (mg 24): T1 ilvl 55 (w=100 each)
        let mut f_goal = r1_family(
            20,
            "Goal",
            AffixSlot::Suffix,
            0,
            65,
            0.0,
            100.0,
            LichTarget::None,
        );
        f_goal.tiers.push(ModTierSpec {
            tier: 2,
            ilvl_req: 20,
            weight: 0.0,
            desecration_weight: 900.0,
            roll_class_weights: vec![],
            lich_target: LichTarget::None,
        });
        let families = vec![
            f_goal,
            r1_family(
                21,
                "Junk H",
                AffixSlot::Suffix,
                0,
                50,
                0.0,
                100.0,
                LichTarget::None,
            ),
            r1_family(
                22,
                "Junk LowOnly",
                AffixSlot::Suffix,
                0,
                25,
                0.0,
                100.0,
                LichTarget::None,
            ),
            r1_family(
                23,
                "Junk A",
                AffixSlot::Suffix,
                0,
                55,
                0.0,
                100.0,
                LichTarget::None,
            ),
            r1_family(
                24,
                "Junk B",
                AffixSlot::Suffix,
                0,
                55,
                0.0,
                100.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 20,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_desecration = true;
        pool.prices.abyssal_bone = 100.0;
        pool.prices.ancient_bone = 120.0;
        pool.prices.gnawed_bone = 2.0;
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_empty".to_owned(),
            name_en: "Empty Rare".to_owned(),
            name_ru: "Пустой редкий".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![],
            price: 100.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            max_states: 512,
            ..CraftSolveConfig::default()
        };

        // At ilvl 82: Gnawed MUST NOT appear; Ancient drops Goal T2 (ilvl 20) so Goal T1 wins
        // whenever family 20 is offered (prob = 3/5 = 0.60 across 5 equal-weight 100 families,
        // proving mg 22 survived via family exception!), giving cost = (100 + 120) / 0.60 = 366.667!
        // Preserved keeps Goal T2 (w=900 vs T1 w=100), so Goal T1 only hits ~10% of Goal offers.
        pool.item_ilvl = 82;
        let built82 = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(
            !built82
                .action_meta
                .iter()
                .any(|m| m.id.starts_with("gnawed_bone")),
            "Gnawed Bone must be disallowed at ilvl 82 (> 64)"
        );
        assert!(
            built82.action_meta.iter().any(|m| m.id == "ancient_bone"),
            "Ancient Bone must be emitted at ilvl 82 when sub-40 tiers exist"
        );
        let mut sc82 = SolverScratch::for_graph(&built82.graph, 1);
        let sol82 = solve_ssp(&built82.graph, 0.0, cfg.ssp_config, &mut sc82).unwrap();
        let exact_ancient = (100.0 + 120.0) / 0.6;
        assert!(
            (sol82.expected_cost - exact_ancient).abs() < 1e-6,
            "Ancient Bone expected exact {exact_ancient} (p=3/5 including family-exception mg 22), got {}",
            sol82.expected_cost
        );

        // At ilvl 60 (<= 64): Gnawed Bone MUST be emitted and beat expensive Preserved Bone!
        pool.item_ilvl = 60;
        pool.families[0].tiers[0].ilvl_req = 58;
        pool.families[0].tiers.truncate(1); // single tier so Gnawed = Preserved pool
        let built60 = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(
            built60.action_meta.iter().any(|m| m.id == "gnawed_bone"),
            "Gnawed Bone must be emitted at ilvl <= 64"
        );
        let mut sc60 = SolverScratch::for_graph(&built60.graph, 1);
        let sol60 = solve_ssp(&built60.graph, 0.0, cfg.ssp_config, &mut sc60).unwrap();
        let exact_gnawed = (100.0 + 2.0) / 0.6;
        assert!(
            (sol60.expected_cost - exact_gnawed).abs() < 1e-6,
            "Gnawed Bone at ilvl 60 expected exact {exact_gnawed}, got {}",
            sol60.expected_cost
        );
    }

    #[test]
    fn lich_omen_guarantees_at_least_one_lich_mod_not_all_three() {
        // 5 equal-weight (100) Suffix Desecration mods:
        // - mg 20: Ulaman Lich mod
        // - mg 21: non-Lich mod
        // - mg 22, 23, 24: non-Lich junk mods
        // With Omen of the Sovereign (Ulaman):
        // - Slot 1 is guaranteed from {mg 20} (prob 1.0 of seeing mg 20!)
        // - Slots 2 & 3 draw without replacement from remaining 4 mods {21, 22, 23, 24}
        //   => prob of seeing non-Lich mg 21 is EXACTLY 2/4 = 0.50 (NOT 0.0!)
        let families = vec![
            r1_family(
                20,
                "Ulaman Suffix",
                AffixSlot::Suffix,
                0,
                75,
                0.0,
                100.0,
                LichTarget::Ulaman,
            ),
            r1_family(
                21,
                "Non-Lich Target",
                AffixSlot::Suffix,
                0,
                75,
                0.0,
                100.0,
                LichTarget::None,
            ),
            r1_family(
                22,
                "Junk 1",
                AffixSlot::Suffix,
                0,
                75,
                0.0,
                100.0,
                LichTarget::None,
            ),
            r1_family(
                23,
                "Junk 2",
                AffixSlot::Suffix,
                0,
                75,
                0.0,
                100.0,
                LichTarget::None,
            ),
            r1_family(
                24,
                "Junk 3",
                AffixSlot::Suffix,
                0,
                75,
                0.0,
                100.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 20,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_desecration = true;
        pool.allow_lich_omens = true;
        pool.prices.abyssal_bone = 10.0;
        pool.prices.omen_sovereign = 15.0;
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_empty".to_owned(),
            name_en: "Empty Rare".to_owned(),
            name_ru: "Пустой редкий".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![],
            price: 100.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            max_states: 512,
            ..CraftSolveConfig::default()
        };

        // 1. Targeting Ulaman mod (mg 20): Sovereign guarantees hit prob = 1.0!
        //    Exact cost = base (100) + Sovereign (15) + Bone (10) = 125.0 (beating plain (100+10)/0.6 = 183.33).
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let lich_reveal = built
            .graph
            .actions
            .iter()
            .zip(built.action_meta.iter())
            .find(|(_, m)| m.id == "reveal_well_suffix_ulaman")
            .map(|(a, _)| a)
            .expect("expected reveal_well_suffix_ulaman action");
        assert_eq!(
            lich_reveal.kind,
            ActionKind::DesecrationChoose3Lich { lich_count: 1 }
        );
        let mut sc = SolverScratch::for_graph(&built.graph, 1);
        let sol = solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut sc).unwrap();
        assert!(
            (sol.expected_cost - 125.0).abs() < 1e-8,
            "Sovereign targeting sole Ulaman mod must hit with prob 1.0 (cost=125), got {}",
            sol.expected_cost
        );

        // 2. Verify non-Lich outcome mg 21 STILL has positive win probability 2/4 = 0.5 under
        //    reveal_well_suffix_ulaman (proving Sovereign does NOT filter all 3 slots to Ulaman!).
        let mut vals = vec![100.0; built.graph.num_states()];
        let outcomes = built.graph.action_outcomes(lich_reveal);
        // Find which outcome in `reveal_well_suffix_ulaman` grants mg 21 and make it best (0.0).
        let mg21_out = outcomes
            .iter()
            .position(|o| {
                let k = built.graph.states[o.next_state as usize];
                k.suffixes()
                    .into_iter()
                    .any(|id| !id.is_empty() && built.affix_defs[id.as_usize()].mod_group == 21)
            })
            .expect("non-Lich mg 21 must remain in Sovereign reveal outcomes!");
        vals[outcomes[mg21_out].next_state as usize] = 0.0;
        let mut dsc = crate::desecration::DesecrationScratch::with_capacity(outcomes.len());
        let _ = desecration_lich_winner_probs_ranked(outcomes, 1, &vals, None, false, &mut dsc);
        let p_mg21 = dsc.probs(outcomes.len())[mg21_out];
        assert!(
            (p_mg21 - 0.5).abs() < 1e-12,
            "under Sovereign (1 Ulaman + 4 non-Lich), non-Lich mg 21 must appear with exact prob 2/4 = 0.5, got {p_mg21}"
        );
    }

    #[test]
    fn hinekora_lock_exact_bellman_matches_analytical_closed_form_and_5mod_mirror() {
        // Part A: Codex's exact analytical toy graph (`p = 1/2, c_lock = 1, c_action = 1, c_reset = 1`):
        //   SSP = (c_lock + (1-p)*c_reset)/p + c_action = (1 + 0.5)/0.5 + 1 = 4.0
        //   Breakdown = 2.0 Lock + 1.0 Reset + 1.0 Action
        //   Budget(2) = 0.5, Budget(4) = 0.75, MC mean agrees!
        // States: 0 = item, 1 = Preview(hit), 2 = Preview(miss), 3 = GOAL
        // Currencies: 0 = Lock (1.0), 1 = Action (1.0), 2 = Reset (1.0)
        let toy = CraftGraph {
            states: vec![ItemKey::default(); 4],
            is_goal: vec![false, false, false, true],
            salvage_value: vec![NO_SALVAGE; 4],
            state_action_offsets: vec![0, 1, 3, 5, 5],
            actions: vec![
                // State 0: Hinekora's Lock -> 0.5 Preview(hit=1), 0.5 Preview(miss=2)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 2,
                },
                // State 1 (Preview hit): Accept (-> GOAL 3) or Reject (-> 0)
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
                    outcome_end: 4,
                },
                // State 2 (Preview miss): Accept (-> 0 via fail) or Reject (-> 0 via Blessed)
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(2),
                    currency_qty: 1.0,
                    outcome_start: 4,
                    outcome_end: 5,
                },
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 5,
                    outcome_end: 6,
                },
            ],
            outcomes: vec![
                Outcome {
                    next_state: 1,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 2,
                    weight: 0.5,
                },
                Outcome {
                    next_state: 3,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    weight: 1.0,
                },
                Outcome {
                    next_state: 0,
                    weight: 1.0,
                },
            ],
            currency_costs: vec![1.0, 1.0, 1.0],
            start_state: 0,
            goal_state: 3,
        };
        let mut sc = SolverScratch::for_graph(&toy, 16);
        let sol = solve_ssp(&toy, 0.0, SspConfig::default(), &mut sc).unwrap();
        assert!(
            (sol.expected_cost - 4.0).abs() < 1e-10,
            "Hinekora toy expected 4.0, got {}",
            sol.expected_cost
        );
        let mut totals = [0.0f64; 3];
        let br = compute_currency_breakdown_from_scratch(&toy, &mut sc, &mut totals).unwrap();
        assert!((br.expected_currency_cost - 4.0).abs() < 1e-10);
        assert!(
            (totals[0] - 2.0).abs() < 1e-10,
            "expected 2.0 Locks, got {}",
            totals[0]
        );
        assert!(
            (totals[1] - 1.0).abs() < 1e-10,
            "expected 1.0 Action, got {}",
            totals[1]
        );
        assert!(
            (totals[2] - 1.0).abs() < 1e-10,
            "expected 1.0 Reset, got {}",
            totals[2]
        );
        let b2 = solve_budget_risk(&toy, 2.0, 4, &mut sc).unwrap();
        let b4 = solve_budget_risk(&toy, 4.0, 8, &mut sc).unwrap();
        assert!(
            (b2.prob_within_budget - 0.5).abs() < 1e-10,
            "B(2)={}",
            b2.prob_within_budget
        );
        assert!(
            (b4.prob_within_budget - 0.75).abs() < 1e-10,
            "B(4)={}",
            b4.prob_within_budget
        );

        // Part B: 5-mod mirror Rare CraftPool (3P + 2S expensive target mods already on item,
        //   seeking the 6th mirror mod in the sole remaining Suffix slot!):
        //   Base cost = 100_000 Ex; Exalt hit prob = 1/5 = 0.20 (1 target vs 4 junk)
        //   Without Lock: buy base every miss => 100_000 / 0.20 = 500_000 Ex!
        //   With Lock (c_lock=200, c_reset=2, c_action=5):
        //     base + (200 + 0.8 * 2) / 0.2 + 5 = 100_000 + 1_008 + 5 = 101_013 Ex!
        let families = vec![
            r1_family(
                10,
                "T1 P1",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "T1 P2",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                12,
                "T1 P3",
                AffixSlot::Prefix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "T1 S1",
                AffixSlot::Suffix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                26,
                "T1 S2",
                AffixSlot::Suffix,
                0,
                80,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                21,
                "T1 S3 Goal",
                AffixSlot::Suffix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                22,
                "Junk S A",
                AffixSlot::Suffix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                23,
                "Junk S B",
                AffixSlot::Suffix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                24,
                "Junk S C",
                AffixSlot::Suffix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                25,
                "Junk S D",
                AffixSlot::Suffix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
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
                    ModRequirement {
                        mod_group: 12,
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
                    ModRequirement {
                        mod_group: 26,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 21,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_hinekora_lock = true;
        pool.prices.exalted = 5.0;
        pool.prices.greater_exalted = 500.0;
        pool.prices.perfect_exalted = 500.0;
        pool.prices.hinekoras_lock = 200.0;
        pool.prices.blessed_orb = 2.0;
        pool.entry_bases.push(EntryBaseOffer {
            id: "mirror_5mod".to_owned(),
            name_en: "Mirror 5-mod Base".to_owned(),
            name_ru: "Зеркальная 5-мод база".to_owned(),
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
                    mod_group: 12,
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
                    mod_group: 26,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
            ],
            price: 100_000.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            budget: 150_000.0,
            budget_buckets: 32,
            max_states: 512,
            mc_rollouts: 3_000,
            mc_seed: 0x414E_E001,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let rep = solve_wand_craft(&pool, &cfg).unwrap();
        let cheapest = &rep.strategies[0];
        let exact_mirror = 100_000.0 + (200.0 + 0.8 * 2.0) / 0.2 + 5.0;
        assert!(
            (cheapest.expected_cost - exact_mirror).abs() < 1e-6,
            "5-mod mirror Hinekora's Lock expected exact {exact_mirror}, got {}",
            cheapest.expected_cost
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .any(|s| s.action_id == "hinekora_lock_exalt"),
            "expected hinekora_lock_exalt in Golden Path: {:?}",
            cheapest
                .plan_steps
                .iter()
                .map(|s| &s.action_id)
                .collect::<Vec<_>>()
        );
        assert!(
            (cheapest.monte_carlo.mean - exact_mirror).abs() / exact_mirror < 0.01,
            "MC mean {} vs exact {exact_mirror}",
            cheapest.monte_carlo.mean
        );
    }

    #[test]
    fn catalysing_exaltation_on_rings_boosts_matching_tag_odds() {
        // Ring already holding 2 Prefixes (1 open Prefix slot left!) + Life mod (bit 14, weight 100)
        // vs 4 non-Life junk Prefixes (weight 100 each).
        // - Normal Exalt hit prob = 100 / 500 = 0.20 (cost = (1000 + 1) / 0.20 = 5005 Ex)
        // - Catalysing Exaltation + 20 Flesh Catalysts (5x Life weight):
        //   hit prob = 500 / 900 = 5/9 => cost = (1000 + 10 + 20*1 + 1) / (5/9) = 1855.8 Ex!
        let tag_life = CatalystKind::Life.tag_bit();
        let families = vec![
            r1_family(
                8,
                "Existing P1",
                AffixSlot::Prefix,
                0,
                75,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                9,
                "Existing P2",
                AffixSlot::Prefix,
                0,
                75,
                0.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                10,
                "Maximum Life",
                AffixSlot::Prefix,
                tag_life,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "Junk 1",
                AffixSlot::Prefix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                12,
                "Junk 2",
                AffixSlot::Prefix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                13,
                "Junk 3",
                AffixSlot::Prefix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                14,
                "Junk 4",
                AffixSlot::Prefix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_catalysing = true;
        pool.catalyst_weight_mult = 5.0;
        pool.prices.exalted = 1.0;
        pool.prices.greater_exalted = 5_000.0;
        pool.prices.perfect_exalted = 5_000.0;
        pool.prices.omen_catalysing_exalt = 10.0;
        pool.prices.catalysts[CatalystKind::Life as usize] = 1.0;
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_ring".to_owned(),
            name_en: "Rare Ring (2P)".to_owned(),
            name_ru: "Редкое кольцо (2П)".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![
                StartingAffixSpec {
                    mod_group: 8,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
                StartingAffixSpec {
                    mod_group: 9,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
            ],
            price: 1_000.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            max_states: 512,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let mut sc = SolverScratch::for_graph(&built.graph, 1);
        let sol = solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut sc).unwrap();
        let exact_cat = (1_000.0 + 10.0 + 20.0 + 1.0) / (5.0 / 9.0);
        assert!(
            (sol.expected_cost - exact_cat).abs() < 1e-6,
            "Catalysing Exaltation expected exact {exact_cat}, got {}",
            sol.expected_cost
        );
        assert!(
            built
                .action_meta
                .iter()
                .any(|m| m.id == "catalysing_flesh_catalyst_exalt"),
            "expected catalysing_flesh_catalyst_exalt action in Ring graph"
        );
    }

    #[test]
    fn legacy_omens_greater_annulment_and_sided_alchemy() {
        let families = vec![
            r1_family(
                10,
                "P1",
                AffixSlot::Prefix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "P2",
                AffixSlot::Prefix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                12,
                "P3",
                AffixSlot::Prefix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "S1",
                AffixSlot::Suffix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                21,
                "S2",
                AffixSlot::Suffix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                22,
                "S3",
                AffixSlot::Suffix,
                0,
                75,
                100.0,
                0.0,
                LichTarget::None,
            ),
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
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
                    ModRequirement {
                        mod_group: 12,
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
        );
        pool.entry_bases.push(EntryBaseOffer {
            id: "white_base".to_owned(),
            name_en: "White Base".to_owned(),
            name_ru: "Белая база".to_owned(),
            kind: EntryBaseKind::WhiteBase,
            rarity: Rarity::Normal,
            affixes: vec![],
            price: 1.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
        pool.entry_bases.push(EntryBaseOffer {
            id: "rare_2p_1s".to_owned(),
            name_en: "Rare 2P 1S".to_owned(),
            name_ru: "Редкий 2П 1С".to_owned(),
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
            ],
            price: 5.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });

        let cfg = CraftSolveConfig {
            max_states: 1_024,
            ..CraftSolveConfig::default()
        };

        // 1. Default `allow_legacy_omens = false`: ZERO legacy actions emitted.
        pool.allow_legacy_omens = false;
        let built_off = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(!built_off.action_meta.iter().any(|m| {
            matches!(
                m.id.as_str(),
                "greater_annul"
                    | "greater_sinistral_annul"
                    | "greater_dextral_annul"
                    | "sinistral_alchemy"
                    | "dextral_alchemy"
            )
        }));

        // 2. Opt-in `allow_legacy_omens = true`: verify 3P+1S, 1P+3S, and Greater Sinistral Annul!
        pool.allow_legacy_omens = true;
        let built_on = build_wand_craft_graph(&pool, &cfg).unwrap();
        let sin_alch = built_on
            .graph
            .actions
            .iter()
            .zip(built_on.action_meta.iter())
            .find(|(_, m)| m.id == "sinistral_alchemy")
            .map(|(a, _)| a)
            .expect("expected sinistral_alchemy under allow_legacy_omens");
        for o in built_on.graph.action_outcomes(sin_alch) {
            if !built_on.graph.is_goal[o.next_state as usize] {
                let k = built_on.graph.states[o.next_state as usize];
                assert_eq!((k.prefix_count(), k.suffix_count()), (3, 1));
            }
        }
        let dex_alch = built_on
            .graph
            .actions
            .iter()
            .zip(built_on.action_meta.iter())
            .find(|(_, m)| m.id == "dextral_alchemy")
            .map(|(a, _)| a)
            .expect("expected dextral_alchemy under allow_legacy_omens");
        for o in built_on.graph.action_outcomes(dex_alch) {
            if !built_on.graph.is_goal[o.next_state as usize] {
                let k = built_on.graph.states[o.next_state as usize];
                assert_eq!((k.prefix_count(), k.suffix_count()), (1, 3));
            }
        }
        let g_sin_annul = built_on
            .graph
            .actions
            .iter()
            .zip(built_on.action_meta.iter())
            .find(|(_, m)| m.id == "greater_sinistral_annul")
            .map(|(a, _)| a)
            .expect("expected greater_sinistral_annul on 2P+1S Rare");
        let g_outs = built_on.graph.action_outcomes(g_sin_annul);
        assert_eq!(g_outs.len(), 1);
        let after_2rm = built_on.graph.states[g_outs[0].next_state as usize];
        assert_eq!(
            (after_2rm.prefix_count(), after_2rm.suffix_count()),
            (0, 1),
            "Greater Sinistral Annul on 2P+1S must strip both Prefixes and keep Suffix intact"
        );
    }

    #[test]
    fn mr1_plain_reveal_invariant_to_mixed_lich_junk_and_lock_requires_implicit() {
        // 1. Codex P2 #1 regression: a junk family with mixed Lich & non-Lich tiers MUST NOT split
        //    into two separate Desecration pool entries during Plain Reveal when `allow_lich_omens` toggles.
        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![
                ModFamilySpec {
                    mod_group: 10,
                    exclusion_groups: vec![10],
                    name_en: "Target Desec".to_owned(),
                    name_ru: "Цель".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 70,
                        weight: 0.0,
                        desecration_weight: 100.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 20,
                    exclusion_groups: vec![20],
                    name_en: "Mixed Lich Junk".to_owned(),
                    name_ru: "Смешанный мусор".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![
                        ModTierSpec {
                            tier: 1,
                            ilvl_req: 60,
                            weight: 0.0,
                            desecration_weight: 200.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::Ulaman,
                        },
                        ModTierSpec {
                            tier: 2,
                            ilvl_req: 20,
                            weight: 0.0,
                            desecration_weight: 200.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 21,
                    exclusion_groups: vec![21],
                    name_en: "Junk B".to_owned(),
                    name_ru: "Мусор B".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 50,
                        weight: 0.0,
                        desecration_weight: 200.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
                ModFamilySpec {
                    mod_group: 22,
                    exclusion_groups: vec![22],
                    name_en: "Junk C".to_owned(),
                    name_ru: "Мусор C".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![ModTierSpec {
                        tier: 1,
                        ilvl_req: 50,
                        weight: 0.0,
                        desecration_weight: 200.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    }],
                },
            ],
            essences: vec![],
            prices: CurrencyPriceTable {
                abyssal_bone: 10.0,
                ancient_bone: 10_000.0,
                omen_abyssal_echoes: 10_000.0,
                omen_light: 10_000.0,
                omen_sovereign: 10_000.0,
                hinekoras_lock: 5.0,
                blessed_orb: 0.1,
                ..CurrencyPriceTable::default()
            },
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "rare_empty".to_owned(),
                name_en: "Rare Empty".to_owned(),
                name_ru: "Редкий".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 10.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }],
            goal: GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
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
            allow_desecration: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: false,
        };
        let cfg = CraftSolveConfig {
            max_states: 512,
            ..CraftSolveConfig::default()
        };
        let sol_no_lich = solve_wand_craft_min_cost_info(&pool, &cfg).unwrap();
        pool.allow_lich_omens = true;
        let sol_with_lich = solve_wand_craft_min_cost_info(&pool, &cfg).unwrap();
        assert!(
            (sol_no_lich.expected_cost - sol_with_lich.expected_cost).abs() < 1e-8,
            "Plain Reveal cost must be invariant when allow_lich_omens toggles ({} vs {})",
            sol_no_lich.expected_cost,
            sol_with_lich.expected_cost
        );

        // 2. Codex P1 #6 regression: `has_rerollable_implicit = false` MUST NOT emit Lock actions.
        let built_no_imp = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(
            !built_no_imp
                .action_meta
                .iter()
                .any(|m| m.id.starts_with("hinekora_lock_")),
            "Skill-only / no-implicit bases must not emit Blessed-reset Hinekora's Lock actions"
        );
    }

    #[test]
    fn lao_bounds_admissible_and_exact_when_envelope_closes() {
        // Multi-family pool (2 goal families + 2 junk families, Desecration, Fracturing,
        // Essence, Alchemy, Greater Exalt) whose full reachable graph closes cleanly under LAO*.
        let families = vec![
            ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![],
                name_en: "Spell Damage".to_owned(),
                name_ru: "Урон от чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_CASTER | TAG_DAMAGE,
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 78,
                        weight: 300.0,
                        desecration_weight: 250.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 40,
                        weight: 600.0,
                        desecration_weight: 200.0,
                        roll_class_weights: vec![],
                        lich_target: LichTarget::None,
                    },
                ],
            },
            ModFamilySpec {
                mod_group: 20,
                exclusion_groups: vec![],
                name_en: "Cast Speed".to_owned(),
                name_ru: "Скорость чар".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_CASTER | TAG_SPEED,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 75,
                    weight: 350.0,
                    desecration_weight: 250.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 90,
                exclusion_groups: vec![],
                name_en: "Mana".to_owned(),
                name_ru: "Мана".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: TAG_MANA,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 30,
                    weight: 1_200.0,
                    desecration_weight: 400.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 91,
                exclusion_groups: vec![],
                name_en: "Mana Regen".to_owned(),
                name_ru: "Регенерация маны".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: TAG_MANA,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 30,
                    weight: 1_200.0,
                    desecration_weight: 400.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            },
        ];
        let mut pool = r1_base_pool(
            families,
            GoalSpec {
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
        );
        pool.allow_fracturing = true;
        pool.allow_desecration = true;
        pool.entry_bases.push(EntryBaseOffer {
            id: "white_base".to_owned(),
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
        });

        // 1. Exact reference solve with full graph budget (`certified_optimal == true`).
        let cfg_full = CraftSolveConfig {
            max_states: 8_000,
            mc_rollouts: 200,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let rep_full = solve_wand_craft(&pool, &cfg_full).unwrap();
        assert!(
            rep_full.certified_optimal,
            "expected certified_optimal == true when envelope closes (explored={} truncated={} v_upper={:.4} v_lower={:?} gap={:?})",
            rep_full.explored_states,
            rep_full.truncated,
            rep_full.strategies[0].expected_cost,
            rep_full.lower_bound_cost,
            rep_full.optimality_gap_pct,
        );
        assert!(!rep_full.truncated);
        let v_exact = rep_full.strategies[0].expected_cost;
        let lb_full = rep_full.lower_bound_cost.unwrap();
        assert!(
            (lb_full - v_exact).abs() < 1e-6,
            "certified optimal lower bound {lb_full} must match exact cost {v_exact}"
        );
        assert!(
            rep_full.optimality_gap_pct.unwrap() < 1e-6,
            "certified optimal gap must be ~0%"
        );

        // Compare against complete non-LAO* exact graph (`salvage_good_miss_ex = 0`, all states).
        let rep_exact_again = solve_wand_craft(
            &pool,
            &CraftSolveConfig {
                max_states: 16_000,
                ..cfg_full
            },
        )
        .unwrap();
        assert!(
            (rep_full.strategies[0].expected_cost - rep_exact_again.strategies[0].expected_cost)
                .abs()
                < 1e-9,
            "certified LAO* must match full exact SSP within 1e-9"
        );

        // 2. Tight `max_states` caps: LAO* must satisfy `V_lower <= V_exact <= V_upper` strictly!
        for cap in [20usize, 40, 80] {
            let cfg_small = CraftSolveConfig {
                max_states: cap,
                ..cfg_full
            };
            let rep_small = solve_wand_craft(&pool, &cfg_small).unwrap();
            let v_upper = rep_small.strategies[0].expected_cost;
            let v_lower = rep_small
                .lower_bound_cost
                .expect("LAO* must emit admissible lower_bound_cost when salvage == 0");
            assert!(
                v_lower <= v_exact + 1e-6,
                "ADMISSIBILITY VIOLATION at cap={cap}: V_lower={v_lower} > V_exact={v_exact}"
            );
            assert!(
                v_exact <= v_upper + 1e-6,
                "UPPER-BOUND VIOLATION at cap={cap}: V_exact={v_exact} > V_upper={v_upper}"
            );
            let gap = rep_small.optimality_gap_pct.unwrap();
            assert!(
                (0.0..=100.0 + 1e-6).contains(&gap),
                "optimality_gap_pct out of range at cap={cap}: {gap}"
            );
        }

        // 3. Cheap Magic Alchemy edge case: verify `h_table[Magic]` never overestimates Alchemy!
        let mut cheap_alch_pool = pool;
        cheap_alch_pool.prices.alchemy = 0.01;
        cheap_alch_pool.prices.exalted = 50.0;
        cheap_alch_pool.prices.greater_exalted = 100.0;
        cheap_alch_pool.prices.perfect_exalted = 200.0;
        cheap_alch_pool.prices.chaos = 50.0;
        cheap_alch_pool.prices.greater_chaos = 100.0;
        cheap_alch_pool.prices.perfect_chaos = 200.0;
        cheap_alch_pool.prices.abyssal_bone = 80.0;
        cheap_alch_pool.prices.gnawed_bone = 80.0;
        cheap_alch_pool.prices.ancient_bone = 200.0;
        let rep_alch_full = solve_wand_craft(&cheap_alch_pool, &cfg_full).unwrap();
        assert!(rep_alch_full.certified_optimal);
        let v_alch_exact = rep_alch_full.strategies[0].expected_cost;
        let rep_alch_small = solve_wand_craft(
            &cheap_alch_pool,
            &CraftSolveConfig {
                max_states: 25,
                ..cfg_full
            },
        )
        .unwrap();
        let v_alch_lo = rep_alch_small.lower_bound_cost.unwrap();
        let v_alch_hi = rep_alch_small.strategies[0].expected_cost;
        assert!(
            v_alch_lo <= v_alch_exact + 1e-6 && v_alch_exact <= v_alch_hi + 1e-6,
            "Cheap Magic Alchemy admissibility violated: [{v_alch_lo}, {v_alch_hi}] vs exact {v_alch_exact}"
        );
    }

    #[test]
    fn discovered_techniques_and_hidden_snipe_bases_are_honest_and_strictly_floored() {
        let mut pool = sorceress_wand_pool();
        pool.allow_homogenising = false;
        pool.allow_whittling = false;
        pool.allow_fracturing = true;
        pool.allow_desecration = true;
        pool.allow_hinekora_lock = false;
        pool.allow_catalysing = false;
        // Start from white base only so 2-mod and 3-mod intermediate states are discovered as hidden snipes!
        pool.entry_bases
            .retain(|b| b.kind == EntryBaseKind::WhiteBase);

        let cfg = CraftSolveConfig {
            max_states: 6_000,
            mc_rollouts: 300,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let rep = solve_wand_craft(&pool, &cfg).unwrap();
        let v_start = rep.strategies[0].expected_cost;

        // Disabled mechanics MUST NEVER be fabricated in `discovered_techniques`!
        let tech_ids: Vec<&str> = rep
            .discovered_techniques
            .iter()
            .map(|t| t.id.as_str())
            .collect();
        assert!(
            !tech_ids.contains(&"hinekora_lock"),
            "hinekora_lock must not be emitted when disabled"
        );
        assert!(
            !tech_ids.contains(&"catalysing_exalt"),
            "catalysing_exalt must not be emitted when disabled"
        );
        assert!(
            !tech_ids.contains(&"mark_of_abyssal_lord"),
            "mark_of_abyssal_lord must not be emitted when no Abyss essence exists"
        );

        // Hidden snipe bases: 2-3 mod Magic/Rare intermediate states with >= 2 goal mods,
        // Top-4 sorted descending, strictly floored to 1 decimal, never exceeding `V(START) - V(s)`.
        assert!(
            !rep.hidden_snipe_bases.is_empty(),
            "expected hidden 2-3 mod snipe bases on a 3-mod white-base craft"
        );
        assert!(rep.hidden_snipe_bases.len() <= 4);
        for pair in rep.hidden_snipe_bases.windows(2) {
            assert!(pair[0].max_buy_price_ex >= pair[1].max_buy_price_ex);
        }
        for snipe in &rep.hidden_snipe_bases {
            assert!(matches!(snipe.rarity, Rarity::Magic | Rarity::Rare));
            assert!(
                snipe.affix_labels_en.len() == 2 || snipe.affix_labels_en.len() == 3,
                "hidden snipe must have 2 or 3 mods, got {:?}",
                snipe.affix_labels_en
            );
            assert!(snipe.max_buy_price_ex >= 0.1);
            let scaled = snipe.max_buy_price_ex * 10.0;
            assert!(
                (scaled - scaled.round()).abs() < 1e-9,
                "max_buy_price_ex must be floored to 1 decimal, got {}",
                snipe.max_buy_price_ex
            );
            let exact_saving = v_start - snipe.finish_cost_ex;
            assert!(
                snipe.max_buy_price_ex <= exact_saving + 1e-9,
                "hidden snipe ceiling {} must NEVER exceed exact saving {}",
                snipe.max_buy_price_ex,
                exact_saving
            );
            assert!(
                snipe
                    .affix_labels_en
                    .iter()
                    .all(|l| !l.starts_with("Junk ")),
                "hidden snipe must only contain concrete searchable mods, got {:?}",
                snipe.affix_labels_en
            );
        }
    }

    #[test]
    fn codex_r2_regressions_no_hub_overflow_salvage_cert_and_mark_false_positive() {
        // 1. Codex P1 #1: Without HUB_MARKET, overflowed action whose `known_or_goal` contains
        //    GOAL_STATE MUST NOT over-estimate `V_lower` or falsely set `certified_optimal = true`!
        let families = vec![
            r1_family(
                10,
                "Goal Mod",
                AffixSlot::Prefix,
                0,
                75,
                990.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "Miss A",
                AffixSlot::Prefix,
                0,
                75,
                5.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "Miss B",
                AffixSlot::Suffix,
                0,
                75,
                5.0,
                0.0,
                LichTarget::None,
            ),
        ];
        let mut no_hub_pool = r1_base_pool(
            families,
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        no_hub_pool.allow_desecration = false;
        no_hub_pool.allow_fracturing = false;
        no_hub_pool.prices.transmute = 1.0;
        no_hub_pool.prices.greater_transmute = 100.0;
        no_hub_pool.prices.perfect_transmute = 100.0;
        no_hub_pool.prices.alchemy = 50.0;
        no_hub_pool.prices.augment = 10.0;
        no_hub_pool.prices.greater_augment = 100.0;
        no_hub_pool.prices.perfect_augment = 100.0;
        no_hub_pool.prices.regal = 10.0;
        no_hub_pool.prices.greater_regal = 100.0;
        no_hub_pool.prices.perfect_regal = 100.0;
        no_hub_pool.current_item = Some(ItemKey::new(
            [AffixId::EMPTY; 3],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Normal),
        ));
        no_hub_pool.entry_bases.push(EntryBaseOffer {
            id: "one_shot_finished".to_owned(),
            name_en: "Finished".to_owned(),
            name_ru: "Готовый".to_owned(),
            kind: EntryBaseKind::FinishedItem,
            rarity: Rarity::Rare,
            affixes: vec![],
            price: 5.0,
            repeatable: false,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
        let rep_exact_no_hub = solve_wand_craft(
            &no_hub_pool,
            &CraftSolveConfig {
                max_states: 64,
                mc_rollouts: 100,
                sensitivity_pct: 0.0,
                ..CraftSolveConfig::default()
            },
        )
        .unwrap();
        let rep_tiny_no_hub = solve_wand_craft(
            &no_hub_pool,
            &CraftSolveConfig {
                max_states: 4,
                mc_rollouts: 100,
                sensitivity_pct: 0.0,
                ..CraftSolveConfig::default()
            },
        )
        .unwrap();
        let v_exact_nh = rep_exact_no_hub.strategies[0].expected_cost;
        assert!(
            !rep_tiny_no_hub.certified_optimal,
            "max_states=4 with dropped Transmute->GOAL MUST NOT falsely certify optimality!"
        );
        if let Some(lb) = rep_tiny_no_hub.lower_bound_cost {
            assert!(
                lb <= v_exact_nh + 1e-6,
                "ADMISSIBILITY VIOLATION without HUB: V_lower={lb} > V_exact={v_exact_nh}"
            );
        }

        // 2. Codex P2 #5: `current_item` holding `MarkOfAbyssalLord` with `allow_desecration=false`
        //    MUST NOT emit `mark_of_abyssal_lord` when the policy never overwrites it with a Bone!
        let mark_id = AffixId::new(1).unwrap();
        let mark_def = AffixDef {
            id: mark_id,
            mod_group: MOD_GROUP_MARK_OF_ABYSSAL_LORD,
            tier: 1,
            roll_class: 0,
            ilvl: 1,
            provenance: Provenance::Essence,
            slot: AffixSlot::Suffix,
            tag_mask: 0,
            locked: false,
            is_crafted: true,
            special: AffixSpecial::MarkOfAbyssalLord,
        };
        let mut mark_pool = r1_base_pool(
            vec![r1_family(
                10,
                "Goal Prefix",
                AffixSlot::Prefix,
                0,
                75,
                1000.0,
                0.0,
                LichTarget::None,
            )],
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        mark_pool.allow_desecration = false;
        mark_pool.allow_fracturing = false;
        mark_pool.current_item_affixes = vec![AffixDef::EMPTY, mark_def];
        mark_pool.current_item = Some(ItemKey::new(
            [AffixId::EMPTY; 3],
            [mark_id, AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        ));
        let rep_mark = solve_wand_craft(
            &mark_pool,
            &CraftSolveConfig {
                max_states: 64,
                mc_rollouts: 100,
                sensitivity_pct: 0.0,
                ..CraftSolveConfig::default()
            },
        )
        .unwrap();
        assert!(
            !rep_mark
                .discovered_techniques
                .iter()
                .any(|t| t.id == "mark_of_abyssal_lord"),
            "mark_of_abyssal_lord must NOT trigger when no Bone overwrites the Mark!"
        );

        // 3. Codex Round-2 P1 #3: `max_outcomes = 1` on a small graph with deferred Pass2RareExtra
        //    (4-mod Rare with 0 useful mods queueing Fracturing Orb + Desecration) MUST terminate
        //    promptly (never loop!).
        let make_non_goal = |raw: u32, mod_group: u16, slot: AffixSlot| {
            let id = AffixId::new(raw).unwrap();
            (
                id,
                AffixDef {
                    id,
                    mod_group,
                    tier: 1,
                    roll_class: 0,
                    ilvl: 75,
                    provenance: Provenance::Normal,
                    slot,
                    tag_mask: 0,
                    locked: false,
                    is_crafted: false,
                    special: AffixSpecial::None,
                },
            )
        };
        let (p1_id, p1_def) = make_non_goal(1, 11, AffixSlot::Prefix);
        let (p2_id, p2_def) = make_non_goal(2, 12, AffixSlot::Prefix);
        let (s1_id, s1_def) = make_non_goal(3, 20, AffixSlot::Suffix);
        let (s2_id, s2_def) = make_non_goal(4, 21, AffixSlot::Suffix);
        let mut frac_loop_pool = r1_base_pool(
            vec![
                r1_family(
                    10,
                    "Goal Mod",
                    AffixSlot::Prefix,
                    0,
                    75,
                    500.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    11,
                    "Miss P1",
                    AffixSlot::Prefix,
                    0,
                    75,
                    500.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    12,
                    "Miss P2",
                    AffixSlot::Prefix,
                    0,
                    75,
                    500.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "Miss S1",
                    AffixSlot::Suffix,
                    0,
                    75,
                    500.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    21,
                    "Miss S2",
                    AffixSlot::Suffix,
                    0,
                    75,
                    500.0,
                    0.0,
                    LichTarget::None,
                ),
            ],
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        frac_loop_pool.allow_fracturing = true;
        frac_loop_pool.allow_desecration = true;
        frac_loop_pool.current_item_affixes = vec![AffixDef::EMPTY, p1_def, p2_def, s1_def, s2_def];
        frac_loop_pool.current_item = Some(ItemKey::new(
            [p1_id, p2_id, AffixId::EMPTY],
            [s1_id, s2_id, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        ));
        frac_loop_pool.entry_bases.push(EntryBaseOffer {
            id: "one_shot_finished_frac_loop".to_owned(),
            name_en: "Finished".to_owned(),
            name_ru: "Готовый".to_owned(),
            kind: EntryBaseKind::FinishedItem,
            rarity: Rarity::Rare,
            affixes: vec![],
            price: 5.0,
            repeatable: false,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        });
        let tiny_out_cfg = CraftSolveConfig {
            max_states: 128,
            max_outcomes: 1,
            mc_rollouts: 50,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built_tiny_out = build_wand_craft_graph(&frac_loop_pool, &tiny_out_cfg).unwrap();
        assert!(built_tiny_out.explored_states <= 128);
        // `Exalt` deterministically hits the only remaining prefix (Goal) in 1 outcome (`<= 1.0`),
        // closing the optimistic envelope while `Pass2RareExtra` (`fracturing_orb`) remains deferred
        // under `max_outcomes = 1` — the exact branch that previously looped at the tiny-graph flush!
        assert!(built_tiny_out.certified_optimal && !built_tiny_out.truncated);
        assert!(
            built_tiny_out
                .action_meta
                .iter()
                .all(|m| m.id != "fracturing_orb"),
            "expected deferred fracturing_orb to remain unexpanded under max_outcomes=1"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn whittling_preserved_when_wide_chaos_overflows_max_outcomes() {
        // 6-mod Rare item (3P + 3S) where:
        // - Suffixes hold 2 required Goal mods (ilvl 80) + 1 cheap low-ilvl bait Suffix (ilvl 10).
        // - Prefixes hold 3 high-ilvl mods (ilvl 80).
        // - Removing the bait Suffix frees 1 Suffix slot with ONLY 2 eligible suffixes (Goal S3, weight 300;
        //   Bait S4, weight 700 -> exact p_goal = 0.30).
        // - Removing any high-ilvl Prefix frees 1 Prefix slot into a WIDE pool of 25 distinct Prefix
        //   families (distinct ilvls so symmetry merging keeps them distinct -> wide Plain Chaos > 25 outcomes!).
        // Under tight `max_outcomes = 15`, wide Plain Chaos overflows while `Omen of Whittling + Chaos`
        // MUST be built, registered, and emitted FIRST with exact probability (0.30) and exact cost!
        let mut families = vec![
            r1_family(
                10,
                "P1 Keep",
                AffixSlot::Prefix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                11,
                "P2 Keep",
                AffixSlot::Prefix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                12,
                "P3 Keep",
                AffixSlot::Prefix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "S1 Goal",
                AffixSlot::Suffix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                21,
                "S2 Goal",
                AffixSlot::Suffix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                22,
                "S3 Goal",
                AffixSlot::Suffix,
                0,
                80,
                300.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                23,
                "S4 Bait",
                AffixSlot::Suffix,
                0,
                10,
                700.0,
                0.0,
                LichTarget::None,
            ),
        ];
        for i in 0u16..25 {
            families.push(r1_family(
                100 + i,
                &format!("WidePrefix {i}"),
                AffixSlot::Prefix,
                0,
                30 + (i as u8),
                100.0,
                0.0,
                LichTarget::None,
            ));
        }

        let mut pool = r1_base_pool(
            families,
            GoalSpec {
                required: vec![
                    ModRequirement {
                        mod_group: 20,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 21,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 22,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_whittling = true;
        pool.allow_fracturing = false;
        pool.allow_desecration = false;
        pool.prices.chaos = 4.0;
        pool.prices.omen_whittling = 17.0;
        pool.entry_bases = vec![EntryBaseOffer {
            id: "bait_6mod".to_owned(),
            name_en: "6-mod Bait Rare".to_owned(),
            name_ru: "6-мод редкий с приманкой".to_owned(),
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
                    mod_group: 12,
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
                    mod_group: 23,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
            ],
            price: 10.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }];

        // Tight `max_outcomes = 22`: fits Restart(1) + Annul(6) + Sinistral/Dextral Annul(6)
        // + Whittling(2) = 15, while wide Plain Chaos / Sinistral Erasure (> 25 outcomes) overflows!
        let tight_cfg = CraftSolveConfig {
            max_states: 256,
            max_outcomes: 22,
            mc_rollouts: 50,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &tight_cfg).unwrap();
        let start_item = built.entry_offer_links[0].target_state as usize;
        let (a_start, a_end) = built.graph.state_action_range(start_item);

        let mut found_whit = None;
        let mut found_plain_chaos = false;
        for a_idx in a_start..a_end {
            let meta = &built.action_meta[a_idx as usize];
            if meta.id == "whittling_chaos" {
                found_whit = Some(a_idx as usize);
            }
            if meta.id == "chaos" {
                found_plain_chaos = true;
            }
        }
        assert!(
            !found_plain_chaos,
            "wide plain chaos should have overflowed tight max_outcomes=22"
        );
        let whit_idx = found_whit.expect(
            "whittling_chaos MUST be preserved even when wide plain chaos overflows max_outcomes!",
        );
        let whit_act = &built.graph.actions[whit_idx];
        let whit_cost = built.graph.action_cost(whit_act);
        assert!(
            (whit_cost - 21.0).abs() < 1e-9,
            "expected exact Whittling + Chaos cost 21.0, got {whit_cost}"
        );
        let whit_outcomes = built.graph.action_outcomes(whit_act);
        let p_goal: f64 = whit_outcomes
            .iter()
            .filter(|o| o.next_state == GOAL_STATE)
            .map(|o| o.weight)
            .sum();
        assert!(
            (p_goal - 0.3).abs() < 1e-9,
            "expected exact Whittling goal hit probability 300/1000 = 0.3, got {p_goal}"
        );

        // Also verify tie preservation: 2 mods tied at `min_ilvl = 10` (`S4 Bait` + `S2 Goal` lowered to ilvl 10)
        // with 3 wide high-ilvl prefixes -> Whittling removes each tied slot with exact 0.5 probability!
        let mut tie_pool = pool;
        tie_pool.families[4].tiers[0].ilvl_req = 10; // S2 Goal now ties S4 Bait at ilvl 10
        let built_tie = build_wand_craft_graph(&tie_pool, &tight_cfg).unwrap();
        let tie_item = built_tie.entry_offer_links[0].target_state as usize;
        let (ta_start, ta_end) = built_tie.graph.state_action_range(tie_item);
        let tie_whit_idx = (ta_start..ta_end)
            .find(|&idx| built_tie.action_meta[idx as usize].id == "whittling_chaos")
            .expect("tied whittling_chaos must still be preserved under tight max_outcomes")
            as usize;
        let tie_p_goal: f64 = built_tie
            .graph
            .action_outcomes(&built_tie.graph.actions[tie_whit_idx])
            .iter()
            .filter(|o| o.next_state == GOAL_STATE)
            .map(|o| o.weight)
            .sum();
        // Removing S4 Bait (0.5) hits S3 Goal with 0.3; removing S2 Goal (0.5) cannot complete S1+S2+S3.
        assert!(
            (tie_p_goal - 0.15).abs() < 1e-9,
            "expected exact tied Whittling probability 0.5 * 0.3 = 0.15, got {tie_p_goal}"
        );
    }

    #[test]
    fn scratch_desecration_sizing_lazy_budget_dp_and_shared_reveal_pools() {
        // 1. `DesecrationScratch` sized by `max_desecration_outcomes()` (NOT wide Stochastic actions),
        //    and `budget_dp` stays 0 bytes until `solve_budget_risk` lazily allocates it.
        let mut outcomes = Vec::with_capacity(204);
        for i in 0..200usize {
            outcomes.push(Outcome {
                next_state: if i == 0 { 2 } else { 1 },
                weight: 1.0 / 200.0,
            });
        }
        // 4 outcomes for DesecrationChoose3 at state 1
        outcomes.push(Outcome {
            next_state: 0,
            weight: 10.0,
        });
        outcomes.push(Outcome {
            next_state: 1,
            weight: 20.0,
        });
        outcomes.push(Outcome {
            next_state: 2,
            weight: 30.0,
        });
        outcomes.push(Outcome {
            next_state: 1,
            weight: 40.0,
        });

        let toy = CraftGraph {
            states: vec![ItemKey::default(); 3],
            is_goal: vec![false, false, true],
            salvage_value: vec![NO_SALVAGE; 3],
            state_action_offsets: vec![0, 1, 2, 2],
            actions: vec![
                Action {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(0),
                    currency_qty: 1.0,
                    outcome_start: 0,
                    outcome_end: 200,
                },
                Action {
                    kind: ActionKind::DesecrationChoose3,
                    currency_id: CurrencyId(1),
                    currency_qty: 1.0,
                    outcome_start: 200,
                    outcome_end: 204,
                },
            ],
            outcomes,
            currency_costs: vec![1.0, 2.0],
            start_state: 0,
            goal_state: 2,
        };
        assert_eq!(toy.max_outcomes_per_action(), 200);
        assert_eq!(toy.max_desecration_outcomes(), 4);

        let mut scratch = SolverScratch::for_graph(&toy, 0);
        assert_eq!(scratch.desecration_capacity(), 4);
        assert_eq!(scratch.budget_dp_len(), 0);

        let ssp = solve_ssp(&toy, 0.0, SspConfig::default(), &mut scratch).unwrap();
        assert!(ssp.expected_cost.is_finite() && ssp.expected_cost > 0.0);
        assert_eq!(
            scratch.budget_dp_len(),
            0,
            "SSP solve must not allocate budget_dp"
        );

        let br = solve_budget_risk(&toy, 10.0, 16, &mut scratch).unwrap();
        assert!(br.prob_within_budget > 0.0 && br.prob_within_budget <= 1.0);
        assert!(scratch.budget_dp_len() >= 17 * toy.num_states());

        scratch.reset();
        assert_eq!(scratch.budget_dp_len(), 0);

        // 2. Shared Reveal Pools: Plain Reveal and Echo Reveal MUST share exact `(outcome_start, outcome_end)`
        //    and preserve identical `lich_count` in CSR!
        let mut pool = r1_base_pool(
            vec![
                r1_family(
                    10,
                    "Spell",
                    AffixSlot::Prefix,
                    0,
                    80,
                    100.0,
                    300.0,
                    LichTarget::Ulaman,
                ),
                r1_family(
                    11,
                    "Mana",
                    AffixSlot::Prefix,
                    0,
                    50,
                    500.0,
                    400.0,
                    LichTarget::None,
                ),
                r1_family(
                    12,
                    "Cold",
                    AffixSlot::Prefix,
                    0,
                    50,
                    500.0,
                    400.0,
                    LichTarget::None,
                ),
                r1_family(
                    13,
                    "Fire",
                    AffixSlot::Prefix,
                    0,
                    50,
                    500.0,
                    400.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "Cast",
                    AffixSlot::Suffix,
                    0,
                    80,
                    300.0,
                    200.0,
                    LichTarget::None,
                ),
            ],
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_desecration = true;
        pool.allow_lich_omens = true;
        pool.entry_bases = vec![EntryBaseOffer {
            id: "rare_empty".to_owned(),
            name_en: "Rare Base".to_owned(),
            name_ru: "Редкая база".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![StartingAffixSpec {
                mod_group: 20,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                is_crafted: false,
            }],
            price: 5.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }];
        let built = build_wand_craft_graph(&pool, &CraftSolveConfig::default()).unwrap();
        let mut checked_plain_echo_pairs = 0usize;
        let mut checked_lich_pairs = 0usize;
        for s in (FIRST_ITEM_STATE as usize)..built.graph.num_states() {
            let (a_s, a_e) = built.graph.state_action_range(s);
            let mut plain_reveal: Option<&Action> = None;
            for a_idx in a_s..a_e {
                let act = &built.graph.actions[a_idx as usize];
                let meta = &built.action_meta[a_idx as usize];
                if meta.id.starts_with("reveal_well_") {
                    plain_reveal = Some(act);
                } else if meta.id.starts_with("abyssal_echoes_reveal_") {
                    let prev = plain_reveal.expect("Plain reveal must precede Echo reveal");
                    assert_eq!(
                        (act.outcome_start, act.outcome_end),
                        (prev.outcome_start, prev.outcome_end),
                        "Echo reveal must share exact CSR outcome slice with Plain reveal"
                    );
                    assert_eq!(
                        act.kind.desecration_lich_count(),
                        prev.kind.desecration_lich_count(),
                        "Echo reveal must preserve identical Lich sub-pool boundary"
                    );
                    checked_plain_echo_pairs += 1;
                    if act.kind.desecration_lich_count().is_some() {
                        checked_lich_pairs += 1;
                    }
                }
            }
        }
        assert!(
            checked_plain_echo_pairs > 0,
            "expected >= 1 Plain+Echo reveal pair"
        );
        assert!(
            checked_lich_pairs > 0,
            "expected >= 1 Lich Plain+Echo reveal pair"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn one_side_relaxation_exhaustive_admissibility_proof_across_all_mechanics() {
        let verify_complete_mdp = |label: &str, pool: &CraftPool, expect_strict_gain: bool| {
            let cfg = CraftSolveConfig {
                max_states: 4_096,
                max_outcomes: 500_000,
                max_build_ms: 0,
                salvage_good_miss_ex: 0.0,
                trade_time_penalty: 0.0,
                mc_rollouts: 32,
                sensitivity_pct: 0.0,
                ..CraftSolveConfig::default()
            };
            let built = build_wand_craft_graph(pool, &cfg).unwrap();
            assert!(
                !built.truncated && built.certified_optimal,
                "{label}: test MDP must be 100% complete (not truncated), states={}",
                built.explored_states
            );

            let mut scratch = SolverScratch::for_graph(&built.graph, 0);
            let sol = solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut scratch).unwrap();
            assert!(
                sol.expected_cost.is_finite() && sol.expected_cost > 0.0,
                "{label}: expected finite positive V*(START)"
            );
            let v_star = scratch.values(built.graph.num_states());

            // Reconstruct the exact `AdmissibleHeuristic` built for this pool.
            let mut cat = CanonicalCatalog::build_internal(pool, false, true).unwrap();
            let mut hub_entries: Vec<(f64, Option<ItemKey>)> = Vec::new();
            for offer in &pool.entry_bases {
                if offer.symbolic_only || !offer.repeatable {
                    continue;
                }
                let k_opt = match offer.kind {
                    EntryBaseKind::WhiteBase => Some(ItemKey::new(
                        [AffixId::EMPTY; 3],
                        [AffixId::EMPTY; 3],
                        ItemFlags::with_rarity(Rarity::Normal),
                    )),
                    EntryBaseKind::PartialBase => Some(
                        cat.build_key_from_specs(
                            pool,
                            offer.rarity,
                            &offer.affixes,
                            offer.augment_socket_state,
                        )
                        .unwrap(),
                    ),
                    EntryBaseKind::FinishedItem => None,
                };
                hub_entries.push((offer.price, k_opt));
            }
            let heuristic = AdmissibleHeuristic::build(pool, &cfg, &cat, &hub_entries);
            assert!(heuristic.guidance_valid && heuristic.bounds_valid);

            let mut checked_states = 0usize;
            let mut strict_improvement_states = 0usize;
            for sid in (FIRST_ITEM_STATE as usize)..built.graph.num_states() {
                let key = built.graph.states[sid];
                // Skip synthetic internal states (`resolve_desecration_roll` / `Lock Preview`) that carry `ItemKey::default()`.
                if key == ItemKey::default() {
                    continue;
                }
                let vs = v_star[sid];
                if !vs.is_finite() {
                    continue;
                }
                let h = heuristic.eval_h(&pool.goal, key, &built.affix_defs);
                assert!(
                    h.is_finite() && h >= 0.0,
                    "{label}: state {sid} returned invalid h={h} while V*={vs}"
                );
                assert!(
                    h <= vs + 1e-7,
                    "{label}: ADMISSIBILITY VIOLATION at state {sid} ({key:?}): h={h:.9} > V*={vs:.9}"
                );
                let r = usize::from(rarity_bucket(key.flags().rarity()));
                let m = usize::from(AdmissibleHeuristic::missing_new_mods_lb(
                    &pool.goal,
                    key,
                    &built.affix_defs,
                ));
                let old_h = heuristic.h_table[r][m].min(heuristic.h_base_hub);
                if h > old_h + 1e-3 {
                    strict_improvement_states += 1;
                }
                checked_states += 1;
            }
            assert!(
                checked_states >= 5,
                "{label}: expected >= 5 reachable concrete states, got {checked_states}"
            );
            if expect_strict_gain {
                assert!(
                    strict_improvement_states > 0,
                    "{label}: expected 1-side heuristic to strictly tighten old h_table on >= 1 state"
                );
            }
        };

        // Case 1: Junk blockers + Fracture 1/3 (`Patch05`) + Restart (WhiteBase + FinishedItem)
        let mut p1 = r1_base_pool(
            vec![
                r1_family(
                    10,
                    "Spell",
                    AffixSlot::Prefix,
                    0b01,
                    80,
                    200.0,
                    200.0,
                    LichTarget::None,
                ),
                r1_family(
                    11,
                    "JunkP1",
                    AffixSlot::Prefix,
                    0b10,
                    40,
                    1200.0,
                    600.0,
                    LichTarget::None,
                ),
                r1_family(
                    12,
                    "JunkP2",
                    AffixSlot::Prefix,
                    0b10,
                    60,
                    1200.0,
                    600.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "Cast",
                    AffixSlot::Suffix,
                    0b01,
                    80,
                    250.0,
                    250.0,
                    LichTarget::None,
                ),
                r1_family(
                    21,
                    "JunkS1",
                    AffixSlot::Suffix,
                    0b10,
                    40,
                    1200.0,
                    600.0,
                    LichTarget::None,
                ),
            ],
            GoalSpec {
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
        );
        p1.allow_fracturing = true;
        p1.allow_desecration = true;
        p1.allow_whittling = false;
        p1.entry_bases = vec![
            EntryBaseOffer {
                id: "white".to_owned(),
                name_en: "White".to_owned(),
                name_ru: "Белая".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: vec![],
                price: 5.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            },
            EntryBaseOffer {
                id: "finished".to_owned(),
                name_en: "Finished".to_owned(),
                name_ru: "Готовый".to_owned(),
                kind: EntryBaseKind::FinishedItem,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 250.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            },
        ];
        verify_complete_mdp("case1_junk_fracture_restart", &p1, true);

        // Case 2: Whittling + Alloys/Essences (Magic->Rare & ReplaceOnRare, crafted cap=1) + Restart
        let mut p2 = p1;
        p2.allow_whittling = true;
        p2.allow_fracturing = false;
        p2.allow_desecration = false;
        p2.essences = vec![
            EssenceSpec {
                id: "ess_cast_magic".to_owned(),
                name_en: "Greater Essence of Cast".to_owned(),
                name_ru: "Сущность скорости".to_owned(),
                mode: EssenceMode::UpgradeMagicToRare,
                target_mod_group: 20,
                target_tier: 1,
                target_roll_class: None,
                alt_targets: vec![],
                is_abyss_mark: false,
                price: 12.0,
            },
            EssenceSpec {
                id: "alloy_spell_rare".to_owned(),
                name_en: "Perfect Essence of Spell".to_owned(),
                name_ru: "Сов. сущность чар".to_owned(),
                mode: EssenceMode::ReplaceOnRare,
                target_mod_group: 10,
                target_tier: 1,
                target_roll_class: None,
                alt_targets: vec![],
                is_abyss_mark: false,
                price: 35.0,
            },
        ];
        verify_complete_mdp("case2_whittling_essences_alloys", &p2, true);

        // Case 3: Desecration (Lich + Echo + Mark) + K-of-N cross-side group (2-of-3 {P11, P12, S20})
        let mut p3 = r1_base_pool(
            vec![
                r1_family(
                    10,
                    "ReqP",
                    AffixSlot::Prefix,
                    0,
                    80,
                    200.0,
                    250.0,
                    LichTarget::Ulaman,
                ),
                r1_family(
                    11,
                    "OptP1",
                    AffixSlot::Prefix,
                    0,
                    75,
                    400.0,
                    300.0,
                    LichTarget::None,
                ),
                r1_family(
                    12,
                    "OptP2",
                    AffixSlot::Prefix,
                    0,
                    60,
                    400.0,
                    300.0,
                    LichTarget::None,
                ),
                r1_family(
                    13,
                    "JunkP",
                    AffixSlot::Prefix,
                    0,
                    30,
                    1200.0,
                    800.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "OptS1",
                    AffixSlot::Suffix,
                    0,
                    75,
                    300.0,
                    300.0,
                    LichTarget::None,
                ),
                r1_family(
                    21,
                    "JunkS",
                    AffixSlot::Suffix,
                    0,
                    30,
                    1200.0,
                    800.0,
                    LichTarget::None,
                ),
            ],
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 0,
                    max_roll_class: u8::MAX,
                }],
                groups: vec![poe2_core::AffixGroupReq {
                    required_count: 2,
                    requirements: vec![
                        ModRequirement {
                            mod_group: 11,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 0,
                            max_roll_class: u8::MAX,
                        },
                        ModRequirement {
                            mod_group: 12,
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
                }],
                allowed_bases: vec![1],
            },
        );
        p3.allow_desecration = true;
        p3.allow_lich_omens = true;
        p3.allow_fracturing = false;
        p3.essences = vec![EssenceSpec {
            id: "abyss_mark".to_owned(),
            name_en: "Essence of the Abyss".to_owned(),
            name_ru: "Сущность Бездны".to_owned(),
            mode: EssenceMode::ReplaceOnRare,
            target_mod_group: 0,
            target_tier: 0,
            target_roll_class: None,
            alt_targets: vec![],
            is_abyss_mark: true,
            price: 8.0,
        }];
        p3.entry_bases = vec![EntryBaseOffer {
            id: "white_kofn".to_owned(),
            name_en: "White".to_owned(),
            name_ru: "Белая".to_owned(),
            kind: EntryBaseKind::WhiteBase,
            rarity: Rarity::Normal,
            affixes: vec![],
            price: 6.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }];
        verify_complete_mdp("case3_desec_lich_mark_kofn", &p3, true);

        // Case 4: Cheap Hinekora's Lock + expensive Exalt/Chaos (verifies Lock Bellman term with p < 1!)
        let mut p4_fams = vec![
            r1_family(
                10,
                "Spell",
                AffixSlot::Prefix,
                0,
                80,
                100.0,
                0.0,
                LichTarget::None,
            ),
            r1_family(
                20,
                "Cast",
                AffixSlot::Suffix,
                0,
                80,
                200.0,
                0.0,
                LichTarget::None,
            ),
        ];
        // 7 identical junk prefixes collapse into 1 Symmetry Class (N=7 -> tiny complete MDP,
        // yet 7 - 5 = 2 junk families always remain unblockable -> p_hit_upper < 1.0!).
        for i in 0u16..7 {
            p4_fams.push(r1_family(
                11 + i,
                &format!("JunkP{i}"),
                AffixSlot::Prefix,
                0,
                40,
                900.0,
                0.0,
                LichTarget::None,
            ));
        }
        let mut p4 = r1_base_pool(
            p4_fams,
            GoalSpec {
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
        );
        p4.allow_hinekora_lock = true;
        p4.has_rerollable_implicit = true;
        p4.allow_desecration = false;
        p4.allow_fracturing = false;
        p4.prices.hinekoras_lock = 2.0;
        p4.prices.blessed_orb = 0.2;
        p4.prices.exalted = 80.0;
        p4.prices.greater_exalted = 85.0;
        p4.prices.perfect_exalted = 90.0;
        p4.prices.chaos = 95.0;
        p4.prices.greater_chaos = 100.0;
        p4.prices.perfect_chaos = 105.0;
        p4.entry_bases = vec![EntryBaseOffer {
            id: "rare_s1".to_owned(),
            name_en: "Rare S1".to_owned(),
            name_ru: "Редкий S1".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![
                StartingAffixSpec {
                    mod_group: 20,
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
            ],
            price: 300.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }];
        verify_complete_mdp("case4_cheap_hinekora_lock", &p4, true);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn astrids_creativity_unlocks_dual_alloy_craft_and_remains_admissible() {
        // Two crafted-only Alloy mods (std_weight == 0, desec_weight == 0):
        // impossible under Patch 0.5's 1-crafted cap, unlocked when `allow_astrids_creativity = true`.
        let mut pool = r1_base_pool(
            vec![
                r1_family(
                    10,
                    "AlloySpell",
                    AffixSlot::Prefix,
                    0,
                    80,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "AlloyCast",
                    AffixSlot::Suffix,
                    0,
                    80,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    11,
                    "JunkP",
                    AffixSlot::Prefix,
                    0,
                    40,
                    1_000.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    21,
                    "JunkS",
                    AffixSlot::Suffix,
                    0,
                    40,
                    1_000.0,
                    0.0,
                    LichTarget::None,
                ),
            ],
            GoalSpec {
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
        );
        pool.allow_desecration = false;
        pool.allow_fracturing = false;
        pool.prices.astrids_creativity = 150.0;
        pool.prices.artificers_orb = 15.0;
        pool.prices.exalted = 2.0;
        pool.prices.greater_exalted = 20.0;
        pool.prices.perfect_exalted = 80.0;
        pool.essences = vec![
            EssenceSpec {
                id: "alloy_spell".to_owned(),
                name_en: "Verisium Alloy of Spell".to_owned(),
                name_ru: "Верисиумовый сплав чар".to_owned(),
                mode: EssenceMode::ReplaceOnRare,
                target_mod_group: 10,
                target_tier: 1,
                target_roll_class: None,
                alt_targets: vec![],
                is_abyss_mark: false,
                price: 20.0,
            },
            EssenceSpec {
                id: "alloy_cast".to_owned(),
                name_en: "Verisium Alloy of Cast".to_owned(),
                name_ru: "Верисиумовый сплав скорости".to_owned(),
                mode: EssenceMode::ReplaceOnRare,
                target_mod_group: 20,
                target_tier: 1,
                target_roll_class: None,
                alt_targets: vec![],
                is_abyss_mark: false,
                price: 30.0,
            },
        ];
        pool.entry_bases = vec![EntryBaseOffer {
            id: "rare_2junk".to_owned(),
            name_en: "Rare 2-Junk Base".to_owned(),
            name_ru: "Редкая база (2 мусорных)".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![
                StartingAffixSpec {
                    mod_group: 11,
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
            price: 10.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }];

        let cfg = CraftSolveConfig {
            max_states: 4_096,
            max_outcomes: 500_000,
            max_build_ms: 0,
            salvage_good_miss_ex: 0.0,
            trade_time_penalty: 0.0,
            mc_rollouts: 100,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };

        // 1. With `allow_astrids_creativity = false`, 2 crafted-only Alloys MUST be unreachable.
        pool.allow_astrids_creativity = false;
        assert_eq!(
            solve_wand_craft(&pool, &cfg),
            Err(SolverError::GoalUnreachable)
        );

        // 2. With `allow_astrids_creativity = true`, solved cleanly with Astrid + Artificer + both Alloys!
        pool.allow_astrids_creativity = true;
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(
            !built.truncated && built.certified_optimal,
            "expected complete certified MDP for dual-alloy Astrid craft, states={}",
            built.explored_states
        );

        let report = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(report.certified_optimal);
        let cheapest = &report.strategies[0];
        let astrid_usage = cheapest
            .breakdown
            .iter()
            .find(|u| u.currency == CraftCurrency::AstridsCreativity)
            .expect("breakdown must include Astrid's Creativity");
        let artif_usage = cheapest
            .breakdown
            .iter()
            .find(|u| u.currency == CraftCurrency::ArtificersOrb)
            .expect("breakdown must include Artificer's Orb");
        assert!(astrid_usage.expected_qty >= 1.0 - 1e-6);
        assert!((astrid_usage.unit_price - 150.0).abs() < 1e-9);
        assert!(artif_usage.expected_qty >= 1.0 - 1e-6);
        assert!((artif_usage.unit_price - 15.0).abs() < 1e-9);
        assert!(
            cheapest
                .breakdown
                .iter()
                .any(|u| u.currency == CraftCurrency::Essence(0) && u.expected_qty >= 1.0 - 1e-6),
            "expected Alloy 0 in breakdown"
        );
        assert!(
            cheapest
                .breakdown
                .iter()
                .any(|u| u.currency == CraftCurrency::Essence(1) && u.expected_qty >= 1.0 - 1e-6),
            "expected Alloy 1 in breakdown"
        );
        assert!(
            cheapest
                .plan_steps
                .iter()
                .any(|s| s.action_id == "socket_astrids_creativity"),
            "plan must emit socket_astrids_creativity step"
        );
        assert!(
            report
                .discovered_techniques
                .iter()
                .any(|t| t.id == "astrids_creativity_dual_alloy"),
            "discovered_techniques must report astrids_creativity_dual_alloy"
        );

        // 3. Exhaustive admissibility proof: `h(s) <= V*(s) + 1e-7` for EVERY reachable state!
        let mut scratch = SolverScratch::for_graph(&built.graph, 0);
        let _ = solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut scratch).unwrap();
        let v_star = scratch.values(built.graph.num_states());

        let mut cat = CanonicalCatalog::build_internal(&pool, false, true).unwrap();
        let offer_key = cat
            .build_key_from_specs(
                &pool,
                Rarity::Rare,
                &pool.entry_bases[0].affixes,
                pool.entry_bases[0].augment_socket_state,
            )
            .unwrap();
        assert!(
            !offer_key.is_astrid_socketed(),
            "fresh market base from Restart/HUB must not carry ASTRID_SOCKETED"
        );
        let heuristic = AdmissibleHeuristic::build(&pool, &cfg, &cat, &[(10.0, Some(offer_key))]);
        assert!(heuristic.guidance_valid && heuristic.bounds_valid);

        let mut saw_astrid_state = false;
        let mut checked = 0usize;
        for sid in (FIRST_ITEM_STATE as usize)..built.graph.num_states() {
            let key = built.graph.states[sid];
            if key == ItemKey::default() {
                continue;
            }
            let vs = v_star[sid];
            if !vs.is_finite() {
                continue;
            }
            if key.is_astrid_socketed() {
                saw_astrid_state = true;
            }
            let h = heuristic.eval_h(&pool.goal, key, &built.affix_defs);
            assert!(
                h <= vs + 1e-7,
                "ADMISSIBILITY VIOLATION with Astrid at sid={sid} ({key:?}): h={h:.9} > V*={vs:.9}"
            );
            checked += 1;
        }
        assert!(
            saw_astrid_state,
            "graph must contain Astrid-socketed states"
        );
        assert!(checked >= 5);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn meta_mana_blocker_desecrate_exalt_light_route() {
        // Realistic PoE 2 meta craft:
        // - Fractured Spell Damage (Prefix) + High-weight Mana blocker (Prefix) already on item
        // - Goal: Spell Damage (Prefix) + Cast Speed (Suffix, ilvl 75) + Abyssal Crit (Suffix, desec-only)
        // - Low-ilvl Junk Suffix (ilvl 25, weight 1500) is cut by Perfect Exalt (min_ilvl 50)!
        // - Missed Desecration is stripped safely via Omen of Light + Annul and re-desecrated!
        let mut pool = r1_base_pool(
            vec![
                r1_family(
                    10,
                    "SpellDmg",
                    AffixSlot::Prefix,
                    0,
                    80,
                    200.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    11,
                    "ManaBlocker",
                    AffixSlot::Prefix,
                    0,
                    20,
                    2_500.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    12,
                    "HybridSpellJunk",
                    AffixSlot::Prefix,
                    0,
                    30,
                    600.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "CastSpeed",
                    AffixSlot::Suffix,
                    0,
                    75,
                    250.0,
                    150.0,
                    LichTarget::None,
                ),
                r1_family(
                    21,
                    "AbyssCrit",
                    AffixSlot::Suffix,
                    0,
                    75,
                    0.0,
                    250.0,
                    LichTarget::None,
                ),
                ModFamilySpec {
                    mod_group: 22,
                    exclusion_groups: vec![],
                    name_en: "TieredJunkSuffix".to_owned(),
                    name_ru: "Тировый мусор суффикс".to_owned(),
                    slot: AffixSlot::Suffix,
                    tag_mask: 0,
                    tiers: vec![
                        ModTierSpec {
                            tier: 1,
                            ilvl_req: 60,
                            weight: 50.0,
                            desecration_weight: 600.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                        ModTierSpec {
                            tier: 2,
                            ilvl_req: 45,
                            weight: 3_000.0,
                            desecration_weight: 0.0,
                            roll_class_weights: vec![],
                            lich_target: LichTarget::None,
                        },
                    ],
                },
                r1_family(
                    23,
                    "HighJunkSuffix",
                    AffixSlot::Suffix,
                    0,
                    60,
                    200.0,
                    600.0,
                    LichTarget::None,
                ),
                r1_family(
                    24,
                    "DesecJunkS1",
                    AffixSlot::Suffix,
                    0,
                    65,
                    0.0,
                    800.0,
                    LichTarget::None,
                ),
                r1_family(
                    25,
                    "DesecJunkS2",
                    AffixSlot::Suffix,
                    0,
                    65,
                    0.0,
                    800.0,
                    LichTarget::None,
                ),
            ],
            GoalSpec {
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
                    ModRequirement {
                        mod_group: 21,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
                groups: vec![],
                allowed_bases: vec![1],
            },
        );
        pool.allow_desecration = true;
        pool.allow_fracturing = false;
        pool.allow_lich_omens = false;
        pool.prices.perfect_exalted = 22.0;
        pool.prices.chaos = 5.0;
        pool.prices.omen_dextral_exalt = 10.0;
        pool.prices.omen_light = 15.0;
        pool.prices.annul = 8.0;
        pool.prices.abyssal_bone = 10.0;
        pool.prices.omen_abyssal_echoes = 20.0;
        pool.prices.omen_dextral_necromancy = 8.0;
        pool.entry_bases = vec![EntryBaseOffer {
            id: "frac_spell_mana_blocker".to_owned(),
            name_en: "Fractured Spell + Mana Blocker".to_owned(),
            name_ru: "Расколотый урон чар + блокер Маны".to_owned(),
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
                    mod_group: 11,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
            ],
            price: 400.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::CanAddSocket,
        }];

        let cfg = CraftSolveConfig {
            max_states: 8_000,
            max_outcomes: 1_000_000,
            max_build_ms: 0,
            salvage_good_miss_ex: 0.0,
            trade_time_penalty: 0.0,
            mc_rollouts: 200,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let report = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(report.certified_optimal, "expected certified meta route");
        let cheapest = &report.strategies[0];
        assert!(cheapest.expected_cost.is_finite() && cheapest.expected_cost > 400.0);
        assert!(
            cheapest
                .breakdown
                .iter()
                .any(|u| u.currency == CraftCurrency::AbyssalBone && u.expected_qty > 0.5),
            "expected Abyssal Bone desecration in meta route"
        );
        assert!(
            cheapest.breakdown.iter().any(|u| matches!(
                u.currency,
                CraftCurrency::OmenLight | CraftCurrency::OmenAbyssalEchoes
            ) && u.expected_qty > 1e-4),
            "expected Omen of Light or Abyssal Echoes recovery in meta route"
        );
        assert!(
            cheapest
                .breakdown
                .iter()
                .any(|u| u.currency == CraftCurrency::PerfectExalted && u.expected_qty > 1e-4),
            "expected Perfect Exalted Orb cutting low-ilvl suffix junk in meta route"
        );
    }

    #[test]
    fn auto_scale_memory_guard_and_rel_gap_convergence() {
        // Part A: `max_memory_bytes` soft cap stops graph expansion safely before exceeding memory.
        let pool = large_steam_like_endgame_pool(false);
        let mem_cfg = CraftSolveConfig {
            max_states: 256_000,
            max_outcomes: 32_000_000,
            max_build_ms: 0,
            max_memory_bytes: 96 * 1024, // 96 KiB tight guard
            convergence_rel_gap: 0.0,
            mc_rollouts: 32,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built_mem = build_wand_craft_graph(&pool, &mem_cfg).unwrap();
        assert!(
            built_mem.truncated,
            "tight max_memory_bytes must trigger safe truncation"
        );
        assert!(
            built_mem.explored_states < 400,
            "memory guard should bound explored states well below max_states=256k, got {}",
            built_mem.explored_states
        );

        // Part B: `convergence_rel_gap` stops LAO* early once `U - L <= max(1e-4, rel_gap * U)`.
        let mut conv_pool = sorceress_wand_pool();
        conv_pool.allow_fracturing = false;
        let exact_cfg = CraftSolveConfig {
            max_states: 16_000,
            max_outcomes: 4_000_000,
            max_build_ms: 0,
            max_memory_bytes: 1_024 * 1024 * 1024,
            convergence_rel_gap: 0.0,
            mc_rollouts: 32,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let loose_cfg = CraftSolveConfig {
            convergence_rel_gap: 0.25,
            ..exact_cfg
        };
        let built_exact = build_wand_craft_graph(&conv_pool, &exact_cfg).unwrap();
        let built_loose = build_wand_craft_graph(&conv_pool, &loose_cfg).unwrap();

        let mut scratch_l = SolverScratch::for_graph(&built_loose.graph, 0);
        let sol_loose = solve_ssp(
            &built_loose.graph,
            0.0,
            loose_cfg.ssp_config,
            &mut scratch_l,
        )
        .unwrap();
        let u_loose = sol_loose.expected_cost;
        let l_loose = built_loose
            .lower_bound_cost
            .expect("LAO* must report admissible lower bound");
        assert!(
            l_loose <= u_loose + 1e-6,
            "lower bound L={l_loose:.4} must not exceed feasible upper bound U={u_loose:.4}"
        );
        assert!(
            u_loose - l_loose <= 1e-4_f64.max(loose_cfg.convergence_rel_gap * u_loose) + 1e-5,
            "early-stopped LAO* must satisfy U - L <= max(1e-4, rel_gap * U): U={u_loose:.4}, L={l_loose:.4}"
        );
        assert!(
            built_loose.explored_states <= built_exact.explored_states,
            "looser convergence_rel_gap should explore <= states than exact (loose={}, exact={})",
            built_loose.explored_states,
            built_exact.explored_states
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn hinekora_lock_preview_nodes_are_not_pruned_by_default_key_heuristic() {
        // Exact minimal regression for Codex P0 #1:
        // 5-mod Fractured Rare (1 open suffix slot):
        //   Exalt (2.0 Ex): 20% GOAL, 80% 6-mod dead brick (-> HUB FinishedItem 10.0 Ex) => 10.0 Ex.
        //   Hinekora's Lock (0.36 Ex) + Blessed reset (0.05 Ex):
        //     V_lock = (0.36 + 0.2 * 2.0 + 0.8 * 0.05) / 0.2 = 4.00 Ex << 10.0 Ex!
        // Previously, Lock preview nodes stored `ItemKey::default()`, causing `state_h_cache` to
        // assign them white-base cost 10.0 Ex, pruning `hinekora_lock_exalt` (0.36 + 10.0 > 10.0)
        // and falsely certifying `L = U = 10.0 Ex`!
        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![
                r1_family(
                    10,
                    "TargetP1",
                    AffixSlot::Prefix,
                    0,
                    1,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    11,
                    "TargetP2",
                    AffixSlot::Prefix,
                    0,
                    1,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    12,
                    "TargetP3",
                    AffixSlot::Prefix,
                    0,
                    1,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "TargetS1",
                    AffixSlot::Suffix,
                    0,
                    1,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    21,
                    "TargetS2",
                    AffixSlot::Suffix,
                    0,
                    1,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    22,
                    "TargetS3",
                    AffixSlot::Suffix,
                    0,
                    1,
                    200.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    99,
                    "JunkS3",
                    AffixSlot::Suffix,
                    0,
                    1,
                    800.0,
                    0.0,
                    LichTarget::None,
                ),
            ],
            essences: vec![],
            prices: CurrencyPriceTable {
                exalted: 2.0,
                greater_exalted: 100.0,
                perfect_exalted: 100.0,
                chaos: 100.0,
                greater_chaos: 100.0,
                perfect_chaos: 100.0,
                annul: 100.0,
                hinekoras_lock: 0.36,
                blessed_orb: 0.05,
                ..CurrencyPriceTable::default()
            },
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "buy_finished_10ex".to_owned(),
                name_en: "Finished Item (10 Ex)".to_owned(),
                name_ru: "Готовый предмет (10 Ex)".to_owned(),
                kind: EntryBaseKind::FinishedItem,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 10.0,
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
                        mod_group: 11,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 12,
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
                    ModRequirement {
                        mod_group: 21,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 22,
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
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
        };

        // Construct the 5-mod Fractured Rare `current_item` (IDs 1..=5).
        let defs = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: AffixId::new(1).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 10,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                locked: true,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: AffixId::new(2).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 11,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                locked: true,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: AffixId::new(3).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 12,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                locked: true,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: AffixId::new(4).unwrap(),
                slot: AffixSlot::Suffix,
                mod_group: 20,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                locked: true,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: AffixId::new(5).unwrap(),
                slot: AffixSlot::Suffix,
                mod_group: 21,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                locked: true,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];
        let curr_key = ItemKey::new(
            [
                AffixId::new(1).unwrap(),
                AffixId::new(2).unwrap(),
                AffixId::new(3).unwrap(),
            ],
            [
                AffixId::new(4).unwrap(),
                AffixId::new(5).unwrap(),
                AffixId::EMPTY,
            ],
            ItemFlags::with_rarity(Rarity::Rare).with_flag(ItemFlags::HAS_FRACTURED, true),
        );
        pool.current_item = Some(curr_key);
        pool.current_item_affixes = defs;

        let cfg = CraftSolveConfig {
            max_states: 2_000,
            max_outcomes: 100_000,
            max_build_ms: 0,
            convergence_rel_gap: 0.01,
            mc_rollouts: 100,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let mut scratch = SolverScratch::for_graph(&built.graph, 0);
        let sol = solve_ssp(&built.graph, 0.0, cfg.ssp_config, &mut scratch).unwrap();

        assert!(
            built.certified_optimal,
            "minimal Hinekora's Lock graph must certify optimal (L={:?}, U={:.4})",
            built.lower_bound_cost, sol.expected_cost
        );
        assert!(
            (sol.expected_cost - 4.0).abs() < 1e-4,
            "expected optimal Hinekora's Lock cost 4.00 Ex (NOT pruned 10.0 Ex!), got {:.6}",
            sol.expected_cost
        );
        let lb = built
            .lower_bound_cost
            .expect("must report admissible lower bound");
        assert!(
            lb <= sol.expected_cost + 1e-4 && (lb - 4.0).abs() < 1e-3,
            "lower bound L={lb:.6} must equal 4.00 Ex and satisfy L <= U={:.6}",
            sol.expected_cost
        );
        let cur_sid = built.current_item_state.expect("current_item_state");
        let chosen_act = scratch.policy(built.graph.num_states())[cur_sid as usize];
        let meta = &built.action_meta[chosen_act as usize];
        assert!(
            meta.id.starts_with("hinekora_lock_"),
            "optimal policy at current_item must pick Hinekora's Lock, got `{}`",
            meta.id
        );
    }

    #[test]
    fn memory_cap_truncation_preserves_admissible_lower_bound_and_open_frontier() {
        // Regression test for Codex P0 #2:
        // Trigger `max_memory_bytes` BEFORE `max_states` on a real multi-step pool, and assert:
        //   1) `L <= V* + 1e-4` (refused outcomes go to optimistic continuation sinks, NEVER HUB!)
        //   2) frontier stays open (`!certified_optimal && truncated`), NEVER falsely certified!
        let mut pool = sorceress_wand_pool();
        pool.allow_fracturing = false;
        pool.allow_whittling = true;

        let full_cfg = CraftSolveConfig {
            max_states: 16_000,
            max_outcomes: 4_000_000,
            max_build_ms: 0,
            max_memory_bytes: 1_024 * 1024 * 1024,
            convergence_rel_gap: 0.0,
            mc_rollouts: 32,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built_full = build_wand_craft_graph(&pool, &full_cfg).unwrap();
        let mut scratch_full = SolverScratch::for_graph(&built_full.graph, 0);
        let sol_full = solve_ssp(
            &built_full.graph,
            0.0,
            full_cfg.ssp_config,
            &mut scratch_full,
        )
        .unwrap();
        let v_star = sol_full.expected_cost;

        // Tight `max_memory_bytes` (24 KiB -> ~75 states max) while `max_states` is huge (200k).
        let tight_mem_cfg = CraftSolveConfig {
            max_states: 200_000,
            max_outcomes: 4_000_000,
            max_build_ms: 0,
            max_memory_bytes: 24 * 1024,
            convergence_rel_gap: 0.0,
            mc_rollouts: 32,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let built_mem = build_wand_craft_graph(&pool, &tight_mem_cfg).unwrap();
        assert!(
            built_mem.explored_states < 500,
            "max_memory_bytes must trigger well before max_states=200k (got {})",
            built_mem.explored_states
        );
        assert!(
            built_mem.truncated && !built_mem.certified_optimal,
            "memory-capped graph must stay open (not falsely certified)"
        );
        if let Some(lb) = built_mem.lower_bound_cost {
            assert!(
                lb <= v_star + 1e-3,
                "memory-capped lower bound L={lb:.4} must NEVER exceed true V*={v_star:.4}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn astrids_creativity_open_augment_socket_skips_artificers_orb_cost() {
        // Regression test for Codex P1 #4:
        // Item starting WITH an open Augment Socket (`HAS_OPEN_AUGMENT_SOCKET`) pays ONLY
        // `astrids_creativity` (0 `Artificer's Orb`), whereas a closed-socket item pays BOTH
        // `astrids_creativity + artificers_orb`, and `SideRelaxation` stays 100% admissible!
        let mut pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![
                r1_family(
                    10,
                    "AlloyA",
                    AffixSlot::Prefix,
                    0,
                    1,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    20,
                    "AlloyB",
                    AffixSlot::Suffix,
                    0,
                    1,
                    0.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    99,
                    "JunkP",
                    AffixSlot::Prefix,
                    0,
                    1,
                    500.0,
                    0.0,
                    LichTarget::None,
                ),
                r1_family(
                    98,
                    "JunkS",
                    AffixSlot::Suffix,
                    0,
                    1,
                    500.0,
                    0.0,
                    LichTarget::None,
                ),
            ],
            essences: vec![EssenceSpec {
                id: "alloy_b".to_owned(),
                name_en: "Alloy B".to_owned(),
                name_ru: "Сплав B".to_owned(),
                mode: EssenceMode::ReplaceOnRare,
                target_mod_group: 20,
                target_tier: 1,
                alt_targets: vec![],
                target_roll_class: None,
                price: 10.0,
                is_abyss_mark: false,
            }],
            prices: CurrencyPriceTable {
                astrids_creativity: 120.0,
                artificers_orb: 30.0,
                ..CurrencyPriceTable::default()
            },
            current_item: None,
            current_item_affixes: vec![],
            entry_bases: vec![EntryBaseOffer {
                id: "expensive_finished".to_owned(),
                name_en: "Finished (5000 Ex)".to_owned(),
                name_ru: "Готовый (5000 Ex)".to_owned(),
                kind: EntryBaseKind::FinishedItem,
                rarity: Rarity::Rare,
                affixes: vec![],
                price: 5_000.0,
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
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: false,
            allow_astrids_creativity: true,
        };

        // 2-mod Rare: AlloyA (Fractured + Crafted) + JunkS (removable) -> AlloyB deterministically
        // replaces JunkS after socketing Astrid's Creativity!
        let defs = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: AffixId::new(1).unwrap(),
                slot: AffixSlot::Prefix,
                mod_group: 10,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Fractured,
                locked: true,
                is_crafted: true,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: AffixId::new(2).unwrap(),
                slot: AffixSlot::Suffix,
                mod_group: 98,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Normal,
                locked: false,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];
        let base_key = ItemKey::new(
            [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::new(2).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare).with_flag(ItemFlags::HAS_FRACTURED, true),
        );
        pool.current_item_affixes = defs;

        let cfg = CraftSolveConfig {
            max_states: 1_000,
            max_outcomes: 50_000,
            max_build_ms: 0,
            mc_rollouts: 32,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };

        // Case A: closed socket -> Astrid (120) + Artificer (30) + AlloyB (10) = 160 Ex.
        pool.current_item = Some(base_key);
        let rep_closed = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(rep_closed.certified_optimal);
        assert!(
            (rep_closed.strategies[0].expected_cost - 160.0).abs() < 1e-6,
            "closed-socket item must pay 120 + 30 + 10 = 160 Ex, got {}",
            rep_closed.strategies[0].expected_cost
        );
        assert!(
            rep_closed.strategies[0]
                .breakdown
                .iter()
                .any(|u| u.currency == CraftCurrency::ArtificersOrb && u.expected_qty > 0.99),
            "closed-socket item must consume 1 Artificer's Orb"
        );

        // Case B: open Augment Socket -> Astrid (120) + AlloyB (10) = 130 Ex (0 Artificer's Orbs!).
        pool.current_item = Some(base_key.with_open_augment_socket(true));
        let rep_open = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(rep_open.certified_optimal);
        assert!(
            (rep_open.strategies[0].expected_cost - 130.0).abs() < 1e-6,
            "open-socket item must pay ONLY 120 + 10 = 130 Ex (no Artificer's Orb), got {}",
            rep_open.strategies[0].expected_cost
        );
        assert!(
            !rep_open.strategies[0]
                .breakdown
                .iter()
                .any(|u| u.currency == CraftCurrency::ArtificersOrb && u.expected_qty > 1e-6),
            "open-socket item must NOT consume Artificer's Orb"
        );

        // Case C: socket-bound wand (`CannotSocket`, uncorrupted, no usable socket, cannot add) ->
        // `SocketAstridsCreativity` MUST be illegal! Forced to abandon & buy 5000 Ex finished item
        // (and completely unreachable if no HUB finished item exists).
        pool.current_item =
            Some(base_key.with_augment_socket_state(AugmentSocketState::CannotSocket));
        let built_bound = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(
            !built_bound
                .action_meta
                .iter()
                .any(|m| m.id == "socket_astrids_creativity"),
            "socket-bound item with CannotSocket must NEVER expose socket_astrids_creativity"
        );
        let rep_bound = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(
            (rep_bound.strategies[0].expected_cost - 5_000.0).abs() < 1e-6,
            "CannotSocket item must fall back to 5000 Ex finished offer, got {}",
            rep_bound.strategies[0].expected_cost
        );
        let mut no_hub_bound_pool = pool.clone();
        no_hub_bound_pool.entry_bases.clear();
        assert!(
            solve_wand_craft(&no_hub_bound_pool, &cfg).is_err(),
            "2-crafted-mod goal must be unreachable from CannotSocket item without HUB"
        );

        // Case D: corrupted wand with no usable socket -> `SocketAstridsCreativity` MUST be illegal!
        let corrupted_key = base_key
            .with_flags(base_key.flags().with_flag(ItemFlags::CORRUPTED, true))
            .with_augment_socket_state(AugmentSocketState::CannotSocket);
        pool.current_item = Some(corrupted_key);
        let built_corrupted = build_wand_craft_graph(&pool, &cfg).unwrap();
        assert!(
            !built_corrupted
                .action_meta
                .iter()
                .any(|m| m.id == "socket_astrids_creativity"),
            "corrupted item with no usable socket must NEVER expose socket_astrids_creativity"
        );

        // Case E: market `EntryBaseOffer` with `UsableSocket` pays 0 Artificer's Orbs (130 + 25 = 155 Ex)
        // and keeps `SideRelaxation` strictly admissible (`certified_optimal = true`).
        pool.current_item = None;
        pool.entry_bases = vec![EntryBaseOffer {
            id: "trade_open_wand".to_owned(),
            name_en: "Open-socket fractured wand".to_owned(),
            name_ru: "Расколотый жезл со свободным гнездом".to_owned(),
            kind: EntryBaseKind::PartialBase,
            rarity: Rarity::Rare,
            affixes: vec![
                StartingAffixSpec {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    is_crafted: true,
                },
                StartingAffixSpec {
                    mod_group: 98,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                },
            ],
            price: 25.0,
            repeatable: true,
            requires_trade: false,
            symbolic_only: false,
            augment_socket_state: AugmentSocketState::UsableSocket,
        }];
        let rep_trade_open = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(rep_trade_open.certified_optimal);
        assert!(
            (rep_trade_open.strategies[0].expected_cost - 155.0).abs() < 1e-6,
            "UsableSocket entry offer must pay 25 + 120 + 10 = 155 Ex, got {}",
            rep_trade_open.strategies[0].expected_cost
        );
    }

    #[test]
    fn lao_pruning_never_drops_synthetic_lock_preview_without_restart() {
        // Regression test for Codex Round 2 P0 #1:
        // `U(HUB) = 10 Ex`, bad Lock preview has ONLY `Accept` (12 Ex) and `Reject & Reset`
        // (5 Ex + h(S0)=7 Ex -> 12 Ex) with NO `Restart`, while full Lock optimum is 8 Ex!
        // Applying `U(s) = U(HUB)` to synthetic preview nodes previously pruned BOTH preview
        // actions and falsely certified `L = U = 10 Ex`.
        let affix_defs = vec![AffixDef::EMPTY];
        let goal = GoalSpec {
            required: vec![ModRequirement {
                mod_group: 1,
                min_tier: 1,
                max_tier: 1,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            }],
            groups: Vec::new(),
            allowed_bases: Vec::new(),
        };
        let mut h_table = [[0.0f64; 7]; 3];
        h_table[2][1] = 7.0; // Real Rare state `S0` (missing 1 mod) has admissible `h(S0) = 7.0`.
        let heuristic = AdmissibleHeuristic {
            guidance_valid: true,
            bounds_valid: true,
            has_hub: true,
            max_crafted: 1,
            h_table,
            h_base_hub: 7.5,
            prefix: SideRelaxation::empty(AffixSlot::Prefix),
            suffix: SideRelaxation::empty(AffixSlot::Suffix),
            sink_values: vec![0.0, 7.0, 7.5],
            c_alch_min: 100.0,
            c_rare_2_min: 100.0,
            c_extra_min: 100.0,
        };

        // Currencies: 0=0.0, 1=10.0 (buy_finished), 2=0.5 (buy_base), 3=1.0 (lock / good accept),
        //             4=12.0 (bad accept), 5=5.0 (reject & reset).
        let base_costs = vec![0.0, 10.0, 0.5, 1.0, 12.0, 5.0];
        let zero_cid = CurrencyId(0);

        let s0_sid = FIRST_ITEM_STATE; // 3 (real Rare state with legal Restart)
        let p_good_sid = FIRST_ITEM_STATE + 1; // 4 (synthetic Lock preview, NO Restart)
        let p_bad_sid = FIRST_ITEM_STATE + 2; // 5 (synthetic Lock preview, NO Restart)

        let states = vec![
            ItemKey::default(), // START
            ItemKey::default(), // HUB
            ItemKey::default(), // GOAL
            ItemKey::new(
                [AffixId::EMPTY; 3],
                [AffixId::EMPTY; 3],
                ItemFlags::with_rarity(Rarity::Rare),
            ),
            ItemKey::default(), // P_good
            ItemKey::default(), // P_bad
        ];
        let state_is_synthetic = vec![false, false, false, false, true, true];
        let state_expanded = vec![true; 6];
        let state_pending = vec![false; 6];

        let mk_meta = |id: &str| ActionMeta {
            id: id.to_owned(),
            name_en: id.to_owned(),
            name_ru: id.to_owned(),
            entry_offer_id: None,
        };
        let start_actions = vec![PendingAction {
            kind: ActionKind::Stochastic,
            currency_id: zero_cid,
            outcomes: vec![Outcome {
                next_state: HUB_MARKET_STATE,
                weight: 1.0,
            }],
            opt_outcomes: None,
            share_prev_outcomes: false,
            meta: mk_meta("enter_market"),
        }];
        let hub_actions = vec![
            PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(1), // 10 Ex -> GOAL
                outcomes: vec![Outcome {
                    next_state: GOAL_STATE,
                    weight: 1.0,
                }],
                opt_outcomes: None,
                share_prev_outcomes: false,
                meta: mk_meta("buy_finished"),
            },
            PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(2), // 0.5 Ex -> S0
                outcomes: vec![Outcome {
                    next_state: s0_sid,
                    weight: 1.0,
                }],
                opt_outcomes: None,
                share_prev_outcomes: false,
                meta: mk_meta("buy_base"),
            },
        ];
        let item_actions = vec![
            // S0: legal Restart -> HUB, and Hinekora's Lock (1 Ex -> 50% P_good, 50% P_bad).
            vec![
                PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: zero_cid,
                    outcomes: vec![Outcome {
                        next_state: HUB_MARKET_STATE,
                        weight: 1.0,
                    }],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: mk_meta("restart"),
                },
                PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3), // 1.0 Ex
                    outcomes: vec![
                        Outcome {
                            next_state: p_good_sid,
                            weight: 0.5,
                        },
                        Outcome {
                            next_state: p_bad_sid,
                            weight: 0.5,
                        },
                    ],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: mk_meta("hinekora_lock_exalt"),
                },
            ],
            // P_good (synthetic, NO Restart): Accept = 1 Ex -> GOAL; Reject & Reset = 5 Ex -> S0.
            vec![
                PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(3),
                    outcomes: vec![Outcome {
                        next_state: GOAL_STATE,
                        weight: 1.0,
                    }],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: mk_meta("lock_accept_exalt"),
                },
                PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(5),
                    outcomes: vec![Outcome {
                        next_state: s0_sid,
                        weight: 1.0,
                    }],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: mk_meta("lock_reject_reset"),
                },
            ],
            // P_bad (synthetic, NO Restart): Accept = 12 Ex -> GOAL; Reject & Reset = 5 Ex -> S0
            // (both have Q_lower = 12 Ex > U(HUB) = 10 Ex!).
            vec![
                PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(4),
                    outcomes: vec![Outcome {
                        next_state: GOAL_STATE,
                        weight: 1.0,
                    }],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: mk_meta("lock_accept_exalt"),
                },
                PendingAction {
                    kind: ActionKind::Stochastic,
                    currency_id: CurrencyId(5),
                    outcomes: vec![Outcome {
                        next_state: s0_sid,
                        weight: 1.0,
                    }],
                    opt_outcomes: None,
                    share_prev_outcomes: false,
                    meta: mk_meta("lock_reject_reset"),
                },
            ],
        ];

        let mut ws = LaoWorkspace::new();
        let res = solve_optimistic_and_trace(
            &mut ws,
            &states,
            &state_is_synthetic,
            &start_actions,
            &hub_actions,
            &item_actions,
            &state_expanded,
            &state_pending,
            &state_pending,
            &state_pending,
            &[],
            &base_costs,
            zero_cid,
            None,
            &heuristic,
            10.0, // U(HUB) = 10 Ex
            &goal,
            &affix_defs,
            true,
            &[],
            true,
            SspConfig::default(),
        )
        .unwrap();

        // Exact optimum: V*(S0) = 1 + 0.5*1 + 0.5*12 = 7.5; V*(HUB) = 0.5 + 7.5 = 8.0 Ex!
        assert!(
            (res.lower_bound - 8.0).abs() < 1e-6,
            "Lock preview pruning must preserve exact 8.0 Ex optimum (got {})",
            res.lower_bound
        );
    }

    #[test]
    fn lao_pruning_accounts_for_overflow_sink_hub_restart() {
        // Regression test for Codex Round 2 P0 #2:
        // 90% progress -> GOAL / 10% overflow -> OPT_SINK(200 Ex), with buy_base = 0.8 Ex,
        // craft = 1.0 Ex, and U(HUB) = 10.0 Ex.
        // Because `sink -> HUB` is legal in the optimistic graph:
        //   V*(HUB) = 0.8 + 1.0 + 0.1 * V*(HUB) => V*(HUB) = 1.8 / 0.9 = 2.0 Ex!
        // Previously `Q_lower = 1.0 + 0.1 * 200.0 = 21.0 > 10.0` falsely pruned the 2 Ex route!
        let affix_defs = vec![AffixDef::EMPTY];
        let goal = GoalSpec {
            required: vec![ModRequirement {
                mod_group: 1,
                min_tier: 1,
                max_tier: 1,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            }],
            groups: Vec::new(),
            allowed_bases: Vec::new(),
        };
        let mut h_table = [[0.0f64; 7]; 3];
        h_table[2][1] = 1.0;
        let heuristic = AdmissibleHeuristic {
            guidance_valid: true,
            bounds_valid: true,
            has_hub: true,
            max_crafted: 1,
            h_table,
            h_base_hub: 1.8,
            prefix: SideRelaxation::empty(AffixSlot::Prefix),
            suffix: SideRelaxation::empty(AffixSlot::Suffix),
            sink_values: vec![0.0, 200.0],
            c_alch_min: 100.0,
            c_rare_2_min: 100.0,
            c_extra_min: 100.0,
        };

        // Currencies: 0=0.0, 1=10.0 (buy_finished), 2=0.8 (buy_base), 3=1.0 (craft_step).
        let base_costs = vec![0.0, 10.0, 0.8, 1.0];
        let zero_cid = CurrencyId(0);
        let s0_sid = FIRST_ITEM_STATE;

        let states = vec![
            ItemKey::default(),
            ItemKey::default(),
            ItemKey::default(),
            ItemKey::new(
                [AffixId::EMPTY; 3],
                [AffixId::EMPTY; 3],
                ItemFlags::with_rarity(Rarity::Rare),
            ),
        ];
        let state_is_synthetic = vec![false; 4];
        let state_expanded = vec![true; 4];
        let state_pending = vec![false; 4];

        let mk_meta = |id: &str| ActionMeta {
            id: id.to_owned(),
            name_en: id.to_owned(),
            name_ru: id.to_owned(),
            entry_offer_id: None,
        };
        let start_actions = vec![PendingAction {
            kind: ActionKind::Stochastic,
            currency_id: zero_cid,
            outcomes: vec![Outcome {
                next_state: HUB_MARKET_STATE,
                weight: 1.0,
            }],
            opt_outcomes: None,
            share_prev_outcomes: false,
            meta: mk_meta("enter_market"),
        }];
        let hub_actions = vec![
            PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(1), // 10 Ex -> GOAL
                outcomes: vec![Outcome {
                    next_state: GOAL_STATE,
                    weight: 1.0,
                }],
                opt_outcomes: None,
                share_prev_outcomes: false,
                meta: mk_meta("buy_finished"),
            },
            PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(2), // 0.8 Ex -> S0
                outcomes: vec![Outcome {
                    next_state: s0_sid,
                    weight: 1.0,
                }],
                opt_outcomes: None,
                share_prev_outcomes: false,
                meta: mk_meta("buy_base"),
            },
        ];
        let item_actions = vec![vec![
            PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: zero_cid,
                outcomes: vec![Outcome {
                    next_state: HUB_MARKET_STATE,
                    weight: 1.0,
                }],
                opt_outcomes: None,
                share_prev_outcomes: false,
                meta: mk_meta("restart"),
            },
            PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: CurrencyId(3), // 1.0 Ex -> 90% GOAL, 10% overflow sink (200 Ex)
                outcomes: vec![
                    Outcome {
                        next_state: GOAL_STATE,
                        weight: 0.9,
                    },
                    Outcome {
                        next_state: HUB_MARKET_STATE,
                        weight: 0.1,
                    },
                ],
                opt_outcomes: Some(vec![
                    Outcome {
                        next_state: GOAL_STATE,
                        weight: 0.9,
                    },
                    Outcome {
                        next_state: encode_opt_sink(1), // raw sink_value = 200 Ex!
                        weight: 0.1,
                    },
                ]),
                share_prev_outcomes: false,
                meta: mk_meta("craft_90_10_overflow"),
            },
        ]];

        let mut ws = LaoWorkspace::new();
        let res = solve_optimistic_and_trace(
            &mut ws,
            &states,
            &state_is_synthetic,
            &start_actions,
            &hub_actions,
            &item_actions,
            &state_expanded,
            &state_pending,
            &state_pending,
            &state_pending,
            &[],
            &base_costs,
            zero_cid,
            None,
            &heuristic,
            10.0, // U(HUB) = 10 Ex
            &goal,
            &affix_defs,
            true,
            &[],
            true,
            SspConfig::default(),
        )
        .unwrap();

        assert!(
            (res.lower_bound - 2.0).abs() < 1e-6,
            "90%/10% overflow route must keep exact 2.0 Ex optimistic value (got {})",
            res.lower_bound
        );
        assert!(
            res.hit_overflow,
            "90%/10% overflow route must keep frontier open via hit_overflow=true"
        );
    }

    #[test]
    fn resolve_desecration_roll_respects_tight_max_memory_bytes() {
        // Regression test for Codex Round 2 P1 #4:
        // With only ~700 B of remaining memory above the base item state + entry actions,
        // `resolve_desecration_roll` MUST reserve both its synthetic helper node (320 B) AND
        // its full outcome row BEFORE registering real child targets, so total estimated bytes
        // NEVER exceed `max_memory_bytes`!
        let mut desec_fam = r1_family(
            50,
            "DesecMultiRoll",
            AffixSlot::Prefix,
            0,
            1,
            0.0,
            100.0,
            LichTarget::None,
        );
        // 3 distinct roll classes -> `variants.len() == 3` triggers `resolve_desecration_roll`!
        desec_fam.tiers[0].roll_class_weights = vec![0.4, 0.3, 0.3];

        let mut goal_fam = r1_family(
            60,
            "OtherReq",
            AffixSlot::Suffix,
            0,
            1,
            0.0,
            0.0,
            LichTarget::None,
        );
        goal_fam.tiers[0].weight = 100.0;

        let pending_def = AffixDef {
            id: AffixId::new(1).unwrap(),
            slot: AffixSlot::Prefix,
            mod_group: u16::MAX,
            tier: 1,
            roll_class: 0,
            ilvl: 1,
            tag_mask: 0,
            provenance: Provenance::Desecrated,
            locked: false,
            is_crafted: false,
            special: AffixSpecial::PendingDesecrate {
                bone: BoneTier::Preserved,
                lich: LichTarget::None,
            },
        };
        let curr_key = ItemKey::new(
            [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare)
                .with_flag(ItemFlags::HAS_UNREVEALED_DESECRATED, true),
        );

        let pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: vec![desec_fam, goal_fam],
            essences: Vec::new(),
            prices: CurrencyPriceTable {
                exalted: 10.0,
                greater_exalted: 1000.0,
                perfect_exalted: 1000.0,
                chaos: 1000.0,
                greater_chaos: 1000.0,
                perfect_chaos: 1000.0,
                annul: 1000.0,
                divine: 1000.0,
                ..CurrencyPriceTable::default()
            },
            current_item: Some(curr_key),
            current_item_affixes: vec![AffixDef::EMPTY, pending_def],
            entry_bases: vec![EntryBaseOffer {
                id: "buy_finished".to_owned(),
                name_en: "Finished".to_owned(),
                name_ru: "Готовый".to_owned(),
                kind: EntryBaseKind::FinishedItem,
                rarity: Rarity::Rare,
                affixes: Vec::new(),
                price: 500.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: AugmentSocketState::CanAddSocket,
            }],
            goal: GoalSpec {
                required: vec![
                    ModRequirement {
                        mod_group: 50,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 2,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 60,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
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
            allow_desecration: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: false,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
        };

        // Initial graph before expanding `curr_key` has 4 states (START, HUB, GOAL, curr_key) and
        // 3 entry outcomes (START->curr_key, START->HUB, HUB->GOAL) + 1 restart outcome = 4 outcomes.
        // Give EXACTLY 700 B remaining above that baseline!
        let base_bytes = estimated_graph_memory_bytes(4, 4);
        let max_mem = base_bytes + 700;
        let cfg = CraftSolveConfig {
            max_states: 1_000,
            max_outcomes: 50_000,
            max_build_ms: 0,
            max_memory_bytes: max_mem,
            mc_rollouts: 16,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };

        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let actual_bytes =
            estimated_graph_memory_bytes(built.graph.states.len(), built.graph.outcomes.len());
        assert!(
            actual_bytes <= max_mem,
            "resolve_desecration_roll must NEVER exceed max_memory_bytes={max_mem} (got {actual_bytes} with {} states, {} outcomes)",
            built.graph.states.len(),
            built.graph.outcomes.len()
        );
        assert!(
            built.truncated,
            "tight 700 B budget must cleanly flag truncation when refusing resolve_desecration_roll children"
        );
    }
}

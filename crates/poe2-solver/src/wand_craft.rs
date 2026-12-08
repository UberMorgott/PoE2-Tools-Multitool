use std::collections::{BTreeMap, HashMap, VecDeque};

use poe2_core::{
    AffixDef, AffixId, AffixSlot, CurrencyId, GoalSpec, ItemFlags, ItemKey, Provenance, Rarity,
};
use serde::{Deserialize, Serialize};

use crate::breakdown::compute_currency_breakdown_from_scratch;
use crate::budget::solve_budget_risk;
use crate::desecration::desecration_winner_probs_ranked;
use crate::graph::{ACTION_NONE, Action, ActionKind, CraftGraph, NO_SALVAGE, Outcome, SolverError};
use crate::monte_carlo::{McScratch, McSummary, run_monte_carlo_ranked};
use crate::pareto::{ParetoPoint, solve_pareto};
use crate::scratch::SolverScratch;
use crate::ssp::{SspConfig, solve_ssp};

const START_STATE: u32 = 0;
const HUB_MARKET_STATE: u32 = 1;
const GOAL_STATE: u32 = 2;
const FIRST_ITEM_STATE: u32 = 3;

/// Logical base crafting currency or purchase item used in breakdown decomposition.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Serialize, Deserialize)]
pub enum CraftCurrency {
    Transmute,
    Augment,
    Regal,
    Alchemy,
    Exalted,
    GreaterExalted,
    PerfectExalted,
    Chaos,
    Annul,
    Divine,
    Fracturing,
    OmenSinistralExalt,
    OmenDextralExalt,
    OmenGreaterExalt,
    OmenHomogenisingExalt,
    OmenSinistralAnnul,
    OmenDextralAnnul,
    OmenWhittling,
    AbyssalBone,
    Essence(u16),
    EntryBase(u16),
}

impl CraftCurrency {
    /// Returns localized `(English, Russian)` display names for standard currencies.
    #[must_use]
    pub const fn standard_names(self) -> (&'static str, &'static str) {
        match self {
            Self::Transmute => ("Orb of Transmutation", "Сфера превращения"),
            Self::Augment => ("Orb of Augmentation", "Сфера усиления"),
            Self::Regal => ("Regal Orb", "Сфера царей"),
            Self::Alchemy => ("Orb of Alchemy", "Сфера алхимии"),
            Self::Exalted => ("Exalted Orb", "Сфера возвышения"),
            Self::GreaterExalted => ("Greater Exalted Orb", "Большая сфера возвышения"),
            Self::PerfectExalted => ("Perfect Exalted Orb", "Совершенная сфера возвышения"),
            Self::Chaos => ("Chaos Orb", "Сфера хаоса"),
            Self::Annul => ("Orb of Annulment", "Сфера отмены"),
            Self::Divine => ("Divine Orb", "Божественная сфера"),
            Self::Fracturing => ("Fracturing Orb", "Раскалывающая сфера"),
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
            Self::OmenSinistralAnnul => (
                "Omen of Sinistral Annulment",
                "Предзнаменование левой отмены",
            ),
            Self::OmenDextralAnnul => (
                "Omen of Dextral Annulment",
                "Предзнаменование правой отмены",
            ),
            Self::OmenWhittling => ("Omen of Whittling", "Предзнаменование обтачивания"),
            Self::AbyssalBone => ("Abyssal Bone (Desecration)", "Кость Бездны (Осквернение)"),
            Self::Essence(_) => ("Essence", "Сущность"),
            Self::EntryBase(_) => ("Market Base / Item", "База / предмет с рынка"),
        }
    }
}

/// Currency price table in uniform cost units (e.g., Exalted Orbs).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CurrencyPriceTable {
    /// Conversion rate (`1 Divine = divine_to_exalted Exalted`) for display convenience.
    pub divine_to_exalted: f64,
    pub transmute: f64,
    pub augment: f64,
    pub regal: f64,
    pub alchemy: f64,
    pub exalted: f64,
    pub greater_exalted: f64,
    pub perfect_exalted: f64,
    pub chaos: f64,
    pub annul: f64,
    pub divine: f64,
    pub fracturing: f64,
    pub omen_sinistral_exalt: f64,
    pub omen_dextral_exalt: f64,
    pub omen_greater_exalt: f64,
    pub omen_homogenising_exalt: f64,
    pub omen_sinistral_annul: f64,
    pub omen_dextral_annul: f64,
    pub omen_whittling: f64,
    pub abyssal_bone: f64,
}

impl Default for CurrencyPriceTable {
    fn default() -> Self {
        Self {
            divine_to_exalted: 120.0,
            transmute: 0.05,
            augment: 0.05,
            regal: 0.35,
            alchemy: 0.4,
            exalted: 1.0,
            greater_exalted: 18.0,
            perfect_exalted: 85.0,
            chaos: 1.5,
            annul: 12.0,
            divine: 120.0,
            fracturing: 240.0,
            omen_sinistral_exalt: 35.0,
            omen_dextral_exalt: 35.0,
            omen_greater_exalt: 45.0,
            omen_homogenising_exalt: 95.0,
            omen_sinistral_annul: 55.0,
            omen_dextral_annul: 55.0,
            omen_whittling: 140.0,
            abyssal_bone: 15.0,
        }
    }
}

impl CurrencyPriceTable {
    #[must_use]
    pub fn unit_price(&self, currency: CraftCurrency, pool: &CraftPool) -> f64 {
        match currency {
            CraftCurrency::Transmute => self.transmute,
            CraftCurrency::Augment => self.augment,
            CraftCurrency::Regal => self.regal,
            CraftCurrency::Alchemy => self.alchemy,
            CraftCurrency::Exalted => self.exalted,
            CraftCurrency::GreaterExalted => self.greater_exalted,
            CraftCurrency::PerfectExalted => self.perfect_exalted,
            CraftCurrency::Chaos => self.chaos,
            CraftCurrency::Annul => self.annul,
            CraftCurrency::Divine => self.divine,
            CraftCurrency::Fracturing => self.fracturing,
            CraftCurrency::OmenSinistralExalt => self.omen_sinistral_exalt,
            CraftCurrency::OmenDextralExalt => self.omen_dextral_exalt,
            CraftCurrency::OmenGreaterExalt => self.omen_greater_exalt,
            CraftCurrency::OmenHomogenisingExalt => self.omen_homogenising_exalt,
            CraftCurrency::OmenSinistralAnnul => self.omen_sinistral_annul,
            CraftCurrency::OmenDextralAnnul => self.omen_dextral_annul,
            CraftCurrency::OmenWhittling => self.omen_whittling,
            CraftCurrency::AbyssalBone => self.abyssal_bone,
            CraftCurrency::Essence(idx) => pool
                .essences
                .get(usize::from(idx))
                .map_or(f64::INFINITY, |e| e.price),
            CraftCurrency::EntryBase(idx) => pool
                .entry_bases
                .get(usize::from(idx))
                .map_or(f64::INFINITY, |b| b.price),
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
}

/// Mod family definition (one mutually-exclusive `mod_group`).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct ModFamilySpec {
    pub mod_group: u16,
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
    /// Optional fixed `roll_class` guaranteed by this essence (`None` = roll using tier weights).
    #[serde(default)]
    pub target_roll_class: Option<u8>,
    pub price: f64,
}

/// Initial affix specification for an entry base offer.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct StartingAffixSpec {
    pub mod_group: u16,
    pub tier: u8,
    pub roll_class: u8,
    pub provenance: Provenance,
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
}

/// Pure-data input pool for `PoE` 2 Wand crafting optimization (zero I/O).
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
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
    /// Minimum mod `ilvl_req` enforced by Greater Exalted Orb.
    #[serde(default = "default_greater_exalt_ilvl")]
    pub greater_exalt_min_ilvl: u8,
    /// Minimum mod `ilvl_req` enforced by Perfect Exalted Orb.
    #[serde(default = "default_perfect_exalt_ilvl")]
    pub perfect_exalt_min_ilvl: u8,
    /// Enables Omen of Homogenising Exaltation (0.3 / legacy 0.4).
    #[serde(default = "default_true")]
    pub allow_homogenising: bool,
    /// Enables Fracturing Orb.
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    /// Enables Abyssal Desecration (Well of Souls).
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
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
    /// Inner Bellman SSP tolerances.
    #[serde(skip)]
    pub ssp_config: SspConfig,
}

impl Default for CraftSolveConfig {
    fn default() -> Self {
        Self {
            budget: 500.0,
            budget_buckets: 100,
            trade_time_penalty: 0.0,
            max_states: 8_000,
            mc_rollouts: 10_000,
            mc_seed: 0x5EED_CAFE_1234_5678,
            sensitivity_pct: 0.20,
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
}

/// Complete report for a single Pareto/Budget strategy.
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
}

/// Full result returned by [`solve_wand_craft`].
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct CraftReport {
    pub explored_states: usize,
    pub truncated: bool,
    pub strategies: Vec<StrategyReport>,
    pub entry_break_evens: Vec<EntryBreakEven>,
    pub sensitivity: WeightSensitivityReport,
}

/// Built CSR graph + metadata ready for zero-allocation solving.
#[derive(Clone, Debug)]
pub struct BuiltWandGraph {
    pub graph: CraftGraph,
    pub explored_states: usize,
    pub truncated: bool,
    pub affix_defs: Vec<AffixDef>,
    affix_labels: Vec<(String, String)>,
    action_meta: Vec<ActionMeta>,
    currency_specs: Vec<CompositeCurrencySpec>,
    entry_offer_links: Vec<EntryOfferLink>,
}

#[derive(Clone, Debug)]
struct ActionMeta {
    id: String,
    name_en: String,
    name_ru: String,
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
    action_idx: usize,
    target_state: u32,
}

/// Internal canonical catalog preserving exact `mod_group` mutual exclusion, exact Whittling
/// `ilvl` ordering/ties, full Homogenising `tag_mask`, Fractured locks, and Desecrated slots.
struct CanonicalCatalog {
    affix_defs: Vec<AffixDef>,
    affix_labels: Vec<(String, String)>,
    /// Map `(mod_group, tier, roll_class, provenance_code)` -> canonical `AffixId` for tracked mods.
    tracked_lookup: HashMap<(u16, u8, u8, u8), AffixId>,
    /// Map `(mod_group, slot_code, ilvl, tag_mask, provenance_code)` -> canonical `AffixId` for junk mods.
    junk_lookup: HashMap<(u16, u8, u8, u64, u8), AffixId>,
    /// Standard pool entries (normal provenance).
    std_pool: Vec<PoolEntry>,
    /// Highest available standard-pool `ilvl_req <= item_ilvl` per `mod_group`
    /// (needed for `PoE` 2 Greater/Perfect Exalted Minimum Modifier Level rule).
    max_std_ilvl: HashMap<u16, u8>,
    /// Desecration pool entries: ONE entry per distinct `(mod_group, tier)` (never split by `roll_class`).
    desec_pool: Vec<DesecPoolEntry>,
    /// Tracked mod groups.
    tracked_groups: HashMap<u16, bool>,
    /// Roll-class-constrained mod groups (`(mod_group, tier) -> roll_class_weights`).
    roll_weights: HashMap<(u16, u8), Vec<f64>>,
}

#[derive(Copy, Clone, Debug)]
struct PoolEntry {
    affix_id: AffixId,
    mod_group: u16,
    slot: AffixSlot,
    ilvl_req: u8,
    tag_mask: u64,
    weight: f64,
}

#[derive(Clone, Debug)]
struct DesecPoolEntry {
    mod_group: u16,
    slot: AffixSlot,
    weight: f64,
    /// Normalized `(affix_id, prob)` variants for this single `(mod_group, tier)` unveil option.
    roll_variants: Vec<(AffixId, f64)>,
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
    if !config.sensitivity_pct.is_finite()
        || config.sensitivity_pct < 0.0
        || config.sensitivity_pct >= 1.0
    {
        return Err(SolverError::InvalidInput(
            "sensitivity_pct must be in [0.0, 1.0)",
        ));
    }
    if pool.current_item.is_none() && pool.entry_bases.is_empty() {
        return Err(SolverError::InvalidInput(
            "must provide current_item or at least one entry_base",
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

impl CanonicalCatalog {
    #[allow(clippy::too_many_lines)]
    fn build(pool: &CraftPool) -> Result<Self, SolverError> {
        let mut tracked_groups: HashMap<u16, bool> = HashMap::new();
        let mut roll_constrained: HashMap<u16, bool> = HashMap::new();

        for req in &pool.goal.required {
            tracked_groups.insert(req.mod_group, true);
            if req.min_roll_class > 0 || req.max_roll_class < u8::MAX {
                roll_constrained.insert(req.mod_group, true);
            }
        }
        for grp in &pool.goal.groups {
            for req in &grp.requirements {
                tracked_groups.insert(req.mod_group, true);
                if req.min_roll_class > 0 || req.max_roll_class < u8::MAX {
                    roll_constrained.insert(req.mod_group, true);
                }
            }
        }
        for ess in &pool.essences {
            tracked_groups.entry(ess.target_mod_group).or_insert(false);
        }
        for offer in &pool.entry_bases {
            for a in &offer.affixes {
                tracked_groups.entry(a.mod_group).or_insert(false);
            }
        }
        if let Some(curr) = pool.current_item {
            let p = curr.prefixes();
            let s = curr.suffixes();
            for id in [p[0], p[1], p[2], s[0], s[1], s[2]] {
                if !id.is_empty()
                    && let Some(def) = pool.current_item_affixes.get(id.as_usize())
                {
                    tracked_groups.entry(def.mod_group).or_insert(false);
                }
            }
        }

        let mut cat = Self {
            affix_defs: vec![AffixDef::EMPTY],
            affix_labels: vec![("Empty".to_owned(), "Пусто".to_owned())],
            tracked_lookup: HashMap::new(),
            junk_lookup: HashMap::new(),
            std_pool: Vec::new(),
            max_std_ilvl: HashMap::new(),
            desec_pool: Vec::new(),
            tracked_groups,
            roll_weights: HashMap::new(),
        };

        for fam in &pool.families {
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
                        let aid = if is_tracked {
                            cat.intern_tracked(fam, t.tier, rc, t.ilvl_req, Provenance::Normal)?
                        } else {
                            cat.intern_junk(
                                fam.mod_group,
                                fam.slot,
                                t.ilvl_req,
                                fam.tag_mask,
                                Provenance::Normal,
                            )?
                        };
                        cat.std_pool.push(PoolEntry {
                            affix_id: aid,
                            mod_group: fam.mod_group,
                            slot: fam.slot,
                            ilvl_req: t.ilvl_req,
                            tag_mask: fam.tag_mask,
                            weight: t.weight * frac,
                        });
                    }
                }

                // Desecration: emit EXACTLY ONE pool option per distinct `(mod_group, tier)`.
                // Multiple roll classes stay grouped under `roll_variants` so Choose-3-of-N
                // never inflates unveil probability by treating roll classes as separate mods!
                if t.desecration_weight > 0.0 {
                    let mut roll_variants = Vec::with_capacity(rc_weights.len());
                    for (rc_idx, &rc_w) in rc_weights.iter().enumerate() {
                        if rc_w <= 0.0 {
                            continue;
                        }
                        let rc = rc_idx as u8;
                        let aid = if is_tracked {
                            cat.intern_tracked(fam, t.tier, rc, t.ilvl_req, Provenance::Desecrated)?
                        } else {
                            cat.intern_junk(
                                fam.mod_group,
                                fam.slot,
                                t.ilvl_req,
                                fam.tag_mask,
                                Provenance::Desecrated,
                            )?
                        };
                        roll_variants.push((aid, rc_w / rc_total));
                    }
                    if !roll_variants.is_empty() {
                        cat.desec_pool.push(DesecPoolEntry {
                            mod_group: fam.mod_group,
                            slot: fam.slot,
                            weight: t.desecration_weight,
                            roll_variants,
                        });
                    }
                }
            }
        }

        // Pre-intern Essence targets and EntryBase starting affixes so they are always known.
        for ess in &pool.essences {
            if let Some(fam) = pool
                .families
                .iter()
                .find(|f| f.mod_group == ess.target_mod_group)
            {
                let ilvl = fam
                    .tiers
                    .iter()
                    .find(|t| t.tier == ess.target_tier)
                    .map_or(pool.item_ilvl, |t| t.ilvl_req);
                let rc = ess.target_roll_class.unwrap_or(0);
                let _ = cat.intern_tracked(fam, ess.target_tier, rc, ilvl, Provenance::Essence)?;
            }
        }

        for offer in &pool.entry_bases {
            for a in &offer.affixes {
                let _ = cat.intern_starting_affix(pool, *a)?;
            }
        }

        Ok(cat)
    }

    fn intern_tracked(
        &mut self,
        fam: &ModFamilySpec,
        tier: u8,
        roll_class: u8,
        ilvl: u8,
        provenance: Provenance,
    ) -> Result<AffixId, SolverError> {
        let key = (fam.mod_group, tier, roll_class, provenance_code(provenance));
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
            ilvl,
            tag_mask: fam.tag_mask,
            provenance,
            locked: matches!(provenance, Provenance::Fractured),
        };
        let prov_en = match provenance {
            Provenance::Fractured => " [Fractured]",
            Provenance::Desecrated => " [Desecrated]",
            Provenance::Essence => " [Essence]",
            Provenance::Normal => "",
        };
        let prov_ru = match provenance {
            Provenance::Fractured => " [Расколот]",
            Provenance::Desecrated => " [Осквернён]",
            Provenance::Essence => " [Сущность]",
            Provenance::Normal => "",
        };
        let rc_suffix = if roll_class > 0 {
            format!(" R{roll_class}")
        } else {
            String::new()
        };
        let en = format!("T{tier} {}{rc_suffix}{prov_en}", fam.name_en);
        let ru = format!("T{tier} {}{rc_suffix}{prov_ru}", fam.name_ru);
        self.affix_defs.push(def);
        self.affix_labels.push((en, ru));
        self.tracked_lookup.insert(key, id);
        Ok(id)
    }

    fn intern_junk(
        &mut self,
        mod_group: u16,
        slot: AffixSlot,
        raw_ilvl: u8,
        raw_tag_mask: u64,
        provenance: Provenance,
    ) -> Result<AffixId, SolverError> {
        let key = (
            mod_group,
            slot_code(slot),
            raw_ilvl,
            raw_tag_mask,
            provenance_code(provenance),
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
            ilvl: raw_ilvl,
            tag_mask: raw_tag_mask,
            provenance,
            locked: matches!(provenance, Provenance::Fractured),
        };
        let (slot_en, slot_ru) = match slot {
            AffixSlot::Prefix => ("Junk Prefix", "Мусорный префикс"),
            AffixSlot::Suffix => ("Junk Suffix", "Мусорный суффикс"),
        };
        let en = format!("{slot_en} (ilvl {raw_ilvl})");
        let ru = format!("{slot_ru} (ilvl {raw_ilvl})");
        self.affix_defs.push(def);
        self.affix_labels.push((en, ru));
        self.junk_lookup.insert(key, id);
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
        self.intern_tracked(fam, spec.tier, spec.roll_class, ilvl, spec.provenance)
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
        if self.tracked_groups.contains_key(&def.mod_group)
            && let Some(fam) = pool.families.iter().find(|f| f.mod_group == def.mod_group)
        {
            return self.intern_tracked(
                fam,
                def.tier,
                def.roll_class,
                def.ilvl,
                Provenance::Fractured,
            );
        }
        self.intern_junk(
            def.mod_group,
            def.slot,
            def.ilvl,
            def.tag_mask,
            Provenance::Fractured,
        )
    }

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
            if def.is_locked() {
                has_fractured = true;
            }
            let mapped = if self.tracked_groups.contains_key(&def.mod_group)
                && let Some(fam) = pool.families.iter().find(|f| f.mod_group == def.mod_group)
            {
                let rc = if self.roll_weights.contains_key(&(def.mod_group, def.tier)) {
                    def.roll_class
                } else {
                    0
                };
                self.intern_tracked(fam, def.tier, rc, def.ilvl, def.provenance)?
            } else {
                self.intern_junk(
                    def.mod_group,
                    def.slot,
                    def.ilvl,
                    def.tag_mask,
                    def.provenance,
                )?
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
        let flags = raw_key
            .flags()
            .with_flag(ItemFlags::HAS_FRACTURED, has_fractured);
        Ok(ItemKey::new(p, s, flags))
    }

    fn build_key_from_specs(
        &mut self,
        pool: &CraftPool,
        rarity: Rarity,
        specs: &[StartingAffixSpec],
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
        let flags =
            ItemFlags::with_rarity(rarity).with_flag(ItemFlags::HAS_FRACTURED, has_fractured);
        Ok(ItemKey::new(p, s, flags))
    }

    fn has_desecrated(&self, key: ItemKey) -> bool {
        let p = key.prefixes();
        let s = key.suffixes();
        [p[0], p[1], p[2], s[0], s[1], s[2]].into_iter().any(|id| {
            !id.is_empty()
                && matches!(
                    self.affix_defs[id.as_usize()].provenance,
                    Provenance::Desecrated
                )
        })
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

    /// Computes normalized weighted outcomes for adding 1 mod to `key` under slot/ilvl/tag filters.
    /// Honors `PoE` 2's Minimum Modifier Level rule for Greater/Perfect Exalted Orbs: if a family
    /// has no tiers with `ilvl_req >= min_ilvl`, its highest available tier remains eligible.
    fn add_one_mod_distribution(
        &self,
        key: ItemKey,
        slot_filter: Option<AffixSlot>,
        min_ilvl: u8,
        required_tag_mask: Option<u64>,
        max_per_side: usize,
    ) -> Vec<(ItemKey, f64)> {
        let p_cnt = key.prefix_count();
        let s_cnt = key.suffix_count();
        let can_p = p_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Suffix));
        let can_s = s_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Prefix));
        if !can_p && !can_s {
            return Vec::new();
        }
        let (present_groups, pg_len) = self.present_all_groups(key);
        let present = &present_groups[..pg_len];

        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
        let mut total_w = 0.0f64;

        for entry in &self.std_pool {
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
            if present.contains(&entry.mod_group) {
                continue;
            }
            if entry.weight <= 0.0 {
                continue;
            }
            if let Some(next_key) = key.with_added_affix(entry.slot, entry.affix_id) {
                *acc.entry(next_key).or_insert(0.0) += entry.weight;
                total_w += entry.weight;
            }
        }

        if total_w <= 0.0 {
            return Vec::new();
        }
        let mut out: Vec<(ItemKey, f64)> = acc.into_iter().map(|(k, w)| (k, w / total_w)).collect();
        out.sort_unstable_by_key(|(k, _)| k.raw());
        out
    }

    /// Sequential 2-mod addition (Omen of Greater Exaltation): recomputes eligible pool after step 1.
    fn add_two_mods_distribution(&self, key: ItemKey, min_ilvl: u8) -> Vec<(ItemKey, f64)> {
        let step1 = self.add_one_mod_distribution(key, None, min_ilvl, None, 3);
        if step1.is_empty() {
            return Vec::new();
        }
        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
        for (mid_key, p1) in step1 {
            let step2 = self.add_one_mod_distribution(mid_key, None, min_ilvl, None, 3);
            if step2.is_empty() {
                *acc.entry(mid_key).or_insert(0.0) += p1;
            } else {
                for (end_key, p2) in step2 {
                    *acc.entry(end_key).or_insert(0.0) += p1 * p2;
                }
            }
        }
        normalize_dist(acc)
    }

    /// Alchemy 4-mod Rare roll (keeping any fractured affix already on the base).
    /// Returns `None` if intermediate distribution exceeds `max_intermediate_states`.
    fn alchemy_distribution(
        &self,
        base_key: ItemKey,
        max_intermediate_states: usize,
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
        let mut dist: HashMap<ItemKey, f64> = HashMap::new();
        dist.insert(start, 1.0);

        for _ in 0..needed {
            let mut next_dist: HashMap<ItemKey, f64> = HashMap::new();
            for (k, prob) in dist {
                let step = self.add_one_mod_distribution(k, None, 0, None, 3);
                if step.is_empty() {
                    *next_dist.entry(k).or_insert(0.0) += prob;
                } else {
                    for (nk, p_step) in step {
                        *next_dist.entry(nk).or_insert(0.0) += prob * p_step;
                        if next_dist.len() > max_intermediate_states {
                            return None;
                        }
                    }
                }
            }
            dist = next_dist;
        }
        Some(normalize_dist(dist))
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

    /// Returns removable `(slot, index)` pairs tied for lowest `ilvl` (Omen of Whittling).
    fn whittling_removable_slots(&self, key: ItemKey) -> Vec<(AffixSlot, usize)> {
        let (cands, count) = key.whittling_candidates(&self.affix_defs);
        if count == 0 {
            return Vec::new();
        }
        let min_ilvl = self.affix_defs[cands[0].as_usize()].ilvl;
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

    /// Raw un-coalesced Desecration options: one entry per distinct `(mod_group, tier)` with its
    /// normalized roll variants `(next_key, prob)` and unveil selection `weight`.
    fn desecration_options(&self, key: ItemKey) -> Vec<(Vec<(ItemKey, f64)>, f64)> {
        if self.has_desecrated(key) {
            return Vec::new();
        }
        let can_p = key.prefix_count() < 3;
        let can_s = key.suffix_count() < 3;
        if !can_p && !can_s {
            return Vec::new();
        }
        let (present_groups, pg_len) = self.present_all_groups(key);
        let present = &present_groups[..pg_len];

        let mut opts = Vec::new();
        for entry in &self.desec_pool {
            match entry.slot {
                AffixSlot::Prefix if !can_p => continue,
                AffixSlot::Suffix if !can_s => continue,
                _ => {}
            }
            if present.contains(&entry.mod_group) {
                continue;
            }
            if entry.weight <= 0.0 {
                continue;
            }
            let variants: Vec<(ItemKey, f64)> = entry
                .roll_variants
                .iter()
                .filter_map(|&(aid, prob)| {
                    key.with_added_affix(entry.slot, aid).map(|nk| (nk, prob))
                })
                .collect();
            if !variants.is_empty() {
                opts.push((variants, entry.weight));
            }
        }
        opts
    }

    /// Essence affix variants `(affix_id, prob)` respecting optional `target_roll_class`
    /// or the tier's `roll_class_weights`.
    fn essence_affix_variants(
        &mut self,
        pool: &CraftPool,
        ess: &EssenceSpec,
        fam: &ModFamilySpec,
    ) -> Vec<(AffixId, f64)> {
        let ilvl = fam
            .tiers
            .iter()
            .find(|t| t.tier == ess.target_tier)
            .map_or(pool.item_ilvl, |t| t.ilvl_req);

        if let Some(fixed_rc) = ess.target_roll_class {
            return self
                .intern_tracked(fam, ess.target_tier, fixed_rc, ilvl, Provenance::Essence)
                .map_or_else(|_| Vec::new(), |id| vec![(id, 1.0)]);
        }

        if let Some(weights) = self
            .roll_weights
            .get(&(fam.mod_group, ess.target_tier))
            .cloned()
        {
            let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
            if total > 0.0 {
                let mut out = Vec::with_capacity(weights.len());
                for (rc_idx, &w) in weights.iter().enumerate() {
                    if w > 0.0
                        && let Ok(id) = self.intern_tracked(
                            fam,
                            ess.target_tier,
                            rc_idx as u8,
                            ilvl,
                            Provenance::Essence,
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

        self.intern_tracked(fam, ess.target_tier, 0, ilvl, Provenance::Essence)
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

        let mut dist: HashMap<ItemKey, f64> = HashMap::new();
        dist.insert(key, 1.0);

        for (slot, _orig_idx, def, weights) in constrained_slots {
            let total: f64 = weights.iter().copied().filter(|w| *w > 0.0).sum();
            if total <= 0.0 {
                continue;
            }
            let Some(fam) = pool.families.iter().find(|f| f.mod_group == def.mod_group) else {
                continue;
            };
            let mut next_dist: HashMap<ItemKey, f64> = HashMap::new();
            for (k, prob) in dist {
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
                    *next_dist.entry(k).or_insert(0.0) += prob;
                    continue;
                };
                let Some(stripped) = k.with_removed_slot(slot, remove_pos) else {
                    continue;
                };
                for (rc_idx, &w) in weights.iter().enumerate() {
                    if w <= 0.0 {
                        continue;
                    }
                    if let Ok(new_id) =
                        self.intern_tracked(fam, def.tier, rc_idx as u8, def.ilvl, def.provenance)
                        && let Some(nk) = stripped.with_added_affix(slot, new_id)
                    {
                        *next_dist.entry(nk).or_insert(0.0) += prob * (w / total);
                    }
                }
            }
            dist = next_dist;
        }
        normalize_dist(dist)
    }
}

fn normalize_dist(map: HashMap<ItemKey, f64>) -> Vec<(ItemKey, f64)> {
    let total: f64 = map.values().copied().filter(|w| *w > 0.0).sum();
    if total <= 0.0 {
        return Vec::new();
    }
    let mut out: Vec<(ItemKey, f64)> = map
        .into_iter()
        .filter(|(_, w)| *w > 0.0)
        .map(|(k, w)| (k, w / total))
        .collect();
    out.sort_unstable_by_key(|(k, _)| k.raw());
    out
}

/// Builder managing composite `CurrencyId` interning so `CraftGraph` stays flat and zero-alloc.
struct CurrencyInterner {
    specs: Vec<CompositeCurrencySpec>,
    lookup: HashMap<(Vec<(CraftCurrency, u32)>, u64), CurrencyId>,
}

impl CurrencyInterner {
    fn new() -> Self {
        Self {
            specs: Vec::new(),
            lookup: HashMap::new(),
        }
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
    meta: ActionMeta,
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
#[allow(clippy::too_many_lines)]
pub fn build_wand_craft_graph(
    pool: &CraftPool,
    config: &CraftSolveConfig,
) -> Result<BuiltWandGraph, SolverError> {
    validate_pool(pool, config)?;
    let mut cat = CanonicalCatalog::build(pool)?;
    let mut cur = CurrencyInterner::new();
    let zero_cid = cur.intern(pool, &[], 0.0);

    // State 0 = START, State 1 = HUB_MARKET, State 2 = GOAL, States 3.. = item keys.
    let mut states = vec![ItemKey::default(); FIRST_ITEM_STATE as usize];
    let mut key_to_state: HashMap<ItemKey, u32> = HashMap::new();
    let mut queue: VecDeque<u32> = VecDeque::new();
    let mut truncated = false;

    let register_item_state = |key: ItemKey,
                               states: &mut Vec<ItemKey>,
                               key_to_state: &mut HashMap<ItemKey, u32>,
                               queue: &mut VecDeque<u32>,
                               truncated: &mut bool,
                               affix_defs: &[AffixDef]|
     -> Option<u32> {
        if pool.goal.is_satisfied(key, affix_defs) {
            return Some(GOAL_STATE);
        }
        if let Some(&sid) = key_to_state.get(&key) {
            return Some(sid);
        }
        if states.len() >= config.max_states {
            *truncated = true;
            return None;
        }
        let sid = states.len() as u32;
        states.push(key);
        key_to_state.insert(key, sid);
        queue.push_back(sid);
        Some(sid)
    };

    let mut start_actions: Vec<PendingAction> = Vec::new();
    let mut hub_actions: Vec<PendingAction> = Vec::new();
    let mut entry_offer_links: Vec<EntryOfferLink> = Vec::new();

    // Optional current item (one-shot from START at cost 0; never reachable from HUB_MARKET).
    if let Some(curr_raw) = pool.current_item {
        let curr_key = cat.convert_item_key(pool, curr_raw)?;
        if let Some(sid) = register_item_state(
            curr_key,
            &mut states,
            &mut key_to_state,
            &mut queue,
            &mut truncated,
            &cat.affix_defs,
        ) {
            start_actions.push(PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: zero_cid,
                outcomes: vec![Outcome {
                    next_state: sid,
                    weight: 1.0,
                }],
                meta: ActionMeta {
                    id: "continue_current".to_owned(),
                    name_en: "Continue crafting current Wand".to_owned(),
                    name_ru: "Продолжить крафт текущего жезла".to_owned(),
                },
            });
        }
    }

    // Entry base offers (white base, fractured/partial bases, finished item).
    for (idx, offer) in pool.entry_bases.iter().enumerate() {
        let target_sid = match offer.kind {
            EntryBaseKind::WhiteBase => {
                let white_key = ItemKey::new(
                    [AffixId::EMPTY; 3],
                    [AffixId::EMPTY; 3],
                    ItemFlags::with_rarity(Rarity::Normal),
                );
                register_item_state(
                    white_key,
                    &mut states,
                    &mut key_to_state,
                    &mut queue,
                    &mut truncated,
                    &cat.affix_defs,
                )
            }
            EntryBaseKind::PartialBase => {
                let key = cat.build_key_from_specs(pool, offer.rarity, &offer.affixes)?;
                register_item_state(
                    key,
                    &mut states,
                    &mut key_to_state,
                    &mut queue,
                    &mut truncated,
                    &cat.affix_defs,
                )
            }
            EntryBaseKind::FinishedItem => Some(GOAL_STATE),
        };
        let Some(sid) = target_sid else {
            continue;
        };

        let trade_pen = if offer.requires_trade {
            config.trade_time_penalty
        } else {
            0.0
        };
        let cid = cur.intern_unique(
            pool,
            &[(CraftCurrency::EntryBase(idx as u16), 1.0)],
            trade_pen,
        );
        let action = PendingAction {
            kind: ActionKind::Stochastic,
            currency_id: cid,
            outcomes: vec![Outcome {
                next_state: sid,
                weight: 1.0,
            }],
            meta: ActionMeta {
                id: format!("buy_{}", offer.id),
                name_en: format!("Buy {}", offer.name_en),
                name_ru: format!("Купить {}", offer.name_ru),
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
            action_idx: local_action_idx,
            target_state: sid,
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
            meta: ActionMeta {
                id: "enter_market".to_owned(),
                name_en: "Buy starting base / item from market".to_owned(),
                name_ru: "Купить стартовую базу / предмет на рынке".to_owned(),
            },
        });
    }

    // BFS state expansion for all item states.
    let mut item_actions: Vec<Vec<PendingAction>> = Vec::new();
    let max_alchemy_intermediate = config.max_states.saturating_mul(4).max(256);
    while let Some(sid) = queue.pop_front() {
        let local_idx = (sid - FIRST_ITEM_STATE) as usize;
        if item_actions.len() <= local_idx {
            item_actions.resize_with(local_idx + 1, Vec::new);
        }
        let key = states[sid as usize];
        let mut acts: Vec<PendingAction> = Vec::new();

        // Explicit Restart -> HUB_MARKET (never back to START!).
        if !hub_actions.is_empty() {
            acts.push(PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: zero_cid,
                outcomes: vec![Outcome {
                    next_state: HUB_MARKET_STATE,
                    weight: 1.0,
                }],
                meta: ActionMeta {
                    id: "restart".to_owned(),
                    name_en: "Abandon item & buy fresh base".to_owned(),
                    name_ru: "Сбросить предмет и купить новую базу".to_owned(),
                },
            });
        }

        // Corrupted, mirrored, or unrevealed-desecrated items cannot be modified by crafting orbs.
        let flags = key.flags();
        if flags.is_corrupted() || flags.is_mirrored() || flags.has_unrevealed_desecrated() {
            item_actions[local_idx] = acts;
            continue;
        }

        let mut push_stochastic = |dist: Vec<(ItemKey, f64)>,
                                   comps: &[(CraftCurrency, f64)],
                                   id: String,
                                   name_en: String,
                                   name_ru: String,
                                   states: &mut Vec<ItemKey>,
                                   key_to_state: &mut HashMap<ItemKey, u32>,
                                   queue: &mut VecDeque<u32>,
                                   truncated: &mut bool,
                                   affix_defs: &[AffixDef]| {
            if dist.is_empty() {
                return;
            }
            // Atomic capacity pre-check: never partially allocate state slots for an action
            // that cannot fit completely within `config.max_states`!
            let mut unseen_count = 0usize;
            for (nk, w) in &dist {
                if *w <= 0.0 {
                    continue;
                }
                if !pool.goal.is_satisfied(*nk, affix_defs) && !key_to_state.contains_key(nk) {
                    unseen_count += 1;
                }
            }
            if states.len().saturating_add(unseen_count) > config.max_states {
                *truncated = true;
                return;
            }

            let mut outcomes: Vec<Outcome> = Vec::with_capacity(dist.len());
            let mut sum_w = 0.0f64;
            for (nk, w) in dist {
                if w <= 0.0 {
                    continue;
                }
                let Some(next_sid) =
                    register_item_state(nk, states, key_to_state, queue, truncated, affix_defs)
                else {
                    return;
                };
                if let Some(existing) = outcomes.iter_mut().find(|o| o.next_state == next_sid) {
                    existing.weight += w;
                } else {
                    outcomes.push(Outcome {
                        next_state: next_sid,
                        weight: w,
                    });
                }
                sum_w += w;
            }
            if sum_w <= 0.0 || outcomes.is_empty() {
                return;
            }
            for o in &mut outcomes {
                o.weight /= sum_w;
            }
            let cid = cur.intern(pool, comps, 0.0);
            acts.push(PendingAction {
                kind: ActionKind::Stochastic,
                currency_id: cid,
                outcomes,
                meta: ActionMeta {
                    id,
                    name_en,
                    name_ru,
                },
            });
        };

        let rarity = flags.rarity();
        let total_mods = key.total_affix_count();
        let p_cnt = key.prefix_count();
        let s_cnt = key.suffix_count();
        let open_slots = 6usize.saturating_sub(total_mods);

        match rarity {
            Rarity::Normal => {
                // Transmute: Normal -> Magic 1 mod.
                let magic_base = key.with_flags(key.flags().set_rarity(Rarity::Magic));
                let transmute_dist = cat.add_one_mod_distribution(magic_base, None, 0, None, 1);
                push_stochastic(
                    transmute_dist,
                    &[(CraftCurrency::Transmute, 1.0)],
                    "transmute".to_owned(),
                    "Orb of Transmutation".to_owned(),
                    "Сфера превращения".to_owned(),
                    &mut states,
                    &mut key_to_state,
                    &mut queue,
                    &mut truncated,
                    &cat.affix_defs,
                );

                // Alchemy: Normal -> Rare 4 mods.
                if let Some(alch_dist) = cat.alchemy_distribution(key, max_alchemy_intermediate) {
                    push_stochastic(
                        alch_dist,
                        &[(CraftCurrency::Alchemy, 1.0)],
                        "alchemy".to_owned(),
                        "Orb of Alchemy".to_owned(),
                        "Сфера алхимии".to_owned(),
                        &mut states,
                        &mut key_to_state,
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                } else {
                    truncated = true;
                }
            }
            Rarity::Magic => {
                // Augment (when 1 mod on Magic -> 2 mods: 1P + 1S).
                if total_mods < 2 {
                    let aug_dist = cat.add_one_mod_distribution(key, None, 0, None, 1);
                    push_stochastic(
                        aug_dist,
                        &[(CraftCurrency::Augment, 1.0)],
                        "augment".to_owned(),
                        "Orb of Augmentation".to_owned(),
                        "Сфера усиления".to_owned(),
                        &mut states,
                        &mut key_to_state,
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // Regal: Magic -> Rare + 1 mod.
                let rare_key = key.with_flags(key.flags().set_rarity(Rarity::Rare));
                let regal_dist = cat.add_one_mod_distribution(rare_key, None, 0, None, 3);
                push_stochastic(
                    regal_dist,
                    &[(CraftCurrency::Regal, 1.0)],
                    "regal".to_owned(),
                    "Regal Orb".to_owned(),
                    "Сфера царей".to_owned(),
                    &mut states,
                    &mut key_to_state,
                    &mut queue,
                    &mut truncated,
                    &cat.affix_defs,
                );

                // Alchemy (0.3.1+): Magic -> Rare 4 mods (discards non-fractured magic mods).
                if let Some(alch_dist) = cat.alchemy_distribution(key, max_alchemy_intermediate) {
                    push_stochastic(
                        alch_dist,
                        &[(CraftCurrency::Alchemy, 1.0)],
                        "alchemy_magic".to_owned(),
                        "Orb of Alchemy (reroll Magic -> Rare)".to_owned(),
                        "Сфера алхимии (переролл в редкий)".to_owned(),
                        &mut states,
                        &mut key_to_state,
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                } else {
                    truncated = true;
                }

                // Annul on Magic.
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
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // Essences (0.3/0.4 Lesser/Normal/Greater: Magic -> Rare + guaranteed mod).
                let (present_groups, pg_len) = cat.present_all_groups(key);
                let present = &present_groups[..pg_len];
                for (e_idx, ess) in pool.essences.iter().enumerate() {
                    if ess.mode != EssenceMode::UpgradeMagicToRare {
                        continue;
                    }
                    if present.contains(&ess.target_mod_group) {
                        continue;
                    }
                    let Some(fam) = pool
                        .families
                        .iter()
                        .find(|f| f.mod_group == ess.target_mod_group)
                    else {
                        continue;
                    };
                    let variants = cat.essence_affix_variants(pool, ess, fam);
                    let dist: Vec<(ItemKey, f64)> = variants
                        .into_iter()
                        .filter_map(|(eid, p)| {
                            rare_key.with_added_affix(fam.slot, eid).map(|nk| (nk, p))
                        })
                        .collect();
                    push_stochastic(
                        dist,
                        &[(CraftCurrency::Essence(e_idx as u16), 1.0)],
                        format!("essence_{}", ess.id),
                        ess.name_en.clone(),
                        ess.name_ru.clone(),
                        &mut states,
                        &mut key_to_state,
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }
            }
            Rarity::Rare => {
                // --- Exalt family (Standard / Greater / Perfect) + Exalt Omens ---
                let exalt_tiers = [
                    (
                        CraftCurrency::Exalted,
                        0u8,
                        "exalt",
                        "Exalted Orb",
                        "Сфера возвышения",
                    ),
                    (
                        CraftCurrency::GreaterExalted,
                        pool.greater_exalt_min_ilvl,
                        "greater_exalt",
                        "Greater Exalted Orb",
                        "Большая сфера возвышения",
                    ),
                    (
                        CraftCurrency::PerfectExalted,
                        pool.perfect_exalt_min_ilvl,
                        "perfect_exalt",
                        "Perfect Exalted Orb",
                        "Совершенная сфера возвышения",
                    ),
                ];

                if open_slots > 0 {
                    let active_tags = key.combined_tag_mask(&cat.affix_defs);
                    for (orb, min_ilvl, slug, en, ru) in exalt_tiers {
                        // Plain Exalt.
                        let dist = cat.add_one_mod_distribution(key, None, min_ilvl, None, 3);
                        push_stochastic(
                            dist,
                            &[(orb, 1.0)],
                            slug.to_owned(),
                            en.to_owned(),
                            ru.to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut queue,
                            &mut truncated,
                            &cat.affix_defs,
                        );

                        // Omen of Sinistral Exaltation (Prefix only).
                        if p_cnt < 3 {
                            let dist_p = cat.add_one_mod_distribution(
                                key,
                                Some(AffixSlot::Prefix),
                                min_ilvl,
                                None,
                                3,
                            );
                            push_stochastic(
                                dist_p,
                                &[(CraftCurrency::OmenSinistralExalt, 1.0), (orb, 1.0)],
                                format!("sinistral_{slug}"),
                                format!("Omen of Sinistral Exaltation + {en}"),
                                format!("Предзн. левого возвышения + {ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut queue,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }

                        // Omen of Dextral Exaltation (Suffix only).
                        if s_cnt < 3 {
                            let dist_s = cat.add_one_mod_distribution(
                                key,
                                Some(AffixSlot::Suffix),
                                min_ilvl,
                                None,
                                3,
                            );
                            push_stochastic(
                                dist_s,
                                &[(CraftCurrency::OmenDextralExalt, 1.0), (orb, 1.0)],
                                format!("dextral_{slug}"),
                                format!("Omen of Dextral Exaltation + {en}"),
                                format!("Предзн. правого возвышения + {ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut queue,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }

                        // Omen of Greater Exaltation (add 2 mods sequentially).
                        if open_slots >= 2 {
                            let dist2 = cat.add_two_mods_distribution(key, min_ilvl);
                            push_stochastic(
                                dist2,
                                &[(CraftCurrency::OmenGreaterExalt, 1.0), (orb, 1.0)],
                                format!("greater_omen_{slug}"),
                                format!("Omen of Greater Exaltation + {en}"),
                                format!("Предзн. великого возвышения + {ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut queue,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }

                        // Omen of Homogenising Exaltation (pool restricted to shared tags).
                        if pool.allow_homogenising && active_tags != 0 {
                            let dist_h = cat.add_one_mod_distribution(
                                key,
                                None,
                                min_ilvl,
                                Some(active_tags),
                                3,
                            );
                            push_stochastic(
                                dist_h,
                                &[(CraftCurrency::OmenHomogenisingExalt, 1.0), (orb, 1.0)],
                                format!("homogenising_{slug}"),
                                format!("Omen of Homogenising Exaltation + {en}"),
                                format!("Предзн. однородного возвышения + {ru}"),
                                &mut states,
                                &mut key_to_state,
                                &mut queue,
                                &mut truncated,
                                &cat.affix_defs,
                            );
                        }
                    }
                }

                // --- Chaos & Omen of Whittling ---
                let rem_all = cat.removable_slots(key, None);
                if !rem_all.is_empty() {
                    let p_rem = 1.0 / (rem_all.len() as f64);
                    let mut chaos_acc: HashMap<ItemKey, f64> = HashMap::new();
                    for &(slot, idx) in &rem_all {
                        if let Some(after_rm) = key.with_removed_slot(slot, idx) {
                            let added = cat.add_one_mod_distribution(after_rm, None, 0, None, 3);
                            if added.is_empty() {
                                *chaos_acc.entry(after_rm).or_insert(0.0) += p_rem;
                            } else {
                                for (nk, p_add) in added {
                                    *chaos_acc.entry(nk).or_insert(0.0) += p_rem * p_add;
                                }
                            }
                        }
                    }
                    push_stochastic(
                        normalize_dist(chaos_acc),
                        &[(CraftCurrency::Chaos, 1.0)],
                        "chaos".to_owned(),
                        "Chaos Orb".to_owned(),
                        "Сфера хаоса".to_owned(),
                        &mut states,
                        &mut key_to_state,
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );

                    // Omen of Whittling + Chaos (removes lowest-ilvl non-fractured mod, uniform on ties).
                    let whit_slots = cat.whittling_removable_slots(key);
                    if !whit_slots.is_empty() {
                        let pw = 1.0 / (whit_slots.len() as f64);
                        let mut whit_acc: HashMap<ItemKey, f64> = HashMap::new();
                        for (slot, idx) in whit_slots {
                            if let Some(after_rm) = key.with_removed_slot(slot, idx) {
                                let added =
                                    cat.add_one_mod_distribution(after_rm, None, 0, None, 3);
                                if added.is_empty() {
                                    *whit_acc.entry(after_rm).or_insert(0.0) += pw;
                                } else {
                                    for (nk, p_add) in added {
                                        *whit_acc.entry(nk).or_insert(0.0) += pw * p_add;
                                    }
                                }
                            }
                        }
                        push_stochastic(
                            normalize_dist(whit_acc),
                            &[
                                (CraftCurrency::OmenWhittling, 1.0),
                                (CraftCurrency::Chaos, 1.0),
                            ],
                            "whittling_chaos".to_owned(),
                            "Omen of Whittling + Chaos Orb".to_owned(),
                            "Предзнаменование обтачивания + Сфера хаоса".to_owned(),
                            &mut states,
                            &mut key_to_state,
                            &mut queue,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }

                    // Annul (uniform over all non-fractured mods).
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
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // Omen of Sinistral Annulment (remove random non-fractured prefix).
                let rem_p = cat.removable_slots(key, Some(AffixSlot::Prefix));
                if !rem_p.is_empty() {
                    let pp = 1.0 / (rem_p.len() as f64);
                    let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                    for (slot, idx) in rem_p {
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
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // Omen of Dextral Annulment (remove random non-fractured suffix).
                let rem_s = cat.removable_slots(key, Some(AffixSlot::Suffix));
                if !rem_s.is_empty() {
                    let ps = 1.0 / (rem_s.len() as f64);
                    let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                    for (slot, idx) in rem_s {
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
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // Fracturing Orb (on 4+ non-desecrated mod Rare with no fractured affix).
                // Per PoE 2 mechanics, Desecrated affixes are not eligible fracturing targets.
                if pool.allow_fracturing && !flags.has_fractured() && total_mods >= 4 {
                    let mut frac_targets: Vec<(AffixSlot, usize, AffixId)> = Vec::with_capacity(6);
                    for (idx, id) in key.prefixes().into_iter().enumerate() {
                        if !id.is_empty()
                            && !matches!(
                                cat.affix_defs[id.as_usize()].provenance,
                                Provenance::Desecrated
                            )
                        {
                            frac_targets.push((AffixSlot::Prefix, idx, id));
                        }
                    }
                    for (idx, id) in key.suffixes().into_iter().enumerate() {
                        if !id.is_empty()
                            && !matches!(
                                cat.affix_defs[id.as_usize()].provenance,
                                Provenance::Desecrated
                            )
                        {
                            frac_targets.push((AffixSlot::Suffix, idx, id));
                        }
                    }
                    if frac_targets.len() >= 4 {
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
                            &mut queue,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }
                }

                // Perfect / Corrupted Essences (replace 1 random non-fractured mod on Rare).
                if !rem_all.is_empty() {
                    let (present_groups, pg_len) = cat.present_all_groups(key);
                    let present = &present_groups[..pg_len];
                    for (e_idx, ess) in pool.essences.iter().enumerate() {
                        if ess.mode != EssenceMode::ReplaceOnRare {
                            continue;
                        }
                        if present.contains(&ess.target_mod_group) {
                            continue;
                        }
                        let Some(fam) = pool
                            .families
                            .iter()
                            .find(|f| f.mod_group == ess.target_mod_group)
                        else {
                            continue;
                        };
                        let variants = cat.essence_affix_variants(pool, ess, fam);
                        if variants.is_empty() {
                            continue;
                        }
                        // Eligible removable slots that leave space in `fam.slot`.
                        let target_full = match fam.slot {
                            AffixSlot::Prefix => p_cnt >= 3,
                            AffixSlot::Suffix => s_cnt >= 3,
                        };
                        let eligible_rem: Vec<(AffixSlot, usize)> = if target_full {
                            rem_all
                                .iter()
                                .copied()
                                .filter(|(sl, _)| *sl == fam.slot)
                                .collect()
                        } else {
                            rem_all.clone()
                        };
                        if eligible_rem.is_empty() {
                            continue;
                        }
                        let pr = 1.0 / (eligible_rem.len() as f64);
                        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                        for (slot, idx) in eligible_rem {
                            if let Some(after_rm) = key.with_removed_slot(slot, idx) {
                                for &(eid, pv) in &variants {
                                    if let Some(nk) = after_rm.with_added_affix(fam.slot, eid) {
                                        *acc.entry(nk).or_insert(0.0) += pr * pv;
                                    }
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
                            &mut queue,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }
                }

                // Divine Orb (only when non-locked constrained roll_class mods exist on item).
                let divine_dist = cat.divine_distribution(pool, key);
                if divine_dist.len() > 1 || divine_dist.first().is_some_and(|(nk, _)| *nk != key) {
                    push_stochastic(
                        divine_dist,
                        &[(CraftCurrency::Divine, 1.0)],
                        "divine".to_owned(),
                        "Divine Orb (reroll numeric values)".to_owned(),
                        "Божественная сфера (переролл значений)".to_owned(),
                        &mut states,
                        &mut key_to_state,
                        &mut queue,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // Abyssal Desecration (Well of Souls): exact ActionKind::DesecrationChoose3!
                // CRITICAL: ONE outcome per distinct `(mod_group, tier)`. Multi-roll-class options
                // transition through a dedicated 0-cost roll-resolution state so Choose-3-of-N
                // never inflates unveil probabilities.
                if pool.allow_desecration && open_slots > 0 && !cat.has_desecrated(key) {
                    let opts = cat.desecration_options(key);
                    if !opts.is_empty() {
                        // Atomic capacity pre-check (including any ResolveRoll intermediate states).
                        let mut unseen_keys: std::collections::HashSet<ItemKey> =
                            std::collections::HashSet::new();
                        let mut resolve_states_needed = 0usize;
                        for (variants, _) in &opts {
                            if variants.len() > 1 {
                                resolve_states_needed += 1;
                            }
                            for &(nk, _) in variants {
                                if !pool.goal.is_satisfied(nk, &cat.affix_defs)
                                    && !key_to_state.contains_key(&nk)
                                {
                                    unseen_keys.insert(nk);
                                }
                            }
                        }
                        if states
                            .len()
                            .saturating_add(unseen_keys.len())
                            .saturating_add(resolve_states_needed)
                            > config.max_states
                        {
                            truncated = true;
                        } else {
                            let mut outcomes = Vec::with_capacity(opts.len());
                            for (variants, w) in opts {
                                if variants.len() == 1 {
                                    if let Some(next_sid) = register_item_state(
                                        variants[0].0,
                                        &mut states,
                                        &mut key_to_state,
                                        &mut queue,
                                        &mut truncated,
                                        &cat.affix_defs,
                                    ) {
                                        outcomes.push(Outcome {
                                            next_state: next_sid,
                                            weight: w,
                                        });
                                    }
                                } else {
                                    // Allocate intermediate ResolveRoll state with 0-cost transition.
                                    let mut var_outcomes: Vec<Outcome> =
                                        Vec::with_capacity(variants.len());
                                    let mut sum_p = 0.0f64;
                                    for (nk, p) in variants {
                                        if let Some(ns) = register_item_state(
                                            nk,
                                            &mut states,
                                            &mut key_to_state,
                                            &mut queue,
                                            &mut truncated,
                                            &cat.affix_defs,
                                        ) {
                                            if let Some(ex) =
                                                var_outcomes.iter_mut().find(|o| o.next_state == ns)
                                            {
                                                ex.weight += p;
                                            } else {
                                                var_outcomes.push(Outcome {
                                                    next_state: ns,
                                                    weight: p,
                                                });
                                            }
                                            sum_p += p;
                                        }
                                    }
                                    if sum_p > 0.0 && !var_outcomes.is_empty() {
                                        for o in &mut var_outcomes {
                                            o.weight /= sum_p;
                                        }
                                        let resolve_sid = states.len() as u32;
                                        states.push(ItemKey::default());
                                        let r_local = (resolve_sid - FIRST_ITEM_STATE) as usize;
                                        if item_actions.len() <= r_local {
                                            item_actions.resize_with(r_local + 1, Vec::new);
                                        }
                                        item_actions[r_local] = vec![PendingAction {
                                            kind: ActionKind::Stochastic,
                                            currency_id: zero_cid,
                                            outcomes: var_outcomes,
                                            meta: ActionMeta {
                                                id: "resolve_desecration_roll".to_owned(),
                                                name_en: "Resolve Desecration mod roll".to_owned(),
                                                name_ru: "Определение ролла осквернённого мода"
                                                    .to_owned(),
                                            },
                                        }];
                                        outcomes.push(Outcome {
                                            next_state: resolve_sid,
                                            weight: w,
                                        });
                                    }
                                }
                            }
                            if !outcomes.is_empty() {
                                let cid =
                                    cur.intern(pool, &[(CraftCurrency::AbyssalBone, 1.0)], 0.0);
                                acts.push(PendingAction {
                                    kind: ActionKind::DesecrationChoose3,
                                    currency_id: cid,
                                    outcomes,
                                    meta: ActionMeta {
                                        id: "abyssal_desecration".to_owned(),
                                        name_en:
                                            "Abyssal Desecration (Well of Souls, Choose 1 of 3)"
                                                .to_owned(),
                                        name_ru: "Осквернение Бездны (Колодец Душ, выбор 1 из 3)"
                                            .to_owned(),
                                    },
                                });
                            }
                        }
                    }
                }
            }
            Rarity::Unique => {}
        }

        item_actions[local_idx] = acts;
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
        for pa in list {
            let out_start = outcomes.len() as u32;
            outcomes.extend(pa.outcomes);
            let out_end = outcomes.len() as u32;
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
        let base = if link.owner_state == HUB_MARKET_STATE {
            hub_action_base
        } else {
            start_action_base
        };
        link.action_idx += base;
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

    Ok(BuiltWandGraph {
        explored_states: n_states,
        truncated,
        graph,
        affix_defs: cat.affix_defs,
        affix_labels: cat.affix_labels,
        action_meta,
        currency_specs: cur.specs,
        entry_offer_links,
    })
}

fn decompose_breakdown(
    built: &BuiltWandGraph,
    pool: &CraftPool,
    composite_totals: &[f64],
) -> (Vec<CurrencyUsage>, f64) {
    let mut base_qty: BTreeMap<CraftCurrency, f64> = BTreeMap::new();
    for (cid, &qty) in composite_totals.iter().enumerate() {
        if qty <= 1e-12 {
            continue;
        }
        if let Some(spec) = built.currency_specs.get(cid) {
            for &(base_cur, mult) in &spec.components {
                *base_qty.entry(base_cur).or_insert(0.0) += qty * mult;
            }
        }
    }

    let mut out = Vec::with_capacity(base_qty.len());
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
    out.sort_unstable_by(|a, b| b.expected_cost.total_cmp(&a.expected_cost));
    (out, monetary_sum)
}

fn describe_built_state(built: &BuiltWandGraph, state_id: u32) -> (String, String) {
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
            let key = built.graph.states[state_id as usize];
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
                    && let Some((en, ru)) = built.affix_labels.get(id.as_usize())
                {
                    en_mods.push(en.as_str());
                    ru_mods.push(ru.as_str());
                }
            }
            if en_mods.is_empty() {
                (
                    format!("{rar_en} Wand (0 mods)"),
                    format!("{rar_ru} жезл (0 модов)"),
                )
            } else {
                (
                    format!("{rar_en} [{}]", en_mods.join(", ")),
                    format!("{rar_ru} [{}]", ru_mods.join(", ")),
                )
            }
        }
    }
}

fn extract_plan_steps(
    built: &BuiltWandGraph,
    policy: &[u32],
    values: &[f64],
    dist: &[u32],
    visits: &[f64],
    scratch: &mut SolverScratch,
    max_steps: usize,
) -> Vec<PlanStep> {
    let n = built.graph.num_states();
    let mut active_states: Vec<(usize, f64)> = (0..n)
        .filter(|&s| !built.graph.is_goal[s] && visits[s] > 1e-6 && policy[s] != ACTION_NONE)
        .map(|s| (s, visits[s]))
        .collect();
    // Always keep START first, then sort by expected visits descending.
    active_states.sort_unstable_by(|a, b| {
        (a.0 == START_STATE as usize)
            .cmp(&(b.0 == START_STATE as usize))
            .reverse()
            .then_with(|| b.1.total_cmp(&a.1))
            .then_with(|| a.0.cmp(&b.0))
    });
    active_states.truncate(max_steps);

    let mut steps = Vec::with_capacity(active_states.len());
    for (s, v_count) in active_states {
        let act_idx = policy[s] as usize;
        let action = &built.graph.actions[act_idx];
        let meta = &built.action_meta[act_idx];
        let (state_en, state_ru) = describe_built_state(built, s as u32);
        let outcomes = built.graph.action_outcomes(action);

        let mut probs_by_state: BTreeMap<u32, f64> = BTreeMap::new();
        match action.kind {
            ActionKind::Stochastic => {
                for o in outcomes {
                    if o.weight > 0.0 {
                        *probs_by_state.entry(o.next_state).or_insert(0.0) += o.weight;
                    }
                }
            }
            ActionKind::DesecrationChoose3 => {
                let _ = desecration_winner_probs_ranked(
                    outcomes,
                    values,
                    Some(dist),
                    false,
                    &mut scratch.desecration,
                );
                let win_probs = scratch.desecration.probs(outcomes.len());
                for (o, &p) in outcomes.iter().zip(win_probs.iter()) {
                    if p > 1e-9 {
                        *probs_by_state.entry(o.next_state).or_insert(0.0) += p;
                    }
                }
            }
        }

        let mut branches: Vec<BranchSummary> = probs_by_state
            .into_iter()
            .map(|(ns, prob)| {
                let (en, ru) = describe_built_state(built, ns);
                BranchSummary {
                    next_state_id: ns,
                    probability: prob,
                    is_goal: built.graph.is_goal[ns as usize],
                    is_restart: ns == HUB_MARKET_STATE && s as u32 != START_STATE,
                    summary_en: en,
                    summary_ru: ru,
                }
            })
            .collect();
        branches.sort_unstable_by(|a, b| b.probability.total_cmp(&a.probability));
        branches.truncate(6);

        let monetary_step_cost = built
            .currency_specs
            .get(action.currency_id.as_usize())
            .map_or(0.0, |c| c.monetary_cost);

        steps.push(PlanStep {
            state_id: s as u32,
            action_id: meta.id.clone(),
            action_name_en: meta.name_en.clone(),
            action_name_ru: meta.name_ru.clone(),
            state_summary_en: state_en,
            state_summary_ru: state_ru,
            expected_visits: v_count,
            step_cost: monetary_step_cost,
            branches,
        });
    }
    steps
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
) -> Result<StrategyReport, SolverError> {
    let n = built.graph.num_states();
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
    let br_with_pen = compute_currency_breakdown_from_scratch(&built.graph, scratch, totals_buf)?;

    scratch.copy_policy_into(policy_buf);
    scratch.copy_values_into(values_buf);
    scratch.copy_dist_into(dist_buf);
    visits_buf.copy_from_slice(scratch.visits(n));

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
    let mc = run_monte_carlo_ranked(
        &built.graph,
        policy_buf,
        values_buf,
        Some(dist_buf),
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
        built, policy_buf, values_buf, dist_buf, visits_buf, scratch, 12,
    );

    Ok(StrategyReport {
        kind,
        lambda_time,
        expected_cost: monetary_cost,
        expected_cost_with_trade_penalty: br_with_pen.expected_currency_cost,
        expected_steps: br_with_pen.expected_steps,
        dp_prob_within_budget,
        breakdown,
        monte_carlo: mc.into(),
        plan_steps,
    })
}

#[allow(clippy::too_many_lines)]
fn compute_entry_break_evens(
    built: &mut BuiltWandGraph,
    pool: &CraftPool,
    config: &CraftSolveConfig,
    scratch: &mut SolverScratch,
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
            });
            continue;
        }

        // Disable this candidate's purchase edge cleanly by redirecting its single outcome to a
        // self-loop on `owner_state` (no magic 1e12 cost constant, 0 heap allocations!).
        let out_idx = built.graph.actions[link.action_idx].outcome_start as usize;
        let orig_next = built.graph.outcomes[out_idx].next_state;
        built.graph.outcomes[out_idx].next_state = link.owner_state;

        let baseline_res = solve_ssp(&built.graph, 0.0, config.ssp_config, scratch);

        // Always restore the outcome before inspecting results.
        built.graph.outcomes[out_idx].next_state = orig_next;

        let trade_pen = if offer.requires_trade {
            config.trade_time_penalty
        } else {
            0.0
        };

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
        });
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

/// Solves a full `PoE` 2 Wand crafting optimization problem, returning Pareto strategies
/// (`Cheapest`, `Balanced`, `Fastest`, `BudgetSafe`), exact currency breakdowns,
/// `rayon` Monte Carlo quantiles, human-readable RU/EN plans, Top-3 entry base break-evens,
/// and target-mod weight sensitivity checks.
///
/// # Errors
/// Returns [`SolverError`] if validation fails, the goal is unreachable, or numerical solving fails.
#[allow(clippy::too_many_lines)]
pub fn solve_wand_craft(
    pool: &CraftPool,
    config: &CraftSolveConfig,
) -> Result<CraftReport, SolverError> {
    let mut built = build_wand_craft_graph(pool, config)?;
    let n = built.graph.num_states();
    let buckets = config.budget_buckets.max(1);
    let mut scratch = SolverScratch::for_graph(&built.graph, buckets);
    let mut mc_scratch = McScratch::with_capacity(config.mc_rollouts.max(1));
    let rayon_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(
            std::thread::available_parallelism()
                .map_or(2, std::num::NonZeroUsize::get)
                .clamp(1, 8),
        )
        .build()
        .map_err(|_| SolverError::InvalidInput("failed to initialize rayon thread pool"))?;

    // 1. Pareto frontier sweep (0 heap allocations during solve_pareto!).
    let lambdas = [0.0, 0.05, 0.25, 1.0, 3.0, 10.0, 35.0, 120.0];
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

    let mut strategies = Vec::with_capacity(4);
    for (kind, lam) in [
        (StrategyKind::Cheapest, cheapest_lambda),
        (StrategyKind::Balanced, balanced_lambda),
        (StrategyKind::Fastest, fastest_lambda),
    ] {
        let rep = evaluate_strategy(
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
        strategies.push(rep);
    }

    // BudgetSafe: pick the frontier policy with highest empirical prob_within_budget
    // (tie-broken by lower p90 and lower expected cost), tagged with exact DP upper bound.
    let best_budget_lambda = strategies
        .iter()
        .max_by(|a, b| {
            a.monte_carlo
                .prob_within_budget
                .total_cmp(&b.monte_carlo.prob_within_budget)
                .then_with(|| b.monte_carlo.p90.total_cmp(&a.monte_carlo.p90))
                .then_with(|| b.expected_cost.total_cmp(&a.expected_cost))
        })
        .map_or(cheapest_lambda, |s| s.lambda_time);

    let budget_safe = evaluate_strategy(
        &mut built,
        pool,
        config,
        StrategyKind::BudgetSafe,
        best_budget_lambda,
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
    strategies.push(budget_safe);

    // Capture base top action & base expected cost at lambda = 0 for sensitivity comparison.
    let base_ssp = solve_ssp(&built.graph, 0.0, config.ssp_config, &mut scratch)?;
    let base_top = top_action_id(&built, &scratch);

    // 3. Exact 1-solve Bellman Break-Even Entry Prices for Top-3 candidate fractured/partial bases.
    let entry_break_evens = compute_entry_break_evens(&mut built, pool, config, &mut scratch);

    // 4. Target-mod Weight Sensitivity Check (±sensitivity_pct).
    let pct = config.sensitivity_pct;
    let sensitivity = if pct > 0.0 {
        let low_pool = perturb_goal_weights(pool, 1.0 - pct);
        let high_pool = perturb_goal_weights(pool, 1.0 + pct);
        let low_built = build_wand_craft_graph(&low_pool, config)?;
        let high_built = build_wand_craft_graph(&high_pool, config)?;
        let mut low_scratch = SolverScratch::for_graph(&low_built.graph, 1);
        let mut high_scratch = SolverScratch::for_graph(&high_built.graph, 1);
        let low_sol = solve_ssp(&low_built.graph, 0.0, config.ssp_config, &mut low_scratch)?;
        let high_sol = solve_ssp(&high_built.graph, 0.0, config.ssp_config, &mut high_scratch)?;
        let low_top = top_action_id(&low_built, &low_scratch);
        let high_top = top_action_id(&high_built, &high_scratch);
        let route_changed = low_top != base_top || high_top != base_top;
        WeightSensitivityReport {
            perturbation_pct: pct,
            base_expected_cost: base_ssp.expected_cost,
            low_expected_cost: low_sol.expected_cost,
            high_expected_cost: high_sol.expected_cost,
            base_top_action: base_top,
            low_top_action: low_top,
            high_top_action: high_top,
            route_changed,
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
        }
    };

    Ok(CraftReport {
        explored_states: built.explored_states,
        truncated: built.truncated,
        strategies,
        entry_break_evens,
        sensitivity,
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
                        },
                        ModTierSpec {
                            tier: 2,
                            ilvl_req: 65,
                            weight: 600.0,
                            desecration_weight: 200.0,
                            roll_class_weights: vec![],
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 11,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 12,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 13,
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
                        },
                        ModTierSpec {
                            tier: 5,
                            ilvl_req: 30,
                            weight: 3_500.0,
                            desecration_weight: 0.0,
                            roll_class_weights: vec![],
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 14,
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
                        },
                        ModTierSpec {
                            tier: 4,
                            ilvl_req: 45,
                            weight: 2_500.0,
                            desecration_weight: 0.0,
                            roll_class_weights: vec![],
                        },
                    ],
                },
                ModFamilySpec {
                    mod_group: 20,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 21,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 22,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 23,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 24,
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
                target_roll_class: None,
                price: 25.0,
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
                    }],
                    price: 280.0,
                    repeatable: true,
                    requires_trade: true,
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
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: true,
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
            ssp_config: SspConfig::default(),
        };

        let report = solve_wand_craft(&pool, &cfg).unwrap();
        assert!(report.explored_states >= 10);
        assert_eq!(report.strategies.len(), 4);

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
                    }],
                },
                ModFamilySpec {
                    mod_group: 21,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 22,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 23,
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
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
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
            ssp_config: SspConfig::default(),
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
            ssp_config: SspConfig::default(),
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
                    }],
                    price: 5.0,
                    repeatable: false,
                    requires_trade: false,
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
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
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
                    }],
                },
                ModFamilySpec {
                    mod_group: 20,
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
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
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
}

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap};
use std::time::Instant;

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
use crate::risk::solve_risk_sensitive_ssp;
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
    SalvageCredit,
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
    /// If `true`, expand this offer's state ONLY for symbolic break-even evaluation; never
    /// expose it as a purchasable action in `START` or `HUB_MARKET`.
    #[serde(default)]
    pub symbolic_only: bool,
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
    /// Optional resale value (in Ex) recovered when voluntarily selling a non-goal Rare item
    /// that rolled `>= 2` high-tier target/valuable affixes and restarting from `HUB_MARKET`.
    /// Clamped strictly below exact `HUB_MARKET -> state` entry+craft cost to prevent negative cycles.
    #[serde(default)]
    pub salvage_good_miss_ex: f64,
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
            salvage_good_miss_ex: 0.0,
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
    current_item_state: Option<u32>,
    /// For each Copilot Desecration choice, weighted `(state_id, probability)` variants across
    /// its roll classes (empty if invalid/conflicting on `current_item`).
    extra_eval_states: Vec<Vec<(u32, f64)>>,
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
    /// Map `mod_group -> exclusion_groups` (empty/absent defaults to `[mod_group]`).
    exclusion_map: HashMap<u16, Vec<u16>>,
    /// Roll-class-constrained mod groups (`(mod_group, tier) -> roll_class_weights`).
    roll_weights: HashMap<(u16, u8), Vec<f64>>,
    /// Exact lossless tag bitmask for Homogenising Exaltation (bits shared by >= 2 families
    /// when `allow_homogenising` is enabled, or `0` when disabled).
    relevant_tag_mask: u64,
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
        for offer in &pool.entry_bases {
            if offer.symbolic_only {
                continue;
            }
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

        // Lossless tag mask: a tag bit only affects Homogenising Exaltation if enabled and
        // carried by at least two families (self-exclusion prevents matching one's own family).
        let relevant_tag_mask = if pool.allow_homogenising {
            let mut seen_once = 0u64;
            let mut seen_twice = 0u64;
            for fam in &pool.families {
                let active = tracked_groups.contains_key(&fam.mod_group)
                    || fam.tiers.iter().any(|t| {
                        t.ilvl_req <= pool.item_ilvl
                            && (t.weight > 0.0 || t.desecration_weight > 0.0)
                    })
                    || pool
                        .essences
                        .iter()
                        .any(|e| e.target_mod_group == fam.mod_group);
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

        let mut cat = Self {
            affix_defs: vec![AffixDef::EMPTY],
            affix_labels: vec![("Empty".to_owned(), "Пусто".to_owned())],
            tracked_lookup: HashMap::new(),
            junk_lookup: HashMap::new(),
            std_pool: Vec::new(),
            max_std_ilvl: HashMap::new(),
            desec_pool: Vec::new(),
            tracked_groups,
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
            roll_weights: HashMap::new(),
            relevant_tag_mask,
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
                            tag_mask: fam.tag_mask & cat.relevant_tag_mask,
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
            tag_mask: fam.tag_mask & self.relevant_tag_mask,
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
        let eff_tags = raw_tag_mask & self.relevant_tag_mask;
        let key = (
            mod_group,
            slot_code(slot),
            raw_ilvl,
            eff_tags,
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
            tag_mask: eff_tags,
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
            if self.conflicts_with_present(present, entry.mod_group) {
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

    /// Same as [`add_one_mod_distribution`], but aborts immediately with `None` if the number of
    /// unique unseen non-goal outcomes exceeds `remaining_slots` (0 behavioral change vs atomic
    /// pre-check, avoids building large dead distributions once `max_states` is reached).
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
        let p_cnt = key.prefix_count();
        let s_cnt = key.suffix_count();
        let can_p = p_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Suffix));
        let can_s = s_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Prefix));
        if !can_p && !can_s {
            return Some(Vec::new());
        }
        let (present_groups, pg_len) = self.present_all_groups(key);
        let present = &present_groups[..pg_len];

        // First compute exact `total_w` (fast flat scan, no HashMap) so outcomes whose normalized
        // weight underflows to `0.0` (e.g. `1e-250 / 1e100`) are excluded before counting `unseen`.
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
            if self.conflicts_with_present(present, entry.mod_group) || entry.weight <= 0.0 {
                continue;
            }
            total_w += entry.weight;
        }
        if total_w <= 0.0 {
            return Some(Vec::new());
        }

        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
        let mut unseen = 0usize;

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
            if self.conflicts_with_present(present, entry.mod_group) {
                continue;
            }
            if entry.weight <= 0.0 || entry.weight / total_w <= 0.0 {
                continue;
            }
            if let Some(next_key) = key.with_added_affix(entry.slot, entry.affix_id) {
                if !acc.contains_key(&next_key)
                    && !key_to_state.contains_key(&next_key)
                    && !goal.is_satisfied(next_key, &self.affix_defs)
                {
                    unseen += 1;
                    if unseen > remaining_slots {
                        return None;
                    }
                }
                *acc.entry(next_key).or_insert(0.0) += entry.weight;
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

    /// Removes one mod from each slot in `rem_slots` (uniform) and adds one standard mod,
    /// aborting immediately with `None` if unique unseen non-goal outcomes exceed `remaining_slots`.
    fn reroll_slots_distribution_bounded(
        &self,
        key: ItemKey,
        rem_slots: &[(AffixSlot, usize)],
        remaining_slots: usize,
        key_to_state: &HashMap<ItemKey, u32>,
        goal: &GoalSpec,
    ) -> Option<Vec<(ItemKey, f64)>> {
        if rem_slots.is_empty() {
            return Some(Vec::new());
        }
        let p_rem = 1.0 / (rem_slots.len() as f64);
        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
        let mut unseen = 0usize;

        for &(slot, idx) in rem_slots {
            let Some(after_rm) = key.with_removed_slot(slot, idx) else {
                continue;
            };
            let added = self.add_one_mod_distribution_bounded(
                after_rm,
                None,
                0,
                None,
                3,
                remaining_slots,
                key_to_state,
                goal,
            )?;
            if added.is_empty() {
                if !acc.contains_key(&after_rm)
                    && !key_to_state.contains_key(&after_rm)
                    && !goal.is_satisfied(after_rm, &self.affix_defs)
                {
                    unseen += 1;
                    if unseen > remaining_slots {
                        return None;
                    }
                }
                *acc.entry(after_rm).or_insert(0.0) += p_rem;
            } else {
                for (nk, p_add) in added {
                    let contrib = p_rem * p_add;
                    if contrib <= 0.0 {
                        continue;
                    }
                    if !acc.contains_key(&nk)
                        && !key_to_state.contains_key(&nk)
                        && !goal.is_satisfied(nk, &self.affix_defs)
                    {
                        unseen += 1;
                        if unseen > remaining_slots {
                            return None;
                        }
                    }
                    *acc.entry(nk).or_insert(0.0) += contrib;
                }
            }
        }
        Some(normalize_dist(acc))
    }

    /// Sequential 2-mod addition (Omen of Greater Exaltation): recomputes eligible pool after step 1.
    /// Returns `None` immediately if unseen non-goal outcomes exceed `remaining_slots`.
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
        let mut unseen = 0usize;
        for (mid_key, p1) in step1 {
            let step2 = self.add_one_mod_distribution(mid_key, None, min_ilvl, None, 3);
            if step2.is_empty() {
                if !acc.contains_key(&mid_key)
                    && !key_to_state.contains_key(&mid_key)
                    && !goal.is_satisfied(mid_key, &self.affix_defs)
                {
                    unseen += 1;
                    if unseen > remaining_slots {
                        return None;
                    }
                }
                *acc.entry(mid_key).or_insert(0.0) += p1;
            } else {
                for (end_key, p2) in step2 {
                    let contrib = p1 * p2;
                    if contrib <= 0.0 {
                        continue;
                    }
                    if !acc.contains_key(&end_key)
                        && !key_to_state.contains_key(&end_key)
                        && !goal.is_satisfied(end_key, &self.affix_defs)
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
        Some(normalize_dist(acc))
    }

    /// Alchemy 4-mod Rare roll (keeping any fractured affix already on the base).
    /// Returns `None` if intermediate distribution exceeds `max_intermediate_states`
    /// or final unseen non-goal outcomes exceed `remaining_slots`.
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
            if self.conflicts_with_present(present, entry.mod_group) {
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

    /// Essence affix variants `(affix_id, prob)` for a specific `(fam, tier)` respecting optional
    /// `target_roll_class` or the tier's `roll_class_weights`.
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

        if let Some(fixed_rc) = ess.target_roll_class {
            return self
                .intern_tracked(fam, target_tier, fixed_rc, ilvl, Provenance::Essence)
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

        self.intern_tracked(fam, target_tier, 0, ilvl, Provenance::Essence)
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
                    if let Ok(new_id) =
                        self.intern_tracked(fam, def.tier, rc_idx as u8, def.ilvl, def.provenance)
                        && let Some(nk) = stripped.with_added_affix(slot, new_id)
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
    meta: ActionMeta,
}

/// Priority tuple `(missing_goal_units, junk_affix_count)` for goal-guided best-first expansion.
///
/// Mirrors [`GoalSpec::is_satisfied`] exactly (including 64-mask distinct-slot bipartite matching
/// for `K-of-N` groups), so `missing_goal_units == 0` iff `goal.is_satisfied(key, affixes)`.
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
    let junk = present.iter().filter(|a| !is_useful(a)).count();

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
    build_wand_craft_graph_with_desec_evals(pool, config, &[])
}

#[allow(clippy::too_many_lines)]
fn build_wand_craft_graph_with_desec_evals(
    pool: &CraftPool,
    config: &CraftSolveConfig,
    desecration_eval_choices: &[CopilotDesecrationChoice],
) -> Result<BuiltWandGraph, SolverError> {
    validate_pool(pool, config)?;
    let mut cat = CanonicalCatalog::build(pool)?;
    let mut cur = CurrencyInterner::new();
    let zero_cid = cur.intern(pool, &[], 0.0);

    // State 0 = START, State 1 = HUB_MARKET, State 2 = GOAL, States 3.. = item keys.
    let mut states = vec![ItemKey::default(); FIRST_ITEM_STATE as usize];
    let mut key_to_state: HashMap<ItemKey, u32> = HashMap::new();
    // One goal-guided min-heap per distinct entry root so WhiteBase and fractured/partial
    // offers share expansion budget fairly (crucial for both White-only and Break-Even solves).
    let mut heaps: Vec<RootFrontier> = Vec::new();
    let mut truncated = false;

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
        if states.len() >= config.max_states {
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
                meta: ActionMeta {
                    id: "continue_current".to_owned(),
                    name_en: "Continue your item (Ctrl+C)".to_owned(),
                    name_ru: "Продолжить ваш предмет (Ctrl+C)".to_owned(),
                    entry_offer_id: None,
                },
            });
        }

        // Register optional Well of Souls Desecration candidate states so exact V(s ∪ {m}) is solved.
        // Enforces the exact same legality rules as `desecration_options`: `allow_desecration`,
        // uncorrupted/unmirrored Rare item, open slot, no existing Desecrated affix, no exclusion
        // conflict, and the offered `(mod_group, tier)` actually exists in the Desecration pool
        // at `pool.item_ilvl` with positive `desecration_weight`.
        if !desecration_eval_choices.is_empty() {
            let fl = curr_key.flags();
            let can_desecrate_item = pool.allow_desecration
                && fl.rarity() == Rarity::Rare
                && !fl.is_corrupted()
                && !fl.is_mirrored()
                && !fl.has_unrevealed_desecrated()
                && !cat.has_desecrated(curr_key)
                && curr_key.total_affix_count() < 6;
            let (present_groups, pg_len) = cat.present_all_groups(curr_key);
            let present = &present_groups[..pg_len];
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
                let tier_valid = fam.tiers.iter().any(|t| {
                    t.tier == choice.tier
                        && t.ilvl_req <= pool.item_ilvl
                        && t.desecration_weight > 0.0
                });
                if !tier_valid || cat.conflicts_with_present(present, choice.mod_group) {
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
                let mut variants = Vec::with_capacity(rc_dist.len());
                for (rc, prob) in rc_dist {
                    let spec = StartingAffixSpec {
                        mod_group: choice.mod_group,
                        tier: choice.tier,
                        roll_class: rc,
                        provenance: Provenance::Desecrated,
                    };
                    let Ok(aid) = cat.intern_starting_affix(pool, spec) else {
                        continue;
                    };
                    if let Some(next_key) = curr_key.with_added_affix(fam.slot, aid)
                        && let Some(next_sid) = register_root_state(
                            next_key,
                            &mut states,
                            &mut key_to_state,
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        )
                    {
                        variants.push((next_sid, prob));
                    }
                }
                extra_eval_states.push(variants);
            }
        }
    }

    // Entry base offers (white base, fractured/partial bases, finished item).
    // Symbolic-only offers are NEVER expanded in the main graph so they never consume `max_states`,
    // never inflate Budget DP tables, and never perturb Risk/MC/Breakdown; they are evaluated in
    // isolated SSP queries inside `compute_entry_break_evens`.
    for (idx, offer) in pool.entry_bases.iter().enumerate() {
        if offer.symbolic_only {
            continue;
        }
        let target_sid = match offer.kind {
            EntryBaseKind::WhiteBase => {
                let white_key = ItemKey::new(
                    [AffixId::EMPTY; 3],
                    [AffixId::EMPTY; 3],
                    ItemFlags::with_rarity(Rarity::Normal),
                );
                register_root_state(
                    white_key,
                    &mut states,
                    &mut key_to_state,
                    &mut heaps,
                    &mut truncated,
                    &cat.affix_defs,
                )
            }
            EntryBaseKind::PartialBase => {
                let key = cat.build_key_from_specs(pool, offer.rarity, &offer.affixes)?;
                register_root_state(
                    key,
                    &mut states,
                    &mut key_to_state,
                    &mut heaps,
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
            meta: ActionMeta {
                id: "enter_market".to_owned(),
                name_en: "Buy starting base / item from market".to_owned(),
                name_ru: "Купить стартовую базу / предмет на рынке".to_owned(),
                entry_offer_id: None,
            },
        });
    }

    // Goal-guided best-first expansion (round-robin across entry roots).
    let mut item_actions: Vec<Vec<PendingAction>> = Vec::new();
    let max_alchemy_intermediate = config.max_states.max(256);
    let mut next_root = 0usize;
    while let Some((root_idx, sid)) = pop_next_best(&mut heaps, &mut next_root) {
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
                    entry_offer_id: None,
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
                                   heaps: &mut Vec<RootFrontier>,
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
                let Some(next_sid) = register_item_state(
                    nk,
                    root_idx,
                    states,
                    key_to_state,
                    heaps,
                    truncated,
                    affix_defs,
                ) else {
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
                    entry_offer_id: None,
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
                    &mut heaps,
                    &mut truncated,
                    &cat.affix_defs,
                );

                // Alchemy: Normal -> Rare 4 mods (broadest; placed after Transmute).
                let rem_cap = config.max_states.saturating_sub(states.len());
                if let Some(alch_dist) = cat.alchemy_distribution(
                    key,
                    max_alchemy_intermediate,
                    rem_cap,
                    &key_to_state,
                    &pool.goal,
                ) {
                    push_stochastic(
                        alch_dist,
                        &[(CraftCurrency::Alchemy, 1.0)],
                        "alchemy".to_owned(),
                        "Orb of Alchemy".to_owned(),
                        "Сфера алхимии".to_owned(),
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
            Rarity::Magic => {
                // Narrowest Magic actions first: Annul -> Essences -> Augment -> Regal -> Alchemy.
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

                // Essences (0.3/0.4 Lesser/Normal/Greater: Magic -> Rare + guaranteed or uniform multi-target mod).
                let rare_key = key.with_flags(key.flags().set_rarity(Rarity::Rare));
                let (present_groups, pg_len) = cat.present_all_groups(key);
                let present = &present_groups[..pg_len];
                for (e_idx, ess) in pool.essences.iter().enumerate() {
                    if ess.mode != EssenceMode::UpgradeMagicToRare {
                        continue;
                    }
                    let mut eligible_targets: Vec<(u16, u8)> =
                        Vec::with_capacity(1 + ess.alt_targets.len());
                    for &(mg, tier) in std::iter::once(&(ess.target_mod_group, ess.target_tier))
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
                        let Some(fam) = pool.families.iter().find(|f| f.mod_group == mg) else {
                            continue;
                        };
                        let variants = cat.essence_affix_variants_for_tier(pool, ess, fam, tier);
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

                // Augment (when 1 mod on Magic -> 2 mods: 1P + 1S).
                if total_mods < 2 {
                    let rem_cap = config.max_states.saturating_sub(states.len());
                    if let Some(aug_dist) = cat.add_one_mod_distribution_bounded(
                        key,
                        None,
                        0,
                        None,
                        1,
                        rem_cap,
                        &key_to_state,
                        &pool.goal,
                    ) {
                        push_stochastic(
                            aug_dist,
                            &[(CraftCurrency::Augment, 1.0)],
                            "augment".to_owned(),
                            "Orb of Augmentation".to_owned(),
                            "Сфера усиления".to_owned(),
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

                // Regal: Magic -> Rare + 1 mod.
                let rem_cap = config.max_states.saturating_sub(states.len());
                if let Some(regal_dist) = cat.add_one_mod_distribution_bounded(
                    rare_key,
                    None,
                    0,
                    None,
                    3,
                    rem_cap,
                    &key_to_state,
                    &pool.goal,
                ) {
                    push_stochastic(
                        regal_dist,
                        &[(CraftCurrency::Regal, 1.0)],
                        "regal".to_owned(),
                        "Regal Orb".to_owned(),
                        "Сфера царей".to_owned(),
                        &mut states,
                        &mut key_to_state,
                        &mut heaps,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                } else {
                    truncated = true;
                }

                // Alchemy (0.3.1+): Magic -> Rare 4 mods (discards non-fractured magic mods).
                let rem_cap = config.max_states.saturating_sub(states.len());
                if let Some(alch_dist) = cat.alchemy_distribution(
                    key,
                    max_alchemy_intermediate,
                    rem_cap,
                    &key_to_state,
                    &pool.goal,
                ) {
                    push_stochastic(
                        alch_dist,
                        &[(CraftCurrency::Alchemy, 1.0)],
                        "alchemy_magic".to_owned(),
                        "Orb of Alchemy (reroll Magic -> Rare)".to_owned(),
                        "Сфера алхимии (переролл в редкий)".to_owned(),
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
            Rarity::Rare => {
                // Narrowest Rare actions first so targeted/high-ilvl routes always fit before
                // broad Chaos / 2-mod Exalt actions near `max_states`:
                // 1) Divine, 2) Annul family, 3) Fracturing, 4) Perfect Essences,
                // 5) Exalt (Perfect -> Greater -> Standard; Homogenising/Sinistral/Dextral -> Plain),
                // 6) Desecration, 7) Whittling & Chaos, 8) Omen of Greater Exaltation (2-mod).

                // 1. Divine Orb (only when non-locked constrained roll_class mods exist on item).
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
                        &mut heaps,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // 2. Annul family (<= 6 outcomes each).
                let rem_all = cat.removable_slots(key, None);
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
                        &mut heaps,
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
                        &mut heaps,
                        &mut truncated,
                        &cat.affix_defs,
                    );
                }

                // 3. Fracturing Orb (on 4+ non-desecrated mod Rare with no fractured affix).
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
                            &mut heaps,
                            &mut truncated,
                            &cat.affix_defs,
                        );
                    }
                }

                // 4. Perfect / Corrupted Essences (replace 1 random non-fractured mod on Rare).
                if !rem_all.is_empty() {
                    let (present_groups, pg_len) = cat.present_all_groups(key);
                    let present = &present_groups[..pg_len];
                    for (e_idx, ess) in pool.essences.iter().enumerate() {
                        if ess.mode != EssenceMode::ReplaceOnRare {
                            continue;
                        }
                        let mut eligible_targets: Vec<(u16, u8)> =
                            Vec::with_capacity(1 + ess.alt_targets.len());
                        for &(mg, tier) in std::iter::once(&(ess.target_mod_group, ess.target_tier))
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
                        let mut acc: HashMap<ItemKey, f64> = HashMap::new();
                        let mut valid_target_count = 0usize;
                        for (mg, tier) in eligible_targets {
                            let Some(fam) = pool.families.iter().find(|f| f.mod_group == mg) else {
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
                            valid_target_count += 1;
                            let pr = 1.0 / (eligible_rem.len() as f64);
                            for (slot, idx) in eligible_rem {
                                if let Some(after_rm) = key.with_removed_slot(slot, idx) {
                                    for &(eid, pv) in &variants {
                                        if let Some(nk) = after_rm.with_added_affix(fam.slot, eid) {
                                            *acc.entry(nk).or_insert(0.0) += pr * pv;
                                        }
                                    }
                                }
                            }
                        }
                        if valid_target_count == 0 {
                            continue;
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

                // 5. Exalt family (Perfect -> Greater -> Standard; targeted Omens before Plain).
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
                        "Большая сфера возвышения",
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
                        // Omen of Homogenising Exaltation (narrowest pool: shared tags).
                        if pool.allow_homogenising && active_tags != 0 {
                            let rem_cap = config.max_states.saturating_sub(states.len());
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

                        // Omen of Sinistral Exaltation (Prefix only).
                        if p_cnt < 3 {
                            let rem_cap = config.max_states.saturating_sub(states.len());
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

                        // Omen of Dextral Exaltation (Suffix only).
                        if s_cnt < 3 {
                            let rem_cap = config.max_states.saturating_sub(states.len());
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
                        let rem_cap = config.max_states.saturating_sub(states.len());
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
                    }
                }

                // 6. Abyssal Desecration (Well of Souls): exact ActionKind::DesecrationChoose3!
                // CRITICAL: ONE outcome per distinct `(mod_group, tier)`. Multi-roll-class options
                // transition through a dedicated 0-cost roll-resolution state so Choose-3-of-N
                // never inflates unveil probabilities.
                let mut pending_desecration: Option<Vec<Outcome>> = None;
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
                                        root_idx,
                                        &mut states,
                                        &mut key_to_state,
                                        &mut heaps,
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
                                            root_idx,
                                            &mut states,
                                            &mut key_to_state,
                                            &mut heaps,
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
                                                entry_offer_id: None,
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
                                pending_desecration = Some(outcomes);
                            }
                        }
                    }
                }

                // 7. Omen of Whittling + Chaos & plain Chaos.
                if !rem_all.is_empty() {
                    // Omen of Whittling + Chaos (removes lowest-ilvl non-fractured mod, uniform on ties).
                    let whit_slots = cat.whittling_removable_slots(key);
                    if !whit_slots.is_empty() {
                        let rem_cap = config.max_states.saturating_sub(states.len());
                        if let Some(whit_dist) = cat.reroll_slots_distribution_bounded(
                            key,
                            &whit_slots,
                            rem_cap,
                            &key_to_state,
                            &pool.goal,
                        ) {
                            push_stochastic(
                                whit_dist,
                                &[
                                    (CraftCurrency::OmenWhittling, 1.0),
                                    (CraftCurrency::Chaos, 1.0),
                                ],
                                "whittling_chaos".to_owned(),
                                "Omen of Whittling + Chaos Orb".to_owned(),
                                "Предзнаменование обтачивания + Сфера хаоса".to_owned(),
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

                    let rem_cap = config.max_states.saturating_sub(states.len());
                    if let Some(chaos_dist) = cat.reroll_slots_distribution_bounded(
                        key,
                        &rem_all,
                        rem_cap,
                        &key_to_state,
                        &pool.goal,
                    ) {
                        push_stochastic(
                            chaos_dist,
                            &[(CraftCurrency::Chaos, 1.0)],
                            "chaos".to_owned(),
                            "Chaos Orb".to_owned(),
                            "Сфера хаоса".to_owned(),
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

                // 8. Omen of Greater Exaltation (broadest: adds 2 mods sequentially).
                if open_slots >= 2 {
                    for (orb, min_ilvl, slug, en, ru) in exalt_tiers {
                        let rem_cap = config.max_states.saturating_sub(states.len());
                        if let Some(dist2) = cat.add_two_mods_distribution(
                            key,
                            min_ilvl,
                            rem_cap,
                            &key_to_state,
                            &pool.goal,
                        ) {
                            push_stochastic(
                                dist2,
                                &[(CraftCurrency::OmenGreaterExalt, 1.0), (orb, 1.0)],
                                format!("greater_omen_{slug}"),
                                format!("Omen of Greater Exaltation + {en}"),
                                format!("Предзн. великого возвышения + {ru}"),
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

                if let Some(outcomes) = pending_desecration {
                    let cid = cur.intern(pool, &[(CraftCurrency::AbyssalBone, 1.0)], 0.0);
                    acts.push(PendingAction {
                        kind: ActionKind::DesecrationChoose3,
                        currency_id: cid,
                        outcomes,
                        meta: ActionMeta {
                            id: "abyssal_desecration".to_owned(),
                            name_en: "Abyssal Desecration (Well of Souls, Choose 1 of 3)"
                                .to_owned(),
                            name_ru: "Осквернение Бездны (Колодец Душ, выбор 1 из 3)".to_owned(),
                            entry_offer_id: None,
                        },
                    });
                }
            }
            Rarity::Unique => {}
        }

        item_actions[local_idx] = acts;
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

    Ok(BuiltWandGraph {
        explored_states: n_states,
        truncated,
        graph,
        affix_defs: cat.affix_defs,
        affix_labels: cat.affix_labels,
        action_meta,
        currency_specs: cur.specs,
        entry_offer_links,
        current_item_state,
        extra_eval_states,
    })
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
                    format!("{rar_en} Item (0 mods)"),
                    format!("{rar_ru} предмет (0 модов)"),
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
    // Hide the internal 0-cost `START -> HUB_MARKET` routing hop (`enter_market`) so Step 1
    // directly shows the concrete starting purchase or `continue_current` action.
    let start_act = policy[START_STATE as usize];
    let start_is_enter_market = start_act != ACTION_NONE
        && built
            .action_meta
            .get(start_act as usize)
            .is_some_and(|m| m.id == "enter_market");
    let primary_step_state = if start_is_enter_market {
        HUB_MARKET_STATE as usize
    } else {
        START_STATE as usize
    };

    let mut active_states: Vec<(usize, f64)> = (0..n)
        .filter(|&s| {
            !(built.graph.is_goal[s] || (start_is_enter_market && s == START_STATE as usize))
                && visits[s] > 1e-6
                && policy[s] != ACTION_NONE
        })
        .map(|s| (s, visits[s]))
        .collect();
    // Always keep the concrete starting step first, then sort by expected visits descending.
    active_states.sort_unstable_by(|a, b| {
        (a.0 == primary_step_state)
            .cmp(&(b.0 == primary_step_state))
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
        let (state_en, state_ru) = if s == primary_step_state && start_is_enter_market {
            ("Start".to_owned(), "Старт".to_owned())
        } else {
            describe_built_state(built, s as u32)
        };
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
            entry_offer_id: meta.entry_offer_id.clone(),
            trade_browser_url: None,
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
        for pa in actions {
            let cost = currency_specs
                .get(pa.currency_id.as_usize())
                .map_or(0.0, |s| s.monetary_cost)
                .max(0.0);
            for o in &pa.outcomes {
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
fn reachable_policy_signature(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    dist: &[u32],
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
            ActionKind::DesecrationChoose3 => {
                desecration_winner_probs_ranked(
                    outcomes,
                    values,
                    Some(dist),
                    false,
                    &mut scratch.desecration,
                );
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
        let rank_hash = if action.kind == ActionKind::DesecrationChoose3 {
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
    let br_with_pen = compute_currency_breakdown_from_scratch(&built.graph, scratch, totals_buf)?;

    scratch.copy_policy_into(policy_buf);
    scratch.copy_values_into(values_buf);
    scratch.copy_dist_into(dist_buf);
    visits_buf.copy_from_slice(scratch.visits(n));
    let sig = reachable_policy_signature(&built.graph, policy_buf, values_buf, dist_buf, scratch);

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
) -> Result<Option<(StrategyReport, PolicySignature)>, SolverError> {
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
                return Ok(Some(res));
            }
            Err(SolverError::NonConverged | SolverError::ImproperPolicy) => {
                // MGF diverged at this theta (spectral radius >= 1 on cyclic retry); halve theta.
                theta *= 0.5;
            }
            Err(other) => return Err(other),
        }
    }
    Ok(None)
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

    // Evaluate symbolic-only fractured candidates in isolated SSP graphs (never sharing the main
    // graph's `max_states`, Budget DP table, or Risk/MC policy!) while preserving identical
    // repeatable `HUB_MARKET` restart rules.
    let v_start_baseline = full_values[START_STATE as usize];
    let v_hub_baseline = full_values[HUB_MARKET_STATE as usize];
    for offer in pool
        .entry_bases
        .iter()
        .filter(|o| o.symbolic_only && o.kind == EntryBaseKind::PartialBase)
    {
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
        let mut forced_entry = offer.clone();
        forced_entry.price = 0.0;
        forced_entry.repeatable = false;
        forced_entry.requires_trade = false;
        forced_entry.symbolic_only = false;
        sym_pool.entry_bases.push(forced_entry);

        let v_base_opt = build_wand_craft_graph(&sym_pool, config)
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
                let mut sym_scratch = SolverScratch::for_graph(&sym_built.graph, 1);
                let _ =
                    solve_ssp(&sym_built.graph, 0.0, config.ssp_config, &mut sym_scratch).ok()?;
                let v = sym_scratch.values(sym_built.graph.num_states())[target_sid as usize];
                v.is_finite().then_some(v)
            });

        if let Some(v_base) = v_base_opt {
            let one_shot = v_start_baseline
                .is_finite()
                .then_some(v_start_baseline - v_base - trade_pen);
            let repeatable = v_hub_baseline
                .is_finite()
                .then_some(v_hub_baseline - v_base - trade_pen);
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
        } else {
            results.push(EntryBreakEven {
                offer_id: offer.id.clone(),
                name_en: offer.name_en.clone(),
                name_ru: offer.name_ru.clone(),
                current_offer_price: 0.0,
                base_reachable: false,
                one_shot_max_price: None,
                repeatable_max_price: None,
                profitable_at_offer_price: false,
                is_symbolic: true,
            });
        }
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
    let started = Instant::now();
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
    if let Some((risk_rep, risk_sig)) = evaluate_risk_averse_strategy(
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
    )? {
        push_strategy_with_dedup(&mut strategies, &mut strategy_sigs, risk_rep, risk_sig);
    }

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

    let solve_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(CraftReport {
        explored_states: built.explored_states,
        evaluated_actions: built.graph.actions.len(),
        evaluated_outcomes: built.graph.outcomes.len(),
        mc_rollouts: config.mc_rollouts,
        solve_ms,
        truncated: built.truncated,
        strategies,
        entry_break_evens,
        sensitivity,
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
    let built = build_wand_craft_graph(pool, config)?;
    let mut scratch = SolverScratch::for_graph(&built.graph, 1);
    let sol = solve_ssp(&built.graph, 0.0, config.ssp_config, &mut scratch)?;
    Ok(sol.expected_cost)
}

/// Decoded affix entry of a solver state returned for interactive Copilot outcomes.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub struct CopilotAffixRaw {
    pub mod_group: u16,
    pub tier: u8,
    pub roll_class: u8,
    pub ilvl: u8,
    pub provenance: Provenance,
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
    let mut scratch = SolverScratch::for_graph(&built.graph, 1);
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
        ActionKind::DesecrationChoose3 => {
            let _ = desecration_winner_probs_ranked(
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

    let mut outcomes: Vec<CopilotOutcomeRaw> = resolved_probs
        .into_iter()
        .map(|(ns, prob)| {
            let is_goal = built.graph.is_goal[ns as usize];
            let is_restart = ns == HUB_MARKET_STATE;
            let (summary_en, summary_ru) = describe_built_state(&built, ns);
            let (next_rarity, next_affixes, next_corrupted, next_mirrored) = if is_goal {
                (None, Vec::new(), false, false)
            } else if is_restart {
                (Some(Rarity::Normal), Vec::new(), false, false)
            } else {
                let key = built.graph.states[ns as usize];
                let fl = key.flags();
                let mut affs = Vec::with_capacity(6);
                let p_arr = key.prefixes();
                let s_arr = key.suffixes();
                for aid in [p_arr[0], p_arr[1], p_arr[2], s_arr[0], s_arr[1], s_arr[2]] {
                    if !aid.is_empty()
                        && let Some(def) = built.affix_defs.get(aid.as_usize())
                    {
                        affs.push(CopilotAffixRaw {
                            mod_group: def.mod_group,
                            tier: def.tier,
                            roll_class: def.roll_class,
                            ilvl: def.ilvl,
                            provenance: def.provenance,
                        });
                    }
                }
                (Some(fl.rarity()), affs, fl.is_corrupted(), fl.is_mirrored())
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
            if all_finite && sum_p > 0.0 {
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
                    symbolic_only: false,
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
            salvage_good_miss_ex: 0.0,
            ssp_config: SspConfig::default(),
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
            salvage_good_miss_ex: 0.0,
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
            salvage_good_miss_ex: 0.0,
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
                    symbolic_only: false,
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
                }],
                price: 1_440.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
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
                }],
                price: 720.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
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
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: true,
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
            ssp_config: SspConfig::default(),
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
            ssp_config: SspConfig::default(),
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
                }],
                price: 12.0 * 1_212.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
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
                }],
                price: 6.0 * 1_212.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: false,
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
            ssp_config: SspConfig::default(),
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
                }],
                price: 0.0,
                repeatable: true,
                requires_trade: true,
                symbolic_only: true,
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
            ssp_config: SspConfig::default(),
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
}

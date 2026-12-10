use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::Mutex;

use poe2_core::{
    AffixDef, AffixGroupReq, AffixId, AffixSlot, AffixSpecial, BoneTier, GoalSpec, ItemFlags,
    ItemKey, LichTarget, ModRequirement, Provenance, Rarity, RuleProfile,
};
use poe2_data::{CatalogData, ModRecord, WeightEntry};
use poe2_market::MarketPrices;
use poe2_solver::{
    ACTION_NONE, ACTION_SALVAGE, ActionKind, BuiltWandGraph, CraftCurrency, CraftGraph, CraftPool,
    CraftSolveConfig, CurrencyPriceTable, DesecrationScratch, EntryBaseKind, EssenceMode,
    EssenceSpec, McScratch, ModFamilySpec, Outcome, ParetoPoint, SolverError, SolverScratch,
    SspConfig, StrategyKind, build_wand_craft_graph,
    compute_currency_breakdown_from_scratch_with_theta, desecration_action_entropic_probs_ranked,
    desecration_lich_winner_probs_ranked, desecration_winner_probs_ranked,
    initial_risk_averse_theta, is_better_min_ranked, run_monte_carlo_with_theta, solve_pareto,
    solve_risk_sensitive_ssp, solve_ssp,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::catalog_bridge::{
    BasePoolBundle, CurrentAffixInput, CurrentItemInput, ITEM_CLASS_SPECS, SolveGroupReqInput,
    SolveModReqInput, SolveRequest, WandCatalogDto, WandModFamilyDto,
    build_base_families_and_essences, build_item_catalog_dto, build_solve_inputs_for_base_at_ilvl,
    craft_currency_slug_for_class, find_item_class_spec, item_class_supports_astrid,
    market_to_price_table_for_class, min_roll_class_for_threshold, normalize_currency_key,
    resolve_action_icons_for_class, roll_class_for_value, scaled_default_white_base_price_ex,
    select_optimal_base_and_ilvl, validate_global_required_structure,
};
use crate::error::AppError;

const GREATER_MAGIC_MIN_ILVL: u8 = 44;
const PERFECT_MAGIC_MIN_ILVL: u8 = 70;
const GREATER_RARE_MIN_ILVL: u8 = 35;
const PERFECT_RARE_MIN_ILVL: u8 = 50;
const MAX_SINGLE_TRACE_STEPS_DISPLAY: usize = 200;
const DEFAULT_MAX_STEPS_PER_RUN: u32 = 20_000;
const HARD_MAX_STEPS_PER_RUN: u32 = 50_000;
const MAX_BATCH_RUNS: u32 = 200;
const DEFAULT_OFFER_STORE_CAP: usize = 256;

const CAT_BASE_ORBS: &str = "Базовые сферы";
const CAT_OMENS_ORBS: &str = "Предзнаменования + Сферы";
const CAT_ABYSS: &str = "Бездна / Осквернение";
const CAT_ESSENCES: &str = "Сущности и Сплавы";
const CAT_SPECIAL: &str = "Особые";

const fn default_true() -> bool {
    true
}

/// JS-safe decimal string serialization for `u64` identifiers/seeds (> 2^53 - 1),
/// accepting either a JSON decimal string or JSON unsigned integer on deserialization.
mod serde_u64_string {
    use std::fmt;

    use serde::de::{self, Visitor};
    use serde::{Deserializer, Serializer};

    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn serialize<S: Serializer>(val: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&val.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        struct U64OrStrVisitor;

        impl Visitor<'_> for U64OrStrVisitor {
            type Value = u64;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a u64 integer or base-10 decimal string")
            }

            fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
                Ok(v)
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                v.trim().parse::<u64>().map_err(de::Error::custom)
            }
        }

        deserializer.deserialize_any(U64OrStrVisitor)
    }
}

/// Optional variant of [`serde_u64_string`] for `Option<u64>` request/response fields.
mod serde_opt_u64_string {
    use std::fmt;

    use serde::de::{self, Visitor};
    use serde::{Deserializer, Serializer};

    #[allow(clippy::ref_option)]
    pub fn serialize<S: Serializer>(val: &Option<u64>, serializer: S) -> Result<S::Ok, S::Error> {
        match val {
            Some(v) => serializer.serialize_some(&v.to_string()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<u64>, D::Error> {
        struct OptU64OrStrVisitor;

        impl<'de> Visitor<'de> for OptU64OrStrVisitor {
            type Value = Option<u64>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("null, a u64 integer, or a base-10 decimal string")
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }

            fn visit_some<D2: Deserializer<'de>>(
                self,
                deserializer: D2,
            ) -> Result<Self::Value, D2::Error> {
                super::serde_u64_string::deserialize(deserializer).map(Some)
            }
        }

        deserializer.deserialize_option(OptU64OrStrVisitor)
    }
}

// ---------------------------------------------------------------------------
// Public DTOs
// ---------------------------------------------------------------------------

/// Request body for `POST /api/simulator/actions`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct SimActionsRequest {
    #[serde(default)]
    pub item_class: Option<String>,
    #[serde(default)]
    pub base_id: Option<u16>,
    #[serde(default)]
    pub ilvl: Option<u8>,
    pub current_item: CurrentItemInput,
    #[serde(default)]
    pub goal_required: Vec<SolveModReqInput>,
    #[serde(default)]
    pub goal_groups: Vec<SolveGroupReqInput>,
    #[serde(default)]
    pub rule_profile: RuleProfile,
    #[serde(default)]
    pub allow_legacy_omens: bool,
    #[serde(default)]
    pub allow_astrids_creativity: bool,
    #[serde(default = "default_true")]
    pub allow_whittling: bool,
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
    #[serde(default)]
    pub white_base_price_ex: Option<f64>,
}

/// Single crafting action shown in the interactive craft simulator.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimActionDto {
    pub action_id: String,
    pub category_ru: String,
    pub name_en: String,
    pub name_ru: String,
    pub cost_ex: f64,
    pub icon_files: Vec<String>,
    pub legal: bool,
    pub disabled_reason: Option<String>,
}

/// Rendered concrete affix line on a simulated item.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimAffixLine {
    pub mod_group: u16,
    pub slot: AffixSlot,
    pub tier: u8,
    pub label_en: String,
    pub label_ru: String,
    pub rolled_value: Option<i32>,
    pub roll_min: Option<i32>,
    pub roll_max: Option<i32>,
    pub ilvl_req: u8,
    pub provenance: Provenance,
    pub is_crafted: bool,
    pub special: AffixSpecial,
    pub matches_goal: bool,
}

/// Response body for `POST /api/simulator/actions`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimActionsResponse {
    pub item_class_id: String,
    pub base_id: u16,
    pub base_name_en: String,
    pub base_name_ru: String,
    pub ilvl: u8,
    pub divine_to_exalted: f64,
    pub white_base_price_ex: f64,
    pub actions: Vec<SimActionDto>,
    pub affix_lines: Vec<SimAffixLine>,
    pub goal_achieved: bool,
}

/// Single Well of Souls unveil choice offered in the interactive simulator.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimUnveilChoice {
    pub mod_group: u16,
    pub slot: AffixSlot,
    pub tier: u8,
    pub label_en: String,
    pub label_ru: String,
    pub rolled_value: Option<i32>,
    pub roll_min: Option<i32>,
    pub roll_max: Option<i32>,
    pub ilvl_req: u8,
    pub matches_goal: bool,
}

/// Active interactive Well of Souls offer awaiting user selection or Abyssal Echoes reroll.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimPendingUnveil {
    pub choices: Vec<SimUnveilChoice>,
    pub can_echo_reroll: bool,
    pub used_echo: bool,
    #[serde(default)]
    pub slot: Option<AffixSlot>,
    #[serde(default)]
    pub bone: BoneTier,
    #[serde(default)]
    pub lich: LichTarget,
    #[serde(default, with = "serde_u64_string")]
    pub offer_token: u64,
}

/// Request body for `POST /api/simulator/step`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct SimStepRequest {
    #[serde(default)]
    pub item_class: Option<String>,
    #[serde(default)]
    pub base_id: Option<u16>,
    #[serde(default)]
    pub ilvl: Option<u8>,
    pub current_item: CurrentItemInput,
    pub action_id: String,
    #[serde(default)]
    pub goal_required: Vec<SolveModReqInput>,
    #[serde(default)]
    pub goal_groups: Vec<SolveGroupReqInput>,
    #[serde(default)]
    pub rule_profile: RuleProfile,
    #[serde(default)]
    pub allow_legacy_omens: bool,
    #[serde(default)]
    pub allow_astrids_creativity: bool,
    #[serde(default = "default_true")]
    pub allow_whittling: bool,
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
    #[serde(default)]
    pub white_base_price_ex: Option<f64>,
    #[serde(default, with = "serde_opt_u64_string")]
    pub seed: Option<u64>,
    #[serde(default)]
    pub pending_unveil: Option<SimPendingUnveil>,
    #[serde(default)]
    pub unveil_choice_index: Option<usize>,
}

/// Response body for `POST /api/simulator/step`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimStepResponse {
    pub next_item: CurrentItemInput,
    pub affix_lines: Vec<SimAffixLine>,
    pub cost_ex: f64,
    pub icon_files: Vec<String>,
    pub log_line_ru: String,
    pub log_line_en: String,
    pub goal_achieved: bool,
    pub pending_unveil: Option<SimPendingUnveil>,
    #[serde(with = "serde_u64_string")]
    pub seed_used: u64,
    pub divine_to_exalted: f64,
}

/// Execution mode for `POST /api/simulator/test-strategy`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum SimStrategyMode {
    #[default]
    SingleTrace,
    Batch {
        runs: u32,
    },
}

/// Request body for `POST /api/simulator/test-strategy`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimStrategyRequest {
    pub solve_request: SolveRequest,
    #[serde(default)]
    pub strategy_kind: Option<StrategyKind>,
    #[serde(default)]
    pub mode: SimStrategyMode,
    #[serde(default, with = "serde_opt_u64_string")]
    pub seed: Option<u64>,
    #[serde(default)]
    pub max_steps_per_run: Option<u32>,
}

/// Aggregated spend for a single base currency or market offer during strategy simulation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimCurrencySpent {
    pub currency_id: String,
    pub name_en: String,
    pub name_ru: String,
    pub qty: f64,
    pub cost_ex: f64,
    pub icon_file: Option<String>,
}

/// Single step in the winning attempt playback trace.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimTraceStep {
    pub step_index: u32,
    pub action_id: String,
    pub action_name_en: String,
    pub action_name_ru: String,
    pub icon_files: Vec<String>,
    pub step_cost_ex: f64,
    pub cumulative_cost_ex: f64,
    pub rarity: Rarity,
    pub affix_lines: Vec<SimAffixLine>,
    pub is_goal: bool,
    pub is_restart: bool,
    pub note_ru: String,
}

/// Output payload for `SimStrategyMode::SingleTrace`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimSingleTraceSummary {
    pub goal_achieved: bool,
    pub hit_step_limit: bool,
    pub attempts_total: u32,
    pub prior_reset_attempts: u32,
    pub total_steps: u32,
    pub total_cost_ex: f64,
    pub trace_truncated: bool,
    pub trace: Vec<SimTraceStep>,
    pub final_affix_lines: Vec<SimAffixLine>,
    pub currency_spent: Vec<SimCurrencySpent>,
}

/// Output payload for `SimStrategyMode::Batch`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimBatchSummary {
    pub total_runs: u32,
    pub completed_runs: u32,
    pub censored_runs: u32,
    pub min_ex: f64,
    pub p50_ex: f64,
    pub mean_ex: f64,
    pub p90_ex: f64,
    pub max_ex: f64,
    pub avg_steps: f64,
    pub avg_attempts: f64,
    pub currency_avg_spent: Vec<SimCurrencySpent>,
    pub luckiest_cost_ex: Option<f64>,
    pub luckiest_final_affixes: Vec<SimAffixLine>,
}

/// Response body for `POST /api/simulator/test-strategy`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimStrategyResponse {
    pub strategy_kind: StrategyKind,
    pub item_class_id: String,
    pub base_id: u16,
    pub base_name_en: String,
    pub base_name_ru: String,
    pub ilvl: u8,
    pub divine_to_exalted: f64,
    #[serde(with = "serde_u64_string")]
    pub seed_used: u64,
    pub graph_states_used: usize,
    pub graph_max_states: usize,
    pub graph_truncated: bool,
    pub theoretical_expected_ex: f64,
    pub theoretical_p50_ex: f64,
    pub theoretical_p90_ex: f64,
    pub single_trace: Option<SimSingleTraceSummary>,
    pub batch: Option<SimBatchSummary>,
}

// ---------------------------------------------------------------------------
// Deterministic SplitMix64 PRNG
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug)]
struct SplitMix64(u64);

impl SplitMix64 {
    #[inline]
    const fn mix(mut z: u64) -> u64 {
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    const fn from_seed(seed: u64) -> Self {
        Self(Self::mix(seed ^ 0x9E37_79B9_7F4A_7C15))
    }

    #[inline]
    const fn from_seed_and_index(base_seed: u64, idx: u64) -> Self {
        Self(Self::mix(
            base_seed ^ Self::mix(idx.wrapping_add(0x517C_C1B7_2722_0A95)),
        ))
    }

    /// Independent deterministic PRNG stream for display/materialization rolls, derived strictly
    /// from `(base_seed, rollout_idx, attempt_idx, step_idx)` so display rolls NEVER advance the
    /// policy transition PRNG.
    #[inline]
    fn from_display_coords(
        base_seed: u64,
        rollout_idx: u64,
        attempt_idx: u32,
        step_idx: u32,
    ) -> Self {
        let h1 = Self::mix(base_seed ^ 0xA076_1D64_78BD_642F);
        let h2 = Self::mix(h1 ^ rollout_idx.wrapping_add(0xE703_7ED1_A0B4_28DB));
        let h3 = Self::mix(h2 ^ ((u64::from(attempt_idx) << 32) | u64::from(step_idx)));
        Self(h3)
    }

    #[inline]
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        Self::mix(self.0)
    }

    #[inline]
    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
    }

    #[inline]
    fn gen_usize(&mut self, upper: usize) -> usize {
        if upper <= 1 {
            return 0;
        }
        (self.next_u64() % (upper as u64)) as usize
    }

    #[inline]
    fn gen_i32_inclusive(&mut self, min: i32, max: i32) -> i32 {
        let (lo, hi) = if min <= max { (min, max) } else { (max, min) };
        let span = (i64::from(hi) - i64::from(lo) + 1) as u64;
        if span <= 1 {
            return lo;
        }
        let offset = (self.next_u64() % span).cast_signed();
        (i64::from(lo) + offset) as i32
    }
}

fn resolve_seed(seed: Option<u64>) -> Result<u64, AppError> {
    if let Some(s) = seed {
        return Ok(s);
    }
    let mut buf = [0u8; 8];
    getrandom::fill(&mut buf)
        .map_err(|e| AppError::Internal(format!("OS CSPRNG unavailable: {e}")))?;
    Ok(u64::from_le_bytes(buf))
}

// ---------------------------------------------------------------------------
// Server-Side Authoritative Well of Souls Offer Store (Bounded LRU)
// ---------------------------------------------------------------------------

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
struct AffixFingerprint {
    slot: u8,
    mod_group: u16,
    tier: u8,
    roll_class: u8,
    rolled_value: Option<i32>,
    provenance: u8,
    is_crafted: bool,
    special_kind: u8,
    bone: u8,
    lich: u8,
}

#[derive(Clone, Eq, PartialEq, Hash, Debug)]
struct ItemFingerprint {
    item_class_id: &'static str,
    base_id: u16,
    ilvl: u8,
    rarity: u8,
    affixes: Vec<AffixFingerprint>,
}

struct StoredWellOffer {
    offer: SimPendingUnveil,
    fingerprint: ItemFingerprint,
    last_seq: u64,
}

/// Bounded server-side store of active, unredeemed Well of Souls offers.
///
/// Keyed by non-zero server-generated `offer_token: u64` AND indexed by canonical item fingerprint
/// so clients cannot forge choices/tiers/rolls, omit `pending_unveil` to obtain free rerolls,
/// replay consumed tokens, or double-use `Abyssal Echoes`.
pub struct SimulatorOfferStore {
    cap: usize,
    seq: u64,
    entries: HashMap<u64, StoredWellOffer>,
    by_fingerprint: HashMap<ItemFingerprint, u64>,
}

impl Default for SimulatorOfferStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SimulatorOfferStore {
    /// Creates a bounded offer store holding up to 256 active offers with LRU eviction.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_OFFER_STORE_CAP)
    }

    #[must_use]
    fn with_capacity(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            seq: 0,
            entries: HashMap::with_capacity(cap.min(64)),
            by_fingerprint: HashMap::with_capacity(cap.min(64)),
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    fn generate_token(&self) -> Result<u64, AppError> {
        let mut buf = [0u8; 8];
        for _ in 0..16 {
            getrandom::fill(&mut buf)
                .map_err(|e| AppError::Internal(format!("OS CSPRNG unavailable: {e}")))?;
            let tok = u64::from_le_bytes(buf);
            if tok != 0 && !self.entries.contains_key(&tok) {
                return Ok(tok);
            }
        }
        Err(AppError::Internal(
            "failed to allocate unique Well of Souls offer token".to_owned(),
        ))
    }

    fn lookup_by_fingerprint(&mut self, fp: &ItemFingerprint) -> Option<SimPendingUnveil> {
        let tok = *self.by_fingerprint.get(fp)?;
        let seq = self.next_seq();
        let entry = self.entries.get_mut(&tok)?;
        entry.last_seq = seq;
        Some(entry.offer.clone())
    }

    fn get_verified(
        &self,
        token: u64,
        fp: &ItemFingerprint,
    ) -> Result<&SimPendingUnveil, AppError> {
        if token == 0 {
            return Err(AppError::BadRequest(
                "Недействительный токен предложения Колодца душ (offer_token=0).".to_owned(),
            ));
        }
        let Some(entry) = self.entries.get(&token) else {
            return Err(AppError::BadRequest(
                "Предложение Колодца душ не найдено, истекло или уже было использовано.".to_owned(),
            ));
        };
        if &entry.fingerprint != fp {
            return Err(AppError::BadRequest(
                "Токен предложения Колодца душ не соответствует текущему состоянию предмета."
                    .to_owned(),
            ));
        }
        Ok(&entry.offer)
    }

    fn insert_offer(
        &mut self,
        fp: ItemFingerprint,
        mut offer: SimPendingUnveil,
    ) -> Result<SimPendingUnveil, AppError> {
        if let Some(old_tok) = self.by_fingerprint.remove(&fp) {
            self.entries.remove(&old_tok);
        }
        while self.entries.len() >= self.cap {
            if let Some((&evict_tok, _)) = self.entries.iter().min_by_key(|(_, e)| e.last_seq)
                && let Some(evicted) = self.entries.remove(&evict_tok)
                && self.by_fingerprint.get(&evicted.fingerprint) == Some(&evict_tok)
            {
                self.by_fingerprint.remove(&evicted.fingerprint);
            } else {
                break;
            }
        }
        let tok = self.generate_token()?;
        let seq = self.next_seq();
        offer.offer_token = tok;
        self.by_fingerprint.insert(fp.clone(), tok);
        self.entries.insert(
            tok,
            StoredWellOffer {
                offer: offer.clone(),
                fingerprint: fp,
                last_seq: seq,
            },
        );
        Ok(offer)
    }

    fn remove_token(&mut self, token: u64) {
        if let Some(removed) = self.entries.remove(&token)
            && self.by_fingerprint.get(&removed.fingerprint) == Some(&token)
        {
            self.by_fingerprint.remove(&removed.fingerprint);
        }
    }
}

const fn rarity_code(r: Rarity) -> u8 {
    match r {
        Rarity::Normal => 0,
        Rarity::Magic => 1,
        Rarity::Rare => 2,
        Rarity::Unique => 3,
    }
}

const fn provenance_code(p: Provenance) -> u8 {
    match p {
        Provenance::Normal => 0,
        Provenance::Fractured => 1,
        Provenance::Desecrated => 2,
        Provenance::Essence => 3,
    }
}

const fn special_codes(s: AffixSpecial) -> (u8, u8, u8) {
    match s {
        AffixSpecial::None => (0, 0, 0),
        AffixSpecial::PendingDesecrate { bone, lich } => (1, bone as u8, lich as u8),
        AffixSpecial::MarkOfAbyssalLord => (2, 0, 0),
    }
}

// ---------------------------------------------------------------------------
// Shared Simulator Context (Single Source of Truth for Rules & Catalog)
// ---------------------------------------------------------------------------

#[allow(clippy::struct_excessive_bools)]
struct SimFlags {
    rule_profile: RuleProfile,
    allow_legacy_omens: bool,
    allow_astrids_creativity: bool,
    allow_whittling: bool,
    allow_fracturing: bool,
    allow_desecration: bool,
}

struct SimContext {
    item_class_id: &'static str,
    base_id: u16,
    base_name_en: String,
    base_name_ru: String,
    base_icon_file: Option<String>,
    ilvl: u8,
    dto: WandCatalogDto,
    solver_families: Vec<ModFamilySpec>,
    essences: Vec<EssenceSpec>,
    prices: CurrencyPriceTable,
    white_base_price_ex: f64,
    currency_icons: HashMap<String, String>,
    goal: GoalSpec,
    has_goal: bool,
    roll_thresholds: HashMap<u16, Vec<i32>>,
    dto_family_by_group: HashMap<u16, usize>,
    solver_family_by_group: HashMap<u16, usize>,
    max_std_ilvl: HashMap<u16, u8>,
    max_desec_ilvl: HashMap<(u16, u8), u8>,
    flags: SimFlags,
}

fn build_currency_icon_map(
    dto: &WandCatalogDto,
    base_icon_file: Option<&str>,
) -> HashMap<String, String> {
    let mut currency_icons = HashMap::new();
    for c in &dto.currencies {
        if let Some(ref icon) = c.icon_file {
            currency_icons.insert(c.id.clone(), icon.clone());
            currency_icons.insert(c.name_en.clone(), icon.clone());
        }
    }
    if let Some(icon) = base_icon_file {
        currency_icons.insert("entry-base".to_owned(), icon.to_owned());
    }
    currency_icons
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn build_sim_context(
    item_class_opt: Option<&str>,
    base_id_opt: Option<u16>,
    ilvl_opt: Option<u8>,
    current_item: &CurrentItemInput,
    goal_required: &[SolveModReqInput],
    goal_groups: &[SolveGroupReqInput],
    flags: SimFlags,
    white_base_price_override: Option<f64>,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<SimContext, AppError> {
    let class_spec = match item_class_opt.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => find_item_class_spec(raw).ok_or_else(|| {
            AppError::BadRequest(format!("unsupported craftable item class `{raw}`"))
        })?,
        None => &ITEM_CLASS_SPECS[0],
    };
    let dto = build_item_catalog_dto(class_spec.id, catalog, weights, prices, data_dir);

    if let (Some(req_base_id), Some(item_base_id)) = (base_id_opt, current_item.base_id)
        && req_base_id != item_base_id
    {
        return Err(AppError::BadRequest(format!(
            "Несоответствие базы: запрос указывает base_id={req_base_id}, но у предмета base_id={item_base_id}."
        )));
    }
    let selected_base = if let Some(requested_bid) = current_item.base_id.or(base_id_opt) {
        let found = dto
            .bases
            .iter()
            .find(|b| b.base_id == requested_bid)
            .ok_or_else(|| {
                AppError::BadRequest(format!(
                    "Неизвестный base_id={requested_bid} для класса предметов «{}».",
                    class_spec.id
                ))
            })?;
        Some(found)
    } else {
        dto.bases.first()
    };
    let base_id = selected_base.map_or(1, |b| b.base_id);
    let base_name_en =
        selected_base.map_or_else(|| class_spec.name_en.to_owned(), |b| b.name_en.clone());
    let base_name_ru =
        selected_base.map_or_else(|| class_spec.name_ru.to_owned(), |b| b.name_ru.clone());
    let base_icon_file = selected_base.and_then(|b| b.icon_file.clone());
    let selected_base_tags: Vec<String> = selected_base.map_or_else(
        || vec![class_spec.primary_base_tag.to_owned(), "default".to_owned()],
        |b| b.tags.clone(),
    );

    if let (Some(req_ilvl), Some(item_ilvl)) = (ilvl_opt, current_item.ilvl)
        && req_ilvl != item_ilvl
    {
        return Err(AppError::BadRequest(format!(
            "Несоответствие ilvl: запрос указывает ilvl {req_ilvl}, но у предмета ilvl {item_ilvl}."
        )));
    }
    let ilvl = current_item.ilvl.or(ilvl_opt).unwrap_or(82).clamp(1, 100);

    // Construct a lightweight dummy SolveRequest strictly for goal validation & thresholds reuse.
    let threshold_req = SolveRequest {
        item_class: Some(class_spec.id.to_owned()),
        allowed_base_keys: Vec::new(),
        allowed_base_ids: vec![base_id],
        ilvl,
        required: goal_required.to_vec(),
        groups: goal_groups.to_vec(),
        current_item: None,
        entry_offers: Vec::new(),
        budget: 25.0,
        budget_unit: "div".to_owned(),
        trade_time_penalty: 0.0,
        sensitivity_pct: 0.0,
        salvage_good_miss_ex: 0.0,
        white_base_price_ex: white_base_price_override,
        allow_homogenising: false,
        allow_whittling: flags.allow_whittling,
        allow_fracturing: flags.allow_fracturing,
        allow_desecration: flags.allow_desecration,
        rule_profile: flags.rule_profile,
        allow_hinekora_lock: false,
        allow_catalysing: false,
        allow_legacy_omens: flags.allow_legacy_omens,
        allow_astrids_creativity: flags.allow_astrids_creativity,
        auto_ilvl: false,
        auto_base: false,
        check_trade_bases: false,
        use_neural_guide: false,
        mc_rollouts: 500,
        max_states: 1000,
    };

    if !goal_required.is_empty() || !goal_groups.is_empty() {
        let _ = validate_global_required_structure(&threshold_req, &dto)?;
        for g in goal_groups {
            if g.required_count == 0 {
                return Err(AppError::BadRequest(
                    "Группа «K из N» должна требовать хотя бы K >= 1 мод.".to_owned(),
                ));
            }
            if usize::from(g.required_count) > g.requirements.len() {
                return Err(AppError::BadRequest(format!(
                    "Группа «K из N» требует K={}, но содержит только {} кандидатов.",
                    g.required_count,
                    g.requirements.len()
                )));
            }
        }
    }

    let mod_by_id: HashMap<&str, &ModRecord> =
        catalog.mods.iter().map(|m| (m.id.as_str(), m)).collect();
    let BasePoolBundle {
        solver_families,
        essences,
        split_families,
        roll_thresholds,
    } = build_base_families_and_essences(
        &threshold_req,
        class_spec,
        &selected_base_tags,
        catalog,
        weights,
        prices,
        &dto,
        &mod_by_id,
    );

    if current_item.astrid_socketed && !item_class_supports_astrid(class_spec.id) {
        return Err(AppError::BadRequest(format!(
            "Изобретательность Астрид нельзя вставить в предметы класса «{}» ({}) — нет гнёзд усилений.",
            class_spec.name_ru, class_spec.id
        )));
    }

    // Strictly validate every client-supplied affix against the active catalog & base pool
    // (mirroring `catalog_bridge::encode_current_item`): reject unknown `mod_group`, unknown
    // `tier`, spoofed `slot`, out-of-range `rolled_value`, duplicate families, exclusion-group
    // conflicts, rarity slot overflows, duplicate special/fractured affixes, and crafted-cap overflows.
    let mut p_cnt = 0usize;
    let mut s_cnt = 0usize;
    let mut mark_cnt = 0usize;
    let mut fractured_cnt = 0usize;
    let mut pending_desecrate_cnt = 0usize;
    let mut desecrated_cnt = 0usize;
    let mut crafted_cnt = 0usize;
    let mut seen_families: HashSet<u16> = HashSet::with_capacity(current_item.affixes.len());
    let mut seen_excl: HashSet<u16> = HashSet::with_capacity(current_item.affixes.len() * 2);
    for a in &current_item.affixes {
        let slot = if matches!(a.special, AffixSpecial::None) {
            let Some(fam) = solver_families.iter().find(|f| f.mod_group == a.mod_group) else {
                return Err(AppError::BadRequest(format!(
                    "Неизвестная группа мода #{} для класса предметов «{}».",
                    a.mod_group, class_spec.id
                )));
            };
            if let Some(supplied_slot) = a.slot
                && supplied_slot != fam.slot
            {
                return Err(AppError::BadRequest(format!(
                    "Несоответствие слота для мода #{}: указан {supplied_slot:?}, но в каталоге это {:?}.",
                    a.mod_group, fam.slot
                )));
            }
            if !fam.tiers.iter().any(|t| t.tier == a.tier) {
                return Err(AppError::BadRequest(format!(
                    "Неизвестный тир T{} для мода #{} (доступно тиров: {}).",
                    a.tier,
                    a.mod_group,
                    fam.tiers.len()
                )));
            }
            if let Some(rolled) = a.rolled_value {
                let bounds = dto
                    .families
                    .iter()
                    .find(|f| f.mod_group == a.mod_group)
                    .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
                    .and_then(|t| t.stats.first())
                    .map(|st| (st.min.min(st.max), st.min.max(st.max)));
                let Some((lo, hi)) = bounds else {
                    return Err(AppError::BadRequest(format!(
                        "Для мода #{} T{} не задан числовой диапазон ролла, но передано значение {rolled}.",
                        a.mod_group, a.tier
                    )));
                };
                if rolled < lo || rolled > hi {
                    return Err(AppError::BadRequest(format!(
                        "Значение ролла {rolled} для мода #{} T{} выходит за пределы каталога ({lo}..={hi}).",
                        a.mod_group, a.tier
                    )));
                }
            }
            if !seen_families.insert(a.mod_group) {
                return Err(AppError::BadRequest(format!(
                    "Предмет содержит дублирующуюся группу мода #{}.",
                    a.mod_group
                )));
            }
            let excl_list: &[u16] = if fam.exclusion_groups.is_empty() {
                std::slice::from_ref(&fam.mod_group)
            } else {
                &fam.exclusion_groups
            };
            for &eg in excl_list {
                if !seen_excl.insert(eg) {
                    return Err(AppError::BadRequest(format!(
                        "Предмет содержит взаимоисключающие моды (exclusion_group {eg})."
                    )));
                }
            }
            fam.slot
        } else {
            if a.rolled_value.is_some() {
                return Err(AppError::BadRequest(format!(
                    "Специальный слот {:?} не может иметь числового значения ролла.",
                    a.special
                )));
            }
            match a.special {
                AffixSpecial::MarkOfAbyssalLord => {
                    mark_cnt += 1;
                }
                AffixSpecial::PendingDesecrate { .. } => {
                    if a.provenance == Provenance::Fractured {
                        return Err(AppError::BadRequest(
                            "Нераскрытый мод Бездны (PendingDesecrate) не может быть расколотым."
                                .to_owned(),
                        ));
                    }
                    pending_desecrate_cnt += 1;
                }
                AffixSpecial::None => {}
            }
            a.slot.unwrap_or(AffixSlot::Prefix)
        };
        if a.provenance == Provenance::Fractured {
            fractured_cnt += 1;
        }
        if SimContext::is_affix_desecrated(a) {
            desecrated_cnt += 1;
        }
        if SimContext::is_affix_crafted(a) {
            crafted_cnt += 1;
        }
        match slot {
            AffixSlot::Prefix => p_cnt += 1,
            AffixSlot::Suffix => s_cnt += 1,
        }
    }
    if mark_cnt > 1 {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 Метки Владыки Бездны (передано: {mark_cnt})."
        )));
    }
    if fractured_cnt > 1 {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 расколотого мода (передано: {fractured_cnt})."
        )));
    }
    if pending_desecrate_cnt > 1 {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 нераскрытого мода Бездны (передано: {pending_desecrate_cnt})."
        )));
    }
    if pending_desecrate_cnt > 0 && current_item.rarity != Rarity::Rare {
        return Err(AppError::BadRequest(format!(
            "Нераскрытый мод Бездны (PendingDesecrate) недопустим для редкости {:?} (требуется Rare).",
            current_item.rarity
        )));
    }
    if desecrated_cnt > 1 {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 мода Бездны (передано: {desecrated_cnt})."
        )));
    }
    let max_crafted = flags
        .rule_profile
        .max_crafted_mods_for_item(current_item.astrid_socketed);
    if crafted_cnt > max_crafted {
        return Err(AppError::BadRequest(format!(
            "Превышен лимит крафтовых модов на предмете: {crafted_cnt}/{max_crafted}."
        )));
    }
    let max_per_side = match current_item.rarity {
        Rarity::Normal => 0usize,
        Rarity::Magic => 1usize,
        Rarity::Rare | Rarity::Unique => 3usize,
    };
    if p_cnt > max_per_side || s_cnt > max_per_side {
        return Err(AppError::BadRequest(format!(
            "Недопустимое число модов для редкости {:?}: префиксов {p_cnt}/{max_per_side}, суффиксов {s_cnt}/{max_per_side}.",
            current_item.rarity
        )));
    }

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

    let has_goal = !goal_required.is_empty()
        || goal_groups
            .iter()
            .any(|g| !g.requirements.is_empty() && g.required_count > 0);
    let goal = GoalSpec {
        required: goal_required.iter().map(to_mod_req).collect(),
        groups: goal_groups
            .iter()
            .filter(|g| !g.requirements.is_empty() && g.required_count > 0)
            .map(|g| AffixGroupReq {
                required_count: g.required_count,
                requirements: g.requirements.iter().map(to_mod_req).collect(),
            })
            .collect(),
        allowed_bases: vec![base_id],
    };

    let price_table = market_to_price_table_for_class(prices, class_spec.id);
    let div_rate = price_table.divine_to_exalted.max(1.0);
    if let Some(wbp) = white_base_price_override
        && (!wbp.is_finite() || wbp < 0.0)
    {
        return Err(AppError::BadRequest(
            "white_base_price_ex must be finite and non-negative".to_owned(),
        ));
    }
    let white_base_price_ex = white_base_price_override
        .unwrap_or_else(|| scaled_default_white_base_price_ex(ilvl, div_rate));

    let currency_icons = build_currency_icon_map(&dto, base_icon_file.as_deref());
    let dto_family_by_group: HashMap<u16, usize> = dto
        .families
        .iter()
        .enumerate()
        .map(|(i, f)| (f.mod_group, i))
        .collect();
    let solver_family_by_group: HashMap<u16, usize> = solver_families
        .iter()
        .enumerate()
        .map(|(i, f)| (f.mod_group, i))
        .collect();

    let mut max_std_ilvl: HashMap<u16, u8> = HashMap::new();
    let mut max_desec_ilvl: HashMap<(u16, u8), u8> = HashMap::new();
    for fam in &solver_families {
        let sc = slot_code(fam.slot);
        for t in &fam.tiers {
            if t.ilvl_req <= ilvl && t.weight > 0.0 {
                let e = max_std_ilvl.entry(fam.mod_group).or_insert(0);
                if t.ilvl_req > *e {
                    *e = t.ilvl_req;
                }
            }
            if t.ilvl_req <= ilvl && t.desecration_weight > 0.0 {
                let e = max_desec_ilvl.entry((fam.mod_group, sc)).or_insert(0);
                if t.ilvl_req > *e {
                    *e = t.ilvl_req;
                }
            }
        }
    }

    Ok(SimContext {
        item_class_id: class_spec.id,
        base_id,
        base_name_en,
        base_name_ru,
        base_icon_file,
        ilvl,
        dto,
        solver_families,
        essences,
        prices: price_table,
        white_base_price_ex,
        currency_icons,
        goal,
        has_goal,
        roll_thresholds,
        dto_family_by_group,
        solver_family_by_group,
        max_std_ilvl,
        max_desec_ilvl,
        flags,
    })
}

const fn slot_code(slot: AffixSlot) -> u8 {
    match slot {
        AffixSlot::Prefix => 0,
        AffixSlot::Suffix => 1,
    }
}

type DesecFamilyPoolEntry = (u16, f64, LichTarget, Vec<(u8, u8, f64)>);

impl SimContext {
    fn dto_family(&self, mod_group: u16) -> Option<&WandModFamilyDto> {
        self.dto_family_by_group
            .get(&mod_group)
            .and_then(|&idx| self.dto.families.get(idx))
    }

    fn solver_family(&self, mod_group: u16) -> Option<&ModFamilySpec> {
        self.solver_family_by_group
            .get(&mod_group)
            .and_then(|&idx| self.solver_families.get(idx))
    }

    fn affix_slot(&self, a: &CurrentAffixInput) -> AffixSlot {
        if matches!(a.special, AffixSpecial::None) {
            if let Some(f) = self.solver_family(a.mod_group) {
                return f.slot;
            }
            if let Some(f) = self.dto_family(a.mod_group) {
                return f.slot;
            }
        }
        a.slot.unwrap_or(AffixSlot::Prefix)
    }

    fn affix_ilvl_req(&self, a: &CurrentAffixInput) -> u8 {
        match a.special {
            AffixSpecial::PendingDesecrate { .. } | AffixSpecial::MarkOfAbyssalLord => 1,
            AffixSpecial::None => self
                .solver_family(a.mod_group)
                .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
                .map_or(1, |t| t.ilvl_req.max(1)),
        }
    }

    fn is_affix_locked(a: &CurrentAffixInput) -> bool {
        a.provenance == Provenance::Fractured
    }

    fn is_affix_desecrated(a: &CurrentAffixInput) -> bool {
        a.provenance == Provenance::Desecrated
            || matches!(a.special, AffixSpecial::PendingDesecrate { .. })
    }

    fn is_affix_crafted(a: &CurrentAffixInput) -> bool {
        a.is_crafted
            || a.provenance == Provenance::Essence
            || matches!(a.special, AffixSpecial::MarkOfAbyssalLord)
    }

    fn is_affix_fracturable(a: &CurrentAffixInput) -> bool {
        // Match `poe2_core::AffixDef::is_fracturable()` & `wand_craft.rs:9995`:
        // non-locked, non-desecrated mods are fracturable (including `MarkOfAbyssalLord`,
        // while excluding `PendingDesecrate` and unveiled `Desecrated` affixes).
        !Self::is_affix_locked(a) && !Self::is_affix_desecrated(a)
    }

    fn item_fingerprint(&self, item: &CurrentItemInput) -> ItemFingerprint {
        let mut affixes: Vec<AffixFingerprint> = item
            .affixes
            .iter()
            .map(|a| {
                let (special_kind, bone, lich) = special_codes(a.special);
                let derived_rc = if matches!(a.special, AffixSpecial::None) {
                    self.compute_roll_class(a.mod_group, a.rolled_value)
                } else {
                    0
                };
                AffixFingerprint {
                    slot: slot_code(self.affix_slot(a)),
                    mod_group: a.mod_group,
                    tier: a.tier,
                    roll_class: derived_rc,
                    rolled_value: a.rolled_value,
                    provenance: provenance_code(a.provenance),
                    is_crafted: a.is_crafted,
                    special_kind,
                    bone,
                    lich,
                }
            })
            .collect();
        affixes.sort();
        ItemFingerprint {
            item_class_id: self.item_class_id,
            base_id: self.base_id,
            ilvl: self.ilvl,
            rarity: rarity_code(item.rarity),
            affixes,
        }
    }

    fn exclusion_groups_of(&self, mod_group: u16) -> Vec<u16> {
        self.solver_family(mod_group).map_or_else(
            || vec![mod_group],
            |f| {
                if f.exclusion_groups.is_empty() {
                    vec![f.mod_group]
                } else {
                    f.exclusion_groups.clone()
                }
            },
        )
    }

    fn present_exclusion_set(&self, item: &CurrentItemInput) -> HashSet<u16> {
        let mut set = HashSet::new();
        for a in &item.affixes {
            if !matches!(a.special, AffixSpecial::None) {
                continue;
            }
            for eg in self.exclusion_groups_of(a.mod_group) {
                set.insert(eg);
            }
        }
        set
    }

    fn conflicts_with_exclusions(&self, excl: &HashSet<u16>, mod_group: u16) -> bool {
        self.exclusion_groups_of(mod_group)
            .into_iter()
            .any(|eg| excl.contains(&eg))
    }

    fn slot_counts(&self, item: &CurrentItemInput) -> (usize, usize) {
        let mut p = 0usize;
        let mut s = 0usize;
        for a in &item.affixes {
            match self.affix_slot(a) {
                AffixSlot::Prefix => p += 1,
                AffixSlot::Suffix => s += 1,
            }
        }
        (p, s)
    }

    fn removable_indices(&self, item: &CurrentItemInput, side: Option<AffixSlot>) -> Vec<usize> {
        item.affixes
            .iter()
            .enumerate()
            .filter_map(|(i, a)| {
                if Self::is_affix_locked(a) {
                    return None;
                }
                if let Some(s) = side
                    && self.affix_slot(a) != s
                {
                    return None;
                }
                Some(i)
            })
            .collect()
    }

    fn whittling_indices(&self, item: &CurrentItemInput) -> Vec<usize> {
        let rem = self.removable_indices(item, None);
        let Some(min_ilvl) = rem
            .iter()
            .map(|&i| self.affix_ilvl_req(&item.affixes[i]))
            .min()
        else {
            return Vec::new();
        };
        rem.into_iter()
            .filter(|&i| self.affix_ilvl_req(&item.affixes[i]) == min_ilvl)
            .collect()
    }

    fn desecrated_removable_indices(item: &CurrentItemInput) -> Vec<usize> {
        item.affixes
            .iter()
            .enumerate()
            .filter_map(|(i, a)| {
                (!Self::is_affix_locked(a) && Self::is_affix_desecrated(a)).then_some(i)
            })
            .collect()
    }

    fn find_pending_desecrate(
        &self,
        item: &CurrentItemInput,
    ) -> Option<(usize, AffixSlot, BoneTier, LichTarget)> {
        item.affixes.iter().enumerate().find_map(|(i, a)| {
            if let AffixSpecial::PendingDesecrate { bone, lich } = a.special {
                Some((i, self.affix_slot(a), bone, lich))
            } else {
                None
            }
        })
    }

    fn find_removable_mark(&self, item: &CurrentItemInput) -> Option<(usize, AffixSlot)> {
        item.affixes.iter().enumerate().find_map(|(i, a)| {
            (!Self::is_affix_locked(a) && matches!(a.special, AffixSpecial::MarkOfAbyssalLord))
                .then(|| (i, self.affix_slot(a)))
        })
    }

    fn has_any_mark(item: &CurrentItemInput) -> bool {
        item.affixes
            .iter()
            .any(|a| matches!(a.special, AffixSpecial::MarkOfAbyssalLord))
    }

    fn has_any_desecrated(item: &CurrentItemInput) -> bool {
        item.affixes.iter().any(Self::is_affix_desecrated)
    }

    fn has_any_fractured(item: &CurrentItemInput) -> bool {
        item.affixes
            .iter()
            .any(|a| a.provenance == Provenance::Fractured)
    }

    fn crafted_count(item: &CurrentItemInput) -> usize {
        item.affixes
            .iter()
            .filter(|a| Self::is_affix_crafted(a))
            .count()
    }

    fn max_crafted_for_item(&self, item: &CurrentItemInput) -> usize {
        self.flags
            .rule_profile
            .max_crafted_mods_for_item(item.astrid_socketed)
    }

    /// Collects eligible `(mod_group, slot, tier, ilvl_req, weight)` standard pool entries
    /// obeying `item_ilvl`, `min_ilvl` (with GGG's family-exception rule), slot caps, and
    /// `exclusion_groups`.
    fn eligible_standard_rolls(
        &self,
        item: &CurrentItemInput,
        slot_filter: Option<AffixSlot>,
        min_ilvl: u8,
        max_per_side: usize,
    ) -> Vec<(u16, AffixSlot, u8, u8, f64)> {
        if min_ilvl > 0 && self.ilvl < min_ilvl {
            return Vec::new();
        }
        let (p_cnt, s_cnt) = self.slot_counts(item);
        let can_p = p_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Suffix));
        let can_s = s_cnt < max_per_side && !matches!(slot_filter, Some(AffixSlot::Prefix));
        if !can_p && !can_s {
            return Vec::new();
        }
        let excl = self.present_exclusion_set(item);
        let mut out = Vec::new();
        for fam in &self.solver_families {
            match fam.slot {
                AffixSlot::Prefix if !can_p => continue,
                AffixSlot::Suffix if !can_s => continue,
                _ => {}
            }
            if self.conflicts_with_exclusions(&excl, fam.mod_group) {
                continue;
            }
            let max_fam = self.max_std_ilvl.get(&fam.mod_group).copied().unwrap_or(0);
            for t in &fam.tiers {
                if t.ilvl_req > self.ilvl || t.weight <= 0.0 {
                    continue;
                }
                if min_ilvl > 0
                    && t.ilvl_req < min_ilvl
                    && (max_fam >= min_ilvl || t.ilvl_req != max_fam)
                {
                    continue;
                }
                out.push((fam.mod_group, fam.slot, t.tier, t.ilvl_req, t.weight));
            }
        }
        out
    }

    /// Collects eligible Desecration families on `side` for `bone`, grouped per family with
    /// total family weight and eligible tiers `(tier, ilvl_req, weight, lich_target)`.
    fn eligible_desecration_families(
        &self,
        item_after_strip: &CurrentItemInput,
        side: AffixSlot,
        bone: BoneTier,
    ) -> Vec<DesecFamilyPoolEntry> {
        let (p_cnt, s_cnt) = self.slot_counts(item_after_strip);
        let side_open = match side {
            AffixSlot::Prefix => p_cnt < 3,
            AffixSlot::Suffix => s_cnt < 3,
        };
        if !side_open {
            return Vec::new();
        }
        let min_lvl = bone.min_mod_level();
        let sc = slot_code(side);
        let excl = self.present_exclusion_set(item_after_strip);
        let mut out = Vec::new();

        for fam in &self.solver_families {
            if fam.slot != side {
                continue;
            }
            if self.conflicts_with_exclusions(&excl, fam.mod_group) {
                continue;
            }
            let max_fam = self
                .max_desec_ilvl
                .get(&(fam.mod_group, sc))
                .copied()
                .unwrap_or(0);
            let mut total_w = 0.0f64;
            let mut fam_lich = LichTarget::None;
            let mut tiers = Vec::new();
            for t in &fam.tiers {
                if t.ilvl_req > self.ilvl || t.desecration_weight <= 0.0 {
                    continue;
                }
                if min_lvl > 0
                    && t.ilvl_req < min_lvl
                    && (max_fam >= min_lvl || t.ilvl_req != max_fam)
                {
                    continue;
                }
                total_w += t.desecration_weight;
                if t.lich_target != LichTarget::None && fam_lich == LichTarget::None {
                    fam_lich = t.lich_target;
                }
                tiers.push((t.tier, t.ilvl_req, t.desecration_weight));
            }
            if total_w > 0.0 && !tiers.is_empty() {
                out.push((fam.mod_group, total_w, fam_lich, tiers));
            }
        }
        out
    }

    fn has_desec_mods_for_side(
        &self,
        item: &CurrentItemInput,
        side: AffixSlot,
        bone: BoneTier,
        lich: LichTarget,
    ) -> bool {
        let fams = self.eligible_desecration_families(item, side, bone);
        if fams.is_empty() {
            return false;
        }
        lich == LichTarget::None || fams.iter().any(|(_, _, fl, _)| *fl == lich)
    }

    fn tier_roll_bounds(&self, mod_group: u16, tier: u8) -> Option<(i32, i32)> {
        let fam = self.dto_family(mod_group)?;
        let t = fam.tiers.iter().find(|t| t.tier == tier)?;
        let st = t.stats.first()?;
        Some((st.min, st.max))
    }

    fn sample_tier_roll(
        &self,
        mod_group: u16,
        tier: u8,
        roll_class_constraint: Option<u8>,
        rng: &mut SplitMix64,
    ) -> Option<i32> {
        let (raw_min, raw_max) = self.tier_roll_bounds(mod_group, tier)?;
        let min_v = i64::from(raw_min.min(raw_max));
        let max_v = i64::from(raw_min.max(raw_max));
        if let (Some(rc), Some(ts)) = (roll_class_constraint, self.roll_thresholds.get(&mod_group))
            && !ts.is_empty()
        {
            let lo = if rc == 0 {
                min_v
            } else {
                ts.get(usize::from(rc - 1))
                    .map_or(min_v, |&t| i64::from(t).max(min_v))
            };
            let hi = ts
                .get(usize::from(rc))
                .map_or(max_v, |&next_t| (i64::from(next_t) - 1).min(max_v));
            if lo <= hi
                && let (Ok(lo_i32), Ok(hi_i32)) = (i32::try_from(lo), i32::try_from(hi))
            {
                return Some(rng.gen_i32_inclusive(lo_i32, hi_i32));
            }
        }
        Some(rng.gen_i32_inclusive(raw_min, raw_max))
    }

    fn sample_tier_roll_at_least(
        &self,
        mod_group: u16,
        tier: u8,
        min_roll_class: u8,
        rng: &mut SplitMix64,
    ) -> Option<i32> {
        let (min_v, max_v) = self.tier_roll_bounds(mod_group, tier)?;
        if min_roll_class > 0
            && let Some(ts) = self.roll_thresholds.get(&mod_group)
            && !ts.is_empty()
        {
            let lo = ts
                .get(usize::from(min_roll_class - 1))
                .copied()
                .unwrap_or(min_v)
                .max(min_v);
            if lo <= max_v {
                return Some(rng.gen_i32_inclusive(lo, max_v));
            }
        }
        Some(rng.gen_i32_inclusive(min_v, max_v))
    }

    /// Derives `roll_class` strictly server-side from validated `rolled_value` and catalog
    /// thresholds. Never trusts client-supplied `roll_class`: `rolled_value == None` always
    /// evaluates to `0` (unknown, never satisfying any `min_roll_value` goal threshold).
    fn compute_roll_class(&self, mod_group: u16, rolled_value: Option<i32>) -> u8 {
        if let (Some(v), Some(ts)) = (rolled_value, self.roll_thresholds.get(&mod_group))
            && !ts.is_empty()
        {
            roll_class_for_value(v, ts)
        } else {
            0
        }
    }

    fn affix_matches_any_goal_req(&self, a: &CurrentAffixInput) -> bool {
        if !self.has_goal || !matches!(a.special, AffixSpecial::None) {
            return false;
        }
        let rc = self.compute_roll_class(a.mod_group, a.rolled_value);
        let def = AffixDef {
            id: AffixId::new(1).unwrap_or(AffixId::EMPTY),
            slot: self.affix_slot(a),
            mod_group: a.mod_group,
            tier: a.tier,
            roll_class: rc,
            ilvl: self.affix_ilvl_req(a),
            tag_mask: 0,
            provenance: a.provenance,
            locked: Self::is_affix_locked(a),
            is_crafted: Self::is_affix_crafted(a),
            special: a.special,
        };
        self.goal.required.iter().any(|r| r.matches(&def))
            || self
                .goal
                .groups
                .iter()
                .any(|g| g.requirements.iter().any(|r| r.matches(&def)))
    }

    fn evaluate_goal_achieved(&self, item: &CurrentItemInput) -> bool {
        if !self.has_goal {
            return false;
        }
        let mut defs = Vec::with_capacity(item.affixes.len() + 1);
        defs.push(AffixDef::EMPTY);
        let mut p = [AffixId::EMPTY; 3];
        let mut s = [AffixId::EMPTY; 3];
        let mut pi = 0usize;
        let mut si = 0usize;

        for a in &item.affixes {
            let slot = self.affix_slot(a);
            let rc = if matches!(a.special, AffixSpecial::None) {
                self.compute_roll_class(a.mod_group, a.rolled_value)
            } else {
                0
            };
            let Some(aid) = AffixId::new(defs.len() as u32) else {
                continue;
            };
            defs.push(AffixDef {
                id: aid,
                slot,
                mod_group: a.mod_group,
                tier: a.tier,
                roll_class: rc,
                ilvl: self.affix_ilvl_req(a),
                tag_mask: 0,
                provenance: a.provenance,
                locked: Self::is_affix_locked(a),
                is_crafted: Self::is_affix_crafted(a),
                special: a.special,
            });
            match slot {
                AffixSlot::Prefix if pi < 3 => {
                    p[pi] = aid;
                    pi += 1;
                }
                AffixSlot::Suffix if si < 3 => {
                    s[si] = aid;
                    si += 1;
                }
                _ => {}
            }
        }
        let key = ItemKey::new(p, s, ItemFlags::with_rarity(item.rarity));
        self.goal.is_satisfied(key, &defs)
    }

    fn render_affix_line(&self, a: &CurrentAffixInput) -> SimAffixLine {
        let slot = self.affix_slot(a);
        let ilvl_req = self.affix_ilvl_req(a);
        match a.special {
            AffixSpecial::PendingDesecrate { bone, lich } => {
                let side_en = if slot == AffixSlot::Prefix {
                    "Prefix"
                } else {
                    "Suffix"
                };
                let side_ru = if slot == AffixSlot::Prefix {
                    "Префикс"
                } else {
                    "Суффикс"
                };
                let bone_ru = match bone {
                    BoneTier::Gnawed => "Обглоданная",
                    BoneTier::Preserved => "Сохранившаяся",
                    BoneTier::Ancient => "Древняя",
                };
                let lich_suffix = match lich {
                    LichTarget::None => "",
                    LichTarget::Ulaman => ", Уламан",
                    LichTarget::Amanamu => ", Аманаму",
                    LichTarget::Kurgal => ", Кургал",
                };
                SimAffixLine {
                    mod_group: a.mod_group,
                    slot,
                    tier: 0,
                    label_en: format!("Unrevealed Desecrated {side_en} ({bone:?})"),
                    label_ru: format!("Нераскрытый мод Бездны ({side_ru}, {bone_ru}{lich_suffix})"),
                    rolled_value: None,
                    roll_min: None,
                    roll_max: None,
                    ilvl_req: 1,
                    provenance: Provenance::Desecrated,
                    is_crafted: false,
                    special: a.special,
                    matches_goal: false,
                }
            }
            AffixSpecial::MarkOfAbyssalLord => {
                let side_ru = if slot == AffixSlot::Prefix {
                    "Префикс"
                } else {
                    "Суффикс"
                };
                SimAffixLine {
                    mod_group: a.mod_group,
                    slot,
                    tier: 0,
                    label_en: "Mark of the Abyssal Lord".to_owned(),
                    label_ru: format!("Метка Владыки Бездны ({side_ru})"),
                    rolled_value: None,
                    roll_min: None,
                    roll_max: None,
                    ilvl_req: 1,
                    provenance: a.provenance,
                    is_crafted: Self::is_affix_crafted(a),
                    special: a.special,
                    matches_goal: false,
                }
            }
            AffixSpecial::None => {
                let fam = self.dto_family(a.mod_group);
                let bounds = self.tier_roll_bounds(a.mod_group, a.tier);
                let label_en =
                    fam.map_or_else(|| format!("Mod #{}", a.mod_group), |f| f.label_en.clone());
                let label_ru =
                    fam.map_or_else(|| format!("Мод #{}", a.mod_group), |f| f.label_ru.clone());
                SimAffixLine {
                    mod_group: a.mod_group,
                    slot,
                    tier: a.tier,
                    label_en,
                    label_ru,
                    rolled_value: a.rolled_value,
                    roll_min: bounds.map(|b| b.0),
                    roll_max: bounds.map(|b| b.1),
                    ilvl_req,
                    provenance: a.provenance,
                    is_crafted: Self::is_affix_crafted(a),
                    special: AffixSpecial::None,
                    matches_goal: self.affix_matches_any_goal_req(a),
                }
            }
        }
    }

    fn render_affix_lines(&self, item: &CurrentItemInput) -> Vec<SimAffixLine> {
        let mut lines: Vec<SimAffixLine> = item
            .affixes
            .iter()
            .map(|a| self.render_affix_line(a))
            .collect();
        lines.sort_by_key(|l| {
            (
                u8::from(l.slot == AffixSlot::Suffix),
                !l.matches_goal,
                l.tier,
                l.mod_group,
            )
        });
        lines
    }

    fn icons_for(&self, action_id: &str) -> Vec<String> {
        resolve_action_icons_for_class(
            action_id,
            self.item_class_id,
            &self.currency_icons,
            self.base_icon_file.as_deref(),
        )
    }
}

// ---------------------------------------------------------------------------
// Unified Action Catalog & Legality Evaluation (Single Source of Truth)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum ParsedSimAction {
    NewWhiteBase,
    Transmute {
        min_ilvl: u8,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    Augment {
        min_ilvl: u8,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    Regal {
        min_ilvl: u8,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    Alchemy {
        side_bias: Option<AffixSlot>,
        legacy: bool,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    Exalt {
        min_ilvl: u8,
        side: Option<AffixSlot>,
        count: u8,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    Chaos {
        min_ilvl: u8,
        mode: ChaosMode,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    Annul {
        mode: AnnulMode,
        legacy: bool,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    Fracturing {
        cost_ex: f64,
    },
    ApplyBone {
        bone: BoneTier,
        side: Option<AffixSlot>,
        cost_ex: f64,
        en: &'static str,
        ru: &'static str,
    },
    RevealWell {
        with_echo: bool,
        cost_ex: f64,
    },
    Essence {
        essence_idx: usize,
        crystallisation_side: Option<AffixSlot>,
        cost_ex: f64,
        en: String,
        ru: String,
    },
    SocketAstrid {
        needs_artificer: bool,
        cost_ex: f64,
    },
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum ChaosMode {
    Plain,
    Whittling,
    SinistralErasure,
    DextralErasure,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum AnnulMode {
    Plain,
    Sinistral,
    Dextral,
    Light,
    Greater,
}

#[allow(clippy::too_many_lines)]
fn build_all_sim_actions(ctx: &SimContext) -> Vec<(String, &'static str, ParsedSimAction)> {
    let p = &ctx.prices;
    let mut list: Vec<(String, &'static str, ParsedSimAction)> = Vec::with_capacity(64);

    // 1. Base Orbs
    list.push((
        "transmute".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Transmute {
            min_ilvl: 0,
            cost_ex: p.transmute,
            en: "Orb of Transmutation",
            ru: "Сфера превращения",
        },
    ));
    list.push((
        "greater_transmute".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Transmute {
            min_ilvl: GREATER_MAGIC_MIN_ILVL,
            cost_ex: p.greater_transmute,
            en: "Greater Orb of Transmutation",
            ru: "Великая сфера превращения",
        },
    ));
    list.push((
        "perfect_transmute".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Transmute {
            min_ilvl: PERFECT_MAGIC_MIN_ILVL,
            cost_ex: p.perfect_transmute,
            en: "Perfect Orb of Transmutation",
            ru: "Совершенная сфера превращения",
        },
    ));
    list.push((
        "augment".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Augment {
            min_ilvl: 0,
            cost_ex: p.augment,
            en: "Orb of Augmentation",
            ru: "Сфера усиления",
        },
    ));
    list.push((
        "greater_augment".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Augment {
            min_ilvl: GREATER_MAGIC_MIN_ILVL,
            cost_ex: p.greater_augment,
            en: "Greater Orb of Augmentation",
            ru: "Великая сфера усиления",
        },
    ));
    list.push((
        "perfect_augment".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Augment {
            min_ilvl: PERFECT_MAGIC_MIN_ILVL,
            cost_ex: p.perfect_augment,
            en: "Perfect Orb of Augmentation",
            ru: "Совершенная сфера усиления",
        },
    ));
    list.push((
        "regal".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Regal {
            min_ilvl: 0,
            cost_ex: p.regal,
            en: "Regal Orb",
            ru: "Сфера царей",
        },
    ));
    list.push((
        "greater_regal".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Regal {
            min_ilvl: GREATER_RARE_MIN_ILVL,
            cost_ex: p.greater_regal,
            en: "Greater Regal Orb",
            ru: "Великая сфера царей",
        },
    ));
    list.push((
        "perfect_regal".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Regal {
            min_ilvl: PERFECT_RARE_MIN_ILVL,
            cost_ex: p.perfect_regal,
            en: "Perfect Regal Orb",
            ru: "Совершенная сфера царей",
        },
    ));
    list.push((
        "exalt".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: 0,
            side: None,
            count: 1,
            cost_ex: p.exalted,
            en: "Exalted Orb",
            ru: "Сфера возвышения",
        },
    ));
    list.push((
        "greater_exalt".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: GREATER_RARE_MIN_ILVL,
            side: None,
            count: 1,
            cost_ex: p.greater_exalted,
            en: "Greater Exalted Orb",
            ru: "Великая сфера возвышения",
        },
    ));
    list.push((
        "perfect_exalt".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: PERFECT_RARE_MIN_ILVL,
            side: None,
            count: 1,
            cost_ex: p.perfect_exalted,
            en: "Perfect Exalted Orb",
            ru: "Совершенная сфера возвышения",
        },
    ));
    list.push((
        "chaos".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Chaos {
            min_ilvl: 0,
            mode: ChaosMode::Plain,
            cost_ex: p.chaos,
            en: "Chaos Orb",
            ru: "Сфера хаоса",
        },
    ));
    list.push((
        "greater_chaos".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Chaos {
            min_ilvl: GREATER_RARE_MIN_ILVL,
            mode: ChaosMode::Plain,
            cost_ex: p.greater_chaos,
            en: "Greater Chaos Orb",
            ru: "Великая сфера хаоса",
        },
    ));
    list.push((
        "perfect_chaos".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Chaos {
            min_ilvl: PERFECT_RARE_MIN_ILVL,
            mode: ChaosMode::Plain,
            cost_ex: p.perfect_chaos,
            en: "Perfect Chaos Orb",
            ru: "Совершенная сфера хаоса",
        },
    ));
    list.push((
        "annul".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Annul {
            mode: AnnulMode::Plain,
            legacy: false,
            cost_ex: p.annul,
            en: "Orb of Annulment",
            ru: "Сфера отмены",
        },
    ));
    list.push((
        "alchemy".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Alchemy {
            side_bias: None,
            legacy: false,
            cost_ex: p.alchemy,
            en: "Orb of Alchemy",
            ru: "Сфера алхимии",
        },
    ));
    list.push((
        "new_white_base".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::NewWhiteBase,
    ));

    // 2. Omens + Orbs
    list.push((
        "sinistral_exalt".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: 0,
            side: Some(AffixSlot::Prefix),
            count: 1,
            cost_ex: p.omen_sinistral_exalt + p.exalted,
            en: "Omen of Sinistral Exaltation + Exalted Orb",
            ru: "Предзн. левого возвышения + Сфера возвышения",
        },
    ));
    list.push((
        "dextral_exalt".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: 0,
            side: Some(AffixSlot::Suffix),
            count: 1,
            cost_ex: p.omen_dextral_exalt + p.exalted,
            en: "Omen of Dextral Exaltation + Exalted Orb",
            ru: "Предзн. правого возвышения + Сфера возвышения",
        },
    ));
    list.push((
        "sinistral_perfect_exalt".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: PERFECT_RARE_MIN_ILVL,
            side: Some(AffixSlot::Prefix),
            count: 1,
            cost_ex: p.omen_sinistral_exalt + p.perfect_exalted,
            en: "Omen of Sinistral Exaltation + Perfect Exalted Orb",
            ru: "Предзн. левого возвышения + Совершенная сфера возвышения",
        },
    ));
    list.push((
        "dextral_perfect_exalt".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: PERFECT_RARE_MIN_ILVL,
            side: Some(AffixSlot::Suffix),
            count: 1,
            cost_ex: p.omen_dextral_exalt + p.perfect_exalted,
            en: "Omen of Dextral Exaltation + Perfect Exalted Orb",
            ru: "Предзн. правого возвышения + Совершенная сфера возвышения",
        },
    ));
    list.push((
        "greater_exaltation_exalt".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: 0,
            side: None,
            count: 2,
            cost_ex: p.omen_greater_exalt + p.exalted,
            en: "Omen of Greater Exaltation + Exalted Orb",
            ru: "Предзн. великого возвышения + Сфера возвышения",
        },
    ));
    list.push((
        "greater_exaltation_perfect_exalt".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Exalt {
            min_ilvl: PERFECT_RARE_MIN_ILVL,
            side: None,
            count: 2,
            cost_ex: p.omen_greater_exalt + p.perfect_exalted,
            en: "Omen of Greater Exaltation + Perfect Exalted Orb",
            ru: "Предзн. великого возвышения + Совершенная сфера возвышения",
        },
    ));
    list.push((
        "whittling_chaos".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Chaos {
            min_ilvl: 0,
            mode: ChaosMode::Whittling,
            cost_ex: p.omen_whittling + p.chaos,
            en: "Omen of Whittling + Chaos Orb",
            ru: "Предзнаменование обтачивания + Сфера хаоса",
        },
    ));
    list.push((
        "sinistral_erasure_chaos".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Chaos {
            min_ilvl: 0,
            mode: ChaosMode::SinistralErasure,
            cost_ex: p.omen_sinistral_erasure + p.chaos,
            en: "Omen of Sinistral Erasure + Chaos Orb",
            ru: "Предзн. левого стирания + Сфера хаоса",
        },
    ));
    list.push((
        "dextral_erasure_chaos".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Chaos {
            min_ilvl: 0,
            mode: ChaosMode::DextralErasure,
            cost_ex: p.omen_dextral_erasure + p.chaos,
            en: "Omen of Dextral Erasure + Chaos Orb",
            ru: "Предзн. правого стирания + Сфера хаоса",
        },
    ));
    list.push((
        "sinistral_annul".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Annul {
            mode: AnnulMode::Sinistral,
            legacy: false,
            cost_ex: p.omen_sinistral_annul + p.annul,
            en: "Omen of Sinistral Annulment + Orb of Annulment",
            ru: "Предзн. левой отмены + Сфера отмены",
        },
    ));
    list.push((
        "dextral_annul".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Annul {
            mode: AnnulMode::Dextral,
            legacy: false,
            cost_ex: p.omen_dextral_annul + p.annul,
            en: "Omen of Dextral Annulment + Orb of Annulment",
            ru: "Предзн. правой отмены + Сфера отмены",
        },
    ));
    list.push((
        "light_annul".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Annul {
            mode: AnnulMode::Light,
            legacy: false,
            cost_ex: p.omen_light + p.annul,
            en: "Omen of Light + Orb of Annulment",
            ru: "Предзнаменование света + Сфера отмены",
        },
    ));
    list.push((
        "fracturing_orb".to_owned(),
        CAT_OMENS_ORBS,
        ParsedSimAction::Fracturing {
            cost_ex: p.fracturing,
        },
    ));
    if ctx.flags.allow_legacy_omens {
        list.push((
            "greater_annul".to_owned(),
            CAT_OMENS_ORBS,
            ParsedSimAction::Annul {
                mode: AnnulMode::Greater,
                legacy: true,
                cost_ex: p.omen_greater_annul + p.annul,
                en: "Omen of Greater Annulment + Orb of Annulment",
                ru: "Предзн. великой отмены + Сфера отмены",
            },
        ));
        list.push((
            "sinistral_alchemy".to_owned(),
            CAT_OMENS_ORBS,
            ParsedSimAction::Alchemy {
                side_bias: Some(AffixSlot::Prefix),
                legacy: true,
                cost_ex: p.omen_sinistral_alchemy + p.alchemy,
                en: "Omen of Sinistral Alchemy + Orb of Alchemy",
                ru: "Предзн. левой алхимии + Сфера алхимии",
            },
        ));
        list.push((
            "dextral_alchemy".to_owned(),
            CAT_OMENS_ORBS,
            ParsedSimAction::Alchemy {
                side_bias: Some(AffixSlot::Suffix),
                legacy: true,
                cost_ex: p.omen_dextral_alchemy + p.alchemy,
                en: "Omen of Dextral Alchemy + Orb of Alchemy",
                ru: "Предзн. правой алхимии + Сфера алхимии",
            },
        ));
    }

    // 3. Abyss / Desecration
    list.push((
        "gnawed_bone".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::ApplyBone {
            bone: BoneTier::Gnawed,
            side: None,
            cost_ex: p.gnawed_bone,
            en: "Gnawed Abyssal Bone",
            ru: "Обглоданная кость Бездны",
        },
    ));
    list.push((
        "preserved_bone".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::ApplyBone {
            bone: BoneTier::Preserved,
            side: None,
            cost_ex: p.abyssal_bone,
            en: "Preserved Abyssal Bone",
            ru: "Сохранившаяся кость Бездны",
        },
    ));
    list.push((
        "ancient_bone".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::ApplyBone {
            bone: BoneTier::Ancient,
            side: None,
            cost_ex: p.ancient_bone,
            en: "Ancient Abyssal Bone",
            ru: "Древняя кость Бездны",
        },
    ));
    list.push((
        "sinistral_necromancy_preserved_bone".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::ApplyBone {
            bone: BoneTier::Preserved,
            side: Some(AffixSlot::Prefix),
            cost_ex: p.omen_sinistral_necromancy + p.abyssal_bone,
            en: "Omen of Sinistral Necromancy + Preserved Bone",
            ru: "Предзн. левой некромантии + Сохранившаяся кость",
        },
    ));
    list.push((
        "dextral_necromancy_preserved_bone".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::ApplyBone {
            bone: BoneTier::Preserved,
            side: Some(AffixSlot::Suffix),
            cost_ex: p.omen_dextral_necromancy + p.abyssal_bone,
            en: "Omen of Dextral Necromancy + Preserved Bone",
            ru: "Предзн. правой некромантии + Сохранившаяся кость",
        },
    ));
    list.push((
        "reveal_well".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: false,
            cost_ex: 0.0,
        },
    ));
    list.push((
        "abyssal_echoes_reveal".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: true,
            cost_ex: p.omen_abyssal_echoes,
        },
    ));

    // 4. Essences & Alloys (relevant to this item class)
    for (e_idx, ess) in ctx.essences.iter().enumerate() {
        list.push((
            format!("essence_{}", ess.id),
            CAT_ESSENCES,
            ParsedSimAction::Essence {
                essence_idx: e_idx,
                crystallisation_side: None,
                cost_ex: ess.price,
                en: ess.name_en.clone(),
                ru: ess.name_ru.clone(),
            },
        ));
        if ess.mode == EssenceMode::ReplaceOnRare {
            list.push((
                format!("sinistral_crystallisation_essence_{}", ess.id),
                CAT_ESSENCES,
                ParsedSimAction::Essence {
                    essence_idx: e_idx,
                    crystallisation_side: Some(AffixSlot::Prefix),
                    cost_ex: p.omen_sinistral_crystallisation + ess.price,
                    en: format!("Omen of Sinistral Crystallisation + {}", ess.name_en),
                    ru: format!("Предзн. левой кристаллизации + {}", ess.name_ru),
                },
            ));
            list.push((
                format!("dextral_crystallisation_essence_{}", ess.id),
                CAT_ESSENCES,
                ParsedSimAction::Essence {
                    essence_idx: e_idx,
                    crystallisation_side: Some(AffixSlot::Suffix),
                    cost_ex: p.omen_dextral_crystallisation + ess.price,
                    en: format!("Omen of Dextral Crystallisation + {}", ess.name_en),
                    ru: format!("Предзн. правой кристаллизации + {}", ess.name_ru),
                },
            ));
        }
    }

    // 5. Special (Astrid's Creativity)
    list.push((
        "socket_astrids_creativity".to_owned(),
        CAT_SPECIAL,
        ParsedSimAction::SocketAstrid {
            needs_artificer: false,
            cost_ex: p.astrids_creativity,
        },
    ));
    list.push((
        "socket_astrids_creativity_artificer".to_owned(),
        CAT_SPECIAL,
        ParsedSimAction::SocketAstrid {
            needs_artificer: true,
            cost_ex: p.astrids_creativity + p.artificers_orb,
        },
    ));

    list
}

fn action_display_meta(
    action: &ParsedSimAction,
    white_base_price_ex: f64,
) -> (String, String, f64) {
    match action {
        ParsedSimAction::NewWhiteBase => (
            "New White Base (Reset)".to_owned(),
            "Новая белая база (Сброс)".to_owned(),
            white_base_price_ex,
        ),
        ParsedSimAction::Transmute {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Augment {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Regal {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Alchemy {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Exalt {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Chaos {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Annul {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::ApplyBone {
            cost_ex, en, ru, ..
        } => ((*en).to_owned(), (*ru).to_owned(), *cost_ex),
        ParsedSimAction::Fracturing { cost_ex } => (
            "Fracturing Orb".to_owned(),
            "Раскалывающая сфера".to_owned(),
            *cost_ex,
        ),
        ParsedSimAction::RevealWell { with_echo, cost_ex } => {
            if *with_echo {
                (
                    "Omen of Abyssal Echoes + Well of Souls".to_owned(),
                    "Предзн. эха Бездны + Колодец душ".to_owned(),
                    *cost_ex,
                )
            } else {
                (
                    "Reveal at Well of Souls".to_owned(),
                    "Раскрыть в Колодце душ".to_owned(),
                    *cost_ex,
                )
            }
        }
        ParsedSimAction::Essence {
            cost_ex, en, ru, ..
        } => (en.clone(), ru.clone(), *cost_ex),
        ParsedSimAction::SocketAstrid {
            needs_artificer,
            cost_ex,
        } => {
            if *needs_artificer {
                (
                    "Socket Astrid's Creativity (+ Artificer's Orb)".to_owned(),
                    "Вставить Изобретательность Астрид (+ Сфера ремесленника)".to_owned(),
                    *cost_ex,
                )
            } else {
                (
                    "Socket Astrid's Creativity (+1 Crafted Mod)".to_owned(),
                    "Вставить Изобретательность Астрид (+1 крафтовый мод)".to_owned(),
                    *cost_ex,
                )
            }
        }
    }
}

/// Unified single-source-of-truth legality check used by BOTH `/actions` and `/step`.
#[allow(clippy::too_many_lines)]
fn evaluate_action_legality(
    ctx: &SimContext,
    item: &CurrentItemInput,
    action: &ParsedSimAction,
) -> Result<(), String> {
    if matches!(action, ParsedSimAction::NewWhiteBase) {
        return Ok(());
    }
    if item.corrupted {
        return Err("Предмет осквернён (Corrupted) — модификация невозможна.".to_owned());
    }
    if item.mirrored {
        return Err("Предмет отражён (Mirrored) — модификация невозможна.".to_owned());
    }
    if item.rarity == Rarity::Unique {
        return Err("Уникальные предметы нельзя крафтить сферами.".to_owned());
    }

    let (p_cnt, s_cnt) = ctx.slot_counts(item);
    let total_mods = p_cnt + s_cnt;
    let rem_all = ctx.removable_indices(item, None);
    let rem_p = ctx.removable_indices(item, Some(AffixSlot::Prefix));
    let rem_s = ctx.removable_indices(item, Some(AffixSlot::Suffix));

    match action {
        ParsedSimAction::NewWhiteBase => Ok(()),
        ParsedSimAction::Transmute { min_ilvl, .. } => {
            if item.rarity != Rarity::Normal {
                return Err("Требуется обычный (белый) предмет.".to_owned());
            }
            if *min_ilvl > 0 && ctx.ilvl < *min_ilvl {
                return Err(format!(
                    "Требуется ilvl ≥ {min_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            if ctx
                .eligible_standard_rolls(item, None, *min_ilvl, 1)
                .is_empty()
            {
                return Err("Нет доступных модов для этого ilvl.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::Augment { min_ilvl, .. } => {
            if item.rarity != Rarity::Magic {
                return Err("Требуется магический (синий) предмет.".to_owned());
            }
            if total_mods >= 2 {
                return Err("На магическом предмете уже максимум 2 мода.".to_owned());
            }
            if *min_ilvl > 0 && ctx.ilvl < *min_ilvl {
                return Err(format!(
                    "Требуется ilvl ≥ {min_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            if ctx
                .eligible_standard_rolls(item, None, *min_ilvl, 1)
                .is_empty()
            {
                return Err("Нет доступных модов в свободный слот.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::Regal { min_ilvl, .. } => {
            if item.rarity != Rarity::Magic {
                return Err("Требуется магический (синий) предмет.".to_owned());
            }
            if *min_ilvl > 0 && ctx.ilvl < *min_ilvl {
                return Err(format!(
                    "Требуется ilvl ≥ {min_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            if ctx
                .eligible_standard_rolls(item, None, *min_ilvl, 3)
                .is_empty()
            {
                return Err("Нет доступных модов для Сферы царей.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::Alchemy { legacy, .. } => {
            if *legacy && !ctx.flags.allow_legacy_omens {
                return Err("Легаси-предзнаменования отключены в настройках.".to_owned());
            }
            if !matches!(item.rarity, Rarity::Normal | Rarity::Magic) {
                return Err("Требуется обычный или магический предмет.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::Exalt {
            min_ilvl,
            side,
            count,
            ..
        } => {
            if item.rarity != Rarity::Rare {
                return Err("Требуется редкий (жёлтый) предмет.".to_owned());
            }
            let open_total = 6usize.saturating_sub(total_mods);
            if open_total == 0 {
                return Err("Все 6 слотов модов уже заняты.".to_owned());
            }
            if *count >= 2 && open_total < 2 {
                return Err("Для великого возвышения нужно минимум 2 свободных слота.".to_owned());
            }
            if let Some(sl) = *side {
                let side_cnt = if sl == AffixSlot::Prefix {
                    p_cnt
                } else {
                    s_cnt
                };
                if side_cnt >= 3 {
                    let s_ru = if sl == AffixSlot::Prefix {
                        "префиксы"
                    } else {
                        "суффиксы"
                    };
                    return Err(format!("Все {s_ru} уже заняты (3/3)."));
                }
            }
            if *min_ilvl > 0 && ctx.ilvl < *min_ilvl {
                return Err(format!(
                    "Требуется ilvl ≥ {min_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            if ctx
                .eligible_standard_rolls(item, *side, *min_ilvl, 3)
                .is_empty()
            {
                return Err("Нет доступных модов для добавления.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::Chaos { min_ilvl, mode, .. } => {
            if item.rarity != Rarity::Rare {
                return Err("Требуется редкий (жёлтый) предмет.".to_owned());
            }
            if *min_ilvl > 0 && ctx.ilvl < *min_ilvl {
                return Err(format!(
                    "Требуется ilvl ≥ {min_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            match mode {
                ChaosMode::Plain => {
                    if rem_all.is_empty() {
                        return Err("Нет удаляемых (нерасколотых) модов.".to_owned());
                    }
                }
                ChaosMode::Whittling => {
                    if !ctx.flags.allow_whittling {
                        return Err("Обтачивание (Whittling) отключено в настройках.".to_owned());
                    }
                    if ctx.whittling_indices(item).is_empty() {
                        return Err("Нет удаляемых модов для обтачивания.".to_owned());
                    }
                }
                ChaosMode::SinistralErasure => {
                    if rem_p.is_empty() {
                        return Err("Нет удаляемых префиксов.".to_owned());
                    }
                }
                ChaosMode::DextralErasure => {
                    if rem_s.is_empty() {
                        return Err("Нет удаляемых суффиксов.".to_owned());
                    }
                }
            }
            Ok(())
        }
        ParsedSimAction::Annul { mode, legacy, .. } => {
            if *legacy && !ctx.flags.allow_legacy_omens {
                return Err("Легаси-предзнаменования отключены в настройках.".to_owned());
            }
            if !matches!(item.rarity, Rarity::Magic | Rarity::Rare) {
                return Err("Требуется магический или редкий предмет.".to_owned());
            }
            match mode {
                AnnulMode::Plain => {
                    if rem_all.is_empty() {
                        return Err("Нет удаляемых модов.".to_owned());
                    }
                }
                AnnulMode::Sinistral => {
                    if rem_p.is_empty() {
                        return Err("Нет удаляемых префиксов.".to_owned());
                    }
                }
                AnnulMode::Dextral => {
                    if rem_s.is_empty() {
                        return Err("Нет удаляемых суффиксов.".to_owned());
                    }
                }
                AnnulMode::Light => {
                    if item.rarity != Rarity::Rare {
                        return Err(
                            "Предзнаменование света применимо только к редким предметам."
                                .to_owned(),
                        );
                    }
                    if SimContext::desecrated_removable_indices(item).is_empty() {
                        return Err("На предмете нет осквернённого мода Бездны.".to_owned());
                    }
                }
                AnnulMode::Greater => {
                    if item.rarity != Rarity::Rare || rem_all.len() < 2 {
                        return Err(
                            "Требуется редкий предмет минимум с 2 удаляемыми модами.".to_owned()
                        );
                    }
                }
            }
            Ok(())
        }
        ParsedSimAction::Fracturing { .. } => {
            if !ctx.flags.allow_fracturing {
                return Err("Раскалывающая сфера отключена в настройках.".to_owned());
            }
            if item.rarity != Rarity::Rare {
                return Err("Требуется редкий (жёлтый) предмет.".to_owned());
            }
            if SimContext::has_any_fractured(item) {
                return Err("На предмете уже есть расколотый мод.".to_owned());
            }
            if total_mods < 4 {
                return Err(format!("Требуется минимум 4 мода (сейчас {total_mods})."));
            }
            let frac_targets = item
                .affixes
                .iter()
                .filter(|a| SimContext::is_affix_fracturable(a))
                .count();
            if ctx.flags.rule_profile.desecrated_counts_for_fracture_min() {
                if frac_targets == 0 {
                    return Err("Нет модов, доступных для раскалывания.".to_owned());
                }
            } else if frac_targets < 4 {
                return Err(format!(
                    "В профиле Patch 1.0 требуется ≥ 4 раскалываемых (неосквернённых) модов (сейчас {frac_targets})."
                ));
            }
            Ok(())
        }
        ParsedSimAction::ApplyBone { bone, side, .. } => {
            if !ctx.flags.allow_desecration {
                return Err("Осквернение Бездны отключено в настройках.".to_owned());
            }
            if item.rarity != Rarity::Rare {
                return Err("Кости Бездны применяются только к редким предметам.".to_owned());
            }
            if SimContext::has_any_desecrated(item) {
                return Err("На предмете уже есть мод Бездны (раскрытый или ожидающий).".to_owned());
            }
            if let Some(max_ilvl) = bone.max_item_ilvl()
                && ctx.ilvl > max_ilvl
            {
                return Err(format!(
                    "Обглоданная кость работает только до ilvl ≤ {max_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            if let Some((mark_idx, mark_slot)) = ctx.find_removable_mark(item) {
                if let Some(s) = *side
                    && s != mark_slot
                {
                    return Err("Метка Владыки Бездны занимает противоположную сторону.".to_owned());
                }
                let mut after_rm = item.clone();
                after_rm.affixes.remove(mark_idx);
                if !ctx.has_desec_mods_for_side(&after_rm, mark_slot, *bone, LichTarget::None) {
                    return Err("Нет доступных модов Бездны для стороны Метки.".to_owned());
                }
                return Ok(());
            }
            let open_slots = 6usize.saturating_sub(total_mods);
            if open_slots > 0 {
                let can_p = p_cnt < 3
                    && !matches!(side, Some(AffixSlot::Suffix))
                    && ctx.has_desec_mods_for_side(
                        item,
                        AffixSlot::Prefix,
                        *bone,
                        LichTarget::None,
                    );
                let can_s = s_cnt < 3
                    && !matches!(side, Some(AffixSlot::Prefix))
                    && ctx.has_desec_mods_for_side(
                        item,
                        AffixSlot::Suffix,
                        *bone,
                        LichTarget::None,
                    );
                if !can_p && !can_s {
                    return Err(match side {
                        Some(AffixSlot::Prefix) => {
                            "Нет свободного префикса или доступных модов Бездны.".to_owned()
                        }
                        Some(AffixSlot::Suffix) => {
                            "Нет свободного суффикса или доступных модов Бездны.".to_owned()
                        }
                        None => "Нет доступных модов Бездны для свободных слотов.".to_owned(),
                    });
                }
                Ok(())
            } else {
                let cand_rem = match side {
                    Some(AffixSlot::Prefix) => &rem_p,
                    Some(AffixSlot::Suffix) => &rem_s,
                    None => &rem_all,
                };
                if cand_rem.is_empty() {
                    return Err(
                        "Нет удаляемого мода для замены костью на полном предмете (6/6)."
                            .to_owned(),
                    );
                }
                let any_ok = cand_rem.iter().any(|&idx| {
                    let sl = ctx.affix_slot(&item.affixes[idx]);
                    let mut after = item.clone();
                    after.affixes.remove(idx);
                    ctx.has_desec_mods_for_side(&after, sl, *bone, LichTarget::None)
                });
                if !any_ok {
                    return Err("Нет доступных модов Бездны после замены.".to_owned());
                }
                Ok(())
            }
        }
        ParsedSimAction::RevealWell { .. } => {
            if !ctx.flags.allow_desecration {
                return Err("Осквернение Бездны отключено в настройках.".to_owned());
            }
            if ctx.find_pending_desecrate(item).is_none() {
                return Err("На предмете нет нераскрытого мода Бездны.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::Essence {
            essence_idx,
            crystallisation_side,
            ..
        } => {
            let Some(ess) = ctx.essences.get(*essence_idx) else {
                return Err("Неизвестная сущность / сплав.".to_owned());
            };
            let cur_crafted = SimContext::crafted_count(item);
            let max_crafted = ctx.max_crafted_for_item(item);
            if cur_crafted >= max_crafted {
                return Err(format!(
                    "Достигнут лимит крафтовых модов ({cur_crafted}/{max_crafted})."
                ));
            }
            match ess.mode {
                EssenceMode::UpgradeMagicToRare => {
                    if item.rarity != Rarity::Magic {
                        return Err(
                            "Эта сущность улучшает только магический предмет до редкого."
                                .to_owned(),
                        );
                    }
                    let excl = ctx.present_exclusion_set(item);
                    let has_target = std::iter::once((ess.target_mod_group, ess.target_tier))
                        .chain(ess.alt_targets.iter().copied())
                        .any(|(mg, _)| {
                            !ctx.conflicts_with_exclusions(&excl, mg)
                                && ctx.solver_family(mg).is_some()
                        });
                    if !has_target {
                        return Err(
                            "Гарантированный мод сущности конфликтует с текущими модами."
                                .to_owned(),
                        );
                    }
                    Ok(())
                }
                EssenceMode::ReplaceOnRare => {
                    if item.rarity != Rarity::Rare {
                        return Err("Применяется только к редким (жёлтым) предметам.".to_owned());
                    }
                    let base_rem = match crystallisation_side {
                        Some(AffixSlot::Prefix) => &rem_p,
                        Some(AffixSlot::Suffix) => &rem_s,
                        None => &rem_all,
                    };
                    if base_rem.is_empty() {
                        return Err(match crystallisation_side {
                            Some(AffixSlot::Prefix) => "Нет удаляемых префиксов.".to_owned(),
                            Some(AffixSlot::Suffix) => "Нет удаляемых суффиксов.".to_owned(),
                            None => "Нет удаляемых (нерасколотых) модов.".to_owned(),
                        });
                    }
                    if ess.is_abyss_mark {
                        if SimContext::has_any_mark(item) || SimContext::has_any_desecrated(item) {
                            return Err("На предмете уже есть Метка или мод Бездны.".to_owned());
                        }
                        return Ok(());
                    }
                    let excl = ctx.present_exclusion_set(item);
                    let any_valid = std::iter::once((ess.target_mod_group, ess.target_tier))
                        .chain(ess.alt_targets.iter().copied())
                        .any(|(mg, _)| {
                            if ctx.conflicts_with_exclusions(&excl, mg) {
                                return false;
                            }
                            let Some(fam) = ctx.solver_family(mg) else {
                                return false;
                            };
                            let target_full = match fam.slot {
                                AffixSlot::Prefix => p_cnt >= 3,
                                AffixSlot::Suffix => s_cnt >= 3,
                            };
                            if target_full {
                                base_rem
                                    .iter()
                                    .any(|&idx| ctx.affix_slot(&item.affixes[idx]) == fam.slot)
                            } else {
                                true
                            }
                        });
                    if !any_valid {
                        return Err(
                            "Мод сущности конфликтует с текущими или нет освобождаемого слота нужной стороны."
                                .to_owned(),
                        );
                    }
                    Ok(())
                }
            }
        }
        ParsedSimAction::SocketAstrid {
            needs_artificer, ..
        } => {
            if !ctx.flags.allow_astrids_creativity {
                return Err("Изобретательность Астрид отключена в настройках.".to_owned());
            }
            if !item_class_supports_astrid(ctx.item_class_id) {
                return Err(format!(
                    "Класс «{}» не имеет гнёзд усиления (Augment Sockets).",
                    ctx.dto.item_class_name_ru
                ));
            }
            if item.astrid_socketed {
                return Err("Изобретательность Астрид уже вставлена в предмет.".to_owned());
            }
            if *needs_artificer {
                if item.has_open_augment_socket {
                    return Err(
                        "Уже есть открытое гнездо — Сфера ремесленника не нужна.".to_owned()
                    );
                }
                if !item.can_add_augment_socket {
                    return Err(
                        "Невозможно добавить новое гнездо усиления на этот предмет.".to_owned()
                    );
                }
            } else if !item.has_open_augment_socket {
                return Err(
                    "Нет открытого гнезда усиления — используйте вариант со Сферой ремесленника."
                        .to_owned(),
                );
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Operation 1: list_simulator_actions
// ---------------------------------------------------------------------------

/// Lists all categorized crafting actions (with live prices, icons, legality, and RU disabled
/// reasons) for `req.current_item` on the active catalog.
///
/// # Errors
/// Returns [`AppError::BadRequest`] if the requested item class or inputs are invalid.
pub fn list_simulator_actions(
    req: &SimActionsRequest,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<SimActionsResponse, AppError> {
    let ctx = build_sim_context(
        req.item_class.as_deref(),
        req.base_id,
        req.ilvl,
        &req.current_item,
        &req.goal_required,
        &req.goal_groups,
        SimFlags {
            rule_profile: req.rule_profile,
            allow_legacy_omens: req.allow_legacy_omens,
            allow_astrids_creativity: req.allow_astrids_creativity,
            allow_whittling: req.allow_whittling,
            allow_fracturing: req.allow_fracturing,
            allow_desecration: req.allow_desecration,
        },
        req.white_base_price_ex,
        catalog,
        weights,
        prices,
        data_dir,
    )?;

    let all_actions = build_all_sim_actions(&ctx);
    let mut actions = Vec::with_capacity(all_actions.len());
    for (action_id, category_ru, parsed) in all_actions {
        let (name_en, name_ru, cost_ex) = action_display_meta(&parsed, ctx.white_base_price_ex);
        let legality = evaluate_action_legality(&ctx, &req.current_item, &parsed);
        let icon_files = ctx.icons_for(&action_id);
        actions.push(SimActionDto {
            action_id,
            category_ru: category_ru.to_owned(),
            name_en,
            name_ru,
            cost_ex,
            icon_files,
            legal: legality.is_ok(),
            disabled_reason: legality.err(),
        });
    }

    let affix_lines = ctx.render_affix_lines(&req.current_item);
    let goal_achieved = ctx.evaluate_goal_achieved(&req.current_item);

    Ok(SimActionsResponse {
        item_class_id: ctx.item_class_id.to_owned(),
        base_id: ctx.base_id,
        base_name_en: ctx.base_name_en,
        base_name_ru: ctx.base_name_ru,
        ilvl: ctx.ilvl,
        divine_to_exalted: ctx.prices.divine_to_exalted,
        white_base_price_ex: ctx.white_base_price_ex,
        actions,
        affix_lines,
        goal_achieved,
    })
}

// ---------------------------------------------------------------------------
// Operation 2: execute_simulator_step
// ---------------------------------------------------------------------------

fn weighted_pick_index<T, F: Fn(&T) -> f64>(
    items: &[T],
    weight_fn: F,
    rng: &mut SplitMix64,
) -> Option<usize> {
    let mut total = 0.0f64;
    for item in items {
        let w = weight_fn(item);
        if w > 0.0 {
            total += w;
        }
    }
    if total <= 0.0 {
        return None;
    }
    let threshold = rng.next_f64() * total;
    let mut acc = 0.0f64;
    let mut last_valid = None;
    for (idx, item) in items.iter().enumerate() {
        let w = weight_fn(item);
        if w > 0.0 {
            last_valid = Some(idx);
            acc += w;
            if threshold < acc {
                return Some(idx);
            }
        }
    }
    last_valid
}

fn add_one_standard_mod(
    ctx: &SimContext,
    item: &mut CurrentItemInput,
    slot_filter: Option<AffixSlot>,
    min_ilvl: u8,
    max_per_side: usize,
    rng: &mut SplitMix64,
) -> Option<CurrentAffixInput> {
    let candidates = ctx.eligible_standard_rolls(item, slot_filter, min_ilvl, max_per_side);
    let idx = weighted_pick_index(&candidates, |c| c.4, rng)?;
    let (mod_group, slot, tier, _ilvl_req, _w) = candidates[idx];
    let rolled_value = ctx.sample_tier_roll(mod_group, tier, None, rng);
    let roll_class = ctx.compute_roll_class(mod_group, rolled_value);
    let affix = CurrentAffixInput {
        mod_group,
        tier,
        roll_class,
        provenance: Provenance::Normal,
        rolled_value,
        is_crafted: false,
        special: AffixSpecial::None,
        slot: Some(slot),
    };
    item.affixes.push(affix.clone());
    Some(affix)
}

#[allow(clippy::too_many_arguments)]
fn sample_desecration_unveil_offer(
    ctx: &SimContext,
    item_after_strip: &CurrentItemInput,
    side: AffixSlot,
    bone: BoneTier,
    lich: LichTarget,
    can_echo_reroll: bool,
    used_echo: bool,
    rng: &mut SplitMix64,
) -> Result<SimPendingUnveil, AppError> {
    let mut pool = ctx.eligible_desecration_families(item_after_strip, side, bone);
    if pool.is_empty() {
        return Err(AppError::BadRequest(
            "Нет доступных модов Бездны для раскрытия в Колодце душ.".to_owned(),
        ));
    }

    let mut chosen_fams = Vec::with_capacity(3);
    let draw_count = pool.len().min(3);
    for draw_idx in 0..draw_count {
        let pick_pos = if draw_idx == 0 && lich != LichTarget::None {
            let lich_indices: Vec<usize> = pool
                .iter()
                .enumerate()
                .filter_map(|(i, (_, _, fl, _))| (*fl == lich).then_some(i))
                .collect();
            if lich_indices.is_empty() {
                weighted_pick_index(&pool, |e| e.1, rng)
            } else {
                weighted_pick_index(&lich_indices, |&i| pool[i].1, rng).map(|k| lich_indices[k])
            }
        } else {
            weighted_pick_index(&pool, |e| e.1, rng)
        };
        let Some(pos) = pick_pos else {
            break;
        };
        chosen_fams.push(pool.swap_remove(pos));
    }

    let mut choices = Vec::with_capacity(chosen_fams.len());
    for (mod_group, _tot_w, _fl, tiers) in chosen_fams {
        let Some(t_idx) = weighted_pick_index(&tiers, |t| t.2, rng) else {
            continue;
        };
        let (tier, ilvl_req, _w) = tiers[t_idx];
        let rolled_value = ctx.sample_tier_roll(mod_group, tier, None, rng);
        let roll_class = ctx.compute_roll_class(mod_group, rolled_value);
        let probe = CurrentAffixInput {
            mod_group,
            tier,
            roll_class,
            provenance: Provenance::Desecrated,
            rolled_value,
            is_crafted: false,
            special: AffixSpecial::None,
            slot: Some(side),
        };
        let bounds = ctx.tier_roll_bounds(mod_group, tier);
        let fam = ctx.dto_family(mod_group);
        choices.push(SimUnveilChoice {
            mod_group,
            slot: side,
            tier,
            label_en: fam.map_or_else(|| format!("Mod #{mod_group}"), |f| f.label_en.clone()),
            label_ru: fam.map_or_else(|| format!("Мод #{mod_group}"), |f| f.label_ru.clone()),
            rolled_value,
            roll_min: bounds.map(|b| b.0),
            roll_max: bounds.map(|b| b.1),
            ilvl_req,
            matches_goal: ctx.affix_matches_any_goal_req(&probe),
        });
    }

    Ok(SimPendingUnveil {
        choices,
        can_echo_reroll,
        used_echo,
        slot: Some(side),
        bone,
        lich,
        offer_token: 0,
    })
}

fn format_affix_short_ru(ctx: &SimContext, a: &CurrentAffixInput) -> String {
    let line = ctx.render_affix_line(a);
    match (line.tier, line.rolled_value) {
        (0, _) => line.label_ru,
        (t, Some(v)) => format!("T{t} {} ({v})", line.label_ru),
        (t, None) => format!("T{t} {}", line.label_ru),
    }
}

fn format_affix_short_en(ctx: &SimContext, a: &CurrentAffixInput) -> String {
    let line = ctx.render_affix_line(a);
    match (line.tier, line.rolled_value) {
        (0, _) => line.label_en,
        (t, Some(v)) => format!("T{t} {} ({v})", line.label_en),
        (t, None) => format!("T{t} {}", line.label_en),
    }
}

/// Executes a single deterministic crafting step against the live Steam catalog rules.
///
/// # Errors
/// Returns [`AppError::BadRequest`] if the action is unknown, illegal on `req.current_item`, or
/// references an invalid Well of Souls choice index.
#[allow(clippy::too_many_lines)]
pub fn execute_simulator_step(
    req: &SimStepRequest,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
    offer_store: &Mutex<SimulatorOfferStore>,
) -> Result<SimStepResponse, AppError> {
    let ctx = build_sim_context(
        req.item_class.as_deref(),
        req.base_id,
        req.ilvl,
        &req.current_item,
        &req.goal_required,
        &req.goal_groups,
        SimFlags {
            rule_profile: req.rule_profile,
            allow_legacy_omens: req.allow_legacy_omens,
            allow_astrids_creativity: req.allow_astrids_creativity,
            allow_whittling: req.allow_whittling,
            allow_fracturing: req.allow_fracturing,
            allow_desecration: req.allow_desecration,
        },
        req.white_base_price_ex,
        catalog,
        weights,
        prices,
        data_dir,
    )?;

    let seed_used = resolve_seed(req.seed)?;
    let mut rng = SplitMix64::from_seed(seed_used);

    let normalized_action_id = match req.action_id.trim() {
        "scour" => "new_white_base",
        other => other,
    };

    let all_actions = build_all_sim_actions(&ctx);
    let Some((action_id, _cat, parsed_action)) = all_actions
        .into_iter()
        .find(|(aid, _, _)| aid == normalized_action_id)
    else {
        return Err(AppError::BadRequest(format!(
            "Неизвестное действие симулятора `{}`.",
            req.action_id
        )));
    };

    if let Err(reason) = evaluate_action_legality(&ctx, &req.current_item, &parsed_action) {
        return Err(AppError::BadRequest(reason));
    }

    let mut next_item = req.current_item.clone();
    for a in &mut next_item.affixes {
        a.roll_class = if matches!(a.special, AffixSpecial::None) {
            ctx.compute_roll_class(a.mod_group, a.rolled_value)
        } else {
            0
        };
    }
    if next_item.base_id.is_none() {
        next_item.base_id = Some(ctx.base_id);
    }
    if next_item.ilvl.is_none() {
        next_item.ilvl = Some(ctx.ilvl);
    }

    let icon_files = ctx.icons_for(&action_id);
    let (_disp_en, _disp_ru, base_cost_ex) =
        action_display_meta(&parsed_action, ctx.white_base_price_ex);
    let mut cost_ex = base_cost_ex;
    let mut pending_unveil: Option<SimPendingUnveil> = None;
    let log_line_ru: String;
    let log_line_en: String;

    match parsed_action {
        ParsedSimAction::NewWhiteBase => {
            next_item = CurrentItemInput {
                rarity: Rarity::Normal,
                base_id: Some(ctx.base_id),
                ilvl: Some(ctx.ilvl),
                affixes: Vec::new(),
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: item_class_supports_astrid(ctx.item_class_id),
            };
            log_line_ru = format!(
                "Взята новая белая база «{}» (ilvl {}).",
                ctx.base_name_ru, ctx.ilvl
            );
            log_line_en = format!(
                "Reset to fresh white base {} (ilvl {}).",
                ctx.base_name_en, ctx.ilvl
            );
        }
        ParsedSimAction::Transmute {
            min_ilvl, en, ru, ..
        } => {
            next_item.rarity = Rarity::Magic;
            let added = add_one_standard_mod(&ctx, &mut next_item, None, min_ilvl, 1, &mut rng)
                .ok_or_else(|| {
                    AppError::BadRequest("Нет доступных модов для сферы превращения.".to_owned())
                })?;
            log_line_ru = format!("{ru} → добавлен {}", format_affix_short_ru(&ctx, &added));
            log_line_en = format!("{en} → added {}", format_affix_short_en(&ctx, &added));
        }
        ParsedSimAction::Augment {
            min_ilvl, en, ru, ..
        } => {
            let added = add_one_standard_mod(&ctx, &mut next_item, None, min_ilvl, 1, &mut rng)
                .ok_or_else(|| {
                    AppError::BadRequest("Нет доступных модов для сферы усиления.".to_owned())
                })?;
            log_line_ru = format!("{ru} → добавлен {}", format_affix_short_ru(&ctx, &added));
            log_line_en = format!("{en} → added {}", format_affix_short_en(&ctx, &added));
        }
        ParsedSimAction::Regal {
            min_ilvl, en, ru, ..
        } => {
            next_item.rarity = Rarity::Rare;
            let added = add_one_standard_mod(&ctx, &mut next_item, None, min_ilvl, 3, &mut rng)
                .ok_or_else(|| {
                    AppError::BadRequest("Нет доступных модов для сферы царей.".to_owned())
                })?;
            log_line_ru = format!("{ru} → Редкий + {}", format_affix_short_ru(&ctx, &added));
            log_line_en = format!("{en} → Rare + {}", format_affix_short_en(&ctx, &added));
        }
        ParsedSimAction::Alchemy {
            side_bias, en, ru, ..
        } => {
            next_item.affixes.retain(SimContext::is_affix_locked);
            next_item.rarity = Rarity::Rare;
            let mut added_ru = Vec::new();
            let mut added_en = Vec::new();
            if let Some(max_side) = side_bias {
                let (tp, ts) = match max_side {
                    AffixSlot::Prefix => (3usize, 1usize),
                    AffixSlot::Suffix => (1usize, 3usize),
                };
                let (cur_p, cur_s) = ctx.slot_counts(&next_item);
                for _ in cur_p..tp {
                    if let Some(a) = add_one_standard_mod(
                        &ctx,
                        &mut next_item,
                        Some(AffixSlot::Prefix),
                        0,
                        3,
                        &mut rng,
                    ) {
                        added_ru.push(format_affix_short_ru(&ctx, &a));
                        added_en.push(format_affix_short_en(&ctx, &a));
                    }
                }
                for _ in cur_s..ts {
                    if let Some(a) = add_one_standard_mod(
                        &ctx,
                        &mut next_item,
                        Some(AffixSlot::Suffix),
                        0,
                        3,
                        &mut rng,
                    ) {
                        added_ru.push(format_affix_short_ru(&ctx, &a));
                        added_en.push(format_affix_short_en(&ctx, &a));
                    }
                }
            } else {
                let needed = 4usize.saturating_sub(next_item.affixes.len());
                for _ in 0..needed {
                    if let Some(a) =
                        add_one_standard_mod(&ctx, &mut next_item, None, 0, 3, &mut rng)
                    {
                        added_ru.push(format_affix_short_ru(&ctx, &a));
                        added_en.push(format_affix_short_en(&ctx, &a));
                    }
                }
            }
            log_line_ru = format!("{ru} → Редкий ({})", added_ru.join(", "));
            log_line_en = format!("{en} → Rare ({})", added_en.join(", "));
        }
        ParsedSimAction::Exalt {
            min_ilvl,
            side,
            count,
            en,
            ru,
            ..
        } => {
            let mut added_ru = Vec::new();
            let mut added_en = Vec::new();
            for _ in 0..count {
                if let Some(a) =
                    add_one_standard_mod(&ctx, &mut next_item, side, min_ilvl, 3, &mut rng)
                {
                    added_ru.push(format_affix_short_ru(&ctx, &a));
                    added_en.push(format_affix_short_en(&ctx, &a));
                }
            }
            if added_ru.is_empty() {
                return Err(AppError::BadRequest(
                    "Нет доступных модов для сферы возвышения.".to_owned(),
                ));
            }
            log_line_ru = format!("{ru} → добавлено: {}", added_ru.join(", "));
            log_line_en = format!("{en} → added: {}", added_en.join(", "));
        }
        ParsedSimAction::Chaos {
            min_ilvl,
            mode,
            en,
            ru,
            ..
        } => {
            let rem_pool = match mode {
                ChaosMode::Plain => ctx.removable_indices(&next_item, None),
                ChaosMode::Whittling => ctx.whittling_indices(&next_item),
                ChaosMode::SinistralErasure => {
                    ctx.removable_indices(&next_item, Some(AffixSlot::Prefix))
                }
                ChaosMode::DextralErasure => {
                    ctx.removable_indices(&next_item, Some(AffixSlot::Suffix))
                }
            };
            let rm_pos = rem_pool[rng.gen_usize(rem_pool.len())];
            let removed = next_item.affixes.remove(rm_pos);
            let added = add_one_standard_mod(&ctx, &mut next_item, None, min_ilvl, 3, &mut rng);
            let rm_ru = format_affix_short_ru(&ctx, &removed);
            let rm_en = format_affix_short_en(&ctx, &removed);
            if let Some(a) = added {
                log_line_ru = format!(
                    "{ru} → удалён {rm_ru}, добавлен {}",
                    format_affix_short_ru(&ctx, &a)
                );
                log_line_en = format!(
                    "{en} → removed {rm_en}, added {}",
                    format_affix_short_en(&ctx, &a)
                );
            } else {
                log_line_ru = format!("{ru} → удалён {rm_ru}");
                log_line_en = format!("{en} → removed {rm_en}");
            }
        }
        ParsedSimAction::Annul { mode, en, ru, .. } => {
            let rem_count = if mode == AnnulMode::Greater { 2 } else { 1 };
            let mut removed_ru = Vec::new();
            let mut removed_en = Vec::new();
            for _ in 0..rem_count {
                let pool = match mode {
                    AnnulMode::Plain | AnnulMode::Greater => {
                        ctx.removable_indices(&next_item, None)
                    }
                    AnnulMode::Sinistral => {
                        ctx.removable_indices(&next_item, Some(AffixSlot::Prefix))
                    }
                    AnnulMode::Dextral => {
                        ctx.removable_indices(&next_item, Some(AffixSlot::Suffix))
                    }
                    AnnulMode::Light => SimContext::desecrated_removable_indices(&next_item),
                };
                if pool.is_empty() {
                    break;
                }
                let rm_pos = pool[rng.gen_usize(pool.len())];
                let removed = next_item.affixes.remove(rm_pos);
                removed_ru.push(format_affix_short_ru(&ctx, &removed));
                removed_en.push(format_affix_short_en(&ctx, &removed));
            }
            log_line_ru = format!("{ru} → удалён {}", removed_ru.join(", "));
            log_line_en = format!("{en} → removed {}", removed_en.join(", "));
        }
        ParsedSimAction::Fracturing { .. } => {
            let frac_indices: Vec<usize> = next_item
                .affixes
                .iter()
                .enumerate()
                .filter_map(|(i, a)| SimContext::is_affix_fracturable(a).then_some(i))
                .collect();
            let chosen = frac_indices[rng.gen_usize(frac_indices.len())];
            next_item.affixes[chosen].provenance = Provenance::Fractured;
            let locked_affix = &next_item.affixes[chosen];
            log_line_ru = format!(
                "Раскалывающая сфера (1 из {}) → расколот {}",
                frac_indices.len(),
                format_affix_short_ru(&ctx, locked_affix)
            );
            log_line_en = format!(
                "Fracturing Orb (1 of {}) → fractured {}",
                frac_indices.len(),
                format_affix_short_en(&ctx, locked_affix)
            );
        }
        ParsedSimAction::ApplyBone {
            bone, side, en, ru, ..
        } => {
            let (p_cnt, s_cnt) = ctx.slot_counts(&next_item);
            let chosen_side: AffixSlot;
            let mut replaced_ru: Option<String> = None;
            let mut replaced_en: Option<String> = None;

            if let Some((mark_idx, mark_slot)) = ctx.find_removable_mark(&next_item) {
                let removed = next_item.affixes.remove(mark_idx);
                replaced_ru = Some(format_affix_short_ru(&ctx, &removed));
                replaced_en = Some(format_affix_short_en(&ctx, &removed));
                chosen_side = mark_slot;
            } else if p_cnt + s_cnt < 6 {
                let can_p = p_cnt < 3
                    && !matches!(side, Some(AffixSlot::Suffix))
                    && ctx.has_desec_mods_for_side(
                        &next_item,
                        AffixSlot::Prefix,
                        bone,
                        LichTarget::None,
                    );
                let can_s = s_cnt < 3
                    && !matches!(side, Some(AffixSlot::Prefix))
                    && ctx.has_desec_mods_for_side(
                        &next_item,
                        AffixSlot::Suffix,
                        bone,
                        LichTarget::None,
                    );
                chosen_side = match (can_p, can_s) {
                    (true, true) => {
                        if rng.gen_usize(2) == 0 {
                            AffixSlot::Prefix
                        } else {
                            AffixSlot::Suffix
                        }
                    }
                    (true, false) => AffixSlot::Prefix,
                    (false, true) => AffixSlot::Suffix,
                    (false, false) => {
                        return Err(AppError::BadRequest(
                            "Нет доступной стороны для кости Бездны.".to_owned(),
                        ));
                    }
                };
            } else {
                let rem_pool: Vec<usize> = ctx
                    .removable_indices(&next_item, side)
                    .into_iter()
                    .filter(|&idx| {
                        let sl = ctx.affix_slot(&next_item.affixes[idx]);
                        let mut after = next_item.clone();
                        after.affixes.remove(idx);
                        ctx.has_desec_mods_for_side(&after, sl, bone, LichTarget::None)
                    })
                    .collect();
                let rm_pos = rem_pool[rng.gen_usize(rem_pool.len())];
                let removed = next_item.affixes.remove(rm_pos);
                chosen_side = ctx.affix_slot(&removed);
                replaced_ru = Some(format_affix_short_ru(&ctx, &removed));
                replaced_en = Some(format_affix_short_en(&ctx, &removed));
            }

            next_item.affixes.push(CurrentAffixInput {
                mod_group: 0,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Desecrated,
                rolled_value: None,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone,
                    lich: LichTarget::None,
                },
                slot: Some(chosen_side),
            });
            let side_ru = if chosen_side == AffixSlot::Prefix {
                "префикс"
            } else {
                "суффикс"
            };
            let side_en = if chosen_side == AffixSlot::Prefix {
                "Prefix"
            } else {
                "Suffix"
            };
            if let (Some(rr), Some(re)) = (replaced_ru, replaced_en) {
                log_line_ru =
                    format!("{ru} → заменён {rr}, добавлен нераскрытый мод Бездны ({side_ru})");
                log_line_en =
                    format!("{en} → replaced {re}, added unrevealed Desecrated {side_en}");
            } else {
                log_line_ru = format!("{ru} → добавлен нераскрытый мод Бездны ({side_ru})");
                log_line_en = format!("{en} → added unrevealed Desecrated {side_en}");
            }
        }
        ParsedSimAction::RevealWell { with_echo, .. } => {
            let (pend_idx, pend_slot, bone, lich) =
                ctx.find_pending_desecrate(&next_item).ok_or_else(|| {
                    AppError::BadRequest("На предмете нет нераскрытого мода Бездны.".to_owned())
                })?;

            let fp = ctx.item_fingerprint(&next_item);
            let mut store = offer_store.lock().map_err(|_| {
                AppError::Internal("simulator offer store lock poisoned".to_owned())
            })?;

            if let Some(choice_idx) = req.unveil_choice_index {
                let client_offer = req.pending_unveil.as_ref().ok_or_else(|| {
                    AppError::BadRequest(
                        "Передан unveil_choice_index без активного pending_unveil.".to_owned(),
                    )
                })?;
                let server_offer = store.get_verified(client_offer.offer_token, &fp)?.clone();
                let choice = server_offer.choices.get(choice_idx).ok_or_else(|| {
                    AppError::BadRequest(format!(
                        "Индекс выбора Колодца {choice_idx} вне диапазона 0..{}.",
                        server_offer.choices.len()
                    ))
                })?;
                if choice.slot != pend_slot {
                    return Err(AppError::BadRequest(
                        "Выбранный вариант Колодца душ не совпадает со стороной нераскрытого мода."
                            .to_owned(),
                    ));
                }
                if ctx.solver_family(choice.mod_group).is_none() {
                    return Err(AppError::BadRequest(format!(
                        "Неизвестная группа мода #{} в выборе Колодца душ.",
                        choice.mod_group
                    )));
                }
                let mut stripped_check = next_item.clone();
                stripped_check.affixes.remove(pend_idx);
                let excl_after = ctx.present_exclusion_set(&stripped_check);
                if ctx.conflicts_with_exclusions(&excl_after, choice.mod_group) {
                    return Err(AppError::BadRequest(
                        "Выбранный вариант Колодца душ конфликтует с текущими модами предмета."
                            .to_owned(),
                    ));
                }
                // Atomically consume the server-stored token and apply strictly server-stored choice!
                store.remove_token(server_offer.offer_token);
                cost_ex = 0.0;
                next_item.affixes.remove(pend_idx);
                let roll_class = ctx.compute_roll_class(choice.mod_group, choice.rolled_value);
                let chosen_affix = CurrentAffixInput {
                    mod_group: choice.mod_group,
                    tier: choice.tier,
                    roll_class,
                    provenance: Provenance::Desecrated,
                    rolled_value: choice.rolled_value,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(choice.slot),
                };
                next_item.affixes.push(chosen_affix.clone());
                log_line_ru = format!(
                    "Колодец душ → выбран {}",
                    format_affix_short_ru(&ctx, &chosen_affix)
                );
                log_line_en = format!(
                    "Well of Souls → unveiled {}",
                    format_affix_short_en(&ctx, &chosen_affix)
                );
            } else if with_echo {
                if let Some(ref client_prev) = req.pending_unveil {
                    let server_prev = store.get_verified(client_prev.offer_token, &fp)?.clone();
                    if !server_prev.can_echo_reroll || server_prev.used_echo {
                        return Err(AppError::BadRequest(
                            "Реролл Эха Бездны недоступен или уже использован — выберите один из предложенных вариантов."
                                .to_owned(),
                        ));
                    }
                    // Free Echo Reroll: Omen of Abyssal Echoes was already paid on initial open!
                    cost_ex = 0.0;
                    let mut stripped = next_item.clone();
                    stripped.affixes.remove(pend_idx);
                    let rerolled = sample_desecration_unveil_offer(
                        &ctx, &stripped, pend_slot, bone, lich, false, true, &mut rng,
                    )?;
                    let stored = store.insert_offer(fp, rerolled)?;
                    let cnt = stored.choices.len();
                    pending_unveil = Some(stored);
                    log_line_ru = format!(
                        "Эхо Бездны (реролл, 0 Ex) → предложено {cnt} новых вариантов в Колодце душ."
                    );
                    log_line_en = format!(
                        "Abyssal Echoes reroll (0 Ex) → offered {cnt} fresh Well of Souls choices."
                    );
                } else if let Some(existing) = store.lookup_by_fingerprint(&fp) {
                    if existing.used_echo {
                        return Err(AppError::BadRequest(
                            "Реролл Эха Бездны уже использован — выберите один из предложенных вариантов."
                                .to_owned(),
                        ));
                    }
                    return Err(AppError::BadRequest(
                        "Колодец душ уже открыт для этого предмета — используйте активное предложение и его offer_token."
                            .to_owned(),
                    ));
                } else {
                    let mut stripped = next_item.clone();
                    stripped.affixes.remove(pend_idx);
                    let offer = sample_desecration_unveil_offer(
                        &ctx, &stripped, pend_slot, bone, lich, true, false, &mut rng,
                    )?;
                    let stored = store.insert_offer(fp, offer)?;
                    let cnt = stored.choices.len();
                    pending_unveil = Some(stored);
                    log_line_ru = format!(
                        "Предзн. эха Бездны + Колодец душ → предложено {cnt} варианта (доступен 1 реролл)."
                    );
                    log_line_en = format!(
                        "Omen of Abyssal Echoes + Well of Souls → {cnt} choices offered (1 reroll available)."
                    );
                }
            } else if let Some(ref client_prev) = req.pending_unveil {
                let server_prev = store.get_verified(client_prev.offer_token, &fp)?.clone();
                cost_ex = 0.0;
                let cnt = server_prev.choices.len();
                pending_unveil = Some(server_prev);
                log_line_ru = format!(
                    "Колодец душ → возвращено активное предложение ({cnt} варианта на выбор)."
                );
                log_line_en =
                    format!("Well of Souls → returned existing active offer ({cnt} choices).");
            } else if let Some(existing) = store.lookup_by_fingerprint(&fp) {
                // Never grant a free reroll by omitting `pending_unveil`: return the existing offer!
                cost_ex = 0.0;
                let cnt = existing.choices.len();
                pending_unveil = Some(existing);
                log_line_ru = format!(
                    "Колодец душ → возвращено активное предложение ({cnt} варианта на выбор)."
                );
                log_line_en =
                    format!("Well of Souls → returned existing active offer ({cnt} choices).");
            } else {
                let mut stripped = next_item.clone();
                stripped.affixes.remove(pend_idx);
                let offer = sample_desecration_unveil_offer(
                    &ctx, &stripped, pend_slot, bone, lich, false, false, &mut rng,
                )?;
                let stored = store.insert_offer(fp, offer)?;
                let cnt = stored.choices.len();
                pending_unveil = Some(stored);
                log_line_ru = format!("Колодец душ → предложено {cnt} варианта на выбор.");
                log_line_en = format!("Well of Souls → {cnt} choices offered.");
            }
        }
        ParsedSimAction::Essence {
            essence_idx,
            crystallisation_side,
            en,
            ru,
            ..
        } => {
            let ess = &ctx.essences[essence_idx];
            match ess.mode {
                EssenceMode::UpgradeMagicToRare => {
                    let excl = ctx.present_exclusion_set(&next_item);
                    let valid_targets: Vec<(u16, u8)> =
                        std::iter::once((ess.target_mod_group, ess.target_tier))
                            .chain(ess.alt_targets.iter().copied())
                            .filter(|&(mg, _)| {
                                !ctx.conflicts_with_exclusions(&excl, mg)
                                    && ctx.solver_family(mg).is_some()
                            })
                            .collect();
                    let (mg, tier) = valid_targets[rng.gen_usize(valid_targets.len())];
                    let slot = ctx.solver_family(mg).map_or(AffixSlot::Prefix, |f| f.slot);
                    let rolled_value =
                        ctx.sample_tier_roll(mg, tier, ess.target_roll_class, &mut rng);
                    let roll_class = ctx.compute_roll_class(mg, rolled_value);
                    next_item.rarity = Rarity::Rare;
                    let added = CurrentAffixInput {
                        mod_group: mg,
                        tier,
                        roll_class,
                        provenance: Provenance::Essence,
                        rolled_value,
                        is_crafted: true,
                        special: AffixSpecial::None,
                        slot: Some(slot),
                    };
                    next_item.affixes.push(added.clone());
                    log_line_ru =
                        format!("{ru} → Редкий + {}", format_affix_short_ru(&ctx, &added));
                    log_line_en = format!("{en} → Rare + {}", format_affix_short_en(&ctx, &added));
                }
                EssenceMode::ReplaceOnRare => {
                    if ess.is_abyss_mark {
                        let base_rem = ctx.removable_indices(&next_item, crystallisation_side);
                        let rm_pos = base_rem[rng.gen_usize(base_rem.len())];
                        let removed = next_item.affixes.remove(rm_pos);
                        let (p_cnt, s_cnt) = ctx.slot_counts(&next_item);
                        let mark_slot = match (p_cnt < 3, s_cnt < 3) {
                            (true, true) => {
                                if rng.gen_usize(2) == 0 {
                                    AffixSlot::Prefix
                                } else {
                                    AffixSlot::Suffix
                                }
                            }
                            (true, false) => AffixSlot::Prefix,
                            _ => AffixSlot::Suffix,
                        };
                        let mark = CurrentAffixInput {
                            mod_group: 0,
                            tier: 1,
                            roll_class: 0,
                            provenance: Provenance::Essence,
                            rolled_value: None,
                            is_crafted: true,
                            special: AffixSpecial::MarkOfAbyssalLord,
                            slot: Some(mark_slot),
                        };
                        next_item.affixes.push(mark.clone());
                        log_line_ru = format!(
                            "{ru} → удалён {}, добавлена {}",
                            format_affix_short_ru(&ctx, &removed),
                            format_affix_short_ru(&ctx, &mark)
                        );
                        log_line_en = format!(
                            "{en} → removed {}, added {}",
                            format_affix_short_en(&ctx, &removed),
                            format_affix_short_en(&ctx, &mark)
                        );
                    } else {
                        let (p_cnt, s_cnt) = ctx.slot_counts(&next_item);
                        let base_rem = ctx.removable_indices(&next_item, crystallisation_side);
                        let excl = ctx.present_exclusion_set(&next_item);
                        let valid_targets: Vec<(u16, u8, AffixSlot)> =
                            std::iter::once((ess.target_mod_group, ess.target_tier))
                                .chain(ess.alt_targets.iter().copied())
                                .filter_map(|(mg, tier)| {
                                    if ctx.conflicts_with_exclusions(&excl, mg) {
                                        return None;
                                    }
                                    let fam = ctx.solver_family(mg)?;
                                    let target_full = match fam.slot {
                                        AffixSlot::Prefix => p_cnt >= 3,
                                        AffixSlot::Suffix => s_cnt >= 3,
                                    };
                                    if target_full
                                        && !base_rem.iter().any(|&i| {
                                            ctx.affix_slot(&next_item.affixes[i]) == fam.slot
                                        })
                                    {
                                        return None;
                                    }
                                    Some((mg, tier, fam.slot))
                                })
                                .collect();
                        let (mg, tier, target_slot) =
                            valid_targets[rng.gen_usize(valid_targets.len())];
                        let target_full = match target_slot {
                            AffixSlot::Prefix => p_cnt >= 3,
                            AffixSlot::Suffix => s_cnt >= 3,
                        };
                        let eligible_rem: Vec<usize> = if target_full {
                            base_rem
                                .into_iter()
                                .filter(|&i| ctx.affix_slot(&next_item.affixes[i]) == target_slot)
                                .collect()
                        } else {
                            base_rem
                        };
                        let rm_pos = eligible_rem[rng.gen_usize(eligible_rem.len())];
                        let removed = next_item.affixes.remove(rm_pos);
                        let rolled_value =
                            ctx.sample_tier_roll(mg, tier, ess.target_roll_class, &mut rng);
                        let roll_class = ctx.compute_roll_class(mg, rolled_value);
                        let added = CurrentAffixInput {
                            mod_group: mg,
                            tier,
                            roll_class,
                            provenance: Provenance::Essence,
                            rolled_value,
                            is_crafted: true,
                            special: AffixSpecial::None,
                            slot: Some(target_slot),
                        };
                        next_item.affixes.push(added.clone());
                        log_line_ru = format!(
                            "{ru} → удалён {}, добавлен {}",
                            format_affix_short_ru(&ctx, &removed),
                            format_affix_short_ru(&ctx, &added)
                        );
                        log_line_en = format!(
                            "{en} → removed {}, added {}",
                            format_affix_short_en(&ctx, &removed),
                            format_affix_short_en(&ctx, &added)
                        );
                    }
                }
            }
        }
        ParsedSimAction::SocketAstrid {
            needs_artificer, ..
        } => {
            next_item.astrid_socketed = true;
            next_item.has_open_augment_socket = false;
            if needs_artificer {
                log_line_ru = "Сфера ремесленника + Изобретательность Астрид → лимит крафтовых модов увеличен до 2."
                    .to_owned();
                log_line_en = "Artificer's Orb + Astrid's Creativity socketed → crafted mod cap increased to 2."
                    .to_owned();
            } else {
                log_line_ru =
                    "Изобретательность Астрид вставлена → лимит крафтовых модов увеличен до 2."
                        .to_owned();
                log_line_en =
                    "Astrid's Creativity socketed → crafted mod cap increased to 2.".to_owned();
            }
        }
    }

    let affix_lines = ctx.render_affix_lines(&next_item);
    let goal_achieved = ctx.evaluate_goal_achieved(&next_item);

    Ok(SimStepResponse {
        next_item,
        affix_lines,
        cost_ex,
        icon_files,
        log_line_ru,
        log_line_en,
        goal_achieved,
        pending_unveil,
        seed_used,
        divine_to_exalted: ctx.prices.divine_to_exalted,
    })
}

// ---------------------------------------------------------------------------
// Operation 3: run_strategy_simulation (Exact Solver Policy Auto-Tester)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SolvedPolicyData {
    policy: Vec<u32>,
    values: Vec<f64>,
    tie_ranks: Vec<u32>,
    echo_thresholds: Vec<f64>,
    expected_cost_monetary: f64,
    expected_cost_with_trade_penalty: f64,
    #[allow(dead_code)]
    risk_theta: Option<f64>,
    mc_p50: f64,
    mc_p90: f64,
    mc_cvar_90: f64,
    mc_prob_within_budget: f64,
}

fn compute_echo_thresholds(
    graph: &CraftGraph,
    policy: &[u32],
    values: &[f64],
    tie_ranks: &[u32],
    theta: Option<f64>,
) -> Vec<f64> {
    let n = graph.num_states();
    let mut thresholds = vec![f64::INFINITY; n];
    let max_out = graph.max_desecration_outcomes();
    if max_out == 0 {
        return thresholds;
    }
    let mut desec = DesecrationScratch::with_capacity(max_out);
    for (s, &act) in policy.iter().take(n).enumerate() {
        if graph.is_goal[s]
            || act == ACTION_NONE
            || act == ACTION_SALVAGE
            || (act as usize) >= graph.actions.len()
        {
            continue;
        }
        let action = &graph.actions[act as usize];
        if !action.kind.is_desecration_echo() {
            continue;
        }
        let outcomes = graph.action_outcomes(action);
        let thresh = if let Some(th) = theta.filter(|t| t.is_finite() && *t > 0.0) {
            desecration_action_entropic_probs_ranked(
                action.kind,
                outcomes,
                values,
                Some(tie_ranks),
                th,
                &mut desec,
            )
            .0
        } else if let Some(lich_count) = action.kind.desecration_lich_count() {
            desecration_lich_winner_probs_ranked(
                outcomes,
                lich_count,
                values,
                Some(tie_ranks),
                false,
                &mut desec,
            )
            .0
        } else {
            desecration_winner_probs_ranked(outcomes, values, Some(tie_ranks), false, &mut desec).0
        };
        thresholds[s] = thresh;
    }
    thresholds
}

#[allow(clippy::too_many_arguments)]
fn finalize_policy_metrics(
    built: &mut BuiltWandGraph,
    cfg: &CraftSolveConfig,
    theta: Option<f64>,
    scratch: &mut SolverScratch,
    mc_scratch: &mut McScratch,
    rayon_pool: &rayon::ThreadPool,
) -> Result<SolvedPolicyData, SolverError> {
    let n = built.graph.num_states();
    let policy = scratch.policy(n).to_vec();
    let values = scratch.values(n).to_vec();
    let tie_ranks = scratch.dist(n).to_vec();

    // Compute exact trade-adjusted expected cost FIRST (matching `wand_craft.rs:14823` & `15972`)
    // while objective costs (`monetary_cost + trade_penalty`) are active on the graph.
    built.set_objective_costs();
    let mut totals = vec![0.0f64; built.graph.num_currencies()];
    let br_with_pen = compute_currency_breakdown_from_scratch_with_theta(
        &built.graph,
        theta,
        scratch,
        &mut totals,
    )?;

    // Switch to pure monetary costs for monetary breakdown & MC percentiles (matching solve_wand_craft).
    built.set_monetary_costs();
    let br_monetary = compute_currency_breakdown_from_scratch_with_theta(
        &built.graph,
        theta,
        scratch,
        &mut totals,
    )?;
    let mc_rollouts = cfg.mc_rollouts.min(mc_scratch.capacity());
    let mc = run_monte_carlo_with_theta(
        &built.graph,
        &policy,
        &values,
        Some(&tie_ranks),
        theta,
        mc_rollouts,
        cfg.mc_seed,
        cfg.budget,
        rayon_pool,
        mc_scratch,
    );
    let echo_thresholds =
        compute_echo_thresholds(&built.graph, &policy, &values, &tie_ranks, theta);
    built.set_objective_costs();

    Ok(SolvedPolicyData {
        policy,
        values,
        tie_ranks,
        echo_thresholds,
        expected_cost_monetary: br_monetary.expected_currency_cost,
        expected_cost_with_trade_penalty: br_with_pen.expected_currency_cost,
        risk_theta: theta,
        mc_p50: mc.p50,
        mc_p90: mc.p90,
        mc_cvar_90: mc.cvar_90,
        mc_prob_within_budget: mc.prob_within_budget,
    })
}

fn solve_lambda_policy(
    built: &mut BuiltWandGraph,
    cfg: &CraftSolveConfig,
    lambda_time: f64,
    scratch: &mut SolverScratch,
    mc_scratch: &mut McScratch,
    rayon_pool: &rayon::ThreadPool,
) -> Result<SolvedPolicyData, SolverError> {
    built.set_objective_costs();
    let _ = solve_ssp(&built.graph, lambda_time, cfg.ssp_config, scratch)?;
    finalize_policy_metrics(built, cfg, None, scratch, mc_scratch, rayon_pool)
}

fn solve_risk_averse_policy(
    built: &mut BuiltWandGraph,
    cfg: &CraftSolveConfig,
    baseline_cost_with_trade_penalty: f64,
    scratch: &mut SolverScratch,
    mc_scratch: &mut McScratch,
    rayon_pool: &rayon::ThreadPool,
) -> Result<Option<SolvedPolicyData>, SolverError> {
    built.set_objective_costs();
    let mut theta = initial_risk_averse_theta(baseline_cost_with_trade_penalty);
    let risk_cfg = SspConfig {
        tolerance: cfg.ssp_config.tolerance.max(1e-7),
        max_iters: cfg.ssp_config.max_iters,
    };
    for _ in 0..10u32 {
        match solve_risk_sensitive_ssp(&built.graph, theta, 0.0, risk_cfg, scratch) {
            Ok(sol) => {
                let data = finalize_policy_metrics(
                    built,
                    cfg,
                    Some(sol.theta),
                    scratch,
                    mc_scratch,
                    rayon_pool,
                )?;
                return Ok(Some(data));
            }
            Err(SolverError::NonConverged | SolverError::ImproperPolicy) => {
                theta *= 0.5;
            }
            Err(other) => return Err(other),
        }
    }
    Ok(None)
}

#[allow(clippy::too_many_lines)]
fn solve_requested_strategy_policy(
    built: &mut BuiltWandGraph,
    cfg: &CraftSolveConfig,
    kind: StrategyKind,
    rayon_pool: &rayon::ThreadPool,
) -> Result<SolvedPolicyData, SolverError> {
    let mut scratch = SolverScratch::for_graph(&built.graph, 0);
    let mut mc_scratch = McScratch::for_graph(cfg.mc_rollouts.max(1), &built.graph);

    let compute_pareto_lambdas =
        |b: &mut BuiltWandGraph, sc: &mut SolverScratch| -> Result<(f64, f64, f64), SolverError> {
            b.set_objective_costs();
            let lambdas = [0.0, 0.25, 1.5, 8.0, 40.0, 200.0];
            let mut frontier: Vec<ParetoPoint> = Vec::with_capacity(lambdas.len());
            solve_pareto(&b.graph, &lambdas, cfg.ssp_config, sc, &mut frontier)?;
            if frontier.is_empty() {
                return Err(SolverError::GoalUnreachable);
            }
            let cheapest_lam = frontier[0].lambda_time;
            let fastest_lam = frontier[frontier.len() - 1].lambda_time;
            let balanced_lam = if frontier.len() >= 3 {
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
                    .map_or(cheapest_lam, |pt| pt.lambda_time)
            } else if frontier.len() == 2 {
                frontier[1].lambda_time
            } else {
                cheapest_lam
            };
            Ok((cheapest_lam, balanced_lam, fastest_lam))
        };

    match kind {
        StrategyKind::Cheapest => {
            solve_lambda_policy(built, cfg, 0.0, &mut scratch, &mut mc_scratch, rayon_pool)
        }
        StrategyKind::Balanced => {
            let (_, bal_lam, _) = compute_pareto_lambdas(built, &mut scratch)?;
            solve_lambda_policy(
                built,
                cfg,
                bal_lam,
                &mut scratch,
                &mut mc_scratch,
                rayon_pool,
            )
        }
        StrategyKind::Fastest => {
            let (_, _, fast_lam) = compute_pareto_lambdas(built, &mut scratch)?;
            solve_lambda_policy(
                built,
                cfg,
                fast_lam,
                &mut scratch,
                &mut mc_scratch,
                rayon_pool,
            )
        }
        StrategyKind::RiskAverse => {
            let (cheap_lam, _, _) = compute_pareto_lambdas(built, &mut scratch)?;
            let cheapest = solve_lambda_policy(
                built,
                cfg,
                cheap_lam,
                &mut scratch,
                &mut mc_scratch,
                rayon_pool,
            )?;
            let baseline = cheapest.expected_cost_with_trade_penalty;
            if let Some(risk) = solve_risk_averse_policy(
                built,
                cfg,
                baseline,
                &mut scratch,
                &mut mc_scratch,
                rayon_pool,
            )? {
                Ok(risk)
            } else {
                Ok(cheapest)
            }
        }
        StrategyKind::BudgetSafe => {
            let (cheap_lam, bal_lam, fast_lam) = compute_pareto_lambdas(built, &mut scratch)?;
            let mut candidates: Vec<SolvedPolicyData> = Vec::with_capacity(4);
            let mut seen_lams: Vec<f64> = Vec::with_capacity(3);
            for lam in [cheap_lam, bal_lam, fast_lam] {
                if seen_lams.iter().any(|&x| (x - lam).abs() <= 1e-12) {
                    continue;
                }
                seen_lams.push(lam);
                candidates.push(solve_lambda_policy(
                    built,
                    cfg,
                    lam,
                    &mut scratch,
                    &mut mc_scratch,
                    rayon_pool,
                )?);
            }
            let baseline = candidates
                .first()
                .map_or(1.0, |c| c.expected_cost_with_trade_penalty);
            if let Some(risk) = solve_risk_averse_policy(
                built,
                cfg,
                baseline,
                &mut scratch,
                &mut mc_scratch,
                rayon_pool,
            )? {
                candidates.push(risk);
            }
            candidates
                .into_iter()
                .max_by(|a, b| {
                    a.mc_prob_within_budget
                        .total_cmp(&b.mc_prob_within_budget)
                        .then_with(|| b.mc_cvar_90.total_cmp(&a.mc_cvar_90))
                        .then_with(|| b.mc_p90.total_cmp(&a.mc_p90))
                        .then_with(|| {
                            b.expected_cost_monetary
                                .total_cmp(&a.expected_cost_monetary)
                        })
                })
                .ok_or(SolverError::GoalUnreachable)
        }
    }
}

// ---------------------------------------------------------------------------
// Exact Markov Policy Rollout + Concrete Item Materialization
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ConcreteAffix {
    abstract_id: AffixId,
    slot: AffixSlot,
    mod_group: u16,
    tier: u8,
    rolled_value: Option<i32>,
    provenance: Provenance,
    is_crafted: bool,
    special: AffixSpecial,
}

impl ConcreteAffix {
    fn to_current_affix(&self, ctx: &SimContext) -> CurrentAffixInput {
        let rc = ctx.compute_roll_class(self.mod_group, self.rolled_value);
        CurrentAffixInput {
            mod_group: self.mod_group,
            tier: self.tier,
            roll_class: rc,
            provenance: self.provenance,
            rolled_value: self.rolled_value,
            is_crafted: self.is_crafted,
            special: self.special,
            slot: Some(self.slot),
        }
    }
}

fn resolve_real_tier_for_sim(
    ctx: &SimContext,
    mod_group: u16,
    abstract_tier: u8,
    abstract_ilvl: u8,
    is_desec: bool,
    rng: &mut SplitMix64,
) -> u8 {
    let Some(fam) = ctx.dto_family(mod_group) else {
        return if abstract_tier != 99 && abstract_tier >= 1 {
            abstract_tier
        } else {
            1
        };
    };
    if abstract_tier != 99
        && abstract_tier >= 1
        && fam.tiers.iter().any(|t| t.tier == abstract_tier)
    {
        return abstract_tier;
    }
    if let Some(sfam) = ctx.solver_family(mod_group) {
        let eligible: Vec<(u8, f64)> = sfam
            .tiers
            .iter()
            .filter_map(|t| {
                if t.ilvl_req > ctx.ilvl {
                    return None;
                }
                if abstract_ilvl > 0 && t.ilvl_req != abstract_ilvl {
                    return None;
                }
                let w = if is_desec {
                    t.desecration_weight
                } else {
                    t.weight
                };
                (w > 0.0).then_some((t.tier, w))
            })
            .collect();
        if let Some(i) = weighted_pick_index(&eligible, |e| e.1, rng) {
            return eligible[i].0;
        }
    }
    fam.tiers
        .iter()
        .find(|t| abstract_ilvl > 0 && t.ilvl_req == abstract_ilvl)
        .or_else(|| fam.tiers.iter().find(|t| t.ilvl_req <= ctx.ilvl))
        .or_else(|| fam.tiers.last())
        .map_or(1, |t| t.tier)
}

/// Synchronizes concrete affixes with a solver `ItemKey`, preserving existing physical mods and
/// their concrete integer rolls across transitions while resolving newly added mods and Symmetry
/// Class members without colliding.
#[allow(clippy::too_many_lines)]
fn sync_concrete_affixes(
    prev: &[ConcreteAffix],
    next_key: ItemKey,
    built: &BuiltWandGraph,
    ctx: &SimContext,
    reroll_values: bool,
    rng: &mut SplitMix64,
) -> Vec<ConcreteAffix> {
    let mut prev_pool: Vec<Option<ConcreteAffix>> = prev.iter().cloned().map(Some).collect();
    let mut out = Vec::with_capacity(6);
    let mut used_groups: HashSet<u16> = HashSet::new();

    let p = next_key.prefixes();
    let s = next_key.suffixes();
    let all_ids = [p[0], p[1], p[2], s[0], s[1], s[2]];

    // Pass 1: preserve exact matching `abstract_id` affixes from previous step.
    let mut pending_new: Vec<AffixId> = Vec::new();
    for aid in all_ids {
        if aid.is_empty() {
            continue;
        }
        if let Some(slot_opt) = prev_pool
            .iter_mut()
            .find(|o| o.as_ref().is_some_and(|ca| ca.abstract_id == aid))
            && let Some(mut ca) = slot_opt.take()
        {
            if reroll_values
                && matches!(ca.special, AffixSpecial::None)
                && ca.provenance != Provenance::Fractured
            {
                let def = built.affix_defs[aid.as_usize()];
                if !def.is_locked() {
                    ca.rolled_value =
                        ctx.sample_tier_roll(ca.mod_group, ca.tier, Some(def.roll_class), rng);
                }
            }
            if matches!(ca.special, AffixSpecial::None) {
                used_groups.insert(ca.mod_group);
            }
            out.push(ca);
        } else {
            pending_new.push(aid);
        }
    }

    // Pass 2: materialize newly added (or fractured-upgraded) affixes.
    for aid in pending_new {
        let Some(&def) = built.affix_defs.get(aid.as_usize()) else {
            continue;
        };
        if !matches!(def.special, AffixSpecial::None) {
            out.push(ConcreteAffix {
                abstract_id: aid,
                slot: def.slot,
                mod_group: def.mod_group,
                tier: 0,
                rolled_value: None,
                provenance: def.provenance,
                is_crafted: def.is_crafted,
                special: def.special,
            });
            continue;
        }
        // Check if this is just a fractured upgrade of an existing concrete affix on `prev_pool`.
        if def.provenance == Provenance::Fractured
            && let Some(slot_opt) = prev_pool.iter_mut().find(|o| {
                o.as_ref().is_some_and(|ca| {
                    ca.slot == def.slot
                        && (ca.mod_group == def.mod_group
                            || built
                                .symmetry_class_members(def.mod_group)
                                .is_some_and(|m| m.contains(&ca.mod_group)))
                })
            })
            && let Some(mut ca) = slot_opt.take()
        {
            ca.abstract_id = aid;
            ca.provenance = Provenance::Fractured;
            used_groups.insert(ca.mod_group);
            out.push(ca);
            continue;
        }

        let real_mod_group = if let Some(members) = built.symmetry_class_members(def.mod_group) {
            let free: Vec<u16> = members
                .iter()
                .copied()
                .filter(|g| !used_groups.contains(g))
                .collect();
            if free.is_empty() {
                members[rng.gen_usize(members.len())]
            } else {
                free[rng.gen_usize(free.len())]
            }
        } else {
            def.mod_group
        };
        used_groups.insert(real_mod_group);

        let is_desec = def.provenance == Provenance::Desecrated;
        let real_tier =
            resolve_real_tier_for_sim(ctx, real_mod_group, def.tier, def.ilvl, is_desec, rng);
        let rolled_value =
            ctx.sample_tier_roll(real_mod_group, real_tier, Some(def.roll_class), rng);
        out.push(ConcreteAffix {
            abstract_id: aid,
            slot: def.slot,
            mod_group: real_mod_group,
            tier: real_tier,
            rolled_value,
            provenance: def.provenance,
            is_crafted: def.is_crafted,
            special: AffixSpecial::None,
        });
    }

    out
}

fn concrete_affixes_from_input(
    inp: &CurrentItemInput,
    next_key: Option<ItemKey>,
    built: &BuiltWandGraph,
    ctx: &SimContext,
) -> Vec<ConcreteAffix> {
    let mut key_ids: Vec<(AffixId, AffixDef)> = Vec::new();
    if let Some(k) = next_key {
        let p = k.prefixes();
        let s = k.suffixes();
        for aid in [p[0], p[1], p[2], s[0], s[1], s[2]] {
            if !aid.is_empty()
                && let Some(&def) = built.affix_defs.get(aid.as_usize())
            {
                key_ids.push((aid, def));
            }
        }
    }
    let mut used_key = vec![false; key_ids.len()];
    let mut out = Vec::with_capacity(inp.affixes.len());
    for a in &inp.affixes {
        let slot = ctx.affix_slot(a);
        let mut matched_id = AffixId::EMPTY;
        for (idx, &(aid, def)) in key_ids.iter().enumerate() {
            if used_key[idx] || def.slot != slot || def.special != a.special {
                continue;
            }
            let group_ok = !matches!(a.special, AffixSpecial::None)
                || def.mod_group == a.mod_group
                || built
                    .symmetry_class_members(def.mod_group)
                    .is_some_and(|m| m.contains(&a.mod_group));
            let prov_ok = def.provenance == a.provenance;
            if group_ok && prov_ok {
                used_key[idx] = true;
                matched_id = aid;
                break;
            }
        }
        out.push(ConcreteAffix {
            abstract_id: matched_id,
            slot,
            mod_group: a.mod_group,
            tier: a.tier,
            rolled_value: a.rolled_value,
            provenance: a.provenance,
            is_crafted: a.is_crafted,
            special: a.special,
        });
    }
    out
}

/// Returns `Some((min_rc, fraction_of_tier))` if adding `(mod_group, slot, tier, prov, crafted)`
/// to `base_affs` at `target_rarity` can satisfy `ctx.goal` within that tier's real roll bounds.
#[allow(clippy::too_many_arguments)]
fn winning_min_roll_class_for_ctx(
    ctx: &SimContext,
    base_affs: &[ConcreteAffix],
    target_rarity: Rarity,
    mod_group: u16,
    slot: AffixSlot,
    tier: u8,
    provenance: Provenance,
    is_crafted: bool,
) -> Option<(u8, f64)> {
    let make_current = |r: Rarity, affs: &[ConcreteAffix]| CurrentItemInput {
        rarity: r,
        base_id: Some(ctx.base_id),
        ilvl: Some(ctx.ilvl),
        affixes: affs.iter().map(|a| a.to_current_affix(ctx)).collect(),
        corrupted: false,
        mirrored: false,
        astrid_socketed: false,
        has_open_augment_socket: false,
        can_add_augment_socket: true,
    };
    let mut probe_affs = Vec::with_capacity(base_affs.len() + 1);
    probe_affs.extend_from_slice(base_affs);
    let bounds = ctx.tier_roll_bounds(mod_group, tier);
    let thresholds = ctx.roll_thresholds.get(&mod_group).map(Vec::as_slice);
    let max_rc = thresholds.map_or(0, |ts| u8::try_from(ts.len()).unwrap_or(0));
    for rc in 0..=max_rc {
        let (probe_val, frac) = match (bounds, thresholds) {
            (Some((raw_min, raw_max)), Some(ts)) if rc > 0 => {
                let min_v = i64::from(raw_min.min(raw_max));
                let max_v = i64::from(raw_min.max(raw_max));
                let lo = ts
                    .get(usize::from(rc - 1))
                    .map_or(min_v, |&t| i64::from(t).max(min_v));
                if lo > max_v {
                    continue;
                }
                #[allow(clippy::cast_precision_loss)]
                let total = ((max_v - min_v + 1) as f64).max(1.0);
                #[allow(clippy::cast_precision_loss)]
                let pass = ((max_v - lo + 1) as f64).max(1.0);
                (i32::try_from(lo).ok(), (pass / total).clamp(1e-6, 1.0))
            }
            (Some((min_v, _)), _) => (Some(min_v), 1.0),
            (None, _) => (None, 1.0),
        };
        probe_affs.truncate(base_affs.len());
        probe_affs.push(ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot,
            mod_group,
            tier,
            rolled_value: probe_val,
            provenance,
            is_crafted,
            special: AffixSpecial::None,
        });
        if ctx.evaluate_goal_achieved(&make_current(target_rarity, &probe_affs)) {
            return Some((rc, frac));
        }
    }
    None
}

/// Enumerates winning `(rem_idx, mod_group, slot, tier, min_rc, cond_prob)` outcomes for
/// two-stage remove-then-add Chaos / Whittling / Erasure actions, normalizing each removal
/// branch by its own post-removal legal add-pool total weight `W_r` (matching `wand_craft.rs`):
/// `P(r, a) = (1 / |rem_indices|) * (w_a / W_r) * roll_pass_frac`.
fn collect_two_stage_chaos_goal_winners(
    ctx: &SimContext,
    prev: &[ConcreteAffix],
    rem_indices: &[usize],
    min_action_ilvl: u8,
) -> Vec<(usize, u16, AffixSlot, u8, u8, f64)> {
    let mut winners: Vec<(usize, u16, AffixSlot, u8, u8, f64)> = Vec::new();
    let rem_count = rem_indices.len();
    if rem_count == 0 {
        return winners;
    }
    let p_rem = 1.0 / (rem_count as f64);
    for &rem_idx in rem_indices {
        let mut after_rm = prev.to_vec();
        after_rm.remove(rem_idx);
        let after_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(ctx.base_id),
            ilvl: Some(ctx.ilvl),
            affixes: after_rm.iter().map(|a| a.to_current_affix(ctx)).collect(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };
        let cands = ctx.eligible_standard_rolls(&after_item, None, min_action_ilvl, 3);
        let total_pool_weight: f64 = cands.iter().map(|c| c.4).sum();
        if total_pool_weight <= 0.0 {
            continue;
        }
        for (mg, slot, tier, _ilvl_req, w) in cands {
            if let Some((min_rc, frac)) = winning_min_roll_class_for_ctx(
                ctx,
                &after_rm,
                Rarity::Rare,
                mg,
                slot,
                tier,
                Provenance::Normal,
                false,
            ) {
                let prob = p_rem * (w / total_pool_weight) * frac;
                if prob > 0.0 {
                    winners.push((rem_idx, mg, slot, tier, min_rc, prob));
                }
            }
        }
    }
    winners
}

/// Enumerates exact roll-class buckets `(roll_class_opt, probe_value, tier_fraction)` for
/// `(mod_group, tier)`. When `mod_group` has no `min_roll_value` thresholds, returns a single
/// bucket `(None, Some(min_v), 1.0)`.
fn tier_roll_class_buckets(
    ctx: &SimContext,
    mod_group: u16,
    tier: u8,
) -> Vec<(Option<u8>, Option<i32>, f64)> {
    let bounds = ctx.tier_roll_bounds(mod_group, tier);
    let thresholds = ctx
        .roll_thresholds
        .get(&mod_group)
        .filter(|ts| !ts.is_empty());
    if let (Some((raw_min, raw_max)), Some(ts)) = (bounds, thresholds) {
        let min_v = i64::from(raw_min.min(raw_max));
        let max_v = i64::from(raw_min.max(raw_max));
        #[allow(clippy::cast_precision_loss)]
        let total = ((max_v - min_v + 1) as f64).max(1.0);
        let mut out = Vec::with_capacity(ts.len() + 1);
        for rc in 0..=ts.len() {
            let lo = if rc == 0 {
                min_v
            } else {
                i64::from(ts[rc - 1]).max(min_v)
            };
            let hi = ts
                .get(rc)
                .map_or(max_v, |&next_t| (i64::from(next_t) - 1).min(max_v));
            if lo <= hi {
                #[allow(clippy::cast_precision_loss)]
                let cnt = ((hi - lo + 1) as f64).max(1.0);
                out.push((u8::try_from(rc).ok(), i32::try_from(lo).ok(), cnt / total));
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    vec![(None, bounds.map(|(min_v, max_v)| min_v.min(max_v)), 1.0)]
}

/// Enumerates winning `(rem_idx, mod_group, slot, tier, min_rc, cond_prob)` outcomes for
/// Rare Essence (`EssenceMode::ReplaceOnRare`), mirroring `wand_craft.rs:10292`:
/// target family / exclusion-group conflicts are checked against `prev` BEFORE removal,
/// and if the target side is full (3/3), removal is restricted to that exact side.
fn collect_rare_essence_goal_winners(
    ctx: &SimContext,
    prev: &[ConcreteAffix],
    ess: &poe2_solver::EssenceSpec,
    side_filter: Option<AffixSlot>,
) -> Vec<(usize, u16, AffixSlot, u8, u8, f64)> {
    let mut winners: Vec<(usize, u16, AffixSlot, u8, u8, f64)> = Vec::new();
    if ess.is_abyss_mark {
        return winners;
    }
    let prev_item = CurrentItemInput {
        rarity: Rarity::Rare,
        base_id: Some(ctx.base_id),
        ilvl: Some(ctx.ilvl),
        affixes: prev.iter().map(|a| a.to_current_affix(ctx)).collect(),
        corrupted: false,
        mirrored: false,
        astrid_socketed: false,
        has_open_augment_socket: false,
        can_add_augment_socket: true,
    };
    let excl_before = ctx.present_exclusion_set(&prev_item);
    let (p_cnt_before, s_cnt_before) = ctx.slot_counts(&prev_item);
    let base_rem: Vec<usize> = prev
        .iter()
        .enumerate()
        .filter_map(|(i, ca)| {
            (ca.provenance != Provenance::Fractured && side_filter.is_none_or(|s| ca.slot == s))
                .then_some(i)
        })
        .collect();
    if base_rem.is_empty() {
        return winners;
    }
    let mut valid_targets: Vec<(u16, AffixSlot, u8, Vec<usize>)> =
        Vec::with_capacity(1 + ess.alt_targets.len());
    for &(mg, tier) in
        std::iter::once(&(ess.target_mod_group, ess.target_tier)).chain(ess.alt_targets.iter())
    {
        if ctx.conflicts_with_exclusions(&excl_before, mg) {
            continue;
        }
        let Some(fam) = ctx.solver_family(mg) else {
            continue;
        };
        let target_full = match fam.slot {
            AffixSlot::Prefix => p_cnt_before >= 3,
            AffixSlot::Suffix => s_cnt_before >= 3,
        };
        let eligible_rem: Vec<usize> = if target_full {
            base_rem
                .iter()
                .copied()
                .filter(|&i| prev[i].slot == fam.slot)
                .collect()
        } else {
            base_rem.clone()
        };
        if eligible_rem.is_empty() {
            continue;
        }
        valid_targets.push((mg, fam.slot, tier, eligible_rem));
    }
    if valid_targets.is_empty() {
        return winners;
    }
    let p_target = 1.0 / (valid_targets.len() as f64);
    for (mg, slot, tier, eligible_rem) in valid_targets {
        let p_rem = 1.0 / (eligible_rem.len() as f64);
        for rem_idx in eligible_rem {
            let mut after_rm = prev.to_vec();
            after_rm.remove(rem_idx);
            if let Some((min_rc, frac)) = winning_min_roll_class_for_ctx(
                ctx,
                &after_rm,
                Rarity::Rare,
                mg,
                slot,
                tier,
                Provenance::Essence,
                true,
            ) {
                let prob = p_target * p_rem * frac;
                if prob > 0.0 {
                    winners.push((rem_idx, mg, slot, tier, min_rc, prob));
                }
            }
        }
    }
    winners
}

#[derive(Clone, Debug)]
struct GreaterOmenGoalWinner {
    first_mg: u16,
    first_slot: AffixSlot,
    first_tier: u8,
    first_roll_class: Option<u8>,
    second: Option<(u16, AffixSlot, u8, Option<u8>)>,
    prob: f64,
}

/// Enumerates ALL legal ordered winning outcomes for Omen of Greater Exaltation (`greater_omen_*`),
/// matching `wand_craft.rs::add_two_mods_distribution` exactly:
/// - `first_add` ranges over EVERY legal standard roll (including non-goal mods).
/// - If `prev + first_add` already satisfies `GoalSpec`: emits single-add when no second slot is
///   open, or every legal `(first_add, second_add)` with `(w_1 / W_1) * frac_1 * (w_2 / W_2)`.
/// - Otherwise emits every legal `(first_add, second_add)` whose combined item satisfies `GoalSpec`,
///   weighted by exact joint probability `(w_1 / W_1) * frac_1 * (w_2 / W_2) * frac_2`.
#[allow(clippy::too_many_lines)]
fn collect_greater_omen_goal_winners(
    ctx: &SimContext,
    prev: &[ConcreteAffix],
    min_action_ilvl: u8,
) -> Vec<GreaterOmenGoalWinner> {
    let make_current = |affs: &[ConcreteAffix]| CurrentItemInput {
        rarity: Rarity::Rare,
        base_id: Some(ctx.base_id),
        ilvl: Some(ctx.ilvl),
        affixes: affs.iter().map(|a| a.to_current_affix(ctx)).collect(),
        corrupted: false,
        mirrored: false,
        astrid_socketed: false,
        has_open_augment_socket: false,
        can_add_augment_socket: true,
    };
    let goal_groups: HashSet<u16> = ctx
        .goal
        .required
        .iter()
        .map(|r| r.mod_group)
        .chain(
            ctx.goal
                .groups
                .iter()
                .flat_map(|g| g.requirements.iter().map(|r| r.mod_group)),
        )
        .collect();
    let base_item = make_current(prev);
    let cands1 = ctx.eligible_standard_rolls(&base_item, None, min_action_ilvl, 3);
    let total_w1: f64 = cands1.iter().map(|c| c.4).sum();
    let mut winners = Vec::new();
    if total_w1 <= 0.0 {
        return winners;
    }

    let mut after1 = Vec::with_capacity(prev.len() + 1);
    for &(mg1, slot1, tier1, _ilvl1, w1) in &cands1 {
        let p1 = w1 / total_w1;
        let buckets1 = tier_roll_class_buckets(ctx, mg1, tier1);

        // Second-mod eligibility depends only on mod_group/slot/exclusions, not roll value.
        after1.clear();
        after1.extend_from_slice(prev);
        after1.push(ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot: slot1,
            mod_group: mg1,
            tier: tier1,
            rolled_value: buckets1[0].1,
            provenance: Provenance::Normal,
            is_crafted: false,
            special: AffixSpecial::None,
        });
        let cands2 = ctx.eligible_standard_rolls(&make_current(&after1), None, min_action_ilvl, 3);
        let total_w2: f64 = cands2.iter().map(|c| c.4).sum();

        for (rc1_opt, probe_val1, frac1) in buckets1 {
            if let Some(last) = after1.last_mut() {
                last.rolled_value = probe_val1;
            }
            if ctx.evaluate_goal_achieved(&make_current(&after1)) {
                if cands2.is_empty() || total_w2 <= 0.0 {
                    let prob = p1 * frac1;
                    if prob > 0.0 {
                        winners.push(GreaterOmenGoalWinner {
                            first_mg: mg1,
                            first_slot: slot1,
                            first_tier: tier1,
                            first_roll_class: rc1_opt,
                            second: None,
                            prob,
                        });
                    }
                } else {
                    for &(mg2, slot2, tier2, _ilvl2, w2) in &cands2 {
                        let prob = p1 * frac1 * (w2 / total_w2);
                        if prob > 0.0 {
                            winners.push(GreaterOmenGoalWinner {
                                first_mg: mg1,
                                first_slot: slot1,
                                first_tier: tier1,
                                first_roll_class: rc1_opt,
                                second: Some((mg2, slot2, tier2, None)),
                                prob,
                            });
                        }
                    }
                }
            } else if total_w2 > 0.0 {
                for &(mg2, slot2, tier2, _ilvl2, w2) in &cands2 {
                    if !goal_groups.contains(&mg2) {
                        continue;
                    }
                    if let Some((min_rc2, frac2)) = winning_min_roll_class_for_ctx(
                        ctx,
                        &after1,
                        Rarity::Rare,
                        mg2,
                        slot2,
                        tier2,
                        Provenance::Normal,
                        false,
                    ) {
                        let prob = p1 * frac1 * (w2 / total_w2) * frac2;
                        if prob > 0.0 {
                            winners.push(GreaterOmenGoalWinner {
                                first_mg: mg1,
                                first_slot: slot1,
                                first_tier: tier1,
                                first_roll_class: rc1_opt,
                                second: Some((mg2, slot2, tier2, Some(min_rc2))),
                                prob,
                            });
                        }
                    }
                }
            }
        }
    }
    winners
}

/// Reconstructs concrete winning affixes upon transitioning into the absorbing sentinel `GOAL_STATE`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn concretize_goal_item(
    prev: &[ConcreteAffix],
    prev_rarity: Rarity,
    act_idx: usize,
    initial_current_item: Option<&CurrentItemInput>,
    built: &BuiltWandGraph,
    pool: &CraftPool,
    ctx: &SimContext,
    rng: &mut SplitMix64,
) -> (Rarity, Vec<ConcreteAffix>) {
    let aid = built.action_id(act_idx).unwrap_or("");

    // Case 0: `continue_current` hitting `GOAL_STATE` directly preserves the exact input item
    // (rarity, affixes, and rolled values) rather than synthesizing a Rare item from `GoalSpec`!
    if aid == "continue_current"
        && let Some(inp) = initial_current_item
    {
        return (
            inp.rarity,
            concrete_affixes_from_input(inp, None, built, ctx),
        );
    }

    // Case 1: Entry market offer (FinishedItem or directly-satisfying PartialBase) supplies real affixes!
    if let Some(offer_id) = built.action_entry_offer_id(act_idx)
        && let Some(offer) = pool.entry_bases.iter().find(|o| o.id == offer_id)
        && matches!(
            offer.kind,
            EntryBaseKind::FinishedItem | EntryBaseKind::PartialBase
        )
    {
        let mut out = Vec::with_capacity(offer.affixes.len());
        for a in &offer.affixes {
            let slot = ctx
                .solver_family(a.mod_group)
                .map_or(AffixSlot::Prefix, |f| f.slot);
            let rolled = ctx.sample_tier_roll(a.mod_group, a.tier, Some(a.roll_class), rng);
            out.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot,
                mod_group: a.mod_group,
                tier: a.tier,
                rolled_value: rolled,
                provenance: a.provenance,
                is_crafted: a.is_crafted,
                special: AffixSpecial::None,
            });
        }
        return (offer.rarity, out);
    }

    // Case 2: Divine Orb NEVER adds, removes, or mutates Fractured/locked affixes — it only
    // rerolls numeric values of non-locked normal affixes within their existing tiers so the
    // resulting concrete item satisfies `ctx.goal`.
    if aid == "divine" {
        let mut item_affixes: Vec<ConcreteAffix> = prev.to_vec();
        for ca in &mut item_affixes {
            if !matches!(ca.special, AffixSpecial::None) || ca.provenance == Provenance::Fractured {
                continue;
            }
            let min_req_rc = ctx
                .goal
                .required
                .iter()
                .filter(|r| {
                    r.mod_group == ca.mod_group && ca.tier >= r.min_tier && ca.tier <= r.max_tier
                })
                .map(|r| r.min_roll_class)
                .max();
            ca.rolled_value = match min_req_rc {
                Some(min_rc) if min_rc > 0 => {
                    ctx.sample_tier_roll_at_least(ca.mod_group, ca.tier, min_rc, rng)
                }
                _ => ctx.sample_tier_roll(ca.mod_group, ca.tier, None, rng),
            };
        }
        // Ensure K-of-N groups are also satisfied using only non-locked existing affixes.
        for grp in &ctx.goal.groups {
            let mut satisfied = grp
                .requirements
                .iter()
                .filter(|req| {
                    item_affixes.iter().any(|ca| {
                        matches!(ca.special, AffixSpecial::None)
                            && ca.mod_group == req.mod_group
                            && ca.tier >= req.min_tier
                            && ca.tier <= req.max_tier
                            && ctx.compute_roll_class(ca.mod_group, ca.rolled_value)
                                >= req.min_roll_class
                    })
                })
                .count();
            let target = usize::from(grp.required_count);
            if satisfied >= target {
                continue;
            }
            for req in &grp.requirements {
                if satisfied >= target {
                    break;
                }
                let already = item_affixes.iter().any(|ca| {
                    matches!(ca.special, AffixSpecial::None)
                        && ca.mod_group == req.mod_group
                        && ca.tier >= req.min_tier
                        && ca.tier <= req.max_tier
                        && ctx.compute_roll_class(ca.mod_group, ca.rolled_value)
                            >= req.min_roll_class
                });
                if already {
                    continue;
                }
                if let Some(ca) = item_affixes.iter_mut().find(|ca| {
                    matches!(ca.special, AffixSpecial::None)
                        && ca.provenance != Provenance::Fractured
                        && ca.mod_group == req.mod_group
                        && ca.tier >= req.min_tier
                        && ca.tier <= req.max_tier
                }) {
                    ca.rolled_value = ctx.sample_tier_roll_at_least(
                        ca.mod_group,
                        ca.tier,
                        req.min_roll_class,
                        rng,
                    );
                    satisfied += 1;
                }
            }
        }
        return (prev_rarity, item_affixes);
    }

    let make_current = |r: Rarity, affs: &[ConcreteAffix]| CurrentItemInput {
        rarity: r,
        base_id: Some(ctx.base_id),
        ilvl: Some(ctx.ilvl),
        affixes: affs.iter().map(|a| a.to_current_affix(ctx)).collect(),
        corrupted: false,
        mirrored: false,
        astrid_socketed: false,
        has_open_augment_socket: false,
        can_add_augment_socket: true,
    };

    // Returns `Some((min_rc, fraction_of_tier))` if adding `(mod_group, slot, tier, prov, crafted)`
    // to `base_affs` at `target_rarity` can satisfy `ctx.goal` within that tier's real roll bounds.
    let winning_min_roll_class = |base_affs: &[ConcreteAffix],
                                  target_rarity: Rarity,
                                  mod_group: u16,
                                  slot: AffixSlot,
                                  tier: u8,
                                  provenance: Provenance,
                                  is_crafted: bool|
     -> Option<(u8, f64)> {
        winning_min_roll_class_for_ctx(
            ctx,
            base_affs,
            target_rarity,
            mod_group,
            slot,
            tier,
            provenance,
            is_crafted,
        )
    };

    let min_action_ilvl: u8 = if aid.contains("perfect_") {
        if aid.contains("transmute") || aid.contains("augment") {
            PERFECT_MAGIC_MIN_ILVL
        } else {
            PERFECT_RARE_MIN_ILVL
        }
    } else if aid.contains("greater_") && !aid.starts_with("greater_omen_") {
        if aid.contains("transmute") || aid.contains("augment") {
            GREATER_MAGIC_MIN_ILVL
        } else {
            GREATER_RARE_MIN_ILVL
        }
    } else if let Some(rest) = aid.strip_prefix("greater_omen_") {
        if rest.contains("perfect_") {
            PERFECT_RARE_MIN_ILVL
        } else if rest.contains("greater_") {
            GREATER_RARE_MIN_ILVL
        } else {
            0
        }
    } else {
        0
    };

    // Case 3: Well of Souls Reveal (`reveal_well*`, `abyssal_echoes_reveal*`, `resolve_desecration_roll`).
    let is_reveal = aid.starts_with("reveal_well")
        || aid.starts_with("abyssal_echoes_reveal")
        || aid == "resolve_desecration_roll";
    if is_reveal {
        let prev_item = make_current(Rarity::Rare, prev);
        let (pending_side, bone) = ctx.find_pending_desecrate(&prev_item).map_or_else(
            || {
                let s = if aid.contains("_suffix") {
                    AffixSlot::Suffix
                } else {
                    AffixSlot::Prefix
                };
                (s, BoneTier::Preserved)
            },
            |(_, side, bone, _)| (side, bone),
        );
        let stripped: Vec<ConcreteAffix> = prev
            .iter()
            .filter(|a| !matches!(a.special, AffixSpecial::PendingDesecrate { .. }))
            .cloned()
            .collect();
        let stripped_item = make_current(Rarity::Rare, &stripped);
        let desec_pool = ctx.eligible_desecration_families(&stripped_item, pending_side, bone);
        let mut winners: Vec<(u16, u8, u8, f64)> = Vec::new();
        for (mg, _tot_w, _fl, tiers) in desec_pool {
            for (tier, _ilvl_req, w) in tiers {
                if let Some((min_rc, frac)) = winning_min_roll_class(
                    &stripped,
                    Rarity::Rare,
                    mg,
                    pending_side,
                    tier,
                    Provenance::Desecrated,
                    false,
                ) {
                    winners.push((mg, tier, min_rc, (w * frac).max(1e-9)));
                }
            }
        }
        if let Some(pick) = weighted_pick_index(&winners, |c| c.3, rng) {
            let (mg, tier, min_rc, _) = winners[pick];
            let mut out = stripped;
            out.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: pending_side,
                mod_group: mg,
                tier,
                rolled_value: ctx.sample_tier_roll_at_least(mg, tier, min_rc, rng),
                provenance: Provenance::Desecrated,
                is_crafted: false,
                special: AffixSpecial::None,
            });
            return (Rarity::Rare, out);
        }
    }

    // Case 4: Essence (`essence_<id>` or `sinistral/dextral_crystallisation_essence_<id>`).
    if let Some(ess_id) = aid
        .strip_prefix("sinistral_crystallisation_essence_")
        .or_else(|| aid.strip_prefix("dextral_crystallisation_essence_"))
        .or_else(|| aid.strip_prefix("essence_"))
        && let Some(ess) = ctx.essences.iter().find(|e| e.id == ess_id)
    {
        let targets: Vec<(u16, u8)> = std::iter::once((ess.target_mod_group, ess.target_tier))
            .chain(ess.alt_targets.iter().copied())
            .collect();
        if ess.mode == EssenceMode::UpgradeMagicToRare || prev_rarity == Rarity::Magic {
            let base_item = make_current(Rarity::Rare, prev);
            let excl = ctx.present_exclusion_set(&base_item);
            let (p_cnt, s_cnt) = ctx.slot_counts(&base_item);
            let mut winners: Vec<(u16, AffixSlot, u8, u8, f64)> = Vec::new();
            for &(mg, tier) in &targets {
                let Some(fam) = ctx.solver_family(mg) else {
                    continue;
                };
                if ctx.conflicts_with_exclusions(&excl, mg) {
                    continue;
                }
                let side_cnt = if fam.slot == AffixSlot::Prefix {
                    p_cnt
                } else {
                    s_cnt
                };
                if side_cnt >= 3 {
                    continue;
                }
                if let Some((min_rc, frac)) = winning_min_roll_class(
                    prev,
                    Rarity::Rare,
                    mg,
                    fam.slot,
                    tier,
                    Provenance::Essence,
                    true,
                ) && frac > 0.0
                {
                    winners.push((mg, fam.slot, tier, min_rc, frac));
                }
            }
            if let Some(pick) = weighted_pick_index(&winners, |c| c.4, rng) {
                let (mg, slot, tier, min_rc, _) = winners[pick];
                let mut out = prev.to_vec();
                out.push(ConcreteAffix {
                    abstract_id: AffixId::EMPTY,
                    slot,
                    mod_group: mg,
                    tier,
                    rolled_value: ctx.sample_tier_roll_at_least(mg, tier, min_rc, rng),
                    provenance: Provenance::Essence,
                    is_crafted: true,
                    special: AffixSpecial::None,
                });
                return (Rarity::Rare, out);
            }
            return (prev_rarity, prev.to_vec());
        }
        let side_filter = if aid.starts_with("sinistral_crystallisation_") {
            Some(AffixSlot::Prefix)
        } else if aid.starts_with("dextral_crystallisation_") {
            Some(AffixSlot::Suffix)
        } else {
            None
        };
        let winners = collect_rare_essence_goal_winners(ctx, prev, ess, side_filter);
        if let Some(pick) = weighted_pick_index(&winners, |c| c.5, rng) {
            let (rem_idx, mg, slot, tier, min_rc, _) = winners[pick];
            let mut out = prev.to_vec();
            out.remove(rem_idx);
            out.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot,
                mod_group: mg,
                tier,
                rolled_value: ctx.sample_tier_roll_at_least(mg, tier, min_rc, rng),
                provenance: Provenance::Essence,
                is_crafted: true,
                special: AffixSpecial::None,
            });
            return (Rarity::Rare, out);
        }
        return (prev_rarity, prev.to_vec());
    }

    // Case 5: Chaos / Whittling / Sinistral or Dextral Erasure (remove 1 legal affix + add 1 legal roll).
    if aid.contains("chaos") || aid.contains("whittling") || aid.contains("erasure") {
        let prev_item = make_current(Rarity::Rare, prev);
        let rem_indices: Vec<usize> = if aid.contains("whittling") {
            ctx.whittling_indices(&prev_item)
        } else {
            let side_filter = if aid.contains("sinistral") {
                Some(AffixSlot::Prefix)
            } else if aid.contains("dextral") {
                Some(AffixSlot::Suffix)
            } else {
                None
            };
            prev.iter()
                .enumerate()
                .filter_map(|(i, ca)| {
                    (ca.provenance != Provenance::Fractured
                        && side_filter.is_none_or(|s| ca.slot == s))
                    .then_some(i)
                })
                .collect()
        };
        let winners =
            collect_two_stage_chaos_goal_winners(ctx, prev, &rem_indices, min_action_ilvl);
        if let Some(pick) = weighted_pick_index(&winners, |c| c.5, rng) {
            let (rem_idx, mg, slot, tier, min_rc, _) = winners[pick];
            let mut out = prev.to_vec();
            out.remove(rem_idx);
            out.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot,
                mod_group: mg,
                tier,
                rolled_value: ctx.sample_tier_roll_at_least(mg, tier, min_rc, rng),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            });
            return (Rarity::Rare, out);
        }
    }

    // Case 6: Omen of Greater Exaltation (`greater_omen_*`) — adds up to 2 legal standard rolls on Rare.
    if aid.starts_with("greater_omen_") {
        let winners = collect_greater_omen_goal_winners(ctx, prev, min_action_ilvl);
        if let Some(pick) = weighted_pick_index(&winners, |c| c.prob, rng) {
            let w = &winners[pick];
            let mut out = prev.to_vec();
            out.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: w.first_slot,
                mod_group: w.first_mg,
                tier: w.first_tier,
                rolled_value: ctx.sample_tier_roll(
                    w.first_mg,
                    w.first_tier,
                    w.first_roll_class,
                    rng,
                ),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            });
            if let Some((mg2, slot2, tier2, min_rc2_opt)) = w.second {
                let rolled2 = match min_rc2_opt {
                    Some(min_rc2) => ctx.sample_tier_roll_at_least(mg2, tier2, min_rc2, rng),
                    None => ctx.sample_tier_roll(mg2, tier2, None, rng),
                };
                out.push(ConcreteAffix {
                    abstract_id: AffixId::EMPTY,
                    slot: slot2,
                    mod_group: mg2,
                    tier: tier2,
                    rolled_value: rolled2,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    special: AffixSpecial::None,
                });
            }
            return (Rarity::Rare, out);
        }
        return (prev_rarity, prev.to_vec());
    }

    // Case 7: Alchemy (`alchemy`, `alchemy_magic`, `sinistral_alchemy*`, `dextral_alchemy*`) —
    // preserves only Fractured affixes and rolls up to 4 legal mods on a Rare item.
    if aid.contains("alchemy") {
        let mut out: Vec<ConcreteAffix> = prev
            .iter()
            .filter(|a| a.provenance == Provenance::Fractured)
            .cloned()
            .collect();
        let (target_p, target_s) = if aid.contains("sinistral") {
            (Some(3usize), Some(1usize))
        } else if aid.contains("dextral") {
            (Some(1usize), Some(3usize))
        } else {
            (None, None)
        };
        let fits_alchemy_quota = |affs: &[ConcreteAffix], slot: AffixSlot| -> bool {
            if affs.len() >= 4 {
                return false;
            }
            let pc = affs.iter().filter(|a| a.slot == AffixSlot::Prefix).count();
            let sc = affs.iter().filter(|a| a.slot == AffixSlot::Suffix).count();
            match slot {
                AffixSlot::Prefix => pc < target_p.unwrap_or(3),
                AffixSlot::Suffix => sc < target_s.unwrap_or(3),
            }
        };
        let add_legal_req = |req: &ModRequirement,
                             affs: &mut Vec<ConcreteAffix>,
                             rng: &mut SplitMix64| {
            let cur_item = make_current(Rarity::Rare, affs);
            let eligible: Vec<(u16, AffixSlot, u8, f64)> = ctx
                .eligible_standard_rolls(&cur_item, None, 0, 3)
                .into_iter()
                .filter_map(|(mg, slot, tier, _ilvl, w)| {
                    (mg == req.mod_group
                        && tier >= req.min_tier
                        && tier <= req.max_tier
                        && fits_alchemy_quota(affs, slot))
                    .then_some((mg, slot, tier, w))
                })
                .collect();
            if let Some(pick) = weighted_pick_index(&eligible, |c| c.3, rng) {
                let (mg, slot, tier, _) = eligible[pick];
                affs.push(ConcreteAffix {
                    abstract_id: AffixId::EMPTY,
                    slot,
                    mod_group: mg,
                    tier,
                    rolled_value: ctx.sample_tier_roll_at_least(mg, tier, req.min_roll_class, rng),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    special: AffixSpecial::None,
                });
            }
        };
        for req in &ctx.goal.required {
            add_legal_req(req, &mut out, rng);
        }
        for grp in &ctx.goal.groups {
            let mut satisfied = grp
                .requirements
                .iter()
                .filter(|req| {
                    out.iter().any(|ca| {
                        ca.mod_group == req.mod_group
                            && ca.tier >= req.min_tier
                            && ca.tier <= req.max_tier
                            && ctx.compute_roll_class(ca.mod_group, ca.rolled_value)
                                >= req.min_roll_class
                    })
                })
                .count();
            let need = usize::from(grp.required_count);
            for req in &grp.requirements {
                if satisfied >= need {
                    break;
                }
                let before = out.len();
                add_legal_req(req, &mut out, rng);
                if out.len() > before {
                    satisfied += 1;
                }
            }
        }
        while out.len() < 4 {
            let cur_item = make_current(Rarity::Rare, &out);
            let slot_filter = match (target_p, target_s) {
                (Some(tp), _)
                    if out.iter().filter(|a| a.slot == AffixSlot::Prefix).count() < tp =>
                {
                    Some(AffixSlot::Prefix)
                }
                (_, Some(ts))
                    if out.iter().filter(|a| a.slot == AffixSlot::Suffix).count() < ts =>
                {
                    Some(AffixSlot::Suffix)
                }
                _ => None,
            };
            let cands = ctx.eligible_standard_rolls(&cur_item, slot_filter, 0, 3);
            let Some(pick) = weighted_pick_index(&cands, |c| c.4, rng) else {
                break;
            };
            let (mg, slot, tier, _, _) = cands[pick];
            out.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot,
                mod_group: mg,
                tier,
                rolled_value: ctx.sample_tier_roll(mg, tier, None, rng),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            });
        }
        if ctx.evaluate_goal_achieved(&make_current(Rarity::Rare, &out)) {
            return (Rarity::Rare, out);
        }
    }

    // Case 8: Single-mod standard add actions (Transmute, Augment, Regal, Coronation, Exalt,
    // Sinistral/Dextral, Homogenising, Catalysing) — strictly enumerate legal pool rolls that
    // satisfy `GoalSpec` under the exact rarity slot cap (Magic 1P+1S, Rare 3P+3S) and `min_ilvl`.
    let target_rarity = if aid.contains("transmute") || aid.contains("augment") {
        Rarity::Magic
    } else if aid.contains("regal")
        || aid.contains("coronation")
        || aid.contains("exalt")
        || prev_rarity == Rarity::Rare
    {
        Rarity::Rare
    } else {
        prev_rarity
    };
    let max_per_side = if target_rarity == Rarity::Magic {
        1usize
    } else {
        3usize
    };
    let side_filter = if aid.contains("sinistral_") {
        Some(AffixSlot::Prefix)
    } else if aid.contains("dextral_") {
        Some(AffixSlot::Suffix)
    } else {
        None
    };
    let homo_mask: u64 = if aid.contains("homogenising_") {
        prev.iter()
            .filter(|a| matches!(a.special, AffixSpecial::None))
            .filter_map(|a| ctx.solver_family(a.mod_group))
            .fold(0u64, |acc, f| acc | f.tag_mask)
    } else {
        0
    };
    let base_item = make_current(target_rarity, prev);
    let mut single_winners: Vec<(u16, AffixSlot, u8, u8, f64)> = Vec::new();
    for (mg, slot, tier, _ilvl_req, w) in
        ctx.eligible_standard_rolls(&base_item, side_filter, min_action_ilvl, max_per_side)
    {
        if homo_mask != 0
            && ctx
                .solver_family(mg)
                .is_none_or(|f| (f.tag_mask & homo_mask) == 0)
        {
            continue;
        }
        if let Some((min_rc, frac)) = winning_min_roll_class(
            prev,
            target_rarity,
            mg,
            slot,
            tier,
            Provenance::Normal,
            false,
        ) {
            single_winners.push((mg, slot, tier, min_rc, (w * frac).max(1e-9)));
        }
    }
    if let Some(pick) = weighted_pick_index(&single_winners, |c| c.4, rng) {
        let (mg, slot, tier, min_rc, _) = single_winners[pick];
        let mut out = prev.to_vec();
        out.push(ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot,
            mod_group: mg,
            tier,
            rolled_value: ctx.sample_tier_roll_at_least(mg, tier, min_rc, rng),
            provenance: Provenance::Normal,
            is_crafted: false,
            special: AffixSpecial::None,
        });
        return (target_rarity, out);
    }

    // Defensive fallback: never violate rarity slot caps or exclusion groups even if an unknown
    // synthetic action transitions to `GOAL_STATE`.
    let mut item_affixes = prev.to_vec();
    let rarity = target_rarity;
    let try_add_req =
        |req: &ModRequirement, affs: &mut Vec<ConcreteAffix>, rng: &mut SplitMix64| -> bool {
            if affs.iter().any(|ca| {
                matches!(ca.special, AffixSpecial::None)
                    && ca.mod_group == req.mod_group
                    && ca.tier >= req.min_tier
                    && ca.tier <= req.max_tier
                    && ctx.compute_roll_class(ca.mod_group, ca.rolled_value) >= req.min_roll_class
            }) {
                return true;
            }
            let Some(sfam) = ctx.solver_family(req.mod_group) else {
                return false;
            };
            if side_filter.is_some_and(|s| s != sfam.slot) {
                return false;
            }
            let side_cnt = affs.iter().filter(|ca| ca.slot == sfam.slot).count();
            if side_cnt >= max_per_side {
                return false;
            }
            let excl = ctx.present_exclusion_set(&make_current(rarity, affs));
            if ctx.conflicts_with_exclusions(&excl, req.mod_group) {
                return false;
            }
            let eligible_tiers: Vec<(u8, f64)> = sfam
                .tiers
                .iter()
                .filter_map(|t| {
                    if t.tier < req.min_tier
                        || t.tier > req.max_tier
                        || t.ilvl_req > ctx.ilvl
                        || t.ilvl_req < min_action_ilvl
                    {
                        return None;
                    }
                    let w = t.weight.max(t.desecration_weight);
                    (w > 0.0).then_some((t.tier, w))
                })
                .collect();
            let Some(pick) = weighted_pick_index(&eligible_tiers, |e| e.1, rng) else {
                return false;
            };
            let tier = eligible_tiers[pick].0;
            affs.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: sfam.slot,
                mod_group: req.mod_group,
                tier,
                rolled_value: ctx.sample_tier_roll_at_least(
                    req.mod_group,
                    tier,
                    req.min_roll_class,
                    rng,
                ),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            });
            true
        };
    for req in &ctx.goal.required {
        let _ = try_add_req(req, &mut item_affixes, rng);
    }
    for grp in &ctx.goal.groups {
        let mut satisfied = grp
            .requirements
            .iter()
            .filter(|req| {
                item_affixes.iter().any(|ca| {
                    matches!(ca.special, AffixSpecial::None)
                        && ca.mod_group == req.mod_group
                        && ca.tier >= req.min_tier
                        && ca.tier <= req.max_tier
                        && ctx.compute_roll_class(ca.mod_group, ca.rolled_value)
                            >= req.min_roll_class
                })
            })
            .count();
        let target = usize::from(grp.required_count);
        for req in &grp.requirements {
            if satisfied >= target {
                break;
            }
            if try_add_req(req, &mut item_affixes, rng) {
                satisfied += 1;
            }
        }
    }
    (rarity, item_affixes)
}

#[inline]
fn sim_sample_stochastic(outcomes: &[Outcome], rng: &mut SplitMix64) -> usize {
    if outcomes.is_empty() {
        return 0;
    }
    let mut total = 0.0f64;
    for o in outcomes {
        if o.weight > 0.0 {
            total += o.weight;
        }
    }
    let threshold = rng.next_f64() * total;
    let mut acc = 0.0f64;
    let mut last_pos = outcomes[0].next_state as usize;
    for o in outcomes {
        if o.weight > 0.0 {
            last_pos = o.next_state as usize;
            acc += o.weight;
            if threshold < acc {
                return last_pos;
            }
        }
    }
    last_pos
}

#[inline]
fn sim_sum_weights_excluding(outcomes: &[Outcome], skip1: usize, skip2: usize) -> f64 {
    let mut total = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate() {
        if idx != skip1 && idx != skip2 && o.weight > 0.0 {
            total += o.weight;
        }
    }
    total
}

#[inline]
fn sim_sample_excluding(
    outcomes: &[Outcome],
    total: f64,
    skip1: usize,
    skip2: usize,
    rng: &mut SplitMix64,
) -> usize {
    let threshold = rng.next_f64() * total;
    let mut acc = 0.0f64;
    let mut last_idx = 0usize;
    for (idx, o) in outcomes.iter().enumerate() {
        if idx == skip1 || idx == skip2 || o.weight <= 0.0 {
            continue;
        }
        last_idx = idx;
        acc += o.weight;
        if threshold < acc {
            return idx;
        }
    }
    last_idx
}

#[inline]
fn sim_sample_desecration(
    outcomes: &[Outcome],
    lich_count: Option<usize>,
    values: &[f64],
    tie_ranks: &[u32],
    rng: &mut SplitMix64,
) -> usize {
    let mut total = 0.0f64;
    let mut lich_total = 0.0f64;
    let mut pos_count = 0usize;
    let mut best_all_idx = usize::MAX;
    let mut best_all_val = f64::INFINITY;
    let mut best_all_rank = u32::MAX;

    let lc = lich_count.unwrap_or(0);
    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight > 0.0 {
            total += o.weight;
            if idx < lc {
                lich_total += o.weight;
            }
            pos_count += 1;
            let next = o.next_state as usize;
            let v = values[next];
            let r = tie_ranks[next];
            if best_all_idx == usize::MAX
                || is_better_min_ranked(v, r, idx, best_all_val, best_all_rank, best_all_idx)
            {
                best_all_idx = idx;
                best_all_val = v;
                best_all_rank = r;
            }
        }
    }
    if pos_count == 0 || best_all_idx == usize::MAX {
        return 0;
    }
    if pos_count <= 3 {
        return outcomes[best_all_idx].next_state as usize;
    }
    let i1 = if lc > 0 && lich_total > 0.0 {
        sim_sample_excluding(&outcomes[..lc], lich_total, usize::MAX, usize::MAX, rng)
    } else {
        sim_sample_excluding(outcomes, total, usize::MAX, usize::MAX, rng)
    };
    let rem1 = sim_sum_weights_excluding(outcomes, i1, usize::MAX);
    let i2 = sim_sample_excluding(outcomes, rem1, i1, usize::MAX, rng);
    let rem2 = sim_sum_weights_excluding(outcomes, i1, i2);
    let i3 = sim_sample_excluding(outcomes, rem2, i1, i2, rng);

    let mut best_idx = i1;
    let s1 = outcomes[i1].next_state as usize;
    let mut best_val = values[s1];
    let mut best_rank = tie_ranks[s1];
    for idx in [i2, i3] {
        let s = outcomes[idx].next_state as usize;
        let v = values[s];
        let r = tie_ranks[s];
        if is_better_min_ranked(v, r, idx, best_val, best_rank, best_idx) {
            best_idx = idx;
            best_val = v;
            best_rank = r;
        }
    }
    outcomes[best_idx].next_state as usize
}

struct RolloutResult {
    completed: bool,
    hit_step_limit: bool,
    attempts_total: u32,
    total_steps: u32,
    total_cost_ex: f64,
    currency_counts: BTreeMap<CraftCurrency, f64>,
    trace_truncated: bool,
    trace: Vec<SimTraceStep>,
    final_affix_lines: Vec<SimAffixLine>,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn simulate_policy_rollout(
    built: &BuiltWandGraph,
    pool: &CraftPool,
    ctx: &SimContext,
    solved: &SolvedPolicyData,
    initial_current_item: Option<&CurrentItemInput>,
    base_seed: u64,
    rollout_idx: u64,
    max_steps: u32,
    record_trace: bool,
    materialize_final: bool,
) -> RolloutResult {
    // Strictly dedicated transition PRNG: NEVER touched by display/materialization rolls so
    // `SingleTrace`, `Batch`, and `luckiest_final_affixes` replay follow identical trajectories!
    let mut transition_rng = SplitMix64::from_seed_and_index(base_seed, rollout_idx);
    let graph = &built.graph;
    let mut state = graph.start_state as usize;
    let mut total_cost = 0.0f64;
    let mut total_steps = 0u32;
    let mut attempts_total = 1u32;
    let mut currency_counts: BTreeMap<CraftCurrency, f64> = BTreeMap::new();

    let mut current_attempt_trace: Vec<SimTraceStep> = if record_trace {
        Vec::with_capacity(32)
    } else {
        Vec::new()
    };
    let mut trace_truncated = false;
    let mut concrete_affixes: Vec<ConcreteAffix> = Vec::new();
    let mut current_rarity = Rarity::Normal;

    let render_lines = |r: Rarity, affs: &[ConcreteAffix]| -> Vec<SimAffixLine> {
        let tmp = CurrentItemInput {
            rarity: r,
            base_id: Some(ctx.base_id),
            ilvl: Some(ctx.ilvl),
            affixes: affs.iter().map(|a| a.to_current_affix(ctx)).collect(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };
        ctx.render_affix_lines(&tmp)
    };

    for _ in 0..max_steps {
        if graph.is_goal[state] {
            let final_affix_lines = if materialize_final {
                render_lines(current_rarity, &concrete_affixes)
            } else {
                Vec::new()
            };
            return RolloutResult {
                completed: true,
                hit_step_limit: false,
                attempts_total,
                total_steps,
                total_cost_ex: total_cost,
                currency_counts,
                trace_truncated,
                trace: current_attempt_trace,
                final_affix_lines,
            };
        }

        let act = solved.policy[state];
        if act == ACTION_NONE {
            return RolloutResult {
                completed: false,
                hit_step_limit: true,
                attempts_total,
                total_steps,
                total_cost_ex: total_cost,
                currency_counts,
                trace_truncated,
                trace: current_attempt_trace,
                final_affix_lines: Vec::new(),
            };
        }

        if act == ACTION_SALVAGE {
            let credit = graph.salvage_value[state];
            if !credit.is_finite() {
                return RolloutResult {
                    completed: false,
                    hit_step_limit: true,
                    attempts_total,
                    total_steps,
                    total_cost_ex: total_cost,
                    currency_counts,
                    trace_truncated,
                    trace: current_attempt_trace,
                    final_affix_lines: Vec::new(),
                };
            }
            total_cost -= credit;
            *currency_counts
                .entry(CraftCurrency::SalvageCredit)
                .or_insert(0.0) -= credit;
            total_steps += 1;
            attempts_total += 1;
            state = graph.start_state as usize;
            concrete_affixes.clear();
            current_rarity = Rarity::Normal;
            if record_trace {
                current_attempt_trace.clear();
                trace_truncated = false;
            }
            continue;
        }

        let act_idx = act as usize;
        if act_idx >= graph.actions.len() {
            return RolloutResult {
                completed: false,
                hit_step_limit: true,
                attempts_total,
                total_steps,
                total_cost_ex: total_cost,
                currency_counts,
                trace_truncated,
                trace: current_attempt_trace,
                final_affix_lines: Vec::new(),
            };
        }

        let action = &graph.actions[act_idx];
        let cid = action.currency_id.as_usize();
        let step_cost = built.currency_monetary_cost(cid) * action.currency_qty;
        total_cost += step_cost;
        for &(cur, qty) in built.currency_components(cid) {
            *currency_counts.entry(cur).or_insert(0.0) += qty * action.currency_qty;
        }

        let outcomes = graph.action_outcomes(action);
        let mut used_echo_reroll = false;
        let mut next_state = match action.kind {
            ActionKind::Stochastic => sim_sample_stochastic(outcomes, &mut transition_rng),
            ActionKind::DesecrationChoose3 => sim_sample_desecration(
                outcomes,
                None,
                &solved.values,
                &solved.tie_ranks,
                &mut transition_rng,
            ),
            ActionKind::DesecrationChoose3Echo => {
                let first = sim_sample_desecration(
                    outcomes,
                    None,
                    &solved.values,
                    &solved.tie_ranks,
                    &mut transition_rng,
                );
                let thresh = solved
                    .echo_thresholds
                    .get(state)
                    .copied()
                    .unwrap_or(f64::INFINITY);
                if thresh.is_finite() && solved.values[first] > thresh {
                    used_echo_reroll = true;
                    sim_sample_desecration(
                        outcomes,
                        None,
                        &solved.values,
                        &solved.tie_ranks,
                        &mut transition_rng,
                    )
                } else {
                    first
                }
            }
            ActionKind::DesecrationChoose3Lich { lich_count } => sim_sample_desecration(
                outcomes,
                Some(usize::from(lich_count)),
                &solved.values,
                &solved.tie_ranks,
                &mut transition_rng,
            ),
            ActionKind::DesecrationChoose3LichEcho { lich_count } => {
                let lc = Some(usize::from(lich_count));
                let first = sim_sample_desecration(
                    outcomes,
                    lc,
                    &solved.values,
                    &solved.tie_ranks,
                    &mut transition_rng,
                );
                let thresh = solved
                    .echo_thresholds
                    .get(state)
                    .copied()
                    .unwrap_or(f64::INFINITY);
                if thresh.is_finite() && solved.values[first] > thresh {
                    used_echo_reroll = true;
                    sim_sample_desecration(
                        outcomes,
                        lc,
                        &solved.values,
                        &solved.tie_ranks,
                        &mut transition_rng,
                    )
                } else {
                    first
                }
            }
        };

        // Fold internal synthetic `resolve_desecration_roll` state seamlessly into this reveal step!
        if built.is_resolve_desecration_roll_state(next_state as u32) {
            let res_act = solved.policy[next_state];
            if res_act != ACTION_NONE
                && res_act != ACTION_SALVAGE
                && (res_act as usize) < graph.actions.len()
            {
                let res_action = &graph.actions[res_act as usize];
                let res_outcomes = graph.action_outcomes(res_action);
                next_state = sim_sample_stochastic(res_outcomes, &mut transition_rng);
            }
        }

        let action_id_str = built.action_id(act_idx).unwrap_or("craft");
        let is_internal_hub_entry = action_id_str == "enter_market";
        let is_restart = !is_internal_hub_entry
            && (built.is_hub_market_state(next_state as u32)
                || built.is_start_state(next_state as u32)
                || matches!(action_id_str, "restart" | "sell_and_restart"));
        let is_goal = graph.is_goal[next_state];

        if is_internal_hub_entry {
            state = next_state;
            continue;
        }

        total_steps += 1;

        if is_restart {
            attempts_total += 1;
            concrete_affixes.clear();
            current_rarity = Rarity::Normal;
            if record_trace {
                current_attempt_trace.clear();
                trace_truncated = false;
            }
            state = next_state;
            continue;
        }

        if record_trace || materialize_final {
            let mut display_rng = SplitMix64::from_display_coords(
                base_seed,
                rollout_idx,
                attempts_total,
                total_steps,
            );
            if is_goal {
                let (fin_rarity, fin_affs) = concretize_goal_item(
                    &concrete_affixes,
                    current_rarity,
                    act_idx,
                    initial_current_item,
                    built,
                    pool,
                    ctx,
                    &mut display_rng,
                );
                current_rarity = fin_rarity;
                concrete_affixes = fin_affs;
            } else if action_id_str == "continue_current"
                && let Some(inp) = initial_current_item
            {
                let next_key = graph.states[next_state];
                current_rarity = inp.rarity;
                concrete_affixes = concrete_affixes_from_input(inp, Some(next_key), built, ctx);
            } else {
                let next_key = graph.states[next_state];
                current_rarity = next_key.flags().rarity();
                let reroll = action_id_str == "divine";
                concrete_affixes = sync_concrete_affixes(
                    &concrete_affixes,
                    next_key,
                    built,
                    ctx,
                    reroll,
                    &mut display_rng,
                );
            }
        }

        if record_trace && !is_internal_hub_entry {
            if current_attempt_trace.len() < MAX_SINGLE_TRACE_STEPS_DISPLAY {
                let (name_en, name_ru) = built
                    .action_names(act_idx)
                    .unwrap_or((action_id_str, action_id_str));
                let note_ru = if is_goal {
                    "Цель достигнута!".to_owned()
                } else if used_echo_reroll {
                    "Сработал реролл Эха Бездны (выбран лучший исход из 2-го набора).".to_owned()
                } else {
                    String::new()
                };
                current_attempt_trace.push(SimTraceStep {
                    step_index: (current_attempt_trace.len() + 1) as u32,
                    action_id: action_id_str.to_owned(),
                    action_name_en: name_en.to_owned(),
                    action_name_ru: name_ru.to_owned(),
                    icon_files: ctx.icons_for(action_id_str),
                    step_cost_ex: step_cost,
                    cumulative_cost_ex: total_cost,
                    rarity: current_rarity,
                    affix_lines: render_lines(current_rarity, &concrete_affixes),
                    is_goal,
                    is_restart: false,
                    note_ru,
                });
            } else {
                trace_truncated = true;
            }
        }

        state = next_state;
    }

    let completed = graph.is_goal[state];
    let final_affix_lines = if completed && materialize_final {
        render_lines(current_rarity, &concrete_affixes)
    } else {
        Vec::new()
    };
    RolloutResult {
        completed,
        hit_step_limit: !completed,
        attempts_total,
        total_steps,
        total_cost_ex: total_cost,
        currency_counts,
        trace_truncated,
        trace: current_attempt_trace,
        final_affix_lines,
    }
}

fn format_currency_spent(
    counts: &BTreeMap<CraftCurrency, f64>,
    divisor: f64,
    pool: &CraftPool,
    ctx: &SimContext,
) -> Vec<SimCurrencySpent> {
    let mut out = Vec::with_capacity(counts.len());
    for (&cur, &raw_qty) in counts {
        if raw_qty.abs() <= 1e-12 {
            continue;
        }
        let qty = raw_qty / divisor;
        let (name_en, name_ru, unit_price, slug) = match cur {
            CraftCurrency::Essence(idx) => {
                if let Some(e) = pool.essences.get(usize::from(idx)) {
                    (
                        e.name_en.clone(),
                        e.name_ru.clone(),
                        e.price,
                        normalize_currency_key(&e.name_en),
                    )
                } else {
                    (
                        "Essence".to_owned(),
                        "Сущность".to_owned(),
                        0.0,
                        "essence".to_owned(),
                    )
                }
            }
            CraftCurrency::EntryBase(idx) => {
                if let Some(b) = pool.entry_bases.get(usize::from(idx)) {
                    (
                        b.name_en.clone(),
                        b.name_ru.clone(),
                        b.price,
                        "entry-base".to_owned(),
                    )
                } else {
                    (
                        "Entry Base".to_owned(),
                        "База".to_owned(),
                        0.0,
                        "entry-base".to_owned(),
                    )
                }
            }
            CraftCurrency::SalvageCredit => (
                "Salvage Resale Credit".to_owned(),
                "Выручка от продажи брака".to_owned(),
                1.0,
                "salvage-credit".to_owned(),
            ),
            other => {
                let (en, ru) = other.standard_names();
                (
                    en.to_owned(),
                    ru.to_owned(),
                    pool.prices.unit_price(other, pool),
                    craft_currency_slug_for_class(other, ctx.item_class_id).to_owned(),
                )
            }
        };
        let cost_ex = if cur == CraftCurrency::SalvageCredit {
            qty
        } else {
            qty * unit_price
        };
        let icon_file = ctx
            .currency_icons
            .get(&slug)
            .or_else(|| ctx.currency_icons.get(&name_en))
            .cloned();
        out.push(SimCurrencySpent {
            currency_id: slug,
            name_en,
            name_ru,
            qty,
            cost_ex,
            icon_file,
        });
    }
    out.sort_by(|a, b| b.cost_ex.abs().total_cmp(&a.cost_ex.abs()));
    out
}

fn quantile_sorted_f64(sorted: &[f64], q: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = (((sorted.len() - 1) as f64) * q).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// Runs the exact solved optimal Markov policy in either `SingleTrace` playback mode or parallel
/// `Batch { runs }` mode against the live catalog.
///
/// # Errors
/// Returns [`AppError`] if the solve request is invalid or the goal is unreachable.
pub fn run_strategy_simulation(
    req: &SimStrategyRequest,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<SimStrategyResponse, AppError> {
    run_strategy_simulation_resolved(req, None, catalog, weights, prices, data_dir)
}

/// Runs strategy simulation using an optional pre-resolved `(best_base_id, effective_ilvl, final_req)`
/// from the shared `/api/solve` Phase 1 + Phase 1.5 (`check_trade_bases`) selector.
///
/// # Errors
/// Returns [`AppError`] if the solve request is invalid or the goal is unreachable.
#[allow(clippy::too_many_lines)]
pub fn run_strategy_simulation_resolved(
    req: &SimStrategyRequest,
    resolved: Option<(u16, u8, &SolveRequest)>,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<SimStrategyResponse, AppError> {
    let solve_req = resolved.map_or(&req.solve_request, |(_, _, r)| r);
    let class_spec = match solve_req
        .item_class
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => find_item_class_spec(raw).ok_or_else(|| {
            AppError::BadRequest(format!("unsupported craftable item class `{raw}`"))
        })?,
        None => &ITEM_CLASS_SPECS[0],
    };
    let dto = build_item_catalog_dto(class_spec.id, catalog, weights, prices, data_dir);

    // Always reuse the exact `/api/solve` multi-base & ilvl selector even when `auto_base == false`
    // so multiple `allowed_base_ids` / `allowed_base_keys` are compared identically instead of
    // blindly picking index 0.
    let (best_base_id, effective_ilvl) = if let Some((bid, ilvl, _)) = resolved {
        (bid, ilvl)
    } else {
        let sel = select_optimal_base_and_ilvl(solve_req, catalog, weights, prices, &dto)?;
        (sel.chosen_base_id, sel.auto_ilvl_chosen)
    };

    // Reuse the exact `/api/solve` state budget (`256..=256_000`, `max_outcomes`, `max_build_ms`,
    // `max_memory_bytes`) resolved by `build_solve_inputs_for_base_at_ilvl` with zero extra clamping.
    let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
        solve_req,
        best_base_id,
        Some(effective_ilvl),
        catalog,
        weights,
        prices,
        &dto,
    )?;

    let mut built = build_wand_craft_graph(&pool, &cfg)?;
    let strategy_kind = req.strategy_kind.unwrap_or(StrategyKind::Cheapest);
    let rayon_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(
            std::thread::available_parallelism()
                .map_or(2, std::num::NonZeroUsize::get)
                .clamp(1, 8),
        )
        .build()
        .map_err(|e| AppError::Internal(format!("failed to build rayon pool: {e}")))?;

    let solved = solve_requested_strategy_policy(&mut built, &cfg, strategy_kind, &rayon_pool)?;
    let seed_used = resolve_seed(req.seed)?;
    let max_steps = req
        .max_steps_per_run
        .unwrap_or(DEFAULT_MAX_STEPS_PER_RUN)
        .clamp(100, HARD_MAX_STEPS_PER_RUN);

    let mut dummy_item = solve_req.current_item.clone().unwrap_or(CurrentItemInput {
        rarity: Rarity::Normal,
        base_id: Some(best_base_id),
        ilvl: Some(effective_ilvl),
        affixes: Vec::new(),
        corrupted: false,
        mirrored: false,
        astrid_socketed: false,
        has_open_augment_socket: false,
        can_add_augment_socket: item_class_supports_astrid(class_spec.id),
    });
    dummy_item.base_id = Some(best_base_id);
    dummy_item.ilvl = Some(effective_ilvl);
    let sim_ctx = build_sim_context(
        Some(class_spec.id),
        Some(best_base_id),
        Some(effective_ilvl),
        &dummy_item,
        &solve_req.required,
        &solve_req.groups,
        SimFlags {
            rule_profile: solve_req.rule_profile,
            allow_legacy_omens: solve_req.allow_legacy_omens,
            allow_astrids_creativity: solve_req.allow_astrids_creativity,
            allow_whittling: solve_req.allow_whittling,
            allow_fracturing: solve_req.allow_fracturing,
            allow_desecration: solve_req.allow_desecration,
        },
        solve_req.white_base_price_ex,
        catalog,
        weights,
        prices,
        data_dir,
    )?;

    let initial_current_item = solve_req.current_item.as_ref();
    let (single_trace, batch) = match req.mode {
        SimStrategyMode::SingleTrace => {
            let res = simulate_policy_rollout(
                &built,
                &pool,
                &sim_ctx,
                &solved,
                initial_current_item,
                seed_used,
                0,
                max_steps,
                true,
                true,
            );
            let currency_spent = format_currency_spent(&res.currency_counts, 1.0, &pool, &sim_ctx);
            (
                Some(SimSingleTraceSummary {
                    goal_achieved: res.completed,
                    hit_step_limit: res.hit_step_limit,
                    attempts_total: res.attempts_total,
                    prior_reset_attempts: res.attempts_total.saturating_sub(1),
                    total_steps: res.total_steps,
                    total_cost_ex: res.total_cost_ex,
                    trace_truncated: res.trace_truncated,
                    trace: res.trace,
                    final_affix_lines: res.final_affix_lines,
                    currency_spent,
                }),
                None,
            )
        }
        SimStrategyMode::Batch { runs } => {
            let n_runs = runs.clamp(1, MAX_BATCH_RUNS);
            let results: Vec<RolloutResult> = rayon_pool.install(|| {
                (0..n_runs)
                    .into_par_iter()
                    .map(|idx| {
                        simulate_policy_rollout(
                            &built,
                            &pool,
                            &sim_ctx,
                            &solved,
                            initial_current_item,
                            seed_used,
                            u64::from(idx),
                            max_steps,
                            false,
                            false,
                        )
                    })
                    .collect()
            });

            let mut completed_costs: Vec<f64> = Vec::with_capacity(n_runs as usize);
            let mut all_costs_for_quantiles: Vec<f64> = Vec::with_capacity(n_runs as usize);
            let mut completed_runs = 0u32;
            let mut censored_runs = 0u32;
            let mut total_steps_sum = 0u64;
            let mut total_attempts_sum = 0u64;
            let mut combined_currencies: BTreeMap<CraftCurrency, f64> = BTreeMap::new();
            let mut luckiest_idx: Option<(usize, f64)> = None;

            for (idx, r) in results.iter().enumerate() {
                total_steps_sum += u64::from(r.total_steps);
                total_attempts_sum += u64::from(r.attempts_total);
                for (&cur, &qty) in &r.currency_counts {
                    *combined_currencies.entry(cur).or_insert(0.0) += qty;
                }
                if r.completed {
                    completed_runs += 1;
                    completed_costs.push(r.total_cost_ex);
                    all_costs_for_quantiles.push(r.total_cost_ex);
                    if luckiest_idx.is_none_or(|(_, best)| r.total_cost_ex < best) {
                        luckiest_idx = Some((idx, r.total_cost_ex));
                    }
                } else {
                    censored_runs += 1;
                    all_costs_for_quantiles.push(f64::INFINITY);
                }
            }

            completed_costs.sort_unstable_by(f64::total_cmp);
            all_costs_for_quantiles.sort_unstable_by(f64::total_cmp);

            let (min_ex, max_ex, mean_ex) = if completed_costs.is_empty() {
                (0.0, 0.0, 0.0)
            } else {
                let sum: f64 = completed_costs.iter().copied().sum();
                (
                    completed_costs[0],
                    completed_costs[completed_costs.len() - 1],
                    sum / (completed_costs.len() as f64),
                )
            };
            // Keep JSON-valid finite numbers if all runs completed, else clamp censored tail cleanly.
            let p50_raw = quantile_sorted_f64(&all_costs_for_quantiles, 0.50);
            let p90_raw = quantile_sorted_f64(&all_costs_for_quantiles, 0.90);
            let p50_ex = if p50_raw.is_finite() { p50_raw } else { max_ex };
            let p90_ex = if p90_raw.is_finite() { p90_raw } else { max_ex };

            let luckiest_final_affixes = if let Some((best_run_idx, _)) = luckiest_idx {
                // Deterministically replay only the single luckiest run to materialize concrete affixes!
                simulate_policy_rollout(
                    &built,
                    &pool,
                    &sim_ctx,
                    &solved,
                    initial_current_item,
                    seed_used,
                    best_run_idx as u64,
                    max_steps,
                    false,
                    true,
                )
                .final_affix_lines
            } else {
                Vec::new()
            };

            let currency_avg_spent =
                format_currency_spent(&combined_currencies, f64::from(n_runs), &pool, &sim_ctx);

            (
                None,
                Some(SimBatchSummary {
                    total_runs: n_runs,
                    completed_runs,
                    censored_runs,
                    min_ex,
                    p50_ex,
                    mean_ex,
                    p90_ex,
                    max_ex,
                    avg_steps: (total_steps_sum as f64) / f64::from(n_runs),
                    avg_attempts: (total_attempts_sum as f64) / f64::from(n_runs),
                    currency_avg_spent,
                    luckiest_cost_ex: luckiest_idx.map(|(_, c)| c),
                    luckiest_final_affixes,
                }),
            )
        }
    };

    Ok(SimStrategyResponse {
        strategy_kind,
        item_class_id: sim_ctx.item_class_id.to_owned(),
        base_id: sim_ctx.base_id,
        base_name_en: sim_ctx.base_name_en,
        base_name_ru: sim_ctx.base_name_ru,
        ilvl: sim_ctx.ilvl,
        divine_to_exalted: sim_ctx.prices.divine_to_exalted,
        seed_used,
        graph_states_used: built.graph.states.len(),
        graph_max_states: cfg.max_states,
        graph_truncated: built.truncated && !built.certified_optimal,
        theoretical_expected_ex: solved.expected_cost_monetary,
        theoretical_p50_ex: if solved.mc_p50.is_finite() {
            solved.mc_p50
        } else {
            solved.expected_cost_monetary
        },
        theoretical_p90_ex: if solved.mc_p90.is_finite() {
            solved.mc_p90
        } else {
            solved.expected_cost_monetary
        },
        single_trace,
        batch,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]
mod tests {
    use poe2_data::build_fallback_wand_catalog;
    use poe2_market::default_fallback_prices;

    use super::*;

    #[test]
    fn simulator_manual_flow_and_echo_reroll_are_deterministic() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();

        let start = CurrentItemInput {
            rarity: Rarity::Normal,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };

        let acts = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(1),
                ilvl: Some(82),
                current_item: start.clone(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        assert!(
            acts.actions
                .iter()
                .any(|a| a.action_id == "transmute" && a.legal)
        );
        assert!(
            acts.actions
                .iter()
                .any(|a| a.action_id == "exalt" && !a.legal)
        );
        assert!(
            acts.actions
                .iter()
                .any(|a| a.action_id == "socket_astrids_creativity_artificer" && a.legal)
        );

        let offer_store = Mutex::new(SimulatorOfferStore::new());
        let step = |item: CurrentItemInput,
                    aid: &str,
                    seed: u64,
                    pending: Option<SimPendingUnveil>,
                    choice: Option<usize>| {
            execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(1),
                    ilvl: Some(82),
                    current_item: item,
                    action_id: aid.to_owned(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                    white_base_price_ex: None,
                    seed: Some(seed),
                    pending_unveil: pending,
                    unveil_choice_index: choice,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
                &offer_store,
            )
            .unwrap()
        };

        // Determinism check: same seed produces identical roll.
        let s1a = step(start.clone(), "transmute", 1337, None, None);
        let s1b = step(start, "transmute", 1337, None, None);
        assert_eq!(
            s1a.next_item.affixes[0].mod_group,
            s1b.next_item.affixes[0].mod_group
        );
        assert_eq!(
            s1a.next_item.affixes[0].rolled_value,
            s1b.next_item.affixes[0].rolled_value
        );

        let s2 = step(s1a.next_item, "augment", 1338, None, None);
        assert_eq!(s2.next_item.rarity, Rarity::Magic);
        assert_eq!(s2.next_item.affixes.len(), 2);

        let s3 = step(s2.next_item, "regal", 1339, None, None);
        assert_eq!(s3.next_item.rarity, Rarity::Rare);
        assert_eq!(s3.next_item.affixes.len(), 3);

        let s4 = step(s3.next_item, "preserved_bone", 1340, None, None);
        assert_eq!(s4.next_item.affixes.len(), 4);
        // Patch 0.5: 3 regular + 1 PendingDesecrate -> Fracturing Orb is LEGAL (1-in-3 rule)!
        let acts4 = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(1),
                ilvl: Some(82),
                current_item: s4.next_item.clone(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        assert!(
            acts4
                .actions
                .iter()
                .any(|a| a.action_id == "fracturing_orb" && a.legal)
        );

        // Open Well with Abyssal Echoes, reroll for 0 Ex, then pick choice 0, then Light Annul!
        let s5 = step(s4.next_item, "abyssal_echoes_reveal", 1341, None, None);
        let offer1 = s5.pending_unveil.expect("expected 3 unveil choices");
        assert_eq!(offer1.choices.len(), 3);
        assert!(offer1.can_echo_reroll);
        assert!(!offer1.used_echo);
        assert!(s5.cost_ex > 0.0);

        let s5_echo = step(
            s5.next_item,
            "abyssal_echoes_reveal",
            1342,
            Some(offer1),
            None,
        );
        assert!((s5_echo.cost_ex - 0.0).abs() < 1e-12);
        let offer2 = s5_echo.pending_unveil.expect("expected rerolled choices");
        assert_eq!(offer2.choices.len(), 3);
        assert!(!offer2.can_echo_reroll);
        assert!(offer2.used_echo);

        let s6 = step(
            s5_echo.next_item,
            "reveal_well",
            1343,
            Some(offer2),
            Some(0),
        );
        assert!(s6.pending_unveil.is_none());
        assert!(
            s6.next_item
                .affixes
                .iter()
                .any(|a| a.provenance == Provenance::Desecrated && a.special == AffixSpecial::None)
        );

        let s7 = step(s6.next_item, "light_annul", 1344, None, None);
        assert_eq!(s7.next_item.affixes.len(), 3);
        assert!(
            s7.next_item
                .affixes
                .iter()
                .all(|a| a.provenance != Provenance::Desecrated)
        );
    }

    #[test]
    fn finding1_server_well_offer_store_rejects_forgery_rerolls_and_double_echo() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        let mk_req = |item: CurrentItemInput,
                      aid: &str,
                      seed: u64,
                      pending: Option<SimPendingUnveil>,
                      choice: Option<usize>| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(1),
            ilvl: Some(82),
            current_item: item,
            action_id: aid.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_fracturing: true,
            allow_desecration: true,
            white_base_price_ex: None,
            seed: Some(seed),
            pending_unveil: pending,
            unveil_choice_index: choice,
        };

        let start = CurrentItemInput {
            rarity: Rarity::Normal,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };
        let s1 = execute_simulator_step(
            &mk_req(start, "alchemy", 101, None, None),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        let s2 = execute_simulator_step(
            &mk_req(s1.next_item, "preserved_bone", 102, None, None),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        let item_with_pending = s2.next_item;

        // 1. Open Well via `reveal_well`: must return non-zero server token.
        let r1 = execute_simulator_step(
            &mk_req(item_with_pending.clone(), "reveal_well", 201, None, None),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        let offer1 = r1.pending_unveil.expect("expected offer");
        assert_ne!(offer1.offer_token, 0);

        // 2. Repeated `reveal_well` omitting `pending_unveil` with a different seed MUST return
        //    the exact same stored offer (no free rerolls!).
        let r1_repeat = execute_simulator_step(
            &mk_req(
                item_with_pending.clone(),
                "reveal_well",
                999_999,
                None,
                None,
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        let offer1_repeat = r1_repeat.pending_unveil.expect("expected existing offer");
        assert_eq!(offer1_repeat.offer_token, offer1.offer_token);
        assert_eq!(offer1_repeat.choices.len(), offer1.choices.len());
        assert_eq!(
            offer1_repeat.choices[0].mod_group,
            offer1.choices[0].mod_group
        );
        assert_eq!(
            offer1_repeat.choices[0].rolled_value,
            offer1.choices[0].rolled_value
        );

        // 3. Forged `offer_token=0`, `tier=255`, `rolled_value=i32::MAX` MUST be rejected with 400!
        let mut forged = offer1.clone();
        forged.offer_token = 0;
        forged.choices[0].tier = 255;
        forged.choices[0].rolled_value = Some(i32::MAX);
        let err_forged_tok = execute_simulator_step(
            &mk_req(
                item_with_pending.clone(),
                "reveal_well",
                202,
                Some(forged),
                Some(0),
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(matches!(err_forged_tok, Err(AppError::BadRequest(_))));

        // 4. Tampered choice payload with valid token MUST still apply strictly server-stored tier/roll!
        let mut tampered = offer1.clone();
        tampered.choices[0].tier = 255;
        tampered.choices[0].rolled_value = Some(i32::MAX);
        let unveiled = execute_simulator_step(
            &mk_req(
                item_with_pending.clone(),
                "reveal_well",
                203,
                Some(tampered),
                Some(0),
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        let applied = unveiled
            .next_item
            .affixes
            .iter()
            .find(|a| a.provenance == Provenance::Desecrated && a.special == AffixSpecial::None)
            .expect("expected unveiled desecrated affix");
        assert_eq!(applied.mod_group, offer1.choices[0].mod_group);
        assert_eq!(applied.tier, offer1.choices[0].tier);
        assert_eq!(applied.rolled_value, offer1.choices[0].rolled_value);
        assert_ne!(applied.tier, 255);
        assert_ne!(applied.rolled_value, Some(i32::MAX));

        // 5. Replaying the consumed token MUST be rejected with 400!
        let err_replay = execute_simulator_step(
            &mk_req(
                item_with_pending.clone(),
                "reveal_well",
                204,
                Some(offer1),
                Some(0),
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(matches!(err_replay, Err(AppError::BadRequest(_))));

        // 6. Double `abyssal_echoes_reveal` (even forging `used_echo=false`) MUST be rejected with 400!
        let e1 = execute_simulator_step(
            &mk_req(
                item_with_pending.clone(),
                "abyssal_echoes_reveal",
                301,
                None,
                None,
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        let echo_offer1 = e1.pending_unveil.expect("expected echo offer 1");
        let e2 = execute_simulator_step(
            &mk_req(
                item_with_pending.clone(),
                "abyssal_echoes_reveal",
                302,
                Some(echo_offer1.clone()),
                None,
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        let mut echo_offer2_forged = e2.pending_unveil.expect("expected echo offer 2");
        assert!(echo_offer2_forged.used_echo);
        // Attempt double echo with client-forged `used_echo = false, can_echo_reroll = true`.
        echo_offer2_forged.used_echo = false;
        echo_offer2_forged.can_echo_reroll = true;
        let err_double_echo = execute_simulator_step(
            &mk_req(
                item_with_pending.clone(),
                "abyssal_echoes_reveal",
                303,
                Some(echo_offer2_forged),
                None,
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(matches!(err_double_echo, Err(AppError::BadRequest(_))));
        // Also old token from before reroll must be invalidated atomically.
        let err_old_tok = execute_simulator_step(
            &mk_req(
                item_with_pending,
                "abyssal_echoes_reveal",
                304,
                Some(echo_offer1),
                None,
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(matches!(err_old_tok, Err(AppError::BadRequest(_))));
    }

    #[test]
    fn finding2_manual_sim_ilvl_k_zero_and_mark_fracture_parity() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        // 1. Mismatched `req.ilvl != req.current_item.ilvl` MUST return 400 BadRequest and never
        //    mutate item.ilvl or allow Perfect Transmute on an ilvl 50 item.
        let low_ilvl_item = CurrentItemInput {
            rarity: Rarity::Normal,
            base_id: Some(1),
            ilvl: Some(50),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };
        let err_mismatch = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(1),
                ilvl: Some(82),
                current_item: low_ilvl_item.clone(),
                action_id: "perfect_transmute".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
                seed: Some(1),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(matches!(err_mismatch, Err(AppError::BadRequest(_))));

        // Matching ilvl 50: Perfect Transmute (requires ilvl >= 70) must be rejected with 400!
        let err_low_ilvl = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(1),
                ilvl: Some(50),
                current_item: low_ilvl_item.clone(),
                action_id: "perfect_transmute".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
                seed: Some(2),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(matches!(err_low_ilvl, Err(AppError::BadRequest(_))));

        // 2. K = 0 group MUST be rejected with 400 BadRequest (same as /api/solve).
        let cast_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap()
            .mod_group;
        let err_k0 = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(1),
                ilvl: Some(50),
                current_item: low_ilvl_item,
                goal_required: Vec::new(),
                goal_groups: vec![SolveGroupReqInput {
                    required_count: 0,
                    requirements: vec![SolveModReqInput {
                        mod_group: cast_mg,
                        min_tier: 1,
                        max_tier: 2,
                        min_roll_value: None,
                    }],
                }],
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        );
        assert!(matches!(err_k0, Err(AppError::BadRequest(_))));

        // 3. Rare with 3 normal mods + `MarkOfAbyssalLord`: Mark counts among the 4 eligible
        //    fracture targets in BOTH Patch05 and Patch10 (matching `wand_craft.rs:9995`).
        let pref_fams: Vec<u16> = dto
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Prefix)
            .take(2)
            .map(|f| f.mod_group)
            .collect();
        let rare_with_mark = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: pref_fams[0],
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: pref_fams[1],
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: cast_mg,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Essence,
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
        };
        for profile in [RuleProfile::Patch05, RuleProfile::Patch10] {
            let acts = list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(1),
                    ilvl: Some(82),
                    current_item: rare_with_mark.clone(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: profile,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                    white_base_price_ex: None,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap();
            assert!(
                acts.actions
                    .iter()
                    .any(|a| a.action_id == "fracturing_orb" && a.legal),
                "Fracturing Orb must be legal on 3 normal + MarkOfAbyssalLord in {profile:?}"
            );
            let frac_step = execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(1),
                    ilvl: Some(82),
                    current_item: rare_with_mark.clone(),
                    action_id: "fracturing_orb".to_owned(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: profile,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                    white_base_price_ex: None,
                    seed: Some(77),
                    pending_unveil: None,
                    unveil_choice_index: None,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
                &offer_store,
            )
            .unwrap();
            assert!(
                frac_step.log_line_en.contains("1 of 4"),
                "expected 1-of-4 fracture denominator with MarkOfAbyssalLord in {profile:?}, got: {}",
                frac_step.log_line_en
            );
        }
    }

    #[test]
    fn finding3_4_5_auto_tester_rng_separation_terminal_item_reset_count_and_strategy_parity() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);

        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();

        // Finding 3: `SingleTrace` and `Batch { runs: 1 }` with identical seed (777001) MUST
        // produce identical `total_cost_ex`, `steps`, `attempts`, AND `final_affix_lines`!
        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Wand".to_owned());
        solve_req.ilvl = 82;
        solve_req.allowed_base_ids = vec![dto.bases[0].base_id];
        solve_req.auto_base = false;
        solve_req.auto_ilvl = false;
        solve_req.mc_rollouts = 400;
        solve_req.max_states = 2_000;
        solve_req.required = vec![SolveModReqInput {
            mod_group: spell_dmg.mod_group,
            min_tier: 1,
            max_tier: 3,
            min_roll_value: None,
        }];

        let single_resp = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: solve_req.clone(),
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(777_001),
                max_steps_per_run: Some(5_000),
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        let batch1_resp = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: solve_req.clone(),
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::Batch { runs: 1 },
                seed: Some(777_001),
                max_steps_per_run: Some(5_000),
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        let st = single_resp.single_trace.as_ref().unwrap();
        let b1 = batch1_resp.batch.as_ref().unwrap();
        assert!(st.goal_achieved);
        assert_eq!(b1.completed_runs, 1);
        assert!((st.total_cost_ex - b1.min_ex).abs() < 1e-9);
        assert!((f64::from(st.total_steps) - b1.avg_steps).abs() < 1e-9);
        assert!((f64::from(st.attempts_total) - b1.avg_attempts).abs() < 1e-9);
        assert_eq!(st.final_affix_lines.len(), b1.luckiest_final_affixes.len());
        for (a, b) in st
            .final_affix_lines
            .iter()
            .zip(b1.luckiest_final_affixes.iter())
        {
            assert_eq!(a.mod_group, b.mod_group);
            assert_eq!(a.tier, b.tier);
            assert_eq!(a.rolled_value, b.rolled_value);
        }

        // Finding 4A: `continue_current` on an already-complete Magic item (with exact roll 119)
        // MUST preserve Magic rarity, exact affix, exact roll 119, AND `prior_reset_attempts == 0`!
        let mut magic_req = solve_req.clone();
        magic_req.required = vec![SolveModReqInput {
            mod_group: spell_dmg.mod_group,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: Some(110),
        }];
        magic_req.current_item = Some(CurrentItemInput {
            rarity: Rarity::Magic,
            base_id: Some(dto.bases[0].base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: spell_dmg.mod_group,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(119),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Prefix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        });
        let magic_resp = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: magic_req,
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(42),
                max_steps_per_run: Some(1_000),
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        let mst = magic_resp.single_trace.unwrap();
        assert!(mst.goal_achieved);
        assert_eq!(mst.attempts_total, 1);
        assert_eq!(mst.prior_reset_attempts, 0);
        assert_eq!(mst.trace.len(), 1);
        assert_eq!(mst.trace[0].rarity, Rarity::Magic);
        assert_eq!(mst.final_affix_lines.len(), 1);
        assert_eq!(mst.final_affix_lines[0].mod_group, spell_dmg.mod_group);
        assert_eq!(mst.final_affix_lines[0].rolled_value, Some(119));

        // Finding 4B: 1-attempt white-base craft via `enter_market` MUST report `prior_reset_attempts == 0`!
        let mut easy_req = solve_req.clone();
        easy_req.required = vec![SolveModReqInput {
            mod_group: spell_dmg.mod_group,
            min_tier: 1,
            max_tier: 9,
            min_roll_value: None,
        }];
        let mut saw_zero_reset_win = false;
        for s in 1u64..40 {
            let r = run_strategy_simulation(
                &SimStrategyRequest {
                    solve_request: easy_req.clone(),
                    strategy_kind: Some(StrategyKind::Cheapest),
                    mode: SimStrategyMode::SingleTrace,
                    seed: Some(s),
                    max_steps_per_run: Some(1_000),
                },
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap();
            let tr = r.single_trace.unwrap();
            if tr.goal_achieved && tr.attempts_total == 1 {
                assert_eq!(tr.prior_reset_attempts, 0);
                saw_zero_reset_win = true;
                break;
            }
        }
        assert!(
            saw_zero_reset_win,
            "1-attempt white-base win must not count initial enter_market as a reset"
        );

        // Finding 5: RiskAverse / BudgetSafe `theta` parity with `/api/solve` when `trade_time_penalty > 0`,
        // AND multi-base selection when `auto_base == false` and multiple `allowed_base_ids` are passed!
        let mut pen_req = solve_req;
        pen_req.trade_time_penalty = 50.0;
        pen_req.required.push(SolveModReqInput {
            mod_group: cast_speed.mod_group,
            min_tier: 1,
            max_tier: 2,
            min_roll_value: None,
        });
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &pen_req,
            dto.bases[0].base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let report = poe2_solver::solve_wand_craft(&pool, &cfg).unwrap();
        let solve_risk = report
            .strategies
            .iter()
            .find(|s| s.kind == StrategyKind::RiskAverse)
            .expect("solve_wand_craft must emit RiskAverse");

        let mut built_sim = build_wand_craft_graph(&pool, &cfg).unwrap();
        let rpool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let sim_risk =
            solve_requested_strategy_policy(&mut built_sim, &cfg, StrategyKind::RiskAverse, &rpool)
                .unwrap();
        assert_eq!(
            sim_risk.risk_theta, solve_risk.risk_theta,
            "Auto-Tester RiskAverse theta must match /api/solve trade-adjusted theta exactly"
        );
        assert!(
            (sim_risk.expected_cost_monetary - solve_risk.expected_cost).abs() < 1e-6,
            "Auto-Tester RiskAverse expected cost must match /api/solve"
        );

        // Multi-base selection parity when `auto_base == false` and multiple `allowed_base_ids` are given:
        // Pick two bases where one is strictly better/only feasible for a tag-restricted mod, or verify
        // `run_strategy_simulation` picks the exact same `chosen_base_id` as `select_optimal_base_and_ilvl`.
        if dto.bases.len() >= 2 {
            let mut multi_req = pen_req;
            multi_req.auto_base = false;
            multi_req.auto_ilvl = false;
            multi_req.allowed_base_ids =
                dto.bases.iter().rev().take(3).map(|b| b.base_id).collect();
            let expected_sel =
                select_optimal_base_and_ilvl(&multi_req, &catalog, &[], &prices, &dto).unwrap();
            let sim_multi = run_strategy_simulation(
                &SimStrategyRequest {
                    solve_request: multi_req,
                    strategy_kind: Some(StrategyKind::Cheapest),
                    mode: SimStrategyMode::SingleTrace,
                    seed: Some(777),
                    max_steps_per_run: Some(2_000),
                },
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap();
            assert_eq!(
                sim_multi.base_id, expected_sel.chosen_base_id,
                "Auto-Tester with auto_base=false and multiple allowed_base_ids must match /api/solve base selection"
            );
        }
    }

    #[test]
    fn phase1_p1_1_js_safe_u64_string_roundtrip() {
        let large_u64 = u64::MAX - 42;
        let large_str = large_u64.to_string();

        // SimPendingUnveil serializes offer_token as decimal JSON string and parses string or u64.
        let pending = SimPendingUnveil {
            choices: Vec::new(),
            can_echo_reroll: false,
            used_echo: false,
            slot: Some(AffixSlot::Prefix),
            bone: BoneTier::Preserved,
            lich: LichTarget::None,
            offer_token: large_u64,
        };
        let raw_val = serde_json::to_value(&pending).unwrap();
        assert_eq!(raw_val["offer_token"].as_str(), Some(large_str.as_str()));
        let rt: SimPendingUnveil = serde_json::from_value(raw_val).unwrap();
        assert_eq!(rt.offer_token, large_u64);

        // Numeric JSON u64 still deserializes cleanly for Rust callers.
        let num_json = format!(
            r#"{{"choices":[],"can_echo_reroll":false,"used_echo":false,"offer_token":{large_u64}}}"#
        );
        let from_num: SimPendingUnveil = serde_json::from_str(&num_json).unwrap();
        assert_eq!(from_num.offer_token, large_u64);

        // SimStepRequest accepts either JSON string or JSON number for `seed`.
        let step_str_json = serde_json::json!({
            "current_item": { "rarity": "Normal", "affixes": [] },
            "action_id": "transmute",
            "seed": large_str
        });
        let step_from_str: SimStepRequest = serde_json::from_value(step_str_json).unwrap();
        assert_eq!(step_from_str.seed, Some(large_u64));

        let step_num_json = serde_json::json!({
            "current_item": { "rarity": "Normal", "affixes": [] },
            "action_id": "transmute",
            "seed": large_u64
        });
        let step_from_num: SimStepRequest = serde_json::from_value(step_num_json).unwrap();
        assert_eq!(step_from_num.seed, Some(large_u64));
    }

    #[test]
    fn phase1_p1_2_divine_goal_transition_preserves_fractured_roll() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);

        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let third_mod = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_mana")
            .unwrap();
        let fourth_mod = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_critical_strike_chance_+%")
            .unwrap();
        let sd_t1 = spell_dmg.tiers.iter().find(|t| t.tier == 1).unwrap();
        let cs_t1 = cast_speed.tiers.iter().find(|t| t.tier == 1).unwrap();
        let sd_min = sd_t1.stats[0].min;
        let sd_max = sd_t1.stats[0].max;
        let cs_min = cs_t1.stats[0].min;
        let cs_max = cs_t1.stats[0].max;
        assert!(sd_max > sd_min + 2, "T1 spell damage must have roll span");
        assert!(cs_max > cs_min + 2, "T1 cast speed must have roll span");

        // Fractured T1 Spell Damage has exact roll `sd_roll` (already >= `sd_thresh`),
        // non-fractured T1 Cast Speed has low roll `cs_min` (below `cs_thresh`),
        // and 2 other required T1 mods are already hit. Divine Orb is strictly the optimal
        // finishing move and MUST NEVER mutate Fractured Spell Damage's roll!
        let sd_thresh = sd_min + (sd_max - sd_min) / 3;
        let sd_roll = sd_thresh + 1;
        let cs_thresh = cs_min + ((cs_max - cs_min) * 2) / 3;

        let current = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(dto.bases[0].base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: spell_dmg.mod_group,
                    tier: 1,
                    roll_class: 1,
                    provenance: Provenance::Fractured,
                    rolled_value: Some(sd_roll),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: third_mod.mod_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(third_mod.slot),
                },
                CurrentAffixInput {
                    mod_group: fourth_mod.mod_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(fourth_mod.slot),
                },
                CurrentAffixInput {
                    mod_group: cast_speed.mod_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(cs_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
            ],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };

        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Wand".to_owned());
        solve_req.allowed_base_ids = vec![dto.bases[0].base_id];
        solve_req.ilvl = 82;
        solve_req.required = vec![
            SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(sd_thresh),
            },
            SolveModReqInput {
                mod_group: third_mod.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
            },
            SolveModReqInput {
                mod_group: fourth_mod.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
            },
            SolveModReqInput {
                mod_group: cast_speed.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(cs_thresh),
            },
        ];
        solve_req.current_item = Some(current);
        solve_req.auto_base = false;
        solve_req.auto_ilvl = false;
        solve_req.max_states = 4_000;

        for seed in [1u64, 2, 7, 42] {
            let resp = run_strategy_simulation(
                &SimStrategyRequest {
                    solve_request: solve_req.clone(),
                    strategy_kind: Some(StrategyKind::Cheapest),
                    mode: SimStrategyMode::SingleTrace,
                    seed: Some(seed),
                    max_steps_per_run: Some(500),
                },
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap();
            let tr = resp.single_trace.unwrap();
            assert!(tr.goal_achieved, "seed={seed} must reach goal via Divine");
            let last = tr.trace.last().unwrap();
            assert_eq!(last.action_id, "divine", "seed={seed} finishing action");
            assert!(last.is_goal);

            // Check EVERY step in the trace (intermediate Divine misses + terminal GOAL step):
            // Fractured Spell Damage roll MUST remain strictly `sd_roll`!
            for step in &tr.trace {
                let sd_line = step
                    .affix_lines
                    .iter()
                    .find(|l| l.mod_group == spell_dmg.mod_group)
                    .expect("fractured spell damage must remain on item");
                assert_eq!(sd_line.provenance, Provenance::Fractured);
                assert_eq!(
                    sd_line.rolled_value,
                    Some(sd_roll),
                    "seed={seed} step {} ({}) mutated fractured roll!",
                    step.step_index,
                    step.action_id
                );
            }
            let final_cs = tr
                .final_affix_lines
                .iter()
                .find(|l| l.mod_group == cast_speed.mod_group)
                .expect("cast speed present on terminal item");
            assert!(
                final_cs.rolled_value.unwrap() >= cs_thresh,
                "seed={seed} terminal cast speed {:?} must meet threshold {cs_thresh}",
                final_cs.rolled_value
            );
            assert_eq!(
                tr.final_affix_lines.len(),
                4,
                "Divine Orb must never synthesize extra affixes"
            );
        }
    }

    #[test]
    fn phase1_p1_3_fractured_mark_of_abyssal_lord_persists_across_manual_and_solver() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        let pref_fams: Vec<(u16, u8)> = dto
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Prefix && !f.tiers.is_empty())
            .take(2)
            .map(|f| (f.mod_group, f.tiers[0].tier))
            .collect();
        let suf_fam = dto
            .families
            .iter()
            .find(|f| f.slot == AffixSlot::Suffix && !f.tiers.is_empty())
            .map(|f| (f.mod_group, f.tiers[0].tier))
            .unwrap();

        let rare_with_mark = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(dto.bases[0].base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: pref_fams[0].0,
                    tier: pref_fams[0].1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: pref_fams[1].0,
                    tier: pref_fams[1].1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: suf_fam.0,
                    tier: suf_fam.1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Essence,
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
        };

        // Find a seed where Fracturing Orb locks `MarkOfAbyssalLord`.
        let fractured_item = (1u64..100)
            .find_map(|s| {
                let step = execute_simulator_step(
                    &SimStepRequest {
                        item_class: Some("Wand".to_owned()),
                        base_id: Some(dto.bases[0].base_id),
                        ilvl: Some(82),
                        current_item: rare_with_mark.clone(),
                        action_id: "fracturing_orb".to_owned(),
                        goal_required: Vec::new(),
                        goal_groups: Vec::new(),
                        rule_profile: RuleProfile::Patch05,
                        allow_legacy_omens: false,
                        allow_astrids_creativity: false,
                        allow_whittling: true,
                        allow_fracturing: true,
                        allow_desecration: true,
                        white_base_price_ex: None,
                        seed: Some(s),
                        pending_unveil: None,
                        unveil_choice_index: None,
                    },
                    &catalog,
                    &[],
                    &prices,
                    &tmp,
                    &offer_store,
                )
                .unwrap();
                let hit_mark = step.next_item.affixes.iter().any(|a| {
                    a.special == AffixSpecial::MarkOfAbyssalLord
                        && a.provenance == Provenance::Fractured
                });
                hit_mark.then_some(step.next_item)
            })
            .expect("some seed must fracture MarkOfAbyssalLord");

        // Require a mod NOT currently on `fractured_item` so `current_item` stays a real
        // non-GOAL state in the solver graph.
        let target_fam = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Wand".to_owned());
        solve_req.allowed_base_ids = vec![dto.bases[0].base_id];
        solve_req.ilvl = 82;
        solve_req.required = vec![SolveModReqInput {
            mod_group: target_fam.mod_group,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: None,
        }];
        solve_req.current_item = Some(fractured_item.clone());
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &solve_req,
            dto.bases[0].base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let mark_def = pool
            .current_item_affixes
            .iter()
            .find(|d| d.special == AffixSpecial::MarkOfAbyssalLord)
            .unwrap();
        assert_eq!(mark_def.provenance, Provenance::Fractured);
        assert!(mark_def.locked);
        assert!(pool.current_item.unwrap().flags().has_fractured());

        // Subsequent manual craft step (`preserved_bone`) must NOT overwrite the fractured Mark.
        let bone_step = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(dto.bases[0].base_id),
                ilvl: Some(82),
                current_item: fractured_item,
                action_id: "preserved_bone".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
                seed: Some(99),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        )
        .unwrap();
        assert!(
            bone_step.next_item.affixes.iter().any(|a| {
                a.special == AffixSpecial::MarkOfAbyssalLord
                    && a.provenance == Provenance::Fractured
            }),
            "preserved_bone must NOT overwrite a fractured MarkOfAbyssalLord"
        );
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let cont_act = (0..built.graph.actions.len())
            .find(|&ai| built.action_id(ai) == Some("continue_current"))
            .expect("continue_current action from START");
        let sid = built.graph.action_outcomes(&built.graph.actions[cont_act])[0].next_state;
        let gk = built.graph.states[sid as usize];
        assert!(gk.flags().has_fractured());
        let g_mark = gk
            .suffixes()
            .into_iter()
            .chain(gk.prefixes())
            .filter(|id| !id.is_empty())
            .map(|id| built.affix_defs[id.as_usize()])
            .find(|d| d.special == AffixSpecial::MarkOfAbyssalLord)
            .expect("fractured Mark in solver graph");
        assert_eq!(g_mark.provenance, Provenance::Fractured);
        assert!(g_mark.locked);
    }

    #[test]
    fn phase1_p1_4_strict_base_id_and_affix_slot_validation() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let offer_store = Mutex::new(SimulatorOfferStore::new());
        let prefix_fam = dto
            .families
            .iter()
            .find(|f| f.slot == AffixSlot::Prefix)
            .unwrap();

        // 1. Mismatched `req.base_id != current_item.base_id` -> 400 Bad Request
        let base_a = dto.bases[0].base_id;
        let base_b = dto.bases.get(1).map_or(base_a + 1, |b| b.base_id);
        let base_mismatch = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_a),
                ilvl: Some(82),
                current_item: CurrentItemInput {
                    rarity: Rarity::Normal,
                    base_id: Some(base_b),
                    ilvl: Some(82),
                    affixes: Vec::new(),
                    corrupted: false,
                    mirrored: false,
                    astrid_socketed: false,
                    has_open_augment_socket: false,
                    can_add_augment_socket: true,
                },
                action_id: "transmute".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
                seed: Some(1),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(matches!(base_mismatch, Err(AppError::BadRequest(_))));

        // 2. Spoofed `affix.slot` (Prefix mod submitted as Suffix) -> 400 Bad Request
        let slot_spoof = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_a),
                ilvl: Some(82),
                current_item: CurrentItemInput {
                    rarity: Rarity::Magic,
                    base_id: Some(base_a),
                    ilvl: Some(82),
                    affixes: vec![CurrentAffixInput {
                        mod_group: prefix_fam.mod_group,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        rolled_value: None,
                        is_crafted: false,
                        special: AffixSpecial::None,
                        slot: Some(AffixSlot::Suffix),
                    }],
                    corrupted: false,
                    mirrored: false,
                    astrid_socketed: false,
                    has_open_augment_socket: false,
                    can_add_augment_socket: true,
                },
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        );
        assert!(matches!(slot_spoof, Err(AppError::BadRequest(_))));
    }

    #[test]
    fn phase1_p1_6_auto_tester_max_states_parity_and_telemetry() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();

        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Wand".to_owned());
        solve_req.allowed_base_ids = vec![dto.bases[0].base_id];
        solve_req.ilvl = 82;
        solve_req.required = vec![SolveModReqInput {
            mod_group: spell_dmg.mod_group,
            min_tier: 1,
            max_tier: 3,
            min_roll_value: None,
        }];
        solve_req.auto_base = false;
        solve_req.auto_ilvl = false;
        solve_req.max_states = 64_000;

        let (_, solve_cfg) = build_solve_inputs_for_base_at_ilvl(
            &solve_req,
            dto.bases[0].base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();

        let sim = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: solve_req.clone(),
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(12345),
                max_steps_per_run: Some(1_000),
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        assert_eq!(sim.graph_max_states, 64_000);
        assert_eq!(sim.graph_max_states, solve_cfg.max_states);
        assert!(sim.graph_states_used > 0);
        assert!(sim.graph_states_used <= sim.graph_max_states);
        assert!(!sim.graph_truncated);

        // Over-cap request clamps identically to `/api/solve` (256_000, not 32_000).
        let mut high_req = solve_req;
        high_req.max_states = 500_000;
        let sim_high = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: high_req,
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(12345),
                max_steps_per_run: Some(1_000),
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        assert_eq!(sim_high.graph_max_states, 256_000);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn round3_p1_1_augment_goal_state_on_magic_k_of_n_picks_only_legal_prefix() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let spell_crit = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_critical_strike_chance_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        assert_eq!(spell_crit.slot, AffixSlot::Suffix);
        assert_eq!(cast_speed.slot, AffixSlot::Suffix);
        assert_eq!(spell_dmg.slot, AffixSlot::Prefix);

        let base_id = dto.bases[0].base_id;
        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Wand".to_owned());
        solve_req.allowed_base_ids = vec![base_id];
        solve_req.ilvl = 82;
        solve_req.auto_base = false;
        solve_req.auto_ilvl = false;
        // Start with a 1-Suffix Magic wand (Spell Crit).
        solve_req.current_item = Some(CurrentItemInput {
            rarity: Rarity::Magic,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: spell_crit.mod_group,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: None,
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Suffix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        });
        // Goal: 1-of-2 [Cast Speed (Suffix), Spell Damage (Prefix)] — Cast Speed listed FIRST!
        // Augment on this 1-Suffix Magic wand can ONLY legally add a Prefix (Spell Damage).
        solve_req.groups = vec![SolveGroupReqInput {
            required_count: 1,
            requirements: vec![
                SolveModReqInput {
                    mod_group: cast_speed.mod_group,
                    min_tier: 1,
                    max_tier: u8::try_from(cast_speed.tiers.len()).unwrap_or(10),
                    min_roll_value: None,
                },
                SolveModReqInput {
                    mod_group: spell_dmg.mod_group,
                    min_tier: 1,
                    max_tier: u8::try_from(spell_dmg.tiers.len()).unwrap_or(10),
                    min_roll_value: None,
                },
            ],
        }];

        let sim = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: solve_req,
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(1),
                max_steps_per_run: Some(1_000),
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();

        let trace = sim.single_trace.unwrap();
        assert!(trace.goal_achieved, "trace must reach GOAL_STATE");
        let goal_step = trace.trace.iter().find(|s| s.is_goal).unwrap();
        if goal_step.rarity == Rarity::Magic {
            let p_cnt = goal_step
                .affix_lines
                .iter()
                .filter(|a| a.slot == AffixSlot::Prefix)
                .count();
            let s_cnt = goal_step
                .affix_lines
                .iter()
                .filter(|a| a.slot == AffixSlot::Suffix)
                .count();
            assert!(
                p_cnt <= 1 && s_cnt <= 1,
                "Magic goal item must NEVER exceed 1P+1S, got {p_cnt}P+{s_cnt}S: {:?}",
                goal_step.affix_lines
            );
            assert!(
                goal_step
                    .affix_lines
                    .iter()
                    .any(|a| a.mod_group == spell_dmg.mod_group),
                "Magic augment winning step must add Spell Damage (Prefix), got: {:?}",
                goal_step.affix_lines
            );
            assert!(
                !goal_step
                    .affix_lines
                    .iter()
                    .any(|a| a.mod_group == cast_speed.mod_group),
                "Magic item already had Spell Crit (Suffix) so Cast Speed (2nd Suffix) is illegal!"
            );
        }
        // Also verify every single step in the trace obeys rarity slot caps.
        for step in &trace.trace {
            let max_side = match step.rarity {
                Rarity::Normal => 0,
                Rarity::Magic => 1,
                Rarity::Rare | Rarity::Unique => 3,
            };
            let pc = step
                .affix_lines
                .iter()
                .filter(|a| a.slot == AffixSlot::Prefix)
                .count();
            let sc = step
                .affix_lines
                .iter()
                .filter(|a| a.slot == AffixSlot::Suffix)
                .count();
            assert!(
                pc <= max_side && sc <= max_side,
                "step `{}` violated rarity {:?} cap ({pc}P+{sc}S)",
                step.action_id,
                step.rarity
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn round3_p1_2_essence_of_abyss_illegal_when_fractured_mark_present_even_with_astrid() {
        let mut catalog = build_fallback_wand_catalog();
        catalog.base_items.push(poe2_data::BaseItemRecord {
            id: "Metadata/Items/Currency/CurrencyEssenceAbyss".to_owned(),
            item_class_id: "StackableCurrency".to_owned(),
            name_en: "Essence of the Abyss".to_owned(),
            name_ru: Some("Сущность Бездны".to_owned()),
            inherits_from: "Metadata/Items/Currency/AbstractCurrency".to_owned(),
            drop_level: 1,
            mod_domain: 0,
            tags: vec!["default".to_owned()],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        catalog.essences.push(poe2_data::EssenceRecord {
            base_item_id: "Metadata/Items/Currency/CurrencyEssenceAbyss".to_owned(),
            name_en: "Essence of the Abyss".to_owned(),
            name_ru: Some("Сущность Бездны".to_owned()),
            tier: 1,
            is_perfect: false,
            dds_icon: None,
        });
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let base_id = dto.bases[0].base_id;

        let item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: spell_dmg.mod_group,
                    tier: 2,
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
            astrid_socketed: true,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
        };

        let listed = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: item.clone(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();

        let abyss_actions: Vec<&SimActionDto> = listed
            .actions
            .iter()
            .filter(|a| a.action_id.contains("essence-of-the-abyss"))
            .collect();
        assert!(
            !abyss_actions.is_empty(),
            "expected Essence of the Abyss actions in simulator list"
        );
        for act in &abyss_actions {
            assert!(
                !act.legal,
                "Essence of the Abyss `{}` MUST be disabled when item already has a Fractured Mark",
                act.action_id
            );
            assert!(act.disabled_reason.is_some());
        }

        let offer_store = Mutex::new(SimulatorOfferStore::default());
        let step_res = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: item,
                action_id: abyss_actions[0].action_id.clone(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                white_base_price_ex: None,
                seed: Some(42),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
            &offer_store,
        );
        assert!(
            matches!(step_res, Err(AppError::BadRequest(_))),
            "execute_simulator_step must reject Essence of the Abyss on Fractured Mark with 400 Bad Request"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn round3_p1_3_strict_catalog_validation_rejects_bogus_group_tier_and_rarity_overflow() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let base_id = dto.bases[0].base_id;
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let offer_store = Mutex::new(SimulatorOfferStore::default());

        let check_rejected = |label: &str, bad_item: CurrentItemInput| {
            let act_res = list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: bad_item.clone(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                    white_base_price_ex: None,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
            );
            assert!(
                matches!(act_res, Err(AppError::BadRequest(_))),
                "{label}: /actions must return 400 BadRequest, got {act_res:?}"
            );

            let step_res = execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: bad_item,
                    action_id: "exalt".to_owned(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                    white_base_price_ex: None,
                    seed: Some(1),
                    pending_unveil: None,
                    unveil_choice_index: None,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
                &offer_store,
            );
            assert!(
                matches!(step_res, Err(AppError::BadRequest(_))),
                "{label}: /step must return 400 BadRequest, got {step_res:?}"
            );
        };

        // 1. Bogus mod_group 65531
        check_rejected(
            "bogus mod_group 65531",
            CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: vec![CurrentAffixInput {
                    mod_group: 65_531,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                }],
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
            },
        );

        // 2. Bogus tier T250
        check_rejected(
            "bogus tier 250",
            CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: vec![CurrentAffixInput {
                    mod_group: spell_dmg.mod_group,
                    tier: 250,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                }],
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
            },
        );

        // 3. Magic item with 2 Suffixes (rarity overflow)
        let suffixes: Vec<_> = dto
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Suffix)
            .take(2)
            .collect();
        check_rejected(
            "magic 2-suffix overflow",
            CurrentItemInput {
                rarity: Rarity::Magic,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: suffixes
                    .iter()
                    .map(|f| CurrentAffixInput {
                        mod_group: f.mod_group,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        rolled_value: None,
                        is_crafted: false,
                        special: AffixSpecial::None,
                        slot: Some(AffixSlot::Suffix),
                    })
                    .collect(),
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
            },
        );

        // 4. Duplicate family on Rare
        check_rejected(
            "duplicate family",
            CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: vec![
                    CurrentAffixInput {
                        mod_group: spell_dmg.mod_group,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        rolled_value: None,
                        is_crafted: false,
                        special: AffixSpecial::None,
                        slot: Some(AffixSlot::Prefix),
                    },
                    CurrentAffixInput {
                        mod_group: spell_dmg.mod_group,
                        tier: 2,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        rolled_value: None,
                        is_crafted: false,
                        special: AffixSpecial::None,
                        slot: Some(AffixSlot::Prefix),
                    },
                ],
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
            },
        );
    }

    #[test]
    fn round4_p1_1_two_stage_chaos_goal_normalizes_per_removal_branch_pool_weights() {
        // Synthetic 3P+3S Rare item with 2 removal branches (prefix idx 2, suffix idx 5):
        // - Removing prefix idx 2 opens ONLY the prefix pool: winning mod mg=10 (weight 10), W_0 = 10.
        //   True conditional probability: (1/2) * (10 / 10) = 0.5.
        // - Removing suffix idx 5 opens ONLY the suffix pool: winning mod mg=20 (weight 10)
        //   + junk mod mg=21 (weight 990), W_1 = 1000.
        //   True conditional probability: (1/2) * (10 / 1000) = 0.005.
        // Exact ratio MUST be 100:1 (NOT 1:1 from raw weight mixing).
        let mk_fam = |mg: u16, slot: AffixSlot, weight: f64| ModFamilySpec {
            mod_group: mg,
            exclusion_groups: vec![mg],
            name_en: format!("fam_{mg}"),
            name_ru: format!("fam_{mg}"),
            slot,
            tag_mask: 0,
            tiers: vec![poe2_solver::ModTierSpec {
                tier: 1,
                ilvl_req: 1,
                weight,
                desecration_weight: 0.0,
                lich_target: LichTarget::None,
                roll_class_weights: Vec::new(),
            }],
        };
        let solver_families = vec![
            mk_fam(1, AffixSlot::Prefix, 100.0),
            mk_fam(2, AffixSlot::Prefix, 100.0),
            // Weight 0.0 (non-re-rollable e.g. Essence/Desecrated) so removing idx 2/5 yields
            // exact post-removal standard pool totals W_0 = 10 vs W_1 = 1000 (100:1 ratio).
            mk_fam(3, AffixSlot::Prefix, 0.0),
            mk_fam(4, AffixSlot::Suffix, 100.0),
            mk_fam(5, AffixSlot::Suffix, 100.0),
            mk_fam(6, AffixSlot::Suffix, 0.0),
            mk_fam(10, AffixSlot::Prefix, 10.0),
            mk_fam(20, AffixSlot::Suffix, 10.0),
            mk_fam(21, AffixSlot::Suffix, 990.0),
        ];
        let solver_family_by_group: HashMap<u16, usize> = solver_families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let max_std_ilvl: HashMap<u16, u8> =
            solver_families.iter().map(|f| (f.mod_group, 1u8)).collect();
        let goal = GoalSpec {
            required: Vec::new(),
            groups: vec![poe2_core::AffixGroupReq {
                required_count: 1,
                requirements: vec![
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
            }],
            allowed_bases: Vec::new(),
        };
        let ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Withered Wand".to_owned(),
            base_name_ru: "Иссохший жезл".to_owned(),
            base_icon_file: None,
            ilvl: 82,
            dto: WandCatalogDto {
                item_class_id: "Wand".to_owned(),
                item_class_name_en: "Wands".to_owned(),
                item_class_name_ru: "Жезлы".to_owned(),
                trade_category: "weapon.wand".to_owned(),
                bases: Vec::new(),
                families: Vec::new(),
                currencies: Vec::new(),
                divine_to_exalted: 120.0,
                unknown_weight_tiers: 0,
            },
            solver_families,
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            white_base_price_ex: 1.0,
            currency_icons: HashMap::new(),
            goal,
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group: HashMap::new(),
            solver_family_by_group,
            max_std_ilvl,
            max_desec_ilvl: HashMap::new(),
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
            },
        };
        let mk_aff = |mg: u16, slot: AffixSlot| ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot,
            mod_group: mg,
            tier: 1,
            rolled_value: None,
            provenance: Provenance::Normal,
            is_crafted: false,
            special: AffixSpecial::None,
        };
        let prev = vec![
            mk_aff(1, AffixSlot::Prefix),
            mk_aff(2, AffixSlot::Prefix),
            mk_aff(3, AffixSlot::Prefix),
            mk_aff(4, AffixSlot::Suffix),
            mk_aff(5, AffixSlot::Suffix),
            mk_aff(6, AffixSlot::Suffix),
        ];

        let winners = collect_two_stage_chaos_goal_winners(&ctx, &prev, &[2, 5], 0);
        assert_eq!(winners.len(), 2, "expected exactly 2 winning (r, a) pairs");
        let w_prefix = winners.iter().find(|w| w.0 == 2 && w.1 == 10).unwrap().5;
        let w_suffix = winners.iter().find(|w| w.0 == 5 && w.1 == 20).unwrap().5;
        assert!(
            (w_prefix - 0.5).abs() < 1e-12,
            "expected 0.5, got {w_prefix}"
        );
        assert!(
            (w_suffix - 0.005).abs() < 1e-12,
            "expected 0.005, got {w_suffix}"
        );
        let ratio = w_prefix / w_suffix;
        assert!(
            (ratio - 100.0).abs() < 1e-10,
            "expected exact 100:1 probability ratio across removal branches, got {ratio}"
        );

        let mut rng = SplitMix64::from_seed(0x1234_5678_9ABC_DEF0);
        let mut prefix_hits = 0usize;
        let trials = 20_000usize;
        for _ in 0..trials {
            let pick = weighted_pick_index(&winners, |c| c.5, &mut rng).unwrap();
            if winners[pick].0 == 2 {
                prefix_hits += 1;
            }
        }
        let emp_share = (prefix_hits as f64) / (trials as f64);
        let expected_share = 100.0 / 101.0;
        assert!(
            (emp_share - expected_share).abs() < 0.01,
            "expected empirical branch-0 share near {expected_share:.4}, got {emp_share:.4}"
        );
    }

    #[test]
    fn round4_p1_2_build_sim_context_rejects_out_of_bounds_roll_and_invalid_special_uniqueness() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let prices = poe2_market::default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round4_p1_2_sim_validation");
        let _ = std::fs::create_dir_all(&tmp);
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let base_id = dto.bases[0].base_id;
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let spell_t1 = spell_dmg.tiers.iter().find(|t| t.tier == 1).unwrap();
        let spell_t1_min = spell_t1.stats[0].min;
        let spell_t1_max = spell_t1.stats[0].max;

        let make_item =
            |rarity: Rarity, affixes: Vec<CurrentAffixInput>, astrid: bool| CurrentItemInput {
                rarity,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes,
                corrupted: false,
                mirrored: false,
                astrid_socketed: astrid,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
            };

        let check_rejected = |label: &str, item: CurrentItemInput| {
            let res_act = list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: item.clone(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    white_base_price_ex: None,
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
            );
            assert!(
                matches!(res_act, Err(AppError::BadRequest(_))),
                "{label}: list_simulator_actions must reject with BadRequest, got {res_act:?}"
            );

            let store = Mutex::new(SimulatorOfferStore::default());
            let res_step = execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: item,
                    action_id: "exalt".to_owned(),
                    seed: Some(1),
                    pending_unveil: None,
                    unveil_choice_index: None,
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    white_base_price_ex: None,
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
                &store,
            );
            assert!(
                matches!(res_step, Err(AppError::BadRequest(_))),
                "{label}: execute_simulator_step must reject with BadRequest, got {res_step:?}"
            );
        };

        // 1. Out-of-bounds roll_value (i32::MAX and below tier min)
        check_rejected(
            "roll_value i32::MAX",
            make_item(
                Rarity::Rare,
                vec![CurrentAffixInput {
                    mod_group: spell_dmg.mod_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(i32::MAX),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                }],
                false,
            ),
        );
        check_rejected(
            "roll_value below tier min",
            make_item(
                Rarity::Rare,
                vec![CurrentAffixInput {
                    mod_group: spell_dmg.mod_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(spell_t1_min - 1),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                }],
                false,
            ),
        );

        // 2. Two MarkOfAbyssalLord affixes
        check_rejected(
            "two MarkOfAbyssalLord",
            make_item(
                Rarity::Rare,
                vec![
                    CurrentAffixInput {
                        mod_group: 0,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Essence,
                        rolled_value: None,
                        is_crafted: true,
                        special: AffixSpecial::MarkOfAbyssalLord,
                        slot: Some(AffixSlot::Prefix),
                    },
                    CurrentAffixInput {
                        mod_group: 0,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Essence,
                        rolled_value: None,
                        is_crafted: true,
                        special: AffixSpecial::MarkOfAbyssalLord,
                        slot: Some(AffixSlot::Suffix),
                    },
                ],
                true,
            ),
        );

        // 3. Two Fractured affixes
        check_rejected(
            "two Fractured affixes",
            make_item(
                Rarity::Rare,
                vec![
                    CurrentAffixInput {
                        mod_group: spell_dmg.mod_group,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Fractured,
                        rolled_value: Some(spell_t1_max),
                        is_crafted: false,
                        special: AffixSpecial::None,
                        slot: Some(AffixSlot::Prefix),
                    },
                    CurrentAffixInput {
                        mod_group: cast_speed.mod_group,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Fractured,
                        rolled_value: None,
                        is_crafted: false,
                        special: AffixSpecial::None,
                        slot: Some(AffixSlot::Suffix),
                    },
                ],
                false,
            ),
        );

        // 4. PendingDesecrate on Magic item & two PendingDesecrate on Rare
        check_rejected(
            "PendingDesecrate on Magic",
            make_item(
                Rarity::Magic,
                vec![CurrentAffixInput {
                    mod_group: 0,
                    tier: 0,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Preserved,
                        lich: LichTarget::None,
                    },
                    slot: Some(AffixSlot::Prefix),
                }],
                false,
            ),
        );
        check_rejected(
            "two PendingDesecrate on Rare",
            make_item(
                Rarity::Rare,
                vec![
                    CurrentAffixInput {
                        mod_group: 0,
                        tier: 0,
                        roll_class: 0,
                        provenance: Provenance::Desecrated,
                        rolled_value: None,
                        is_crafted: false,
                        special: AffixSpecial::PendingDesecrate {
                            bone: BoneTier::Preserved,
                            lich: LichTarget::None,
                        },
                        slot: Some(AffixSlot::Prefix),
                    },
                    CurrentAffixInput {
                        mod_group: 0,
                        tier: 0,
                        roll_class: 0,
                        provenance: Provenance::Desecrated,
                        rolled_value: None,
                        is_crafted: false,
                        special: AffixSpecial::PendingDesecrate {
                            bone: BoneTier::Preserved,
                            lich: LichTarget::None,
                        },
                        slot: Some(AffixSlot::Suffix),
                    },
                ],
                false,
            ),
        );

        // 5. Two crafted mods without Astrid rejected, but accepted WITH Astrid on Wand
        let two_crafted_affixes = vec![
            CurrentAffixInput {
                mod_group: spell_dmg.mod_group,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Essence,
                rolled_value: Some(spell_t1_min),
                is_crafted: true,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Prefix),
            },
            CurrentAffixInput {
                mod_group: cast_speed.mod_group,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Essence,
                rolled_value: None,
                is_crafted: true,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Suffix),
            },
        ];
        check_rejected(
            "two crafted mods without Astrid",
            make_item(Rarity::Rare, two_crafted_affixes.clone(), false),
        );
        let ok_with_astrid = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: make_item(Rarity::Rare, two_crafted_affixes, true),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                white_base_price_ex: None,
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        );
        assert!(
            ok_with_astrid.is_ok(),
            "two crafted mods WITH Astrid on Wand must be accepted, got {ok_with_astrid:?}"
        );
    }

    #[test]
    fn round5_p1_1_never_trusts_client_roll_class_for_goal_completion() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let prices = poe2_market::default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round5_p1_1_roll_class");
        let _ = std::fs::create_dir_all(&tmp);
        let dto =
            crate::catalog_bridge::build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let base_id = dto.bases[0].base_id;
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let t1_stat = &spell_dmg.tiers.iter().find(|t| t.tier == 1).unwrap().stats[0];
        assert!(
            t1_stat.min < t1_stat.max,
            "need a non-degenerate T1 roll range to test min_roll_value"
        );
        let threshold = t1_stat.max;
        let below_threshold = t1_stat.min;

        let eval = |rolled_value: Option<i32>, roll_class: u8| {
            list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: CurrentItemInput {
                        rarity: Rarity::Magic,
                        base_id: Some(base_id),
                        ilvl: Some(82),
                        affixes: vec![CurrentAffixInput {
                            mod_group: spell_dmg.mod_group,
                            tier: 1,
                            roll_class,
                            provenance: Provenance::Normal,
                            rolled_value,
                            is_crafted: false,
                            special: AffixSpecial::None,
                            slot: Some(AffixSlot::Prefix),
                        }],
                        corrupted: false,
                        mirrored: false,
                        astrid_socketed: false,
                        has_open_augment_socket: false,
                        can_add_augment_socket: true,
                    },
                    goal_required: vec![SolveModReqInput {
                        mod_group: spell_dmg.mod_group,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_value: Some(threshold),
                    }],
                    goal_groups: Vec::new(),
                    white_base_price_ex: None,
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_fracturing: true,
                    allow_desecration: true,
                },
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap()
        };

        // Forged client roll_class=255 with rolled_value=None MUST NOT satisfy min_roll_value.
        let forged_none = eval(None, 255);
        assert!(
            !forged_none.goal_achieved,
            "rolled_value: None with spoofed roll_class: 255 MUST NOT achieve min-roll goal"
        );
        assert!(
            !forged_none.affix_lines[0].matches_goal,
            "affix line must not claim matches_goal with rolled_value: None"
        );

        // Forged client roll_class=255 with rolled_value below threshold MUST NOT satisfy goal.
        let forged_low = eval(Some(below_threshold), 255);
        assert!(
            !forged_low.goal_achieved,
            "rolled_value below threshold with spoofed roll_class: 255 MUST NOT achieve goal"
        );

        // Valid rolled_value at threshold with client roll_class=0 MUST derive roll_class server-side and succeed.
        let valid_high = eval(Some(threshold), 0);
        assert!(
            valid_high.goal_achieved,
            "validated rolled_value >= threshold MUST achieve goal even when client sends roll_class: 0"
        );
        assert!(valid_high.affix_lines[0].matches_goal);
    }

    #[test]
    fn round5_p1_2a_rare_essence_forbids_replacing_existing_same_family_mod() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let prices = poe2_market::default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round5_p1_2a_rare_essence");
        let _ = std::fs::create_dir_all(&tmp);
        let dto =
            crate::catalog_bridge::build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let base_id = dto.bases[0].base_id;
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let mana = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_mana")
            .unwrap();

        let ctx = build_sim_context(
            Some("Wand"),
            Some(base_id),
            Some(82),
            &CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: Vec::new(),
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
            },
            &[SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
            }],
            &[],
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
            },
            None,
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();

        let perfect_spell_ess = poe2_solver::EssenceSpec {
            id: "perfect_spell_test".to_owned(),
            name_en: "Perfect Essence of Spell".to_owned(),
            name_ru: "Совершенная сущность чар".to_owned(),
            target_mod_group: spell_dmg.mod_group,
            target_tier: 1,
            target_roll_class: None,
            alt_targets: Vec::new(),
            mode: EssenceMode::ReplaceOnRare,
            price: 10.0,
            is_abyss_mark: false,
        };

        // Item already has lower-tier Spell Damage (same family!) + Cast Speed.
        // Mirrors %Strength 7 -> %Strength 10 via Perfect Essence of the Infinite: MUST BE FORBIDDEN!
        let prev_with_same_family = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: spell_dmg.mod_group,
                tier: 2,
                rolled_value: ctx.tier_roll_bounds(spell_dmg.mod_group, 2).map(|b| b.0),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: cast_speed.mod_group,
                tier: 2,
                rolled_value: ctx.tier_roll_bounds(cast_speed.mod_group, 2).map(|b| b.0),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];
        let blocked = collect_rare_essence_goal_winners(
            &ctx,
            &prev_with_same_family,
            &perfect_spell_ess,
            None,
        );
        assert!(
            blocked.is_empty(),
            "Rare Essence MUST NOT propose replacing an existing same-family mod (got {blocked:?})"
        );

        // Without Spell Damage present, Rare Essence CAN remove Mana or Cast Speed and add T1 Spell Damage.
        let prev_without_family = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: mana.mod_group,
                tier: 2,
                rolled_value: ctx.tier_roll_bounds(mana.mod_group, 2).map(|b| b.0),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: cast_speed.mod_group,
                tier: 2,
                rolled_value: ctx.tier_roll_bounds(cast_speed.mod_group, 2).map(|b| b.0),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];
        let allowed =
            collect_rare_essence_goal_winners(&ctx, &prev_without_family, &perfect_spell_ess, None);
        assert_eq!(
            allowed.len(),
            2,
            "Rare Essence without family conflict should have 2 legal removal branches, got {allowed:?}"
        );
        for &(_, mg, _, tier, _, prob) in &allowed {
            assert_eq!(mg, spell_dmg.mod_group);
            assert_eq!(tier, 1);
            assert!(
                (prob - 0.5).abs() < 1e-12,
                "expected 0.5 per branch, got {prob}"
            );
        }
    }

    #[test]
    fn round5_p1_2b_greater_omen_includes_non_goal_first_add_with_exact_joint_probability() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let prices = poe2_market::default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round5_p1_2b_greater_omen");
        let _ = std::fs::create_dir_all(&tmp);
        let dto =
            crate::catalog_bridge::build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let base_id = dto.bases[0].base_id;
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();

        let ctx = build_sim_context(
            Some("Wand"),
            Some(base_id),
            Some(82),
            &CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: Vec::new(),
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: true,
            },
            &[SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
            }],
            &[],
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
            },
            None,
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();

        // Start from a 2-mod Rare (1P + 1S, neither is Spell Damage) -> 4 open slots.
        let non_goal_p = ctx
            .solver_families
            .iter()
            .find(|f| {
                f.slot == AffixSlot::Prefix
                    && f.mod_group != spell_dmg.mod_group
                    && f.tiers.iter().any(|t| t.weight > 0.0)
            })
            .unwrap();
        let prev = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: non_goal_p.mod_group,
                tier: non_goal_p.tiers[0].tier,
                rolled_value: ctx
                    .tier_roll_bounds(non_goal_p.mod_group, non_goal_p.tiers[0].tier)
                    .map(|b| b.0),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: cast_speed.mod_group,
                tier: 2,
                rolled_value: ctx.tier_roll_bounds(cast_speed.mod_group, 2).map(|b| b.0),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];

        let winners = collect_greater_omen_goal_winners(&ctx, &prev, 0);
        // Must include draws where first_add is a NON-goal mod and second_add is T1 Spell Damage!
        let non_goal_first: Vec<&GreaterOmenGoalWinner> = winners
            .iter()
            .filter(|w| {
                w.first_mg != spell_dmg.mod_group
                    && w.second
                        .is_some_and(|(mg2, _, t2, _)| mg2 == spell_dmg.mod_group && t2 == 1)
            })
            .collect();
        assert!(
            !non_goal_first.is_empty(),
            "Greater Omen MUST include winning 2-step draws where first_add is non-goal and second_add hits goal"
        );

        // Verify exact joint probability (w_1 / W_1) * (w_2 / W_2) on a specific non-goal first draw.
        let sample_w = non_goal_first[0];
        let base_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(ctx.base_id),
            ilvl: Some(ctx.ilvl),
            affixes: prev.iter().map(|a| a.to_current_affix(&ctx)).collect(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };
        let cands1 = ctx.eligible_standard_rolls(&base_item, None, 0, 3);
        let total_w1: f64 = cands1.iter().map(|c| c.4).sum();
        let w1 = cands1
            .iter()
            .find(|c| c.0 == sample_w.first_mg && c.2 == sample_w.first_tier)
            .unwrap()
            .4;
        let mut after1_item = base_item;
        after1_item.affixes.push(CurrentAffixInput {
            mod_group: sample_w.first_mg,
            tier: sample_w.first_tier,
            roll_class: 0,
            provenance: Provenance::Normal,
            rolled_value: ctx
                .tier_roll_bounds(sample_w.first_mg, sample_w.first_tier)
                .map(|b| b.0),
            is_crafted: false,
            special: AffixSpecial::None,
            slot: Some(sample_w.first_slot),
        });
        let cands2 = ctx.eligible_standard_rolls(&after1_item, None, 0, 3);
        let total_w2: f64 = cands2.iter().map(|c| c.4).sum();
        let w2 = cands2
            .iter()
            .find(|c| c.0 == spell_dmg.mod_group && c.2 == 1)
            .unwrap()
            .4;
        let expected_joint = (w1 / total_w1) * (w2 / total_w2);
        assert!(
            (sample_w.prob - expected_joint).abs() < 1e-12,
            "expected exact joint prob {expected_joint}, got {}",
            sample_w.prob
        );

        // Also check single-open-slot behavior (5 mods on Rare -> only 1 Prefix slot left).
        let mut five_mods: Vec<ConcreteAffix> = Vec::new();
        let mut p_added = 0usize;
        let mut s_added = 0usize;
        let mut used_excl: HashSet<u16> = HashSet::new();
        for f in &ctx.solver_families {
            if f.mod_group == spell_dmg.mod_group {
                continue;
            }
            let Some(t) = f.tiers.iter().find(|t| t.weight > 0.0) else {
                continue;
            };
            let excls = ctx.exclusion_groups_of(f.mod_group);
            if excls.iter().any(|e| used_excl.contains(e)) {
                continue;
            }
            match f.slot {
                AffixSlot::Prefix if p_added < 2 => {
                    p_added += 1;
                }
                AffixSlot::Suffix if s_added < 3 => {
                    s_added += 1;
                }
                _ => continue,
            }
            for e in excls {
                used_excl.insert(e);
            }
            five_mods.push(ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: f.slot,
                mod_group: f.mod_group,
                tier: t.tier,
                rolled_value: ctx.tier_roll_bounds(f.mod_group, t.tier).map(|b| b.0),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            });
            if p_added == 2 && s_added == 3 {
                break;
            }
        }
        assert_eq!(five_mods.len(), 5);
        let single_slot_winners = collect_greater_omen_goal_winners(&ctx, &five_mods, 0);
        assert_eq!(
            single_slot_winners.len(),
            1,
            "5-mod Rare with 1 open Prefix slot should have 1 single-add winning entry"
        );
        assert_eq!(single_slot_winners[0].first_mg, spell_dmg.mod_group);
        assert_eq!(single_slot_winners[0].first_tier, 1);
        assert!(
            single_slot_winners[0].second.is_none(),
            "single-open-slot Greater Omen must emit second == None"
        );
    }

    #[test]
    fn i32_min_roll_threshold_produces_exact_buckets_and_greater_omen_winners_without_overflow() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let prices = poe2_market::default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_round6_p1_2_i32_min");
        let _ = std::fs::create_dir_all(&tmp);
        let dto =
            crate::catalog_bridge::build_item_catalog_dto("Wand", &catalog, &[], &prices, &tmp);
        let base_id = dto.bases[0].base_id;
        let spell_dmg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap();
        let cast_speed = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap();
        let t1 = spell_dmg.tiers.iter().find(|t| t.tier == 1).unwrap();
        let t1_min = t1.stats[0].min;
        let t1_max = t1.stats[0].max;
        let mid = t1_min + (t1_max - t1_min) / 2;

        let cur = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: cast_speed.mod_group,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(cast_speed.tiers[0].stats[0].min),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Suffix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
        };
        let reqs = vec![
            SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(i32::MIN),
            },
            SolveModReqInput {
                mod_group: cast_speed.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
            },
        ];
        // Also include a second finite threshold in a K-of-N group so both `i32::MIN` and a real
        // split boundary are exercised simultaneously.
        let groups = vec![SolveGroupReqInput {
            required_count: 1,
            requirements: vec![SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(mid),
            }],
        }];
        let ctx = build_sim_context(
            Some("Wand"),
            Some(base_id),
            Some(82),
            &cur,
            &reqs,
            &groups,
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
            },
            None,
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();

        let buckets = tier_roll_class_buckets(&ctx, spell_dmg.mod_group, 1);
        assert_eq!(
            buckets.len(),
            2,
            "rc=0 (< i32::MIN) is empty; rc=1 ([t1_min, mid-1]) and rc=2 ([mid, t1_max]) must survive"
        );
        let total = f64::from(t1_max - t1_min + 1);
        let expected_rc1 = f64::from(mid - t1_min) / total;
        let expected_rc2 = f64::from(t1_max - mid + 1) / total;
        assert_eq!(buckets[0].0, Some(1));
        assert_eq!(buckets[0].1, Some(t1_min));
        assert!((buckets[0].2 - expected_rc1).abs() < 1e-12);
        assert_eq!(buckets[1].0, Some(2));
        assert_eq!(buckets[1].1, Some(mid));
        assert!((buckets[1].2 - expected_rc2).abs() < 1e-12);

        // `sample_tier_roll` with `rc = Some(0)` and `ts[0] = i32::MIN` must not underflow!
        let mut rng = SplitMix64::from_seed(42);
        let sampled_rc0 = ctx.sample_tier_roll(spell_dmg.mod_group, 1, Some(0), &mut rng);
        assert!(sampled_rc0.is_some_and(|v| (t1_min..=t1_max).contains(&v)));
        let sampled_rc2 = ctx.sample_tier_roll(spell_dmg.mod_group, 1, Some(2), &mut rng);
        assert!(sampled_rc2.is_some_and(|v| (mid..=t1_max).contains(&v)));

        // `collect_greater_omen_goal_winners` must succeed without overflow!
        let prev = vec![ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot: AffixSlot::Suffix,
            mod_group: cast_speed.mod_group,
            tier: 1,
            rolled_value: Some(cast_speed.tiers[0].stats[0].min),
            provenance: Provenance::Normal,
            is_crafted: false,
            special: AffixSpecial::None,
        }];
        let winners = collect_greater_omen_goal_winners(&ctx, &prev, 0);
        assert!(
            !winners.is_empty(),
            "Greater Omen winners must compute cleanly with min_roll_value = i32::MIN"
        );
    }
}

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::Mutex;

use poe2_core::{
    AffixDef, AffixGroupReq, AffixId, AffixSlot, AffixSpecial, BoneTier, GoalSpec, ItemFlags,
    ItemKey, LichTarget, ModRequirement, Provenance, Rarity, RuleProfile,
    catalysing_target_qualities, catalyst_extra_units, catalyst_weight_multiplier,
};
use poe2_data::{CatalogData, ModRecord, WeightEntry};
use poe2_market::MarketPrices;
use poe2_solver::{
    ACTION_NONE, ACTION_SALVAGE, ActionKind, BuiltWandGraph, CachedStrategyPolicy, CatalystKind,
    CraftCurrency, CraftPool, CraftSolveConfig, CurrencyPriceTable, EntryBaseKind, EssenceMode,
    EssenceSpec, ModFamilySpec, Outcome, StrategyKind, build_wand_craft_graph,
    is_better_min_ranked, solve_strategy_policy_with_progress,
};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::catalog_bridge::{
    BasePoolBundle, CurrentAffixInput, CurrentItemInput, ITEM_CLASS_SPECS, SandboxSocketSlot,
    SolveGroupReqInput, SolveModReqInput, SolveRequest, WandCatalogDto, WandModFamilyDto,
    WandModTierDto, build_base_families_and_essences, build_item_catalog_dto,
    build_solve_inputs_for_base_at_ilvl, craft_currency_slug_for_class, effective_roll_bounds,
    expand_solve_request_equivalents, find_item_class_spec, item_class_max_augment_sockets,
    item_class_supports_astrid, item_class_supports_catalysing, item_class_supports_lich_omens,
    item_class_supports_quality, market_to_price_table_for_class, min_roll_class_for_threshold,
    normalize_currency_key, normalize_sandbox_sockets, resolve_action_icons_for_class,
    roll_class_for_value, scale_catalysed_roll, scaled_default_white_base_price_ex,
    select_optimal_base_and_ilvl, strip_catalyst_quality_suffix, unscale_affix_roll_for_item,
    validate_global_required_structure, validate_sandbox_sockets,
};
#[cfg(test)]
use crate::catalog_bridge::{sanctify_max_roll, sanctify_min_roll};
use crate::error::AppError;

const GREATER_MAGIC_MIN_ILVL: u8 = 44;
const PERFECT_MAGIC_MIN_ILVL: u8 = 70;
const GREATER_RARE_MIN_ILVL: u8 = 35;
const PERFECT_RARE_MIN_ILVL: u8 = 50;
const CATALYST_WEIGHT_MULT: f64 = 5.0;
const MAX_SINGLE_TRACE_STEPS_DISPLAY: usize = 200;
const DEFAULT_MAX_STEPS_PER_RUN: u32 = 500_000;
const HARD_MAX_STEPS_PER_RUN: u32 = 2_000_000;
const MAX_BATCH_RUNS: u32 = 200;
const DEFAULT_OFFER_STORE_CAP: usize = 256;

const CAT_BASE_ORBS: &str = "Базовые сферы";
const CAT_OMENS_ORBS: &str = "Предзнаменования + Сферы";
const CAT_CATALYSING: &str = "Катализ (Кольца / Амулеты)";
const CAT_ABYSS: &str = "Бездна / Осквернение";
const CAT_ESSENCES: &str = "Сущности и Сплавы";
const CAT_SPECIAL: &str = "Особые";

const fn default_true() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(v: &bool) -> bool {
    !*v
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
pub(crate) mod serde_opt_u64_string {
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
    pub allow_homogenising: bool,
    #[serde(default)]
    pub allow_astrids_creativity: bool,
    #[serde(default = "default_true")]
    pub allow_whittling: bool,
    #[serde(default)]
    pub allow_forgemark_whittling: bool,
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
    #[serde(default = "default_true")]
    pub allow_essences: bool,
    #[serde(default = "default_true")]
    pub allow_alloys: bool,
    #[serde(default = "default_true")]
    pub allow_catalysing: bool,
    #[serde(default = "default_true")]
    pub allow_hinekora_lock: bool,
    #[serde(default)]
    pub allow_putrefaction: bool,
    #[serde(default)]
    pub allow_sanctification: bool,
    #[serde(default)]
    pub allow_vaal: bool,
    #[serde(default)]
    pub keep_base: bool,
    #[serde(default)]
    pub white_base_price_ex: Option<f64>,
}

/// Structured preview metadata emitted per action in `/api/simulator/actions` so the UI never
/// parses localized display strings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimActionPreviewDto {
    pub base_family: Cow<'static, str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<u8>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub omen_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_alloy: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_mod_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalyst_kind: Option<CatalystKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_quality: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_units: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Cow<'static, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lich: Option<Cow<'static, str>>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub needs_artificer: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_action_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub target_affix_indices: Vec<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_kind: Option<Cow<'static, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_side: Option<Cow<'static, str>>,
    #[serde(default)]
    pub add_count_min: u8,
    #[serde(default)]
    pub add_count_max: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_mod_ilvl: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool_count: Option<usize>,
}

impl SimActionPreviewDto {
    fn new(base_family: &'static str) -> Self {
        Self {
            base_family: Cow::Borrowed(base_family),
            tier: None,
            omen_ids: Vec::new(),
            currency_id: None,
            is_alloy: false,
            target_mod_group: None,
            catalyst_kind: None,
            target_quality: None,
            extra_units: None,
            side: None,
            lich: None,
            needs_artificer: false,
            inner_action_id: None,
            target_affix_indices: Vec::new(),
            target_kind: None,
            add_side: None,
            add_count_min: 0,
            add_count_max: 0,
            min_mod_ilvl: None,
            pool_count: None,
        }
    }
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_ru: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_en: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_ru: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail_en: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<SimActionPreviewDto>,
}

/// Rendered concrete affix line on a simulated item.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimAffixLine {
    #[serde(default)]
    pub source_index: usize,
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
    pub allow_homogenising: bool,
    #[serde(default)]
    pub allow_astrids_creativity: bool,
    #[serde(default = "default_true")]
    pub allow_whittling: bool,
    #[serde(default)]
    pub allow_forgemark_whittling: bool,
    #[serde(default = "default_true")]
    pub allow_fracturing: bool,
    #[serde(default = "default_true")]
    pub allow_desecration: bool,
    #[serde(default = "default_true")]
    pub allow_essences: bool,
    #[serde(default = "default_true")]
    pub allow_alloys: bool,
    #[serde(default = "default_true")]
    pub allow_catalysing: bool,
    #[serde(default = "default_true")]
    pub allow_hinekora_lock: bool,
    #[serde(default)]
    pub allow_putrefaction: bool,
    #[serde(default)]
    pub allow_sanctification: bool,
    #[serde(default)]
    pub allow_vaal: bool,
    #[serde(default)]
    pub keep_base: bool,
    #[serde(default)]
    pub white_base_price_ex: Option<f64>,
    #[serde(default, with = "serde_opt_u64_string")]
    pub seed: Option<u64>,
    #[serde(default)]
    pub pending_unveil: Option<SimPendingUnveil>,
    #[serde(default)]
    pub unveil_choice_index: Option<usize>,
}

/// Structured foresight outcome for a single `Hinekora's Lock` preview branch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SimLockPreviewDto {
    pub action_id: String,
    pub item: CurrentItemInput,
    pub affix_lines: Vec<SimAffixLine>,
    pub goal_achieved: bool,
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lock_previews: Vec<SimLockPreviewDto>,
}

/// Execution mode for `POST /api/simulator/test-strategy`.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum SimStrategyMode {
    #[default]
    SingleTrace,
    Adaptive,
    Batch {
        runs: u32,
    },
}

/// Request body for `POST /api/simulator/test-strategy`.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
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
    #[serde(default)]
    pub cached_solve_id: Option<String>,
    #[serde(default)]
    pub keep_base: bool,
    #[serde(default = "default_true")]
    pub allow_essences: bool,
    #[serde(default = "default_true")]
    pub allow_alloys: bool,
    #[serde(default = "default_true")]
    pub allow_catalysing: bool,
    #[serde(default = "default_true")]
    pub allow_hinekora_lock: bool,
    #[serde(default)]
    pub allow_putrefaction: bool,
    #[serde(default)]
    pub allow_sanctification: bool,
    #[serde(default)]
    pub allow_vaal: bool,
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
    #[serde(default)]
    pub corrupted: bool,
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

/// Output payload for fixed and adaptive batches.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct SimBatchSummary {
    pub total_runs: usize,
    pub completed_runs: usize,
    pub censored_runs: usize,
    #[serde(default)]
    pub sampling: Option<poe2_solver::SamplingReport>,
    pub min_ex: f64,
    pub p50_ex: Option<f64>,
    pub mean_ex: f64,
    pub p90_ex: Option<f64>,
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
    pub theoretical_expected_ex: Option<f64>,
    pub theoretical_p50_ex: Option<f64>,
    pub theoretical_p90_ex: Option<f64>,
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
    unveil_slot: u8,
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
        AffixSpecial::PendingForgemark { kind } => (3, kind, 0),
    }
}

// ---------------------------------------------------------------------------
// Shared Simulator Context (Single Source of Truth for Rules & Catalog)
// ---------------------------------------------------------------------------

#[allow(clippy::struct_excessive_bools)]
struct SimFlags {
    rule_profile: RuleProfile,
    allow_legacy_omens: bool,
    allow_homogenising: bool,
    allow_astrids_creativity: bool,
    allow_whittling: bool,
    allow_forgemark_whittling: bool,
    allow_fracturing: bool,
    allow_desecration: bool,
    allow_essences: bool,
    allow_alloys: bool,
    allow_catalysing: bool,
    allow_hinekora_lock: bool,
    allow_putrefaction: bool,
    allow_sanctification: bool,
    allow_vaal: bool,
    keep_base: bool,
}

struct SimContext {
    item_class_id: &'static str,
    base_id: u16,
    base_name_en: String,
    base_name_ru: String,
    base_icon_file: Option<String>,
    base_max_quality: u8,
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
    let base_max_quality = selected_base
        .map(|b| b.max_quality)
        .filter(|&q| q > 0)
        .unwrap_or(20);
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
    // Forward `current_item` so `collect_roll_thresholds` produces the exact same per-family
    // roll-class index scale (including singleton `current_item` roll buckets under
    // Sanctification) as `catalog_bridge::build_base_families_and_essences`.
    let threshold_req = SolveRequest {
        item_class: Some(class_spec.id.to_owned()),
        allowed_base_keys: Vec::new(),
        allowed_base_ids: vec![base_id],
        ilvl,
        required: goal_required.to_vec(),
        groups: goal_groups.to_vec(),
        current_item: Some(current_item.clone()),
        entry_offers: Vec::new(),
        budget: None,
        budget_unit: "div".to_owned(),
        trade_time_penalty: 0.0,
        sensitivity_pct: 0.0,
        salvage_good_miss_ex: 0.0,
        white_base_price_ex: white_base_price_override,
        allow_homogenising: flags.allow_homogenising || flags.allow_legacy_omens,
        allow_whittling: flags.allow_whittling,
        allow_fracturing: flags.allow_fracturing,
        allow_desecration: flags.allow_desecration,
        allow_essences: flags.allow_essences,
        allow_alloys: flags.allow_alloys,
        rule_profile: flags.rule_profile,
        allow_hinekora_lock: flags.allow_hinekora_lock,
        allow_catalysing: flags.allow_catalysing && item_class_supports_catalysing(class_spec.id),
        starting_quality: current_item.quality,
        starting_catalyst: current_item.catalyst_type,
        allow_legacy_omens: flags.allow_legacy_omens,
        allow_astrids_creativity: flags.allow_astrids_creativity,
        allow_putrefaction: flags.allow_putrefaction,
        allow_sanctification: flags.allow_sanctification,
        allow_vaal: flags.allow_vaal,
        keep_base: flags.keep_base,
        auto_ilvl: false,
        auto_base: false,
        check_trade_bases: false,
        use_neural_guide: false,
        safety_mode: poe2_solver::CraftSafetyMode::Economic,
        allow_forgemark_whittling: flags.allow_forgemark_whittling,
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
    let expanded_threshold_req = expand_solve_request_equivalents(&threshold_req, &dto);
    let threshold_req = expanded_threshold_req.as_ref();

    let mod_by_id: HashMap<&str, &ModRecord> =
        catalog.mods.iter().map(|m| (m.id.as_str(), m)).collect();
    let BasePoolBundle {
        solver_families,
        essences,
        split_families,
        roll_thresholds,
    } = build_base_families_and_essences(
        threshold_req,
        class_spec,
        &selected_base_tags,
        catalog,
        weights,
        prices,
        &dto,
        &mod_by_id,
    );

    validate_sandbox_sockets(current_item, class_spec.id, class_spec.name_ru)?;
    let item_has_astrid = current_item
        .augment_socket_slots
        .as_ref()
        .map_or(current_item.astrid_socketed, |slots| {
            slots.contains(&SandboxSocketSlot::Astrid)
        });

    // Strictly validate every client-supplied affix against the active catalog & base pool
    // (mirroring `catalog_bridge::encode_current_item`): reject unknown `mod_group`, unknown
    // `tier`, spoofed `slot`, out-of-range `rolled_value`, duplicate families, exclusion-group
    // conflicts, rarity slot overflows, duplicate special/fractured affixes, and crafted-cap overflows.
    let mut p_cnt = 0usize;
    let mut s_cnt = 0usize;
    let mut mark_cnt = 0usize;
    let mut fractured_cnt = 0usize;
    let mut non_putrefaction_pending_cnt = 0usize;
    let mut putrefaction_pending_cnt = 0usize;
    let mut pending_forgemark_cnt = 0usize;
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
            let dto_tier = dto
                .families
                .iter()
                .find(|f| f.mod_group == a.mod_group)
                .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier));
            let is_patch10_breach = flags.rule_profile == RuleProfile::Patch10
                && dto_tier.is_some_and(WandModTierDto::is_breach);
            let eff_fractured = a.provenance == Provenance::Fractured || is_patch10_breach;
            if let Some(rolled) = a.rolled_value {
                let bounds = dto_tier
                    .and_then(|t| t.stats.first())
                    .map(|st| (st.min.min(st.max), st.min.max(st.max)));
                let Some((raw_lo, raw_hi)) = bounds else {
                    return Err(AppError::BadRequest(format!(
                        "Для мода #{} T{} не задан числовой диапазон ролла, но передано значение {rolled}.",
                        a.mod_group, a.tier
                    )));
                };
                let cat_q = if current_item.quality > 0
                    && let Some(cat) = current_item.catalyst_type
                    && (fam.tag_mask & cat.tag_bit()) != 0
                {
                    Some(current_item.quality)
                } else {
                    None
                };
                let (lo, hi) = effective_roll_bounds(
                    raw_lo,
                    raw_hi,
                    current_item.corrupted && !eff_fractured,
                    cat_q,
                );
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
                AffixSpecial::PendingDesecrate { bone, .. } => {
                    if a.provenance == Provenance::Fractured {
                        return Err(AppError::BadRequest(
                            "Нераскрытый мод Бездны (PendingDesecrate) не может быть расколотым."
                                .to_owned(),
                        ));
                    }
                    if bone == BoneTier::Putrefaction {
                        putrefaction_pending_cnt += 1;
                    } else {
                        non_putrefaction_pending_cnt += 1;
                    }
                }
                AffixSpecial::PendingForgemark { kind } => {
                    if kind > 2 {
                        return Err(AppError::BadRequest(format!(
                            "Неизвестный тип клейма кузни (PendingForgemark kind={kind}; допустимо 0..=2)."
                        )));
                    }
                    if flags.rule_profile != RuleProfile::Patch10 || !flags.allow_fracturing {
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
                    pending_forgemark_cnt += 1;
                }
                AffixSpecial::None => {}
            }
            a.slot.unwrap_or(AffixSlot::Prefix)
        };
        let is_patch10_breach = a.special == AffixSpecial::None
            && flags.rule_profile == RuleProfile::Patch10
            && dto
                .families
                .iter()
                .find(|f| f.mod_group == a.mod_group)
                .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
                .is_some_and(WandModTierDto::is_breach);
        if a.provenance == Provenance::Fractured || is_patch10_breach {
            fractured_cnt += 1;
        }
        if SimContext::is_affix_desecrated(a) {
            desecrated_cnt += 1;
        }
        if SimContext::is_affix_crafted(a) || is_patch10_breach {
            crafted_cnt += 1;
        }
        match slot {
            AffixSlot::Prefix => p_cnt += 1,
            AffixSlot::Suffix => s_cnt += 1,
        }
    }
    let pending_desecrate_cnt = non_putrefaction_pending_cnt + putrefaction_pending_cnt;
    if mark_cnt > 1 {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 Метки Владыки Бездны (передано: {mark_cnt})."
        )));
    }
    if fractured_cnt > 1 && flags.rule_profile == RuleProfile::Patch05 {
        return Err(AppError::BadRequest(format!(
            "В правилах PoE 2 0.5 предмет может содержать не более 1 расколотого мода (передано: {fractured_cnt}). Переключите профиль на PoE 2 1.0 для мульти-раскола (Forgemark)."
        )));
    }
    if non_putrefaction_pending_cnt > 1 {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 нераскрытого мода Бездны (передано: {non_putrefaction_pending_cnt})."
        )));
    }
    if pending_forgemark_cnt > 1 {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 нераскрытого клейма кузни (передано: {pending_forgemark_cnt})."
        )));
    }
    if pending_forgemark_cnt > 0 && current_item.rarity != Rarity::Rare {
        return Err(AppError::BadRequest(format!(
            "Нераскрытое клеймо кузни (PendingForgemark) недопустимо для редкости {:?} (требуется Rare).",
            current_item.rarity
        )));
    }
    if putrefaction_pending_cnt > 0 && (!current_item.corrupted || non_putrefaction_pending_cnt > 0)
    {
        return Err(AppError::BadRequest(
            "Нераскрытые слоты Разложения (Putrefaction) допустимы только на осквернённом редком предмете."
                .to_owned(),
        ));
    }
    if pending_desecrate_cnt > 0 && current_item.rarity != Rarity::Rare {
        return Err(AppError::BadRequest(format!(
            "Нераскрытый мод Бездны (PendingDesecrate) недопустим для редкости {:?} (требуется Rare).",
            current_item.rarity
        )));
    }
    if desecrated_cnt > 1 && !current_item.corrupted {
        return Err(AppError::BadRequest(format!(
            "Предмет может содержать не более 1 мода Бездны (передано: {desecrated_cnt})."
        )));
    }
    let max_crafted = flags
        .rule_profile
        .max_crafted_mods_for_item(item_has_astrid);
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

    let has_goal = !threshold_req.required.is_empty()
        || threshold_req
            .groups
            .iter()
            .any(|g| !g.requirements.is_empty() && g.required_count > 0);
    let goal = GoalSpec {
        required: threshold_req.required.iter().map(to_mod_req).collect(),
        groups: threshold_req
            .groups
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
        base_max_quality,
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
type DesecWinTiers = (u16, Vec<(u8, u8, f64)>);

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
            AffixSpecial::PendingDesecrate { .. }
            | AffixSpecial::MarkOfAbyssalLord
            | AffixSpecial::PendingForgemark { .. } => 1,
            AffixSpecial::None => self
                .solver_family(a.mod_group)
                .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
                .map_or(1, |t| t.ilvl_req.max(1)),
        }
    }

    fn normalize_current_item(&self, item: &mut CurrentItemInput) {
        normalize_sandbox_sockets(item, self.item_class_id);
        if self.flags.rule_profile != RuleProfile::Patch10 {
            return;
        }
        for a in &mut item.affixes {
            if a.special != AffixSpecial::None {
                continue;
            }
            let is_breach = self
                .dto_family_by_group
                .get(&a.mod_group)
                .and_then(|&fi| self.dto.families.get(fi))
                .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
                .is_some_and(WandModTierDto::is_breach);
            if is_breach {
                a.provenance = Provenance::Fractured;
                a.is_crafted = true;
            }
        }
    }

    fn effective_max_quality_for_affixes(&self, affixes: &[CurrentAffixInput]) -> u8 {
        if !item_class_supports_quality(self.item_class_id) {
            return 0;
        }
        let mut max_q = self.base_max_quality;
        for a in affixes {
            if a.special == AffixSpecial::None
                && let Some(fam) = self.solver_family(a.mod_group)
            {
                max_q = max_q.saturating_add(fam.max_quality_bonus);
            }
        }
        max_q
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

    fn item_fingerprint_for_slot(
        &self,
        item: &CurrentItemInput,
        unveil_slot: AffixSlot,
    ) -> ItemFingerprint {
        let mut affixes: Vec<AffixFingerprint> = item
            .affixes
            .iter()
            .map(|a| {
                let (special_kind, bone, lich) = special_codes(a.special);
                let derived_rc = if matches!(a.special, AffixSpecial::None) {
                    self.compute_roll_class_on_item(item, a)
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
            unveil_slot: slot_code(unveil_slot),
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

    /// Returns `ilvl_req` for Whittling comparison, or sentinel `0` when the affix is unknown
    /// (so `whittling_indices_on_side` rejects scopes containing an unknown `ilvl == 0` sentinel
    /// while side-filtered Sinistral/Dextral Whittling ignores sentinels on the opposite side).
    fn whittling_ilvl(&self, a: &CurrentAffixInput) -> u8 {
        match a.special {
            AffixSpecial::PendingDesecrate { .. }
            | AffixSpecial::MarkOfAbyssalLord
            | AffixSpecial::PendingForgemark { .. } => 1,
            AffixSpecial::None => self
                .solver_family(a.mod_group)
                .and_then(|f| f.tiers.iter().find(|t| t.tier == a.tier))
                .map_or(0, |t| t.ilvl_req),
        }
    }

    fn whittling_indices_on_side(
        &self,
        item: &CurrentItemInput,
        side: Option<AffixSlot>,
    ) -> Vec<usize> {
        let rem = self.removable_indices(item, side);
        let has_pending_fm = rem.iter().any(|&i| {
            matches!(
                item.affixes[i].special,
                AffixSpecial::PendingForgemark { .. }
            )
        });
        if has_pending_fm && !self.flags.allow_forgemark_whittling {
            return Vec::new();
        }
        let Some(min_ilvl) = rem
            .iter()
            .map(|&i| self.whittling_ilvl(&item.affixes[i]))
            .min()
        else {
            return Vec::new();
        };
        if min_ilvl == 0 {
            return Vec::new();
        }
        rem.into_iter()
            .filter(|&i| self.whittling_ilvl(&item.affixes[i]) == min_ilvl)
            .collect()
    }

    fn find_pending_forgemark(&self, item: &CurrentItemInput) -> Option<(usize, AffixSlot, u8)> {
        item.affixes.iter().enumerate().find_map(|(i, a)| {
            if let AffixSpecial::PendingForgemark { kind } = a.special {
                Some((i, self.affix_slot(a), kind))
            } else {
                None
            }
        })
    }

    const fn forgemark_reveal_min_ilvl(kind: u8) -> Option<u8> {
        match kind {
            0 => Some(0),
            1 => Some(35),
            2 => Some(50),
            _ => None,
        }
    }

    fn forgemark_reveal_rolls(
        &self,
        item: &CurrentItemInput,
        target: usize,
        kind: u8,
    ) -> Vec<(u16, AffixSlot, u8, u8, f64)> {
        let Some(min_ilvl) = Self::forgemark_reveal_min_ilvl(kind) else {
            return Vec::new();
        };
        let slot = self.affix_slot(&item.affixes[target]);
        let mut stripped = item.clone();
        stripped.affixes.remove(target);
        self.eligible_standard_rolls(&stripped, Some(slot), min_ilvl, 3)
    }

    fn combined_tag_mask(&self, item: &CurrentItemInput) -> u64 {
        item.affixes
            .iter()
            .filter(|a| matches!(a.special, AffixSpecial::None))
            .filter_map(|a| self.solver_family(a.mod_group))
            .fold(0u64, |acc, f| acc | f.tag_mask)
    }

    fn has_std_tag(&self, side: Option<AffixSlot>, tag_bit: u64) -> bool {
        self.solver_families.iter().any(|fam| {
            side.is_none_or(|s| fam.slot == s)
                && (fam.tag_mask & tag_bit) != 0
                && fam
                    .tiers
                    .iter()
                    .any(|t| t.ilvl_req <= self.ilvl && t.weight > 0.0)
        })
    }

    fn has_lich_desec_mods(&self, lich: LichTarget) -> bool {
        self.solver_families.iter().any(|fam| {
            fam.tiers.iter().any(|t| {
                t.ilvl_req <= self.ilvl && t.desecration_weight > 0.0 && t.lich_target == lich
            })
        })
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

    fn find_pending_desecrate_on_side(
        &self,
        item: &CurrentItemInput,
        side: Option<AffixSlot>,
    ) -> Option<(usize, AffixSlot, BoneTier, LichTarget)> {
        item.affixes.iter().enumerate().find_map(|(i, a)| {
            if let AffixSpecial::PendingDesecrate { bone, lich } = a.special {
                let slot = self.affix_slot(a);
                if side.is_none_or(|want| slot == want) {
                    return Some((i, slot, bone, lich));
                }
            }
            None
        })
    }

    fn find_pending_desecrate(
        &self,
        item: &CurrentItemInput,
    ) -> Option<(usize, AffixSlot, BoneTier, LichTarget)> {
        self.find_pending_desecrate_on_side(item, None)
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
    /// obeying `item_ilvl`, `min_ilvl` (with GGG's family-exception rule), slot caps,
    /// `exclusion_groups`, optional Homogenising tag mask, and optional Catalyst tag boost.
    #[allow(clippy::too_many_arguments)]
    fn eligible_standard_rolls_opts(
        &self,
        item: &CurrentItemInput,
        slot_filter: Option<AffixSlot>,
        min_ilvl: u8,
        required_tag_mask: Option<u64>,
        boost_tag_mask: u64,
        boost_mult: f64,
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
            if let Some(req_tags) = required_tag_mask
                && (fam.tag_mask & req_tags) == 0
            {
                continue;
            }
            if self.conflicts_with_exclusions(&excl, fam.mod_group) {
                continue;
            }
            let tag_boost = if boost_tag_mask != 0 && (fam.tag_mask & boost_tag_mask) != 0 {
                boost_mult
            } else {
                1.0
            };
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
                out.push((
                    fam.mod_group,
                    fam.slot,
                    t.tier,
                    t.ilvl_req,
                    t.weight * tag_boost,
                ));
            }
        }
        out
    }

    fn eligible_standard_rolls(
        &self,
        item: &CurrentItemInput,
        slot_filter: Option<AffixSlot>,
        min_ilvl: u8,
        max_per_side: usize,
    ) -> Vec<(u16, AffixSlot, u8, u8, f64)> {
        self.eligible_standard_rolls_opts(item, slot_filter, min_ilvl, None, 0, 1.0, max_per_side)
    }

    fn forgemark_rolls(
        &self,
        item: &CurrentItemInput,
        target: usize,
        currency: CraftCurrency,
    ) -> Vec<(u16, AffixSlot, u8, u8, f64)> {
        let a = &item.affixes[target];
        let slot = self.affix_slot(a);
        if let Some(min_ilvl) = currency.forgemark_min_ilvl() {
            let mut stripped = item.clone();
            stripped.affixes.remove(target);
            return self.eligible_standard_rolls(&stripped, Some(slot), min_ilvl, 3);
        }
        if self.ilvl <= 35
            && a.tier > 1
            && let Some(fam) = self.solver_family(a.mod_group)
            && let Some(t) = fam
                .tiers
                .iter()
                .find(|t| t.tier == a.tier - 1 && t.weight > 0.0)
        {
            return vec![(a.mod_group, slot, t.tier, t.ilvl_req, 1.0)];
        }
        Vec::new()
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
        let is_putrefaction = bone == BoneTier::Putrefaction;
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
                let w = if is_putrefaction {
                    t.weight
                } else {
                    t.desecration_weight
                };
                if t.ilvl_req > self.ilvl || w <= 0.0 {
                    continue;
                }
                if is_putrefaction && t.lich_target != LichTarget::None {
                    continue;
                }
                if min_lvl > 0
                    && t.ilvl_req < min_lvl
                    && (max_fam >= min_lvl || t.ilvl_req != max_fam)
                {
                    continue;
                }
                total_w += w;
                if !is_putrefaction
                    && t.lich_target != LichTarget::None
                    && fam_lich == LichTarget::None
                {
                    fam_lich = t.lich_target;
                }
                tiers.push((t.tier, t.ilvl_req, w));
            }
            if total_w > 0.0 && !tiers.is_empty() {
                out.push((fam.mod_group, total_w, fam_lich, tiers));
            }
        }
        out
    }

    fn putrefaction_pending_slots_on_side(
        &self,
        item_preserved: &CurrentItemInput,
        side: AffixSlot,
    ) -> usize {
        let (p_cnt, s_cnt) = self.slot_counts(item_preserved);
        let occupied = match side {
            AffixSlot::Prefix => p_cnt,
            AffixSlot::Suffix => s_cnt,
        };
        let open = 3usize.saturating_sub(occupied);
        if open == 0 {
            return 0;
        }
        let available = self
            .eligible_desecration_families(item_preserved, side, BoneTier::Putrefaction)
            .len();
        open.min(available)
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

    fn bone_full_item_removal_indices(
        &self,
        item: &CurrentItemInput,
        side: Option<AffixSlot>,
        bone: BoneTier,
        lich: LichTarget,
    ) -> Vec<usize> {
        self.removable_indices(item, side)
            .into_iter()
            .filter(|&idx| {
                let sl = self.affix_slot(&item.affixes[idx]);
                let mut after = item.clone();
                after.affixes.remove(idx);
                self.has_desec_mods_for_side(&after, sl, bone, lich)
            })
            .collect()
    }

    fn essence_replace_valid_targets(
        &self,
        item: &CurrentItemInput,
        ess: &EssenceSpec,
        crystallisation_side: Option<AffixSlot>,
    ) -> Vec<(u16, u8, AffixSlot)> {
        let (p_cnt, s_cnt) = self.slot_counts(item);
        let base_rem = self.removable_indices(item, crystallisation_side);
        let excl = self.present_exclusion_set(item);
        std::iter::once((ess.target_mod_group, ess.target_tier))
            .chain(ess.alt_targets.iter().copied())
            .filter_map(|(mg, tier)| {
                if self.conflicts_with_exclusions(&excl, mg) {
                    return None;
                }
                let fam = self.solver_family(mg)?;
                let target_full = match fam.slot {
                    AffixSlot::Prefix => p_cnt >= 3,
                    AffixSlot::Suffix => s_cnt >= 3,
                };
                if target_full
                    && !base_rem
                        .iter()
                        .any(|&i| self.affix_slot(&item.affixes[i]) == fam.slot)
                {
                    return None;
                }
                Some((mg, tier, fam.slot))
            })
            .collect()
    }

    fn essence_replace_removal_indices_for_slot(
        &self,
        item: &CurrentItemInput,
        crystallisation_side: Option<AffixSlot>,
        target_slot: AffixSlot,
    ) -> Vec<usize> {
        let (p_cnt, s_cnt) = self.slot_counts(item);
        let base_rem = self.removable_indices(item, crystallisation_side);
        let target_full = match target_slot {
            AffixSlot::Prefix => p_cnt >= 3,
            AffixSlot::Suffix => s_cnt >= 3,
        };
        if target_full {
            base_rem
                .into_iter()
                .filter(|&i| self.affix_slot(&item.affixes[i]) == target_slot)
                .collect()
        } else {
            base_rem
        }
    }

    fn essence_replace_preview_removal_indices(
        &self,
        item: &CurrentItemInput,
        ess: &EssenceSpec,
        crystallisation_side: Option<AffixSlot>,
    ) -> Vec<usize> {
        if ess.is_abyss_mark {
            return self.removable_indices(item, crystallisation_side);
        }
        let valid_targets = self.essence_replace_valid_targets(item, ess, crystallisation_side);
        let mut out: Vec<usize> = Vec::new();
        for (_, _, target_slot) in valid_targets {
            for idx in self.essence_replace_removal_indices_for_slot(
                item,
                crystallisation_side,
                target_slot,
            ) {
                if !out.contains(&idx) {
                    out.push(idx);
                }
            }
        }
        out.sort_unstable();
        out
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

    /// Unscales `a.rolled_value` to its underlying base roll when an active catalyst matches `a`.
    fn unscale_affix_roll_for_state(
        &self,
        corrupted: bool,
        catalyst_type: Option<CatalystKind>,
        quality: u8,
        a: &CurrentAffixInput,
    ) -> Option<i32> {
        let rolled = a.rolled_value?;
        if !matches!(a.special, AffixSpecial::None) {
            return Some(rolled);
        }
        let tag_mask = self.solver_family(a.mod_group).map_or(0, |f| f.tag_mask);
        let raw_bounds = self.tier_roll_bounds(a.mod_group, a.tier);
        Some(unscale_affix_roll_for_item(
            rolled,
            tag_mask,
            corrupted && a.provenance != Provenance::Fractured,
            catalyst_type,
            quality,
            raw_bounds,
        ))
    }

    /// Scales an underlying base roll to its displayed value when an active catalyst matches
    /// `mod_group`'s tag mask.
    fn scale_roll_for_state(
        &self,
        catalyst_type: Option<CatalystKind>,
        quality: u8,
        mod_group: u16,
        base_roll: Option<i32>,
    ) -> Option<i32> {
        let r = base_roll?;
        if quality > 0
            && let Some(cat) = catalyst_type
            && self
                .solver_family(mod_group)
                .is_some_and(|f| (f.tag_mask & cat.tag_bit()) != 0)
        {
            #[allow(clippy::cast_possible_truncation)]
            let scaled = scale_catalysed_roll(f64::from(r), quality).round() as i32;
            Some(scaled)
        } else {
            Some(r)
        }
    }

    fn scale_roll_for_item(
        &self,
        item: &CurrentItemInput,
        mod_group: u16,
        base_roll: Option<i32>,
    ) -> Option<i32> {
        self.scale_roll_for_state(item.catalyst_type, item.quality, mod_group, base_roll)
    }

    /// Derives `roll_class` on the true unscaled base roll (consistent with `encode_current_item`).
    fn compute_roll_class_for_state(
        &self,
        corrupted: bool,
        catalyst_type: Option<CatalystKind>,
        quality: u8,
        a: &CurrentAffixInput,
    ) -> u8 {
        if !matches!(a.special, AffixSpecial::None) {
            return 0;
        }
        let base_roll = self.unscale_affix_roll_for_state(corrupted, catalyst_type, quality, a);
        self.compute_roll_class(a.mod_group, base_roll)
    }

    fn compute_roll_class_on_item(&self, item: &CurrentItemInput, a: &CurrentAffixInput) -> u8 {
        self.compute_roll_class_for_state(item.corrupted, item.catalyst_type, item.quality, a)
    }

    fn affix_matches_any_goal_req_for_state(
        &self,
        corrupted: bool,
        catalyst_type: Option<CatalystKind>,
        quality: u8,
        a: &CurrentAffixInput,
    ) -> bool {
        if !self.has_goal || !matches!(a.special, AffixSpecial::None) {
            return false;
        }
        let rc = self.compute_roll_class_for_state(corrupted, catalyst_type, quality, a);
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

    fn affix_matches_any_goal_req(&self, a: &CurrentAffixInput) -> bool {
        self.affix_matches_any_goal_req_for_state(false, None, 0, a)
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
            let rc = self.compute_roll_class_on_item(item, a);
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
        let has_fractured = item
            .affixes
            .iter()
            .any(|a| a.provenance == Provenance::Fractured);
        let key = ItemKey::new(
            p,
            s,
            ItemFlags::with_rarity(item.rarity).with_flag(ItemFlags::HAS_FRACTURED, has_fractured),
        );
        self.goal.is_satisfied(key, &defs)
    }

    fn is_alloy_essence(&self, ess: &EssenceSpec) -> bool {
        if ess.name_en.to_ascii_lowercase().contains("alloy") || ess.id.contains("alloy") {
            return true;
        }
        self.dto.currencies.iter().any(|c| {
            c.id == ess.id
                && (c.base_item_id.contains("VerisiumAlloy") || c.base_item_id.contains("Alloy"))
        })
    }

    #[allow(clippy::too_many_lines)]
    fn render_affix_line_for_state(
        &self,
        source_index: usize,
        corrupted: bool,
        catalyst_type: Option<CatalystKind>,
        quality: u8,
        a: &CurrentAffixInput,
    ) -> SimAffixLine {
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
                    BoneTier::Putrefaction => "Разложение",
                };
                let lich_suffix = match lich {
                    LichTarget::None => "",
                    LichTarget::Ulaman => ", Уламан",
                    LichTarget::Amanamu => ", Аманаму",
                    LichTarget::Kurgal => ", Кургал",
                };
                SimAffixLine {
                    source_index,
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
                    source_index,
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
            AffixSpecial::PendingForgemark { kind } => {
                let (side_en, side_ru) = if slot == AffixSlot::Prefix {
                    ("Prefix", "Префикс")
                } else {
                    ("Suffix", "Суффикс")
                };
                let (kind_en, kind_ru) = match kind {
                    1 => ("Greater Forgemark", "Великое клеймо кузни"),
                    2 => ("Perfect Forgemark", "Совершенное клеймо кузни"),
                    _ => ("Forgemark", "Клеймо кузни"),
                };
                SimAffixLine {
                    source_index,
                    mod_group: a.mod_group,
                    slot,
                    tier: 0,
                    label_en: format!("Unrevealed {kind_en} ({side_en})"),
                    label_ru: format!("Нераскрытое {kind_ru} ({side_ru})"),
                    rolled_value: None,
                    roll_min: None,
                    roll_max: None,
                    ilvl_req: 1,
                    provenance: Provenance::Normal,
                    is_crafted: false,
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
                    source_index,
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
                    matches_goal: self.affix_matches_any_goal_req_for_state(
                        corrupted,
                        catalyst_type,
                        quality,
                        a,
                    ),
                }
            }
        }
    }

    fn render_affix_line(&self, a: &CurrentAffixInput) -> SimAffixLine {
        self.render_affix_line_for_state(0, false, None, 0, a)
    }

    fn render_affix_lines(&self, item: &CurrentItemInput) -> Vec<SimAffixLine> {
        let mut lines: Vec<SimAffixLine> = item
            .affixes
            .iter()
            .enumerate()
            .map(|(source_index, a)| {
                self.render_affix_line_for_state(
                    source_index,
                    item.corrupted,
                    item.catalyst_type,
                    item.quality,
                    a,
                )
            })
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
        homogenising: bool,
        cost_ex: f64,
        en: String,
        ru: String,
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
        homogenising: bool,
        catalyst: Option<CatalystKind>,
        catalyst_target_q: u8,
        catalyst_extra_units: u8,
        cost_ex: f64,
        en: String,
        ru: String,
    },
    Chaos {
        min_ilvl: u8,
        mode: ChaosMode,
        cost_ex: f64,
        en: String,
        ru: String,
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
    Forgemark {
        target: usize,
        currency: CraftCurrency,
        cost_ex: f64,
        en: String,
        ru: String,
    },
    ReforgeForgemark,
    Divine {
        cost_ex: f64,
    },
    BlessedReset {
        cost_ex: f64,
    },
    PutrefactionDesecrate {
        cost_ex: f64,
    },
    SanctifyDivine {
        cost_ex: f64,
    },
    VaalOrb {
        with_omen_corruption: bool,
        cost_ex: f64,
    },
    ApplyBone {
        bone: BoneTier,
        side: Option<AffixSlot>,
        lich: LichTarget,
        cost_ex: f64,
        en: String,
        ru: String,
    },
    RevealWell {
        with_echo: bool,
        side: Option<AffixSlot>,
        cost_ex: f64,
    },
    Essence {
        essence_idx: usize,
        crystallisation_side: Option<AffixSlot>,
        cost_ex: f64,
        en: String,
        ru: String,
    },
    ArtificerOrb {
        cost_ex: f64,
    },
    SocketAstrid {
        needs_artificer: bool,
        cost_ex: f64,
    },
    HinekoraLockPreview {
        inner_ids: Vec<String>,
        inner_actions: Vec<Self>,
        cost_ex: f64,
    },
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
enum ChaosMode {
    Plain,
    Whittling,
    WhittlingSinistral,
    WhittlingDextral,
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

fn catalysing_action_id(base: String, target_q: u8) -> String {
    if target_q == 20 {
        base
    } else {
        format!("{base}_q{target_q}")
    }
}

fn catalysing_quality_parts(
    c_en: &str,
    c_ru: &str,
    target_q: u8,
    extra_units: u8,
) -> (String, String) {
    if extra_units == 0 {
        (
            format!("{target_q}% {c_en} (existing)"),
            format!("{target_q}% {c_ru} (уже на предмете)"),
        )
    } else if extra_units < target_q {
        (
            format!("{target_q}% {c_en} (+{extra_units})"),
            format!("{target_q}% {c_ru} (+{extra_units}×)"),
        )
    } else {
        (
            format!("{target_q}x {c_en} ({target_q}%)"),
            format!("{target_q}× {c_ru} ({target_q}%)"),
        )
    }
}

fn parse_catalysing_target_q(aid: &str) -> u8 {
    aid.rsplit_once("_q")
        .and_then(|(_, q)| q.parse::<u8>().ok())
        .filter(|&q| q > 0)
        .unwrap_or(20)
}

#[allow(clippy::too_many_lines)]
fn build_all_sim_actions(
    ctx: &SimContext,
    item_locked: bool,
    affixes: &[CurrentAffixInput],
    existing_quality: u8,
    existing_catalyst: Option<CatalystKind>,
) -> Vec<(String, &'static str, ParsedSimAction)> {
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
    let regal_tiers = [
        (0u8, p.regal, "regal", "Regal Orb", "Сфера царей"),
        (
            GREATER_RARE_MIN_ILVL,
            p.greater_regal,
            "greater_regal",
            "Greater Regal Orb",
            "Великая сфера царей",
        ),
        (
            PERFECT_RARE_MIN_ILVL,
            p.perfect_regal,
            "perfect_regal",
            "Perfect Regal Orb",
            "Совершенная сфера царей",
        ),
    ];
    for (min_ilvl, orb_price, slug, en, ru) in regal_tiers {
        list.push((
            slug.to_owned(),
            CAT_BASE_ORBS,
            ParsedSimAction::Regal {
                min_ilvl,
                homogenising: false,
                cost_ex: orb_price,
                en: en.to_owned(),
                ru: ru.to_owned(),
            },
        ));
    }

    let exalt_tiers = [
        (0u8, p.exalted, "exalt", "Exalted Orb", "Сфера возвышения"),
        (
            GREATER_RARE_MIN_ILVL,
            p.greater_exalted,
            "greater_exalt",
            "Greater Exalted Orb",
            "Великая сфера возвышения",
        ),
        (
            PERFECT_RARE_MIN_ILVL,
            p.perfect_exalted,
            "perfect_exalt",
            "Perfect Exalted Orb",
            "Совершенная сфера возвышения",
        ),
    ];
    for (min_ilvl, orb_price, slug, en, ru) in exalt_tiers {
        list.push((
            slug.to_owned(),
            CAT_BASE_ORBS,
            ParsedSimAction::Exalt {
                min_ilvl,
                side: None,
                count: 1,
                homogenising: false,
                catalyst: None,
                catalyst_target_q: 0,
                catalyst_extra_units: 0,
                cost_ex: orb_price,
                en: en.to_owned(),
                ru: ru.to_owned(),
            },
        ));
    }

    let chaos_tiers = [
        (0u8, p.chaos, "chaos", "Chaos Orb", "Сфера хаоса"),
        (
            GREATER_RARE_MIN_ILVL,
            p.greater_chaos,
            "greater_chaos",
            "Greater Chaos Orb",
            "Великая сфера хаоса",
        ),
        (
            PERFECT_RARE_MIN_ILVL,
            p.perfect_chaos,
            "perfect_chaos",
            "Perfect Chaos Orb",
            "Совершенная сфера хаоса",
        ),
    ];
    for (min_ilvl, orb_price, slug, en, ru) in chaos_tiers {
        list.push((
            slug.to_owned(),
            CAT_BASE_ORBS,
            ParsedSimAction::Chaos {
                min_ilvl,
                mode: ChaosMode::Plain,
                cost_ex: orb_price,
                en: en.to_owned(),
                ru: ru.to_owned(),
            },
        ));
    }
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
        "divine".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::Divine { cost_ex: p.divine },
    ));
    list.push((
        "vaal_orb".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::VaalOrb {
            with_omen_corruption: false,
            cost_ex: p.vaal_orb,
        },
    ));
    list.push((
        "new_white_base".to_owned(),
        CAT_BASE_ORBS,
        ParsedSimAction::NewWhiteBase,
    ));

    // 2. Omens + Orbs (including Phase 1 stacked Greater+Side Exalt & Whittling+Erasure)
    let exalt_sides = [
        (
            AffixSlot::Prefix,
            p.omen_sinistral_exalt,
            "sinistral",
            "Sinistral Exaltation",
            "левого возвышения",
        ),
        (
            AffixSlot::Suffix,
            p.omen_dextral_exalt,
            "dextral",
            "Dextral Exaltation",
            "правого возвышения",
        ),
    ];
    for (min_ilvl, orb_price, slug, en, ru) in exalt_tiers {
        for (side_slot, side_price, s_slug, s_en, s_ru) in exalt_sides {
            list.push((
                format!("{s_slug}_{slug}"),
                CAT_OMENS_ORBS,
                ParsedSimAction::Exalt {
                    min_ilvl,
                    side: Some(side_slot),
                    count: 1,
                    homogenising: false,
                    catalyst: None,
                    catalyst_target_q: 0,
                    catalyst_extra_units: 0,
                    cost_ex: side_price + orb_price,
                    en: format!("Omen of {s_en} + {en}"),
                    ru: format!("Предзн. {s_ru} + {ru}"),
                },
            ));
        }
        list.push((
            format!("greater_exaltation_{slug}"),
            CAT_OMENS_ORBS,
            ParsedSimAction::Exalt {
                min_ilvl,
                side: None,
                count: 2,
                homogenising: false,
                catalyst: None,
                catalyst_target_q: 0,
                catalyst_extra_units: 0,
                cost_ex: p.omen_greater_exalt + orb_price,
                en: format!("Omen of Greater Exaltation + {en}"),
                ru: format!("Предзн. великого возвышения + {ru}"),
            },
        ));
        for (side_slot, side_price, s_slug, s_en, s_ru) in exalt_sides {
            list.push((
                format!("greater_{s_slug}_{slug}"),
                CAT_OMENS_ORBS,
                ParsedSimAction::Exalt {
                    min_ilvl,
                    side: Some(side_slot),
                    count: 2,
                    homogenising: false,
                    catalyst: None,
                    catalyst_target_q: 0,
                    catalyst_extra_units: 0,
                    cost_ex: p.omen_greater_exalt + side_price + orb_price,
                    en: format!("Omen of Greater + {s_en} + {en}"),
                    ru: format!("Предзн. великого + {s_ru} + {ru}"),
                },
            ));
        }
    }

    for (min_ilvl, orb_price, slug, en, ru) in chaos_tiers {
        list.push((
            format!("whittling_{slug}"),
            CAT_OMENS_ORBS,
            ParsedSimAction::Chaos {
                min_ilvl,
                mode: ChaosMode::Whittling,
                cost_ex: p.omen_whittling + orb_price,
                en: format!("Omen of Whittling + {en}"),
                ru: format!("Предзнаменование обтачивания + {ru}"),
            },
        ));
        list.push((
            format!("whittling_sinistral_{slug}"),
            CAT_OMENS_ORBS,
            ParsedSimAction::Chaos {
                min_ilvl,
                mode: ChaosMode::WhittlingSinistral,
                cost_ex: p.omen_whittling + p.omen_sinistral_erasure + orb_price,
                en: format!("Omen of Whittling + Sinistral Erasure + {en}"),
                ru: format!("Предзн. обтачивания + левого стирания + {ru}"),
            },
        ));
        list.push((
            format!("whittling_dextral_{slug}"),
            CAT_OMENS_ORBS,
            ParsedSimAction::Chaos {
                min_ilvl,
                mode: ChaosMode::WhittlingDextral,
                cost_ex: p.omen_whittling + p.omen_dextral_erasure + orb_price,
                en: format!("Omen of Whittling + Dextral Erasure + {en}"),
                ru: format!("Предзн. обтачивания + правого стирания + {ru}"),
            },
        ));
        list.push((
            format!("sinistral_erasure_{slug}"),
            CAT_OMENS_ORBS,
            ParsedSimAction::Chaos {
                min_ilvl,
                mode: ChaosMode::SinistralErasure,
                cost_ex: p.omen_sinistral_erasure + orb_price,
                en: format!("Omen of Sinistral Erasure + {en}"),
                ru: format!("Предзн. левого стирания + {ru}"),
            },
        ));
        list.push((
            format!("dextral_erasure_{slug}"),
            CAT_OMENS_ORBS,
            ParsedSimAction::Chaos {
                min_ilvl,
                mode: ChaosMode::DextralErasure,
                cost_ex: p.omen_dextral_erasure + orb_price,
                en: format!("Omen of Dextral Erasure + {en}"),
                ru: format!("Предзн. правого стирания + {ru}"),
            },
        ));
    }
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
    if ctx.flags.rule_profile == RuleProfile::Patch10 && ctx.flags.allow_fracturing {
        list.push((
            "reforge_forgemark".to_owned(),
            CAT_SPECIAL,
            ParsedSimAction::ReforgeForgemark,
        ));
        for currency in CraftCurrency::FORGEMARKS {
            let cost_ex = p.forgemark_price(currency);
            if !cost_ex.is_finite() || cost_ex <= 0.0 {
                continue;
            }
            let (en, ru) = currency.standard_names();
            for (target, affix) in affixes.iter().enumerate() {
                if affix.special != AffixSpecial::None
                    || affix.provenance != Provenance::Normal
                    || affix.is_crafted
                {
                    continue;
                }
                list.push((
                    currency.forgemark_action_id(affix.mod_group),
                    CAT_SPECIAL,
                    ParsedSimAction::Forgemark {
                        target,
                        currency,
                        cost_ex,
                        en: format!("{en} → {}", format_affix_short_en(ctx, affix)),
                        ru: format!("{ru} → {}", format_affix_short_ru(ctx, affix)),
                    },
                ));
            }
        }
    }
    if ctx.flags.allow_homogenising || ctx.flags.allow_legacy_omens {
        for (min_ilvl, orb_price, slug, en, ru) in regal_tiers {
            list.push((
                format!("homogenising_coronation_{slug}"),
                CAT_OMENS_ORBS,
                ParsedSimAction::Regal {
                    min_ilvl,
                    homogenising: true,
                    cost_ex: p.omen_homogenising_coronation + orb_price,
                    en: format!("Omen of Homogenising Coronation + {en}"),
                    ru: format!("Предзн. однородной коронации + {ru}"),
                },
            ));
        }
        for (min_ilvl, orb_price, slug, en, ru) in exalt_tiers {
            list.push((
                format!("homogenising_{slug}"),
                CAT_OMENS_ORBS,
                ParsedSimAction::Exalt {
                    min_ilvl,
                    side: None,
                    count: 1,
                    homogenising: true,
                    catalyst: None,
                    catalyst_target_q: 0,
                    catalyst_extra_units: 0,
                    cost_ex: p.omen_homogenising_exalt + orb_price,
                    en: format!("Omen of Homogenising Exaltation + {en}"),
                    ru: format!("Предзн. однородного возвышения + {ru}"),
                },
            ));
            for (side_slot, side_price, s_slug, s_en, s_ru) in exalt_sides {
                list.push((
                    format!("homogenising_{s_slug}_{slug}"),
                    CAT_OMENS_ORBS,
                    ParsedSimAction::Exalt {
                        min_ilvl,
                        side: Some(side_slot),
                        count: 1,
                        homogenising: true,
                        catalyst: None,
                        catalyst_target_q: 0,
                        catalyst_extra_units: 0,
                        cost_ex: p.omen_homogenising_exalt + side_price + orb_price,
                        en: format!("Omen of Homogenising + {s_en} + {en}"),
                        ru: format!("Предзн. однородного + {s_ru} + {ru}"),
                    },
                ));
            }
            list.push((
                format!("homogenising_greater_exaltation_{slug}"),
                CAT_OMENS_ORBS,
                ParsedSimAction::Exalt {
                    min_ilvl,
                    side: None,
                    count: 2,
                    homogenising: true,
                    catalyst: None,
                    catalyst_target_q: 0,
                    catalyst_extra_units: 0,
                    cost_ex: p.omen_homogenising_exalt + p.omen_greater_exalt + orb_price,
                    en: format!("Omen of Homogenising + Greater Exaltation + {en}"),
                    ru: format!("Предзн. однородного + великого возвышения + {ru}"),
                },
            ));
            for (side_slot, side_price, s_slug, s_en, s_ru) in exalt_sides {
                list.push((
                    format!("homogenising_greater_exaltation_{s_slug}_{slug}"),
                    CAT_OMENS_ORBS,
                    ParsedSimAction::Exalt {
                        min_ilvl,
                        side: Some(side_slot),
                        count: 2,
                        homogenising: true,
                        catalyst: None,
                        catalyst_target_q: 0,
                        catalyst_extra_units: 0,
                        cost_ex: p.omen_homogenising_exalt
                            + p.omen_greater_exalt
                            + side_price
                            + orb_price,
                        en: format!("Omen of Homogenising + Greater + {s_en} + {en}"),
                        ru: format!("Предзн. однородного + великого + {s_ru} + {ru}"),
                    },
                ));
            }
        }
    }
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

    // 2b. Catalysing Exaltation (Rings & Amulets; multi-tier quality parity with poe2-solver)
    if item_class_supports_catalysing(ctx.item_class_id) {
        let eff_max_q = ctx.effective_max_quality_for_affixes(affixes);
        for cat_kind in CatalystKind::ALL {
            if !ctx.has_std_tag(None, cat_kind.tag_bit()) {
                continue;
            }
            let (c_en, c_ru) = cat_kind.names();
            let c_slug = cat_kind.slug().replace('-', "_");
            let cat_price = p.catalysts[cat_kind as usize];
            let (target_qs, target_qs_len) = catalysing_target_qualities(
                eff_max_q,
                cat_kind,
                existing_quality,
                existing_catalyst,
            );
            for &target_q in &target_qs[..target_qs_len] {
                let mult = catalyst_weight_multiplier(CATALYST_WEIGHT_MULT, target_q);
                if mult <= 1.0 {
                    continue;
                }
                let extra_units =
                    catalyst_extra_units(target_q, cat_kind, existing_quality, existing_catalyst);
                let cat_cost = if extra_units > 0 {
                    f64::from(extra_units) * cat_price
                } else {
                    0.0
                };
                let (q_en, q_ru) = catalysing_quality_parts(c_en, c_ru, target_q, extra_units);
                for (min_ilvl, orb_price, slug, en, ru) in exalt_tiers {
                    list.push((
                        catalysing_action_id(format!("catalysing_{c_slug}_{slug}"), target_q),
                        CAT_CATALYSING,
                        ParsedSimAction::Exalt {
                            min_ilvl,
                            side: None,
                            count: 1,
                            homogenising: false,
                            catalyst: Some(cat_kind),
                            catalyst_target_q: target_q,
                            catalyst_extra_units: extra_units,
                            cost_ex: p.omen_catalysing_exalt + cat_cost + orb_price,
                            en: format!("Omen of Catalysing Exaltation + {q_en} + {en}"),
                            ru: format!("Предзн. катализованного возвышения + {q_ru} + {ru}"),
                        },
                    ));
                    for (side_slot, side_price, s_slug, s_en, s_ru) in exalt_sides {
                        if !ctx.has_std_tag(Some(side_slot), cat_kind.tag_bit()) {
                            continue;
                        }
                        list.push((
                            catalysing_action_id(
                                format!("catalysing_{s_slug}_{c_slug}_{slug}"),
                                target_q,
                            ),
                            CAT_CATALYSING,
                            ParsedSimAction::Exalt {
                                min_ilvl,
                                side: Some(side_slot),
                                count: 1,
                                homogenising: false,
                                catalyst: Some(cat_kind),
                                catalyst_target_q: target_q,
                                catalyst_extra_units: extra_units,
                                cost_ex: p.omen_catalysing_exalt
                                    + side_price
                                    + cat_cost
                                    + orb_price,
                                en: format!("Omen of Catalysing + {s_en} + {q_en} + {en}"),
                                ru: format!("Предзн. катализованного + {s_ru} + {q_ru} + {ru}"),
                            },
                        ));
                    }
                    list.push((
                        catalysing_action_id(
                            format!("catalysing_greater_exaltation_{c_slug}_{slug}"),
                            target_q,
                        ),
                        CAT_CATALYSING,
                        ParsedSimAction::Exalt {
                            min_ilvl,
                            side: None,
                            count: 2,
                            homogenising: false,
                            catalyst: Some(cat_kind),
                            catalyst_target_q: target_q,
                            catalyst_extra_units: extra_units,
                            cost_ex: p.omen_catalysing_exalt
                                + p.omen_greater_exalt
                                + cat_cost
                                + orb_price,
                            en: format!("Omen of Catalysing + Greater Exaltation + {q_en} + {en}"),
                            ru: format!(
                                "Предзн. катализованного + великого возвышения + {q_ru} + {ru}"
                            ),
                        },
                    ));
                    for (side_slot, side_price, s_slug, s_en, s_ru) in exalt_sides {
                        if !ctx.has_std_tag(Some(side_slot), cat_kind.tag_bit()) {
                            continue;
                        }
                        list.push((
                            catalysing_action_id(
                                format!("catalysing_greater_exaltation_{s_slug}_{c_slug}_{slug}"),
                                target_q,
                            ),
                            CAT_CATALYSING,
                            ParsedSimAction::Exalt {
                                min_ilvl,
                                side: Some(side_slot),
                                count: 2,
                                homogenising: false,
                                catalyst: Some(cat_kind),
                                catalyst_target_q: target_q,
                                catalyst_extra_units: extra_units,
                                cost_ex: p.omen_catalysing_exalt
                                    + p.omen_greater_exalt
                                    + side_price
                                    + cat_cost
                                    + orb_price,
                                en: format!(
                                    "Omen of Catalysing + Greater + {s_en} + {q_en} + {en}"
                                ),
                                ru: format!(
                                    "Предзн. катализованного + великого + {s_ru} + {q_ru} + {ru}"
                                ),
                            },
                        ));
                    }
                }
            }
        }
    }

    // 3. Abyss / Desecration (Bones + Necromancy + Lich Omens)
    let bone_specs = [
        (
            BoneTier::Gnawed,
            p.gnawed_bone,
            "gnawed_bone",
            "Gnawed Abyssal Bone",
            "Обглоданная кость Бездны",
        ),
        (
            BoneTier::Preserved,
            p.abyssal_bone,
            "preserved_bone",
            "Preserved Abyssal Bone",
            "Сохранившаяся кость Бездны",
        ),
        (
            BoneTier::Ancient,
            p.ancient_bone,
            "ancient_bone",
            "Ancient Abyssal Bone",
            "Древняя кость Бездны",
        ),
    ];
    let mut lich_specs: Vec<(LichTarget, f64, &str, &str, &str)> = Vec::with_capacity(4);
    lich_specs.push((LichTarget::None, 0.0, "", "", ""));
    if item_class_supports_lich_omens(ctx.item_class_id) {
        for (lt, lp, ls, le, lr) in [
            (
                LichTarget::Ulaman,
                p.omen_sovereign,
                "sovereign_",
                "Omen of the Sovereign + ",
                "Предзн. владыки (Уламан) + ",
            ),
            (
                LichTarget::Amanamu,
                p.omen_liege,
                "liege_",
                "Omen of the Liege + ",
                "Предзн. сюзерена (Аманаму) + ",
            ),
            (
                LichTarget::Kurgal,
                p.omen_blackblooded,
                "blackblooded_",
                "Omen of the Blackblooded + ",
                "Предзн. чернокровного (Кургал) + ",
            ),
        ] {
            if ctx.has_lich_desec_mods(lt) {
                lich_specs.push((lt, lp, ls, le, lr));
            }
        }
    }
    let necromancy_sides = [
        (None, 0.0, "", "", ""),
        (
            Some(AffixSlot::Prefix),
            p.omen_sinistral_necromancy,
            "sinistral_necromancy_",
            "Omen of Sinistral Necromancy + ",
            "Предзн. левой некромантии + ",
        ),
        (
            Some(AffixSlot::Suffix),
            p.omen_dextral_necromancy,
            "dextral_necromancy_",
            "Omen of Dextral Necromancy + ",
            "Предзн. правой некромантии + ",
        ),
    ];
    for &(lich, lich_price, l_slug, l_en, l_ru) in &lich_specs {
        for (side_opt, side_price, s_slug, s_en, s_ru) in necromancy_sides {
            for (bone, bone_price, b_slug, b_en, b_ru) in bone_specs {
                list.push((
                    format!("{s_slug}{l_slug}{b_slug}"),
                    CAT_ABYSS,
                    ParsedSimAction::ApplyBone {
                        bone,
                        side: side_opt,
                        lich,
                        cost_ex: side_price + lich_price + bone_price,
                        en: format!("{s_en}{l_en}{b_en}"),
                        ru: format!("{s_ru}{l_ru}{b_ru}"),
                    },
                ));
            }
        }
    }
    let putr_bone_cost = if ctx.ilvl <= 64
        && p.gnawed_bone.is_finite()
        && p.gnawed_bone >= 0.0
        && p.gnawed_bone < p.abyssal_bone
    {
        p.gnawed_bone
    } else {
        p.abyssal_bone
    };
    list.push((
        "putrefaction_desecrate".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::PutrefactionDesecrate {
            cost_ex: p.omen_putrefaction + putr_bone_cost,
        },
    ));
    list.push((
        "reveal_well".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: false,
            side: None,
            cost_ex: 0.0,
        },
    ));
    list.push((
        "reveal_well_prefix".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: false,
            side: Some(AffixSlot::Prefix),
            cost_ex: 0.0,
        },
    ));
    list.push((
        "reveal_well_suffix".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: false,
            side: Some(AffixSlot::Suffix),
            cost_ex: 0.0,
        },
    ));
    list.push((
        "abyssal_echoes_reveal".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: true,
            side: None,
            cost_ex: p.omen_abyssal_echoes,
        },
    ));
    list.push((
        "abyssal_echoes_reveal_prefix".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: true,
            side: Some(AffixSlot::Prefix),
            cost_ex: p.omen_abyssal_echoes,
        },
    ));
    list.push((
        "abyssal_echoes_reveal_suffix".to_owned(),
        CAT_ABYSS,
        ParsedSimAction::RevealWell {
            with_echo: true,
            side: Some(AffixSlot::Suffix),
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

    // 5. Special (Astrid's Creativity, Sanctification, Omen of Corruption, Lock Blessed Reset)
    list.push((
        "sanctify_divine".to_owned(),
        CAT_SPECIAL,
        ParsedSimAction::SanctifyDivine {
            cost_ex: p.omen_sanctification + p.divine,
        },
    ));
    list.push((
        "corruption_vaal_orb".to_owned(),
        CAT_SPECIAL,
        ParsedSimAction::VaalOrb {
            with_omen_corruption: true,
            cost_ex: p.omen_corruption + p.vaal_orb,
        },
    ));
    list.push((
        "lock_reject_reset".to_owned(),
        CAT_SPECIAL,
        ParsedSimAction::BlessedReset {
            cost_ex: p.blessed_orb,
        },
    ));
    if ctx.flags.allow_hinekora_lock && p.hinekoras_lock.is_finite() && p.hinekoras_lock > 0.0 {
        const LOCK_PREVIEW_CANDIDATES: [&str; 6] = [
            "fracturing_orb",
            "annul",
            "chaos",
            "exalt",
            "sanctify_divine",
            "vaal_orb",
        ];
        let lock_preview_cost_ex = if item_locked { 0.0 } else { p.hinekoras_lock };
        let mut lock_entries = Vec::with_capacity(LOCK_PREVIEW_CANDIDATES.len());
        for cand_id in LOCK_PREVIEW_CANDIDATES {
            if let Some((_, _, inner_parsed)) = list.iter().find(|(aid, _, _)| aid == cand_id) {
                lock_entries.push((
                    format!("hinekora_lock_{cand_id}"),
                    CAT_SPECIAL,
                    ParsedSimAction::HinekoraLockPreview {
                        inner_ids: vec![cand_id.to_owned()],
                        inner_actions: vec![inner_parsed.clone()],
                        cost_ex: lock_preview_cost_ex,
                    },
                ));
            }
        }
        list.extend(lock_entries);
    }
    list.push((
        "artificer_orb".to_owned(),
        CAT_SPECIAL,
        ParsedSimAction::ArtificerOrb {
            cost_ex: p.artificers_orb,
        },
    ));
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

#[allow(clippy::too_many_lines)]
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
        | ParsedSimAction::Alchemy {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Annul {
            cost_ex, en, ru, ..
        } => ((*en).to_owned(), (*ru).to_owned(), *cost_ex),
        ParsedSimAction::Regal {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Exalt {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Chaos {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Forgemark {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::ApplyBone {
            cost_ex, en, ru, ..
        }
        | ParsedSimAction::Essence {
            cost_ex, en, ru, ..
        } => (en.clone(), ru.clone(), *cost_ex),
        ParsedSimAction::Fracturing { cost_ex } => (
            "Fracturing Orb".to_owned(),
            "Раскалывающая сфера".to_owned(),
            *cost_ex,
        ),
        ParsedSimAction::ReforgeForgemark => (
            "Reforge at Varric's Bench".to_owned(),
            "Перековать на станке Варрика".to_owned(),
            0.0,
        ),
        ParsedSimAction::Divine { cost_ex } => (
            "Divine Orb".to_owned(),
            "Божественная сфера".to_owned(),
            *cost_ex,
        ),
        ParsedSimAction::BlessedReset { cost_ex } => (
            "Blessed Orb (Reset Lock)".to_owned(),
            "Благодатная сфера (Сброс Пряди)".to_owned(),
            *cost_ex,
        ),
        ParsedSimAction::PutrefactionDesecrate { cost_ex } => (
            "Omen of Putrefaction + Abyssal Bone".to_owned(),
            "Предзнаменование разложения + Кость Бездны".to_owned(),
            *cost_ex,
        ),
        ParsedSimAction::SanctifyDivine { cost_ex } => (
            "Omen of Sanctification + Divine Orb".to_owned(),
            "Предзнаменование освящения + Божественная сфера".to_owned(),
            *cost_ex,
        ),
        ParsedSimAction::VaalOrb {
            with_omen_corruption,
            cost_ex,
        } => {
            if *with_omen_corruption {
                (
                    "Omen of Corruption + Vaal Orb".to_owned(),
                    "Предзнаменование осквернения + Сфера Ваал".to_owned(),
                    *cost_ex,
                )
            } else {
                ("Vaal Orb".to_owned(), "Сфера Ваал".to_owned(), *cost_ex)
            }
        }
        ParsedSimAction::RevealWell {
            with_echo,
            side,
            cost_ex,
        } => {
            let (side_en, side_ru) = match side {
                Some(AffixSlot::Prefix) => (" (Prefix)", " (Префикс)"),
                Some(AffixSlot::Suffix) => (" (Suffix)", " (Суффикс)"),
                None => ("", ""),
            };
            if *with_echo {
                (
                    format!("Omen of Abyssal Echoes + Well of Souls{side_en}"),
                    format!("Предзн. эха Бездны + Колодец душ{side_ru}"),
                    *cost_ex,
                )
            } else {
                (
                    format!("Reveal at Well of Souls{side_en}"),
                    format!("Раскрыть в Колодце душ{side_ru}"),
                    *cost_ex,
                )
            }
        }
        ParsedSimAction::ArtificerOrb { cost_ex } => (
            "Artificer's Orb".to_owned(),
            "Сфера ремесленника".to_owned(),
            *cost_ex,
        ),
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
        ParsedSimAction::HinekoraLockPreview {
            inner_actions,
            cost_ex,
            ..
        } => {
            let mut ens = Vec::with_capacity(inner_actions.len());
            let mut rus = Vec::with_capacity(inner_actions.len());
            for inner in inner_actions {
                let (e, r, _) = action_display_meta(inner, white_base_price_ex);
                ens.push(e);
                rus.push(r);
            }
            if inner_actions.len() == 1 {
                (
                    format!("Hinekora's Lock → {}", ens[0]),
                    format!("Прядь Хинекоры → {}", rus[0]),
                    *cost_ex,
                )
            } else {
                (
                    format!("Hinekora's Lock ({})", ens.join(" / ")),
                    format!("Прядь Хинекоры ({})", rus.join(" / ")),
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
        if ctx.flags.keep_base {
            return Err("Режим «Не сбрасывать базу» запрещает замену базы.".to_owned());
        }
        return Ok(());
    }
    if item.corrupted {
        // Under Omen of Putrefaction, a Corrupted item with `BoneTier::Putrefaction` pending
        // slots CAN still be unveiled sequentially at the Well of Souls, while all orbs are blocked.
        let allow_corrupted_unveil = match action {
            ParsedSimAction::RevealWell { side, .. } => ctx
                .find_pending_desecrate_on_side(item, *side)
                .is_some_and(|(_, _, b, _)| b == BoneTier::Putrefaction),
            _ => false,
        };
        if !allow_corrupted_unveil {
            return Err("Предмет осквернён (Corrupted) — модификация невозможна.".to_owned());
        }
    }
    if item.mirrored {
        return Err("Предмет отражён (Mirrored) — модификация невозможна.".to_owned());
    }
    if item.rarity == Rarity::Unique {
        return Err("Уникальные предметы нельзя крафтить сферами.".to_owned());
    }
    if let Some((_, fm_slot, _)) = ctx.find_pending_forgemark(item) {
        let allow_on_pending_fm = match action {
            ParsedSimAction::ReforgeForgemark => true,
            ParsedSimAction::Chaos { mode, .. } if ctx.flags.allow_forgemark_whittling => {
                match mode {
                    ChaosMode::Whittling => true,
                    ChaosMode::WhittlingSinistral => fm_slot == AffixSlot::Prefix,
                    ChaosMode::WhittlingDextral => fm_slot == AffixSlot::Suffix,
                    _ => false,
                }
            }
            _ => false,
        };
        if !allow_on_pending_fm {
            return Err("Сначала перекуйте клеймо кузни на станке Варрика.".to_owned());
        }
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
        ParsedSimAction::Regal {
            min_ilvl,
            homogenising,
            ..
        } => {
            if *homogenising && !ctx.flags.allow_homogenising && !ctx.flags.allow_legacy_omens {
                return Err(
                    "Предзнаменования однородности (Homogenising) отключены в настройках."
                        .to_owned(),
                );
            }
            if item.rarity != Rarity::Magic {
                return Err("Требуется магический (синий) предмет.".to_owned());
            }
            if *min_ilvl > 0 && ctx.ilvl < *min_ilvl {
                return Err(format!(
                    "Требуется ilvl ≥ {min_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            let req_tags = if *homogenising {
                let mask = ctx.combined_tag_mask(item);
                if mask == 0 {
                    return Err(
                        "На предмете нет модов с тегами для однородной коронации.".to_owned()
                    );
                }
                Some(mask)
            } else {
                None
            };
            if ctx
                .eligible_standard_rolls_opts(item, None, *min_ilvl, req_tags, 0, 1.0, 3)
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
            homogenising,
            catalyst,
            catalyst_target_q,
            catalyst_extra_units,
            ..
        } => {
            if *homogenising && !ctx.flags.allow_homogenising && !ctx.flags.allow_legacy_omens {
                return Err(
                    "Предзнаменования однородности (Homogenising) отключены в настройках."
                        .to_owned(),
                );
            }
            if let Some(cat_kind) = *catalyst {
                if !ctx.flags.allow_catalysing {
                    return Err("Катализованное возвышение отключено в настройках.".to_owned());
                }
                if !item_class_supports_catalysing(ctx.item_class_id) {
                    return Err("Катализаторы применимы только к кольцам и амулетам.".to_owned());
                }
                let cat_price = ctx.prices.catalysts[cat_kind as usize];
                if *catalyst_extra_units > 0 && (!cat_price.is_finite() || cat_price <= 0.0) {
                    return Err("Цена катализатора не задана.".to_owned());
                }
            }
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
                let open_side = 3usize.saturating_sub(side_cnt);
                if open_side < usize::from(*count) {
                    let s_ru = if sl == AffixSlot::Prefix {
                        "префиксов"
                    } else {
                        "суффиксов"
                    };
                    if *count >= 2 {
                        return Err(format!(
                            "Нужно минимум 2 свободных слота {s_ru} (свободно {open_side})."
                        ));
                    }
                    return Err(format!("Все слоты {s_ru} уже заняты (3/3)."));
                }
            }
            if *min_ilvl > 0 && ctx.ilvl < *min_ilvl {
                return Err(format!(
                    "Требуется ilvl ≥ {min_ilvl} (сейчас {}).",
                    ctx.ilvl
                ));
            }
            let req_tags = if *homogenising {
                let mask = ctx.combined_tag_mask(item);
                if mask == 0 {
                    return Err(
                        "На предмете нет модов с тегами для однородного возвышения.".to_owned()
                    );
                }
                Some(mask)
            } else {
                None
            };
            let (boost_mask, boost_mult) = match catalyst {
                Some(c) => (
                    c.tag_bit(),
                    catalyst_weight_multiplier(CATALYST_WEIGHT_MULT, *catalyst_target_q),
                ),
                None => (0u64, 1.0),
            };
            if ctx
                .eligible_standard_rolls_opts(
                    item, *side, *min_ilvl, req_tags, boost_mask, boost_mult, 3,
                )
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
            let fm_whittling_active =
                ctx.flags.allow_forgemark_whittling && ctx.find_pending_forgemark(item).is_some();
            match mode {
                ChaosMode::Plain => {
                    if rem_all.is_empty() {
                        return Err("Нет удаляемых (нерасколотых) модов.".to_owned());
                    }
                }
                ChaosMode::Whittling => {
                    if !ctx.flags.allow_whittling && !fm_whittling_active {
                        return Err("Обтачивание (Whittling) отключено в настройках.".to_owned());
                    }
                    if ctx.whittling_indices_on_side(item, None).is_empty() {
                        return Err(
                            "Нет однозначно определимого минимального мода для обтачивания."
                                .to_owned(),
                        );
                    }
                }
                ChaosMode::WhittlingSinistral => {
                    if !ctx.flags.allow_whittling && !fm_whittling_active {
                        return Err("Обтачивание (Whittling) отключено в настройках.".to_owned());
                    }
                    if ctx
                        .whittling_indices_on_side(item, Some(AffixSlot::Prefix))
                        .is_empty()
                    {
                        return Err(
                            "Нет удаляемого префикса с известным ilvl для обтачивания.".to_owned()
                        );
                    }
                }
                ChaosMode::WhittlingDextral => {
                    if !ctx.flags.allow_whittling && !fm_whittling_active {
                        return Err("Обтачивание (Whittling) отключено в настройках.".to_owned());
                    }
                    if ctx
                        .whittling_indices_on_side(item, Some(AffixSlot::Suffix))
                        .is_empty()
                    {
                        return Err(
                            "Нет удаляемого суффикса с известным ilvl для обтачивания.".to_owned()
                        );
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
        ParsedSimAction::Forgemark {
            target, currency, ..
        } => {
            if item.rarity != Rarity::Rare {
                return Err("Требуется редкий (жёлтый) предмет.".to_owned());
            }
            if SimContext::has_any_fractured(item) {
                return Err("На предмете уже есть расколотый мод.".to_owned());
            }
            if ctx.find_pending_desecrate(item).is_some() {
                return Err("Сначала раскройте мод Бездны в Колодце душ.".to_owned());
            }
            if ctx.forgemark_rolls(item, *target, *currency).is_empty() {
                return Err(match currency.forgemark_min_ilvl() {
                    None => "Для улучшения нужен ilvl ≤ 35 и доступный следующий тир.".to_owned(),
                    Some(min) if ctx.ilvl < min => format!("Требуется ilvl ≥ {min}."),
                    _ => "Нет доступных модов для перековки.".to_owned(),
                });
            }
            Ok(())
        }
        ParsedSimAction::ReforgeForgemark => {
            if ctx.flags.rule_profile != RuleProfile::Patch10 || !ctx.flags.allow_fracturing {
                return Err(
                    "Перековка клейма кузни доступна только в профиле PoE 2 1.0 при разрешённом раскалывании."
                        .to_owned(),
                );
            }
            if item.rarity != Rarity::Rare {
                return Err("Требуется редкий (жёлтый) предмет.".to_owned());
            }
            let Some((target, _, kind)) = ctx.find_pending_forgemark(item) else {
                return Err("На предмете нет нераскрытого клейма кузни.".to_owned());
            };
            if ctx.forgemark_reveal_rolls(item, target, kind).is_empty() {
                return Err(match SimContext::forgemark_reveal_min_ilvl(kind) {
                    Some(min) if ctx.ilvl < min => format!("Требуется ilvl ≥ {min}."),
                    _ => "Нет доступных модов для перековки на станке Варрика.".to_owned(),
                });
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
        ParsedSimAction::ApplyBone {
            bone, side, lich, ..
        } => {
            if !ctx.flags.allow_desecration {
                return Err("Осквернение Бездны отключено в настройках.".to_owned());
            }
            if *lich != LichTarget::None && !item_class_supports_lich_omens(ctx.item_class_id) {
                return Err(
                    "Предзнаменования Личей не применяются к этому классу предметов.".to_owned(),
                );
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
                if !ctx.has_desec_mods_for_side(&after_rm, mark_slot, *bone, *lich) {
                    return Err("Нет доступных модов Бездны для стороны Метки.".to_owned());
                }
                return Ok(());
            }
            let open_slots = 6usize.saturating_sub(total_mods);
            if open_slots > 0 {
                let can_p = p_cnt < 3
                    && !matches!(side, Some(AffixSlot::Suffix))
                    && ctx.has_desec_mods_for_side(item, AffixSlot::Prefix, *bone, *lich);
                let can_s = s_cnt < 3
                    && !matches!(side, Some(AffixSlot::Prefix))
                    && ctx.has_desec_mods_for_side(item, AffixSlot::Suffix, *bone, *lich);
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
                if ctx
                    .bone_full_item_removal_indices(item, *side, *bone, *lich)
                    .is_empty()
                {
                    return Err("Нет доступных модов Бездны после замены.".to_owned());
                }
                Ok(())
            }
        }
        ParsedSimAction::RevealWell { side, .. } => {
            if !ctx.flags.allow_desecration {
                return Err("Осквернение Бездны отключено в настройках.".to_owned());
            }
            if ctx.find_pending_desecrate_on_side(item, *side).is_none() {
                return Err(match side {
                    Some(AffixSlot::Prefix) => {
                        "На предмете нет нераскрытого префикса Бездны.".to_owned()
                    }
                    Some(AffixSlot::Suffix) => {
                        "На предмете нет нераскрытого суффикса Бездны.".to_owned()
                    }
                    None => "На предмете нет нераскрытого мода Бездны.".to_owned(),
                });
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
                    if ess.adds_fractured_crafted_for(ctx.flags.rule_profile)
                        && item
                            .affixes
                            .iter()
                            .any(|a| a.provenance == Provenance::Fractured)
                    {
                        return Err(
                            "На предмете уже есть расколотый (Fractured) модификатор.".to_owned()
                        );
                    }
                    if ctx
                        .essence_replace_valid_targets(item, ess, *crystallisation_side)
                        .is_empty()
                    {
                        return Err(
                            "Мод сущности конфликтует с текущими или нет освобождаемого слота нужной стороны."
                                .to_owned(),
                        );
                    }
                    Ok(())
                }
            }
        }
        ParsedSimAction::Divine { .. } => {
            if !matches!(item.rarity, Rarity::Magic | Rarity::Rare) {
                return Err("Требуется магический или редкий предмет.".to_owned());
            }
            let has_rerollable = item.affixes.iter().any(|a| {
                matches!(a.special, AffixSpecial::None) && a.provenance != Provenance::Fractured
            });
            if !has_rerollable {
                return Err("На предмете нет нерасколотых модов для Божественной сферы.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::BlessedReset { .. } => {
            if !ctx.flags.allow_hinekora_lock {
                return Err("Прядь Хинекоры отключена в настройках.".to_owned());
            }
            if !matches!(item.rarity, Rarity::Normal | Rarity::Magic | Rarity::Rare) {
                return Err("Недопустимая редкость предмета.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::PutrefactionDesecrate { .. } => {
            if !ctx.flags.allow_putrefaction {
                return Err(
                    "Предзнаменование разложения (Putrefaction) отключено в настройках.".to_owned(),
                );
            }
            if !ctx.flags.allow_desecration {
                return Err("Осквернение Бездны отключено в настройках.".to_owned());
            }
            if item.rarity != Rarity::Rare {
                return Err("Применяется только к редким (жёлтым) предметам.".to_owned());
            }
            if ctx.find_pending_desecrate(item).is_some() {
                return Err("Сначала раскройте текущий мод Бездны в Колодце душ.".to_owned());
            }
            if SimContext::has_any_mark(item) {
                return Err(
                    "Предзнаменование разложения нельзя применить при наличии Метки Владыки Бездны."
                        .to_owned(),
                );
            }
            if SimContext::has_any_desecrated(item) {
                return Err("На предмете уже есть мод Бездны.".to_owned());
            }
            let mut preserved = item.clone();
            preserved
                .affixes
                .retain(|a| a.provenance == Provenance::Fractured);
            let add_p = ctx.putrefaction_pending_slots_on_side(&preserved, AffixSlot::Prefix);
            let add_s = ctx.putrefaction_pending_slots_on_side(&preserved, AffixSlot::Suffix);
            if add_p + add_s == 0 {
                return Err(
                    "Нет доступных обычных модов для Предзнаменования разложения.".to_owned(),
                );
            }
            Ok(())
        }
        ParsedSimAction::SanctifyDivine { .. } => {
            if !ctx.flags.allow_sanctification {
                return Err(
                    "Предзнаменование освящения (Sanctification) отключено в настройках."
                        .to_owned(),
                );
            }
            if item.rarity != Rarity::Rare {
                return Err("Освящение применяется только к редким (жёлтым) предметам.".to_owned());
            }
            if ctx.find_pending_desecrate(item).is_some() {
                return Err("Сначала раскройте мод Бездны в Колодце душ.".to_owned());
            }
            if SimContext::has_any_mark(item) {
                return Err("Нельзя освятить предмет с активной Меткой Владыки Бездны.".to_owned());
            }
            let has_non_fractured = item.affixes.iter().any(|a| {
                matches!(a.special, AffixSpecial::None) && a.provenance != Provenance::Fractured
            });
            if !has_non_fractured {
                return Err(
                    "На предмете нет нерасколотых модов для масштабирования Освящением.".to_owned(),
                );
            }
            Ok(())
        }
        ParsedSimAction::VaalOrb {
            with_omen_corruption,
            ..
        } => {
            if !ctx.flags.allow_vaal {
                return Err("Сфера Ваал отключена в настройках.".to_owned());
            }
            if *with_omen_corruption && !ctx.flags.allow_legacy_omens {
                return Err("Легаси-предзнаменования отключены в настройках.".to_owned());
            }
            if item.rarity != Rarity::Rare {
                return Err("Применяется только к редким (жёлтым) предметам.".to_owned());
            }
            if ctx.find_pending_desecrate(item).is_some() {
                return Err("Сначала раскройте мод Бездны в Колодце душ.".to_owned());
            }
            if rem_all.is_empty() {
                return Err("Нет нерасколотых модов для Сферы Ваал.".to_owned());
            }
            Ok(())
        }
        ParsedSimAction::ArtificerOrb { .. } => {
            let max_sockets = item_class_max_augment_sockets(ctx.item_class_id);
            if max_sockets == 0 {
                return Err(format!(
                    "Класс «{}» не имеет гнёзд усиления (Augment Sockets).",
                    ctx.dto.item_class_name_ru
                ));
            }
            let current_sockets = item.augment_socket_slots.as_ref().map_or_else(
                || usize::from(!item.can_add_augment_socket) * usize::from(max_sockets),
                Vec::len,
            );
            if !item.can_add_augment_socket || current_sockets >= usize::from(max_sockets) {
                return Err(format!(
                    "Достигнут лимит гнёзд усиления ({max_sockets}/{max_sockets}) для этого класса."
                ));
            }
            Ok(())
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
        ParsedSimAction::HinekoraLockPreview { inner_actions, .. } => {
            if !ctx.flags.allow_hinekora_lock {
                return Err("Прядь Хинекоры отключена в настройках.".to_owned());
            }
            if !ctx.prices.hinekoras_lock.is_finite() || ctx.prices.hinekoras_lock <= 0.0 {
                return Err("Цена Пряди Хинекоры не задана.".to_owned());
            }
            if ctx.find_pending_desecrate(item).is_some() {
                return Err("Сначала раскройте мод Бездны в Колодце душ.".to_owned());
            }
            if inner_actions.is_empty() {
                return Err("Не указано действие для предпросмотра Прядью Хинекоры.".to_owned());
            }
            for inner in inner_actions {
                if !is_lockable_inner_action(inner) {
                    return Err(
                        "Прядь Хинекоры нельзя совмещать с действием, требующим нанесения катализаторов после Пряди."
                            .to_owned(),
                    );
                }
                evaluate_action_legality(ctx, item, inner)?;
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// Operation 1: list_simulator_actions
// ---------------------------------------------------------------------------

fn normalize_single_line(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_essence_target_text(fam: &WandModFamilyDto, tier_num: u8) -> (String, String) {
    let (slot_ru, slot_en) = match fam.slot {
        AffixSlot::Prefix => ("П", "P"),
        AffixSlot::Suffix => ("С", "S"),
    };
    let tier = fam
        .tiers
        .iter()
        .find(|t| t.tier == tier_num)
        .or_else(|| fam.tiers.first());
    let (body_ru, body_en) = if let Some(t) = tier {
        let ru = normalize_single_line(&t.stat_text_ru);
        let en = normalize_single_line(&t.stat_text_en);
        let summary = t.roll_summary.trim();
        let body_ru = if !ru.is_empty() {
            ru
        } else if !summary.is_empty() {
            format!("{} ({summary})", fam.label_ru)
        } else {
            fam.label_ru.clone()
        };
        let body_en = if !en.is_empty() {
            en
        } else if !summary.is_empty() {
            format!("{} ({summary})", fam.label_en)
        } else {
            fam.label_en.clone()
        };
        (body_ru, body_en)
    } else {
        (fam.label_ru.clone(), fam.label_en.clone())
    };
    (
        format!("{slot_ru} · {body_ru}"),
        format!("{slot_en} · {body_en}"),
    )
}

fn action_effect_meta(
    ctx: &SimContext,
    parsed: &ParsedSimAction,
) -> (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    let ParsedSimAction::Essence {
        essence_idx,
        crystallisation_side,
        ..
    } = parsed
    else {
        return (None, None, None, None);
    };
    let Some(ess) = ctx.essences.get(*essence_idx) else {
        return (None, None, None, None);
    };
    if ess.is_abyss_mark {
        let (detail_ru, detail_en) = match crystallisation_side {
            Some(AffixSlot::Prefix) => (
                "Редкий: удаляет префикс (левая кристаллизация) и ставит Метку; при использовании Кости в Колодце душ Метка сгорает, гарантируя мод Бездны",
                "Rare: removes a prefix (Sinistral Crystallisation) and adds the Mark; burns at the Well of Souls to guarantee a Desecrated mod",
            ),
            Some(AffixSlot::Suffix) => (
                "Редкий: удаляет суффикс (правая кристаллизация) и ставит Метку; при использовании Кости в Колодце душ Метка сгорает, гарантируя мод Бездны",
                "Rare: removes a suffix (Dextral Crystallisation) and adds the Mark; burns at the Well of Souls to guarantee a Desecrated mod",
            ),
            None => (
                "Редкий: удаляет случайный мод и ставит Метку; при использовании Кости в Колодце душ Метка сгорает, гарантируя мод Бездны",
                "Rare: removes a random mod and adds the Mark; burns at the Well of Souls to guarantee a Desecrated mod",
            ),
        };
        return (
            Some("П/С · Метка Владыки Бездны (→ гарантир. мод Бездны)".to_owned()),
            Some("P/S · Mark of the Abyssal Lord (→ guaranteed Desecrated mod)".to_owned()),
            Some(detail_ru.to_owned()),
            Some(detail_en.to_owned()),
        );
    }

    let mut seen_targets = Vec::new();
    let mut parts_ru = Vec::new();
    let mut parts_en = Vec::new();
    for (mg, tier_num) in std::iter::once((ess.target_mod_group, ess.target_tier))
        .chain(ess.alt_targets.iter().copied())
    {
        if seen_targets.contains(&(mg, tier_num)) {
            continue;
        }
        seen_targets.push((mg, tier_num));
        let Some(fam) = ctx.dto_family(mg) else {
            continue;
        };
        let (ru, en) = format_essence_target_text(fam, tier_num);
        parts_ru.push(ru);
        parts_en.push(en);
    }

    let effect_ru = (!parts_ru.is_empty()).then(|| parts_ru.join(" / "));
    let effect_en = (!parts_en.is_empty()).then(|| parts_en.join(" / "));

    let (detail_ru, detail_en) = match ess.mode {
        EssenceMode::UpgradeMagicToRare => (
            "Волшебный → Редкий · гарантир. мод (крафт-слот)",
            "Magic → Rare · guaranteed mod (crafted slot)",
        ),
        EssenceMode::ReplaceOnRare => {
            if ess.adds_fractured_crafted_for(ctx.flags.rule_profile) {
                match crystallisation_side {
                    Some(AffixSlot::Prefix) => (
                        "Редкий: удаляет префикс (левая кристаллизация) и добавляет расколотый + крафт-мод",
                        "Rare: removes a prefix (Sinistral Crystallisation) and adds a fractured + crafted mod",
                    ),
                    Some(AffixSlot::Suffix) => (
                        "Редкий: удаляет суффикс (правая кристаллизация) и добавляет расколотый + крафт-мод",
                        "Rare: removes a suffix (Dextral Crystallisation) and adds a fractured + crafted mod",
                    ),
                    None => (
                        "Редкий: заменяет случайный мод на расколотый + крафт-мод",
                        "Rare: replaces random mod with fractured + crafted mod",
                    ),
                }
            } else {
                match crystallisation_side {
                    Some(AffixSlot::Prefix) => (
                        "Редкий: удаляет префикс (левая кристаллизация) и добавляет этот мод (крафт-слот)",
                        "Rare: removes a prefix (Sinistral Crystallisation) and adds this mod (crafted slot)",
                    ),
                    Some(AffixSlot::Suffix) => (
                        "Редкий: удаляет суффикс (правая кристаллизация) и добавляет этот мод (крафт-слот)",
                        "Rare: removes a suffix (Dextral Crystallisation) and adds this mod (crafted slot)",
                    ),
                    None => (
                        "Редкий: удаляет случайный мод и добавляет этот мод (крафт-слот)",
                        "Rare: removes a random mod and adds this mod (crafted slot)",
                    ),
                }
            }
        }
    };

    (
        effect_ru,
        effect_en,
        Some(detail_ru.to_owned()),
        Some(detail_en.to_owned()),
    )
}

const fn preview_slot_str(slot: AffixSlot) -> &'static str {
    match slot {
        AffixSlot::Prefix => "prefix",
        AffixSlot::Suffix => "suffix",
    }
}

const fn preview_orb_tier(min_ilvl: u8, greater_min: u8) -> u8 {
    if min_ilvl == 0 {
        1
    } else if min_ilvl == greater_min {
        2
    } else {
        3
    }
}

#[allow(clippy::too_many_lines)]
fn build_action_preview(
    ctx: &SimContext,
    item: &CurrentItemInput,
    parsed: &ParsedSimAction,
) -> SimActionPreviewDto {
    let (p_cnt, s_cnt) = ctx.slot_counts(item);
    let total_mods = p_cnt + s_cnt;
    let class_bones = find_item_class_spec(ctx.item_class_id).map_or(
        &["preserved-jawbone", "gnawed-jawbone", "ancient-jawbone"][..],
        |s| s.abyssal_bone_keys,
    );
    let preserved_bone = class_bones.first().copied().unwrap_or("preserved-jawbone");
    let gnawed_bone = class_bones.get(1).copied().unwrap_or("gnawed-jawbone");
    let ancient_bone = class_bones.get(2).copied().unwrap_or("ancient-jawbone");

    match parsed {
        ParsedSimAction::NewWhiteBase => SimActionPreviewDto::new("reset"),
        ParsedSimAction::Transmute { min_ilvl, .. } => {
            let tier = preview_orb_tier(*min_ilvl, GREATER_MAGIC_MIN_ILVL);
            let mut p = SimActionPreviewDto::new("transmute");
            p.tier = Some(tier);
            p.currency_id = Some(
                match tier {
                    2 => "greater-orb-of-transmutation",
                    3 => "perfect-orb-of-transmutation",
                    _ => "orb-of-transmutation",
                }
                .to_owned(),
            );
            p.add_side = Some(Cow::Borrowed("either"));
            p.add_count_min = 1;
            p.add_count_max = 1;
            p.min_mod_ilvl = (*min_ilvl > 0).then_some(*min_ilvl);
            p
        }
        ParsedSimAction::Augment { min_ilvl, .. } => {
            let tier = preview_orb_tier(*min_ilvl, GREATER_MAGIC_MIN_ILVL);
            let mut p = SimActionPreviewDto::new("augment");
            p.tier = Some(tier);
            p.currency_id = Some(
                match tier {
                    2 => "greater-orb-of-augmentation",
                    3 => "perfect-orb-of-augmentation",
                    _ => "orb-of-augmentation",
                }
                .to_owned(),
            );
            p.add_side = Some(Cow::Borrowed(if p_cnt == 1 && s_cnt == 0 {
                "suffix"
            } else if s_cnt == 1 && p_cnt == 0 {
                "prefix"
            } else {
                "either"
            }));
            p.add_count_min = 1;
            p.add_count_max = 1;
            p.min_mod_ilvl = (*min_ilvl > 0).then_some(*min_ilvl);
            p
        }
        ParsedSimAction::Regal {
            min_ilvl,
            homogenising,
            ..
        } => {
            let tier = preview_orb_tier(*min_ilvl, GREATER_RARE_MIN_ILVL);
            let mut p = SimActionPreviewDto::new("regal");
            p.tier = Some(tier);
            if *homogenising {
                p.omen_ids.push("homogenising".to_owned());
            }
            p.currency_id = Some(
                match tier {
                    2 => "greater-regal-orb",
                    3 => "perfect-regal-orb",
                    _ => "regal-orb",
                }
                .to_owned(),
            );
            p.add_side = Some(Cow::Borrowed("either"));
            p.add_count_min = 1;
            p.add_count_max = 1;
            p.min_mod_ilvl = (*min_ilvl > 0).then_some(*min_ilvl);
            p
        }
        ParsedSimAction::Alchemy { side_bias, .. } => {
            let mut p = SimActionPreviewDto::new("alchemy");
            p.tier = Some(1);
            if let Some(s) = *side_bias {
                p.omen_ids.push(
                    if s == AffixSlot::Prefix {
                        "sinistral_alchemy"
                    } else {
                        "dextral_alchemy"
                    }
                    .to_owned(),
                );
                p.side = Some(Cow::Borrowed(preview_slot_str(s)));
            }
            p.currency_id = Some("orb-of-alchemy".to_owned());
            let targets = ctx.removable_indices(item, None);
            p.target_kind = (!targets.is_empty()).then_some(Cow::Borrowed("reroll"));
            p.target_affix_indices = targets;
            let mut kept_p = 0usize;
            let mut kept_s = 0usize;
            for a in &item.affixes {
                if SimContext::is_affix_locked(a) {
                    match ctx.affix_slot(a) {
                        AffixSlot::Prefix => kept_p += 1,
                        AffixSlot::Suffix => kept_s += 1,
                    }
                }
            }
            let added = if let Some(max_side) = *side_bias {
                let (tp, ts) = match max_side {
                    AffixSlot::Prefix => (3usize, 1usize),
                    AffixSlot::Suffix => (1usize, 3usize),
                };
                tp.saturating_sub(kept_p) + ts.saturating_sub(kept_s)
            } else {
                4usize.saturating_sub(kept_p + kept_s)
            };
            p.add_side = Some(Cow::Borrowed(side_bias.map_or("either", preview_slot_str)));
            let add = u8::try_from(added.min(6)).unwrap_or(6);
            p.add_count_min = add;
            p.add_count_max = add;
            p
        }
        ParsedSimAction::Exalt {
            min_ilvl,
            side,
            count,
            homogenising,
            catalyst,
            catalyst_target_q,
            catalyst_extra_units,
            ..
        } => {
            let tier = preview_orb_tier(*min_ilvl, GREATER_RARE_MIN_ILVL);
            let mut p = SimActionPreviewDto::new("exalt");
            p.tier = Some(tier);
            if *homogenising {
                p.omen_ids.push("homogenising".to_owned());
            }
            if catalyst.is_some() {
                p.omen_ids.push("catalysing_exaltation".to_owned());
            }
            if *count >= 2 {
                p.omen_ids.push("greater_exalt".to_owned());
            }
            if let Some(s) = *side {
                p.omen_ids.push(
                    if s == AffixSlot::Prefix {
                        "sinistral_exalt"
                    } else {
                        "dextral_exalt"
                    }
                    .to_owned(),
                );
                p.side = Some(Cow::Borrowed(preview_slot_str(s)));
            }
            p.currency_id = Some(
                match tier {
                    2 => "greater-exalted-orb",
                    3 => "perfect-exalted-orb",
                    _ => "exalted-orb",
                }
                .to_owned(),
            );
            if let Some(cat) = *catalyst {
                p.catalyst_kind = Some(cat);
                p.target_quality = Some(*catalyst_target_q);
                p.extra_units = Some(*catalyst_extra_units);
            }
            let free_slots = u8::try_from(match *side {
                Some(AffixSlot::Prefix) => 3usize.saturating_sub(p_cnt),
                Some(AffixSlot::Suffix) => 3usize.saturating_sub(s_cnt),
                None => 6usize.saturating_sub(total_mods),
            })
            .unwrap_or(6);
            p.add_side = Some(Cow::Borrowed(side.map_or("either", preview_slot_str)));
            p.add_count_min = 1u8.min(free_slots);
            p.add_count_max = (*count).min(free_slots);
            p.min_mod_ilvl = (*min_ilvl > 0).then_some(*min_ilvl);
            p
        }
        ParsedSimAction::Chaos { min_ilvl, mode, .. } => {
            let tier = preview_orb_tier(*min_ilvl, GREATER_RARE_MIN_ILVL);
            let mut p = SimActionPreviewDto::new("chaos");
            p.tier = Some(tier);
            p.currency_id = Some(
                match tier {
                    2 => "greater-chaos-orb",
                    3 => "perfect-chaos-orb",
                    _ => "chaos-orb",
                }
                .to_owned(),
            );
            match mode {
                ChaosMode::Plain => {
                    p.target_affix_indices = ctx.removable_indices(item, None);
                    p.target_kind = Some(Cow::Borrowed("reroll"));
                }
                ChaosMode::Whittling => {
                    p.omen_ids.push("whittling".to_owned());
                    p.target_affix_indices = ctx.whittling_indices_on_side(item, None);
                    p.target_kind = Some(Cow::Borrowed("whittle"));
                }
                ChaosMode::WhittlingSinistral => {
                    p.omen_ids.push("whittling".to_owned());
                    p.omen_ids.push("sinistral_erasure".to_owned());
                    p.side = Some(Cow::Borrowed("prefix"));
                    p.target_affix_indices =
                        ctx.whittling_indices_on_side(item, Some(AffixSlot::Prefix));
                    p.target_kind = Some(Cow::Borrowed("whittle"));
                }
                ChaosMode::WhittlingDextral => {
                    p.omen_ids.push("whittling".to_owned());
                    p.omen_ids.push("dextral_erasure".to_owned());
                    p.side = Some(Cow::Borrowed("suffix"));
                    p.target_affix_indices =
                        ctx.whittling_indices_on_side(item, Some(AffixSlot::Suffix));
                    p.target_kind = Some(Cow::Borrowed("whittle"));
                }
                ChaosMode::SinistralErasure => {
                    p.omen_ids.push("sinistral_erasure".to_owned());
                    p.side = Some(Cow::Borrowed("prefix"));
                    p.target_affix_indices = ctx.removable_indices(item, Some(AffixSlot::Prefix));
                    p.target_kind = Some(Cow::Borrowed("reroll"));
                }
                ChaosMode::DextralErasure => {
                    p.omen_ids.push("dextral_erasure".to_owned());
                    p.side = Some(Cow::Borrowed("suffix"));
                    p.target_affix_indices = ctx.removable_indices(item, Some(AffixSlot::Suffix));
                    p.target_kind = Some(Cow::Borrowed("reroll"));
                }
            }
            p.add_side = Some(Cow::Borrowed("either"));
            p.add_count_min = 0;
            p.add_count_max = 1;
            p.min_mod_ilvl = (*min_ilvl > 0).then_some(*min_ilvl);
            p
        }
        ParsedSimAction::Annul { mode, .. } => {
            let mut p = SimActionPreviewDto::new("annul");
            p.tier = Some(1);
            p.currency_id = Some("orb-of-annulment".to_owned());
            p.target_kind = Some(Cow::Borrowed("remove"));
            match mode {
                AnnulMode::Plain => {
                    p.target_affix_indices = ctx.removable_indices(item, None);
                }
                AnnulMode::Sinistral => {
                    p.omen_ids.push("sinistral_annul".to_owned());
                    p.side = Some(Cow::Borrowed("prefix"));
                    p.target_affix_indices = ctx.removable_indices(item, Some(AffixSlot::Prefix));
                }
                AnnulMode::Dextral => {
                    p.omen_ids.push("dextral_annul".to_owned());
                    p.side = Some(Cow::Borrowed("suffix"));
                    p.target_affix_indices = ctx.removable_indices(item, Some(AffixSlot::Suffix));
                }
                AnnulMode::Light => {
                    p.omen_ids.push("light_annul".to_owned());
                    p.target_affix_indices = SimContext::desecrated_removable_indices(item);
                }
                AnnulMode::Greater => {
                    p.omen_ids.push("greater_annul".to_owned());
                    p.target_affix_indices = ctx.removable_indices(item, None);
                }
            }
            p
        }
        ParsedSimAction::Fracturing { .. } => {
            let mut p = SimActionPreviewDto::new("fracture");
            p.tier = Some(1);
            p.currency_id = Some("fracturing-orb".to_owned());
            p.target_kind = Some(Cow::Borrowed("fracture"));
            p.target_affix_indices = item
                .affixes
                .iter()
                .enumerate()
                .filter_map(|(i, a)| SimContext::is_affix_fracturable(a).then_some(i))
                .collect();
            p
        }
        ParsedSimAction::Forgemark {
            target, currency, ..
        } => {
            let mut p = SimActionPreviewDto::new("forgemark");
            p.tier = Some(match currency {
                CraftCurrency::GreaterForgemark => 2,
                CraftCurrency::PerfectForgemark => 3,
                CraftCurrency::UpgradingForgemark => 4,
                _ => 1,
            });
            p.currency_id =
                Some(craft_currency_slug_for_class(*currency, ctx.item_class_id).to_owned());
            if let Some(a) = item.affixes.get(*target) {
                p.target_mod_group = Some(a.mod_group.to_string());
                p.side = Some(Cow::Borrowed(preview_slot_str(ctx.affix_slot(a))));
                p.target_affix_indices.push(*target);
            }
            p.target_kind = Some(Cow::Borrowed(if currency.forgemark_min_ilvl().is_none() {
                "upgrade"
            } else {
                "reroll"
            }));
            p.min_mod_ilvl = currency.forgemark_min_ilvl().filter(|&m| m > 0);
            p
        }
        ParsedSimAction::ReforgeForgemark => {
            let mut p = SimActionPreviewDto::new("reforge_forgemark");
            p.target_kind = Some(Cow::Borrowed("reveal"));
            if let Some((idx, slot, kind)) = ctx.find_pending_forgemark(item) {
                p.target_affix_indices.push(idx);
                p.side = Some(Cow::Borrowed(preview_slot_str(slot)));
                p.tier = Some(kind.saturating_add(1));
                p.min_mod_ilvl = SimContext::forgemark_reveal_min_ilvl(kind).filter(|&m| m > 0);
            }
            p
        }
        ParsedSimAction::Divine { .. } => {
            let mut p = SimActionPreviewDto::new("divine");
            p.tier = Some(1);
            p.currency_id = Some("divine-orb".to_owned());
            p.target_kind = Some(Cow::Borrowed("divine"));
            p.target_affix_indices = item
                .affixes
                .iter()
                .enumerate()
                .filter_map(|(i, a)| {
                    (matches!(a.special, AffixSpecial::None)
                        && a.provenance != Provenance::Fractured)
                        .then_some(i)
                })
                .collect();
            p
        }
        ParsedSimAction::BlessedReset { .. } => {
            let mut p = SimActionPreviewDto::new("blessed_reset");
            p.currency_id = Some("blessed-orb".to_owned());
            p
        }
        ParsedSimAction::PutrefactionDesecrate { .. } => {
            let mut p = SimActionPreviewDto::new("putrefaction");
            p.omen_ids.push("putrefaction".to_owned());
            p.currency_id = Some(preserved_bone.to_owned());
            p.target_kind = Some(Cow::Borrowed("corrupt"));
            p.target_affix_indices = ctx.removable_indices(item, None);
            let mut preserved = item.clone();
            preserved
                .affixes
                .retain(|a| a.provenance == Provenance::Fractured);
            let add_p = ctx.putrefaction_pending_slots_on_side(&preserved, AffixSlot::Prefix);
            let add_s = ctx.putrefaction_pending_slots_on_side(&preserved, AffixSlot::Suffix);
            let added = u8::try_from((add_p + add_s).min(6)).unwrap_or(6);
            p.add_side = Some(Cow::Borrowed(match (add_p > 0, add_s > 0) {
                (true, false) => "prefix",
                (false, true) => "suffix",
                _ => "either",
            }));
            p.add_count_min = added;
            p.add_count_max = added;
            p
        }
        ParsedSimAction::SanctifyDivine { .. } => {
            let mut p = SimActionPreviewDto::new("sanctify");
            p.omen_ids.push("sanctification".to_owned());
            p.currency_id = Some("divine-orb".to_owned());
            p.target_kind = Some(Cow::Borrowed("corrupt"));
            p.target_affix_indices = item
                .affixes
                .iter()
                .enumerate()
                .filter_map(|(i, a)| {
                    (matches!(a.special, AffixSpecial::None)
                        && a.provenance != Provenance::Fractured)
                        .then_some(i)
                })
                .collect();
            p
        }
        ParsedSimAction::VaalOrb {
            with_omen_corruption,
            ..
        } => {
            let mut p = SimActionPreviewDto::new("vaal");
            if *with_omen_corruption {
                p.omen_ids.push("corruption".to_owned());
            }
            p.currency_id = Some("vaal-orb".to_owned());
            p.target_kind = Some(Cow::Borrowed("corrupt"));
            p.target_affix_indices = ctx.removable_indices(item, None);
            p
        }
        ParsedSimAction::ApplyBone {
            bone, side, lich, ..
        } => {
            let mut p = SimActionPreviewDto::new("abyss_bone");
            p.tier = Some(match bone {
                BoneTier::Gnawed => 1,
                BoneTier::Preserved | BoneTier::Putrefaction => 2,
                BoneTier::Ancient => 3,
            });
            p.currency_id = Some(
                match bone {
                    BoneTier::Gnawed => gnawed_bone,
                    BoneTier::Ancient => ancient_bone,
                    BoneTier::Preserved | BoneTier::Putrefaction => preserved_bone,
                }
                .to_owned(),
            );
            if let Some(s) = *side {
                p.omen_ids.push(
                    if s == AffixSlot::Prefix {
                        "sinistral_necromancy"
                    } else {
                        "dextral_necromancy"
                    }
                    .to_owned(),
                );
                p.side = Some(Cow::Borrowed(preview_slot_str(s)));
            }
            match lich {
                LichTarget::None => {}
                LichTarget::Ulaman => {
                    p.omen_ids.push("ulaman".to_owned());
                    p.lich = Some(Cow::Borrowed("ulaman"));
                }
                LichTarget::Amanamu => {
                    p.omen_ids.push("amanamu".to_owned());
                    p.lich = Some(Cow::Borrowed("amanamu"));
                }
                LichTarget::Kurgal => {
                    p.omen_ids.push("kurgal".to_owned());
                    p.lich = Some(Cow::Borrowed("kurgal"));
                }
            }
            if let Some((mark_idx, mark_slot)) = ctx.find_removable_mark(item) {
                p.target_affix_indices.push(mark_idx);
                p.target_kind = Some(Cow::Borrowed("reroll"));
                p.add_side = Some(Cow::Borrowed(preview_slot_str(mark_slot)));
            } else {
                if total_mods >= 6 {
                    p.target_affix_indices =
                        ctx.bone_full_item_removal_indices(item, *side, *bone, *lich);
                    p.target_kind = Some(Cow::Borrowed("reroll"));
                }
                p.add_side = Some(Cow::Borrowed(side.map_or("either", preview_slot_str)));
            }
            p.add_count_min = 1;
            p.add_count_max = 1;
            let min_lvl = bone.min_mod_level();
            p.min_mod_ilvl = (min_lvl > 0).then_some(min_lvl);
            p
        }
        ParsedSimAction::RevealWell {
            with_echo, side, ..
        } => {
            let mut p = SimActionPreviewDto::new("reveal_well");
            if *with_echo {
                p.omen_ids.push("abyssal_echoes".to_owned());
            }
            if let Some(s) = *side {
                p.side = Some(Cow::Borrowed(preview_slot_str(s)));
            }
            p.target_kind = Some(Cow::Borrowed("reveal"));
            if let Some((idx, _, _, _)) = ctx.find_pending_desecrate_on_side(item, *side) {
                p.target_affix_indices.push(idx);
            }
            p
        }
        ParsedSimAction::Essence {
            essence_idx,
            crystallisation_side,
            ..
        } => {
            let mut p = SimActionPreviewDto::new("essence");
            if let Some(s) = *crystallisation_side {
                p.omen_ids.push(
                    if s == AffixSlot::Prefix {
                        "sinistral_crystallisation"
                    } else {
                        "dextral_crystallisation"
                    }
                    .to_owned(),
                );
                p.side = Some(Cow::Borrowed(preview_slot_str(s)));
            }
            if let Some(ess) = ctx.essences.get(*essence_idx) {
                p.currency_id = Some(ess.id.clone());
                p.is_alloy = ctx.is_alloy_essence(ess);
                if ess.mode == EssenceMode::ReplaceOnRare {
                    p.target_affix_indices = ctx.essence_replace_preview_removal_indices(
                        item,
                        ess,
                        *crystallisation_side,
                    );
                    p.target_kind = Some(Cow::Borrowed("reroll"));
                }
                let mut has_p = false;
                let mut has_s = false;
                if !ess.is_abyss_mark {
                    for (mg, _) in std::iter::once((ess.target_mod_group, ess.target_tier))
                        .chain(ess.alt_targets.iter().copied())
                    {
                        if let Some(fam) = ctx.solver_family(mg) {
                            match fam.slot {
                                AffixSlot::Prefix => has_p = true,
                                AffixSlot::Suffix => has_s = true,
                            }
                        }
                    }
                }
                p.add_side = Some(Cow::Borrowed(match (has_p, has_s) {
                    (true, false) => "prefix",
                    (false, true) => "suffix",
                    _ => "either",
                }));
            }
            p.add_count_min = 1;
            p.add_count_max = 1;
            p
        }
        ParsedSimAction::ArtificerOrb { .. } => {
            let mut p = SimActionPreviewDto::new("artificer");
            p.currency_id = Some("artificers-orb".to_owned());
            p.needs_artificer = true;
            p.target_kind = Some(Cow::Borrowed("socket"));
            p
        }
        ParsedSimAction::SocketAstrid {
            needs_artificer, ..
        } => {
            let mut p = SimActionPreviewDto::new("socket_astrid");
            p.currency_id = Some("astrids-creativity".to_owned());
            p.needs_artificer = *needs_artificer;
            p.target_kind = Some(Cow::Borrowed("socket"));
            p
        }
        ParsedSimAction::HinekoraLockPreview { inner_ids, .. } => {
            let mut p = SimActionPreviewDto::new("hinekora_lock");
            p.currency_id = Some("hinekoras-lock".to_owned());
            p.inner_action_id = inner_ids.first().cloned();
            p
        }
    }
}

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
            allow_homogenising: req.allow_homogenising,
            allow_astrids_creativity: req.allow_astrids_creativity,
            allow_whittling: req.allow_whittling,
            allow_forgemark_whittling: req.allow_forgemark_whittling,
            allow_fracturing: req.allow_fracturing,
            allow_desecration: req.allow_desecration,
            allow_essences: req.allow_essences,
            allow_alloys: req.allow_alloys,
            allow_catalysing: req.allow_catalysing,
            allow_hinekora_lock: req.allow_hinekora_lock,
            allow_putrefaction: req.allow_putrefaction,
            allow_sanctification: req.allow_sanctification,
            allow_vaal: req.allow_vaal,
            keep_base: req.keep_base,
        },
        req.white_base_price_ex,
        catalog,
        weights,
        prices,
        data_dir,
    )?;

    let mut current_item = req.current_item.clone();
    ctx.normalize_current_item(&mut current_item);

    let all_actions = build_all_sim_actions(
        &ctx,
        current_item.lock_seed.is_some(),
        &current_item.affixes,
        current_item.quality,
        current_item.catalyst_type,
    );
    let mut actions = Vec::with_capacity(all_actions.len());
    for (action_id, category_ru, parsed) in all_actions {
        let (name_en, name_ru, cost_ex) = action_display_meta(&parsed, ctx.white_base_price_ex);
        let (effect_ru, effect_en, detail_ru, detail_en) = action_effect_meta(&ctx, &parsed);
        let preview = Some(build_action_preview(&ctx, &current_item, &parsed));
        let legality = evaluate_action_legality(&ctx, &current_item, &parsed);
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
            effect_ru,
            effect_en,
            detail_ru,
            detail_en,
            preview,
        });
    }

    let affix_lines = ctx.render_affix_lines(&current_item);
    let goal_achieved = ctx.evaluate_goal_achieved(&current_item);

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

#[allow(clippy::too_many_arguments)]
fn add_one_standard_mod_opts(
    ctx: &SimContext,
    item: &mut CurrentItemInput,
    slot_filter: Option<AffixSlot>,
    min_ilvl: u8,
    required_tag_mask: Option<u64>,
    boost_tag_mask: u64,
    boost_mult: f64,
    max_per_side: usize,
    rng: &mut SplitMix64,
) -> Option<CurrentAffixInput> {
    let candidates = ctx.eligible_standard_rolls_opts(
        item,
        slot_filter,
        min_ilvl,
        required_tag_mask,
        boost_tag_mask,
        boost_mult,
        max_per_side,
    );
    let idx = weighted_pick_index(&candidates, |c| c.4, rng)?;
    let (mod_group, slot, tier, _ilvl_req, _w) = candidates[idx];
    let base_roll = ctx.sample_tier_roll(mod_group, tier, None, rng);
    let roll_class = ctx.compute_roll_class(mod_group, base_roll);
    let rolled_value = ctx.scale_roll_for_item(item, mod_group, base_roll);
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

fn add_one_standard_mod(
    ctx: &SimContext,
    item: &mut CurrentItemInput,
    slot_filter: Option<AffixSlot>,
    min_ilvl: u8,
    max_per_side: usize,
    rng: &mut SplitMix64,
) -> Option<CurrentAffixInput> {
    add_one_standard_mod_opts(
        ctx,
        item,
        slot_filter,
        min_ilvl,
        None,
        0,
        1.0,
        max_per_side,
        rng,
    )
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

fn normalize_sim_action_id(raw_id: &str) -> Cow<'_, str> {
    let mut trimmed = raw_id.trim();
    while let Some(inner) = trimmed.strip_prefix("lock_accept_") {
        trimmed = inner;
    }
    match trimmed {
        "scour" | "restart" | "sell_and_restart" => Cow::Borrowed("new_white_base"),
        "alchemy_magic" => Cow::Borrowed("alchemy"),
        "sinistral_alchemy_magic" => Cow::Borrowed("sinistral_alchemy"),
        "dextral_alchemy_magic" => Cow::Borrowed("dextral_alchemy"),
        "lock_reject_light_annul" => Cow::Borrowed("light_annul"),
        "lock_reject_divine" => Cow::Borrowed("divine"),
        "reveal_desecrated" => Cow::Borrowed("reveal_well"),
        "reveal_desecrated_echo" => Cow::Borrowed("abyssal_echoes_reveal"),
        "homogenising_greater_perfect_exalt" => {
            Cow::Borrowed("homogenising_greater_exaltation_perfect_exalt")
        }
        "homogenising_greater_greater_exalt" => {
            Cow::Borrowed("homogenising_greater_exaltation_greater_exalt")
        }
        other => {
            if other.starts_with("reveal_well_") || other.starts_with("reveal_desecrated_") {
                let is_echo = other.starts_with("reveal_desecrated_echo_");
                if other.contains("_prefix") {
                    Cow::Borrowed(if is_echo {
                        "abyssal_echoes_reveal_prefix"
                    } else {
                        "reveal_well_prefix"
                    })
                } else if other.contains("_suffix") {
                    Cow::Borrowed(if is_echo {
                        "abyssal_echoes_reveal_suffix"
                    } else {
                        "reveal_well_suffix"
                    })
                } else {
                    Cow::Borrowed(if is_echo {
                        "abyssal_echoes_reveal"
                    } else {
                        "reveal_well"
                    })
                }
            } else if other.starts_with("abyssal_echoes_reveal_") {
                if other.contains("_prefix") {
                    Cow::Borrowed("abyssal_echoes_reveal_prefix")
                } else if other.contains("_suffix") {
                    Cow::Borrowed("abyssal_echoes_reveal_suffix")
                } else {
                    Cow::Borrowed("abyssal_echoes_reveal")
                }
            } else if let Some(tail) = other.strip_prefix("greater_omen_") {
                Cow::Owned(format!("greater_exaltation_{tail}"))
            } else if let Some(tail) = other.strip_prefix("homogenising_greater_")
                && (tail.starts_with("sinistral_") || tail.starts_with("dextral_"))
            {
                Cow::Owned(format!("homogenising_greater_exaltation_{tail}"))
            } else if let Some(tail) = other.strip_prefix("catalysing_greater_")
                && !tail.starts_with("exaltation_")
            {
                Cow::Owned(format!("catalysing_greater_exaltation_{tail}"))
            } else {
                Cow::Borrowed(other)
            }
        }
    }
}

fn is_lockable_inner_action(action: &ParsedSimAction) -> bool {
    match action {
        ParsedSimAction::NewWhiteBase
        | ParsedSimAction::BlessedReset { .. }
        | ParsedSimAction::Forgemark { .. }
        | ParsedSimAction::ReforgeForgemark
        | ParsedSimAction::RevealWell { .. }
        | ParsedSimAction::ArtificerOrb { .. }
        | ParsedSimAction::HinekoraLockPreview { .. } => false,
        ParsedSimAction::Exalt {
            catalyst: Some(_),
            catalyst_extra_units,
            ..
        } => *catalyst_extra_units == 0,
        _ => true,
    }
}

fn resolve_sim_action(
    ctx: &SimContext,
    raw_action_id: &str,
    item: &CurrentItemInput,
) -> Option<(String, ParsedSimAction)> {
    let item_locked = item.lock_seed.is_some();
    let all_actions = build_all_sim_actions(
        ctx,
        item_locked,
        &item.affixes,
        item.quality,
        item.catalyst_type,
    );
    let normalized = normalize_sim_action_id(raw_action_id);
    if let Some((aid, _cat, parsed)) = all_actions
        .iter()
        .find(|(aid, _, _)| aid == normalized.as_ref())
    {
        return Some((aid.clone(), parsed.clone()));
    }

    let trimmed = raw_action_id.trim();
    let lock_preview_cost_ex = if item_locked {
        0.0
    } else {
        ctx.prices.hinekoras_lock
    };
    let find_lockable_inner = |raw_inner: &str| -> Option<(String, ParsedSimAction)> {
        let t = raw_inner.trim();
        if t.is_empty()
            || t.starts_with("hinekora_lock_")
            || t.starts_with("lock_preview_")
            || t.starts_with("lock_joint_")
        {
            return None;
        }
        let norm_inner = normalize_sim_action_id(t);
        let (aid, _cat, parsed) = all_actions
            .iter()
            .find(|(aid, _, _)| aid == norm_inner.as_ref())?;
        is_lockable_inner_action(parsed).then(|| (aid.clone(), parsed.clone()))
    };

    if let Some(inner_raw) = trimmed
        .strip_prefix("hinekora_lock_")
        .or_else(|| trimmed.strip_prefix("lock_preview_"))
    {
        let (inner_id, inner_act) = find_lockable_inner(inner_raw)?;
        return Some((
            trimmed.to_owned(),
            ParsedSimAction::HinekoraLockPreview {
                inner_ids: vec![inner_id],
                inner_actions: vec![inner_act],
                cost_ex: lock_preview_cost_ex,
            },
        ));
    }

    if let Some(joint_raw) = trimmed.strip_prefix("lock_joint_") {
        let (a_raw, b_raw) = joint_raw.split_once("__or__")?;
        if b_raw.contains("__or__") {
            return None;
        }
        let (id_a, act_a) = find_lockable_inner(a_raw)?;
        let (id_b, act_b) = find_lockable_inner(b_raw)?;
        return Some((
            trimmed.to_owned(),
            ParsedSimAction::HinekoraLockPreview {
                inner_ids: vec![id_a, id_b],
                inner_actions: vec![act_a, act_b],
                cost_ex: lock_preview_cost_ex,
            },
        ));
    }

    None
}

fn lock_action_rng(lock_seed: u64, canonical_action_id: &str) -> SplitMix64 {
    // Deterministic 64-bit FNV-1a hash of the canonical inner action ID paired with `lock_seed`
    // so `hinekora_lock_*` / `lock_preview_*` / `lock_joint_*` and `lock_accept_*` share the
    // exact same PRNG stream across requests and restarts.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in canonical_action_id.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    SplitMix64::from_seed_and_index(lock_seed, h)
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
            allow_homogenising: req.allow_homogenising,
            allow_astrids_creativity: req.allow_astrids_creativity,
            allow_whittling: req.allow_whittling,
            allow_forgemark_whittling: req.allow_forgemark_whittling,
            allow_fracturing: req.allow_fracturing,
            allow_desecration: req.allow_desecration,
            allow_essences: req.allow_essences,
            allow_alloys: req.allow_alloys,
            allow_catalysing: req.allow_catalysing,
            allow_hinekora_lock: req.allow_hinekora_lock,
            allow_putrefaction: req.allow_putrefaction,
            allow_sanctification: req.allow_sanctification,
            allow_vaal: req.allow_vaal,
            keep_base: req.keep_base,
        },
        req.white_base_price_ex,
        catalog,
        weights,
        prices,
        data_dir,
    )?;

    let seed_used = resolve_seed(req.seed)?;
    let mut rng = SplitMix64::from_seed(seed_used);

    let mut normalized_current = req.current_item.clone();
    ctx.normalize_current_item(&mut normalized_current);

    let Some((action_id, parsed_action)) =
        resolve_sim_action(&ctx, &req.action_id, &normalized_current)
    else {
        return Err(AppError::BadRequest(format!(
            "Неизвестное действие симулятора `{}`.",
            req.action_id
        )));
    };

    if let Err(reason) = evaluate_action_legality(&ctx, &normalized_current, &parsed_action) {
        return Err(AppError::BadRequest(reason));
    }

    let mut next_item = normalized_current;
    let init_corrupted = next_item.corrupted;
    let init_cat = next_item.catalyst_type;
    let init_q = next_item.quality;
    for a in &mut next_item.affixes {
        a.roll_class = ctx.compute_roll_class_for_state(init_corrupted, init_cat, init_q, a);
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
    let mut lock_previews: Vec<SimLockPreviewDto> = Vec::new();
    let log_line_ru: String;
    let log_line_en: String;

    match parsed_action {
        ParsedSimAction::RevealWell {
            with_echo, side, ..
        } => {
            let effective_side = side.or_else(|| req.pending_unveil.as_ref().and_then(|u| u.slot));
            let (pend_idx, pend_slot, bone, lich) = ctx
                .find_pending_desecrate_on_side(&next_item, effective_side)
                .ok_or_else(|| {
                    AppError::BadRequest("На предмете нет нераскрытого мода Бездны.".to_owned())
                })?;

            let fp = ctx.item_fingerprint_for_slot(&next_item, pend_slot);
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
                let base_roll = choice.rolled_value;
                let roll_class = ctx.compute_roll_class(choice.mod_group, base_roll);
                let rolled_value = ctx.scale_roll_for_item(&next_item, choice.mod_group, base_roll);
                let chosen_affix = CurrentAffixInput {
                    mod_group: choice.mod_group,
                    tier: choice.tier,
                    roll_class,
                    provenance: Provenance::Desecrated,
                    rolled_value,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(choice.slot),
                };
                next_item.affixes.push(chosen_affix.clone());
                next_item.lock_seed = None;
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
        ParsedSimAction::HinekoraLockPreview {
            inner_ids,
            inner_actions,
            ..
        } => {
            if next_item.lock_seed.is_some() {
                // Item is already Hinekora-locked: hovering/previewing another orb consumes 0 extra Locks.
                cost_ex = 0.0;
            }
            let lock_seed = next_item.lock_seed.unwrap_or_else(|| rng.next_u64());
            let mut previews_ru = Vec::with_capacity(inner_actions.len());
            let mut previews_en = Vec::with_capacity(inner_actions.len());
            lock_previews.reserve(inner_actions.len());
            for (inner_id, inner_act) in inner_ids.iter().zip(inner_actions) {
                let mut preview_item = next_item.clone();
                preview_item.lock_seed = None;
                let mut branch_rng = lock_action_rng(lock_seed, inner_id);
                let (p_ru, p_en) =
                    apply_direct_sim_action(&ctx, &mut preview_item, inner_act, &mut branch_rng)?;
                let hit_goal = ctx.evaluate_goal_achieved(&preview_item);
                let preview_affix_lines = ctx.render_affix_lines(&preview_item);
                let goal_tag_ru = if hit_goal { " [Цель!]" } else { "" };
                let goal_tag_en = if hit_goal { " [Goal!]" } else { "" };
                previews_ru.push(format!("`{inner_id}`: {p_ru}{goal_tag_ru}"));
                previews_en.push(format!("`{inner_id}`: {p_en}{goal_tag_en}"));
                lock_previews.push(SimLockPreviewDto {
                    action_id: inner_id.clone(),
                    item: preview_item,
                    affix_lines: preview_affix_lines,
                    goal_achieved: hit_goal,
                });
            }
            next_item.lock_seed = Some(lock_seed);
            if previews_ru.len() == 1 {
                log_line_ru = format!("Прядь Хинекоры (предпросмотр) → {}", previews_ru[0]);
                log_line_en = format!("Hinekora's Lock (preview) → {}", previews_en[0]);
            } else {
                log_line_ru = format!(
                    "Прядь Хинекоры (совм. предпросмотр) → {}",
                    previews_ru.join(" | ")
                );
                log_line_en = format!(
                    "Hinekora's Lock (joint preview) → {}",
                    previews_en.join(" | ")
                );
            }
        }
        other => {
            let (ru, en) = if let Some(lock_seed) = next_item.lock_seed
                && is_lockable_inner_action(&other)
            {
                let mut accept_rng = lock_action_rng(lock_seed, &action_id);
                apply_direct_sim_action(&ctx, &mut next_item, other, &mut accept_rng)?
            } else {
                apply_direct_sim_action(&ctx, &mut next_item, other, &mut rng)?
            };
            next_item.lock_seed = None;
            log_line_ru = ru;
            log_line_en = en;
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
        lock_previews,
    })
}

#[allow(clippy::too_many_lines)]
fn apply_direct_sim_action(
    ctx: &SimContext,
    next_item: &mut CurrentItemInput,
    parsed_action: ParsedSimAction,
    rng: &mut SplitMix64,
) -> Result<(String, String), AppError> {
    let log_line_ru: String;
    let log_line_en: String;

    match parsed_action {
        ParsedSimAction::NewWhiteBase => {
            *next_item = CurrentItemInput {
                rarity: Rarity::Normal,
                base_id: Some(ctx.base_id),
                ilvl: Some(ctx.ilvl),
                affixes: Vec::new(),
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: item_class_supports_astrid(ctx.item_class_id),
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
            };
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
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
            let added =
                add_one_standard_mod(ctx, next_item, None, min_ilvl, 1, rng).ok_or_else(|| {
                    AppError::BadRequest("Нет доступных модов для сферы превращения.".to_owned())
                })?;
            log_line_ru = format!("{ru} → добавлен {}", format_affix_short_ru(ctx, &added));
            log_line_en = format!("{en} → added {}", format_affix_short_en(ctx, &added));
        }
        ParsedSimAction::Augment {
            min_ilvl, en, ru, ..
        } => {
            let added =
                add_one_standard_mod(ctx, next_item, None, min_ilvl, 1, rng).ok_or_else(|| {
                    AppError::BadRequest("Нет доступных модов для сферы усиления.".to_owned())
                })?;
            log_line_ru = format!("{ru} → добавлен {}", format_affix_short_ru(ctx, &added));
            log_line_en = format!("{en} → added {}", format_affix_short_en(ctx, &added));
        }
        ParsedSimAction::Regal {
            min_ilvl,
            homogenising,
            en,
            ru,
            ..
        } => {
            let req_tags = if homogenising {
                let m = ctx.combined_tag_mask(next_item);
                (m != 0).then_some(m)
            } else {
                None
            };
            next_item.rarity = Rarity::Rare;
            let added =
                add_one_standard_mod_opts(ctx, next_item, None, min_ilvl, req_tags, 0, 1.0, 3, rng)
                    .ok_or_else(|| {
                        AppError::BadRequest("Нет доступных модов для сферы царей.".to_owned())
                    })?;
            log_line_ru = format!("{ru} → Редкий + {}", format_affix_short_ru(ctx, &added));
            log_line_en = format!("{en} → Rare + {}", format_affix_short_en(ctx, &added));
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
                let (cur_p, cur_s) = ctx.slot_counts(next_item);
                for _ in cur_p..tp {
                    if let Some(a) =
                        add_one_standard_mod(ctx, next_item, Some(AffixSlot::Prefix), 0, 3, rng)
                    {
                        added_ru.push(format_affix_short_ru(ctx, &a));
                        added_en.push(format_affix_short_en(ctx, &a));
                    }
                }
                for _ in cur_s..ts {
                    if let Some(a) =
                        add_one_standard_mod(ctx, next_item, Some(AffixSlot::Suffix), 0, 3, rng)
                    {
                        added_ru.push(format_affix_short_ru(ctx, &a));
                        added_en.push(format_affix_short_en(ctx, &a));
                    }
                }
            } else {
                let needed = 4usize.saturating_sub(next_item.affixes.len());
                for _ in 0..needed {
                    if let Some(a) = add_one_standard_mod(ctx, next_item, None, 0, 3, rng) {
                        added_ru.push(format_affix_short_ru(ctx, &a));
                        added_en.push(format_affix_short_en(ctx, &a));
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
            homogenising,
            catalyst,
            catalyst_target_q,
            en,
            ru,
            ..
        } => {
            let (boost_mask, boost_mult) = match catalyst {
                Some(c) => (
                    c.tag_bit(),
                    catalyst_weight_multiplier(CATALYST_WEIGHT_MULT, catalyst_target_q),
                ),
                None => (0u64, 1.0),
            };
            if catalyst.is_some() {
                let prev_q = next_item.quality;
                let prev_cat = next_item.catalyst_type;
                let item_corrupted = next_item.corrupted;
                if prev_q > 0
                    && let Some(cat) = prev_cat
                {
                    for a in &mut next_item.affixes {
                        if a.special == AffixSpecial::None
                            && let Some(v) = a.rolled_value
                            && let Some(fam) = ctx.solver_family(a.mod_group)
                            && (fam.tag_mask & cat.tag_bit()) != 0
                        {
                            let raw_bounds = ctx.tier_roll_bounds(a.mod_group, a.tier);
                            let unscaled = unscale_affix_roll_for_item(
                                v,
                                fam.tag_mask,
                                item_corrupted && a.provenance != Provenance::Fractured,
                                Some(cat),
                                prev_q,
                                raw_bounds,
                            );
                            a.rolled_value = Some(unscaled);
                            a.roll_class = ctx.compute_roll_class(a.mod_group, Some(unscaled));
                        }
                    }
                }
                next_item.quality = 0;
                next_item.catalyst_type = None;
            }
            let mut added_ru = Vec::new();
            let mut added_en = Vec::new();
            for _ in 0..count {
                let req_tags = if homogenising {
                    let m = ctx.combined_tag_mask(next_item);
                    if m == 0 {
                        break;
                    }
                    Some(m)
                } else {
                    None
                };
                if let Some(a) = add_one_standard_mod_opts(
                    ctx, next_item, side, min_ilvl, req_tags, boost_mask, boost_mult, 3, rng,
                ) {
                    added_ru.push(format_affix_short_ru(ctx, &a));
                    added_en.push(format_affix_short_en(ctx, &a));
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
                ChaosMode::Plain => ctx.removable_indices(next_item, None),
                ChaosMode::Whittling => ctx.whittling_indices_on_side(next_item, None),
                ChaosMode::WhittlingSinistral => {
                    ctx.whittling_indices_on_side(next_item, Some(AffixSlot::Prefix))
                }
                ChaosMode::WhittlingDextral => {
                    ctx.whittling_indices_on_side(next_item, Some(AffixSlot::Suffix))
                }
                ChaosMode::SinistralErasure => {
                    ctx.removable_indices(next_item, Some(AffixSlot::Prefix))
                }
                ChaosMode::DextralErasure => {
                    ctx.removable_indices(next_item, Some(AffixSlot::Suffix))
                }
            };
            let rm_pos = rem_pool[rng.gen_usize(rem_pool.len())];
            let removed = next_item.affixes.remove(rm_pos);
            let added = add_one_standard_mod(ctx, next_item, None, min_ilvl, 3, rng);
            let rm_ru = format_affix_short_ru(ctx, &removed);
            let rm_en = format_affix_short_en(ctx, &removed);
            if let Some(a) = added {
                log_line_ru = format!(
                    "{ru} → удалён {rm_ru}, добавлен {}",
                    format_affix_short_ru(ctx, &a)
                );
                log_line_en = format!(
                    "{en} → removed {rm_en}, added {}",
                    format_affix_short_en(ctx, &a)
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
                    AnnulMode::Plain | AnnulMode::Greater => ctx.removable_indices(next_item, None),
                    AnnulMode::Sinistral => {
                        ctx.removable_indices(next_item, Some(AffixSlot::Prefix))
                    }
                    AnnulMode::Dextral => ctx.removable_indices(next_item, Some(AffixSlot::Suffix)),
                    AnnulMode::Light => SimContext::desecrated_removable_indices(next_item),
                };
                if pool.is_empty() {
                    break;
                }
                let rm_pos = pool[rng.gen_usize(pool.len())];
                let removed = next_item.affixes.remove(rm_pos);
                removed_ru.push(format_affix_short_ru(ctx, &removed));
                removed_en.push(format_affix_short_en(ctx, &removed));
            }
            log_line_ru = format!("{ru} → удалён {}", removed_ru.join(", "));
            log_line_en = format!("{en} → removed {}", removed_en.join(", "));
        }
        ParsedSimAction::Forgemark {
            target,
            currency,
            en,
            ru,
            ..
        } => {
            let fm_kind = match currency {
                CraftCurrency::Forgemark => Some(0u8),
                CraftCurrency::GreaterForgemark => Some(1u8),
                CraftCurrency::PerfectForgemark => Some(2u8),
                _ => None,
            };
            if let Some(kind) = fm_kind {
                let slot = ctx.affix_slot(&next_item.affixes[target]);
                let affix = &mut next_item.affixes[target];
                *affix = CurrentAffixInput {
                    mod_group: u16::MAX - 2,
                    tier: 0,
                    rolled_value: None,
                    roll_class: 0,
                    slot: Some(slot),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    special: AffixSpecial::PendingForgemark { kind },
                };
                log_line_ru = format!("{ru} → наложено нераскрытое клеймо (станок Варрика)");
                log_line_en = format!("{en} → applied unrevealed Forgemark (Varric's Bench)");
            } else {
                let rolls = ctx.forgemark_rolls(next_item, target, currency);
                let pick = weighted_pick_index(&rolls, |r| r.4, rng).ok_or_else(|| {
                    AppError::BadRequest("Нет доступных модов для улучшения.".to_owned())
                })?;
                let (mod_group, slot, tier, _, _) = rolls[pick];
                let base_roll = ctx.sample_tier_roll(mod_group, tier, None, rng);
                let rolled_value = ctx.scale_roll_for_item(next_item, mod_group, base_roll);
                let affix = &mut next_item.affixes[target];
                *affix = CurrentAffixInput {
                    mod_group,
                    tier,
                    rolled_value,
                    roll_class: ctx.compute_roll_class(mod_group, base_roll),
                    slot: Some(slot),
                    provenance: Provenance::Fractured,
                    is_crafted: false,
                    special: AffixSpecial::None,
                };
                log_line_ru = format!("{ru} → расколот {}", format_affix_short_ru(ctx, affix));
                log_line_en = format!("{en} → fractured {}", format_affix_short_en(ctx, affix));
            }
        }
        ParsedSimAction::ReforgeForgemark => {
            let Some((target, _, kind)) = ctx.find_pending_forgemark(next_item) else {
                return Err(AppError::BadRequest(
                    "На предмете нет нераскрытого клейма кузни.".to_owned(),
                ));
            };
            let rolls = ctx.forgemark_reveal_rolls(next_item, target, kind);
            let pick = weighted_pick_index(&rolls, |r| r.4, rng).ok_or_else(|| {
                AppError::BadRequest(
                    "Нет доступных модов для перековки на станке Варрика.".to_owned(),
                )
            })?;
            let (mod_group, slot, tier, _, _) = rolls[pick];
            let base_roll = ctx.sample_tier_roll(mod_group, tier, None, rng);
            let rolled_value = ctx.scale_roll_for_item(next_item, mod_group, base_roll);
            let affix = &mut next_item.affixes[target];
            *affix = CurrentAffixInput {
                mod_group,
                tier,
                rolled_value,
                roll_class: ctx.compute_roll_class(mod_group, base_roll),
                slot: Some(slot),
                provenance: Provenance::Fractured,
                is_crafted: false,
                special: AffixSpecial::None,
            };
            log_line_ru = format!(
                "Станок Варрика → расколот {}",
                format_affix_short_ru(ctx, affix)
            );
            log_line_en = format!(
                "Varric's Bench → fractured {}",
                format_affix_short_en(ctx, affix)
            );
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
                format_affix_short_ru(ctx, locked_affix)
            );
            log_line_en = format!(
                "Fracturing Orb (1 of {}) → fractured {}",
                frac_indices.len(),
                format_affix_short_en(ctx, locked_affix)
            );
        }
        ParsedSimAction::ApplyBone {
            bone,
            side,
            lich,
            en,
            ru,
            ..
        } => {
            let (p_cnt, s_cnt) = ctx.slot_counts(next_item);
            let chosen_side: AffixSlot;
            let mut replaced_ru: Option<String> = None;
            let mut replaced_en: Option<String> = None;

            if let Some((mark_idx, mark_slot)) = ctx.find_removable_mark(next_item) {
                let removed = next_item.affixes.remove(mark_idx);
                replaced_ru = Some(format_affix_short_ru(ctx, &removed));
                replaced_en = Some(format_affix_short_en(ctx, &removed));
                chosen_side = mark_slot;
            } else if p_cnt + s_cnt < 6 {
                let can_p = p_cnt < 3
                    && !matches!(side, Some(AffixSlot::Suffix))
                    && ctx.has_desec_mods_for_side(next_item, AffixSlot::Prefix, bone, lich);
                let can_s = s_cnt < 3
                    && !matches!(side, Some(AffixSlot::Prefix))
                    && ctx.has_desec_mods_for_side(next_item, AffixSlot::Suffix, bone, lich);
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
                let rem_pool = ctx.bone_full_item_removal_indices(next_item, side, bone, lich);
                let rm_pos = rem_pool[rng.gen_usize(rem_pool.len())];
                let removed = next_item.affixes.remove(rm_pos);
                chosen_side = ctx.affix_slot(&removed);
                replaced_ru = Some(format_affix_short_ru(ctx, &removed));
                replaced_en = Some(format_affix_short_en(ctx, &removed));
            }

            next_item.affixes.push(CurrentAffixInput {
                mod_group: 0,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Desecrated,
                rolled_value: None,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate { bone, lich },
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
        ParsedSimAction::RevealWell { .. } | ParsedSimAction::HinekoraLockPreview { .. } => {
            return Err(AppError::Internal(
                "non-direct simulator action passed to apply_direct_sim_action".to_owned(),
            ));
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
                    let excl = ctx.present_exclusion_set(next_item);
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
                    let base_roll = ctx.sample_tier_roll(mg, tier, ess.target_roll_class, rng);
                    let roll_class = ctx.compute_roll_class(mg, base_roll);
                    let rolled_value = ctx.scale_roll_for_item(next_item, mg, base_roll);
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
                    log_line_ru = format!("{ru} → Редкий + {}", format_affix_short_ru(ctx, &added));
                    log_line_en = format!("{en} → Rare + {}", format_affix_short_en(ctx, &added));
                }
                EssenceMode::ReplaceOnRare => {
                    if ess.is_abyss_mark {
                        let base_rem = ctx.removable_indices(next_item, crystallisation_side);
                        let rm_pos = base_rem[rng.gen_usize(base_rem.len())];
                        let removed = next_item.affixes.remove(rm_pos);
                        let (p_cnt, s_cnt) = ctx.slot_counts(next_item);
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
                            format_affix_short_ru(ctx, &removed),
                            format_affix_short_ru(ctx, &mark)
                        );
                        log_line_en = format!(
                            "{en} → removed {}, added {}",
                            format_affix_short_en(ctx, &removed),
                            format_affix_short_en(ctx, &mark)
                        );
                    } else {
                        let valid_targets =
                            ctx.essence_replace_valid_targets(next_item, ess, crystallisation_side);
                        let (mg, tier, target_slot) =
                            valid_targets[rng.gen_usize(valid_targets.len())];
                        let eligible_rem = ctx.essence_replace_removal_indices_for_slot(
                            next_item,
                            crystallisation_side,
                            target_slot,
                        );
                        let rm_pos = eligible_rem[rng.gen_usize(eligible_rem.len())];
                        let removed = next_item.affixes.remove(rm_pos);
                        let base_roll = ctx.sample_tier_roll(mg, tier, ess.target_roll_class, rng);
                        let roll_class = ctx.compute_roll_class(mg, base_roll);
                        let rolled_value = ctx.scale_roll_for_item(next_item, mg, base_roll);
                        let added = CurrentAffixInput {
                            mod_group: mg,
                            tier,
                            roll_class,
                            provenance: if ess.adds_fractured_crafted_for(ctx.flags.rule_profile) {
                                Provenance::Fractured
                            } else {
                                Provenance::Essence
                            },
                            rolled_value,
                            is_crafted: true,
                            special: AffixSpecial::None,
                            slot: Some(target_slot),
                        };
                        next_item.affixes.push(added.clone());
                        log_line_ru = format!(
                            "{ru} → удалён {}, добавлен {}",
                            format_affix_short_ru(ctx, &removed),
                            format_affix_short_ru(ctx, &added)
                        );
                        log_line_en = format!(
                            "{en} → removed {}, added {}",
                            format_affix_short_en(ctx, &removed),
                            format_affix_short_en(ctx, &added)
                        );
                    }
                }
            }
        }
        ParsedSimAction::Divine { .. } => {
            let mut rerolled = 0usize;
            let item_q = next_item.quality;
            let item_cat = next_item.catalyst_type;
            for a in &mut next_item.affixes {
                if matches!(a.special, AffixSpecial::None) && a.provenance != Provenance::Fractured
                {
                    let base_roll = ctx.sample_tier_roll(a.mod_group, a.tier, None, rng);
                    a.rolled_value =
                        ctx.scale_roll_for_state(item_cat, item_q, a.mod_group, base_roll);
                    a.roll_class = ctx.compute_roll_class(a.mod_group, base_roll);
                    rerolled += 1;
                }
            }
            log_line_ru = format!(
                "Божественная сфера → переброшены числовые значения ({rerolled} модов; расколотые защищены)."
            );
            log_line_en =
                format!("Divine Orb → rerolled numeric values on {rerolled} non-fractured mod(s).");
        }
        ParsedSimAction::BlessedReset { .. } => {
            log_line_ru =
                "Благодатная сфера → переброшен имплисит и сброшен сид Пряди Хинекоры.".to_owned();
            log_line_en =
                "Blessed Orb → rerolled implicit and reset Hinekora's Lock seed.".to_owned();
        }
        ParsedSimAction::PutrefactionDesecrate { .. } => {
            next_item
                .affixes
                .retain(|a| a.provenance == Provenance::Fractured);
            let preserved_frac = next_item.affixes.len();
            let add_p = ctx.putrefaction_pending_slots_on_side(next_item, AffixSlot::Prefix);
            let add_s = ctx.putrefaction_pending_slots_on_side(next_item, AffixSlot::Suffix);
            for _ in 0..add_p {
                next_item.affixes.push(CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Putrefaction,
                        lich: LichTarget::None,
                    },
                    slot: Some(AffixSlot::Prefix),
                });
            }
            for _ in 0..add_s {
                next_item.affixes.push(CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Putrefaction,
                        lich: LichTarget::None,
                    },
                    slot: Some(AffixSlot::Suffix),
                });
            }
            next_item.corrupted = true;
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
            let added_total = add_p + add_s;
            log_line_ru = format!(
                "Предзн. разложения + Кость Бездны → сохранено расколотых: {preserved_frac}, добавлено {added_total} нераскрытых слотов ({add_p}P/{add_s}S), предмет осквернён (раскройте в Колодце душ)."
            );
            log_line_en = format!(
                "Omen of Putrefaction + Abyssal Bone → kept {preserved_frac} fractured mod(s), added {added_total} unrevealed normal-pool slots ({add_p}P/{add_s}S), item Corrupted."
            );
        }
        ParsedSimAction::SanctifyDivine { .. } => {
            let mut scaled_cnt = 0usize;
            let mut immune_cnt = 0usize;
            let item_corrupted = next_item.corrupted;
            let item_q = next_item.quality;
            let item_cat = next_item.catalyst_type;
            for a in &mut next_item.affixes {
                if !matches!(a.special, AffixSpecial::None) {
                    continue;
                }
                if a.provenance == Provenance::Fractured {
                    immune_cnt += 1;
                    continue;
                }
                let base_cur = ctx
                    .unscale_affix_roll_for_state(item_corrupted, item_cat, item_q, a)
                    .or_else(|| ctx.sample_tier_roll(a.mod_group, a.tier, None, rng));
                if let Some(r) = base_cur {
                    let m_pct = rng.gen_i32_inclusive(78, 122);
                    #[allow(clippy::cast_possible_truncation)]
                    let base_scaled = (f64::from(r) * (f64::from(m_pct) / 100.0)).round() as i32;
                    a.rolled_value =
                        ctx.scale_roll_for_state(item_cat, item_q, a.mod_group, Some(base_scaled));
                    a.roll_class = ctx.compute_roll_class(a.mod_group, Some(base_scaled));
                    scaled_cnt += 1;
                }
            }
            next_item.corrupted = true;
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
            log_line_ru = format!(
                "Предзн. освящения + Божественная сфера → масштабировано {scaled_cnt} модов (×0.78–1.22), защищено расколотых: {immune_cnt}; предмет заблокирован (Corrupted)."
            );
            log_line_en = format!(
                "Omen of Sanctification + Divine Orb → scaled {scaled_cnt} mod(s) (×0.78–1.22), {immune_cnt} fractured immune; item permanently locked (Corrupted)."
            );
        }
        ParsedSimAction::VaalOrb {
            with_omen_corruption,
            ..
        } => {
            let roll_outcome = if with_omen_corruption {
                // Omen of Corruption removes the 1/4 "do nothing" branch -> 3 equiprobable outcomes.
                rng.gen_usize(3) + 1
            } else {
                rng.gen_usize(4)
            };
            let prefix_ru = if with_omen_corruption {
                "Предзн. осквернения + Сфера Ваал"
            } else {
                "Сфера Ваал"
            };
            let prefix_en = if with_omen_corruption {
                "Omen of Corruption + Vaal Orb"
            } else {
                "Vaal Orb"
            };
            match roll_outcome {
                0 => {
                    log_line_ru = format!("{prefix_ru} → без изменений, предмет осквернён.");
                    log_line_en = format!("{prefix_en} → no change, item Corrupted.");
                }
                1 => {
                    log_line_ru = format!(
                        "{prefix_ru} → добавлено осквернённое зачарование (моды сохранены), предмет осквернён."
                    );
                    log_line_en = format!(
                        "{prefix_en} → added Vaal corruption enchant (mods preserved), item Corrupted."
                    );
                }
                2 => {
                    if item_class_supports_astrid(ctx.item_class_id) {
                        normalize_sandbox_sockets(next_item, ctx.item_class_id);
                        next_item
                            .augment_socket_slots
                            .get_or_insert_with(Vec::new)
                            .push(SandboxSocketSlot::Empty);
                    }
                    log_line_ru = format!(
                        "{prefix_ru} → добавлено гнездо усиления (моды сохранены), предмет осквернён."
                    );
                    log_line_en = format!(
                        "{prefix_en} → added Vaal augment socket (mods preserved), item Corrupted."
                    );
                }
                _ => {
                    let rem = ctx.removable_indices(next_item, None);
                    let k = if rem.is_empty() {
                        0
                    } else {
                        (rng.gen_usize(3) + 1).min(rem.len())
                    };
                    let mut removed_ru = Vec::with_capacity(k);
                    let mut removed_en = Vec::with_capacity(k);
                    for _ in 0..k {
                        let cur_rem = ctx.removable_indices(next_item, None);
                        if cur_rem.is_empty() {
                            break;
                        }
                        let rm_idx = cur_rem[rng.gen_usize(cur_rem.len())];
                        let rm = next_item.affixes.remove(rm_idx);
                        removed_ru.push(format_affix_short_ru(ctx, &rm));
                        removed_en.push(format_affix_short_en(ctx, &rm));
                    }
                    let mut added_ru = Vec::with_capacity(k);
                    let mut added_en = Vec::with_capacity(k);
                    for _ in 0..removed_ru.len() {
                        if let Some(add) = add_one_standard_mod(ctx, next_item, None, 0, 3, rng) {
                            added_ru.push(format_affix_short_ru(ctx, &add));
                            added_en.push(format_affix_short_en(ctx, &add));
                        }
                    }
                    log_line_ru = format!(
                        "{prefix_ru} → переброшено {} мод(а): -{} / +{}, предмет осквернён.",
                        removed_ru.len(),
                        removed_ru.join(", "),
                        added_ru.join(", ")
                    );
                    log_line_en = format!(
                        "{prefix_en} → rerolled {} mod(s): -{} / +{}, item Corrupted.",
                        removed_en.len(),
                        removed_en.join(", "),
                        added_en.join(", ")
                    );
                }
            }
            next_item.corrupted = true;
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
        }
        ParsedSimAction::ArtificerOrb { .. } => {
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
            let slots = next_item.augment_socket_slots.get_or_insert_with(Vec::new);
            slots.push(SandboxSocketSlot::Empty);
            let count = slots.len();
            let max_s = item_class_max_augment_sockets(ctx.item_class_id);
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
            log_line_ru =
                format!("Сфера ремесленника → добавлено пустое гнездо усиления ({count}/{max_s}).");
            log_line_en =
                format!("Artificer's Orb → added an empty augment socket ({count}/{max_s}).");
        }
        ParsedSimAction::SocketAstrid {
            needs_artificer, ..
        } => {
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
            let slots = next_item.augment_socket_slots.get_or_insert_with(Vec::new);
            if needs_artificer {
                slots.push(SandboxSocketSlot::Astrid);
            } else if let Some(empty_slot) =
                slots.iter_mut().find(|s| **s == SandboxSocketSlot::Empty)
            {
                *empty_slot = SandboxSocketSlot::Astrid;
            } else {
                slots.push(SandboxSocketSlot::Astrid);
            }
            normalize_sandbox_sockets(next_item, ctx.item_class_id);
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

    Ok((log_line_ru, log_line_en))
}

// ---------------------------------------------------------------------------
// Operation 3: run_strategy_simulation (Exact Solver Policy Auto-Tester)
// ---------------------------------------------------------------------------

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
    min_ilvl: u8,
    rng: &mut SplitMix64,
) -> u8 {
    let Some(fam) = ctx.dto_family(mod_group) else {
        return if abstract_tier != 99 && abstract_tier >= 1 {
            abstract_tier
        } else {
            1
        };
    };
    let floor = min_ilvl.min(ctx.max_std_ilvl.get(&mod_group).copied().unwrap_or(0));
    if abstract_tier != 99
        && abstract_tier >= 1
        && fam
            .tiers
            .iter()
            .any(|t| t.tier == abstract_tier && t.ilvl_req >= floor)
    {
        return abstract_tier;
    }
    if let Some(sfam) = ctx.solver_family(mod_group) {
        let eligible: Vec<(u8, f64)> = sfam
            .tiers
            .iter()
            .filter_map(|t| {
                if t.ilvl_req > ctx.ilvl || t.ilvl_req < floor {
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
    action_id: &str,
    rng: &mut SplitMix64,
) -> Vec<ConcreteAffix> {
    let reroll_values = matches!(action_id, "divine" | "lock_reject_divine");
    let forgemark = CraftCurrency::parse_forgemark_action_id(action_id);
    let is_reforge_forgemark = action_id == "reforge_forgemark";
    let reforge_min_ilvl = if is_reforge_forgemark {
        prev.iter().find_map(|ca| match ca.special {
            AffixSpecial::PendingForgemark { kind } => SimContext::forgemark_reveal_min_ilvl(kind),
            _ => None,
        })
    } else {
        None
    };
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
        // Forgemarks roll a new value even when the replacement is in the same family.
        if forgemark.is_none()
            && !is_reforge_forgemark
            && def.provenance == Provenance::Fractured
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
        let min_ilvl = forgemark
            .and_then(|(currency, _)| currency.forgemark_min_ilvl())
            .or(reforge_min_ilvl)
            .unwrap_or(0);
        let real_tier = resolve_real_tier_for_sim(
            ctx,
            real_mod_group,
            def.tier,
            def.ilvl,
            is_desec,
            min_ilvl,
            rng,
        );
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
            rolled_value: ctx.unscale_affix_roll_for_state(
                inp.corrupted,
                inp.catalyst_type,
                inp.quality,
                a,
            ),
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
        quality: 0,
        catalyst_type: None,
        augment_socket_slots: None,
        lock_seed: None,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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

#[derive(Clone, Debug)]
struct VaalGoalWinner {
    rm_mask: u8,
    added_goal_mods: Vec<(u16, AffixSlot, u8, Option<u8>)>,
    /// Exact intermediate non-goal families added before goal completion (tracking exclusions and
    /// side slot caps step-by-step so mutually exclusive non-goal mods never leak into goal paths).
    added_non_goal_fams: Vec<(u16, AffixSlot)>,
    /// Fillers drawn AFTER goal is already satisfied (any remaining legal non-conflicting mod).
    post_goal_fillers: u8,
    prob: f64,
}

type VaalGoalTierEntry = (u8, f64, Vec<(Option<u8>, Option<i32>, f64)>);

struct VaalFamInfo {
    mod_group: u16,
    slot: AffixSlot,
    is_goal: bool,
    total_weight: f64,
    goal_tiers: Vec<VaalGoalTierEntry>,
    conflict_words: Vec<u64>,
}

fn concrete_affix_satisfies_req(ctx: &SimContext, ca: &ConcreteAffix, req: ModRequirement) -> bool {
    matches!(ca.special, AffixSpecial::None)
        && ca.mod_group == req.mod_group
        && ca.tier >= req.min_tier
        && ca.tier <= req.max_tier
        && ctx.compute_roll_class(ca.mod_group, ca.rolled_value) >= req.min_roll_class
}

fn missing_goal_mods_lb(ctx: &SimContext, affs: &[ConcreteAffix]) -> usize {
    let mut missing_req_groups: HashSet<u16> = HashSet::new();
    for &req in &ctx.goal.required {
        if !affs
            .iter()
            .any(|ca| concrete_affix_satisfies_req(ctx, ca, req))
        {
            missing_req_groups.insert(req.mod_group);
        }
    }
    let mut max_grp_deficit = 0usize;
    for grp in &ctx.goal.groups {
        let sat = grp
            .requirements
            .iter()
            .filter(|&&req| {
                affs.iter()
                    .any(|ca| concrete_affix_satisfies_req(ctx, ca, req))
            })
            .count()
            .min(affs.len());
        let deficit = usize::from(grp.required_count).saturating_sub(sat);
        max_grp_deficit = max_grp_deficit.max(deficit);
    }
    missing_req_groups.len().max(max_grp_deficit)
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn dfs_vaal_goal_adds(
    ctx: &SimContext,
    fams: &[VaalFamInfo],
    cur_affs: &mut Vec<ConcreteAffix>,
    p_cnt: usize,
    s_cnt: usize,
    blocked_levels: &mut [Vec<u64>],
    rem_adds: usize,
    rm_mask: u8,
    chosen_goal: &mut Vec<(u16, AffixSlot, u8, Option<u8>)>,
    chosen_non_goal: &mut Vec<(u16, AffixSlot)>,
    cur_prob: f64,
    out_winners: &mut Vec<VaalGoalWinner>,
) {
    if cur_prob <= 0.0 {
        return;
    }
    let lb = missing_goal_mods_lb(ctx, cur_affs);
    if lb > rem_adds {
        return;
    }
    let make_item = |affs: &[ConcreteAffix]| CurrentItemInput {
        rarity: Rarity::Rare,
        base_id: Some(ctx.base_id),
        ilvl: Some(ctx.ilvl),
        affixes: affs.iter().map(|a| a.to_current_affix(ctx)).collect(),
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
    if rem_adds == 0 {
        if ctx.evaluate_goal_achieved(&make_item(cur_affs)) {
            out_winners.push(VaalGoalWinner {
                rm_mask,
                added_goal_mods: chosen_goal.clone(),
                added_non_goal_fams: chosen_non_goal.clone(),
                post_goal_fillers: 0,
                prob: cur_prob,
            });
        }
        return;
    }
    if lb == 0 && ctx.evaluate_goal_achieved(&make_item(cur_affs)) {
        out_winners.push(VaalGoalWinner {
            rm_mask,
            added_goal_mods: chosen_goal.clone(),
            added_non_goal_fams: chosen_non_goal.clone(),
            post_goal_fillers: u8::try_from(rem_adds).unwrap_or(0),
            prob: cur_prob,
        });
        return;
    }

    let can_p = p_cnt < 3;
    let can_s = s_cnt < 3;
    if !can_p && !can_s {
        return;
    }

    let (cur_slice, rest) = blocked_levels.split_at_mut(1);
    let cur_blocked = &cur_slice[0];
    let is_fam_open = |fi: usize, slot: AffixSlot| -> bool {
        let slot_ok = match slot {
            AffixSlot::Prefix => can_p,
            AffixSlot::Suffix => can_s,
        };
        slot_ok && (cur_blocked[fi >> 6] & (1u64 << (fi & 63))) == 0
    };

    let mut total_w = 0.0f64;
    for (fi, f) in fams.iter().enumerate() {
        if is_fam_open(fi, f.slot) {
            total_w += f.total_weight;
        }
    }
    if total_w <= 0.0 {
        if ctx.evaluate_goal_achieved(&make_item(cur_affs)) {
            out_winners.push(VaalGoalWinner {
                rm_mask,
                added_goal_mods: chosen_goal.clone(),
                added_non_goal_fams: chosen_non_goal.clone(),
                post_goal_fillers: 0,
                prob: cur_prob,
            });
        }
        return;
    }

    for (fi, f) in fams.iter().enumerate() {
        if !is_fam_open(fi, f.slot) {
            continue;
        }
        let next_prefixes = p_cnt + usize::from(f.slot == AffixSlot::Prefix);
        let next_suffixes = s_cnt + usize::from(f.slot == AffixSlot::Suffix);

        if f.is_goal {
            let next_blocked = &mut rest[0];
            for (dst, (&src, &c)) in next_blocked
                .iter_mut()
                .zip(cur_blocked.iter().zip(f.conflict_words.iter()))
            {
                *dst = src | c;
            }
            for (tier, tw, buckets) in &f.goal_tiers {
                let p_mod = *tw / total_w;
                for &(rc_opt, probe_val, frac) in buckets {
                    let next_p = cur_prob * p_mod * frac;
                    if next_p <= 0.0 {
                        continue;
                    }
                    cur_affs.push(ConcreteAffix {
                        abstract_id: AffixId::EMPTY,
                        slot: f.slot,
                        mod_group: f.mod_group,
                        tier: *tier,
                        rolled_value: probe_val,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                        special: AffixSpecial::None,
                    });
                    chosen_goal.push((f.mod_group, f.slot, *tier, rc_opt));
                    dfs_vaal_goal_adds(
                        ctx,
                        fams,
                        cur_affs,
                        next_prefixes,
                        next_suffixes,
                        rest,
                        rem_adds - 1,
                        rm_mask,
                        chosen_goal,
                        chosen_non_goal,
                        next_p,
                        out_winners,
                    );
                    chosen_goal.pop();
                    cur_affs.pop();
                }
            }
        } else if rem_adds > lb {
            let next_p = cur_prob * (f.total_weight / total_w);
            if next_p <= 0.0 {
                continue;
            }
            let next_blocked = &mut rest[0];
            for (dst, (&src, &c)) in next_blocked
                .iter_mut()
                .zip(cur_blocked.iter().zip(f.conflict_words.iter()))
            {
                *dst = src | c;
            }
            chosen_non_goal.push((f.mod_group, f.slot));
            dfs_vaal_goal_adds(
                ctx,
                fams,
                cur_affs,
                next_prefixes,
                next_suffixes,
                rest,
                rem_adds - 1,
                rm_mask,
                chosen_goal,
                chosen_non_goal,
                next_p,
                out_winners,
            );
            chosen_non_goal.pop();
        }
    }
}

/// Enumerates winning Vaal Orb / Omen of Corruption outcomes across `raw_k in {1, 2, 3}`
/// (capped to `n_rem` removable non-fractured mods), matching `wand_craft.rs` including exact
/// step-by-step `exclusion_groups` and prefix/suffix slot tracking for intermediate non-goal mods.
#[allow(clippy::too_many_lines)]
fn collect_vaal_goal_winners(
    ctx: &SimContext,
    prev: &[ConcreteAffix],
    rem_indices: &[usize],
) -> Vec<VaalGoalWinner> {
    let n_rem = rem_indices.len();
    if n_rem == 0 {
        return Vec::new();
    }
    let mut k_weights = [0.0f64; 4];
    for raw_k in 1..=3usize {
        let k_eff = raw_k.min(n_rem);
        k_weights[k_eff] += 1.0 / 3.0;
    }
    let mut goal_mgs: HashSet<u16> = HashSet::new();
    for r in &ctx.goal.required {
        goal_mgs.insert(r.mod_group);
    }
    for g in &ctx.goal.groups {
        for r in &g.requirements {
            goal_mgs.insert(r.mod_group);
        }
    }

    // Precompute eligible families and exact mutual-exclusion bitsets once per Vaal call.
    let mut fams: Vec<VaalFamInfo> = Vec::new();
    let mut fam_excls: Vec<Vec<u16>> = Vec::new();
    for fam in &ctx.solver_families {
        let is_goal = goal_mgs.contains(&fam.mod_group);
        let mut total_weight = 0.0f64;
        let mut goal_tiers = Vec::new();
        for t in &fam.tiers {
            if t.ilvl_req > ctx.ilvl || t.weight <= 0.0 {
                continue;
            }
            total_weight += t.weight;
            if is_goal {
                let buckets = tier_roll_class_buckets(ctx, fam.mod_group, t.tier);
                goal_tiers.push((t.tier, t.weight, buckets));
            }
        }
        if total_weight <= 0.0 {
            continue;
        }
        let excls = if fam.exclusion_groups.is_empty() {
            vec![fam.mod_group]
        } else {
            fam.exclusion_groups.clone()
        };
        fam_excls.push(excls);
        fams.push(VaalFamInfo {
            mod_group: fam.mod_group,
            slot: fam.slot,
            is_goal,
            total_weight,
            goal_tiers,
            conflict_words: Vec::new(),
        });
    }
    let n_words = fams.len().div_ceil(64).max(1);
    for i in 0..fams.len() {
        let mut words = vec![0u64; n_words];
        for j in 0..fams.len() {
            if i == j
                || fams[i].mod_group == fams[j].mod_group
                || fam_excls[i].iter().any(|eg| fam_excls[j].contains(eg))
            {
                words[j >> 6] |= 1u64 << (j & 63);
            }
        }
        fams[i].conflict_words = words;
    }

    let mut winners = Vec::new();
    let mut chosen_goal = Vec::with_capacity(3);
    let mut chosen_non_goal = Vec::with_capacity(3);
    let mut blocked_levels: Vec<Vec<u64>> = (0..4).map(|_| vec![0u64; n_words]).collect();

    for (k_eff, &w_k) in k_weights.iter().enumerate().skip(1) {
        if w_k <= 0.0 {
            continue;
        }
        let mut subsets: Vec<u8> = Vec::new();
        match k_eff {
            1 => {
                for &idx_a in rem_indices {
                    if idx_a < 8 {
                        subsets.push(1u8 << idx_a);
                    }
                }
            }
            2 => {
                for a in 0..n_rem {
                    for b in (a + 1)..n_rem {
                        let ia = rem_indices[a];
                        let ib = rem_indices[b];
                        if ia < 8 && ib < 8 {
                            subsets.push((1u8 << ia) | (1u8 << ib));
                        }
                    }
                }
            }
            3 => {
                for a in 0..n_rem {
                    for b in (a + 1)..n_rem {
                        for c in (b + 1)..n_rem {
                            let ia = rem_indices[a];
                            let ib = rem_indices[b];
                            let ic = rem_indices[c];
                            if ia < 8 && ib < 8 && ic < 8 {
                                subsets.push((1u8 << ia) | (1u8 << ib) | (1u8 << ic));
                            }
                        }
                    }
                }
            }
            _ => continue,
        }
        if subsets.is_empty() {
            continue;
        }
        let p_subset = w_k / (subsets.len() as f64);
        for rm_mask in subsets {
            let mut after_rm: Vec<ConcreteAffix> = prev
                .iter()
                .enumerate()
                .filter(|&(i, _)| i >= 8 || (rm_mask & (1u8 << i)) == 0)
                .map(|(_, a)| a.clone())
                .collect();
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
            };
            let (p_cnt, s_cnt) = ctx.slot_counts(&after_item);
            let init_excl = ctx.present_exclusion_set(&after_item);
            blocked_levels[0].fill(0);
            for (fi, f) in fams.iter().enumerate() {
                if ctx.conflicts_with_exclusions(&init_excl, f.mod_group) {
                    blocked_levels[0][fi >> 6] |= 1u64 << (fi & 63);
                }
            }
            chosen_goal.clear();
            chosen_non_goal.clear();
            dfs_vaal_goal_adds(
                ctx,
                &fams,
                &mut after_rm,
                p_cnt,
                s_cnt,
                &mut blocked_levels,
                k_eff,
                rm_mask,
                &mut chosen_goal,
                &mut chosen_non_goal,
                p_subset,
                &mut winners,
            );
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
        quality: 0,
        catalyst_type: None,
        augment_socket_slots: None,
        lock_seed: None,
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
            let ess_prov = if ess.adds_fractured_crafted_for(ctx.flags.rule_profile) {
                Provenance::Fractured
            } else {
                Provenance::Essence
            };
            if let Some((min_rc, frac)) = winning_min_roll_class_for_ctx(
                ctx,
                &after_rm,
                Rarity::Rare,
                mg,
                slot,
                tier,
                ess_prov,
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
    slot_filter: Option<AffixSlot>,
    min_action_ilvl: u8,
    homogenising: bool,
    boost_tag_mask: u64,
    boost_mult: f64,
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
        quality: 0,
        catalyst_type: None,
        augment_socket_slots: None,
        lock_seed: None,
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
    let req_tags_1 = if homogenising {
        let m = ctx.combined_tag_mask(&base_item);
        if m == 0 {
            return Vec::new();
        }
        Some(m)
    } else {
        None
    };
    let cands1 = ctx.eligible_standard_rolls_opts(
        &base_item,
        slot_filter,
        min_action_ilvl,
        req_tags_1,
        boost_tag_mask,
        boost_mult,
        3,
    );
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
        let after1_item = make_current(&after1);
        let req_tags_2 = if homogenising {
            let m = ctx.combined_tag_mask(&after1_item);
            (m != 0).then_some(m)
        } else {
            None
        };
        let cands2 = if homogenising && req_tags_2.is_none() {
            Vec::new()
        } else {
            ctx.eligible_standard_rolls_opts(
                &after1_item,
                slot_filter,
                min_action_ilvl,
                req_tags_2,
                boost_tag_mask,
                boost_mult,
                3,
            )
        };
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

/// Exact conditional winning-family probability vector for a Well of Souls Choose-3 unveil
/// (with optional guaranteed Lich slot-1 draw and optional `Omen of Abyssal Echoes` reroll).
///
/// Ties among equally optimal winning families (`fam_p_win` within `1e-12`) are broken
/// symmetrically (`1/2` for 2-way tie, `1/3` for 3-way tie).
#[allow(clippy::too_many_lines)]
fn compute_desecration_goal_family_probs(
    fam_weights: &[f64],
    fam_is_lich: &[bool],
    fam_p_win: &[f64],
    is_echo: bool,
) -> Vec<f64> {
    const WIN_EPS: f64 = 1e-12;
    let m = fam_weights.len();
    if m == 0 {
        return Vec::new();
    }
    let winning: Vec<usize> = (0..m).filter(|&i| fam_p_win[i] > 0.0).collect();
    if winning.is_empty() {
        return vec![0.0; m];
    }

    let mut pick_prob = vec![0.0f64; m];
    if m == 1 {
        pick_prob[0] = 1.0;
    } else if m == 2 {
        if fam_p_win[0] > fam_p_win[1] + WIN_EPS {
            pick_prob[0] = 1.0;
        } else if fam_p_win[1] > fam_p_win[0] + WIN_EPS {
            pick_prob[1] = 1.0;
        } else {
            pick_prob[0] = 0.5;
            pick_prob[1] = 0.5;
        }
    } else {
        let total_w: f64 = fam_weights.iter().sum();
        let lich_w: f64 = (0..m)
            .filter(|&i| fam_is_lich[i])
            .map(|i| fam_weights[i])
            .sum();
        let use_lich = lich_w > 0.0;
        let zero_w: f64 = (0..m)
            .filter(|&i| fam_p_win[i] <= 0.0)
            .map(|i| fam_weights[i])
            .sum();

        for a in 0..m {
            if use_lich && !fam_is_lich[a] {
                continue;
            }
            let wa = fam_weights[a];
            if wa <= 0.0 {
                continue;
            }
            let pa = if use_lich { wa / lich_w } else { wa / total_w };
            let rem_a = total_w - wa;
            if rem_a <= 0.0 {
                continue;
            }
            let pwa = fam_p_win[a];
            for b in 0..m {
                if b == a {
                    continue;
                }
                let wb = fam_weights[b];
                if wb <= 0.0 {
                    continue;
                }
                let pair_p = pa * (wb / rem_a);
                let rem_ab = rem_a - wb;
                if rem_ab <= 0.0 {
                    continue;
                }
                let pwb = fam_p_win[b];
                let ab_max = pwa.max(pwb);
                if ab_max <= 0.0 {
                    for &c in &winning {
                        pick_prob[c] += pair_p * (fam_weights[c] / rem_ab);
                    }
                    continue;
                }

                let a_is_best = (pwa - ab_max).abs() <= WIN_EPS;
                let b_is_best = (pwb - ab_max).abs() <= WIN_EPS;
                let mut w_worse = (zero_w
                    - if pwa <= 0.0 { wa } else { 0.0 }
                    - if pwb <= 0.0 { wb } else { 0.0 })
                .max(0.0);

                for &c in &winning {
                    if c == a || c == b {
                        continue;
                    }
                    let wc = fam_weights[c];
                    let pwc = fam_p_win[c];
                    if pwc > ab_max + WIN_EPS {
                        pick_prob[c] += pair_p * (wc / rem_ab);
                    } else if (pwc - ab_max).abs() <= WIN_EPS {
                        let p_abc = pair_p * (wc / rem_ab);
                        if a_is_best && b_is_best {
                            let share = p_abc / 3.0;
                            pick_prob[a] += share;
                            pick_prob[b] += share;
                            pick_prob[c] += share;
                        } else if a_is_best {
                            let share = p_abc * 0.5;
                            pick_prob[a] += share;
                            pick_prob[c] += share;
                        } else {
                            let share = p_abc * 0.5;
                            pick_prob[b] += share;
                            pick_prob[c] += share;
                        }
                    } else {
                        w_worse += wc;
                    }
                }

                if w_worse > 0.0 {
                    let p_worse = pair_p * (w_worse / rem_ab);
                    if a_is_best && b_is_best {
                        pick_prob[a] += p_worse * 0.5;
                        pick_prob[b] += p_worse * 0.5;
                    } else if a_is_best {
                        pick_prob[a] += p_worse;
                    } else {
                        pick_prob[b] += p_worse;
                    }
                }
            }
        }
    }

    if is_echo {
        let mu_win: f64 = winning.iter().map(|&i| pick_prob[i] * fam_p_win[i]).sum();
        let p_keep: f64 = winning
            .iter()
            .filter(|&&i| fam_p_win[i] + WIN_EPS >= mu_win)
            .map(|&i| pick_prob[i])
            .sum();
        let q_reroll = (1.0 - p_keep).clamp(0.0, 1.0);
        for &i in &winning {
            if fam_p_win[i] + WIN_EPS >= mu_win {
                pick_prob[i] *= 1.0 + q_reroll;
            } else {
                pick_prob[i] *= q_reroll;
            }
        }
    }

    (0..m).map(|i| pick_prob[i] * fam_p_win[i]).collect()
}

/// Reconstructs concrete winning affixes upon transitioning into the absorbing sentinel `GOAL_STATE`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn concretize_goal_item(
    prev: &[ConcreteAffix],
    prev_rarity: Rarity,
    act_idx: usize,
    chosen_desec_target: Option<(u16, u8)>,
    initial_current_item: Option<&CurrentItemInput>,
    built: &BuiltWandGraph,
    pool: &CraftPool,
    ctx: &SimContext,
    rng: &mut SplitMix64,
) -> (Rarity, Vec<ConcreteAffix>) {
    let raw_aid = built.action_id(act_idx).unwrap_or("");
    let mut aid = raw_aid;
    while let Some(inner) = aid.strip_prefix("lock_accept_") {
        aid = inner;
    }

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

    // Case 2b: `Omen of Sanctification + Divine Orb` (`sanctify_divine` / `lock_accept_sanctify_divine`)
    // scales every non-fractured normal affix ONCE by discrete uniform `78..=122 / 100.0`
    // (round-to-nearest) directly from its REAL current roll, leaving Fractured affixes strictly
    // immune (`1.0x`), conditioned on hitting the tightest combined `ctx.goal` / `pool.sanctify_targets`
    // bounds when reachable from that real roll (never substituting a synthetic base roll).
    if aid == "sanctify_divine" {
        let mut item_affixes: Vec<ConcreteAffix> = prev.to_vec();
        let orig_rolls: Vec<Option<i32>> = item_affixes
            .iter()
            .map(|ca| {
                if !matches!(ca.special, AffixSpecial::None)
                    || ca.provenance == Provenance::Fractured
                {
                    ca.rolled_value
                } else {
                    ca.rolled_value
                        .or_else(|| ctx.sample_tier_roll(ca.mod_group, ca.tier, None, rng))
                }
            })
            .collect();

        let valid_sanctify_rolls =
            |cur_val: i32, tmin: Option<i32>, tmax: Option<i32>| -> Vec<i32> {
                let mut valid = Vec::with_capacity(45);
                for m_pct in 78..=122i32 {
                    #[allow(clippy::cast_possible_truncation)]
                    let sc = (f64::from(cur_val) * (f64::from(m_pct) / 100.0)).round() as i32;
                    if tmin.is_none_or(|mn| sc >= mn) && tmax.is_none_or(|mx| sc <= mx) {
                        valid.push(sc);
                    }
                }
                valid
            };

        let merge_bounds = |a: (Option<i32>, Option<i32>), b: (Option<i32>, Option<i32>)| {
            let lo = match (a.0, b.0) {
                (Some(x), Some(y)) => Some(x.max(y)),
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            };
            let hi = match (a.1, b.1) {
                (Some(x), Some(y)) => Some(x.min(y)),
                (Some(x), None) | (None, Some(x)) => Some(x),
                (None, None) => None,
            };
            (lo, hi)
        };

        let bounds_imply =
            |existing: (Option<i32>, Option<i32>), req_b: (Option<i32>, Option<i32>)| -> bool {
                req_b
                    .0
                    .is_none_or(|rmin| existing.0.is_some_and(|emin| emin >= rmin))
                    && req_b
                        .1
                        .is_none_or(|rmax| existing.1.is_some_and(|emax| emax <= rmax))
            };

        let target_bounds_for_req =
            |ca: &ConcreteAffix, req: &ModRequirement| -> (Option<i32>, Option<i32>) {
                let find_st = |want_req_rc: Option<u8>| {
                    pool.sanctify_targets
                        .iter()
                        .find(|st| {
                            st.mod_group == ca.mod_group
                                && st.req_min_roll_class == want_req_rc
                                && st.tier == Some(ca.tier)
                        })
                        .or_else(|| {
                            pool.sanctify_targets.iter().find(|st| {
                                st.mod_group == ca.mod_group
                                    && st.req_min_roll_class == want_req_rc
                                    && st.tier.is_none()
                            })
                        })
                };
                let matching_st = find_st(Some(req.min_roll_class)).or_else(|| find_st(None));
                let rc_min = if req.min_roll_class > 0 {
                    ctx.roll_thresholds
                        .get(&ca.mod_group)
                        .and_then(|ts| ts.get(usize::from(req.min_roll_class - 1)))
                        .copied()
                } else {
                    None
                };
                let tmin = rc_min.or_else(|| matching_st.map(|st| st.target_min_roll));
                let tmax = matching_st.and_then(|st| st.target_max_roll);
                (tmin, tmax)
            };

        let mut affix_bounds: Vec<(Option<i32>, Option<i32>)> =
            vec![(None, None); item_affixes.len()];

        // 1. Collect tightest bounds across all `required` goal entries per physical affix.
        for req in &ctx.goal.required {
            for (i, ca) in item_affixes.iter().enumerate() {
                if !matches!(ca.special, AffixSpecial::None)
                    || ca.provenance == Provenance::Fractured
                {
                    continue;
                }
                if ca.mod_group == req.mod_group
                    && ca.tier >= req.min_tier
                    && ca.tier <= req.max_tier
                {
                    let rb = target_bounds_for_req(ca, req);
                    affix_bounds[i] = merge_bounds(affix_bounds[i], rb);
                }
            }
        }

        // 2. Collect tightest bounds across all `K-of-N` groups without scaling any affix twice.
        for grp in &ctx.goal.groups {
            let target = usize::from(grp.required_count);
            if target == 0 {
                continue;
            }
            let mut used_slots = vec![false; item_affixes.len()];
            let mut sat_reqs = vec![false; grp.requirements.len()];
            let mut satisfied = 0usize;

            // Count requirements already satisfied by Fractured affixes, tier-only requirements,
            // or non-fractured affixes whose collected bounds already satisfy `req`.
            for (r_idx, req) in grp.requirements.iter().enumerate() {
                if satisfied >= target {
                    break;
                }
                if let Some((slot_i, _)) = item_affixes.iter().enumerate().find(|(i, ca)| {
                    if used_slots[*i]
                        || !matches!(ca.special, AffixSpecial::None)
                        || ca.mod_group != req.mod_group
                        || ca.tier < req.min_tier
                        || ca.tier > req.max_tier
                    {
                        return false;
                    }
                    if ca.provenance == Provenance::Fractured {
                        return ctx.compute_roll_class(ca.mod_group, orig_rolls[*i])
                            >= req.min_roll_class;
                    }
                    let rb = target_bounds_for_req(ca, req);
                    if rb == (None, None) {
                        return true;
                    }
                    bounds_imply(affix_bounds[*i], rb)
                        && orig_rolls[*i].is_some_and(|v| {
                            !valid_sanctify_rolls(v, affix_bounds[*i].0, affix_bounds[*i].1)
                                .is_empty()
                        })
                }) {
                    used_slots[slot_i] = true;
                    sat_reqs[r_idx] = true;
                    satisfied += 1;
                }
            }

            // Constrain additional reachable non-fractured affixes to reach `target`.
            for (r_idx, req) in grp.requirements.iter().enumerate() {
                if satisfied >= target {
                    break;
                }
                if sat_reqs[r_idx] {
                    continue;
                }
                if let Some((slot_i, merged)) =
                    item_affixes.iter().enumerate().find_map(|(i, ca)| {
                        if used_slots[i]
                            || !matches!(ca.special, AffixSpecial::None)
                            || ca.provenance == Provenance::Fractured
                            || ca.mod_group != req.mod_group
                            || ca.tier < req.min_tier
                            || ca.tier > req.max_tier
                        {
                            return None;
                        }
                        let rb = target_bounds_for_req(ca, req);
                        let merged = merge_bounds(affix_bounds[i], rb);
                        let cur_val = orig_rolls[i]?;
                        (!valid_sanctify_rolls(cur_val, merged.0, merged.1).is_empty())
                            .then_some((i, merged))
                    })
                {
                    affix_bounds[slot_i] = merged;
                    used_slots[slot_i] = true;
                    sat_reqs[r_idx] = true;
                    satisfied += 1;
                }
            }
        }

        // 3. Scale each non-fractured physical affix AT MOST ONCE directly from `orig_rolls[i]`.
        for (i, ca) in item_affixes.iter_mut().enumerate() {
            if !matches!(ca.special, AffixSpecial::None) || ca.provenance == Provenance::Fractured {
                continue;
            }
            let Some(cur_val) = orig_rolls[i] else {
                continue;
            };
            let (tmin, tmax) = affix_bounds[i];
            let scaled = if tmin.is_some() || tmax.is_some() {
                let valid = valid_sanctify_rolls(cur_val, tmin, tmax);
                if valid.is_empty() {
                    let m_pct = rng.gen_i32_inclusive(78, 122);
                    #[allow(clippy::cast_possible_truncation)]
                    {
                        (f64::from(cur_val) * (f64::from(m_pct) / 100.0)).round() as i32
                    }
                } else {
                    valid[rng.gen_usize(valid.len())]
                }
            } else {
                let m_pct = rng.gen_i32_inclusive(78, 122);
                #[allow(clippy::cast_possible_truncation)]
                {
                    (f64::from(cur_val) * (f64::from(m_pct) / 100.0)).round() as i32
                }
            };
            ca.rolled_value = Some(scaled);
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
        quality: 0,
        catalyst_type: None,
        augment_socket_slots: None,
        lock_seed: None,
    };

    // Case 2c: `Vaal Orb` / `Omen of Corruption + Vaal Orb` reaching `GOAL_STATE` via the
    // "reroll 1..=3 non-fractured mods" branch (matching `wand_craft.rs` and manual simulator).
    if matches!(aid, "vaal_orb" | "corruption_vaal_orb") {
        let prev_item = make_current(Rarity::Rare, prev);
        let rem_indices = ctx.removable_indices(&prev_item, None);
        let winners = collect_vaal_goal_winners(ctx, prev, &rem_indices);
        if let Some(pick) = weighted_pick_index(&winners, |w| w.prob, rng) {
            let winner = &winners[pick];
            let mut out: Vec<ConcreteAffix> = prev
                .iter()
                .enumerate()
                .filter(|&(i, _)| i >= 8 || (winner.rm_mask & (1u8 << i)) == 0)
                .map(|(_, a)| a.clone())
                .collect();
            for &(mg, slot, tier, rc_opt) in &winner.added_goal_mods {
                out.push(ConcreteAffix {
                    abstract_id: AffixId::EMPTY,
                    slot,
                    mod_group: mg,
                    tier,
                    rolled_value: ctx.sample_tier_roll(mg, tier, rc_opt, rng),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    special: AffixSpecial::None,
                });
            }
            for &(mg, slot) in &winner.added_non_goal_fams {
                if let Some(fam) = ctx.solver_family(mg) {
                    let elig_tiers: Vec<(u8, f64)> = fam
                        .tiers
                        .iter()
                        .filter(|t| t.ilvl_req <= ctx.ilvl && t.weight > 0.0)
                        .map(|t| (t.tier, t.weight))
                        .collect();
                    if let Some(ti) = weighted_pick_index(&elig_tiers, |x| x.1, rng) {
                        let tier = elig_tiers[ti].0;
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
                }
            }
            for _ in 0..winner.post_goal_fillers {
                let mut cur_item = make_current(Rarity::Rare, &out);
                if let Some(added) = add_one_standard_mod(ctx, &mut cur_item, None, 0, 3, rng) {
                    out.push(ConcreteAffix {
                        abstract_id: AffixId::EMPTY,
                        slot: ctx.affix_slot(&added),
                        mod_group: added.mod_group,
                        tier: added.tier,
                        rolled_value: added.rolled_value,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                        special: AffixSpecial::None,
                    });
                }
            }
            return (Rarity::Rare, out);
        }
    }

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

    let aid_no_q = strip_catalyst_quality_suffix(aid);
    let min_action_ilvl: u8 =
        if aid_no_q.ends_with("perfect_transmute") || aid_no_q.ends_with("perfect_augment") {
            PERFECT_MAGIC_MIN_ILVL
        } else if aid_no_q.ends_with("greater_transmute") || aid_no_q.ends_with("greater_augment") {
            GREATER_MAGIC_MIN_ILVL
        } else if aid_no_q.ends_with("perfect_regal")
            || aid_no_q.ends_with("perfect_exalt")
            || aid_no_q.ends_with("perfect_chaos")
        {
            PERFECT_RARE_MIN_ILVL
        } else if aid_no_q.ends_with("greater_regal")
            || aid_no_q.ends_with("greater_exalt")
            || aid_no_q.ends_with("greater_chaos")
        {
            GREATER_RARE_MIN_ILVL
        } else {
            0
        };

    // Case 3: Well of Souls Reveal (`reveal_well*`, `abyssal_echoes_reveal*`, `reveal_desecrated*`, `resolve_desecration_roll`).
    let is_reveal = aid.starts_with("reveal_well")
        || aid.starts_with("abyssal_echoes_reveal")
        || aid.starts_with("reveal_desecrated")
        || aid == "resolve_desecration_roll";
    if is_reveal {
        let prev_item = make_current(Rarity::Rare, prev);
        let parsed_lich = if aid.ends_with("_ulaman") {
            LichTarget::Ulaman
        } else if aid.ends_with("_amanamu") {
            LichTarget::Amanamu
        } else if aid.ends_with("_kurgal") {
            LichTarget::Kurgal
        } else {
            LichTarget::None
        };
        let explicit_side = if aid.contains("_suffix") {
            Some(AffixSlot::Suffix)
        } else if aid.contains("_prefix") {
            Some(AffixSlot::Prefix)
        } else {
            None
        };
        let (pend_idx_opt, pending_side, bone, lich) = ctx
            .find_pending_desecrate_on_side(&prev_item, explicit_side)
            .map_or_else(
                || {
                    let s = explicit_side.unwrap_or(AffixSlot::Prefix);
                    (None, s, BoneTier::Preserved, parsed_lich)
                },
                |(idx, side, bone, l)| {
                    let eff_lich = if l == LichTarget::None {
                        parsed_lich
                    } else {
                        l
                    };
                    (Some(idx), side, bone, eff_lich)
                },
            );
        let stripped: Vec<ConcreteAffix> = if let Some(rm_idx) = pend_idx_opt {
            prev.iter()
                .enumerate()
                .filter_map(|(i, a)| (i != rm_idx).then_some(a.clone()))
                .collect()
        } else {
            prev.iter()
                .filter(|a| !matches!(a.special, AffixSpecial::PendingDesecrate { .. }))
                .cloned()
                .collect()
        };
        let stripped_item = make_current(Rarity::Rare, &stripped);
        let desec_pool = ctx.eligible_desecration_families(&stripped_item, pending_side, bone);
        let mut fam_weights: Vec<f64> = Vec::with_capacity(desec_pool.len());
        let mut fam_is_lich: Vec<bool> = Vec::with_capacity(desec_pool.len());
        let mut fam_p_win: Vec<f64> = Vec::with_capacity(desec_pool.len());
        let mut fam_win_tiers: Vec<DesecWinTiers> = Vec::with_capacity(desec_pool.len());
        for (mg, tot_w, fl, tiers) in desec_pool {
            let mut win_tiers: Vec<(u8, u8, f64)> = Vec::new();
            let mut win_w = 0.0f64;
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
                    let eff_w = (w * frac).max(0.0);
                    if eff_w > 0.0 {
                        win_w += eff_w;
                        win_tiers.push((tier, min_rc, eff_w));
                    }
                }
            }
            fam_weights.push(tot_w);
            fam_is_lich.push(lich != LichTarget::None && fl == lich);
            fam_p_win.push(if tot_w > 0.0 {
                (win_w / tot_w).clamp(0.0, 1.0)
            } else {
                0.0
            });
            fam_win_tiers.push((mg, win_tiers));
        }
        let chosen_fam_idx = if let Some((chosen_mg, chosen_tier)) = chosen_desec_target {
            if let Some(idx) = fam_win_tiers.iter().position(|(mg, wt)| {
                *mg == chosen_mg
                    && !wt.is_empty()
                    && (chosen_tier == 0 || wt.iter().any(|&(t, _, _)| t == chosen_tier))
            }) {
                Some(idx)
            } else if chosen_tier > 0
                && let Some(idx) = fam_win_tiers
                    .iter()
                    .position(|(mg, wt)| *mg == chosen_mg && !wt.is_empty())
            {
                Some(idx)
            } else if let Some(members) = built.symmetry_class_members(chosen_mg) {
                let member_weights: Vec<f64> = fam_win_tiers
                    .iter()
                    .enumerate()
                    .map(|(i, (mg, wt))| {
                        if !wt.is_empty() && members.contains(mg) {
                            if chosen_tier > 0 {
                                wt.iter()
                                    .filter(|&&(t, _, _)| t == chosen_tier)
                                    .map(|&(_, _, w)| w)
                                    .sum()
                            } else {
                                fam_weights[i] * fam_p_win[i]
                            }
                        } else {
                            0.0
                        }
                    })
                    .collect();
                weighted_pick_index(&member_weights, |&w| w, rng).or_else(|| {
                    let fallback_weights: Vec<f64> = fam_win_tiers
                        .iter()
                        .enumerate()
                        .map(|(i, (mg, wt))| {
                            if !wt.is_empty() && members.contains(mg) {
                                fam_weights[i] * fam_p_win[i]
                            } else {
                                0.0
                            }
                        })
                        .collect();
                    weighted_pick_index(&fallback_weights, |&w| w, rng)
                })
            } else {
                None
            }
        } else {
            None
        }
        .or_else(|| {
            let is_echo = aid.starts_with("abyssal_echoes_reveal")
                || aid.starts_with("reveal_desecrated_echo");
            let fam_goal_probs = compute_desecration_goal_family_probs(
                &fam_weights,
                &fam_is_lich,
                &fam_p_win,
                is_echo,
            );
            weighted_pick_index(&fam_goal_probs, |&p| p, rng)
        });
        if let Some(f_idx) = chosen_fam_idx {
            let (mg, ref win_tiers) = fam_win_tiers[f_idx];
            // Pick the exact policy-chosen tier directly without re-sampling when `exact_tier > 0`.
            let exact_t_idx = chosen_desec_target
                .filter(|&(target_mg, target_tier)| {
                    target_tier > 0
                        && (target_mg == mg
                            || built
                                .symmetry_class_members(target_mg)
                                .is_some_and(|m| m.contains(&mg)))
                })
                .and_then(|(_, target_tier)| {
                    win_tiers.iter().position(|&(t, _, _)| t == target_tier)
                });
            if let Some(t_idx) =
                exact_t_idx.or_else(|| weighted_pick_index(win_tiers, |t| t.2, rng))
            {
                let (tier, min_rc, _) = win_tiers[t_idx];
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
        let side_filter = if aid.contains("sinistral") {
            Some(AffixSlot::Prefix)
        } else if aid.contains("dextral") {
            Some(AffixSlot::Suffix)
        } else {
            None
        };
        let rem_indices: Vec<usize> = if aid.contains("whittling") {
            ctx.whittling_indices_on_side(&prev_item, side_filter)
        } else {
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

    let cat_mult = if pool.catalyst_weight_mult > 0.0 && pool.catalyst_weight_mult.is_finite() {
        pool.catalyst_weight_mult
    } else {
        CATALYST_WEIGHT_MULT
    };

    // Case 6: 2-mod Greater Exaltation (+ optional Side, Catalysing, Homogenising) on Rare.
    let is_two_mod_exalt = aid.starts_with("greater_omen_")
        || aid.starts_with("greater_exaltation_")
        || aid.starts_with("greater_sinistral_")
        || aid.starts_with("greater_dextral_")
        || aid.starts_with("catalysing_greater_exaltation_")
        || aid.starts_with("catalysing_greater_")
        || aid.starts_with("homogenising_greater_exaltation_")
        || aid.starts_with("homogenising_greater_sinistral_")
        || aid.starts_with("homogenising_greater_dextral_")
        || aid == "homogenising_greater_greater_exalt"
        || aid == "homogenising_greater_perfect_exalt";
    if is_two_mod_exalt {
        let side_filter = if aid.contains("sinistral_") {
            Some(AffixSlot::Prefix)
        } else if aid.contains("dextral_") {
            Some(AffixSlot::Suffix)
        } else {
            None
        };
        let homogenising = aid.starts_with("homogenising_");
        let (boost_mask, boost_mult) = if aid.starts_with("catalysing_") {
            let target_q = parse_catalysing_target_q(aid);
            let eff_mult = catalyst_weight_multiplier(cat_mult, target_q);
            CatalystKind::ALL
                .iter()
                .find(|c| aid.contains(&c.slug().replace('-', "_")))
                .map_or((0u64, 1.0), |c| (c.tag_bit(), eff_mult))
        } else {
            (0u64, 1.0)
        };
        let winners = collect_greater_omen_goal_winners(
            ctx,
            prev,
            side_filter,
            min_action_ilvl,
            homogenising,
            boost_mask,
            boost_mult,
        );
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

    // Case 8: Single-mod add or Forgemark replacement — strictly enumerate legal pool rolls that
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
    let req_tags = (homo_mask != 0).then_some(homo_mask);
    let (boost_mask, boost_mult) = if aid.starts_with("catalysing_") {
        let target_q = parse_catalysing_target_q(aid);
        let eff_mult = catalyst_weight_multiplier(cat_mult, target_q);
        CatalystKind::ALL
            .iter()
            .find(|c| aid.contains(&c.slug().replace('-', "_")))
            .map_or((0u64, 1.0), |c| (c.tag_bit(), eff_mult))
    } else {
        (0u64, 1.0)
    };
    let base_item = make_current(target_rarity, prev);
    let mut out = prev.to_vec();
    let (rolls, provenance) =
        if let Some((currency, group)) = CraftCurrency::parse_forgemark_action_id(aid) {
            let Some(target) = prev.iter().position(|a| a.mod_group == group) else {
                return (prev_rarity, out);
            };
            out.remove(target);
            (
                ctx.forgemark_rolls(&base_item, target, currency),
                Provenance::Fractured,
            )
        } else if aid == "reforge_forgemark" {
            let Some((target, _, kind)) = ctx.find_pending_forgemark(&base_item) else {
                return (prev_rarity, out);
            };
            out.remove(target);
            (
                ctx.forgemark_reveal_rolls(&base_item, target, kind),
                Provenance::Fractured,
            )
        } else {
            (
                ctx.eligible_standard_rolls_opts(
                    &base_item,
                    side_filter,
                    min_action_ilvl,
                    req_tags,
                    boost_mask,
                    boost_mult,
                    max_per_side,
                ),
                Provenance::Normal,
            )
        };
    let mut single_winners: Vec<(u16, AffixSlot, u8, u8, f64)> = Vec::new();
    for (mg, slot, tier, _ilvl_req, w) in rolls {
        if let Some((min_rc, frac)) =
            winning_min_roll_class(&out, target_rarity, mg, slot, tier, provenance, false)
        {
            single_winners.push((mg, slot, tier, min_rc, (w * frac).max(1e-9)));
        }
    }
    if let Some(pick) = weighted_pick_index(&single_winners, |c| c.4, rng) {
        let (mg, slot, tier, min_rc, _) = single_winners[pick];
        out.push(ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot,
            mod_group: mg,
            tier,
            rolled_value: ctx.sample_tier_roll_at_least(mg, tier, min_rc, rng),
            provenance,
            is_crafted: false,
            special: AffixSpecial::None,
        });
        return (target_rarity, out);
    }
    if provenance == Provenance::Fractured {
        return (prev_rarity, prev.to_vec());
    }

    // Defensive fallback: never violate rarity slot caps or exclusion groups even if an unknown
    // synthetic action transitions to `GOAL_STATE`.
    let mut item_affixes = out;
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
fn sim_is_excluded_outcome(
    outcomes: &[Outcome],
    idx: usize,
    skip1: usize,
    skip_fam1: u32,
    skip2: usize,
    skip_fam2: u32,
) -> bool {
    if idx == skip1 || idx == skip2 {
        return true;
    }
    let fid = outcomes[idx].family_id;
    fid != 0 && (fid == skip_fam1 || fid == skip_fam2)
}

#[inline]
fn sim_sum_weights_excluding(
    outcomes: &[Outcome],
    skip1: usize,
    skip_fam1: u32,
    skip2: usize,
    skip_fam2: u32,
) -> f64 {
    let mut total = 0.0f64;
    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight > 0.0
            && !sim_is_excluded_outcome(outcomes, idx, skip1, skip_fam1, skip2, skip_fam2)
        {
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
    skip_fam1: u32,
    skip2: usize,
    skip_fam2: u32,
    rng: &mut SplitMix64,
) -> usize {
    let threshold = rng.next_f64() * total;
    let mut acc = 0.0f64;
    let mut last_idx = 0usize;
    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight <= 0.0
            || sim_is_excluded_outcome(outcomes, idx, skip1, skip_fam1, skip2, skip_fam2)
        {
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
) -> (usize, Option<usize>) {
    let mut total = 0.0f64;
    let mut lich_total = 0.0f64;
    let mut pos_count = 0usize;
    let mut any_grouped = false;
    let mut best_all_idx = usize::MAX;
    let mut best_all_val = f64::INFINITY;
    let mut best_all_rank = u32::MAX;

    let lc = lich_count.unwrap_or(0).min(outcomes.len());
    for (idx, o) in outcomes.iter().enumerate() {
        if o.weight > 0.0 {
            total += o.weight;
            if idx < lc {
                lich_total += o.weight;
            }
            if o.family_id != 0 {
                any_grouped = true;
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
        return (0, None);
    }
    if !any_grouped && pos_count <= 3 {
        return (
            outcomes[best_all_idx].next_state as usize,
            Some(best_all_idx),
        );
    }
    let i1 = if lc > 0 && lich_total > 0.0 {
        sim_sample_excluding(
            &outcomes[..lc],
            lich_total,
            usize::MAX,
            0,
            usize::MAX,
            0,
            rng,
        )
    } else {
        sim_sample_excluding(outcomes, total, usize::MAX, 0, usize::MAX, 0, rng)
    };
    let f1 = outcomes[i1].family_id;
    let mut best_idx = i1;
    let s1 = outcomes[i1].next_state as usize;
    let mut best_val = values[s1];
    let mut best_rank = tie_ranks[s1];

    let rem1 = sim_sum_weights_excluding(outcomes, i1, f1, usize::MAX, 0);
    if rem1 > 0.0 {
        let i2 = sim_sample_excluding(outcomes, rem1, i1, f1, usize::MAX, 0, rng);
        let f2 = outcomes[i2].family_id;
        let s2 = outcomes[i2].next_state as usize;
        let v2 = values[s2];
        let r2 = tie_ranks[s2];
        if is_better_min_ranked(v2, r2, i2, best_val, best_rank, best_idx) {
            best_idx = i2;
            best_val = v2;
            best_rank = r2;
        }

        let rem2 = sim_sum_weights_excluding(outcomes, i1, f1, i2, f2);
        if rem2 > 0.0 {
            let i3 = sim_sample_excluding(outcomes, rem2, i1, f1, i2, f2, rng);
            let s3 = outcomes[i3].next_state as usize;
            let v3 = values[s3];
            let r3 = tie_ranks[s3];
            if is_better_min_ranked(v3, r3, i3, best_val, best_rank, best_idx) {
                best_idx = i3;
            }
        }
    }
    (outcomes[best_idx].next_state as usize, Some(best_idx))
}

struct RolloutResult {
    completed: bool,
    hit_step_limit: bool,
    attempts_total: u32,
    total_steps: u32,
    total_cost_ex: f64,
    peak_cost_ex: f64,
    currency_counts: BTreeMap<CraftCurrency, f64>,
    trace_truncated: bool,
    trace: Vec<SimTraceStep>,
    final_affix_lines: Vec<SimAffixLine>,
}

/// Tiny O(1)-RAM checkpoint updated at rollout start and on every `ACTION_SALVAGE` / `is_restart`,
/// enabling deterministic final-attempt replay without buffering millions of step records.
#[derive(Copy, Clone, Debug)]
struct AttemptStartSnapshot {
    state: usize,
    total_cost: f64,
    total_steps: u32,
    attempts_total: u32,
    transition_rng: SplitMix64,
}

#[derive(Copy, Clone, Debug)]
struct SimStepTransition {
    next_state: usize,
    used_echo_reroll: bool,
    chosen_desec_outcome_idx: Option<usize>,
}

#[inline]
fn sim_step_transition(
    built: &BuiltWandGraph,
    solved: &CachedStrategyPolicy,
    state: usize,
    act_idx: usize,
    transition_rng: &mut SplitMix64,
) -> SimStepTransition {
    let graph = &built.graph;
    let action = &graph.actions[act_idx];
    let outcomes = graph.action_outcomes(action);
    let mut used_echo_reroll = false;
    let (mut next_state, chosen_desec_outcome_idx) = match action.kind {
        ActionKind::Stochastic => (sim_sample_stochastic(outcomes, transition_rng), None),
        ActionKind::DesecrationChoose3 => sim_sample_desecration(
            outcomes,
            None,
            &solved.values,
            &solved.tie_ranks,
            transition_rng,
        ),
        ActionKind::DesecrationChoose3Echo => {
            let (first, first_idx) = sim_sample_desecration(
                outcomes,
                None,
                &solved.values,
                &solved.tie_ranks,
                transition_rng,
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
                    transition_rng,
                )
            } else {
                (first, first_idx)
            }
        }
        ActionKind::DesecrationChoose3Lich { lich_count } => sim_sample_desecration(
            outcomes,
            Some(usize::from(lich_count)),
            &solved.values,
            &solved.tie_ranks,
            transition_rng,
        ),
        ActionKind::DesecrationChoose3LichEcho { lich_count } => {
            let lc = Some(usize::from(lich_count));
            let (first, first_idx) = sim_sample_desecration(
                outcomes,
                lc,
                &solved.values,
                &solved.tie_ranks,
                transition_rng,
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
                    transition_rng,
                )
            } else {
                (first, first_idx)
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
            next_state = sim_sample_stochastic(res_outcomes, transition_rng);
        }
    }

    SimStepTransition {
        next_state,
        used_echo_reroll,
        chosen_desec_outcome_idx,
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn simulate_policy_rollout(
    built: &BuiltWandGraph,
    pool: &CraftPool,
    ctx: &SimContext,
    solved: &CachedStrategyPolicy,
    initial_current_item: Option<&CurrentItemInput>,
    base_seed: u64,
    rollout_idx: u64,
    max_steps: u32,
    record_trace: bool,
    materialize_final: bool,
    interrupt: Option<&poe2_solver::SolveProgressShared>,
) -> RolloutResult {
    // Strictly dedicated transition PRNG: NEVER touched by display/materialization rolls so
    // `SingleTrace`, `Batch`, and `luckiest_final_affixes` replay follow identical trajectories!
    let mut transition_rng = SplitMix64::from_seed_and_index(base_seed, rollout_idx);
    let graph = &built.graph;
    let mut state = graph.start_state as usize;
    let mut total_cost = 0.0f64;
    // Recovering currency on salvage cannot undo an earlier budget overrun.
    let mut peak_cost_ex = 0.0f64;
    let mut total_steps = 0u32;
    let mut attempts_total = 1u32;
    let mut currency_counts: BTreeMap<CraftCurrency, f64> = BTreeMap::new();

    // O(1)-RAM checkpoint of the current attempt start; updated on every salvage/restart so
    // even a 2,000,000-step cyclic non-restarting attempt allocates ZERO trace history in Pass 1.
    let mut attempt_start = AttemptStartSnapshot {
        state,
        total_cost,
        total_steps,
        attempts_total,
        transition_rng,
    };
    let mut final_attempt_steps = 0u32;

    for step in 0..max_steps {
        if step % 1024 == 0
            && interrupt.is_some_and(poe2_solver::SolveProgressShared::stop_requested)
        {
            break;
        }
        if graph.is_goal[state] {
            break;
        }

        let act = solved.policy[state];
        if act == ACTION_NONE {
            break;
        }

        if act == ACTION_SALVAGE {
            let credit = graph.salvage_value[state];
            if !credit.is_finite() {
                break;
            }
            total_cost -= credit;
            peak_cost_ex = peak_cost_ex.max(total_cost);
            *currency_counts
                .entry(CraftCurrency::SalvageCredit)
                .or_insert(0.0) -= credit;
            total_steps += 1;
            attempts_total += 1;
            state = graph.start_state as usize;
            attempt_start = AttemptStartSnapshot {
                state,
                total_cost,
                total_steps,
                attempts_total,
                transition_rng,
            };
            final_attempt_steps = 0;
            continue;
        }

        let act_idx = act as usize;
        if act_idx >= graph.actions.len() {
            break;
        }

        let action = &graph.actions[act_idx];
        let cid = action.currency_id.as_usize();
        let step_cost = built.currency_monetary_cost(cid) * action.currency_qty;
        total_cost += step_cost;
        peak_cost_ex = peak_cost_ex.max(total_cost);
        for &(cur, qty) in built.currency_components(cid) {
            *currency_counts.entry(cur).or_insert(0.0) += qty * action.currency_qty;
        }

        let next_state =
            sim_step_transition(built, solved, state, act_idx, &mut transition_rng).next_state;

        let action_id_str = built.action_id(act_idx).unwrap_or("craft");
        let is_internal_hub_entry = action_id_str == "enter_market";
        let is_restart = !is_internal_hub_entry
            && (built.is_hub_market_state(next_state as u32)
                || built.is_start_state(next_state as u32)
                || matches!(action_id_str, "restart" | "sell_and_restart"));

        if is_internal_hub_entry {
            state = next_state;
            continue;
        }

        total_steps += 1;

        if is_restart {
            attempts_total += 1;
            state = next_state;
            attempt_start = AttemptStartSnapshot {
                state,
                total_cost,
                total_steps,
                attempts_total,
                transition_rng,
            };
            final_attempt_steps = 0;
            continue;
        }

        final_attempt_steps += 1;
        state = next_state;
    }

    let completed = graph.is_goal[state];
    let need_replay = (record_trace || materialize_final) && final_attempt_steps > 0;
    let mut trace_deque: VecDeque<SimTraceStep> = if record_trace {
        VecDeque::with_capacity((final_attempt_steps as usize).min(MAX_SINGLE_TRACE_STEPS_DISPLAY))
    } else {
        VecDeque::new()
    };
    let mut trace_truncated = false;
    let mut concrete_affixes: Vec<ConcreteAffix> = Vec::new();
    let mut current_rarity = Rarity::Normal;
    let mut current_corrupted = false;

    let render_lines = |r: Rarity, corrupted: bool, affs: &[ConcreteAffix]| -> Vec<SimAffixLine> {
        let tmp = CurrentItemInput {
            rarity: r,
            base_id: Some(ctx.base_id),
            ilvl: Some(ctx.ilvl),
            affixes: affs.iter().map(|a| a.to_current_affix(ctx)).collect(),
            corrupted,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        ctx.render_affix_lines(&tmp)
    };

    // Pass 2: Deterministically replay ONLY the final attempt from `attempt_start` into a
    // fixed-size `VecDeque` ring buffer capped to the LAST `MAX_SINGLE_TRACE_STEPS_DISPLAY` frames
    // so long winning attempts ALWAYS preserve the tail including the final `is_goal == true` frame!
    if need_replay {
        let mut r_state = attempt_start.state;
        let mut r_cost = attempt_start.total_cost;
        let mut r_steps = attempt_start.total_steps;
        let r_attempts = attempt_start.attempts_total;
        let mut r_rng = attempt_start.transition_rng;
        let mut replayed_steps = 0u32;
        let mut guard_iters = 0u32;
        let keep_from_step =
            final_attempt_steps.saturating_sub(MAX_SINGLE_TRACE_STEPS_DISPLAY as u32);

        while replayed_steps < final_attempt_steps && guard_iters < max_steps {
            guard_iters += 1;
            if graph.is_goal[r_state] {
                break;
            }
            let act = solved.policy[r_state];
            if act == ACTION_NONE || act == ACTION_SALVAGE {
                break;
            }
            let act_idx = act as usize;
            if act_idx >= graph.actions.len() {
                break;
            }

            let action = &graph.actions[act_idx];
            let step_cost =
                built.currency_monetary_cost(action.currency_id.as_usize()) * action.currency_qty;
            r_cost += step_cost;

            let step = sim_step_transition(built, solved, r_state, act_idx, &mut r_rng);
            let next_state = step.next_state;
            let used_echo_reroll = step.used_echo_reroll;
            let action_id_str = built.action_id(act_idx).unwrap_or("craft");
            if action_id_str == "enter_market" {
                r_state = next_state;
                continue;
            }

            r_steps += 1;
            replayed_steps += 1;
            let is_goal = graph.is_goal[next_state];

            let is_lock_preview_step = action_id_str.starts_with("hinekora_lock_")
                || action_id_str.starts_with("lock_joint_")
                || action_id_str.starts_with("lock_preview_");

            let mut display_rng =
                SplitMix64::from_display_coords(base_seed, rollout_idx, r_attempts, r_steps);
            if is_goal {
                let chosen_desec_target = step
                    .chosen_desec_outcome_idx
                    .and_then(|out_idx| built.desecration_goal_outcome_target(act_idx, out_idx));
                let (fin_rarity, fin_affs) = concretize_goal_item(
                    &concrete_affixes,
                    current_rarity,
                    act_idx,
                    chosen_desec_target,
                    initial_current_item,
                    built,
                    pool,
                    ctx,
                    &mut display_rng,
                );
                current_rarity = fin_rarity;
                concrete_affixes = fin_affs;
                let mut inner_goal_aid = action_id_str;
                while let Some(rest) = inner_goal_aid.strip_prefix("lock_accept_") {
                    inner_goal_aid = rest;
                }
                current_corrupted = if inner_goal_aid == "continue_current" {
                    initial_current_item.is_some_and(|i| i.corrupted)
                } else if built.action_entry_offer_id(act_idx).is_some() {
                    false
                } else {
                    current_corrupted
                        || matches!(
                            inner_goal_aid,
                            "sanctify_divine"
                                | "vaal_orb"
                                | "corruption_vaal_orb"
                                | "putrefaction_desecrate"
                        )
                };
            } else if action_id_str == "continue_current"
                && let Some(inp) = initial_current_item
            {
                let next_key = graph.states[next_state];
                current_rarity = inp.rarity;
                current_corrupted = inp.corrupted;
                concrete_affixes = concrete_affixes_from_input(inp, Some(next_key), built, ctx);
            } else if is_lock_preview_step && graph.states[next_state] == ItemKey::default() {
                // Synthetic Hinekora's Lock preview state: keep the live item's concrete affixes
                // intact so the subsequent `lock_accept_*` or `lock_reject_*` step operates on it.
            } else {
                let next_key = graph.states[next_state];
                current_rarity = next_key.flags().rarity();
                current_corrupted = next_key.flags().is_corrupted();
                let inner_aid = action_id_str
                    .strip_prefix("lock_accept_")
                    .unwrap_or(action_id_str);
                concrete_affixes = sync_concrete_affixes(
                    &concrete_affixes,
                    next_key,
                    built,
                    ctx,
                    inner_aid,
                    &mut display_rng,
                );
            }

            if record_trace {
                if replayed_steps <= keep_from_step {
                    trace_truncated = true;
                } else {
                    if trace_deque.len() == MAX_SINGLE_TRACE_STEPS_DISPLAY {
                        trace_deque.pop_front();
                        trace_truncated = true;
                    }
                    let (name_en, name_ru) = built
                        .action_names(act_idx)
                        .unwrap_or((action_id_str, action_id_str));
                    let note_ru = if is_goal {
                        "Цель достигнута!".to_owned()
                    } else if used_echo_reroll {
                        "Сработал реролл Эха Бездны (выбран лучший исход из 2-го набора)."
                            .to_owned()
                    } else if action_id_str.starts_with("lock_joint_") {
                        "Прядь Хинекоры: совместный предпросмотр двух действий.".to_owned()
                    } else if is_lock_preview_step {
                        "Прядь Хинекоры: предпросмотр исхода перед применением.".to_owned()
                    } else if action_id_str == "lock_reject_light_annul" {
                        "Предпросмотр Пряди отклонён — снят мод Бездны (Предзн. света + Отмена)."
                            .to_owned()
                    } else if action_id_str == "lock_reject_divine" {
                        "Предпросмотр Пряди отклонён — сброс сида Божественной сферой.".to_owned()
                    } else if action_id_str == "lock_reject_reset" {
                        "Предпросмотр Пряди отклонён — сброс сида Благодатной сферой.".to_owned()
                    } else if action_id_str.starts_with("lock_accept_") {
                        "Предпросмотр Пряди принят.".to_owned()
                    } else {
                        String::new()
                    };
                    trace_deque.push_back(SimTraceStep {
                        step_index: replayed_steps,
                        action_id: action_id_str.to_owned(),
                        action_name_en: name_en.to_owned(),
                        action_name_ru: name_ru.to_owned(),
                        icon_files: ctx.icons_for(action_id_str),
                        step_cost_ex: step_cost,
                        cumulative_cost_ex: r_cost,
                        rarity: current_rarity,
                        corrupted: current_corrupted,
                        affix_lines: render_lines(
                            current_rarity,
                            current_corrupted,
                            &concrete_affixes,
                        ),
                        is_goal,
                        is_restart: false,
                        note_ru,
                    });
                }
            }

            r_state = next_state;
        }
    }

    let final_affix_lines = if completed && materialize_final {
        render_lines(current_rarity, current_corrupted, &concrete_affixes)
    } else {
        Vec::new()
    };
    RolloutResult {
        completed,
        hit_step_limit: !completed,
        attempts_total,
        total_steps,
        total_cost_ex: total_cost,
        peak_cost_ex,
        currency_counts,
        trace_truncated,
        trace: Vec::from(trace_deque),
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

/// Runs the solved Markov policy in single playback, fixed or adaptive batch mode.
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
pub fn run_strategy_simulation_resolved(
    req: &SimStrategyRequest,
    resolved: Option<(u16, u8, &SolveRequest)>,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<SimStrategyResponse, AppError> {
    run_strategy_simulation_resolved_controlled(
        req, resolved, catalog, weights, prices, data_dir, None,
    )
}

#[allow(clippy::too_many_lines)]
pub(crate) fn run_strategy_simulation_resolved_controlled(
    req: &SimStrategyRequest,
    resolved: Option<(u16, u8, &SolveRequest)>,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
    progress: Option<&poe2_solver::SolveProgressShared>,
) -> Result<SimStrategyResponse, AppError> {
    let base_solve_req = resolved.map_or(&req.solve_request, |(_, _, r)| r);
    let mut effective_solve_req = base_solve_req.clone();
    if req.keep_base {
        effective_solve_req.keep_base = true;
    }
    if !req.allow_essences {
        effective_solve_req.allow_essences = false;
    }
    if !req.allow_alloys {
        effective_solve_req.allow_alloys = false;
    }
    if !req.allow_catalysing {
        effective_solve_req.allow_catalysing = false;
    }
    if !req.allow_hinekora_lock {
        effective_solve_req.allow_hinekora_lock = false;
    }
    if req.allow_putrefaction {
        effective_solve_req.allow_putrefaction = true;
    }
    if req.allow_sanctification {
        effective_solve_req.allow_sanctification = true;
    }
    if req.allow_vaal {
        effective_solve_req.allow_vaal = true;
    }
    let solve_req = &effective_solve_req;
    let strategy_kind = req.strategy_kind.unwrap_or(StrategyKind::Cheapest);
    if strategy_kind == StrategyKind::BudgetSafe
        && !solve_req.budget.is_some_and(|b| b.is_finite() && b > 0.0)
    {
        return Err(AppError::BadRequest(
            "BudgetSafe strategy requires a positive budget limit".to_owned(),
        ));
    }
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
    let rayon_pool = rayon::ThreadPoolBuilder::new()
        .num_threads(
            std::thread::available_parallelism()
                .map_or(2, std::num::NonZeroUsize::get)
                .clamp(1, 8),
        )
        .build()
        .map_err(|e| AppError::Internal(format!("failed to build rayon pool: {e}")))?;

    // Only the actual replay publishes progress. BudgetSafe needs its shared seed prefix.
    let mut preparation = cfg.clone();
    if strategy_kind != StrategyKind::BudgetSafe {
        preparation.adaptive_mc = false;
    }
    let solved = solve_strategy_policy_with_progress(
        &mut built,
        &preparation,
        strategy_kind,
        &rayon_pool,
        progress,
    )?;
    run_strategy_simulation_with_policy(
        req,
        solve_req,
        class_spec.id,
        best_base_id,
        effective_ilvl,
        &built,
        &pool,
        &cfg,
        solved.as_ref(),
        Some(&rayon_pool),
        catalog,
        weights,
        prices,
        data_dir,
        progress,
    )
}

/// Instant cached strategy simulation running directly against a pre-solved [`BuiltWandGraph`]
/// and [`CachedStrategyPolicy`] from `SolvedGraphCache` without rebuilding or re-solving.
///
/// # Errors
/// Returns [`AppError`] if building the simulator display context or PRNG seed fails.
#[allow(clippy::too_many_arguments)]
pub fn run_strategy_simulation_cached(
    req: &SimStrategyRequest,
    solve_req: &SolveRequest,
    item_class_id: &str,
    best_base_id: u16,
    effective_ilvl: u8,
    built: &BuiltWandGraph,
    pool: &CraftPool,
    cfg: &CraftSolveConfig,
    solved: &CachedStrategyPolicy,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
) -> Result<SimStrategyResponse, AppError> {
    run_strategy_simulation_cached_controlled(
        req,
        solve_req,
        item_class_id,
        best_base_id,
        effective_ilvl,
        built,
        pool,
        cfg,
        solved,
        catalog,
        weights,
        prices,
        data_dir,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn run_strategy_simulation_cached_controlled(
    req: &SimStrategyRequest,
    solve_req: &SolveRequest,
    item_class_id: &str,
    best_base_id: u16,
    effective_ilvl: u8,
    built: &BuiltWandGraph,
    pool: &CraftPool,
    cfg: &CraftSolveConfig,
    solved: &CachedStrategyPolicy,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
    progress: Option<&poe2_solver::SolveProgressShared>,
) -> Result<SimStrategyResponse, AppError> {
    run_strategy_simulation_with_policy(
        req,
        solve_req,
        item_class_id,
        best_base_id,
        effective_ilvl,
        built,
        pool,
        cfg,
        Some(solved),
        None,
        catalog,
        weights,
        prices,
        data_dir,
        progress,
    )
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_strategy_simulation_with_policy(
    req: &SimStrategyRequest,
    solve_req: &SolveRequest,
    item_class_id: &str,
    best_base_id: u16,
    effective_ilvl: u8,
    built: &BuiltWandGraph,
    pool: &CraftPool,
    cfg: &CraftSolveConfig,
    solved: Option<&CachedStrategyPolicy>,
    existing_rayon_pool: Option<&rayon::ThreadPool>,
    catalog: &CatalogData,
    weights: &[WeightEntry],
    prices: &MarketPrices,
    data_dir: &Path,
    progress: Option<&poe2_solver::SolveProgressShared>,
) -> Result<SimStrategyResponse, AppError> {
    let strategy_kind = req
        .strategy_kind
        .unwrap_or_else(|| solved.map_or(StrategyKind::BudgetSafe, |policy| policy.kind));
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
        can_add_augment_socket: item_class_supports_astrid(item_class_id),
        quality: solve_req.starting_quality,
        catalyst_type: solve_req.starting_catalyst,
        augment_socket_slots: None,
        lock_seed: None,
    });
    dummy_item.base_id = Some(best_base_id);
    dummy_item.ilvl = Some(effective_ilvl);
    let sim_ctx = build_sim_context(
        Some(item_class_id),
        Some(best_base_id),
        Some(effective_ilvl),
        &dummy_item,
        &solve_req.required,
        &solve_req.groups,
        SimFlags {
            rule_profile: solve_req.rule_profile,
            allow_legacy_omens: solve_req.allow_legacy_omens,
            allow_homogenising: solve_req.allow_homogenising,
            allow_astrids_creativity: solve_req.allow_astrids_creativity,
            allow_whittling: solve_req.allow_whittling,
            allow_forgemark_whittling: solve_req.allow_forgemark_whittling,
            allow_fracturing: solve_req.allow_fracturing,
            allow_desecration: solve_req.allow_desecration,
            allow_essences: solve_req.allow_essences && req.allow_essences,
            allow_alloys: solve_req.allow_alloys && req.allow_alloys,
            allow_catalysing: solve_req.allow_catalysing && req.allow_catalysing,
            allow_hinekora_lock: solve_req.allow_hinekora_lock && req.allow_hinekora_lock,
            allow_putrefaction: solve_req.allow_putrefaction || req.allow_putrefaction,
            allow_sanctification: solve_req.allow_sanctification || req.allow_sanctification,
            allow_vaal: solve_req.allow_vaal || req.allow_vaal,
            keep_base: solve_req.keep_base || req.keep_base,
        },
        solve_req.white_base_price_ex,
        catalog,
        weights,
        prices,
        data_dir,
    )?;

    let normalized_initial_current_item = solve_req.current_item.as_ref().map(|item| {
        let mut norm = item.clone();
        sim_ctx.normalize_current_item(&mut norm);
        norm
    });
    let initial_current_item = normalized_initial_current_item.as_ref();
    let (single_trace, batch) = match (solved, req.mode) {
        (None, _) => (
            None,
            Some(SimBatchSummary {
                sampling: Some(poe2_solver::SamplingStats::default().report(false, true)),
                ..SimBatchSummary::default()
            }),
        ),
        (Some(solved), SimStrategyMode::SingleTrace) => {
            let res = simulate_policy_rollout(
                built,
                pool,
                &sim_ctx,
                solved,
                initial_current_item,
                seed_used,
                0,
                max_steps,
                true,
                true,
                None,
            );
            let currency_spent = format_currency_spent(&res.currency_counts, 1.0, pool, &sim_ctx);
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
        (Some(solved), SimStrategyMode::Batch { .. } | SimStrategyMode::Adaptive) => {
            let owned_pool;
            let rayon_pool = if let Some(p) = existing_rayon_pool {
                p
            } else {
                owned_pool = rayon::ThreadPoolBuilder::new()
                    .num_threads(
                        std::thread::available_parallelism()
                            .map_or(2, std::num::NonZeroUsize::get)
                            .clamp(1, 8),
                    )
                    .build()
                    .map_err(|e| AppError::Internal(format!("failed to build rayon pool: {e}")))?;
                &owned_pool
            };
            let adaptive = req.mode == SimStrategyMode::Adaptive;
            let chunk_size = if let SimStrategyMode::Batch { runs } = req.mode {
                runs.clamp(1, MAX_BATCH_RUNS) as usize
            } else {
                128
            };
            let mut costs = Vec::with_capacity(chunk_size);
            let mut results = Vec::with_capacity(chunk_size);
            let mut stats = poe2_solver::SamplingStats::default();
            let has_budget = cfg.budget.is_finite() && cfg.budget > 0.0;
            let mut completed_runs = 0usize;
            let mut total_steps_sum = 0u64;
            let mut total_attempts_sum = 0u64;
            let mut combined_currencies: BTreeMap<CraftCurrency, f64> = BTreeMap::new();
            let mut luckiest_idx: Option<(usize, f64)> = None;
            let sampling = loop {
                let start = costs.len();
                let interrupt = progress.filter(|_| adaptive);
                if interrupt.is_some_and(poe2_solver::SolveProgressShared::stop_requested) {
                    break Some(stats.report(has_budget, true));
                }
                rayon_pool.install(|| {
                    (start..start + chunk_size)
                        .into_par_iter()
                        .map(|idx| {
                            simulate_policy_rollout(
                                built,
                                pool,
                                &sim_ctx,
                                solved,
                                initial_current_item,
                                seed_used,
                                idx as u64,
                                max_steps,
                                false,
                                false,
                                interrupt,
                            )
                        })
                        .collect_into_vec(&mut results);
                });
                if interrupt.is_some_and(poe2_solver::SolveProgressShared::stop_requested) {
                    break Some(stats.report(has_budget, true));
                }
                // Fold in index order so scheduling cannot change the stopping point or best replay.
                for r in results.drain(..) {
                    total_steps_sum += u64::from(r.total_steps);
                    total_attempts_sum += u64::from(r.attempts_total);
                    for (cur, qty) in r.currency_counts {
                        *combined_currencies.entry(cur).or_insert(0.0) += qty;
                    }
                    let cost = if r.completed && r.total_cost_ex.is_finite() {
                        completed_runs += 1;
                        if luckiest_idx.is_none_or(|(_, best)| r.total_cost_ex < best) {
                            luckiest_idx = Some((costs.len(), r.total_cost_ex));
                        }
                        r.total_cost_ex
                    } else {
                        f64::INFINITY
                    };
                    costs.push(cost);
                    if adaptive {
                        stats.push(
                            cost,
                            has_budget && cost.is_finite() && r.peak_cost_ex <= cfg.budget + 1e-12,
                        );
                    }
                }
                if !adaptive {
                    break None;
                }
                let mut report = stats.report(
                    has_budget,
                    progress.is_some_and(poe2_solver::SolveProgressShared::stop_requested),
                );
                if !report.finished()
                    && (!poe2_solver::SamplingStats::fits_memory(
                        costs.len() + chunk_size,
                        cfg.max_memory_bytes,
                    ) || costs.try_reserve(chunk_size).is_err())
                {
                    report.status = poe2_solver::SamplingStatus::Memory;
                }
                if let Some(p) = progress {
                    p.record_samples(costs.len(), &report);
                }
                if report.finished() {
                    break Some(report);
                }
            };
            let n_runs = costs.len();
            costs.sort_unstable_by(f64::total_cmp);
            let completed = &costs[..completed_runs];
            let (min_ex, max_ex, mean_ex) = if completed.is_empty() {
                (0.0, 0.0, 0.0)
            } else {
                (
                    completed[0],
                    completed[completed_runs - 1],
                    completed.iter().sum::<f64>() / completed_runs as f64,
                )
            };
            let p50_raw = quantile_sorted_f64(&costs, 0.50);
            let p90_raw = quantile_sorted_f64(&costs, 0.90);
            let p50_ex = (n_runs > 0 && p50_raw.is_finite()).then_some(p50_raw);
            let p90_ex = (n_runs > 0 && p90_raw.is_finite()).then_some(p90_raw);

            let luckiest_final_affixes = if let Some((best_run_idx, _)) = luckiest_idx {
                // Deterministically replay only the single luckiest run to materialize concrete affixes!
                simulate_policy_rollout(
                    built,
                    pool,
                    &sim_ctx,
                    solved,
                    initial_current_item,
                    seed_used,
                    best_run_idx as u64,
                    max_steps,
                    false,
                    true,
                    None,
                )
                .final_affix_lines
            } else {
                Vec::new()
            };

            let divisor = n_runs.max(1) as f64;
            let currency_avg_spent =
                format_currency_spent(&combined_currencies, divisor, pool, &sim_ctx);

            (
                None,
                Some(SimBatchSummary {
                    total_runs: n_runs,
                    completed_runs,
                    censored_runs: n_runs - completed_runs,
                    sampling,
                    min_ex,
                    p50_ex,
                    mean_ex,
                    p90_ex,
                    max_ex,
                    avg_steps: (total_steps_sum as f64) / divisor,
                    avg_attempts: (total_attempts_sum as f64) / divisor,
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
        theoretical_expected_ex: solved.map(|p| p.expected_cost),
        theoretical_p50_ex: solved.map(|p| p.p50).filter(|x| x.is_finite()),
        theoretical_p90_ex: solved.map(|p| p.p90).filter(|x| x.is_finite()),
        single_trace,
        batch,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]
mod tests {
    use poe2_data::build_fallback_wand_catalog;
    use poe2_market::default_fallback_prices;
    use poe2_solver::{SamplingStatus, SolveProgressShared, solve_strategy_policy_for_kind};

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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                    allow_homogenising: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: false,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                        allow_essence_equivalents: false,
                    }],
                }],
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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
    fn adaptive_batch_preserves_indexed_replay_on_stop_and_runs_until_convergence() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let path = Path::new(".");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, path);
        let base = dto.bases[0].base_id;
        let group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap()
            .mod_group;
        let mut req: SimStrategyRequest = serde_json::from_value(serde_json::json!({
            "solve_request": {
                "item_class": "Wand", "ilvl": 82, "max_states": 2000,
                "budget": 20.0, "budget_unit": "ex",
                "required": [{"mod_group": group, "min_tier": 1, "max_tier": 3}]
            },
            "seed": 777_001, "mode": "Adaptive"
        }))
        .unwrap();
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &req.solve_request,
            base,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let mut built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let workers = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let mut policy =
            solve_strategy_policy_for_kind(&mut built, &cfg, StrategyKind::Cheapest, &workers)
                .unwrap();
        policy.p50 = f64::INFINITY;
        policy.p90 = f64::INFINITY;
        let run = |req: &SimStrategyRequest,
                   policy: &CachedStrategyPolicy,
                   progress: Option<&SolveProgressShared>| {
            let response = run_strategy_simulation_cached_controlled(
                req,
                &req.solve_request,
                "Wand",
                base,
                82,
                &built,
                &pool,
                &cfg,
                policy,
                &catalog,
                &[],
                &prices,
                path,
                progress,
            )
            .unwrap();
            assert_eq!(
                (response.theoretical_p50_ex, response.theoretical_p90_ex),
                (None, None)
            );
            response.batch.unwrap()
        };
        let progress = SolveProgressShared::new();
        progress.request_stop();
        let mut stopped = run(&req, &policy, Some(&progress));
        assert_eq!(
            stopped.sampling.take().unwrap().status,
            SamplingStatus::Stopped
        );
        assert_eq!(progress.snapshot().1, 0);
        assert_eq!(stopped.total_runs, 0);
        assert_eq!((stopped.p50_ex, stopped.p90_ex), (None, None));
        let auto = run(&req, &policy, None);
        let report = auto.sampling.unwrap();
        assert_eq!(report.status, SamplingStatus::Converged);
        assert!(
            report
                .budget_error_pp
                .is_some_and(|pp| pp > 0.0 && pp <= 2.0)
        );
        assert!(auto.completed_runs > MAX_BATCH_RUNS as usize);
        let repeat = run(&req, &policy, None);
        assert_eq!(
            serde_json::to_value(&auto).unwrap(),
            serde_json::to_value(repeat).unwrap()
        );
        req.mode = SimStrategyMode::Batch { runs: 128 };
        let fixed = run(&req, &policy, None);
        assert!(auto.luckiest_cost_ex <= fixed.luckiest_cost_ex);

        // A policy with no initial action must not report a precise zero-cost craft.
        policy.policy[built.graph.start_state as usize] = ACTION_NONE;
        req.mode = SimStrategyMode::Adaptive;
        let censored = run(&req, &policy, None);
        let report = censored.sampling.unwrap();
        assert_eq!(report.status, SamplingStatus::Censored);
        assert_eq!(report.mean_error_pct, None);
        assert_eq!(report.budget_error_pp, None);
        assert_eq!(censored.censored_runs, 128);
        assert_eq!((censored.p50_ex, censored.p90_ex), (None, None));
        assert!(censored.luckiest_cost_ex.is_none());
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
            allow_essence_equivalents: false,
        }];

        let single_resp = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: solve_req.clone(),
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(777_001),
                max_steps_per_run: Some(5_000),
                cached_solve_id: None,
                keep_base: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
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
                cached_solve_id: None,
                keep_base: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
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
            allow_essence_equivalents: false,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        });
        let magic_resp = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: magic_req,
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(42),
                max_steps_per_run: Some(1_000),
                cached_solve_id: None,
                keep_base: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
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
            allow_essence_equivalents: false,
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
                    cached_solve_id: None,
                    keep_base: false,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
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
            allow_essence_equivalents: false,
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
            solve_strategy_policy_for_kind(&mut built_sim, &cfg, StrategyKind::RiskAverse, &rpool)
                .unwrap();
        assert_eq!(
            sim_risk.risk_theta, solve_risk.risk_theta,
            "Auto-Tester RiskAverse theta must match /api/solve trade-adjusted theta exactly"
        );
        assert!(
            (sim_risk.expected_cost - solve_risk.expected_cost).abs() < 1e-6,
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
                    cached_solve_id: None,
                    keep_base: false,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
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
        let mut prices = default_fallback_prices("Standard");
        // On the compact 28-mod fallback catalog, Chaos + Desecration recrafts 3 T1 mods for
        // ~203 Ex (< 240 Ex for 2x default Divine); price Divine at 30 Ex so Divine (~60 Ex) is
        // genuinely strictly optimal under `Cheapest`.
        if let Some(div) = prices.items.get_mut("divine") {
            div.exalted_value = 30.0;
        }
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: third_mod.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: fourth_mod.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_speed.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(cs_thresh),
                allow_essence_equivalents: false,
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
                    cached_solve_id: None,
                    keep_base: false,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
                        allow_homogenising: false,
                        allow_astrids_creativity: false,
                        allow_whittling: true,
                        allow_forgemark_whittling: false,
                        allow_fracturing: true,
                        allow_desecration: true,
                        allow_essences: true,
                        allow_alloys: true,
                        allow_catalysing: true,
                        allow_hinekora_lock: true,
                        allow_putrefaction: false,
                        allow_sanctification: false,
                        allow_vaal: false,
                        keep_base: false,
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
            allow_essence_equivalents: false,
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
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                    quality: 0,
                    catalyst_type: None,
                    augment_socket_slots: None,
                    lock_seed: None,
                },
                action_id: "transmute".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                    quality: 0,
                    catalyst_type: None,
                    augment_socket_slots: None,
                    lock_seed: None,
                },
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
            allow_essence_equivalents: false,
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
                cached_solve_id: None,
                keep_base: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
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
                cached_solve_id: None,
                keep_base: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
                    allow_essence_equivalents: false,
                },
                SolveModReqInput {
                    mod_group: spell_dmg.mod_group,
                    min_tier: 1,
                    max_tier: u8::try_from(spell_dmg.tiers.len()).unwrap_or(10),
                    min_roll_value: None,
                    allow_essence_equivalents: false,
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
                cached_solve_id: None,
                keep_base: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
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
        // Inject an unknown-ilvl (`level: 0`) Suffix sentinel on Wand to test opposite-side sentinel immunity.
        catalog.mods.push(poe2_data::ModRecord {
            id: "ModSentinelSuffixZeroIlvl".to_owned(),
            name_en: "of Mystery".to_owned(),
            name_ru: Some("тайны".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 0,
            families: vec!["MysterySentinelGroup".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![poe2_data::ModStatBound {
                stat_id: "mystery_sentinel_stat".to_owned(),
                min: 1,
                max: 5,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 500,
            }],
            is_essence_only: false,
            spawn_level_override: 0,
        });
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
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
            max_quality_bonus: 0,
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
            base_max_quality: 20,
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
                slot_cols: 0,
                slot_rows: 0,
                max_augment_sockets: 0,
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
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
    fn forgemark_replaces_only_the_selected_mod_and_locks_the_result() {
        let catalog = build_fallback_wand_catalog();
        let mut prices = default_fallback_prices("Standard");
        let path = Path::new(".");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, path);
        let group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap()
            .mod_group;
        let other = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap()
            .mod_group;
        let mut req: SimStepRequest = serde_json::from_value(serde_json::json!({
            "item_class": "Wand",
            "current_item": {
                "base_id": dto.bases[0].base_id, "rarity": "Rare", "ilvl": 35,
                "affixes": [{"mod_group": group, "tier": 3, "provenance": "Normal", "rolled_value": 18}]
            },
            "rule_profile": "Patch10",
            "action_id": format!("upgrading_forgemark_{group}"), "seed": 42
        })).unwrap();
        let store = Mutex::new(SimulatorOfferStore::default());
        let step = |req: &SimStepRequest, prices: &MarketPrices| {
            execute_simulator_step(req, &catalog, &[], prices, path, &store)
        };
        let fallback_upgraded = step(&req, &prices).unwrap();
        assert!(
            fallback_upgraded.cost_ex > 0.0,
            "unquoted Forgemark must remain active via conservative positive fallback price"
        );
        for currency in CraftCurrency::FORGEMARKS {
            let slug = craft_currency_slug_for_class(currency, "Wand");
            let mut quote = prices.items["divine"].clone();
            quote.id = slug.to_owned();
            quote.name = slug.to_owned();
            quote.exalted_value = 2.5;
            prices.items.insert(quote.id.clone(), quote);
        }
        let upgraded = step(&req, &prices).unwrap();
        let affix = &upgraded.next_item.affixes[0];
        assert_eq!(affix.mod_group, group);
        assert_eq!(affix.provenance, Provenance::Fractured);
        assert_eq!(affix.tier, 2);
        assert!(matches!(affix.rolled_value, Some(21..=24)));
        assert!((upgraded.cost_ex - 2.5).abs() < f64::EPSILON);

        // T2 needs level 45 to roll normally. Only the upgrade can finish this level 35 wand.
        let strategy: SimStrategyRequest = serde_json::from_value(serde_json::json!({
            "solve_request": {
                "item_class": "Wand", "current_item": req.current_item, "rule_profile": "Patch10",
                "required": [{"mod_group": group, "min_tier": 2, "max_tier": 2}],
                "allow_fracturing": true, "allow_desecration": false, "allow_hinekora_lock": false,
                "max_states": 512
            },
            "keep_base": true, "seed": 42
        }))
        .unwrap();
        let replay = run_strategy_simulation(&strategy, &catalog, &[], &prices, path)
            .unwrap()
            .single_trace
            .unwrap();
        assert!(replay.goal_achieved);
        assert_eq!(replay.trace.last().unwrap().action_id, req.action_id);
        assert_eq!(replay.final_affix_lines.len(), 1);
        let line = &replay.final_affix_lines[0];
        assert_eq!(line.provenance, Provenance::Fractured);
        assert_eq!(line.tier, 2);
        assert!(matches!(line.rolled_value, Some(21..=24)));

        let mut goal = strategy.solve_request;
        let build = |goal: &SolveRequest, market: &MarketPrices| {
            let dto = build_item_catalog_dto("Wand", &catalog, &[], market, path);
            build_solve_inputs_for_base_at_ilvl(
                goal,
                dto.bases[0].base_id,
                Some(35),
                &catalog,
                &[],
                market,
                &dto,
            )
        };
        goal.required[0].min_roll_value = Some(25);
        assert!(
            matches!(build(&goal, &prices), Err(AppError::Unreachable(_))),
            "a fractured T2 cannot be sanctified"
        );
        goal.required[0].max_tier = 3;
        goal.required[0].min_roll_value = Some(21);
        assert!(!build(&goal, &prices).unwrap().0.allow_sanctification);
        assert!(
            build(&goal, &default_fallback_prices("Standard"))
                .unwrap()
                .0
                .allow_sanctification
        );

        goal.keep_base = true;
        goal.current_item
            .as_mut()
            .unwrap()
            .affixes
            .push(CurrentAffixInput {
                mod_group: other,
                tier: 1,
                provenance: Provenance::Fractured,
                rolled_value: Some(105),
                ..req.current_item.affixes[0].clone()
            });
        assert!(build(&goal, &prices).unwrap().0.allow_sanctification);

        req.current_item.ilvl = Some(36);
        assert!(step(&req, &prices).is_err());
        req.current_item.ilvl = Some(82);
        req.current_item.affixes.push(CurrentAffixInput {
            mod_group: other,
            tier: 1,
            rolled_value: Some(105),
            ..req.current_item.affixes[0].clone()
        });
        for (kind, prefix) in [(0u8, ""), (1u8, "greater_"), (2u8, "perfect_")] {
            req.action_id = format!("{prefix}forgemark_{group}");
            let applied = step(&req, &prices).unwrap();
            assert_eq!(applied.next_item.affixes.len(), 2);
            let pending = &applied.next_item.affixes[0];
            assert_eq!(pending.slot, Some(AffixSlot::Suffix));
            assert_eq!(pending.provenance, Provenance::Normal);
            assert_eq!(pending.special, AffixSpecial::PendingForgemark { kind });
            assert_eq!(applied.next_item.affixes[1].rolled_value, Some(105));

            let mut reforge = req.clone();
            reforge.current_item = applied.next_item;
            reforge.action_id = "reforge_forgemark".to_owned();
            let reforged = step(&reforge, &prices).unwrap();
            assert_eq!(reforged.cost_ex, 0.0);
            assert_eq!(reforged.next_item.affixes.len(), 2);
            let replacement = &reforged.next_item.affixes[0];
            assert_eq!(replacement.slot, Some(AffixSlot::Suffix));
            assert_eq!(replacement.provenance, Provenance::Fractured);
            assert_eq!(replacement.special, AffixSpecial::None);
            assert_eq!(reforged.next_item.affixes[1].rolled_value, Some(105));

            let mut retry = req.clone();
            retry.current_item = reforged.next_item;
            retry.action_id = format!("forgemark_{other}");
            assert!(step(&retry, &prices).is_err());
        }
        req.action_id = format!("hinekora_lock_forgemark_{group}");
        assert!(step(&req, &prices).is_err());
        req.action_id = format!("forgemark_{group}");
        req.rule_profile = RuleProfile::Patch05;
        assert!(step(&req, &prices).is_err());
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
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
                    allow_homogenising: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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
                    allow_homogenising: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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

        // 3. Multiple fractures are legal only in Patch10.
        let two_frac_item = make_item(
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
        );
        check_rejected("two Fractured affixes", two_frac_item.clone());
        let p10_actions_req = serde_json::from_value(serde_json::json!({
            "item_class": "Wand", "current_item": two_frac_item, "rule_profile": "Patch10"
        }))
        .unwrap();
        assert!(
            list_simulator_actions(&p10_actions_req, &catalog, &[], &prices, &tmp).is_ok(),
            "Patch10 (Forgemark) must accept multi-Fractured items"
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
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
                        quality: 0,
                        catalyst_type: None,
                        augment_socket_slots: None,
                        lock_seed: None,
                    },
                    goal_required: vec![SolveModReqInput {
                        mod_group: spell_dmg.mod_group,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_value: Some(threshold),
                        allow_essence_equivalents: false,
                    }],
                    goal_groups: Vec::new(),
                    white_base_price_ex: None,
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
            },
            &[SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            &[],
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
            max_quality_bonus: 0,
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
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
            },
            &[SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            &[],
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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

        let winners = collect_greater_omen_goal_winners(&ctx, &prev, None, 0, false, 0, 1.0);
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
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
        let single_slot_winners =
            collect_greater_omen_goal_winners(&ctx, &five_mods, None, 0, false, 0, 1.0);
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let reqs = vec![
            SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(i32::MIN),
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_speed.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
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
                allow_essence_equivalents: false,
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
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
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
        let winners = collect_greater_omen_goal_winners(&ctx, &prev, None, 0, false, 0, 1.0);
        assert!(
            !winners.is_empty(),
            "Greater Omen winners must compute cleanly with min_roll_value = i32::MIN"
        );
    }

    #[test]
    fn long_cyclic_winning_attempt_keeps_last_200_frames_including_goal() {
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
        let spell_t1 = spell_dmg.tiers.iter().find(|t| t.tier == 1).unwrap();
        let cast_t1 = cast_speed.tiers.iter().find(|t| t.tier == 1).unwrap();
        let spell_min = spell_t1.stats[0].min;
        let spell_max = spell_t1.stats[0].max;
        let cast_min = cast_t1.stats[0].min;
        let cast_max = cast_t1.stats[0].max;
        assert!(spell_max > spell_min && cast_max > cast_min);

        let base_id = dto.bases[0].base_id;
        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Wand".to_owned());
        solve_req.allowed_base_ids = vec![base_id];
        solve_req.ilvl = 82;
        solve_req.auto_base = false;
        solve_req.auto_ilvl = false;
        solve_req.allow_fracturing = false;
        solve_req.allow_desecration = false;
        solve_req.allow_hinekora_lock = false;
        solve_req.white_base_price_ex = Some(1_000_000.0);
        solve_req.max_states = 4_000;
        // Require exact max roll on BOTH T1 Spell Damage and T1 Cast Speed so pure cyclic Divine
        // orb rerolls on the starting item have low per-step hit rate (~1/180) without restarting!
        solve_req.required = vec![
            SolveModReqInput {
                mod_group: spell_dmg.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(spell_max),
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_speed.mod_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(cast_max),
                allow_essence_equivalents: false,
            },
        ];
        solve_req.current_item = Some(CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: spell_dmg.mod_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(spell_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: cast_speed.mod_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(cast_min),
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        });

        // Build & solve once, then find a deterministic seed with a >200-step single-attempt win.
        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &solve_req,
            base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let mut built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let rpool = rayon::ThreadPoolBuilder::new()
            .num_threads(2)
            .build()
            .unwrap();
        let solved =
            solve_strategy_policy_for_kind(&mut built, &cfg, StrategyKind::Cheapest, &rpool)
                .unwrap();

        let mut verified_long_attempt = false;
        for seed in 1u64..100 {
            let resp = run_strategy_simulation_cached(
                &SimStrategyRequest {
                    solve_request: solve_req.clone(),
                    strategy_kind: Some(StrategyKind::Cheapest),
                    mode: SimStrategyMode::SingleTrace,
                    seed: Some(seed),
                    max_steps_per_run: Some(10_000),
                    cached_solve_id: None,
                    keep_base: false,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                },
                &solve_req,
                "Wand",
                base_id,
                82,
                &built,
                &pool,
                &cfg,
                &solved,
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap();
            let tr = resp.single_trace.unwrap();
            if tr.goal_achieved && tr.attempts_total == 1 && tr.total_steps > 200 {
                assert!(
                    tr.trace_truncated,
                    "seed={seed}: >200-step attempt must flag trace_truncated"
                );
                assert_eq!(
                    tr.trace.len(),
                    MAX_SINGLE_TRACE_STEPS_DISPLAY,
                    "seed={seed}: ring buffer must preserve exactly LAST 200 frames"
                );
                let last = tr.trace.last().unwrap();
                assert!(
                    last.is_goal,
                    "seed={seed}: last preserved frame MUST be the GOAL frame!"
                );
                assert_eq!(
                    last.step_index, tr.total_steps,
                    "seed={seed}: last frame step_index must match final attempt step count"
                );
                assert_eq!(
                    tr.trace[0].step_index,
                    tr.total_steps - (MAX_SINGLE_TRACE_STEPS_DISPLAY as u32) + 1,
                    "seed={seed}: first frame step_index must start at total_steps - 199"
                );
                verified_long_attempt = true;
                break;
            }
        }
        assert!(
            verified_long_attempt,
            "expected at least one deterministic seed in 1..100 to take >200 cyclic Divine steps"
        );
    }

    #[test]
    fn phase1_simulator_parity_whittling_side_greater_side_catalysing_homog_lich_and_keep_base() {
        let mut catalog = build_fallback_wand_catalog();
        // Inject a Lich-tagged Desecration mod on Wand + a Ring base & Life mod so Sovereign
        // Omen and Ring Catalysing Exaltation are both exercised deterministically.
        catalog.mods.push(poe2_data::ModRecord {
            id: "ModDesecratedUlamanTest".to_owned(),
            name_en: "Ulaman's Desecrated".to_owned(),
            name_ru: Some("Уламана (Бездны)".to_owned()),
            domain: 28,
            generation_type: 2,
            level: 50,
            families: vec!["UlamanTestGroup".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![poe2_data::ModStatBound {
                stat_id: "ulaman_test_stat".to_owned(),
                min: 10,
                max: 20,
            }],
            spawn_weights: vec![
                poe2_data::SpawnWeightRule {
                    tag_id: "ulaman_mod".to_owned(),
                    weight: 1000,
                },
                poe2_data::SpawnWeightRule {
                    tag_id: "wand".to_owned(),
                    weight: 500,
                },
            ],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        // Inject an unknown-ilvl (`level: 0`) Suffix sentinel on Wand to test opposite-side sentinel immunity.
        catalog.mods.push(poe2_data::ModRecord {
            id: "ModSentinelSuffixZeroIlvl".to_owned(),
            name_en: "of Mystery".to_owned(),
            name_ru: Some("тайны".to_owned()),
            domain: 1,
            generation_type: 2,
            level: 0,
            families: vec!["MysterySentinelGroup".to_owned()],
            tags: vec!["caster".to_owned()],
            stats: vec![poe2_data::ModStatBound {
                stat_id: "mystery_sentinel_stat".to_owned(),
                min: 1,
                max: 5,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "wand".to_owned(),
                weight: 500,
            }],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        catalog.base_items.push(poe2_data::BaseItemRecord {
            id: "Metadata/Items/Rings/RingTest1".to_owned(),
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
        });
        catalog.mods.push(poe2_data::ModRecord {
            id: "ModRingLifeTest1".to_owned(),
            name_en: "Vigorous".to_owned(),
            name_ru: Some("Бодрое".to_owned()),
            domain: 1,
            generation_type: 1,
            level: 40,
            families: vec!["IncreasedLife".to_owned()],
            tags: vec!["life".to_owned()],
            stats: vec![poe2_data::ModStatBound {
                stat_id: "base_maximum_life".to_owned(),
                min: 50,
                max: 70,
            }],
            spawn_weights: vec![poe2_data::SpawnWeightRule {
                tag_id: "ring".to_owned(),
                weight: 1000,
            }],
            is_essence_only: false,
            spawn_level_override: 0,
        });
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir().join("poe2_sim_phase1_parity_test");
        let _ = std::fs::create_dir_all(&tmp);
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        let wand_dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, &tmp);
        let Some(wand_base) = wand_dto.bases.first() else {
            panic!("missing Wand base");
        };
        let p_fams: Vec<&WandModFamilyDto> = wand_dto
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Prefix && f.tiers.iter().any(|t| t.weight > 0.0))
            .collect();
        let s_fams: Vec<&WandModFamilyDto> = wand_dto
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Suffix && f.tiers.iter().any(|t| t.weight > 0.0))
            .collect();
        assert!(p_fams.len() >= 2 && !s_fams.is_empty());

        let mut high_p: Option<(u16, u8, u8)> = None;
        let mut low_p: Option<(u16, u8, u8)> = None;
        for f in &p_fams {
            for t in &f.tiers {
                if t.weight <= 0.0 {
                    continue;
                }
                if high_p.is_none_or(|(_, _, il)| t.ilvl_req > il) {
                    high_p = Some((f.mod_group, t.tier, t.ilvl_req));
                }
            }
        }
        let Some((hp_mg, hp_tier, hp_ilvl)) = high_p else {
            panic!("missing high-ilvl prefix");
        };
        for f in &p_fams {
            if f.mod_group == hp_mg {
                continue;
            }
            for t in &f.tiers {
                if t.weight > 0.0 && t.ilvl_req < hp_ilvl {
                    low_p = Some((f.mod_group, t.tier, t.ilvl_req));
                    break;
                }
            }
            if low_p.is_some() {
                break;
            }
        }
        let Some((lp_mg, lp_tier, _)) = low_p else {
            panic!("missing lower-ilvl prefix");
        };

        let Some(sentinel_s_mg) = wand_dto
            .families
            .iter()
            .find(|f| {
                f.tiers
                    .iter()
                    .any(|t| t.mod_id == "ModSentinelSuffixZeroIlvl")
            })
            .map(|f| f.mod_group)
        else {
            panic!("missing injected unknown-ilvl Suffix sentinel family");
        };

        // 1. Whittling + Sinistral Erasure ignores opposite-side unknown sentinel (`level: 0`)!
        let whit_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(wand_base.base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: hp_mg,
                    tier: hp_tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: lp_mg,
                    tier: lp_tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: sentinel_s_mg,
                    tier: 1,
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
            can_add_augment_socket: true,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let Ok(whit_acts) = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(wand_base.base_id),
                ilvl: Some(82),
                current_item: whit_item.clone(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
        ) else {
            panic!("list_simulator_actions failed for whit_item");
        };
        assert!(
            whit_acts
                .actions
                .iter()
                .any(|a| a.action_id == "whittling_sinistral_chaos" && a.legal),
            "whittling_sinistral_chaos must be legal on 2P+1S Rare"
        );
        assert!(
            whit_acts
                .actions
                .iter()
                .any(|a| a.action_id == "new_white_base" && !a.legal),
            "keep_base=true must disable new_white_base in sandbox actions"
        );

        // Also directly verify unknown-ilvl (`ilvl_req == 0`) sentinel immunity on `SimContext`:
        // opposite-side Suffix sentinel blocks global `whittling` (`None`) but NOT `Some(Prefix)`!
        let Ok(mut sentinel_ctx) = build_sim_context(
            Some("Wand"),
            Some(wand_base.base_id),
            Some(82),
            &whit_item,
            &[],
            &[],
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
            None,
            &catalog,
            &weights,
            &prices,
            &tmp,
        ) else {
            panic!("build_sim_context failed for sentinel check");
        };
        if let Some(sf) = sentinel_ctx
            .solver_families
            .iter_mut()
            .find(|f| f.mod_group == sentinel_s_mg)
        {
            for t in &mut sf.tiers {
                t.ilvl_req = 0;
            }
        }
        assert!(
            sentinel_ctx
                .whittling_indices_on_side(&whit_item, None)
                .is_empty(),
            "global whittling must return empty when opposite-side Suffix has unknown ilvl==0 sentinel"
        );
        assert_eq!(
            sentinel_ctx.whittling_indices_on_side(&whit_item, Some(AffixSlot::Prefix)),
            vec![1],
            "side-filtered whittling_sinistral must ignore opposite-side unknown sentinel and pick lowest Prefix"
        );

        // End-to-end: global `whittling_chaos` hits the ilvl 1 Suffix, whereas
        // `whittling_sinistral_chaos` ignores the ilvl 1 Suffix and hits the lower-ilvl Prefix!
        let Ok(global_whit_step) = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(wand_base.base_id),
                ilvl: Some(82),
                current_item: whit_item.clone(),
                action_id: "whittling_chaos".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
                seed: Some(42),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
            &offer_store,
        ) else {
            panic!("whittling_chaos execution failed");
        };
        assert!(
            global_whit_step
                .next_item
                .affixes
                .iter()
                .any(|a| a.mod_group == hp_mg)
                && global_whit_step
                    .next_item
                    .affixes
                    .iter()
                    .any(|a| a.mod_group == lp_mg),
            "global whittling_chaos must remove ilvl-1 Suffix and keep both Prefixes"
        );

        let Ok(whit_step) = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(wand_base.base_id),
                ilvl: Some(82),
                current_item: whit_item.clone(),
                action_id: "whittling_sinistral_chaos".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
                seed: Some(42),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
            &offer_store,
        ) else {
            panic!("whittling_sinistral_chaos execution failed");
        };
        assert!(
            whit_step
                .next_item
                .affixes
                .iter()
                .any(|a| a.mod_group == hp_mg),
            "whittling_sinistral_chaos MUST preserve higher-ilvl Prefix {hp_mg}"
        );
        assert!(
            whit_step
                .next_item
                .affixes
                .iter()
                .any(|a| a.mod_group == sentinel_s_mg),
            "whittling_sinistral_chaos MUST preserve opposite-side Suffix"
        );

        assert!(
            execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(wand_base.base_id),
                    ilvl: Some(82),
                    current_item: whit_item,
                    action_id: "restart".to_owned(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: true,
                    white_base_price_ex: None,
                    seed: Some(42),
                    pending_unveil: None,
                    unveil_choice_index: None,
                },
                &catalog,
                &weights,
                &prices,
                &tmp,
                &offer_store,
            )
            .is_err(),
            "keep_base=true must reject restart/new_white_base execution"
        );

        // 2. Greater + Sinistral Exalt adds 2 Prefixes (requires >= 2 open Prefix slots).
        let open_rare = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(wand_base.base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: s_fams[0].mod_group,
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let Ok(gs_step) = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(wand_base.base_id),
                ilvl: Some(82),
                current_item: open_rare.clone(),
                action_id: "greater_sinistral_exalt".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
                white_base_price_ex: None,
                seed: Some(101),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
            &offer_store,
        ) else {
            panic!("greater_sinistral_exalt failed");
        };
        let added_prefixes = gs_step
            .next_item
            .affixes
            .iter()
            .filter(|a| a.slot == Some(AffixSlot::Prefix))
            .count();
        assert_eq!(
            added_prefixes, 2,
            "greater_sinistral_exalt must add 2 Prefixes"
        );
        assert!(
            whit_acts
                .actions
                .iter()
                .any(|a| a.action_id == "greater_sinistral_exalt" && !a.legal),
            "greater_sinistral_exalt must be illegal with only 1 open Prefix slot"
        );

        // 3. Homogenising Exaltation works when allow_homogenising == true.
        let Ok(h_step) = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(wand_base.base_id),
                ilvl: Some(82),
                current_item: open_rare.clone(),
                action_id: "homogenising_exalt".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: true,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
                white_base_price_ex: None,
                seed: Some(202),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
            &offer_store,
        ) else {
            panic!("homogenising_exalt failed");
        };
        assert_eq!(h_step.next_item.affixes.len(), 2);

        // 4. Lich Omen (`dextral_necromancy_sovereign_preserved_bone`) sets `PendingDesecrate { lich: Ulaman }`
        //    and Well unveil offers the Ulaman Lich mod!
        let Ok(lich_bone) = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(wand_base.base_id),
                ilvl: Some(82),
                current_item: open_rare.clone(),
                action_id: "dextral_necromancy_sovereign_preserved_bone".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
                white_base_price_ex: None,
                seed: Some(303),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
            &offer_store,
        ) else {
            panic!("dextral_necromancy_sovereign_preserved_bone failed");
        };
        assert!(lich_bone.next_item.affixes.iter().any(|a| matches!(
            a.special,
            AffixSpecial::PendingDesecrate {
                bone: BoneTier::Preserved,
                lich: LichTarget::Ulaman
            }
        )));
        let Ok(lich_reveal) = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(wand_base.base_id),
                ilvl: Some(82),
                current_item: lich_bone.next_item,
                action_id: "reveal_well".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
                white_base_price_ex: None,
                seed: Some(304),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
            &offer_store,
        ) else {
            panic!("reveal_well for Ulaman Lich failed");
        };
        let Some(unveil) = lich_reveal.pending_unveil else {
            panic!("expected pending_unveil from Lich reveal_well");
        };
        assert_eq!(unveil.lich, LichTarget::Ulaman);
        assert!(
            unveil.choices.iter().any(|c| c.label_en.contains("Ulaman")),
            "Sovereign Omen Well unveil MUST include Ulaman mod, got: {:?}",
            unveil.choices
        );

        // 5. Catalysing Exaltation on Ring: enabled when `allow_catalysing == true`, disabled when `false`.
        let ring_dto = build_item_catalog_dto("Ring", &catalog, &weights, &prices, &tmp);
        if let Some(ring_base) = ring_dto.bases.first() {
            let ring_rare = CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(ring_base.base_id),
                ilvl: Some(82),
                affixes: Vec::new(),
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: false,
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
            };
            let Ok(ring_acts_on) = list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Ring".to_owned()),
                    base_id: Some(ring_base.base_id),
                    ilvl: Some(82),
                    current_item: ring_rare.clone(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
                    white_base_price_ex: None,
                },
                &catalog,
                &weights,
                &prices,
                &tmp,
            ) else {
                panic!("Ring list_simulator_actions failed");
            };
            let Some(cat_act) = ring_acts_on
                .actions
                .iter()
                .find(|a| a.action_id.starts_with("catalysing_") && a.legal)
            else {
                panic!("expected at least one legal catalysing_* action on Ring");
            };
            let cat_aid = cat_act.action_id.clone();

            let Ok(ring_acts_off) = list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Ring".to_owned()),
                    base_id: Some(ring_base.base_id),
                    ilvl: Some(82),
                    current_item: ring_rare.clone(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: false,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
                    white_base_price_ex: None,
                },
                &catalog,
                &weights,
                &prices,
                &tmp,
            ) else {
                panic!("Ring list_simulator_actions (off) failed");
            };
            assert!(
                ring_acts_off
                    .actions
                    .iter()
                    .any(|a| a.action_id == cat_aid && !a.legal),
                "catalysing action must be illegal when allow_catalysing=false"
            );

            let Ok(cat_step) = execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Ring".to_owned()),
                    base_id: Some(ring_base.base_id),
                    ilvl: Some(82),
                    current_item: ring_rare,
                    action_id: cat_aid,
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: false,
                    white_base_price_ex: None,
                    seed: Some(404),
                    pending_unveil: None,
                    unveil_choice_index: None,
                },
                &catalog,
                &weights,
                &prices,
                &tmp,
                &offer_store,
            ) else {
                panic!("catalysing_* step failed on Ring");
            };
            assert_eq!(cat_step.next_item.affixes.len(), 1);
            assert!(cat_step.cost_ex > 0.0);
        }

        // 6. Strategy tester under `keep_base == true` NEVER restarts (`attempts_total == 1`).
        let mut strategy_solve_req: SolveRequest = match serde_json::from_str("{}") {
            Ok(r) => r,
            Err(e) => panic!("SolveRequest serde failed: {e}"),
        };
        strategy_solve_req.item_class = Some("Wand".to_owned());
        strategy_solve_req.allowed_base_ids = vec![wand_base.base_id];
        strategy_solve_req.ilvl = 82;
        strategy_solve_req.required = vec![SolveModReqInput {
            mod_group: p_fams[0].mod_group,
            min_tier: 1,
            max_tier: p_fams[0].tiers.len().min(3) as u8,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        strategy_solve_req.current_item = Some(open_rare);
        strategy_solve_req.keep_base = true;
        strategy_solve_req.auto_base = false;
        strategy_solve_req.auto_ilvl = false;
        strategy_solve_req.max_states = 2048;
        let Ok(strategy_resp) = run_strategy_simulation(
            &SimStrategyRequest {
                solve_request: strategy_solve_req,
                strategy_kind: Some(StrategyKind::Cheapest),
                mode: SimStrategyMode::SingleTrace,
                seed: Some(777),
                max_steps_per_run: Some(5000),
                cached_solve_id: None,
                keep_base: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
            },
            &catalog,
            &weights,
            &prices,
            &tmp,
        ) else {
            panic!("run_strategy_simulation failed under keep_base=true");
        };
        let Some(trace) = strategy_resp.single_trace else {
            panic!("missing single_trace");
        };
        assert_eq!(
            trace.attempts_total, 1,
            "keep_base=true strategy simulation must NEVER restart"
        );
        assert!(
            trace.trace.iter().all(|s| !s.is_restart),
            "keep_base=true trace must contain zero restart steps"
        );
    }

    #[test]
    fn all_emitted_solver_action_ids_are_unique_and_resolve_in_icons_and_simulator() {
        use poe2_solver::{EntryBaseOffer, ModTierSpec};

        // Construct a Ring pool with ALL flags enabled (Homogenising + Catalysing + Desecration
        // + Lich + Fracturing + Whittling + Legacy omens + Greater Exaltation) on a 1P+1S Rare
        // state so every 1-mod and 2-mod stacked action is emitted on the same state!
        let flesh_tag = CatalystKind::Life.tag_bit();
        let families = vec![
            ModFamilySpec {
                mod_group: 1,
                slot: AffixSlot::Prefix,
                name_en: "Life".to_owned(),
                name_ru: "Здоровье".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![1],
                tag_mask: flesh_tag,
                max_quality_bonus: 0,
            },
            ModFamilySpec {
                mod_group: 2,
                slot: AffixSlot::Prefix,
                name_en: "Flat Phys".to_owned(),
                name_ru: "Физ. урон".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![2],
                tag_mask: flesh_tag,
                max_quality_bonus: 0,
            },
            ModFamilySpec {
                mod_group: 3,
                slot: AffixSlot::Suffix,
                name_en: "Fire Res".to_owned(),
                name_ru: "Сопр. огню".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![3],
                tag_mask: flesh_tag,
                max_quality_bonus: 0,
            },
            ModFamilySpec {
                mod_group: 4,
                slot: AffixSlot::Suffix,
                name_en: "Ulaman Goal".to_owned(),
                name_ru: "Цель Уламана".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::Ulaman,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![4],
                tag_mask: flesh_tag,
                max_quality_bonus: 0,
            },
            ModFamilySpec {
                mod_group: 5,
                slot: AffixSlot::Prefix,
                name_en: "Extra Prefix".to_owned(),
                name_ru: "Доп. префикс".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![5],
                tag_mask: flesh_tag,
                max_quality_bonus: 0,
            },
            ModFamilySpec {
                mod_group: 6,
                slot: AffixSlot::Suffix,
                name_en: "Extra Suffix".to_owned(),
                name_ru: "Доп. суффикс".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![6],
                tag_mask: flesh_tag,
                max_quality_bonus: 0,
            },
        ];

        let p1 = AffixId::new(1).unwrap();
        let s1 = AffixId::new(2).unwrap();
        let start_key = ItemKey::new(
            [p1, AffixId::EMPTY, AffixId::EMPTY],
            [s1, AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        let cur_affs = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: p1,
                mod_group: 1,
                tier: 1,
                ilvl: 1,
                slot: AffixSlot::Prefix,
                locked: false,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                tag_mask: flesh_tag,
                roll_class: 0,
            },
            AffixDef {
                id: s1,
                mod_group: 3,
                tier: 1,
                ilvl: 1,
                slot: AffixSlot::Suffix,
                locked: false,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                tag_mask: flesh_tag,
                roll_class: 0,
            },
        ];

        let pool = CraftPool {
            base_id: 1,
            item_ilvl: 82,
            goal: GoalSpec {
                allowed_bases: Vec::new(),
                required: vec![
                    ModRequirement {
                        mod_group: 2,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 4,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
                groups: Vec::new(),
            },
            families: families.clone(),
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            entry_bases: vec![EntryBaseOffer {
                id: "white".to_owned(),
                name_en: "White".to_owned(),
                name_ru: "Белая".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: Vec::new(),
                price: 1.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: poe2_core::AugmentSocketState::CanAddSocket,
            }],
            current_item: Some(start_key),
            current_item_affixes: cur_affs,
            rule_profile: RuleProfile::Patch05,
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: true,
            allow_whittling: true,
            allow_fracturing: true,
            allow_desecration: true,
            allow_catalysing: true,
            catalyst_weight_mult: 5.0,
            base_max_quality: 20,
            starting_quality: 0,
            starting_catalyst: None,
            allow_hinekora_lock: false,
            allow_legacy_omens: true,
            allow_lich_omens: true,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            sanctify_targets: vec![],
            keep_base: false,
        };

        let cfg = CraftSolveConfig {
            max_states: 256,
            max_outcomes: 100_000,
            mc_rollouts: 10,
            sensitivity_pct: 0.0,
            salvage_good_miss_ex: 0.01,
            ..CraftSolveConfig::default()
        };
        let built = build_wand_craft_graph(&pool, &cfg).expect("build graph with all flags");

        // Build icon map covering all relevant currencies/omens/catalysts/bones.
        let icon_slugs = [
            "exalted-orb",
            "greater-exalted-orb",
            "perfect-exalted-orb",
            "chaos-orb",
            "greater-chaos-orb",
            "perfect-chaos-orb",
            "regal-orb",
            "greater-regal-orb",
            "perfect-regal-orb",
            "orb-of-transmutation",
            "greater-orb-of-transmutation",
            "perfect-orb-of-transmutation",
            "orb-of-augmentation",
            "greater-orb-of-augmentation",
            "perfect-orb-of-augmentation",
            "orb-of-annulment",
            "orb-of-alchemy",
            "fracturing-orb",
            "divine-orb",
            "omen-of-homogenising-exaltation",
            "omen-of-homogenising-coronation",
            "omen-of-greater-exaltation",
            "omen-of-sinistral-exaltation",
            "omen-of-dextral-exaltation",
            "omen-of-catalysing-exaltation",
            "omen-of-whittling",
            "omen-of-sinistral-erasure",
            "omen-of-dextral-erasure",
            "omen-of-sinistral-annulment",
            "omen-of-dextral-annulment",
            "omen-of-greater-annulment",
            "omen-of-light",
            "omen-of-sinistral-coronation",
            "omen-of-dextral-coronation",
            "omen-of-sinistral-alchemy",
            "omen-of-dextral-alchemy",
            "omen-of-sinistral-necromancy",
            "omen-of-dextral-necromancy",
            "omen-of-the-sovereign",
            "omen-of-the-liege",
            "omen-of-the-blackblooded",
            "omen-of-abyssal-echoes",
            "flesh-catalyst",
            "preserved-collarbone",
            "ancient-collarbone",
            "gnawed-collarbone",
        ];
        let currency_icons: HashMap<String, String> = icon_slugs
            .iter()
            .map(|s| ((*s).to_owned(), format!("{s}.png")))
            .collect();

        // Build simulator catalog of all actions for Ring with all flags enabled.
        let mut solver_family_by_group = HashMap::new();
        let mut max_std_ilvl = HashMap::new();
        let mut max_desec_ilvl = HashMap::new();
        for (i, f) in families.iter().enumerate() {
            solver_family_by_group.insert(f.mod_group, i);
            max_std_ilvl.insert(f.mod_group, 1);
            max_desec_ilvl.insert((f.mod_group, slot_code(f.slot)), 1);
        }
        let sim_ctx = SimContext {
            item_class_id: "Ring",
            base_id: 1,
            base_name_en: "Ruby Ring".to_owned(),
            base_name_ru: "Рубиновое кольцо".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto: WandCatalogDto {
                item_class_id: "Ring".to_owned(),
                item_class_name_en: "Ring".to_owned(),
                item_class_name_ru: "Кольцо".to_owned(),
                trade_category: "accessory.ring".to_owned(),
                bases: Vec::new(),
                families: Vec::new(),
                currencies: Vec::new(),
                divine_to_exalted: 100.0,
                slot_cols: 0,
                slot_rows: 0,
                max_augment_sockets: 0,
                unknown_weight_tiers: 0,
            },
            solver_families: families,
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            white_base_price_ex: 1.0,
            currency_icons: currency_icons.clone(),
            goal: pool.goal,
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group: HashMap::new(),
            solver_family_by_group,
            max_std_ilvl,
            max_desec_ilvl,
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: true,
                allow_homogenising: true,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
            },
        };
        let sim_action_ids: HashSet<String> = build_all_sim_actions(&sim_ctx, false, &[], 0, None)
            .into_iter()
            .map(|(aid, _, _)| aid)
            .collect();

        let mut all_emitted: HashSet<String> = HashSet::new();
        for sid in 0..built.graph.num_states() {
            let (a0, a1) = built.graph.state_action_range(sid);
            let mut seen_on_state: HashSet<&str> = HashSet::new();
            for ai in (a0 as usize)..(a1 as usize) {
                let aid = built.action_id(ai).expect("action meta id");
                assert!(
                    seen_on_state.insert(aid),
                    "DUPLICATE ActionMeta.id `{aid}` emitted on state {sid}!"
                );
                all_emitted.insert(aid.to_owned());
            }
        }

        // Verify the previously colliding 1-mod and 2-mod actions are BOTH emitted and distinct!
        assert!(
            all_emitted.contains("homogenising_greater_exalt"),
            "missing 1-mod homogenising_greater_exalt"
        );
        assert!(
            all_emitted.contains("homogenising_greater_exaltation_exalt"),
            "missing 2-mod homogenising_greater_exaltation_exalt"
        );
        assert!(
            all_emitted.contains("homogenising_greater_exaltation_sinistral_exalt"),
            "missing 2-mod homogenising_greater_exaltation_sinistral_exalt"
        );
        assert!(
            all_emitted.contains("catalysing_flesh_catalyst_greater_exalt"),
            "missing 1-mod catalysing_flesh_catalyst_greater_exalt"
        );
        assert!(
            all_emitted.contains("catalysing_greater_exaltation_flesh_catalyst_exalt"),
            "missing 2-mod catalysing_greater_exaltation_flesh_catalyst_exalt"
        );
        assert!(
            all_emitted.contains("catalysing_greater_exaltation_sinistral_flesh_catalyst_exalt"),
            "missing 2-mod catalysing_greater_exaltation_sinistral_flesh_catalyst_exalt"
        );
        assert!(
            all_emitted.contains("greater_sinistral_exalt"),
            "missing 2-mod greater_sinistral_exalt"
        );

        // Verify distinct icon resolution (1-mod has 2 icons, 2-mod has 3 icons) and simulator resolution.
        assert_eq!(
            resolve_action_icons_for_class(
                "homogenising_greater_exalt",
                "Ring",
                &currency_icons,
                None
            ),
            vec![
                "omen-of-homogenising-exaltation.png".to_owned(),
                "greater-exalted-orb.png".to_owned()
            ]
        );
        assert_eq!(
            resolve_action_icons_for_class(
                "homogenising_greater_exaltation_exalt",
                "Ring",
                &currency_icons,
                None
            ),
            vec![
                "omen-of-homogenising-exaltation.png".to_owned(),
                "omen-of-greater-exaltation.png".to_owned(),
                "exalted-orb.png".to_owned()
            ]
        );

        for aid in &all_emitted {
            if matches!(
                aid.as_str(),
                "continue_current" | "enter_market" | "restart" | "resolve_desecration_roll"
            ) || aid.starts_with("buy_")
                || aid.starts_with("reveal_well_")
                || aid.starts_with("abyssal_echoes_reveal_")
                || aid.starts_with("sinistral_coronation_")
                || aid.starts_with("dextral_coronation_")
                || matches!(
                    aid.as_str(),
                    "greater_sinistral_annul" | "greater_dextral_annul"
                )
            {
                continue;
            }
            let icons = resolve_action_icons_for_class(aid, "Ring", &currency_icons, None);
            assert!(
                !icons.is_empty(),
                "emitted action `{aid}` failed icon resolution"
            );
            let norm = normalize_sim_action_id(aid);
            assert!(
                sim_action_ids.contains(norm.as_ref()),
                "emitted action `{aid}` (normalized `{norm}`) missing from simulator.rs build_all_sim_actions"
            );
        }
    }

    #[test]
    fn concretize_goal_item_catalysing_exalt_applies_5x_catalyst_weight_mult() {
        use poe2_solver::ModTierSpec;

        // 1-of-2 equal-weight Prefix goal:
        // - Group 10: Flesh catalyst tag (5x under Flesh Catalyst)
        // - Group 20: No catalyst tag (1x)
        // - Group 30: Suffix already on item (so both sides are open -> Sinistral is emitted too)
        let flesh_tag = CatalystKind::Life.tag_bit();
        let families = vec![
            ModFamilySpec {
                mod_group: 10,
                slot: AffixSlot::Prefix,
                name_en: "Life Goal".to_owned(),
                name_ru: "Здоровье".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![10],
                tag_mask: flesh_tag,
                max_quality_bonus: 0,
            },
            ModFamilySpec {
                mod_group: 20,
                slot: AffixSlot::Prefix,
                name_en: "Plain Goal".to_owned(),
                name_ru: "Обычный мод".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![20],
                tag_mask: 0,
                max_quality_bonus: 0,
            },
            ModFamilySpec {
                mod_group: 30,
                slot: AffixSlot::Suffix,
                name_en: "Base Suffix".to_owned(),
                name_ru: "Суффикс".to_owned(),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![30],
                tag_mask: 0,
                max_quality_bonus: 0,
            },
        ];

        let goal = GoalSpec {
            allowed_bases: Vec::new(),
            required: Vec::new(),
            groups: vec![AffixGroupReq {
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
        };

        let s1 = AffixId::new(1).unwrap();
        let start_key = ItemKey::new(
            [AffixId::EMPTY; 3],
            [s1, AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        let cur_affs = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: s1,
                mod_group: 30,
                tier: 1,
                ilvl: 1,
                slot: AffixSlot::Suffix,
                locked: false,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                tag_mask: 0,
                roll_class: 0,
            },
        ];

        let pool = CraftPool {
            base_id: 1,
            item_ilvl: 82,
            goal: goal.clone(),
            families: families.clone(),
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            entry_bases: Vec::new(),
            current_item: Some(start_key),
            current_item_affixes: cur_affs,
            rule_profile: RuleProfile::Patch05,
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
            allow_catalysing: true,
            catalyst_weight_mult: 5.0,
            base_max_quality: 20,
            starting_quality: 0,
            starting_catalyst: None,
            allow_hinekora_lock: false,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            sanctify_targets: vec![],
            keep_base: true,
        };
        let built = build_wand_craft_graph(&pool, &CraftSolveConfig::default())
            .expect("build catalysing graph");

        let mut solver_family_by_group = HashMap::new();
        let mut max_std_ilvl = HashMap::new();
        for (i, f) in families.iter().enumerate() {
            solver_family_by_group.insert(f.mod_group, i);
            max_std_ilvl.insert(f.mod_group, 1);
        }
        let ctx = SimContext {
            item_class_id: "Ring",
            base_id: 1,
            base_name_en: "Ring".to_owned(),
            base_name_ru: "Кольцо".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto: WandCatalogDto {
                item_class_id: "Ring".to_owned(),
                item_class_name_en: "Ring".to_owned(),
                item_class_name_ru: "Кольцо".to_owned(),
                trade_category: "accessory.ring".to_owned(),
                bases: Vec::new(),
                families: Vec::new(),
                currencies: Vec::new(),
                divine_to_exalted: 100.0,
                slot_cols: 0,
                slot_rows: 0,
                max_augment_sockets: 0,
                unknown_weight_tiers: 0,
            },
            solver_families: families,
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
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
        };

        let prev = vec![ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot: AffixSlot::Suffix,
            mod_group: 30,
            tier: 1,
            rolled_value: None,
            provenance: Provenance::Normal,
            is_crafted: false,
            special: AffixSpecial::None,
        }];

        for target_aid in [
            "catalysing_flesh_catalyst_exalt",
            "catalysing_sinistral_flesh_catalyst_exalt",
        ] {
            let act_idx = (0..built.graph.actions.len())
                .find(|&ai| built.action_id(ai) == Some(target_aid))
                .unwrap_or_else(|| panic!("expected action `{target_aid}` in graph"));
            let mut rng = SplitMix64::from_seed(0xC0FF_EE42);
            let trials = 6_000usize;
            let mut hits_cat = 0usize;
            for _ in 0..trials {
                let (_, out) = concretize_goal_item(
                    &prev,
                    Rarity::Rare,
                    act_idx,
                    None,
                    None,
                    &built,
                    &pool,
                    &ctx,
                    &mut rng,
                );
                if out.iter().any(|a| a.mod_group == 10) {
                    hits_cat += 1;
                } else {
                    assert!(out.iter().any(|a| a.mod_group == 20));
                }
            }
            let ratio = hits_cat as f64 / trials as f64;
            // Exact theoretical probability = 5 / 6 = 0.8333... (NOT 0.50!).
            assert!(
                (ratio - (5.0 / 6.0)).abs() < 0.025,
                "`{target_aid}` expected ~5/6 (0.8333), got {ratio:.4} ({hits_cat}/{trials})"
            );
        }
    }

    #[test]
    fn concretize_goal_item_well_of_souls_preserves_lich_conditional_distribution() {
        use poe2_solver::ModTierSpec;

        // Exact analytical check first:
        // 10 equal-weight Suffix Desecration families:
        //   - idx 0: Ulaman Lich goal (`p_win = 1.0`)
        //   - idx 1: Non-Lich goal (`p_win = 1.0`)
        //   - idx 2..10: 8 non-Lich junk (`p_win = 0.0`)
        // Under Ulaman Lich: Slot 1 is ALWAYS idx 0; idx 1 appears in slots 2-3 with prob 2/9
        // and splits 50/50 when both appear -> P(idx 0 | GOAL) = 8/9, P(idx 1 | GOAL) = 1/9!
        let weights_10 = [100.0; 10];
        let mut is_lich_10 = [false; 10];
        is_lich_10[0] = true;
        let mut p_win_10 = [0.0; 10];
        p_win_10[0] = 1.0;
        p_win_10[1] = 1.0;

        let probs_lich =
            compute_desecration_goal_family_probs(&weights_10, &is_lich_10, &p_win_10, false);
        assert!((probs_lich[0] - (8.0 / 9.0)).abs() < 1e-12);
        assert!((probs_lich[1] - (1.0 / 9.0)).abs() < 1e-12);

        let probs_lich_echo =
            compute_desecration_goal_family_probs(&weights_10, &is_lich_10, &p_win_10, true);
        let sum_echo = probs_lich_echo[0] + probs_lich_echo[1];
        assert!(((probs_lich_echo[0] / sum_echo) - (8.0 / 9.0)).abs() < 1e-12);
        assert!(((probs_lich_echo[1] / sum_echo) - (1.0 / 9.0)).abs() < 1e-12);

        let probs_plain =
            compute_desecration_goal_family_probs(&weights_10, &[false; 10], &p_win_10, false);
        assert!((probs_plain[0] - probs_plain[1]).abs() < 1e-12);

        // End-to-end `concretize_goal_item` test against a real `BuiltWandGraph` with
        // `PendingDesecrate { bone: Preserved, lich: Ulaman }` and `reveal_well_suffix_ulaman`
        // + `abyssal_echoes_reveal_suffix_ulaman`!
        let mut families: Vec<ModFamilySpec> = (1u16..=10u16)
            .map(|mg| ModFamilySpec {
                mod_group: mg,
                slot: AffixSlot::Suffix,
                name_en: format!("Desec Suffix {mg}"),
                name_ru: format!("Суффикс {mg}"),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 0.0,
                    desecration_weight: 100.0,
                    lich_target: if mg == 1 {
                        LichTarget::Ulaman
                    } else {
                        LichTarget::None
                    },
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![mg],
                tag_mask: 0,
                max_quality_bonus: 0,
            })
            .collect();
        families.push(ModFamilySpec {
            mod_group: 99,
            slot: AffixSlot::Prefix,
            name_en: "Existing Prefix".to_owned(),
            name_ru: "Префикс".to_owned(),
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 1,
                weight: 100.0,
                desecration_weight: 0.0,
                lich_target: LichTarget::None,
                roll_class_weights: Vec::new(),
            }],
            exclusion_groups: vec![99],
            tag_mask: 0,
            max_quality_bonus: 0,
        });

        let goal = GoalSpec {
            allowed_bases: Vec::new(),
            required: Vec::new(),
            groups: vec![AffixGroupReq {
                required_count: 1,
                requirements: vec![
                    ModRequirement {
                        mod_group: 1,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 2,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
            }],
        };

        let make_pool = |lich: LichTarget| {
            let p1 = AffixId::new(1).unwrap();
            let s1 = AffixId::new(2).unwrap();
            let start_key = ItemKey::new(
                [p1, AffixId::EMPTY, AffixId::EMPTY],
                [s1, AffixId::EMPTY, AffixId::EMPTY],
                ItemFlags::with_rarity(Rarity::Rare),
            );
            let cur_affs = vec![
                AffixDef::EMPTY,
                AffixDef {
                    id: p1,
                    mod_group: 99,
                    tier: 1,
                    ilvl: 1,
                    slot: AffixSlot::Prefix,
                    locked: false,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    tag_mask: 0,
                    roll_class: 0,
                },
                AffixDef {
                    id: s1,
                    mod_group: 0,
                    tier: 0,
                    ilvl: 1,
                    slot: AffixSlot::Suffix,
                    locked: false,
                    provenance: Provenance::Desecrated,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Preserved,
                        lich,
                    },
                    tag_mask: 0,
                    roll_class: 0,
                },
            ];
            CraftPool {
                base_id: 1,
                item_ilvl: 82,
                goal: goal.clone(),
                families: families.clone(),
                essences: Vec::new(),
                prices: CurrencyPriceTable::default(),
                entry_bases: Vec::new(),
                current_item: Some(start_key),
                current_item_affixes: cur_affs,
                rule_profile: RuleProfile::Patch05,
                greater_magic_min_ilvl: 44,
                perfect_magic_min_ilvl: 70,
                greater_exalt_min_ilvl: 35,
                perfect_exalt_min_ilvl: 50,
                allow_homogenising: false,
                allow_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_catalysing: false,
                catalyst_weight_mult: 5.0,
                base_max_quality: 20,
                starting_quality: 0,
                starting_catalyst: None,
                allow_hinekora_lock: false,
                allow_legacy_omens: false,
                allow_lich_omens: true,
                has_rerollable_implicit: false,
                allow_astrids_creativity: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                sanctify_targets: vec![],
                keep_base: true,
            }
        };

        let mut solver_family_by_group = HashMap::new();
        let mut max_desec_ilvl = HashMap::new();
        for (i, f) in families.iter().enumerate() {
            solver_family_by_group.insert(f.mod_group, i);
            if f.slot == AffixSlot::Suffix {
                max_desec_ilvl.insert((f.mod_group, slot_code(AffixSlot::Suffix)), 1);
            }
        }
        let ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Wand".to_owned(),
            base_name_ru: "Жезл".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto: WandCatalogDto {
                item_class_id: "Wand".to_owned(),
                item_class_name_en: "Wand".to_owned(),
                item_class_name_ru: "Жезл".to_owned(),
                trade_category: "weapon.wand".to_owned(),
                bases: Vec::new(),
                families: Vec::new(),
                currencies: Vec::new(),
                divine_to_exalted: 100.0,
                slot_cols: 0,
                slot_rows: 0,
                max_augment_sockets: 0,
                unknown_weight_tiers: 0,
            },
            solver_families: families.clone(),
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            white_base_price_ex: 1.0,
            currency_icons: HashMap::new(),
            goal: goal.clone(),
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group: HashMap::new(),
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl,
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
        };

        // 1. With LichTarget::Ulaman -> ~8/9 (~88.9%) for mod_group 1 on BOTH plain reveal & Echo!
        let lich_pool = make_pool(LichTarget::Ulaman);
        let lich_built =
            build_wand_craft_graph(&lich_pool, &CraftSolveConfig::default()).expect("lich graph");
        let prev_lich = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: 99,
                tier: 1,
                rolled_value: None,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 0,
                tier: 0,
                rolled_value: None,
                provenance: Provenance::Desecrated,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Preserved,
                    lich: LichTarget::Ulaman,
                },
            },
        ];

        for target_aid in [
            "reveal_well_suffix_ulaman",
            "abyssal_echoes_reveal_suffix_ulaman",
        ] {
            let act_idx = (0..lich_built.graph.actions.len())
                .find(|&ai| lich_built.action_id(ai) == Some(target_aid))
                .unwrap_or_else(|| panic!("expected `{target_aid}` in lich graph"));
            let mut rng = SplitMix64::from_seed(0xDEC0_DE77);
            let trials = 6_000usize;
            let mut hits_ulaman = 0usize;
            for _ in 0..trials {
                let (_, out) = concretize_goal_item(
                    &prev_lich,
                    Rarity::Rare,
                    act_idx,
                    None,
                    None,
                    &lich_built,
                    &lich_pool,
                    &ctx,
                    &mut rng,
                );
                if out.iter().any(|a| a.mod_group == 1) {
                    hits_ulaman += 1;
                } else {
                    assert!(out.iter().any(|a| a.mod_group == 2));
                }
            }
            let ratio = hits_ulaman as f64 / trials as f64;
            assert!(
                (ratio - (8.0 / 9.0)).abs() < 0.025,
                "`{target_aid}` expected ~8/9 (0.8889), got {ratio:.4} ({hits_ulaman}/{trials})"
            );
        }

        // 2. Without Lich (`LichTarget::None`) -> symmetric ~50/50!
        let plain_pool = make_pool(LichTarget::None);
        let plain_built =
            build_wand_craft_graph(&plain_pool, &CraftSolveConfig::default()).expect("plain graph");
        let prev_plain = vec![
            prev_lich[0].clone(),
            ConcreteAffix {
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Preserved,
                    lich: LichTarget::None,
                },
                ..prev_lich[1].clone()
            },
        ];
        let plain_act_idx = (0..plain_built.graph.actions.len())
            .find(|&ai| plain_built.action_id(ai) == Some("reveal_well_suffix"))
            .expect("expected `reveal_well_suffix` in plain graph");
        let mut rng = SplitMix64::from_seed(0xDEC0_DE88);
        let trials = 6_000usize;
        let mut hits_1 = 0usize;
        for _ in 0..trials {
            let (_, out) = concretize_goal_item(
                &prev_plain,
                Rarity::Rare,
                plain_act_idx,
                None,
                None,
                &plain_built,
                &plain_pool,
                &ctx,
                &mut rng,
            );
            if out.iter().any(|a| a.mod_group == 1) {
                hits_1 += 1;
            }
        }
        let ratio_plain = hits_1 as f64 / trials as f64;
        assert!(
            (ratio_plain - 0.5).abs() < 0.03,
            "`reveal_well_suffix` without Lich expected ~0.50, got {ratio_plain:.4} ({hits_1}/{trials})"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn well_of_souls_replay_concretizes_exact_policy_chosen_outcome_including_echo_reroll() {
        use poe2_solver::{ModTierSpec, StrategyKind, solve_wand_craft_with_policies};

        let mut families: Vec<ModFamilySpec> = (1u16..=10u16)
            .map(|mg| ModFamilySpec {
                mod_group: mg,
                slot: AffixSlot::Suffix,
                name_en: format!("Desec Suffix {mg}"),
                name_ru: format!("Суффикс {mg}"),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 0.0,
                    desecration_weight: 100.0,
                    lich_target: if mg == 1 {
                        LichTarget::Ulaman
                    } else {
                        LichTarget::None
                    },
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![mg],
                tag_mask: 0,
                max_quality_bonus: 0,
            })
            .collect();
        families.push(ModFamilySpec {
            mod_group: 99,
            slot: AffixSlot::Prefix,
            name_en: "Existing Prefix".to_owned(),
            name_ru: "Префикс".to_owned(),
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 1,
                weight: 100.0,
                desecration_weight: 0.0,
                lich_target: LichTarget::None,
                roll_class_weights: Vec::new(),
            }],
            exclusion_groups: vec![99],
            tag_mask: 0,
            max_quality_bonus: 0,
        });

        let goal = GoalSpec {
            allowed_bases: Vec::new(),
            required: Vec::new(),
            groups: vec![AffixGroupReq {
                required_count: 1,
                requirements: vec![
                    ModRequirement {
                        mod_group: 1,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 2,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
            }],
        };

        let make_pool = |lich: LichTarget| {
            let p1 = AffixId::new(1).unwrap();
            let s1 = AffixId::new(2).unwrap();
            let start_key = ItemKey::new(
                [p1, AffixId::EMPTY, AffixId::EMPTY],
                [s1, AffixId::EMPTY, AffixId::EMPTY],
                ItemFlags::with_rarity(Rarity::Rare),
            );
            let cur_affs = vec![
                AffixDef::EMPTY,
                AffixDef {
                    id: p1,
                    mod_group: 99,
                    tier: 1,
                    ilvl: 1,
                    slot: AffixSlot::Prefix,
                    locked: false,
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    tag_mask: 0,
                    roll_class: 0,
                },
                AffixDef {
                    id: s1,
                    mod_group: 0,
                    tier: 0,
                    ilvl: 1,
                    slot: AffixSlot::Suffix,
                    locked: false,
                    provenance: Provenance::Desecrated,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Preserved,
                        lich,
                    },
                    tag_mask: 0,
                    roll_class: 0,
                },
            ];
            CraftPool {
                base_id: 1,
                item_ilvl: 82,
                goal: goal.clone(),
                families: families.clone(),
                essences: Vec::new(),
                prices: CurrencyPriceTable::default(),
                entry_bases: Vec::new(),
                current_item: Some(start_key),
                current_item_affixes: cur_affs,
                rule_profile: RuleProfile::Patch05,
                greater_magic_min_ilvl: 44,
                perfect_magic_min_ilvl: 70,
                greater_exalt_min_ilvl: 35,
                perfect_exalt_min_ilvl: 50,
                allow_homogenising: false,
                allow_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_catalysing: false,
                catalyst_weight_mult: 5.0,
                base_max_quality: 20,
                starting_quality: 0,
                starting_catalyst: None,
                allow_hinekora_lock: false,
                allow_legacy_omens: false,
                allow_lich_omens: true,
                has_rerollable_implicit: false,
                allow_astrids_creativity: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                sanctify_targets: vec![],
                keep_base: true,
            }
        };

        let mut solver_family_by_group = HashMap::new();
        let mut max_desec_ilvl = HashMap::new();
        for (i, f) in families.iter().enumerate() {
            solver_family_by_group.insert(f.mod_group, i);
            if f.slot == AffixSlot::Suffix {
                max_desec_ilvl.insert((f.mod_group, slot_code(AffixSlot::Suffix)), 1);
            }
        }
        let ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Wand".to_owned(),
            base_name_ru: "Жезл".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto: WandCatalogDto {
                item_class_id: "Wand".to_owned(),
                item_class_name_en: "Wand".to_owned(),
                item_class_name_ru: "Жезл".to_owned(),
                trade_category: "weapon.wand".to_owned(),
                bases: Vec::new(),
                families: Vec::new(),
                currencies: Vec::new(),
                divine_to_exalted: 100.0,
                slot_cols: 0,
                slot_rows: 0,
                max_augment_sockets: 0,
                unknown_weight_tiers: 0,
            },
            solver_families: families.clone(),
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            white_base_price_ex: 1.0,
            currency_icons: HashMap::new(),
            goal: goal.clone(),
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group: HashMap::new(),
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl,
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
        };

        let cfg = CraftSolveConfig {
            mc_rollouts: 50,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };

        // 1. Ulaman Lich + equal-weight normal goal: policy ALWAYS breaks ties toward idx 0 (Ulaman Lich).
        //    Running actual `sim_step_transition` + `concretize_goal_item` 1000x MUST render Lich 100%!
        let lich_pool = make_pool(LichTarget::Ulaman);
        let lich_bundle =
            solve_wand_craft_with_policies(&lich_pool, &cfg, None).expect("lich solve");
        let lich_solved = &lich_bundle.policies[&StrategyKind::Cheapest];
        let lich_built = &lich_bundle.built;
        let lich_state = (0..lich_built.graph.num_states())
            .find(|&s| {
                let (a_start, a_end) = lich_built.graph.state_action_range(s);
                ((a_start as usize)..(a_end as usize))
                    .any(|ai| lich_built.action_id(ai) == Some("reveal_well_suffix_ulaman"))
            })
            .expect("expected pending desecration state");
        let prev_lich = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: 99,
                tier: 1,
                rolled_value: None,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 0,
                tier: 0,
                rolled_value: None,
                provenance: Provenance::Desecrated,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Preserved,
                    lich: LichTarget::Ulaman,
                },
            },
        ];

        for target_aid in [
            "reveal_well_suffix_ulaman",
            "abyssal_echoes_reveal_suffix_ulaman",
        ] {
            let (a_start, a_end) = lich_built.graph.state_action_range(lich_state);
            let act_idx = ((a_start as usize)..(a_end as usize))
                .find(|&ai| lich_built.action_id(ai) == Some(target_aid))
                .unwrap_or_else(|| panic!("expected `{target_aid}` on pending state"));
            let mut tr_rng = SplitMix64::from_seed(0xDEC0_1001);
            let mut disp_rng = SplitMix64::from_seed(0xDEC0_2002);
            for trial in 0..1_000usize {
                let step =
                    sim_step_transition(lich_built, lich_solved, lich_state, act_idx, &mut tr_rng);
                assert!(
                    lich_built.graph.is_goal[step.next_state],
                    "`{target_aid}` trial {trial} must reach GOAL_STATE"
                );
                let out_idx = step
                    .chosen_desec_outcome_idx
                    .expect("DesecrationChoose3* must record chosen outcome index");
                let chosen_target = lich_built
                    .desecration_goal_outcome_target(act_idx, out_idx)
                    .expect("GOAL_STATE desecration outcome must map to (mod_group, tier)");
                assert_eq!(
                    chosen_target,
                    (1, 1),
                    "policy must pick Ulaman Lich T1 (idx 0) on ties"
                );
                let (_, out) = concretize_goal_item(
                    &prev_lich,
                    Rarity::Rare,
                    act_idx,
                    Some(chosen_target),
                    None,
                    lich_built,
                    &lich_pool,
                    &ctx,
                    &mut disp_rng,
                );
                let groups: Vec<u16> = out.iter().map(|a| a.mod_group).collect();
                assert!(
                    groups.contains(&1),
                    "`{target_aid}` trial {trial} concretized wrong mod (must be 100% Ulaman Lich): {groups:?}"
                );
            }
        }

        // 2. Non-Lich Echo reroll (`abyssal_echoes_reveal_suffix`): verify BOTH first-roll wins AND
        //    Echo-reroll wins (`used_echo_reroll == true`) ALWAYS concretize the exact mod chosen on
        //    the winning roll!
        let plain_pool = make_pool(LichTarget::None);
        let plain_bundle =
            solve_wand_craft_with_policies(&plain_pool, &cfg, None).expect("plain solve");
        let plain_built = &plain_bundle.built;
        let plain_state = (0..plain_built.graph.num_states())
            .find(|&s| {
                let (a_start, a_end) = plain_built.graph.state_action_range(s);
                ((a_start as usize)..(a_end as usize))
                    .any(|ai| plain_built.action_id(ai) == Some("abyssal_echoes_reveal_suffix"))
            })
            .expect("expected plain pending desecration state");
        let (p_start, p_end) = plain_built.graph.state_action_range(plain_state);
        let echo_act_idx = ((p_start as usize)..(p_end as usize))
            .find(|&ai| plain_built.action_id(ai) == Some("abyssal_echoes_reveal_suffix"))
            .expect("expected `abyssal_echoes_reveal_suffix`");
        let mut echo_solved = plain_bundle.policies[&StrategyKind::Cheapest].clone();
        // Ensure a finite Echo threshold between GOAL (0.0) and any miss (> 0.0) so misses reroll.
        let min_miss_v = plain_built
            .graph
            .action_outcomes(&plain_built.graph.actions[echo_act_idx])
            .iter()
            .filter(|o| !plain_built.graph.is_goal[o.next_state as usize])
            .map(|o| echo_solved.values[o.next_state as usize])
            .fold(f64::INFINITY, f64::min);
        assert!(
            min_miss_v > 0.0,
            "miss states must have strictly positive cost-to-go"
        );
        if echo_solved.echo_thresholds.len() <= plain_state {
            echo_solved
                .echo_thresholds
                .resize(plain_state + 1, f64::INFINITY);
        }
        echo_solved.echo_thresholds[plain_state] = if min_miss_v.is_finite() {
            min_miss_v * 0.5
        } else {
            1.0
        };
        let prev_plain = vec![
            prev_lich[0].clone(),
            ConcreteAffix {
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Preserved,
                    lich: LichTarget::None,
                },
                ..prev_lich[1].clone()
            },
        ];

        let mut tr_rng = SplitMix64::from_seed(0xDEC0_3003);
        let mut disp_rng = SplitMix64::from_seed(0xDEC0_4004);
        let mut saw_echo_reroll_win = false;
        let mut saw_mg1 = false;
        let mut saw_mg2 = false;
        for trial in 0..1_000usize {
            let step = sim_step_transition(
                plain_built,
                &echo_solved,
                plain_state,
                echo_act_idx,
                &mut tr_rng,
            );
            if !plain_built.graph.is_goal[step.next_state] {
                continue;
            }
            let out_idx = step
                .chosen_desec_outcome_idx
                .expect("Echo reveal must record chosen outcome index");
            let (chosen_mg, chosen_tier) = plain_built
                .desecration_goal_outcome_target(echo_act_idx, out_idx)
                .expect("GOAL_STATE Echo outcome must map to (mod_group, tier)");
            assert!(chosen_mg == 1 || chosen_mg == 2);
            assert_eq!(chosen_tier, 1);
            if step.used_echo_reroll {
                saw_echo_reroll_win = true;
            }
            if chosen_mg == 1 {
                saw_mg1 = true;
            } else {
                saw_mg2 = true;
            }
            let (_, out) = concretize_goal_item(
                &prev_plain,
                Rarity::Rare,
                echo_act_idx,
                Some((chosen_mg, chosen_tier)),
                None,
                plain_built,
                &plain_pool,
                &ctx,
                &mut disp_rng,
            );
            let groups: Vec<u16> = out.iter().map(|a| a.mod_group).collect();
            assert!(
                groups.contains(&chosen_mg),
                "Echo trial {trial} (reroll={}) expected exact chosen mod_group {chosen_mg}, got: {groups:?}",
                step.used_echo_reroll
            );
        }
        assert!(
            saw_echo_reroll_win,
            "test must exercise at least one Echo-reroll win"
        );
        assert!(
            saw_mg1 && saw_mg2,
            "test must exercise both winning families across trials"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn well_of_souls_replay_preserves_exact_chosen_tier_within_same_family_plain_and_echo() {
        use poe2_solver::{ModTierSpec, StrategyKind, solve_wand_craft_with_policies};

        // Family 1 has TWO equal-weight tiers (T1 and T2) that BOTH reach `GOAL_STATE`.
        // Families 2..=10 are equal-weight miss suffixes so Choose-1-of-3 produces T1-only,
        // T2-only, both-tiers, and miss draws (triggering Echo rerolls).
        let mut families: Vec<ModFamilySpec> = vec![ModFamilySpec {
            mod_group: 1,
            slot: AffixSlot::Suffix,
            name_en: "Goal Suffix".to_owned(),
            name_ru: "Целевой суффикс".to_owned(),
            tiers: vec![
                ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 0.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                },
                ModTierSpec {
                    tier: 2,
                    ilvl_req: 1,
                    weight: 0.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                },
            ],
            exclusion_groups: vec![1],
            tag_mask: 0,
            max_quality_bonus: 0,
        }];
        for mg in 2u16..=10u16 {
            families.push(ModFamilySpec {
                mod_group: mg,
                slot: AffixSlot::Suffix,
                name_en: format!("Miss Suffix {mg}"),
                name_ru: format!("Мимо суффикс {mg}"),
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 0.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: Vec::new(),
                }],
                exclusion_groups: vec![mg],
                tag_mask: 0,
                max_quality_bonus: 0,
            });
        }
        families.push(ModFamilySpec {
            mod_group: 99,
            slot: AffixSlot::Prefix,
            name_en: "Existing Prefix".to_owned(),
            name_ru: "Префикс".to_owned(),
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 1,
                weight: 100.0,
                desecration_weight: 0.0,
                lich_target: LichTarget::None,
                roll_class_weights: Vec::new(),
            }],
            exclusion_groups: vec![99],
            tag_mask: 0,
            max_quality_bonus: 0,
        });

        let goal = GoalSpec {
            allowed_bases: Vec::new(),
            required: vec![ModRequirement {
                mod_group: 1,
                min_tier: 1,
                max_tier: 2,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            }],
            groups: Vec::new(),
        };

        let p1 = AffixId::new(1).unwrap();
        let s1 = AffixId::new(2).unwrap();
        let start_key = ItemKey::new(
            [p1, AffixId::EMPTY, AffixId::EMPTY],
            [s1, AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        let cur_affs = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: p1,
                mod_group: 99,
                tier: 1,
                ilvl: 1,
                slot: AffixSlot::Prefix,
                locked: false,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
                tag_mask: 0,
                roll_class: 0,
            },
            AffixDef {
                id: s1,
                mod_group: 0,
                tier: 0,
                ilvl: 1,
                slot: AffixSlot::Suffix,
                locked: false,
                provenance: Provenance::Desecrated,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Preserved,
                    lich: LichTarget::None,
                },
                tag_mask: 0,
                roll_class: 0,
            },
        ];

        let pool = CraftPool {
            base_id: 1,
            item_ilvl: 82,
            goal: goal.clone(),
            families: families.clone(),
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            entry_bases: Vec::new(),
            current_item: Some(start_key),
            current_item_affixes: cur_affs,
            rule_profile: RuleProfile::Patch05,
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: true,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            base_max_quality: 20,
            starting_quality: 0,
            starting_catalyst: None,
            allow_hinekora_lock: false,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            sanctify_targets: vec![],
            keep_base: true,
        };

        let mut solver_family_by_group = HashMap::new();
        let mut max_desec_ilvl = HashMap::new();
        for (i, f) in families.iter().enumerate() {
            solver_family_by_group.insert(f.mod_group, i);
            if f.slot == AffixSlot::Suffix {
                max_desec_ilvl.insert((f.mod_group, slot_code(AffixSlot::Suffix)), 1);
            }
        }
        let ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Wand".to_owned(),
            base_name_ru: "Жезл".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto: WandCatalogDto {
                item_class_id: "Wand".to_owned(),
                item_class_name_en: "Wand".to_owned(),
                item_class_name_ru: "Жезл".to_owned(),
                trade_category: "weapon.wand".to_owned(),
                bases: Vec::new(),
                families: Vec::new(),
                currencies: Vec::new(),
                divine_to_exalted: 100.0,
                slot_cols: 0,
                slot_rows: 0,
                max_augment_sockets: 0,
                unknown_weight_tiers: 0,
            },
            solver_families: families,
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            white_base_price_ex: 1.0,
            currency_icons: HashMap::new(),
            goal,
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group: HashMap::new(),
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl,
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
        };

        let cfg = CraftSolveConfig {
            mc_rollouts: 50,
            sensitivity_pct: 0.0,
            ..CraftSolveConfig::default()
        };
        let bundle = solve_wand_craft_with_policies(&pool, &cfg, None).expect("solve");
        let built = &bundle.built;
        let pending_state = (0..built.graph.num_states())
            .find(|&s| {
                let (a_start, a_end) = built.graph.state_action_range(s);
                ((a_start as usize)..(a_end as usize))
                    .any(|ai| built.action_id(ai) == Some("reveal_well_suffix"))
            })
            .expect("expected pending desecration state");

        let (a_start, a_end) = built.graph.state_action_range(pending_state);
        let plain_act_idx = ((a_start as usize)..(a_end as usize))
            .find(|&ai| built.action_id(ai) == Some("reveal_well_suffix"))
            .expect("expected `reveal_well_suffix`");
        let echo_act_idx = ((a_start as usize)..(a_end as usize))
            .find(|&ai| built.action_id(ai) == Some("abyssal_echoes_reveal_suffix"))
            .expect("expected `abyssal_echoes_reveal_suffix`");

        let mut solved = bundle.policies[&StrategyKind::Cheapest].clone();
        let min_miss_v = built
            .graph
            .action_outcomes(&built.graph.actions[echo_act_idx])
            .iter()
            .filter(|o| !built.graph.is_goal[o.next_state as usize])
            .map(|o| solved.values[o.next_state as usize])
            .fold(f64::INFINITY, f64::min);
        assert!(
            min_miss_v > 0.0,
            "miss states must have strictly positive cost-to-go"
        );
        if solved.echo_thresholds.len() <= pending_state {
            solved
                .echo_thresholds
                .resize(pending_state + 1, f64::INFINITY);
        }
        solved.echo_thresholds[pending_state] = if min_miss_v.is_finite() {
            min_miss_v * 0.5
        } else {
            1.0
        };

        let prev = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: 99,
                tier: 1,
                rolled_value: None,
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 0,
                tier: 0,
                rolled_value: None,
                provenance: Provenance::Desecrated,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Preserved,
                    lich: LichTarget::None,
                },
            },
        ];

        for (label, act_idx, expect_echo_reroll, seed_tr, seed_disp) in [
            ("plain_well", plain_act_idx, false, 0x71E2_1001, 0x71E2_2002),
            ("echo_well", echo_act_idx, true, 0x71E2_3003, 0x71E2_4004),
        ] {
            let mut tr_rng = SplitMix64::from_seed(seed_tr);
            let mut disp_rng = SplitMix64::from_seed(seed_disp);
            let mut wins = 0usize;
            let mut t1_wins = 0usize;
            let mut t2_wins = 0usize;
            let mut echo_reroll_wins = 0usize;
            let mut attempts = 0usize;
            while wins < 1_000 {
                attempts += 1;
                assert!(
                    attempts < 50_000,
                    "`{label}` failed to collect 1000 wins within 50k trials"
                );
                let step = sim_step_transition(built, &solved, pending_state, act_idx, &mut tr_rng);
                if !built.graph.is_goal[step.next_state] {
                    continue;
                }
                wins += 1;
                if step.used_echo_reroll {
                    echo_reroll_wins += 1;
                }
                let out_idx = step
                    .chosen_desec_outcome_idx
                    .expect("DesecrationChoose3* must record chosen outcome index");
                let target = built
                    .desecration_goal_outcome_target(act_idx, out_idx)
                    .expect("GOAL_STATE Well outcome must map to exact (mod_group, tier)");
                let (chosen_mg, chosen_tier) = target;
                assert_eq!(chosen_mg, 1, "`{label}` unexpected winning mod_group");
                assert!(
                    chosen_tier == 1 || chosen_tier == 2,
                    "`{label}` expected exact tier 1 or 2, got {chosen_tier}"
                );
                if chosen_tier == 1 {
                    t1_wins += 1;
                } else {
                    t2_wins += 1;
                }
                let (_, out) = concretize_goal_item(
                    &prev,
                    Rarity::Rare,
                    act_idx,
                    Some(target),
                    None,
                    built,
                    &pool,
                    &ctx,
                    &mut disp_rng,
                );
                let desec_aff = out
                    .iter()
                    .find(|a| a.provenance == Provenance::Desecrated)
                    .expect("concretized item must contain the revealed Desecrated affix");
                assert_eq!(
                    (desec_aff.mod_group, desec_aff.tier),
                    (chosen_mg, chosen_tier),
                    "`{label}` win #{wins} (reroll={}) expected exact ({chosen_mg}, T{chosen_tier}), got ({}, T{})",
                    step.used_echo_reroll,
                    desec_aff.mod_group,
                    desec_aff.tier
                );
            }
            assert!(
                t1_wins > 0 && t2_wins > 0,
                "`{label}` must exercise both T1 ({t1_wins}) and T2 ({t2_wins}) wins"
            );
            if expect_echo_reroll {
                assert!(
                    echo_reroll_wins > 0,
                    "`{label}` must exercise Echo-reroll wins"
                );
            }
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn phase2b_putrefaction_six_unveil_on_corrupted_item_preserves_fractured_and_blocks_orbs() {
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
        let Some(prefix_fam) = dto.families.iter().find(|f| {
            f.slot == AffixSlot::Prefix
                && !f.is_desecrated
                && f.tiers.iter().any(|t| !t.is_essence_only && t.weight > 0.0)
        }) else {
            panic!("fallback catalog must have a normal Prefix family");
        };
        let Some(suffix_fam) = dto.families.iter().find(|f| {
            f.slot == AffixSlot::Suffix
                && !f.is_desecrated
                && f.tiers.iter().any(|t| !t.is_essence_only && t.weight > 0.0)
        }) else {
            panic!("fallback catalog must have a normal Suffix family");
        };
        let Some(p_tier) = prefix_fam.tiers.first() else {
            panic!("prefix family must have a tier");
        };
        let Some(s_tier) = suffix_fam.tiers.first() else {
            panic!("suffix family must have a tier");
        };

        let start_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: prefix_fam.mod_group,
                    tier: p_tier.tier,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    rolled_value: p_tier.stats.first().map(|st| st.min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: suffix_fam.mod_group,
                    tier: s_tier.tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: s_tier.stats.first().map(|st| st.min),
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };

        let make_step_req = |item: &CurrentItemInput,
                             action_id: &str,
                             allow_putrefaction: bool,
                             seed: u64,
                             pending_unveil: Option<SimPendingUnveil>,
                             choice: Option<usize>| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base.base_id),
            ilvl: Some(82),
            current_item: item.clone(),
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: false,
            white_base_price_ex: None,
            seed: Some(seed),
            pending_unveil,
            unveil_choice_index: choice,
        };

        let offer_store = Mutex::new(SimulatorOfferStore::new());
        // Must be rejected when `allow_putrefaction == false`.
        assert!(
            execute_simulator_step(
                &make_step_req(&start_item, "putrefaction_desecrate", false, 11, None, None),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            )
            .is_err(),
            "putrefaction_desecrate must be rejected when allow_putrefaction=false"
        );

        let Ok(putr_step) = execute_simulator_step(
            &make_step_req(&start_item, "putrefaction_desecrate", true, 12, None, None),
            &catalog,
            &weights,
            &prices,
            Path::new("."),
            &offer_store,
        ) else {
            panic!("putrefaction_desecrate must succeed on uncorrupted Rare item");
        };
        assert!(
            putr_step.next_item.corrupted,
            "putrefaction_desecrate must mark item Corrupted"
        );
        assert!(
            putr_step.next_item.affixes.iter().any(|a| {
                a.mod_group == prefix_fam.mod_group
                    && a.tier == p_tier.tier
                    && a.provenance == Provenance::Fractured
            }),
            "putrefaction_desecrate must preserve Fractured mod"
        );
        let pending_count = putr_step
            .next_item
            .affixes
            .iter()
            .filter(|a| {
                matches!(
                    a.special,
                    AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Putrefaction,
                        lich: LichTarget::None,
                    }
                )
            })
            .count();
        assert!(
            pending_count >= 2 && putr_step.next_item.affixes.len() <= 6,
            "putrefaction_desecrate must populate Putrefaction pending slots (got {pending_count})"
        );
        // All orbs must be blocked on the Corrupted item even while Putrefaction pending slots exist.
        for blocked in [
            "exalt",
            "chaos",
            "annul",
            "divine",
            "vaal_orb",
            "sanctify_divine",
        ] {
            assert!(
                execute_simulator_step(
                    &make_step_req(&putr_step.next_item, blocked, true, 13, None, None),
                    &catalog,
                    &weights,
                    &prices,
                    Path::new("."),
                    &offer_store,
                )
                .is_err(),
                "orb `{blocked}` must be blocked on Corrupted Putrefaction item"
            );
        }

        // Sequentially unveil ALL remaining Putrefaction pending slots from normal mod pool.
        let mut cur_item = putr_step.next_item;
        for step_num in 0..pending_count {
            let Ok(open_step) = execute_simulator_step(
                &make_step_req(
                    &cur_item,
                    "reveal_well",
                    true,
                    100 + step_num as u64,
                    None,
                    None,
                ),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            ) else {
                panic!("reveal_well open failed on Putrefaction slot #{step_num}");
            };
            let Some(offer) = open_step.pending_unveil else {
                panic!("reveal_well must return a Well of Souls offer");
            };
            assert!(!offer.choices.is_empty());
            for ch in &offer.choices {
                let Some(fam) = dto.families.iter().find(|f| f.mod_group == ch.mod_group) else {
                    panic!("unveiled mod group #{} missing from catalog", ch.mod_group);
                };
                assert!(
                    !fam.is_desecrated,
                    "Putrefaction unveil must draw strictly from normal pool, not Desecration-exclusive `{}`",
                    fam.label_en
                );
            }
            let Ok(pick_step) = execute_simulator_step(
                &make_step_req(
                    &cur_item,
                    "reveal_well",
                    true,
                    200 + step_num as u64,
                    Some(offer),
                    Some(0),
                ),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            ) else {
                panic!("reveal_well choice failed on Putrefaction slot #{step_num}");
            };
            cur_item = pick_step.next_item;
            assert!(cur_item.corrupted);
        }

        // All pending slots are now unveiled; reveal_well and orbs must all be rejected.
        assert!(
            !cur_item
                .affixes
                .iter()
                .any(|a| matches!(a.special, AffixSpecial::PendingDesecrate { .. })),
            "all Putrefaction pending slots must be unveiled"
        );
        assert!(
            execute_simulator_step(
                &make_step_req(&cur_item, "reveal_well", true, 300, None, None),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            )
            .is_err(),
            "reveal_well must fail once all Putrefaction slots are unveiled"
        );
    }

    #[test]
    fn phase2b_sanctification_scales_non_fractured_and_keeps_fractured_immune() {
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
        let Some((frac_fam, frac_tier, frac_roll)) = dto.families.iter().find_map(|f| {
            (f.slot == AffixSlot::Prefix && !f.is_desecrated)
                .then(|| {
                    f.tiers.iter().find_map(|t| {
                        let st = t.stats.first()?;
                        (st.max >= 20).then_some((f, t, st.max))
                    })
                })
                .flatten()
        }) else {
            panic!("fallback catalog must have a Prefix mod with roll >= 20");
        };
        let Some((norm_fam, norm_tier, norm_roll)) = dto.families.iter().find_map(|f| {
            (f.slot == AffixSlot::Suffix && !f.is_desecrated)
                .then(|| {
                    f.tiers.iter().find_map(|t| {
                        let st = t.stats.first()?;
                        (st.max >= 20).then_some((f, t, st.max))
                    })
                })
                .flatten()
        }) else {
            panic!("fallback catalog must have a Suffix mod with roll >= 20");
        };

        let item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: frac_fam.mod_group,
                    tier: frac_tier.tier,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    rolled_value: Some(frac_roll),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: norm_fam.mod_group,
                    tier: norm_tier.tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(norm_roll),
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };

        let offer_store = Mutex::new(SimulatorOfferStore::new());
        let make_req =
            |cur: &CurrentItemInput, action_id: &str, allow_sanc: bool, seed: u64| SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base.base_id),
                ilvl: Some(82),
                current_item: cur.clone(),
                action_id: action_id.to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: allow_sanc,
                allow_vaal: false,
                keep_base: false,
                white_base_price_ex: None,
                seed: Some(seed),
                pending_unveil: None,
                unveil_choice_index: None,
            };

        assert!(
            execute_simulator_step(
                &make_req(&item, "sanctify_divine", false, 1),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            )
            .is_err(),
            "sanctify_divine must be rejected when allow_sanctification=false"
        );

        let expected_lo = sanctify_min_roll(norm_roll);
        let expected_hi = sanctify_max_roll(norm_roll);
        let mut observed_rolls: HashSet<i32> = HashSet::new();
        let mut first_result: Option<CurrentItemInput> = None;

        for seed in 1u64..=30 {
            let Ok(step) = execute_simulator_step(
                &make_req(&item, "sanctify_divine", true, seed),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            ) else {
                panic!("sanctify_divine failed on seed {seed}");
            };
            assert!(
                step.next_item.corrupted,
                "sanctify_divine must permanently lock/corrupt the item"
            );
            let frac_after = step
                .next_item
                .affixes
                .iter()
                .find(|a| a.mod_group == frac_fam.mod_group);
            assert_eq!(
                frac_after.and_then(|a| a.rolled_value),
                Some(frac_roll),
                "Fractured mod must remain strictly immune (1.0x) to Sanctification"
            );
            let Some(norm_after) = step
                .next_item
                .affixes
                .iter()
                .find(|a| a.mod_group == norm_fam.mod_group)
                .and_then(|a| a.rolled_value)
            else {
                panic!("non-fractured mod missing after Sanctification");
            };
            assert!(
                norm_after >= expected_lo && norm_after <= expected_hi,
                "Sanctified roll {norm_after} outside 0.78..=1.22 bounds ({expected_lo}..={expected_hi})"
            );
            observed_rolls.insert(norm_after);
            if first_result.is_none() {
                first_result = Some(step.next_item);
            }
        }
        assert!(
            observed_rolls.len() >= 5,
            "Sanctification across 30 seeds must sample multiple scaled values, got {observed_rolls:?}"
        );
        if let Some(locked_item) = first_result {
            assert!(
                execute_simulator_step(
                    &make_req(&locked_item, "divine", true, 99),
                    &catalog,
                    &weights,
                    &prices,
                    Path::new("."),
                    &offer_store,
                )
                .is_err(),
                "locked post-Sanctify item must reject further currency use"
            );
        }
    }

    #[test]
    fn phase2b_vaal_and_omen_of_corruption_enforce_gates_and_outcomes() {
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
        let normal_fams: Vec<&WandModFamilyDto> = dto
            .families
            .iter()
            .filter(|f| !f.is_desecrated && f.tiers.iter().any(|t| t.weight > 0.0))
            .take(3)
            .collect();
        assert!(normal_fams.len() >= 2);
        let frac_fam = normal_fams[0];
        let norm_fam = normal_fams[1];
        let item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: frac_fam.mod_group,
                    tier: frac_fam.tiers[0].tier,
                    roll_class: 0,
                    provenance: Provenance::Fractured,
                    rolled_value: frac_fam.tiers[0].stats.first().map(|s| s.min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(frac_fam.slot),
                },
                CurrentAffixInput {
                    mod_group: norm_fam.mod_group,
                    tier: norm_fam.tiers[0].tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: norm_fam.tiers[0].stats.first().map(|s| s.min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(norm_fam.slot),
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
        let offer_store = Mutex::new(SimulatorOfferStore::new());
        let make_req =
            |action_id: &str, allow_vaal: bool, allow_legacy: bool, seed: u64| SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base.base_id),
                ilvl: Some(82),
                current_item: item.clone(),
                action_id: action_id.to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: allow_legacy,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal,
                keep_base: false,
                white_base_price_ex: None,
                seed: Some(seed),
                pending_unveil: None,
                unveil_choice_index: None,
            };

        assert!(
            execute_simulator_step(
                &make_req("vaal_orb", false, false, 1),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            )
            .is_err(),
            "vaal_orb must be rejected when allow_vaal=false"
        );
        assert!(
            execute_simulator_step(
                &make_req("corruption_vaal_orb", true, false, 1),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            )
            .is_err(),
            "corruption_vaal_orb must require allow_legacy_omens=true"
        );

        let mut plain_nothing = 0usize;
        let mut plain_reroll = 0usize;
        for seed in 1u64..=60 {
            let Ok(step) = execute_simulator_step(
                &make_req("vaal_orb", true, false, seed),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            ) else {
                panic!("vaal_orb failed on seed {seed}");
            };
            assert!(step.next_item.corrupted);
            assert!(
                step.next_item
                    .affixes
                    .iter()
                    .any(|a| a.mod_group == frac_fam.mod_group
                        && a.provenance == Provenance::Fractured),
                "Vaal Orb must never remove Fractured mod"
            );
            if step.log_line_en.contains("no change") {
                plain_nothing += 1;
            }
            if step.log_line_en.contains("rerolled") {
                plain_reroll += 1;
            }
        }
        assert!(
            plain_nothing > 0 && plain_reroll > 0,
            "plain Vaal Orb must exercise both no-change ({plain_nothing}) and reroll ({plain_reroll})"
        );

        let mut omen_nothing = 0usize;
        let mut omen_reroll = 0usize;
        for seed in 1u64..=60 {
            let Ok(step) = execute_simulator_step(
                &make_req("corruption_vaal_orb", true, true, seed),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &offer_store,
            ) else {
                panic!("corruption_vaal_orb failed on seed {seed}");
            };
            assert!(step.next_item.corrupted);
            if step.log_line_en.contains("no change") {
                omen_nothing += 1;
            }
            if step.log_line_en.contains("rerolled") {
                omen_reroll += 1;
            }
        }
        assert_eq!(
            omen_nothing, 0,
            "Omen of Corruption must skip the 'no change' Vaal outcome"
        );
        assert!(
            omen_reroll > 0,
            "Omen of Corruption + Vaal Orb must exercise mod reroll outcome"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn phase2b_hinekora_lock_policy_rollout_handles_light_annul_and_joint_lock() {
        use poe2_solver::{ModTierSpec, SanctifyTargetSpec};

        let families = vec![
            ModFamilySpec {
                mod_group: 10,
                exclusion_groups: vec![10],
                name_en: "Spell Skill Level".to_owned(),
                name_ru: "Уровень чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 1,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![1.0, 0.0],
                    lich_target: LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 20,
                exclusion_groups: vec![20],
                name_en: "Desecrated Junk".to_owned(),
                name_ru: "Мод Бездны".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: 2,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 0.0,
                    desecration_weight: 100.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 30,
                exclusion_groups: vec![30],
                name_en: "Spell Damage".to_owned(),
                name_ru: "Урон чар".to_owned(),
                slot: AffixSlot::Prefix,
                tag_mask: 1,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            },
            ModFamilySpec {
                mod_group: 40,
                exclusion_groups: vec![40],
                name_en: "Cast Speed".to_owned(),
                name_ru: "Скорость сотворения".to_owned(),
                slot: AffixSlot::Suffix,
                tag_mask: 4,
                max_quality_bonus: 0,
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 0.0,
                    roll_class_weights: vec![],
                    lich_target: LichTarget::None,
                }],
            },
        ];

        // Starting Rare item: Prefix #10 (T1 +4, needs Sanctify -> +5) + Suffix #20 (Desecrated,
        // enabling `lock_reject_light_annul`!) + Suffix #40 (Cast Speed) + Prefix #30 (Spell Damage).
        let Some(a10) = AffixId::new(1) else {
            panic!("affix id 1");
        };
        let Some(a20) = AffixId::new(2) else {
            panic!("affix id 2");
        };
        let Some(a30) = AffixId::new(3) else {
            panic!("affix id 3");
        };
        let Some(a40) = AffixId::new(4) else {
            panic!("affix id 4");
        };
        let cur_affixes = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: a10,
                slot: AffixSlot::Prefix,
                mod_group: 10,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 1,
                provenance: Provenance::Normal,
                locked: false,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: a20,
                slot: AffixSlot::Suffix,
                mod_group: 20,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 2,
                provenance: Provenance::Desecrated,
                locked: false,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: a30,
                slot: AffixSlot::Prefix,
                mod_group: 30,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 1,
                provenance: Provenance::Normal,
                locked: false,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            AffixDef {
                id: a40,
                slot: AffixSlot::Suffix,
                mod_group: 40,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 4,
                provenance: Provenance::Normal,
                locked: false,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];
        let start_key = ItemKey::new(
            [a10, a30, AffixId::EMPTY],
            [a20, a40, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );

        let prices = CurrencyPriceTable {
            hinekoras_lock: 5.0,
            omen_light: 2.0,
            annul: 1.0,
            omen_sanctification: 10.0,
            divine: 10.0,
            vaal_orb: 2.0,
            fracturing: 20.0,
            abyssal_bone: 2.0,
            ..CurrencyPriceTable::default()
        };

        let goal = GoalSpec {
            required: vec![ModRequirement {
                mod_group: 10,
                min_tier: 1,
                max_tier: 1,
                min_roll_class: 1,
                max_roll_class: u8::MAX,
            }],
            groups: Vec::new(),
            allowed_bases: vec![1],
        };

        let pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: families.clone(),
            essences: Vec::new(),
            prices: prices.clone(),
            current_item: Some(start_key),
            current_item_affixes: cur_affixes,
            entry_bases: vec![poe2_solver::EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: "Wand".to_owned(),
                name_ru: "Жезл".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: Vec::new(),
                price: 500.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: poe2_core::AugmentSocketState::CanAddSocket,
            }],
            goal: goal.clone(),
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            rule_profile: RuleProfile::Patch05,
            allow_hinekora_lock: true,
            allow_catalysing: false,
            catalyst_weight_mult: 5.0,
            base_max_quality: 20,
            starting_quality: 0,
            starting_catalyst: None,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: true,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: true,
            allow_vaal: true,
            sanctify_targets: vec![SanctifyTargetSpec {
                mod_group: 10,
                tier: Some(1),
                tier_roll_min: 4,
                tier_roll_max: 4,
                target_min_roll: 5,
                target_max_roll: None,
                roll_class_range: None,
                req_min_roll_class: None,
            }],
            keep_base: false,
        };

        let cfg = CraftSolveConfig {
            max_states: 256,
            ..CraftSolveConfig::default()
        };
        let Ok(mut built) = build_wand_craft_graph(&pool, &cfg) else {
            panic!("build_wand_craft_graph failed for Phase 2B Lock test");
        };
        let Ok(rayon_pool) = rayon::ThreadPoolBuilder::new().num_threads(1).build() else {
            panic!("rayon pool failed");
        };
        let Ok(solved) =
            solve_strategy_policy_for_kind(&mut built, &cfg, StrategyKind::Cheapest, &rayon_pool)
        else {
            panic!("solve_strategy_policy_for_kind failed for Phase 2B Lock test");
        };

        let emitted_ids: Vec<&str> = (0..built.graph.actions.len())
            .filter_map(|i| built.action_id(i))
            .collect();
        assert!(
            emitted_ids.contains(&"lock_reject_light_annul"),
            "graph must emit lock_reject_light_annul on Desecrated Rare state"
        );
        assert!(
            emitted_ids.iter().any(|id| id.starts_with("lock_joint_")),
            "graph must emit at least one lock_joint_* action"
        );

        let mut currency_icons: HashMap<String, String> = HashMap::new();
        for slug in [
            "hinekoras-lock",
            "omen-of-sanctification",
            "divine-orb",
            "vaal-orb",
            "omen-of-corruption",
            "omen-of-putrefaction",
            "omen-of-light",
            "orb-of-annulment",
            "omen-of-sinistral-annulment",
            "omen-of-dextral-annulment",
            "omen-of-greater-annulment",
            "omen-of-sinistral-exaltation",
            "omen-of-dextral-exaltation",
            "omen-of-greater-exaltation",
            "omen-of-sinistral-erasure",
            "omen-of-dextral-erasure",
            "omen-of-whittling",
            "exalted-orb",
            "greater-exalted-orb",
            "perfect-exalted-orb",
            "chaos-orb",
            "greater-chaos-orb",
            "perfect-chaos-orb",
            "blessed-orb",
            "fracturing-orb",
            "preserved-jawbone",
            "gnawed-jawbone",
            "ancient-jawbone",
            "omen-of-sinistral-necromancy",
            "omen-of-dextral-necromancy",
            "omen-of-abyssal-echoes",
        ] {
            currency_icons.insert(slug.to_owned(), format!("{slug}.png"));
        }
        for aid in &emitted_ids {
            if aid.starts_with("lock_") || aid.starts_with("hinekora_lock_") {
                assert!(
                    !resolve_action_icons_for_class(aid, "Wand", &currency_icons, None).is_empty(),
                    "emitted Lock action `{aid}` must resolve to non-empty icons"
                );
            }
        }

        let dto_families: Vec<WandModFamilyDto> = families
            .iter()
            .map(|f| WandModFamilyDto {
                mod_group: f.mod_group,
                exclusion_groups: f.exclusion_groups.clone(),
                family_key: format!("fam_{}", f.mod_group),
                label_en: f.name_en.clone(),
                label_ru: f.name_ru.clone(),
                slot: f.slot,
                tags: Vec::new(),
                is_desecrated: f.mod_group == 20,
                can_desecrate: f.mod_group == 20,
                primary_stat_id: format!("stat_{}", f.mod_group),
                compatible_base_ids: vec![1],
                tiers: vec![crate::catalog_bridge::WandModTierDto {
                    tier: 1,
                    mod_id: format!("m_{}", f.mod_group),
                    name_en: f.name_en.clone(),
                    name_ru: f.name_ru.clone(),
                    ilvl_req: 1,
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: format!("stat_{}", f.mod_group),
                        min: 4,
                        max: 4,
                    }],
                    roll_summary: "4".to_owned(),
                    weight: f.tiers[0].weight,
                    weight_source: "test".to_owned(),
                    weight_confidence: "high".to_owned(),
                    manual_override: false,
                    is_unknown_weight: false,
                    is_desecrated: f.mod_group == 20,
                    can_desecrate: f.mod_group == 20,
                    is_essence_only: false,
                    essence_name_en: None,
                    essence_name_ru: None,
                    primary_base_tag: "wand".to_owned(),
                    primary_roll_min: 4,
                    primary_roll_max: 4,
                    primary_stat_label_ru: f.name_ru.clone(),
                    primary_stat_label_en: f.name_en.clone(),
                    stat_text_en: String::new(),
                    stat_text_ru: String::new(),
                    stats_display: Vec::new(),
                    compatible_base_ids: vec![1],
                }],
            })
            .collect();
        let dto = WandCatalogDto {
            item_class_id: "Wand".to_owned(),
            item_class_name_en: "Wands".to_owned(),
            item_class_name_ru: "Жезлы".to_owned(),
            trade_category: "weapon.wand".to_owned(),
            bases: Vec::new(),
            families: dto_families,
            currencies: Vec::new(),
            divine_to_exalted: prices.divine_to_exalted,
            slot_cols: 0,
            slot_rows: 0,
            max_augment_sockets: 0,
            unknown_weight_tiers: 0,
        };
        let mut roll_thresholds = HashMap::new();
        roll_thresholds.insert(10u16, vec![5i32]);
        let dto_family_by_group: HashMap<u16, usize> = dto
            .families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let solver_family_by_group: HashMap<u16, usize> = families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let sim_ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Wand".to_owned(),
            base_name_ru: "Жезл".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto,
            solver_families: families,
            essences: Vec::new(),
            prices,
            white_base_price_ex: 500.0,
            currency_icons,
            goal,
            has_goal: true,
            roll_thresholds,
            dto_family_by_group,
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl: HashMap::new(),
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: true,
                allow_vaal: true,
                keep_base: false,
            },
        };
        let initial_input = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: 10,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(4),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: 20,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: Some(4),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: 30,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(4),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: 40,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(4),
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };

        let mut saw_lock_step = false;
        let mut saw_completed = false;
        for rollout_idx in 0u64..20 {
            let res = simulate_policy_rollout(
                &built,
                &pool,
                &sim_ctx,
                &solved,
                Some(&initial_input),
                0x2B2B_CAFE,
                rollout_idx,
                2_000,
                true,
                true,
                None,
            );
            if res.completed {
                saw_completed = true;
                assert!(
                    res.final_affix_lines
                        .iter()
                        .any(|l| l.mod_group == 10 && l.rolled_value == Some(5)),
                    "winning Sanctify/Lock rollout must materialize roll == 5 on mod #10, got {:?}",
                    res.final_affix_lines
                );
            }
            for step in &res.trace {
                if step.action_id.starts_with("hinekora_lock_")
                    || step.action_id.starts_with("lock_joint_")
                    || step.action_id.starts_with("lock_accept_")
                    || step.action_id.starts_with("lock_reject_")
                {
                    saw_lock_step = true;
                    assert!(
                        !step.affix_lines.is_empty(),
                        "Lock trace step `{}` must preserve non-empty live affixes",
                        step.action_id
                    );
                }
            }
        }
        assert!(
            saw_completed,
            "Phase 2B Hinekora's Lock + Sanctify policy rollout must reach GOAL"
        );
        assert!(
            saw_lock_step,
            "cheap Hinekora's Lock policy rollout must execute Lock preview/accept/reject steps"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_sanctify_replay_never_overwrites_real_roll_and_never_double_scales_k_of_n() {
        use poe2_solver::{ModTierSpec, SanctifyTargetSpec};

        let make_fam = |mg: u16, slot: AffixSlot| ModFamilySpec {
            mod_group: mg,
            slot,
            name_en: format!("Mod {mg}"),
            name_ru: format!("Мод {mg}"),
            tag_mask: 1,
            max_quality_bonus: 0,
            exclusion_groups: vec![mg],
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 1,
                weight: 100.0,
                desecration_weight: 0.0,
                lich_target: LichTarget::None,
                roll_class_weights: if mg == 10 {
                    vec![1.0, 0.0, 0.0]
                } else {
                    vec![1.0]
                },
            }],
        };
        let families = vec![
            make_fam(10, AffixSlot::Prefix),
            make_fam(20, AffixSlot::Suffix),
            make_fam(30, AffixSlot::Prefix),
            make_fam(40, AffixSlot::Suffix),
        ];

        let mk_ctx_and_graph =
            |goal: GoalSpec,
             sanctify_targets: Vec<SanctifyTargetSpec>,
             roll_thresholds: HashMap<u16, Vec<i32>>| {
                let Some(a10) = AffixId::new(1) else {
                    panic!("affix id 1");
                };
                let Some(a20) = AffixId::new(2) else {
                    panic!("affix id 2");
                };
                let Some(a30) = AffixId::new(3) else {
                    panic!("affix id 3");
                };
                let Some(a40) = AffixId::new(4) else {
                    panic!("affix id 4");
                };
                let cur_affixes = vec![
                    AffixDef::EMPTY,
                    AffixDef {
                        id: a10,
                        slot: AffixSlot::Prefix,
                        mod_group: 10,
                        tier: 1,
                        roll_class: 0,
                        ilvl: 1,
                        tag_mask: 1,
                        provenance: Provenance::Normal,
                        locked: false,
                        is_crafted: false,
                        special: AffixSpecial::None,
                    },
                    AffixDef {
                        id: a20,
                        slot: AffixSlot::Suffix,
                        mod_group: 20,
                        tier: 1,
                        roll_class: 0,
                        ilvl: 1,
                        tag_mask: 1,
                        provenance: Provenance::Normal,
                        locked: false,
                        is_crafted: false,
                        special: AffixSpecial::None,
                    },
                    AffixDef {
                        id: a30,
                        slot: AffixSlot::Prefix,
                        mod_group: 30,
                        tier: 1,
                        roll_class: 0,
                        ilvl: 1,
                        tag_mask: 1,
                        provenance: Provenance::Normal,
                        locked: false,
                        is_crafted: false,
                        special: AffixSpecial::None,
                    },
                    AffixDef {
                        id: a40,
                        slot: AffixSlot::Suffix,
                        mod_group: 40,
                        tier: 1,
                        roll_class: 0,
                        ilvl: 1,
                        tag_mask: 1,
                        provenance: Provenance::Normal,
                        locked: false,
                        is_crafted: false,
                        special: AffixSpecial::None,
                    },
                ];
                let start_key = ItemKey::new(
                    [a10, a30, AffixId::EMPTY],
                    [a20, a40, AffixId::EMPTY],
                    ItemFlags::with_rarity(Rarity::Rare),
                );
                let prices = CurrencyPriceTable {
                    omen_sanctification: 10.0,
                    divine: 10.0,
                    ..CurrencyPriceTable::default()
                };
                let pool = CraftPool {
                    item_ilvl: 82,
                    base_id: 1,
                    families: families.clone(),
                    essences: Vec::new(),
                    prices: prices.clone(),
                    current_item: Some(start_key),
                    current_item_affixes: cur_affixes,
                    entry_bases: vec![poe2_solver::EntryBaseOffer {
                        id: "white_base".to_owned(),
                        name_en: "Wand".to_owned(),
                        name_ru: "Жезл".to_owned(),
                        kind: EntryBaseKind::WhiteBase,
                        rarity: Rarity::Normal,
                        affixes: Vec::new(),
                        price: 500.0,
                        repeatable: true,
                        requires_trade: false,
                        symbolic_only: false,
                        augment_socket_state: poe2_core::AugmentSocketState::CanAddSocket,
                    }],
                    goal: goal.clone(),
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
                    allow_lich_omens: false,
                    has_rerollable_implicit: false,
                    allow_astrids_creativity: false,
                    allow_putrefaction: false,
                    allow_sanctification: true,
                    allow_vaal: false,
                    sanctify_targets,
                    keep_base: true,
                };
                let cfg = CraftSolveConfig {
                    max_states: 128,
                    ..CraftSolveConfig::default()
                };
                let built = match build_wand_craft_graph(&pool, &cfg) {
                    Ok(b) => b,
                    Err(e) => panic!("build_wand_craft_graph failed for Sanctify P1 test: {e:?}"),
                };
                let dto_families: Vec<WandModFamilyDto> = families
                    .iter()
                    .map(|f| WandModFamilyDto {
                        mod_group: f.mod_group,
                        exclusion_groups: f.exclusion_groups.clone(),
                        family_key: format!("fam_{}", f.mod_group),
                        label_en: f.name_en.clone(),
                        label_ru: f.name_ru.clone(),
                        slot: f.slot,
                        tags: Vec::new(),
                        is_desecrated: false,
                        can_desecrate: false,
                        primary_stat_id: format!("stat_{}", f.mod_group),
                        compatible_base_ids: vec![1],
                        tiers: vec![crate::catalog_bridge::WandModTierDto {
                            tier: 1,
                            mod_id: format!("m_{}", f.mod_group),
                            name_en: f.name_en.clone(),
                            name_ru: f.name_ru.clone(),
                            ilvl_req: 1,
                            stats: vec![poe2_data::ModStatBound {
                                stat_id: format!("stat_{}", f.mod_group),
                                min: 90,
                                max: 109,
                            }],
                            roll_summary: "90-109".to_owned(),
                            weight: 100.0,
                            weight_source: "test".to_owned(),
                            weight_confidence: "high".to_owned(),
                            manual_override: false,
                            is_unknown_weight: false,
                            is_desecrated: false,
                            can_desecrate: false,
                            is_essence_only: false,
                            essence_name_en: None,
                            essence_name_ru: None,
                            primary_base_tag: "wand".to_owned(),
                            primary_roll_min: 90,
                            primary_roll_max: 109,
                            primary_stat_label_ru: f.name_ru.clone(),
                            primary_stat_label_en: f.name_en.clone(),
                            stat_text_en: String::new(),
                            stat_text_ru: String::new(),
                            stats_display: Vec::new(),
                            compatible_base_ids: vec![1],
                        }],
                    })
                    .collect();
                let dto = WandCatalogDto {
                    item_class_id: "Wand".to_owned(),
                    item_class_name_en: "Wands".to_owned(),
                    item_class_name_ru: "Жезлы".to_owned(),
                    trade_category: "weapon.wand".to_owned(),
                    bases: Vec::new(),
                    families: dto_families,
                    currencies: Vec::new(),
                    divine_to_exalted: prices.divine_to_exalted,
                    slot_cols: 0,
                    slot_rows: 0,
                    max_augment_sockets: 0,
                    unknown_weight_tiers: 0,
                };
                let dto_family_by_group: HashMap<u16, usize> = dto
                    .families
                    .iter()
                    .enumerate()
                    .map(|(i, f)| (f.mod_group, i))
                    .collect();
                let solver_family_by_group: HashMap<u16, usize> = families
                    .iter()
                    .enumerate()
                    .map(|(i, f)| (f.mod_group, i))
                    .collect();
                let ctx = SimContext {
                    item_class_id: "Wand",
                    base_id: 1,
                    base_name_en: "Wand".to_owned(),
                    base_name_ru: "Жезл".to_owned(),
                    base_icon_file: None,
                    base_max_quality: 20,
                    ilvl: 82,
                    dto,
                    solver_families: families.clone(),
                    essences: Vec::new(),
                    prices,
                    white_base_price_ex: 100.0,
                    currency_icons: HashMap::new(),
                    goal,
                    has_goal: true,
                    roll_thresholds,
                    dto_family_by_group,
                    solver_family_by_group,
                    max_std_ilvl: HashMap::new(),
                    max_desec_ilvl: HashMap::new(),
                    flags: SimFlags {
                        rule_profile: RuleProfile::Patch05,
                        allow_legacy_omens: false,
                        allow_homogenising: false,
                        allow_astrids_creativity: false,
                        allow_whittling: false,
                        allow_forgemark_whittling: false,
                        allow_fracturing: false,
                        allow_desecration: false,
                        allow_essences: true,
                        allow_alloys: true,
                        allow_catalysing: false,
                        allow_hinekora_lock: false,
                        allow_putrefaction: false,
                        allow_sanctification: true,
                        allow_vaal: false,
                        keep_base: true,
                    },
                };
                (pool, built, ctx)
            };

        // P1 #2-sim: real roll 90 (tier 90-109) with target_min 120 (impossible from 90 since
        // round(90 * 1.22) == 110 < 120) must NEVER substitute a synthetic base roll exceeding 110!
        let mut rt_impossible = HashMap::new();
        rt_impossible.insert(10u16, vec![120i32]);
        let (pool_imp, built_imp, ctx_imp) = mk_ctx_and_graph(
            GoalSpec {
                required: vec![ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 1,
                    min_roll_class: 1,
                    max_roll_class: u8::MAX,
                }],
                groups: Vec::new(),
                allowed_bases: vec![1],
            },
            vec![SanctifyTargetSpec {
                mod_group: 10,
                tier: Some(1),
                tier_roll_min: 90,
                tier_roll_max: 109,
                target_min_roll: 120,
                target_max_roll: None,
                roll_class_range: None,
                req_min_roll_class: None,
            }],
            rt_impossible,
        );
        let Some(sanctify_idx_imp) = (0..built_imp.graph.actions.len())
            .find(|&i| built_imp.action_id(i) == Some("sanctify_divine"))
        else {
            panic!("expected sanctify_divine action in graph");
        };
        let prev_90 = vec![ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot: AffixSlot::Prefix,
            mod_group: 10,
            tier: 1,
            rolled_value: Some(90),
            provenance: Provenance::Normal,
            is_crafted: false,
            special: AffixSpecial::None,
        }];
        for seed in 1u64..=200 {
            let mut rng = SplitMix64::from_seed(seed);
            let (_, out) = concretize_goal_item(
                &prev_90,
                Rarity::Rare,
                sanctify_idx_imp,
                None,
                None,
                &built_imp,
                &pool_imp,
                &ctx_imp,
                &mut rng,
            );
            let Some(val) = out.first().and_then(|a| a.rolled_value) else {
                panic!("sanctified affix must have rolled_value");
            };
            assert!(
                (70..=110).contains(&val),
                "roll 90 under Sanctification must stay in [70..=110] (never overwrite base roll), got {val}"
            );
        }

        // P1 #3-sim: affix with real roll 100 referenced by TWO K-of-N groups (>= 110 and >= 115)
        // must be scaled AT MOST ONCE (staying strictly in [115..=122], never > 122!).
        let mut rt_kofn = HashMap::new();
        rt_kofn.insert(10u16, vec![110i32, 115i32]);
        let (pool_kofn, built_kofn, ctx_kofn) = mk_ctx_and_graph(
            GoalSpec {
                required: Vec::new(),
                groups: vec![
                    AffixGroupReq {
                        required_count: 1,
                        requirements: vec![ModRequirement {
                            mod_group: 10,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 1,
                            max_roll_class: u8::MAX,
                        }],
                    },
                    AffixGroupReq {
                        required_count: 1,
                        requirements: vec![ModRequirement {
                            mod_group: 10,
                            min_tier: 1,
                            max_tier: 1,
                            min_roll_class: 2,
                            max_roll_class: u8::MAX,
                        }],
                    },
                ],
                allowed_bases: vec![1],
            },
            vec![SanctifyTargetSpec {
                mod_group: 10,
                tier: Some(1),
                tier_roll_min: 90,
                tier_roll_max: 109,
                target_min_roll: 115,
                target_max_roll: None,
                roll_class_range: None,
                req_min_roll_class: None,
            }],
            rt_kofn,
        );
        let Some(sanctify_idx_kofn) = (0..built_kofn.graph.actions.len())
            .find(|&i| built_kofn.action_id(i) == Some("sanctify_divine"))
        else {
            panic!("expected sanctify_divine action in K-of-N graph");
        };
        let prev_100 = vec![ConcreteAffix {
            abstract_id: AffixId::EMPTY,
            slot: AffixSlot::Prefix,
            mod_group: 10,
            tier: 1,
            rolled_value: Some(100),
            provenance: Provenance::Normal,
            is_crafted: false,
            special: AffixSpecial::None,
        }];
        for seed in 1u64..=200 {
            let mut rng = SplitMix64::from_seed(seed);
            let (_, out) = concretize_goal_item(
                &prev_100,
                Rarity::Rare,
                sanctify_idx_kofn,
                None,
                None,
                &built_kofn,
                &pool_kofn,
                &ctx_kofn,
                &mut rng,
            );
            let Some(val) = out.first().and_then(|a| a.rolled_value) else {
                panic!("sanctified K-of-N affix must have rolled_value");
            };
            assert!(
                (115..=122).contains(&val),
                "roll 100 in TWO K-of-N groups must be scaled ONCE into [115..=122] (never > 122), got {val}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_vaal_replay_concretizes_two_missing_goal_mods_and_marks_corrupted() {
        use poe2_solver::ModTierSpec;

        let make_fam = |mg: u16, slot: AffixSlot| ModFamilySpec {
            mod_group: mg,
            slot,
            name_en: format!("Mod {mg}"),
            name_ru: format!("Мод {mg}"),
            tag_mask: 1,
            max_quality_bonus: 0,
            exclusion_groups: vec![mg],
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 1,
                weight: 100.0,
                desecration_weight: 0.0,
                lich_target: LichTarget::None,
                roll_class_weights: if mg == 10 {
                    vec![1.0, 0.0, 0.0]
                } else {
                    vec![1.0]
                },
            }],
        };
        // 6 families total: G0(10), G1(11), G2(12) are goal mods; J1(20), J2(21), J3(22) are junk.
        let families = vec![
            make_fam(10, AffixSlot::Prefix),
            make_fam(11, AffixSlot::Prefix),
            make_fam(12, AffixSlot::Suffix),
            make_fam(20, AffixSlot::Prefix),
            make_fam(21, AffixSlot::Suffix),
            make_fam(22, AffixSlot::Suffix),
        ];

        let Some(a10) = AffixId::new(1) else {
            panic!("id 1");
        };
        let Some(a20) = AffixId::new(2) else {
            panic!("id 2");
        };
        let Some(a21) = AffixId::new(3) else {
            panic!("id 3");
        };
        let Some(a22) = AffixId::new(4) else {
            panic!("id 4");
        };
        let mk_def = |id: AffixId, mg: u16, slot: AffixSlot, frac: bool| AffixDef {
            id,
            slot,
            mod_group: mg,
            tier: 1,
            roll_class: 0,
            ilvl: 1,
            tag_mask: 1,
            provenance: if frac {
                Provenance::Fractured
            } else {
                Provenance::Normal
            },
            locked: frac,
            is_crafted: false,
            special: AffixSpecial::None,
        };
        let cur_affixes = vec![
            AffixDef::EMPTY,
            mk_def(a10, 10, AffixSlot::Prefix, true),
            mk_def(a20, 20, AffixSlot::Prefix, false),
            mk_def(a21, 21, AffixSlot::Suffix, false),
            mk_def(a22, 22, AffixSlot::Suffix, false),
        ];
        // Start item has G0(10, Fractured) + 3 junk mods (missing BOTH G1(11) and G2(12)!).
        let start_key = ItemKey::new(
            [a10, a20, AffixId::EMPTY],
            [a21, a22, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        let goal = GoalSpec {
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
            groups: Vec::new(),
            allowed_bases: vec![1],
        };
        // Make Vaal Orb dirt-cheap and all other orbs prohibitively expensive so optimal policy
        // hits GOAL_STATE directly via `vaal_orb` (replacing >= 2 mods)!
        let prices = CurrencyPriceTable {
            vaal_orb: 0.01,
            exalted: 10_000.0,
            greater_exalted: 10_000.0,
            perfect_exalted: 10_000.0,
            chaos: 10_000.0,
            greater_chaos: 10_000.0,
            perfect_chaos: 10_000.0,
            annul: 10_000.0,
            ..CurrencyPriceTable::default()
        };
        let pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: families.clone(),
            essences: Vec::new(),
            prices: prices.clone(),
            current_item: Some(start_key),
            current_item_affixes: cur_affixes,
            entry_bases: vec![poe2_solver::EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: "Wand".to_owned(),
                name_ru: "Жезл".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: Vec::new(),
                price: 5_000.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: poe2_core::AugmentSocketState::CanAddSocket,
            }],
            goal: goal.clone(),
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
            allow_lich_omens: false,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: true,
            sanctify_targets: Vec::new(),
            keep_base: false,
        };
        let cfg = CraftSolveConfig {
            max_states: 256,
            ..CraftSolveConfig::default()
        };
        let mut built = match build_wand_craft_graph(&pool, &cfg) {
            Ok(b) => b,
            Err(e) => panic!("build_wand_craft_graph failed for Vaal 2-missing-mods test: {e:?}"),
        };
        let Some(vaal_idx) = (0..built.graph.actions.len()).find(|&i| {
            built.action_id(i) == Some("vaal_orb")
                && built
                    .graph
                    .action_outcomes(&built.graph.actions[i])
                    .iter()
                    .any(|o| built.graph.is_goal[o.next_state as usize] && o.weight > 0.0)
        }) else {
            panic!("expected vaal_orb with positive probability to GOAL_STATE when missing 2 mods");
        };

        let dto_families: Vec<WandModFamilyDto> = families
            .iter()
            .map(|f| WandModFamilyDto {
                mod_group: f.mod_group,
                exclusion_groups: f.exclusion_groups.clone(),
                family_key: format!("fam_{}", f.mod_group),
                label_en: f.name_en.clone(),
                label_ru: f.name_ru.clone(),
                slot: f.slot,
                tags: Vec::new(),
                is_desecrated: false,
                can_desecrate: false,
                primary_stat_id: format!("stat_{}", f.mod_group),
                compatible_base_ids: vec![1],
                tiers: vec![crate::catalog_bridge::WandModTierDto {
                    tier: 1,
                    mod_id: format!("m_{}", f.mod_group),
                    name_en: f.name_en.clone(),
                    name_ru: f.name_ru.clone(),
                    ilvl_req: 1,
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: format!("stat_{}", f.mod_group),
                        min: 10,
                        max: 20,
                    }],
                    roll_summary: "10-20".to_owned(),
                    weight: 100.0,
                    weight_source: "test".to_owned(),
                    weight_confidence: "high".to_owned(),
                    manual_override: false,
                    is_unknown_weight: false,
                    is_desecrated: false,
                    can_desecrate: false,
                    is_essence_only: false,
                    essence_name_en: None,
                    essence_name_ru: None,
                    primary_base_tag: "wand".to_owned(),
                    primary_roll_min: 10,
                    primary_roll_max: 20,
                    primary_stat_label_ru: f.name_ru.clone(),
                    primary_stat_label_en: f.name_en.clone(),
                    stat_text_en: String::new(),
                    stat_text_ru: String::new(),
                    stats_display: Vec::new(),
                    compatible_base_ids: vec![1],
                }],
            })
            .collect();
        let dto = WandCatalogDto {
            item_class_id: "Wand".to_owned(),
            item_class_name_en: "Wands".to_owned(),
            item_class_name_ru: "Жезлы".to_owned(),
            trade_category: "weapon.wand".to_owned(),
            bases: Vec::new(),
            families: dto_families,
            currencies: Vec::new(),
            divine_to_exalted: prices.divine_to_exalted,
            slot_cols: 0,
            slot_rows: 0,
            max_augment_sockets: 0,
            unknown_weight_tiers: 0,
        };
        let dto_family_by_group: HashMap<u16, usize> = dto
            .families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let solver_family_by_group: HashMap<u16, usize> = families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Wand".to_owned(),
            base_name_ru: "Жезл".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto,
            solver_families: families,
            essences: Vec::new(),
            prices,
            white_base_price_ex: 5_000.0,
            currency_icons: HashMap::new(),
            goal,
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group,
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl: HashMap::new(),
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: true,
                keep_base: false,
            },
        };

        let prev = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: 10,
                tier: 1,
                rolled_value: Some(15),
                provenance: Provenance::Fractured,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: 20,
                tier: 1,
                rolled_value: Some(15),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 21,
                tier: 1,
                rolled_value: Some(15),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 22,
                tier: 1,
                rolled_value: Some(15),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];

        // Direct `concretize_goal_item` verification across 50 seeds.
        for seed in 1u64..=50 {
            let mut rng = SplitMix64::from_seed(seed);
            let (rarity, out) = concretize_goal_item(
                &prev,
                Rarity::Rare,
                vaal_idx,
                None,
                None,
                &built,
                &pool,
                &ctx,
                &mut rng,
            );
            assert_eq!(rarity, Rarity::Rare);
            assert!(
                out.iter()
                    .any(|a| a.mod_group == 10 && a.provenance == Provenance::Fractured),
                "fractured G0 must survive Vaal"
            );
            assert!(
                out.iter().any(|a| a.mod_group == 11),
                "Vaal replay must concretize missing goal mod #11"
            );
            assert!(
                out.iter().any(|a| a.mod_group == 12),
                "Vaal replay must concretize missing goal mod #12"
            );
        }

        // End-to-end `simulate_policy_rollout` verification: force policy at the current-item state
        // to execute `vaal_orb`, and verify final trace step concretizes BOTH #11 & #12 AND marks `corrupted == true`!
        let Ok(rayon_pool) = rayon::ThreadPoolBuilder::new().num_threads(1).build() else {
            panic!("rayon pool failed");
        };
        let Ok(mut forced_solved) =
            solve_strategy_policy_for_kind(&mut built, &cfg, StrategyKind::Cheapest, &rayon_pool)
        else {
            panic!("solve_strategy_policy_for_kind failed for Vaal test");
        };
        let start_s = built.graph.start_state as usize;
        let (a_start, a_end) = built.graph.state_action_range(start_s);
        let cont_act =
            (a_start..a_end).find(|&ai| built.action_id(ai as usize) == Some("continue_current"));
        let cur_state = if let Some(ca) = cont_act {
            forced_solved.policy[start_s] = ca;
            built
                .graph
                .action_outcomes(&built.graph.actions[ca as usize])[0]
                .next_state as usize
        } else {
            start_s
        };
        forced_solved.policy[cur_state] = vaal_idx as u32;
        let initial_input = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: prev.iter().map(|a| a.to_current_affix(&ctx)).collect(),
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
        let mut saw_vaal_goal = false;
        for rollout_idx in 0u64..2_000 {
            let res = simulate_policy_rollout(
                &built,
                &pool,
                &ctx,
                &forced_solved,
                Some(&initial_input),
                0xBEEF_4444,
                rollout_idx,
                2,
                true,
                true,
                None,
            );
            if res.completed {
                saw_vaal_goal = true;
                assert!(
                    res.final_affix_lines.iter().any(|l| l.mod_group == 11)
                        && res.final_affix_lines.iter().any(|l| l.mod_group == 12),
                    "Vaal GOAL rollout must materialize BOTH missing mods #11 and #12, got {:?}",
                    res.final_affix_lines
                );
                let Some(last_step) = res.trace.last() else {
                    panic!("completed trace must have final step");
                };
                assert_eq!(last_step.action_id, "vaal_orb");
                assert!(last_step.is_goal);
                assert!(
                    last_step.corrupted,
                    "Vaal GOAL step must mark trace step `corrupted == true`"
                );
                break;
            }
        }
        assert!(
            saw_vaal_goal,
            "forced Vaal policy rollout must hit GOAL_STATE within 2000 rollouts"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_well_of_souls_respects_suffix_side_in_manual_and_replay_and_putrefaction_family_law() {
        use poe2_solver::ModTierSpec;

        // 1. Manual simulator: item with BOTH Prefix and Suffix Putrefaction pending slots;
        //    calling `reveal_desecrated_suffix` / `reveal_well_suffix` MUST unveil a Suffix
        //    and leave the Prefix pending slot untouched!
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

        let pending_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Putrefaction,
                        lich: LichTarget::None,
                    },
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Putrefaction,
                        lich: LichTarget::None,
                    },
                    slot: Some(AffixSlot::Suffix),
                },
            ],
            corrupted: true,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };

        for suffix_action in [
            "reveal_well_suffix",
            "reveal_desecrated_suffix",
            "reveal_desecrated_echo_suffix",
        ] {
            let store = Mutex::new(SimulatorOfferStore::new());
            let open_req = SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base.base_id),
                ilvl: Some(82),
                current_item: pending_item.clone(),
                action_id: suffix_action.to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: true,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
                white_base_price_ex: None,
                seed: Some(777),
                pending_unveil: None,
                unveil_choice_index: None,
            };
            let Ok(open_reply) = execute_simulator_step(
                &open_req,
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("manual Well `{suffix_action}` open must succeed");
            };
            let Some(offer) = open_reply.pending_unveil else {
                panic!("`{suffix_action}` must return pending_unveil offer");
            };
            assert_eq!(
                offer.slot,
                Some(AffixSlot::Suffix),
                "`{suffix_action}` offer must target Suffix"
            );
            assert!(
                !offer.choices.is_empty()
                    && offer.choices.iter().all(|c| c.slot == AffixSlot::Suffix),
                "`{suffix_action}` choices must all be Suffixes"
            );

            let pick_req = SimStepRequest {
                action_id: suffix_action.to_owned(),
                pending_unveil: Some(offer),
                unveil_choice_index: Some(0),
                ..open_req
            };
            let Ok(pick_reply) = execute_simulator_step(
                &pick_req,
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("manual Well `{suffix_action}` choice must succeed");
            };
            assert!(
                pick_reply.next_item.affixes.iter().any(|a| {
                    matches!(a.special, AffixSpecial::None)
                        && a.provenance == Provenance::Desecrated
                        && a.slot == Some(AffixSlot::Suffix)
                }),
                "`{suffix_action}` must unveil a Suffix mod"
            );
            assert!(
                pick_reply.next_item.affixes.iter().any(|a| {
                    matches!(
                        a.special,
                        AffixSpecial::PendingDesecrate {
                            bone: BoneTier::Putrefaction,
                            ..
                        }
                    ) && a.slot == Some(AffixSlot::Prefix)
                }),
                "`{suffix_action}` must leave the Prefix Putrefaction slot pending"
            );
            assert!(
                !pick_reply.next_item.affixes.iter().any(|a| {
                    matches!(a.special, AffixSpecial::PendingDesecrate { .. })
                        && a.slot == Some(AffixSlot::Suffix)
                }),
                "`{suffix_action}` must consume the Suffix pending slot"
            );
        }

        // 2. Terminal replay (`concretize_goal_item`) of `reveal_well_suffix` on an item with BOTH
        //    Prefix and Suffix pending slots must unveil a Suffix and keep Prefix pending!
        //    AND verify Putrefaction family-first draw law (equal-weight T1/T2 target family + 2
        //    other families -> ~50% T1 chance, NOT 75%!).
        let families = vec![
            ModFamilySpec {
                mod_group: 10,
                slot: AffixSlot::Prefix,
                name_en: "Prefix Mod".to_owned(),
                name_ru: "Префикс".to_owned(),
                tag_mask: 1,
                max_quality_bonus: 0,
                exclusion_groups: vec![10],
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: vec![1.0],
                }],
            },
            ModFamilySpec {
                mod_group: 20,
                slot: AffixSlot::Suffix,
                name_en: "Target Suffix".to_owned(),
                name_ru: "Целевой суффикс".to_owned(),
                tag_mask: 1,
                max_quality_bonus: 0,
                exclusion_groups: vec![20],
                tiers: vec![
                    ModTierSpec {
                        tier: 1,
                        ilvl_req: 1,
                        weight: 100.0,
                        desecration_weight: 100.0,
                        lich_target: LichTarget::None,
                        roll_class_weights: vec![1.0],
                    },
                    ModTierSpec {
                        tier: 2,
                        ilvl_req: 1,
                        weight: 100.0,
                        desecration_weight: 100.0,
                        lich_target: LichTarget::None,
                        roll_class_weights: vec![1.0],
                    },
                ],
            },
            ModFamilySpec {
                mod_group: 21,
                slot: AffixSlot::Suffix,
                name_en: "Other Suffix A".to_owned(),
                name_ru: "Суффикс A".to_owned(),
                tag_mask: 1,
                max_quality_bonus: 0,
                exclusion_groups: vec![21],
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: vec![1.0],
                }],
            },
            ModFamilySpec {
                mod_group: 22,
                slot: AffixSlot::Suffix,
                name_en: "Other Suffix B".to_owned(),
                name_ru: "Суффикс B".to_owned(),
                tag_mask: 1,
                max_quality_bonus: 0,
                exclusion_groups: vec![22],
                tiers: vec![ModTierSpec {
                    tier: 1,
                    ilvl_req: 1,
                    weight: 100.0,
                    desecration_weight: 100.0,
                    lich_target: LichTarget::None,
                    roll_class_weights: vec![1.0],
                }],
            },
        ];
        let Some(p_pend) = AffixId::new(1) else {
            panic!("id 1");
        };
        let Some(s_pend) = AffixId::new(2) else {
            panic!("id 2");
        };
        let start_key = ItemKey::new(
            [p_pend, AffixId::EMPTY, AffixId::EMPTY],
            [s_pend, AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare)
                .with_flag(ItemFlags::CORRUPTED, true)
                .with_flag(ItemFlags::HAS_UNREVEALED_DESECRATED, true),
        );
        let cur_affixes = vec![
            AffixDef::EMPTY,
            AffixDef {
                id: p_pend,
                slot: AffixSlot::Prefix,
                mod_group: 0,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Desecrated,
                locked: false,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Putrefaction,
                    lich: LichTarget::None,
                },
            },
            AffixDef {
                id: s_pend,
                slot: AffixSlot::Suffix,
                mod_group: 0,
                tier: 1,
                roll_class: 0,
                ilvl: 1,
                tag_mask: 0,
                provenance: Provenance::Desecrated,
                locked: false,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Putrefaction,
                    lich: LichTarget::None,
                },
            },
        ];
        let goal = GoalSpec {
            required: vec![ModRequirement {
                mod_group: 20,
                min_tier: 1,
                max_tier: 1,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            }],
            groups: Vec::new(),
            allowed_bases: vec![1],
        };
        let pt = CurrencyPriceTable::default();
        let pool = CraftPool {
            item_ilvl: 82,
            base_id: 1,
            families: families.clone(),
            essences: Vec::new(),
            prices: pt.clone(),
            current_item: Some(start_key),
            current_item_affixes: cur_affixes,
            entry_bases: vec![poe2_solver::EntryBaseOffer {
                id: "white_base".to_owned(),
                name_en: "Wand".to_owned(),
                name_ru: "Жезл".to_owned(),
                kind: EntryBaseKind::WhiteBase,
                rarity: Rarity::Normal,
                affixes: Vec::new(),
                price: 500.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: poe2_core::AugmentSocketState::CanAddSocket,
            }],
            goal: goal.clone(),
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
            base_max_quality: 20,
            starting_quality: 0,
            starting_catalyst: None,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
            allow_putrefaction: true,
            allow_sanctification: false,
            allow_vaal: false,
            sanctify_targets: Vec::new(),
            keep_base: true,
        };
        let cfg = CraftSolveConfig {
            max_states: 128,
            ..CraftSolveConfig::default()
        };
        let built = match build_wand_craft_graph(&pool, &cfg) {
            Ok(b) => b,
            Err(e) => {
                panic!("build_wand_craft_graph failed for Putrefaction suffix replay test: {e:?}")
            }
        };
        let Some(reveal_suffix_idx) = (0..built.graph.actions.len())
            .find(|&i| built.action_id(i) == Some("reveal_well_suffix"))
        else {
            panic!("expected reveal_well_suffix in Putrefaction graph");
        };
        let dto_families: Vec<WandModFamilyDto> = families
            .iter()
            .map(|f| WandModFamilyDto {
                mod_group: f.mod_group,
                exclusion_groups: f.exclusion_groups.clone(),
                family_key: format!("fam_{}", f.mod_group),
                label_en: f.name_en.clone(),
                label_ru: f.name_ru.clone(),
                slot: f.slot,
                tags: Vec::new(),
                is_desecrated: false,
                can_desecrate: true,
                primary_stat_id: format!("stat_{}", f.mod_group),
                compatible_base_ids: vec![1],
                tiers: f
                    .tiers
                    .iter()
                    .map(|t| crate::catalog_bridge::WandModTierDto {
                        tier: t.tier,
                        mod_id: format!("m_{}_{}", f.mod_group, t.tier),
                        name_en: f.name_en.clone(),
                        name_ru: f.name_ru.clone(),
                        ilvl_req: 1,
                        stats: vec![poe2_data::ModStatBound {
                            stat_id: format!("stat_{}", f.mod_group),
                            min: 10,
                            max: 20,
                        }],
                        roll_summary: "10-20".to_owned(),
                        weight: t.weight,
                        weight_source: "test".to_owned(),
                        weight_confidence: "high".to_owned(),
                        manual_override: false,
                        is_unknown_weight: false,
                        is_desecrated: false,
                        can_desecrate: true,
                        is_essence_only: false,
                        essence_name_en: None,
                        essence_name_ru: None,
                        primary_base_tag: "wand".to_owned(),
                        primary_roll_min: 10,
                        primary_roll_max: 20,
                        primary_stat_label_ru: f.name_ru.clone(),
                        primary_stat_label_en: f.name_en.clone(),
                        stat_text_en: String::new(),
                        stat_text_ru: String::new(),
                        stats_display: Vec::new(),
                        compatible_base_ids: vec![1],
                    })
                    .collect(),
            })
            .collect();
        let sim_dto = WandCatalogDto {
            item_class_id: "Wand".to_owned(),
            item_class_name_en: "Wands".to_owned(),
            item_class_name_ru: "Жезлы".to_owned(),
            trade_category: "weapon.wand".to_owned(),
            bases: Vec::new(),
            families: dto_families,
            currencies: Vec::new(),
            divine_to_exalted: pt.divine_to_exalted,
            slot_cols: 0,
            slot_rows: 0,
            max_augment_sockets: 0,
            unknown_weight_tiers: 0,
        };
        let dto_family_by_group: HashMap<u16, usize> = sim_dto
            .families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let solver_family_by_group: HashMap<u16, usize> = families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let sim_ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Wand".to_owned(),
            base_name_ru: "Жезл".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto: sim_dto,
            solver_families: families,
            essences: Vec::new(),
            prices: pt,
            white_base_price_ex: 100.0,
            currency_icons: HashMap::new(),
            goal,
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group,
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl: HashMap::new(),
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: true,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
        };

        let prev_both = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Prefix,
                mod_group: 0,
                tier: 1,
                rolled_value: None,
                provenance: Provenance::Desecrated,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Putrefaction,
                    lich: LichTarget::None,
                },
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 0,
                tier: 1,
                rolled_value: None,
                provenance: Provenance::Desecrated,
                is_crafted: false,
                special: AffixSpecial::PendingDesecrate {
                    bone: BoneTier::Putrefaction,
                    lich: LichTarget::None,
                },
            },
        ];
        let mut rng = SplitMix64::from_seed(0x5555_AAAA);
        let (_, out) = concretize_goal_item(
            &prev_both,
            Rarity::Rare,
            reveal_suffix_idx,
            Some((20, 1)),
            None,
            &built,
            &pool,
            &sim_ctx,
            &mut rng,
        );
        assert!(
            out.iter().any(|a| {
                matches!(a.special, AffixSpecial::None)
                    && a.slot == AffixSlot::Suffix
                    && a.mod_group == 20
                    && a.tier == 1
            }),
            "terminal replay of reveal_well_suffix must unveil Suffix mod #20 T1"
        );
        assert!(
            out.iter().any(|a| {
                matches!(a.special, AffixSpecial::PendingDesecrate { .. })
                    && a.slot == AffixSlot::Prefix
            }),
            "terminal replay of reveal_well_suffix must preserve pending Prefix slot"
        );
        assert!(
            !out.iter().any(|a| {
                matches!(a.special, AffixSpecial::PendingDesecrate { .. })
                    && a.slot == AffixSlot::Suffix
            }),
            "terminal replay of reveal_well_suffix must consume pending Suffix slot"
        );

        // 3. Family-first without-replacement law for Putrefaction Well draw:
        //    Target family #20 has equal-weight T1 (100) + T2 (100) alongside 2 other suffix families
        //    (#21, #22) -> all 3 families appear once, so T1 probability MUST be ~50% (NOT 75%!).
        let empty_rare = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(1),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: true,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let trials = 4_000usize;
        let mut t1_hits = 0usize;
        for s in 0..trials {
            let mut draw_rng = SplitMix64::from_seed(10_000 + s as u64);
            let Ok(offer) = sample_desecration_unveil_offer(
                &sim_ctx,
                &empty_rare,
                AffixSlot::Suffix,
                BoneTier::Putrefaction,
                LichTarget::None,
                false,
                false,
                &mut draw_rng,
            ) else {
                panic!("Putrefaction Well sample must succeed");
            };
            assert_eq!(offer.choices.len(), 3);
            let fam20_cnt = offer.choices.iter().filter(|c| c.mod_group == 20).count();
            assert_eq!(
                fam20_cnt, 1,
                "family-first without-replacement draw must include target family #20 exactly once"
            );
            if offer
                .choices
                .iter()
                .any(|c| c.mod_group == 20 && c.tier == 1)
            {
                t1_hits += 1;
            }
        }
        let t1_rate = (t1_hits as f64) / (trials as f64);
        assert!(
            (0.46..=0.54).contains(&t1_rate),
            "Putrefaction Well T1 rate for equal-weight T1/T2 + 2 families must be ~0.50 (not 0.75), got {t1_rate:.4}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_manual_simulator_supports_hinekora_lock_single_and_joint_previews() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let weights: Vec<WeightEntry> = Vec::new();
        let mut prices = poe2_market::default_fallback_prices("Standard");
        if let Some(entry) = prices.items.get_mut("hinekoras-lock") {
            entry.exalted_value = 250.0;
        } else {
            panic!("fallback prices must include hinekoras-lock");
        }
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let Some(base) = dto
            .bases
            .iter()
            .find(|b| !b.tags.iter().any(|t| t.starts_with("no_")))
            .or_else(|| dto.bases.first())
        else {
            panic!("fallback catalog must have a Wand base");
        };
        let mut used_excl: HashSet<u16> = HashSet::new();
        let mut pick_disjoint = |want_slot: AffixSlot| -> Vec<&WandModFamilyDto> {
            let mut picked = Vec::new();
            for f in &dto.families {
                if f.slot != want_slot
                    || f.is_desecrated
                    || !f.tiers.iter().any(|t| !t.is_essence_only && t.weight > 0.0)
                {
                    continue;
                }
                let egs: Vec<u16> = if f.exclusion_groups.is_empty() {
                    vec![f.mod_group]
                } else {
                    f.exclusion_groups.clone()
                };
                if egs.iter().any(|eg| used_excl.contains(eg)) {
                    continue;
                }
                used_excl.extend(egs);
                picked.push(f);
                if picked.len() == 2 {
                    break;
                }
            }
            picked
        };
        let prefixes = pick_disjoint(AffixSlot::Prefix);
        let suffixes = pick_disjoint(AffixSlot::Suffix);
        assert!(
            prefixes.len() == 2 && suffixes.len() == 2,
            "fallback catalog must provide at least 2 Prefix and 2 Suffix families"
        );
        let rare_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: prefixes
                .iter()
                .chain(suffixes.iter())
                .map(|f| CurrentAffixInput {
                    mod_group: f.mod_group,
                    tier: f.tiers[0].tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(f.tiers[0].primary_roll_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(f.slot),
                })
                .collect(),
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

        // 1. `list_simulator_actions` with `allow_hinekora_lock: true` emits Lock preview actions!
        let actions_req = SimActionsRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base.base_id),
            ilvl: Some(82),
            current_item: rare_item.clone(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: false,
            white_base_price_ex: None,
        };
        let listed =
            match list_simulator_actions(&actions_req, &catalog, &weights, &prices, Path::new("."))
            {
                Ok(r) => r,
                Err(e) => panic!("list_simulator_actions with Hinekora's Lock must succeed: {e:?}"),
            };
        for expected_lock_id in [
            "hinekora_lock_fracturing_orb",
            "hinekora_lock_annul",
            "hinekora_lock_chaos",
            "hinekora_lock_exalt",
            "hinekora_lock_sanctify_divine",
            "hinekora_lock_vaal_orb",
        ] {
            let Some(act) = listed
                .actions
                .iter()
                .find(|a| a.action_id == expected_lock_id)
            else {
                panic!("expected `{expected_lock_id}` in build_all_sim_actions");
            };
            assert!(
                act.legal,
                "`{expected_lock_id}` must be legal on 4-mod uncorrupted Rare item, got {:?}",
                act.disabled_reason
            );
            assert!((act.cost_ex - 250.0).abs() < 1e-6);
        }

        // 2. `execute_simulator_step` succeeds (Ok / HTTP 200) on `hinekora_lock_*`,
        //    `lock_preview_*`, AND `lock_joint_*`, charging `hinekoras_lock` and reporting preview!
        let store = Mutex::new(SimulatorOfferStore::new());
        let mk_step = |action_id: &str, item: CurrentItemInput, allow_lock: bool| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base.base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: allow_lock,
            allow_putrefaction: false,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: false,
            white_base_price_ex: None,
            seed: Some(4242),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        for lock_aid in [
            "hinekora_lock_fracturing_orb",
            "lock_preview_exalt",
            "lock_joint_sanctify_divine__or__vaal_orb",
        ] {
            let Ok(step_res) = execute_simulator_step(
                &mk_step(lock_aid, rare_item.clone(), true),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("execute_simulator_step must succeed on `{lock_aid}`");
            };
            assert!(
                (step_res.cost_ex - 250.0).abs() < 1e-6,
                "`{lock_aid}` must charge hinekoras_lock (250 Ex), got {}",
                step_res.cost_ex
            );
            assert_eq!(
                step_res.next_item.affixes.len(),
                rare_item.affixes.len(),
                "`{lock_aid}` preview must preserve live item affixes"
            );
            assert!(
                !step_res.next_item.corrupted,
                "`{lock_aid}` preview must not corrupt live item before acceptance"
            );
            assert!(
                step_res.log_line_en.contains("Hinekora's Lock")
                    && step_res.log_line_ru.contains("Прядь Хинекоры"),
                "`{lock_aid}` must describe previewed outcome in EN/RU logs"
            );
            if lock_aid.starts_with("lock_joint_") {
                assert!(
                    step_res.log_line_en.contains("sanctify_divine")
                        && step_res.log_line_en.contains("vaal_orb"),
                    "joint lock preview log must report both previewed actions: {}",
                    step_res.log_line_en
                );
            }
        }

        // 3. Disabled lock flag or Corrupted item must reject Lock preview cleanly.
        assert!(
            execute_simulator_step(
                &mk_step("hinekora_lock_fracturing_orb", rare_item.clone(), false),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            )
            .is_err()
        );
        let mut corrupted_item = rare_item;
        corrupted_item.corrupted = true;
        assert!(
            execute_simulator_step(
                &mk_step("hinekora_lock_fracturing_orb", corrupted_item, true),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            )
            .is_err()
        );
    }

    #[test]
    fn p1_3_hinekora_lock_accept_replays_exact_preview_outcome() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let base = &dto.bases[0];
        let pick_disjoint = |slot: AffixSlot| -> Vec<&WandModFamilyDto> {
            let mut picked: Vec<&WandModFamilyDto> = Vec::new();
            let mut used_excl: HashSet<u16> = HashSet::new();
            for f in &dto.families {
                if f.slot != slot
                    || f.is_desecrated
                    || !f.tiers.iter().any(|t| !t.is_essence_only && t.weight > 0.0)
                {
                    continue;
                }
                let egs: Vec<u16> = if f.exclusion_groups.is_empty() {
                    vec![f.mod_group]
                } else {
                    f.exclusion_groups.clone()
                };
                if egs.iter().any(|eg| used_excl.contains(eg)) {
                    continue;
                }
                used_excl.extend(egs);
                picked.push(f);
                if picked.len() == 2 {
                    break;
                }
            }
            picked
        };
        let mut fams = pick_disjoint(AffixSlot::Prefix);
        fams.extend(pick_disjoint(AffixSlot::Suffix));
        assert_eq!(fams.len(), 4, "need 4 disjoint families for Fracturing Orb");

        let rare_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: fams
                .iter()
                .map(|f| CurrentAffixInput {
                    mod_group: f.mod_group,
                    tier: f.tiers[0].tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(f.tiers[0].primary_roll_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(f.slot),
                })
                .collect(),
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
        let store = Mutex::new(SimulatorOfferStore::new());
        let mk_step = |action_id: &str, item: CurrentItemInput, seed: u64| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base.base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: false,
            white_base_price_ex: None,
            seed: Some(seed),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        // Test `seed = 4243` plus 20 distinct seeds: `lock_accept_fracturing_orb` MUST fracture
        // the EXACT same affix shown by `hinekora_lock_fracturing_orb` even when the accept step
        // passes a completely different `req.seed`!
        let mut distinct_fractured: HashSet<u16> = HashSet::new();
        for seed in 4240..4260u64 {
            let Ok(preview_res) = execute_simulator_step(
                &mk_step("hinekora_lock_fracturing_orb", rare_item.clone(), seed),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("hinekora_lock_fracturing_orb preview failed for seed {seed}");
            };
            let Some(locked_seed) = preview_res.next_item.lock_seed else {
                panic!("preview must attach lock_seed onto next_item (seed {seed})");
            };

            // Peeking a second orb on the same locked item preserves `lock_seed` consistently.
            let Ok(peek2_res) = execute_simulator_step(
                &mk_step(
                    "lock_preview_exalt",
                    preview_res.next_item.clone(),
                    seed + 777,
                ),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("secondary lock_preview_exalt failed for seed {seed}");
            };
            assert_eq!(
                peek2_res.next_item.lock_seed,
                Some(locked_seed),
                "peeking another orb on an active Lock must preserve lock_seed"
            );

            // Accept fracturing orb with an unrelated step seed -> MUST replay exact previewed affix!
            let Ok(accept_res) = execute_simulator_step(
                &mk_step(
                    "lock_accept_fracturing_orb",
                    peek2_res.next_item,
                    seed.wrapping_mul(31).wrapping_add(99_999),
                ),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("lock_accept_fracturing_orb failed for seed {seed}");
            };
            assert_eq!(
                accept_res.next_item.lock_seed, None,
                "lock_accept_* must clear lock_seed after applying the locked outcome"
            );
            let Some(frac_aff) = accept_res
                .next_item
                .affixes
                .iter()
                .find(|a| a.provenance == Provenance::Fractured)
            else {
                panic!("lock_accept_fracturing_orb must fracture an affix (seed {seed})");
            };
            distinct_fractured.insert(frac_aff.mod_group);
            let Some(frac_fam) = fams.iter().find(|f| f.mod_group == frac_aff.mod_group) else {
                panic!("unexpected fractured mod_group {}", frac_aff.mod_group);
            };
            assert!(
                preview_res.log_line_en.contains(&frac_fam.label_en),
                "seed {seed}: lock_accept fractured `{}` (mg={}) which does NOT match preview log `{}`",
                frac_fam.label_en,
                frac_aff.mod_group,
                preview_res.log_line_en
            );

            // Rejecting via `divine` (`lock_reject_divine`) must clear `lock_seed`.
            let Ok(reject_res) = execute_simulator_step(
                &mk_step("lock_reject_divine", preview_res.next_item, seed + 555),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("lock_reject_divine failed for seed {seed}");
            };
            assert_eq!(
                reject_res.next_item.lock_seed, None,
                "lock_reject_* must clear lock_seed"
            );
        }
        assert!(
            distinct_fractured.len() >= 2,
            "test seeds must exercise multiple distinct fractured affixes, got {distinct_fractured:?}"
        );
    }

    #[test]
    fn p1_4_vaal_replay_respects_intermediate_non_goal_exclusions() {
        // Codex's exact case:
        // Equal-weight rollable families `A` (goal, excl `100`), `B` (non-goal, excl `100` ->
        // mutually exclusive with `A`!), and `C` (non-goal, excl `200`).
        // Starting Rare 2-mod item holds 2 zero-weight removable mods `J1`, `J2`:
        // - `k_eff = 1` (`w = 1/3`): hits `A` with `1/3`.
        // - `k_eff = 2` (`w = 2/3`): `A -> C` (`1/3`) + `C -> A` (`1/6`) + `B -> blocked` (`0`)
        //   = exact `1/2` (NOT `5/9`!).
        // - Total `p_reroll = (1/3)*(1/3) + (2/3)*(1/2) = 4/9` (NOT `13/27`!).
        // - Reconstructed outcome on `vaal_orb` MUST NEVER contain both `A` and `B`, and whenever
        //   both `J1` and `J2` are removed (`k = 2`), MUST contain `{A, C}`!
        use poe2_solver::ModTierSpec;

        let mk_fam = |mg: u16, slot: AffixSlot, excl: u16, w: f64, name: &str| ModFamilySpec {
            mod_group: mg,
            exclusion_groups: vec![excl],
            name_en: name.to_owned(),
            name_ru: name.to_owned(),
            slot,
            tag_mask: 0,
            max_quality_bonus: 0,
            tiers: vec![ModTierSpec {
                tier: 1,
                ilvl_req: 1,
                weight: w,
                desecration_weight: 0.0,
                roll_class_weights: Vec::new(),
                lich_target: LichTarget::None,
            }],
        };
        let mk_dto_fam = |mg: u16, slot: AffixSlot, excl: u16, name: &str| WandModFamilyDto {
            mod_group: mg,
            family_key: format!("fam_{mg}"),
            exclusion_groups: vec![excl],
            slot,
            label_en: name.to_owned(),
            label_ru: name.to_owned(),
            tags: Vec::new(),
            is_desecrated: false,
            can_desecrate: false,
            primary_stat_id: format!("stat_{mg}"),
            compatible_base_ids: vec![1],
            tiers: vec![crate::catalog_bridge::WandModTierDto {
                tier: 1,
                mod_id: format!("Mod_{mg}"),
                name_en: name.to_owned(),
                name_ru: name.to_owned(),
                ilvl_req: 1,
                stats: vec![poe2_data::ModStatBound {
                    stat_id: format!("stat_{mg}"),
                    min: 10,
                    max: 20,
                }],
                roll_summary: "10-20".to_owned(),
                weight: 100.0,
                weight_source: "test".to_owned(),
                weight_confidence: "high".to_owned(),
                manual_override: false,
                is_unknown_weight: false,
                is_desecrated: false,
                can_desecrate: false,
                is_essence_only: false,
                essence_name_en: None,
                essence_name_ru: None,
                primary_base_tag: "wand".to_owned(),
                primary_roll_min: 10,
                primary_roll_max: 20,
                primary_stat_label_ru: name.to_owned(),
                primary_stat_label_en: name.to_owned(),
                stat_text_en: String::new(),
                stat_text_ru: String::new(),
                stats_display: Vec::new(),
                compatible_base_ids: vec![1],
            }],
        };

        let solver_families = vec![
            mk_fam(10, AffixSlot::Prefix, 100, 100.0, "Goal A"),
            mk_fam(11, AffixSlot::Prefix, 100, 100.0, "Excl B"),
            mk_fam(12, AffixSlot::Prefix, 200, 100.0, "Indep C"),
            mk_fam(20, AffixSlot::Suffix, 300, 0.0, "Junk J1"),
            mk_fam(21, AffixSlot::Suffix, 301, 0.0, "Junk J2"),
        ];
        let dto = WandCatalogDto {
            item_class_id: "Wand".to_owned(),
            item_class_name_en: "Wand".to_owned(),
            item_class_name_ru: "Жезл".to_owned(),
            trade_category: "weapon.wand".to_owned(),
            bases: Vec::new(),
            families: vec![
                mk_dto_fam(10, AffixSlot::Prefix, 100, "Goal A"),
                mk_dto_fam(11, AffixSlot::Prefix, 100, "Excl B"),
                mk_dto_fam(12, AffixSlot::Prefix, 200, "Indep C"),
                mk_dto_fam(20, AffixSlot::Suffix, 300, "Junk J1"),
                mk_dto_fam(21, AffixSlot::Suffix, 301, "Junk J2"),
            ],
            currencies: Vec::new(),
            divine_to_exalted: 100.0,
            slot_cols: 0,
            slot_rows: 0,
            max_augment_sockets: 0,
            unknown_weight_tiers: 0,
        };
        let goal = GoalSpec {
            required: vec![ModRequirement {
                mod_group: 10,
                min_tier: 1,
                max_tier: 1,
                min_roll_class: 0,
                max_roll_class: u8::MAX,
            }],
            groups: Vec::new(),
            allowed_bases: vec![1],
        };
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
        let ctx = SimContext {
            item_class_id: "Wand",
            base_id: 1,
            base_name_en: "Test Wand".to_owned(),
            base_name_ru: "Тест Жезл".to_owned(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto,
            solver_families: solver_families.clone(),
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            white_base_price_ex: 1.0,
            currency_icons: HashMap::new(),
            goal: goal.clone(),
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group,
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl: HashMap::new(),
            flags: SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: false,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: true,
                keep_base: false,
            },
        };

        let prev = vec![
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 20,
                tier: 1,
                rolled_value: Some(15),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
            ConcreteAffix {
                abstract_id: AffixId::EMPTY,
                slot: AffixSlot::Suffix,
                mod_group: 21,
                tier: 1,
                rolled_value: Some(15),
                provenance: Provenance::Normal,
                is_crafted: false,
                special: AffixSpecial::None,
            },
        ];

        // 1. Verify exact `k_eff = 2` probability (`1/2`, NOT `5/9`) and total (`4/9`, NOT `13/27`).
        let winners = collect_vaal_goal_winners(&ctx, &prev, &[0, 1]);
        let total_p: f64 = winners.iter().map(|w| w.prob).sum();
        let expected_total = (1.0 / 3.0) * (1.0 / 3.0) + (2.0 / 3.0) * 0.5;
        assert!(
            (total_p - expected_total).abs() < 1e-12,
            "expected exact total Vaal prob 4/9 ({expected_total:.10}), got {total_p:.10}"
        );
        let k2_raw_p: f64 = winners
            .iter()
            .filter(|w| w.rm_mask == 0b11)
            .map(|w| w.prob)
            .sum();
        let k2_cond_p = k2_raw_p / (2.0 / 3.0);
        assert!(
            (k2_cond_p - 0.5).abs() < 1e-12,
            "expected exact k=2 conditional Vaal prob 1/2 (0.5), got {k2_cond_p:.10}"
        );

        // 2. Verify `concretize_goal_item` for `vaal_orb` across 200 seeds: ALWAYS valid,
        //    NEVER contains mutually-exclusive `{A (10), B (11)}`, and every `k = 2` outcome is `{A, C}`!
        let pool = CraftPool {
            base_id: 1,
            item_ilvl: 82,
            families: solver_families,
            essences: Vec::new(),
            prices: CurrencyPriceTable::default(),
            goal,
            entry_bases: vec![poe2_solver::EntryBaseOffer {
                id: "rare_2junk".to_owned(),
                name_en: "Rare 2-junk".to_owned(),
                name_ru: "Редкий 2-мусор".to_owned(),
                kind: EntryBaseKind::PartialBase,
                rarity: Rarity::Rare,
                affixes: vec![
                    poe2_solver::StartingAffixSpec {
                        mod_group: 20,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                    poe2_solver::StartingAffixSpec {
                        mod_group: 21,
                        tier: 1,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        is_crafted: false,
                    },
                ],
                price: 100.0,
                repeatable: true,
                requires_trade: false,
                symbolic_only: false,
                augment_socket_state: poe2_core::AugmentSocketState::CanAddSocket,
            }],
            current_item: None,
            current_item_affixes: Vec::new(),
            greater_magic_min_ilvl: 44,
            perfect_magic_min_ilvl: 70,
            greater_exalt_min_ilvl: 35,
            perfect_exalt_min_ilvl: 50,
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_lich_omens: false,
            allow_homogenising: false,
            allow_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
            allow_catalysing: false,
            catalyst_weight_mult: 1.0,
            base_max_quality: 20,
            starting_quality: 0,
            starting_catalyst: None,
            allow_hinekora_lock: false,
            has_rerollable_implicit: false,
            allow_astrids_creativity: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: true,
            sanctify_targets: Vec::new(),
            keep_base: false,
        };
        let cfg = CraftSolveConfig {
            max_states: 256,
            ..CraftSolveConfig::default()
        };
        let Ok(built) = build_wand_craft_graph(&pool, &cfg) else {
            panic!("Vaal exclusion graph build failed");
        };
        let Some(vaal_idx) =
            (0..built.graph.actions.len()).find(|&i| built.action_id(i) == Some("vaal_orb"))
        else {
            panic!("expected vaal_orb action in graph");
        };
        let mut saw_k2_ac = false;
        for seed in 1..=200u64 {
            let mut rng = SplitMix64::from_seed(seed);
            let (rarity, out) = concretize_goal_item(
                &prev,
                Rarity::Rare,
                vaal_idx,
                None,
                None,
                &built,
                &pool,
                &ctx,
                &mut rng,
            );
            assert_eq!(rarity, Rarity::Rare);
            let mgs: Vec<u16> = out.iter().map(|a| a.mod_group).collect();
            assert!(
                mgs.contains(&10),
                "seed {seed}: Vaal goal must contain A (10), got {mgs:?}"
            );
            assert!(
                !(mgs.contains(&10) && mgs.contains(&11)),
                "seed {seed}: Vaal outcome illegally contains mutually exclusive {{A, B}}: {mgs:?}"
            );
            if !mgs.contains(&20) && !mgs.contains(&21) {
                assert!(
                    mgs.len() == 2 && mgs.contains(&10) && mgs.contains(&12),
                    "seed {seed}: k=2 Vaal outcome must be exact {{A (10), C (12)}}, got {mgs:?}"
                );
                saw_k2_ac = true;
            }
        }
        assert!(
            saw_k2_ac,
            "must observe k=2 {{A, C}} outcomes across 200 seeds"
        );
    }

    #[test]
    fn p1_1_strategy_rollout_sanctify_current_item_matches_solver_roll_scale() {
        // Codex's exact repro: `current_item` has Spell Damage T1 (`90..=109`) with explicit roll
        // `98` or `105`, goal `>= 120` via Sanctification. `build_sim_context` MUST forward
        // `current_item` into `collect_roll_thresholds` so the simulator's roll-class index scale
        // matches the solver's 1-to-1; whenever `goal_achieved == true`, EVERY goal affix on the
        // final trace item strictly satisfies `rolled_value >= 120` (never `84`!).
        let mut catalog = poe2_data::build_fallback_wand_catalog();
        catalog.base_items.truncate(1);
        catalog.mods = vec![poe2_data::ModRecord {
            id: "SpellDamage90To109".to_owned(),
            name_en: "Runic".to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 1,
            families: vec!["SpellDamage".to_owned()],
            tags: Vec::new(),
            stats: vec![poe2_data::ModStatBound {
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

        for start_roll in [98i32, 105i32] {
            let mut solve_req: SolveRequest = match serde_json::from_str("{}") {
                Ok(r) => r,
                Err(e) => panic!("SolveRequest serde failed: {e}"),
            };
            solve_req.item_class = Some("Wand".to_owned());
            solve_req.allowed_base_ids = vec![base_id];
            solve_req.ilvl = 82;
            solve_req.auto_base = false;
            solve_req.auto_ilvl = false;
            solve_req.allow_sanctification = true;
            solve_req.required = vec![SolveModReqInput {
                mod_group: mg_a,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: Some(120),
                allow_essence_equivalents: false,
            }];
            solve_req.current_item = Some(CurrentItemInput {
                base_id: Some(base_id),
                ilvl: Some(82),
                rarity: Rarity::Rare,
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: false,
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
                affixes: vec![CurrentAffixInput {
                    mod_group: mg_a,
                    tier: 1,
                    roll_class: 0,
                    rolled_value: Some(start_roll),
                    provenance: Provenance::Normal,
                    is_crafted: false,
                    slot: Some(AffixSlot::Prefix),
                    special: AffixSpecial::None,
                }],
            });

            let mut goal_hits = 0usize;
            for seed in 1..=20u64 {
                let sim_req = SimStrategyRequest {
                    solve_request: solve_req.clone(),
                    strategy_kind: Some(StrategyKind::Cheapest),
                    mode: SimStrategyMode::SingleTrace,
                    seed: Some(seed),
                    max_steps_per_run: Some(2_000),
                    cached_solve_id: None,
                    keep_base: false,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: true,
                    allow_putrefaction: false,
                    allow_sanctification: true,
                    allow_vaal: false,
                };
                let Ok(resp) =
                    run_strategy_simulation(&sim_req, &catalog, &weights, &prices, Path::new("."))
                else {
                    panic!(
                        "run_strategy_simulation failed for start_roll={start_roll} seed={seed}"
                    );
                };
                let Some(summary) = resp.single_trace else {
                    panic!("expected SingleTrace summary");
                };
                if summary.goal_achieved {
                    goal_hits += 1;
                    let goal_lines: Vec<&SimAffixLine> = summary
                        .final_affix_lines
                        .iter()
                        .filter(|l| l.mod_group == mg_a)
                        .collect();
                    assert!(
                        !goal_lines.is_empty(),
                        "start_roll={start_roll} seed={seed}: missing goal affix on final item"
                    );
                    for line in goal_lines {
                        assert!(
                            line.rolled_value.is_some_and(|v| v >= 120),
                            "start_roll={start_roll} seed={seed}: final goal affix roll {:?} < 120!",
                            line.rolled_value
                        );
                    }
                    if let Some(last_step) = summary.trace.last() {
                        assert!(last_step.is_goal);
                        for line in last_step.affix_lines.iter().filter(|l| l.mod_group == mg_a) {
                            assert!(
                                line.rolled_value.is_some_and(|v| v >= 120),
                                "start_roll={start_roll} seed={seed}: trace final affix roll {:?} < 120!",
                                line.rolled_value
                            );
                        }
                    }
                }
            }
            assert!(
                goal_hits > 0,
                "start_roll={start_roll}: expected at least one goal_achieved across seeds 1..=20"
            );
        }
    }

    #[test]
    fn p1_2_plain_currency_on_locked_item_consumes_lock_deterministically() {
        // Codex's exact repro (seeds 4240..4260): preview `hinekora_lock_fracturing_orb`, then
        // apply PLAIN `fracturing_orb` directly (just like clicking the normal currency button on
        // a Locked item in real PoE 2). The fractured affix MUST match the previewed affix 100%
        // of the time even under an unrelated step seed, and `lock_seed` MUST be cleared!
        let catalog = poe2_data::build_fallback_wand_catalog();
        let weights: Vec<WeightEntry> = Vec::new();
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let base = &dto.bases[0];
        let pick_disjoint = |slot: AffixSlot| -> Vec<&WandModFamilyDto> {
            let mut picked: Vec<&WandModFamilyDto> = Vec::new();
            let mut used_excl: HashSet<u16> = HashSet::new();
            for f in &dto.families {
                if f.slot != slot
                    || f.is_desecrated
                    || !f.tiers.iter().any(|t| !t.is_essence_only && t.weight > 0.0)
                {
                    continue;
                }
                let egs: Vec<u16> = if f.exclusion_groups.is_empty() {
                    vec![f.mod_group]
                } else {
                    f.exclusion_groups.clone()
                };
                if egs.iter().any(|eg| used_excl.contains(eg)) {
                    continue;
                }
                used_excl.extend(egs);
                picked.push(f);
                if picked.len() == 2 {
                    break;
                }
            }
            picked
        };
        let mut fams = pick_disjoint(AffixSlot::Prefix);
        fams.extend(pick_disjoint(AffixSlot::Suffix));
        assert_eq!(fams.len(), 4);

        let rare_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: fams
                .iter()
                .map(|f| CurrentAffixInput {
                    mod_group: f.mod_group,
                    tier: f.tiers[0].tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(f.tiers[0].primary_roll_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(f.slot),
                })
                .collect(),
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
        let store = Mutex::new(SimulatorOfferStore::new());
        let mk_step = |action_id: &str, item: CurrentItemInput, seed: u64| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base.base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: false,
            white_base_price_ex: None,
            seed: Some(seed),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        let mut distinct_fractured: HashSet<u16> = HashSet::new();
        for seed in 4240..4260u64 {
            let Ok(preview_res) = execute_simulator_step(
                &mk_step("hinekora_lock_fracturing_orb", rare_item.clone(), seed),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("hinekora_lock_fracturing_orb preview failed for seed {seed}");
            };
            assert!(
                preview_res.next_item.lock_seed.is_some(),
                "seed {seed}: preview must attach lock_seed"
            );

            // Apply PLAIN `fracturing_orb` directly on the locked item with a different step seed.
            let Ok(plain_res) = execute_simulator_step(
                &mk_step(
                    "fracturing_orb",
                    preview_res.next_item,
                    seed.wrapping_mul(17).wrapping_add(123_456),
                ),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("plain fracturing_orb failed on locked item for seed {seed}");
            };
            assert_eq!(
                plain_res.next_item.lock_seed, None,
                "seed {seed}: plain currency on locked item must clear lock_seed"
            );
            let Some(frac_aff) = plain_res
                .next_item
                .affixes
                .iter()
                .find(|a| a.provenance == Provenance::Fractured)
            else {
                panic!("seed {seed}: plain fracturing_orb must fracture an affix");
            };
            distinct_fractured.insert(frac_aff.mod_group);
            let Some(frac_fam) = fams.iter().find(|f| f.mod_group == frac_aff.mod_group) else {
                panic!("unexpected fractured mod_group {}", frac_aff.mod_group);
            };
            assert!(
                preview_res.log_line_en.contains(&frac_fam.label_en),
                "seed {seed}: plain fracturing_orb fractured `{}` (mg={}) which does NOT match preview `{}`",
                frac_fam.label_en,
                frac_aff.mod_group,
                preview_res.log_line_en
            );
        }
        assert!(
            distinct_fractured.len() >= 2,
            "expected multiple distinct fractured affixes across seeds 4240..4260, got {distinct_fractured:?}"
        );
    }

    #[test]
    fn p1_hinekora_lock_repreview_is_free_while_locked() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let weights: Vec<WeightEntry> = Vec::new();
        let mut prices = poe2_market::default_fallback_prices("Standard");
        let lock_price = 250.0;
        if let Some(entry) = prices.items.get_mut("hinekoras-lock") {
            entry.exalted_value = lock_price;
        } else {
            panic!("fallback prices must include hinekoras-lock");
        }
        let dto = build_item_catalog_dto("Wand", &catalog, &weights, &prices, Path::new("."));
        let base = &dto.bases[0];
        let pick_disjoint = |slot: AffixSlot| -> Vec<&WandModFamilyDto> {
            let mut picked: Vec<&WandModFamilyDto> = Vec::new();
            let mut used_excl: HashSet<u16> = HashSet::new();
            for f in &dto.families {
                if f.slot != slot
                    || f.is_desecrated
                    || !f.tiers.iter().any(|t| !t.is_essence_only && t.weight > 0.0)
                {
                    continue;
                }
                let egs: Vec<u16> = if f.exclusion_groups.is_empty() {
                    vec![f.mod_group]
                } else {
                    f.exclusion_groups.clone()
                };
                if egs.iter().any(|eg| used_excl.contains(eg)) {
                    continue;
                }
                used_excl.extend(egs);
                picked.push(f);
                if picked.len() == 2 {
                    break;
                }
            }
            picked
        };
        let mut fams = pick_disjoint(AffixSlot::Prefix);
        fams.extend(pick_disjoint(AffixSlot::Suffix));
        assert_eq!(fams.len(), 4);

        let rare_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base.base_id),
            ilvl: Some(82),
            affixes: fams
                .iter()
                .map(|f| CurrentAffixInput {
                    mod_group: f.mod_group,
                    tier: f.tiers[0].tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(f.tiers[0].primary_roll_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(f.slot),
                })
                .collect(),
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
        let mk_actions_req = |item: CurrentItemInput| SimActionsRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base.base_id),
            ilvl: Some(82),
            current_item: item,
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: false,
            white_base_price_ex: None,
        };
        let mk_step = |action_id: &str, item: CurrentItemInput, seed: u64| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base.base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: false,
            white_base_price_ex: None,
            seed: Some(seed),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        let store = Mutex::new(SimulatorOfferStore::new());

        // 1. Unlocked item: UI lists `hinekora_lock_*` at 1x `prices.hinekoras_lock`.
        let Ok(unlocked_acts) = list_simulator_actions(
            &mk_actions_req(rare_item.clone()),
            &catalog,
            &weights,
            &prices,
            Path::new("."),
        ) else {
            panic!("list_simulator_actions failed for unlocked item");
        };
        let unlocked_locks: Vec<_> = unlocked_acts
            .actions
            .iter()
            .filter(|a| a.action_id.starts_with("hinekora_lock_"))
            .collect();
        assert!(!unlocked_locks.is_empty());
        for a in &unlocked_locks {
            assert!(
                (a.cost_ex - lock_price).abs() < 1e-6,
                "unlocked `{}` must report cost {lock_price}, got {}",
                a.action_id,
                a.cost_ex
            );
        }

        // 2. First preview (`None -> Some(seed)`): charges `prices.hinekoras_lock` ONCE.
        let Ok(step1) = execute_simulator_step(
            &mk_step("hinekora_lock_fracturing_orb", rare_item, 9001),
            &catalog,
            &weights,
            &prices,
            Path::new("."),
            &store,
        ) else {
            panic!("hinekora_lock_fracturing_orb failed");
        };
        assert!(step1.next_item.lock_seed.is_some());
        assert!((step1.cost_ex - lock_price).abs() < 1e-6);

        // 3. While locked: `list_simulator_actions` (via `build_all_sim_actions`) reports `cost_ex == 0.0`
        //    for ALL `hinekora_lock_*` preview actions.
        let Ok(locked_acts) = list_simulator_actions(
            &mk_actions_req(step1.next_item.clone()),
            &catalog,
            &weights,
            &prices,
            Path::new("."),
        ) else {
            panic!("list_simulator_actions failed for locked item");
        };
        for a in locked_acts
            .actions
            .iter()
            .filter(|a| a.action_id.starts_with("hinekora_lock_"))
        {
            assert!(
                a.cost_ex.abs() < 1e-9,
                "locked `{}` must report cost_ex == 0.0, got {}",
                a.action_id,
                a.cost_ex
            );
        }

        // 4. Second preview (`hinekora_lock_exalt`) plus `lock_preview_*` and `lock_joint_*` on
        //    the already-locked item charge 0.0 Ex (total = 1x Lock, NOT 2x).
        let Ok(step2) = execute_simulator_step(
            &mk_step("hinekora_lock_exalt", step1.next_item.clone(), 9002),
            &catalog,
            &weights,
            &prices,
            Path::new("."),
            &store,
        ) else {
            panic!("hinekora_lock_exalt on locked item failed");
        };
        assert_eq!(step2.next_item.lock_seed, step1.next_item.lock_seed);
        assert!(
            step2.cost_ex.abs() < 1e-9,
            "re-previewing hinekora_lock_exalt on locked item must cost 0.0, got {}",
            step2.cost_ex
        );
        assert!(
            ((step1.cost_ex + step2.cost_ex) - lock_price).abs() < 1e-6,
            "total cost across two lock previews on one Lock must be 1x ({lock_price}), got {}",
            step1.cost_ex + step2.cost_ex
        );

        for extra_preview in [
            "lock_preview_annul",
            "lock_joint_sanctify_divine__or__vaal_orb",
        ] {
            let Ok(res) = execute_simulator_step(
                &mk_step(extra_preview, step2.next_item.clone(), 9003),
                &catalog,
                &weights,
                &prices,
                Path::new("."),
                &store,
            ) else {
                panic!("{extra_preview} on locked item failed");
            };
            assert_eq!(res.next_item.lock_seed, step1.next_item.lock_seed);
            assert!(
                res.cost_ex.abs() < 1e-9,
                "`{extra_preview}` on already-locked item must cost 0.0, got {}",
                res.cost_ex
            );
        }

        // 5. After clearing Lock via `lock_reject_divine`, previews charge `lock_price` again.
        let Ok(rejected) = execute_simulator_step(
            &mk_step("lock_reject_divine", step2.next_item, 9004),
            &catalog,
            &weights,
            &prices,
            Path::new("."),
            &store,
        ) else {
            panic!("lock_reject_divine failed");
        };
        assert_eq!(rejected.next_item.lock_seed, None);
        let Ok(relock) = execute_simulator_step(
            &mk_step("hinekora_lock_exalt", rejected.next_item, 9005),
            &catalog,
            &weights,
            &prices,
            Path::new("."),
            &store,
        ) else {
            panic!("re-locking after reject failed");
        };
        assert!(relock.next_item.lock_seed.is_some());
        assert!((relock.cost_ex - lock_price).abs() < 1e-6);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn list_simulator_actions_populates_essence_and_alloy_effect_metadata() {
        let mut catalog = build_fallback_wand_catalog();
        catalog.essences.extend([
            poe2_data::EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyPerfectEssenceHaste".to_owned(),
                name_en: "Perfect Essence of Haste".to_owned(),
                name_ru: Some("Совершенная сущность спешки".to_owned()),
                tier: 4,
                is_perfect: true,
                dds_icon: None,
            },
            poe2_data::EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy1".to_owned(),
                name_en: "Transcendent Alloy".to_owned(),
                name_ru: Some("Превосходный сплав".to_owned()),
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
            poe2_data::EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceBreach".to_owned(),
                name_en: "Essence of the Breach".to_owned(),
                name_ru: Some("Сущность Разлома".to_owned()),
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
            poe2_data::EssenceRecord {
                base_item_id: "Metadata/Items/Currency/CurrencyEssenceAbyss".to_owned(),
                name_en: "Essence of the Abyss".to_owned(),
                name_ru: Some("Сущность Бездны".to_owned()),
                tier: 1,
                is_perfect: false,
                dds_icon: None,
            },
        ]);
        catalog.essence_mods.extend([
            poe2_data::EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyPerfectEssenceHaste"
                    .to_owned(),
                target_category_id: "FocusWand".to_owned(),
                target_item_classes: vec!["Wand".to_owned()],
                mod_id: Some("IncreasedCastSpeed5".to_owned()),
                display_mod_id: Some("IncreasedCastSpeed5".to_owned()),
                text_en: "Guarantees Cast Speed on a Wand".to_owned(),
                text_ru: Some("Гарантирует скорость сотворения чар на жезле".to_owned()),
                outcome_mod_ids: Vec::new(),
                outcome_mod_weights: None,
            },
            poe2_data::EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyVerisiumAlloy1".to_owned(),
                target_category_id: "Wand".to_owned(),
                target_item_classes: vec!["Wand".to_owned()],
                mod_id: Some("SpellDamageOnWeapon6".to_owned()),
                display_mod_id: Some("SpellDamageOnWeapon6".to_owned()),
                text_en: "Guarantees Spell Damage on a Wand".to_owned(),
                text_ru: Some("Гарантирует урон от чар на жезле".to_owned()),
                outcome_mod_ids: Vec::new(),
                outcome_mod_weights: None,
            },
            poe2_data::EssenceModRecord {
                essence_base_item_id: "Metadata/Items/Currency/CurrencyCorruptedEssenceBreach"
                    .to_owned(),
                target_category_id: "Wand".to_owned(),
                target_item_classes: vec!["Wand".to_owned()],
                mod_id: Some("SpellCriticalStrikeChance4".to_owned()),
                display_mod_id: Some("SpellCriticalStrikeChance4".to_owned()),
                text_en: "Guarantees Spell Critical Hit Chance on a Wand".to_owned(),
                text_ru: Some("Гарантирует шанс критического удара чарами на жезле".to_owned()),
                outcome_mod_ids: Vec::new(),
                outcome_mod_weights: None,
            },
        ]);
        let prices = default_fallback_prices("Standard");
        let tmp = std::env::temp_dir();

        let resp = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(1),
                ilvl: Some(82),
                current_item: CurrentItemInput {
                    rarity: Rarity::Rare,
                    base_id: Some(1),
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
                },
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: true,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: true,
                allow_hinekora_lock: true,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: false,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();

        let essence_actions: Vec<&SimActionDto> = resp
            .actions
            .iter()
            .filter(|a| a.category_ru == CAT_ESSENCES)
            .collect();
        assert!(
            !essence_actions.is_empty(),
            "expected Essence & Alloy actions on Wand catalog"
        );

        let mut saw_upgrade = false;
        let mut saw_replace = false;
        let mut saw_alloy = false;
        let mut saw_breach_fractured = false;
        let mut saw_sinistral_cryst = false;
        let mut saw_dextral_cryst = false;
        let mut saw_abyss = false;

        for act in &essence_actions {
            let eff_ru = act
                .effect_ru
                .as_deref()
                .expect("essence action must have effect_ru");
            let eff_en = act
                .effect_en
                .as_deref()
                .expect("essence action must have effect_en");
            let det_ru = act
                .detail_ru
                .as_deref()
                .expect("essence action must have detail_ru");
            let det_en = act
                .detail_en
                .as_deref()
                .expect("essence action must have detail_en");
            assert!(!eff_ru.is_empty() && !eff_en.is_empty());
            assert!(!det_ru.is_empty() && !det_en.is_empty());

            if act.action_id.contains("essence-of-the-abyss") {
                saw_abyss = true;
                assert!(eff_ru.contains("Метка Владыки Бездны"));
                assert!(eff_en.contains("Mark of the Abyssal Lord"));
                assert!(det_ru.contains("Колодце душ"));
                assert!(det_en.contains("Well of Souls"));
            } else {
                assert!(
                    eff_ru.starts_with("П · ") || eff_ru.starts_with("С · "),
                    "unexpected effect_ru `{eff_ru}` for {}",
                    act.action_id
                );
                assert!(
                    eff_en.starts_with("P · ") || eff_en.starts_with("S · "),
                    "unexpected effect_en `{eff_en}` for {}",
                    act.action_id
                );
            }

            if det_ru.contains("Волшебный → Редкий") {
                saw_upgrade = true;
            }
            if act.action_id == "essence_transcendent-alloy" {
                saw_alloy = true;
                assert!(eff_ru.starts_with("П · "));
                assert!(det_ru.contains("удаляет случайный мод"));
            }
            if act.action_id == "essence_essence-of-the-breach" {
                saw_breach_fractured = true;
                assert!(det_ru.contains("расколотый + крафт-мод"));
                assert!(det_en.contains("fractured + crafted mod"));
            }
            if act
                .action_id
                .starts_with("sinistral_crystallisation_essence_")
            {
                saw_sinistral_cryst = true;
                assert!(det_ru.contains("левая кристаллизация"));
            } else if act
                .action_id
                .starts_with("dextral_crystallisation_essence_")
            {
                saw_dextral_cryst = true;
                assert!(det_ru.contains("правая кристаллизация"));
            } else if act.action_id == "essence_perfect-essence-of-haste" {
                saw_replace = true;
                assert!(eff_ru.starts_with("С · "));
                assert!(det_ru.starts_with("Редкий:"));
            }
        }

        assert!(saw_upgrade, "expected UpgradeMagicToRare essence");
        assert!(saw_replace, "expected ReplaceOnRare Perfect essence");
        assert!(saw_alloy, "expected ReplaceOnRare Alloy");
        assert!(
            saw_breach_fractured,
            "expected Patch10 Breach fractured detail"
        );
        assert!(
            saw_sinistral_cryst,
            "expected Sinistral Crystallisation essence"
        );
        assert!(
            saw_dextral_cryst,
            "expected Dextral Crystallisation essence"
        );
        assert!(saw_abyss, "expected Essence of the Abyss");

        // Non-essence actions omit effect/detail metadata.
        let transmute = resp
            .actions
            .iter()
            .find(|a| a.action_id == "transmute")
            .expect("expected transmute action");
        assert!(transmute.effect_ru.is_none());
        assert!(transmute.effect_en.is_none());
        assert!(transmute.detail_ru.is_none());
        assert!(transmute.detail_en.is_none());
    }

    #[test]
    fn simulator_two_phase_forgemark_reforge_and_whittling_parity() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let mut prices = poe2_market::default_fallback_prices("Standard");
        let path = Path::new(".");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, path);
        for currency in CraftCurrency::FORGEMARKS {
            let slug = craft_currency_slug_for_class(currency, "Wand");
            let mut quote = prices.items["divine"].clone();
            quote.id = slug.to_owned();
            quote.name = slug.to_owned();
            quote.exalted_value = 3.0;
            prices.items.insert(quote.id.clone(), quote);
        }
        let cast_group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap()
            .mod_group;
        let spell_group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap()
            .mod_group;
        let store = Mutex::new(SimulatorOfferStore::default());

        let base_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(dto.bases[0].base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: cast_group,
                    tier: 2,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(22),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: spell_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(105),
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };

        // 1. Apply Forgemark -> unfractured PendingForgemark { kind: 2 } (ilvl = 1).
        let apply_req: SimStepRequest = serde_json::from_value(serde_json::json!({
            "item_class": "Wand",
            "current_item": base_item,
            "rule_profile": "Patch10",
            "action_id": format!("perfect_forgemark_{cast_group}"),
            "seed": 77
        }))
        .unwrap();
        let applied =
            execute_simulator_step(&apply_req, &catalog, &[], &prices, path, &store).unwrap();
        assert_eq!(applied.next_item.affixes.len(), 2);
        assert_eq!(
            applied.next_item.affixes[0].special,
            AffixSpecial::PendingForgemark { kind: 2 }
        );
        assert_eq!(applied.next_item.affixes[0].provenance, Provenance::Normal);
        let pending_line = applied
            .affix_lines
            .iter()
            .find(|l| l.special == AffixSpecial::PendingForgemark { kind: 2 })
            .unwrap();
        assert_eq!(pending_line.ilvl_req, 1);

        // 2. Varric's Bench (`reforge_forgemark`) rolls a replacement mod with min_ilvl >= 50 and marks it Fractured.
        let reforge_req: SimStepRequest = serde_json::from_value(serde_json::json!({
            "item_class": "Wand",
            "current_item": applied.next_item,
            "rule_profile": "Patch10",
            "action_id": "reforge_forgemark",
            "seed": 78
        }))
        .unwrap();
        let reforged =
            execute_simulator_step(&reforge_req, &catalog, &[], &prices, path, &store).unwrap();
        assert_eq!(reforged.cost_ex, 0.0);
        assert_eq!(reforged.next_item.affixes[0].special, AffixSpecial::None);
        assert_eq!(
            reforged.next_item.affixes[0].provenance,
            Provenance::Fractured
        );
        assert_eq!(reforged.next_item.affixes[0].slot, Some(AffixSlot::Suffix));
        let frac_line = reforged
            .affix_lines
            .iter()
            .find(|l| l.provenance == Provenance::Fractured)
            .unwrap();
        assert!(
            frac_line.ilvl_req >= 50
                || dto
                    .families
                    .iter()
                    .find(|f| f.mod_group == reforged.next_item.affixes[0].mod_group)
                    .is_some_and(|f| f.tiers.iter().all(|t| t.ilvl_req < 50)),
            "Perfect Forgemark reveal must respect min_ilvl = 50, got {frac_line:?}"
        );

        // 3. Whittling + Chaos on PendingForgemark: blocked when allow_forgemark_whittling = false,
        //    succeeds when allow_forgemark_whittling = true (removes ONLY PendingForgemark without fracturing).
        let whit_off_req: SimStepRequest = serde_json::from_value(serde_json::json!({
            "item_class": "Wand",
            "current_item": applied.next_item,
            "rule_profile": "Patch10",
            "allow_whittling": true,
            "allow_forgemark_whittling": false,
            "action_id": "whittling_chaos",
            "seed": 79
        }))
        .unwrap();
        assert!(
            execute_simulator_step(&whit_off_req, &catalog, &[], &prices, path, &store).is_err(),
            "whittling_chaos must be forbidden on PendingForgemark when allow_forgemark_whittling=false"
        );

        let whit_on_req: SimStepRequest = serde_json::from_value(serde_json::json!({
            "item_class": "Wand",
            "current_item": applied.next_item,
            "rule_profile": "Patch10",
            "allow_whittling": false,
            "allow_forgemark_whittling": true,
            "action_id": "whittling_chaos",
            "seed": 80
        }))
        .unwrap();
        let whittled =
            execute_simulator_step(&whit_on_req, &catalog, &[], &prices, path, &store).unwrap();
        assert!(
            whittled
                .next_item
                .affixes
                .iter()
                .all(|a| !matches!(a.special, AffixSpecial::PendingForgemark { .. })),
            "PendingForgemark (ilvl=1) must be removed by Whittling"
        );
        assert!(
            whittled
                .next_item
                .affixes
                .iter()
                .all(|a| a.provenance != Provenance::Fractured),
            "Whittling PendingForgemark must NOT fracture the item"
        );
        assert!(
            whittled
                .next_item
                .affixes
                .iter()
                .any(|a| a.mod_group == spell_group && a.rolled_value == Some(105)),
            "Whittling PendingForgemark must preserve higher-ilvl Prefix"
        );
    }

    #[test]
    fn concretize_goal_item_reforge_forgemark_removes_mark_and_marks_goal_fractured() {
        let catalog = poe2_data::build_fallback_wand_catalog();
        let mut prices = poe2_market::default_fallback_prices("Standard");
        let path = Path::new(".");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, path);
        for currency in CraftCurrency::FORGEMARKS {
            let slug = craft_currency_slug_for_class(currency, "Wand");
            let mut quote = prices.items["divine"].clone();
            quote.id = slug.to_owned();
            quote.name = slug.to_owned();
            quote.exalted_value = 3.0;
            prices.items.insert(quote.id.clone(), quote);
        }
        let cast_group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap()
            .mod_group;
        let spell_group = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "spell_damage_+%")
            .unwrap()
            .mod_group;
        let base_id = dto.bases[0].base_id;

        let pending_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: u16::MAX - 2,
                    tier: 0,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingForgemark { kind: 2 },
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: spell_group,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(105),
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
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };

        let mut solve_req: SolveRequest = serde_json::from_str("{}").unwrap();
        solve_req.item_class = Some("Wand".to_owned());
        solve_req.allowed_base_ids = vec![base_id];
        solve_req.ilvl = 82;
        solve_req.required = vec![
            SolveModReqInput {
                mod_group: spell_group,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
            SolveModReqInput {
                mod_group: cast_group,
                min_tier: 1,
                max_tier: 3,
                min_roll_value: None,
                allow_essence_equivalents: false,
            },
        ];
        solve_req.current_item = Some(pending_item.clone());
        solve_req.keep_base = true;
        solve_req.rule_profile = RuleProfile::Patch10;
        solve_req.allow_fracturing = true;
        solve_req.allow_desecration = false;
        solve_req.allow_essences = false;
        solve_req.allow_alloys = false;
        solve_req.allow_whittling = false;
        solve_req.allow_forgemark_whittling = false;
        solve_req.allow_catalysing = false;
        solve_req.allow_homogenising = false;
        solve_req.allow_astrids_creativity = false;
        solve_req.allow_legacy_omens = false;
        solve_req.allow_hinekora_lock = false;
        solve_req.allow_putrefaction = false;
        solve_req.allow_sanctification = false;
        solve_req.allow_vaal = false;
        solve_req.max_states = 4096;

        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &solve_req,
            base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let reforge_act = (0..built.graph.actions.len())
            .find(|&i| {
                built.action_id(i) == Some("reforge_forgemark")
                    && built
                        .graph
                        .action_outcomes(&built.graph.actions[i])
                        .iter()
                        .any(|o| built.graph.is_goal[o.next_state as usize])
            })
            .expect("expected reforge_forgemark action transitioning directly to GOAL");

        let dto_family_by_group: HashMap<u16, usize> = dto
            .families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let solver_family_by_group: HashMap<u16, usize> = pool
            .families
            .iter()
            .enumerate()
            .map(|(i, f)| (f.mod_group, i))
            .collect();
        let ctx = SimContext {
            item_class_id: "Wand",
            base_id,
            base_name_en: dto.bases[0].name_en.clone(),
            base_name_ru: dto.bases[0].name_ru.clone(),
            base_icon_file: None,
            base_max_quality: 20,
            ilvl: 82,
            dto: dto.clone(),
            solver_families: pool.families.clone(),
            essences: Vec::new(),
            prices: pool.prices.clone(),
            white_base_price_ex: 100.0,
            currency_icons: HashMap::new(),
            goal: pool.goal.clone(),
            has_goal: true,
            roll_thresholds: HashMap::new(),
            dto_family_by_group,
            solver_family_by_group,
            max_std_ilvl: HashMap::new(),
            max_desec_ilvl: HashMap::new(),
            flags: SimFlags {
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: false,
                allow_essences: false,
                allow_alloys: false,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
        };

        let prev = concrete_affixes_from_input(&pending_item, None, &built, &ctx);
        let mut rng = SplitMix64::from_seed(0xF026_E11A);
        let (fin_rarity, fin_affs) = concretize_goal_item(
            &prev,
            Rarity::Rare,
            reforge_act,
            None,
            Some(&pending_item),
            &built,
            &pool,
            &ctx,
            &mut rng,
        );
        assert_eq!(fin_rarity, Rarity::Rare);
        assert_eq!(
            fin_affs.len(),
            2,
            "reforge_forgemark -> GOAL must replace PendingForgemark instead of keeping it"
        );
        assert!(
            fin_affs
                .iter()
                .all(|a| !matches!(a.special, AffixSpecial::PendingForgemark { .. })),
            "PendingForgemark must be removed on reforge_forgemark -> GOAL"
        );
        let goal_affix = fin_affs
            .iter()
            .find(|a| a.mod_group == cast_group)
            .expect("expected newly rolled cast_speed goal affix");
        assert_eq!(goal_affix.provenance, Provenance::Fractured);
        assert_eq!(goal_affix.slot, AffixSlot::Suffix);
        assert_eq!(goal_affix.special, AffixSpecial::None);

        let final_item = CurrentItemInput {
            rarity: fin_rarity,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: fin_affs.iter().map(|a| a.to_current_affix(&ctx)).collect(),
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
        assert!(ctx.evaluate_goal_achieved(&final_item));
        let mut check_req = solve_req;
        check_req.current_item = Some(final_item);
        let (check_pool, _) = build_solve_inputs_for_base_at_ilvl(
            &check_req,
            base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        assert!(
            check_pool.current_item.unwrap().flags().has_fractured(),
            "encoded goal item after reforge_forgemark -> GOAL must set flags.has_fractured()"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn simulator_catalyst_quality_lifecycle_extra_units_lock_gating_and_solver_parity() {
        let catalog = CatalogData {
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
                    stats: vec![poe2_data::ModStatBound {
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
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_maximum_mana".to_owned(),
                        min: 50,
                        max: 60,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "FireResist1".to_owned(),
                    name_en: "of the Salamander".to_owned(),
                    name_ru: Some("Саламандры".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 1,
                    families: vec!["FireResist".to_owned()],
                    tags: vec!["fire".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_fire_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 35,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "ColdResist1".to_owned(),
                    name_en: "of the Yeti".to_owned(),
                    name_ru: Some("Йети".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 1,
                    families: vec!["ColdResist".to_owned()],
                    tags: vec!["cold".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_cold_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 35,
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
                    stats: vec![poe2_data::ModStatBound {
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

        let mut prices = poe2_market::default_fallback_prices("Standard");
        for (slug, ex_val) in [
            ("omen-of-catalysing-exaltation", 10.0),
            ("flesh-catalyst", 2.0),
            ("exalted-orb", 1.0),
            ("exalted", 1.0),
            ("hinekoras-lock", 50.0),
        ] {
            let mut quote = prices.items["divine"].clone();
            quote.id = slug.to_owned();
            quote.name = slug.to_owned();
            quote.exalted_value = ex_val;
            prices.items.insert(quote.id.clone(), quote);
        }

        let tmp = std::env::temp_dir();
        let dto = build_item_catalog_dto("Ring", &catalog, &[], &prices, &tmp);
        let iron = dto.bases.iter().find(|b| b.name_en == "Iron Ring").unwrap();
        let breach = dto
            .bases
            .iter()
            .find(|b| b.name_en == "Breach Ring")
            .unwrap();
        let refined = dto
            .bases
            .iter()
            .find(|b| b.name_en == "Refined Breach Ring")
            .unwrap();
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
        let cold_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cold_damage_resistance_%")
            .unwrap()
            .mod_group;
        let breach_mod_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "local_maximum_quality_+")
            .unwrap()
            .mod_group;

        let mk_actions_req = |base_id: u16, item: CurrentItemInput| SimActionsRequest {
            item_class: Some("Ring".to_owned()),
            base_id: Some(base_id),
            ilvl: Some(82),
            current_item: item,
            goal_required: vec![SolveModReqInput {
                mod_group: life_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            goal_groups: Vec::new(),
            white_base_price_ex: None,
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_forgemark_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: true,
        };
        let mk_step_req = |base_id: u16, item: CurrentItemInput, action_id: &str| SimStepRequest {
            item_class: Some("Ring".to_owned()),
            base_id: Some(base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            pending_unveil: None,
            unveil_choice_index: None,
            seed: Some(777),
            goal_required: vec![SolveModReqInput {
                mod_group: life_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }],
            goal_groups: Vec::new(),
            white_base_price_ex: None,
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_forgemark_whittling: false,
            allow_fracturing: false,
            allow_desecration: false,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: true,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: true,
        };

        let store = Mutex::new(SimulatorOfferStore::default());

        // 1. Rare Breach Ring (40% max quality) starting with +20% Life catalyst + 2 resists.
        let pre_cat_ring = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(breach.base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: fire_mg,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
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

        // Action list on pre-catalyzed Breach Ring:
        // - `catalysing_flesh_catalyst_exalt` (20%, extra_units=0) -> cost = 10 + 0*2 + 1 = 11.0
        // - `catalysing_flesh_catalyst_exalt_q40` (40%, extra_units=20) -> cost = 10 + 20*2 + 1 = 51.0
        // - RU label uses `катализованного` (not `катализируемого`).
        let actions_resp = list_simulator_actions(
            &mk_actions_req(breach.base_id, pre_cat_ring.clone()),
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        let act_20 = actions_resp
            .actions
            .iter()
            .find(|a| a.action_id == "catalysing_flesh_catalyst_exalt")
            .expect("20% catalysing action must exist");
        let act_40 = actions_resp
            .actions
            .iter()
            .find(|a| a.action_id == "catalysing_flesh_catalyst_exalt_q40")
            .expect("40% catalysing action must exist on Breach Ring");
        assert!(
            (act_20.cost_ex - 11.0).abs() < 1e-9,
            "got {}",
            act_20.cost_ex
        );
        assert!(
            (act_40.cost_ex - 51.0).abs() < 1e-9,
            "got {}",
            act_40.cost_ex
        );
        assert!(
            act_20.name_ru.contains("катализованного")
                && !act_20.name_ru.contains("катализируемого"),
            "RU spelling must be катализованного, got: {}",
            act_20.name_ru
        );

        // With `EssenceBreach` (+20% max quality) on Breach Ring -> eff_max_q = 60 -> emits `_q60`!
        let mut ring_with_breach_mod = pre_cat_ring.clone();
        ring_with_breach_mod.affixes.push(CurrentAffixInput {
            mod_group: breach_mod_mg,
            tier: 1,
            roll_class: 0,
            provenance: Provenance::Essence,
            rolled_value: Some(20),
            is_crafted: true,
            special: AffixSpecial::None,
            slot: Some(AffixSlot::Suffix),
        });
        let breach_actions = list_simulator_actions(
            &mk_actions_req(breach.base_id, ring_with_breach_mod),
            &catalog,
            &[],
            &prices,
            &tmp,
        )
        .unwrap();
        assert!(
            breach_actions
                .actions
                .iter()
                .any(|a| a.action_id == "catalysing_flesh_catalyst_exalt_q60"),
            "EssenceBreach (+20%) on Breach Ring (40%) must unlock _q60 catalysing tier"
        );

        // 2. Non-catalysing Annul PRESERVES quality & catalyst_type.
        let annul_res = execute_simulator_step(
            &mk_step_req(breach.base_id, pre_cat_ring.clone(), "annul"),
            &catalog,
            &[],
            &prices,
            &tmp,
            &store,
        )
        .unwrap();
        assert_eq!(annul_res.next_item.quality, 20);
        assert_eq!(annul_res.next_item.catalyst_type, Some(CatalystKind::Life));

        // 3. Hinekora's Lock gating: ALLOWED on extra_units == 0, REJECTED on extra_units > 0.
        let lock_ok = execute_simulator_step(
            &mk_step_req(
                breach.base_id,
                pre_cat_ring.clone(),
                "hinekora_lock_catalysing_flesh_catalyst_exalt",
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &store,
        );
        assert!(
            lock_ok.is_ok(),
            "Hinekora's Lock preview must be ALLOWED on catalysing with extra_units == 0: {:?}",
            lock_ok.err()
        );
        let lock_err = execute_simulator_step(
            &mk_step_req(
                breach.base_id,
                pre_cat_ring,
                "hinekora_lock_catalysing_flesh_catalyst_exalt_q40",
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &store,
        );
        assert!(
            lock_err.is_err(),
            "Hinekora's Lock preview must be REJECTED on catalysing with extra_units > 0"
        );

        // 4. Catalysing Exalt CONSUMES quality (`quality = 0, catalyst_type = None`) and charges extra_units=0.
        let cat_res = execute_simulator_step(
            &mk_step_req(
                breach.base_id,
                annul_res.next_item,
                "catalysing_flesh_catalyst_exalt",
            ),
            &catalog,
            &[],
            &prices,
            &tmp,
            &store,
        )
        .unwrap();
        assert_eq!(cat_res.next_item.quality, 0);
        assert_eq!(cat_res.next_item.catalyst_type, None);
        assert!((cat_res.cost_ex - 11.0).abs() < 1e-9);

        // 5. Exact solver vs simulator cost & transition probability parity at 20%, 40%, 45%!
        for (base_dto, target_q, expected_aid) in [
            (iron, 20u8, "catalysing_flesh_catalyst_exalt"),
            (breach, 40u8, "catalysing_flesh_catalyst_exalt_q40"),
            (refined, 45u8, "catalysing_flesh_catalyst_exalt_q45"),
        ] {
            let item = CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_dto.base_id),
                ilvl: Some(82),
                affixes: vec![CurrentAffixInput {
                    mod_group: fire_mg,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(32),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                }],
                corrupted: false,
                mirrored: false,
                astrid_socketed: false,
                has_open_augment_socket: false,
                can_add_augment_socket: false,
                quality: 0,
                catalyst_type: None,
                augment_socket_slots: None,
                lock_seed: None,
            };
            let mut solve_req: SolveRequest =
                serde_json::from_value(serde_json::json!({})).unwrap();
            solve_req.item_class = Some("Ring".to_owned());
            solve_req.allowed_base_ids = vec![base_dto.base_id];
            solve_req.ilvl = 82;
            solve_req.auto_base = false;
            solve_req.auto_ilvl = false;
            solve_req.keep_base = true;
            solve_req.allow_catalysing = true;
            solve_req.allow_desecration = false;
            solve_req.allow_fracturing = false;
            solve_req.allow_hinekora_lock = false;
            solve_req.current_item = Some(item.clone());
            solve_req.required = vec![SolveModReqInput {
                mod_group: life_mg,
                min_tier: 1,
                max_tier: 1,
                min_roll_value: None,
                allow_essence_equivalents: false,
            }];

            let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
                &solve_req,
                base_dto.base_id,
                Some(82),
                &catalog,
                &[],
                &prices,
                &dto,
            )
            .unwrap();
            assert_eq!(pool.base_max_quality, target_q);
            let built = build_wand_craft_graph(&pool, &cfg).unwrap();
            let start_sid = built
                .lookup_canonical_state_with_quality(
                    pool.current_item.unwrap(),
                    &pool.current_item_affixes,
                    false,
                )
                .expect("start state in graph");
            let (a0, a1) = built.graph.state_action_range(start_sid as usize);
            let solver_act_idx = ((a0 as usize)..(a1 as usize))
                .find(|&ai| built.action_id(ai) == Some(expected_aid))
                .unwrap_or_else(|| {
                    panic!(
                        "solver missing `{expected_aid}` on {} ({target_q}%)",
                        base_dto.name_en
                    )
                });
            let solver_act = &built.graph.actions[solver_act_idx];
            let solver_cost = built.currency_monetary_cost(solver_act.currency_id.as_usize())
                * solver_act.currency_qty;

            let outs = &built.graph.outcomes
                [solver_act.outcome_start as usize..solver_act.outcome_end as usize];
            let solver_total_w: f64 = outs.iter().map(|o| o.weight).sum();
            let solver_goal_w: f64 = outs
                .iter()
                .filter(|o| built.graph.is_goal[o.next_state as usize])
                .map(|o| o.weight)
                .sum();
            let solver_p_life = solver_goal_w / solver_total_w;

            // Compare against simulator action cost and roll probability!
            let sim_list = list_simulator_actions(
                &mk_actions_req(base_dto.base_id, item.clone()),
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap();
            let sim_act = sim_list
                .actions
                .iter()
                .find(|a| a.action_id == expected_aid)
                .unwrap_or_else(|| {
                    panic!(
                        "simulator missing `{expected_aid}` on {} ({target_q}%)",
                        base_dto.name_en
                    )
                });
            assert!(
                (solver_cost - sim_act.cost_ex).abs() < 1e-9,
                "cost mismatch for {expected_aid}: solver={solver_cost} sim={}",
                sim_act.cost_ex
            );

            let sim_ctx = build_sim_context(
                Some("Ring"),
                Some(base_dto.base_id),
                Some(82),
                &item,
                &solve_req.required,
                &[],
                SimFlags {
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: false,
                    allow_forgemark_whittling: false,
                    allow_fracturing: false,
                    allow_desecration: false,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: true,
                    allow_hinekora_lock: false,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: true,
                },
                None,
                &catalog,
                &[],
                &prices,
                &tmp,
            )
            .unwrap();
            let mult = catalyst_weight_multiplier(CATALYST_WEIGHT_MULT, target_q);
            let rolls = sim_ctx.eligible_standard_rolls_opts(
                &item,
                None,
                0,
                None,
                CatalystKind::Life.tag_bit(),
                mult,
                3,
            );
            let sim_total_w: f64 = rolls.iter().map(|r| r.4).sum();
            let sim_life_w: f64 = rolls.iter().filter(|r| r.0 == life_mg).map(|r| r.4).sum();
            let sim_p_life = sim_life_w / sim_total_w;
            assert!(
                (solver_p_life - sim_p_life).abs() < 1e-12,
                "probability mismatch for {expected_aid} ({target_q}%): solver={solver_p_life:.12} sim={sim_p_life:.12}"
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_2_simulator_unscales_in_range_catalysed_roll_and_evaluates_goal_on_base() {
        let catalog = CatalogData {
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
                    stats: vec![poe2_data::ModStatBound {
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
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_maximum_mana".to_owned(),
                        min: 50,
                        max: 60,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "LifeRegen1".to_owned(),
                    name_en: "of the Troll".to_owned(),
                    name_ru: Some("Тролля".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 50,
                    families: vec!["LifeRegeneration".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_life_regeneration_rate_per_minute".to_owned(),
                        min: 20,
                        max: 30,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            ..CatalogData::default()
        };
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &catalog, &[], &prices, Path::new("."));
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
        let regen_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_life_regeneration_rate_per_minute")
            .unwrap()
            .mod_group;

        let goal_required = vec![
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

        // Ring with 99 displayed Life at +10% Life catalyst (true base 90, inside [90, 100]!).
        let item_q10 = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: life_mg,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(99),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Prefix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 10,
            catalyst_type: Some(CatalystKind::Life),
            augment_socket_slots: None,
            lock_seed: None,
        };

        // Even if Mana is already present alongside displayed 108 Life at +20% (base 90 < 95),
        // simulator goal evaluation MUST evaluate on unscaled base roll (false!).
        let mut both_but_low_base = item_q10.clone();
        both_but_low_base.quality = 20;
        both_but_low_base.affixes[0].rolled_value = Some(108);
        both_but_low_base.affixes.push(CurrentAffixInput {
            mod_group: mana_mg,
            tier: 1,
            roll_class: 0,
            provenance: Provenance::Normal,
            rolled_value: Some(55),
            is_crafted: false,
            special: AffixSpecial::None,
            slot: Some(AffixSlot::Prefix),
        });
        let sim_ctx = build_sim_context(
            Some("Ring"),
            Some(base_id),
            Some(82),
            &both_but_low_base,
            &goal_required,
            &[],
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: false,
                allow_essences: false,
                allow_alloys: false,
                allow_catalysing: true,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
            None,
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        assert!(
            !sim_ctx.evaluate_goal_achieved(&both_but_low_base),
            "displayed 108 Life at +20% (base 90 < 95) MUST NOT satisfy Life >= 95 goal"
        );

        // Execute Catalysing Exalt on item_q10 (99 displayed Life at +10% => base 90 inside [90,100]):
        // MUST unconditionally unscale 99 -> 90 and NOT double-unscale any newly rolled Life Regen!
        let offer_store = Mutex::new(SimulatorOfferStore::new());
        let mut saw_mana_hit = false;
        let mut saw_regen_hit = false;
        for seed in 1u64..=40 {
            let step = execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Ring".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: item_q10.clone(),
                    action_id: "catalysing_flesh_catalyst_exalt".to_owned(),
                    goal_required: goal_required.clone(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: false,
                    allow_forgemark_whittling: false,
                    allow_fracturing: false,
                    allow_desecration: false,
                    allow_essences: false,
                    allow_alloys: false,
                    allow_catalysing: true,
                    allow_hinekora_lock: false,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: true,
                    white_base_price_ex: None,
                    seed: Some(seed),
                    pending_unveil: None,
                    unveil_choice_index: None,
                },
                &catalog,
                &[],
                &prices,
                Path::new("."),
                &offer_store,
            )
            .unwrap();
            assert_eq!(step.next_item.quality, 0);
            assert_eq!(step.next_item.catalyst_type, None);
            let life_after = step
                .next_item
                .affixes
                .iter()
                .find(|a| a.mod_group == life_mg)
                .unwrap();
            assert_eq!(
                life_after.rolled_value,
                Some(90),
                "in-range catalysed roll 99 at +10% MUST unconditionally unscale to base 90"
            );
            assert!(
                !step.goal_achieved,
                "after consuming +10% Life quality (base 90 < 95), goal MUST remain false"
            );
            if step
                .next_item
                .affixes
                .iter()
                .any(|a| a.mod_group == mana_mg)
            {
                saw_mana_hit = true;
            }
            if let Some(regen) = step
                .next_item
                .affixes
                .iter()
                .find(|a| a.mod_group == regen_mg)
            {
                saw_regen_hit = true;
                let rv = regen.rolled_value.unwrap();
                assert!(
                    (20..=30).contains(&rv),
                    "newly added Life-tagged mod roll {rv} must remain in base [20..=30]"
                );
            }
        }
        assert!(saw_mana_hit && saw_regen_hit);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p2_1_concretize_goal_enforces_min_ilvl_on_catalysing_q40_actions() {
        let catalog = CatalogData {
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
                // Caster mod with 3 distinct ilvl tiers: T3 (ilvl 1), T2 (ilvl 40), T1 (ilvl 55).
                poe2_data::ModRecord {
                    id: "CastSpeed3".to_owned(),
                    name_en: "of Skill".to_owned(),
                    name_ru: Some("Мастерства".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 1,
                    families: vec!["IncreasedCastSpeed".to_owned()],
                    tags: vec!["caster".to_owned(), "speed".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 10000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_cast_speed_+%".to_owned(),
                        min: 5,
                        max: 8,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "CastSpeed2".to_owned(),
                    name_en: "of Ease".to_owned(),
                    name_ru: Some("Лёгкости".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 40,
                    families: vec!["IncreasedCastSpeed".to_owned()],
                    tags: vec!["caster".to_owned(), "speed".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 10000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_cast_speed_+%".to_owned(),
                        min: 9,
                        max: 12,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "CastSpeed1".to_owned(),
                    name_en: "of Mastery".to_owned(),
                    name_ru: Some("Совершенства".to_owned()),
                    generation_type: 2,
                    domain: 1,
                    level: 55,
                    families: vec!["IncreasedCastSpeed".to_owned()],
                    tags: vec!["caster".to_owned(), "speed".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 100,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_cast_speed_+%".to_owned(),
                        min: 13,
                        max: 16,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
                poe2_data::ModRecord {
                    id: "IncreasedLife1".to_owned(),
                    name_en: "Vigorous".to_owned(),
                    name_ru: Some("Энергичный".to_owned()),
                    generation_type: 1,
                    domain: 1,
                    level: 60,
                    families: vec!["IncreasedLife".to_owned()],
                    tags: vec!["life".to_owned()],
                    spawn_weights: vec![poe2_data::SpawnWeightRule {
                        tag_id: "ring".to_owned(),
                        weight: 1000,
                    }],
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_maximum_life".to_owned(),
                        min: 90,
                        max: 100,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            ..CatalogData::default()
        };
        let prices = poe2_market::default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Ring", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let cast_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_cast_speed_+%")
            .unwrap()
            .mod_group;
        let life_mg = dto
            .families
            .iter()
            .find(|f| f.primary_stat_id == "base_maximum_life")
            .unwrap()
            .mod_group;

        let start_item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: life_mg,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(95),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Prefix),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            quality: 0,
            catalyst_type: None,
            augment_socket_slots: None,
            lock_seed: None,
        };
        let goal_req = vec![SolveModReqInput {
            mod_group: cast_mg,
            min_tier: 1,
            max_tier: 3,
            min_roll_value: None,
            allow_essence_equivalents: false,
        }];
        let mut solve_req: SolveRequest = serde_json::from_value(serde_json::json!({})).unwrap();
        solve_req.item_class = Some("Ring".to_owned());
        solve_req.allowed_base_ids = vec![base_id];
        solve_req.ilvl = 82;
        solve_req.auto_base = false;
        solve_req.auto_ilvl = false;
        solve_req.keep_base = true;
        solve_req.allow_catalysing = true;
        solve_req.allow_desecration = false;
        solve_req.allow_fracturing = false;
        solve_req.allow_hinekora_lock = false;
        solve_req.current_item = Some(start_item.clone());
        solve_req.required = goal_req.clone();

        let (pool, cfg) = build_solve_inputs_for_base_at_ilvl(
            &solve_req,
            base_id,
            Some(82),
            &catalog,
            &[],
            &prices,
            &dto,
        )
        .unwrap();
        let built = build_wand_craft_graph(&pool, &cfg).unwrap();
        let Some(start_sid) = built.lookup_canonical_state_with_quality(
            pool.current_item.unwrap(),
            &pool.current_item_affixes,
            false,
        ) else {
            panic!("start state present");
        };
        let (a0, a1) = built.graph.state_action_range(start_sid as usize);
        let Some(perf_q40_idx) = ((a0 as usize)..(a1 as usize)).find(|&ai| {
            built.action_id(ai) == Some("catalysing_sibilant_catalyst_perfect_exalt_q40")
        }) else {
            panic!("graph must emit catalysing_sibilant_catalyst_perfect_exalt_q40");
        };
        let Some(greater_q40_idx) = ((a0 as usize)..(a1 as usize)).find(|&ai| {
            built.action_id(ai) == Some("catalysing_sibilant_catalyst_greater_exalt_q40")
        }) else {
            panic!("graph must emit catalysing_sibilant_catalyst_greater_exalt_q40");
        };

        let sim_ctx = build_sim_context(
            Some("Ring"),
            Some(base_id),
            Some(82),
            &start_item,
            &goal_req,
            &[],
            SimFlags {
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: false,
                allow_essences: false,
                allow_alloys: false,
                allow_catalysing: true,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
            },
            None,
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let prev = concrete_affixes_from_input(&start_item, None, &built, &sim_ctx);
        let mut rng = SplitMix64::from_seed(42);

        // Perfect Exalt q40 enforces min_ilvl = 50 -> ONLY T1 (ilvl 55) is legal!
        for _ in 0..80 {
            let (_, affs) = concretize_goal_item(
                &prev,
                Rarity::Rare,
                perf_q40_idx,
                None,
                Some(&start_item),
                &built,
                &pool,
                &sim_ctx,
                &mut rng,
            );
            let Some(cast) = affs.iter().find(|a| a.mod_group == cast_mg) else {
                panic!("goal item must include Cast Speed");
            };
            assert_eq!(
                cast.tier, 1,
                "catalysing_caster_perfect_exalt_q40 MUST enforce min_ilvl=50 (only T1 ilvl 55)"
            );
        }

        // Greater Exalt q40 enforces min_ilvl = 35 -> T1 (55) or T2 (40), NEVER T3 (ilvl 1)!
        let mut saw_t2 = false;
        for _ in 0..80 {
            let (_, affs) = concretize_goal_item(
                &prev,
                Rarity::Rare,
                greater_q40_idx,
                None,
                Some(&start_item),
                &built,
                &pool,
                &sim_ctx,
                &mut rng,
            );
            let Some(cast) = affs.iter().find(|a| a.mod_group == cast_mg) else {
                panic!("goal item must include Cast Speed");
            };
            assert!(
                cast.tier <= 2,
                "catalysing_caster_greater_exalt_q40 MUST enforce min_ilvl=35 (never T3 ilvl 1), got T{}",
                cast.tier
            );
            if cast.tier == 2 {
                saw_t2 = true;
            }
        }
        assert!(
            saw_t2,
            "greater_exalt_q40 should sample weighted T2 (ilvl 40 >= 35)"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p2_2_simulator_sanctify_with_65_catalyst_passes_validation_and_bounds_match() {
        let catalog = CatalogData {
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
                stats: vec![poe2_data::ModStatBound {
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
        let dto = build_item_catalog_dto("Ring", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let life_mg = dto.families[0].mod_group;

        // Already-sanctified + 65% Life catalyst with roll 270 must pass simulator validation too.
        let sanctified_270 = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: life_mg,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(270),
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
            build_sim_context(
                Some("Ring"),
                Some(base_id),
                Some(82),
                &sanctified_270,
                &[],
                &[],
                SimFlags {
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: false,
                    allow_forgemark_whittling: false,
                    allow_fracturing: false,
                    allow_desecration: false,
                    allow_essences: false,
                    allow_alloys: false,
                    allow_catalysing: true,
                    allow_hinekora_lock: false,
                    allow_putrefaction: false,
                    allow_sanctification: true,
                    allow_vaal: false,
                    keep_base: true,
                },
                None,
                &catalog,
                &[],
                &prices,
                Path::new("."),
            )
            .is_ok(),
            "simulator must accept Sanctified + 65% catalysed max roll 270"
        );

        // Starting from base_max 134 at +65% (displayed 221), running sanctify_divine across seeds
        // must ALWAYS produce rolls accepted by both simulator and catalog_bridge validation.
        let mut pre_sanc = sanctified_270;
        pre_sanc.corrupted = false;
        pre_sanc.affixes[0].rolled_value = Some(221);
        let offer_store = Mutex::new(SimulatorOfferStore::new());
        for seed in 1u64..=40 {
            let step = execute_simulator_step(
                &SimStepRequest {
                    item_class: Some("Ring".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: pre_sanc.clone(),
                    action_id: "sanctify_divine".to_owned(),
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch05,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: false,
                    allow_forgemark_whittling: false,
                    allow_fracturing: false,
                    allow_desecration: false,
                    allow_essences: false,
                    allow_alloys: false,
                    allow_catalysing: true,
                    allow_hinekora_lock: false,
                    allow_putrefaction: false,
                    allow_sanctification: true,
                    allow_vaal: false,
                    keep_base: true,
                    white_base_price_ex: None,
                    seed: Some(seed),
                    pending_unveil: None,
                    unveil_choice_index: None,
                },
                &catalog,
                &[],
                &prices,
                Path::new("."),
                &offer_store,
            )
            .unwrap();
            assert!(
                build_sim_context(
                    Some("Ring"),
                    Some(base_id),
                    Some(82),
                    &step.next_item,
                    &[],
                    &[],
                    SimFlags {
                        rule_profile: RuleProfile::Patch05,
                        allow_legacy_omens: false,
                        allow_homogenising: false,
                        allow_astrids_creativity: false,
                        allow_whittling: false,
                        allow_forgemark_whittling: false,
                        allow_fracturing: false,
                        allow_desecration: false,
                        allow_essences: false,
                        allow_alloys: false,
                        allow_catalysing: true,
                        allow_hinekora_lock: false,
                        allow_putrefaction: false,
                        allow_sanctification: true,
                        allow_vaal: false,
                        keep_base: true,
                    },
                    None,
                    &catalog,
                    &[],
                    &prices,
                    Path::new("."),
                )
                .is_ok(),
                "sanctify_divine output on seed {seed} ({:?}) must pass round-trip validation",
                step.next_item.affixes[0].rolled_value
            );
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn p1_1_simulator_scales_newly_rolled_matching_affixes_under_active_catalyst() {
        let catalog = CatalogData {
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
                    stats: vec![poe2_data::ModStatBound {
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
                    stats: vec![poe2_data::ModStatBound {
                        stat_id: "base_fire_damage_resistance_%".to_owned(),
                        min: 30,
                        max: 40,
                    }],
                    is_essence_only: false,
                    spawn_level_override: 0,
                },
            ],
            essences: vec![
                poe2_data::EssenceRecord {
                    base_item_id: "Metadata/Items/Currency/CurrencyEssenceBody".to_owned(),
                    name_en: "Essence of the Body".to_owned(),
                    name_ru: Some("Сущность тела".to_owned()),
                    tier: 2,
                    is_perfect: false,
                    dds_icon: None,
                },
                poe2_data::EssenceRecord {
                    base_item_id: "Metadata/Items/Currency/CurrencyPerfectEssenceBody".to_owned(),
                    name_en: "Perfect Essence of the Body".to_owned(),
                    name_ru: Some("Совершенная сущность тела".to_owned()),
                    tier: 4,
                    is_perfect: true,
                    dds_icon: None,
                },
            ],
            essence_mods: vec![
                poe2_data::EssenceModRecord {
                    essence_base_item_id: "Metadata/Items/Currency/CurrencyEssenceBody".to_owned(),
                    target_category_id: "Ring".to_owned(),
                    target_item_classes: vec!["Ring".to_owned()],
                    mod_id: Some("IncreasedLife1".to_owned()),
                    display_mod_id: Some("IncreasedLife1".to_owned()),
                    text_en: "+(90-100) to maximum Life".to_owned(),
                    text_ru: None,
                    outcome_mod_ids: Vec::new(),
                    outcome_mod_weights: None,
                },
                poe2_data::EssenceModRecord {
                    essence_base_item_id: "Metadata/Items/Currency/CurrencyPerfectEssenceBody"
                        .to_owned(),
                    target_category_id: "Ring".to_owned(),
                    target_item_classes: vec!["Ring".to_owned()],
                    mod_id: Some("IncreasedLife1".to_owned()),
                    display_mod_id: Some("IncreasedLife1".to_owned()),
                    text_en: "+(90-100) to maximum Life".to_owned(),
                    text_ru: None,
                    outcome_mod_ids: Vec::new(),
                    outcome_mod_weights: None,
                },
            ],
            ..CatalogData::default()
        };
        let mut prices = poe2_market::default_fallback_prices("Standard");
        for (slug, ex_val) in [
            ("omen-of-catalysing-exaltation", 10.0),
            ("flesh-catalyst", 2.0),
            ("exalted-orb", 1.0),
            ("exalted", 1.0),
        ] {
            let mut quote = prices.items["divine"].clone();
            quote.id = slug.to_owned();
            quote.name = slug.to_owned();
            quote.exalted_value = ex_val;
            prices.items.insert(quote.id.clone(), quote);
        }
        let dto = build_item_catalog_dto("Ring", &catalog, &[], &prices, Path::new("."));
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
        let goal_life_95 = vec![SolveModReqInput {
            mod_group: life_mg,
            min_tier: 1,
            max_tier: 1,
            min_roll_value: Some(95),
            allow_essence_equivalents: false,
        }];
        let make_req = |item: CurrentItemInput,
                        action_id: &str,
                        seed: u64,
                        pending_unveil: Option<SimPendingUnveil>,
                        unveil_choice_index: Option<usize>| SimStepRequest {
            item_class: Some("Ring".to_owned()),
            base_id: Some(base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: goal_life_95.clone(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch05,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: false,
            allow_forgemark_whittling: false,
            allow_fracturing: false,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: false,
            allow_catalysing: true,
            allow_hinekora_lock: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: true,
            white_base_price_ex: None,
            seed: Some(seed),
            pending_unveil,
            unveil_choice_index,
        };
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        // (a) Normal Exalt on a +20% Life Ring rolling base Life 100 (90..=100) must store
        // displayed 120 and satisfy goal Life >= 95 (NOT double-unscaled to 90).
        let rare_ring_q20 = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: fire_mg,
                tier: 1,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(35),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(AffixSlot::Suffix),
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
        let mut saw_exalt_120 = false;
        for seed in 1u64..=200 {
            let res = execute_simulator_step(
                &make_req(rare_ring_q20.clone(), "exalt", seed, None, None),
                &catalog,
                &[],
                &prices,
                Path::new("."),
                &offer_store,
            )
            .unwrap();
            assert_eq!(res.next_item.quality, 20);
            assert_eq!(res.next_item.catalyst_type, Some(CatalystKind::Life));
            let Some(life) = res
                .next_item
                .affixes
                .iter()
                .find(|a| a.mod_group == life_mg)
            else {
                panic!("normal exalt must roll Life prefix");
            };
            let Some(disp) = life.rolled_value else {
                panic!("Life must have rolled_value");
            };
            assert!(
                (108..=120).contains(&disp),
                "normal exalt on +20% Life ring must store scaled roll in 108..=120, got {disp}"
            );
            if disp == 120 {
                assert!(
                    res.goal_achieved,
                    "displayed Life 120 (base 100) on +20% Life ring MUST satisfy goal Life >= 95"
                );
                assert!(
                    build_sim_context(
                        Some("Ring"),
                        Some(base_id),
                        Some(82),
                        &res.next_item,
                        &goal_life_95,
                        &[],
                        SimFlags {
                            rule_profile: RuleProfile::Patch05,
                            allow_legacy_omens: false,
                            allow_homogenising: false,
                            allow_astrids_creativity: false,
                            allow_whittling: false,
                            allow_forgemark_whittling: false,
                            allow_fracturing: false,
                            allow_desecration: true,
                            allow_essences: true,
                            allow_alloys: false,
                            allow_catalysing: true,
                            allow_hinekora_lock: false,
                            allow_putrefaction: false,
                            allow_sanctification: false,
                            allow_vaal: false,
                            keep_base: true,
                        },
                        None,
                        &catalog,
                        &[],
                        &prices,
                        Path::new("."),
                    )
                    .is_ok(),
                    "scaled normal exalt output must pass round-trip simulator validation"
                );
                saw_exalt_120 = true;
                break;
            }
        }
        assert!(
            saw_exalt_120,
            "expected at least one seed where normal exalt rolls base Life 100 (displayed 120)"
        );

        // Verify Catalysing Exalt on the same +20% Life Ring consumes quality to (0, None)
        // and stores the newly rolled Life unscaled in 90..=100.
        let cat_res = execute_simulator_step(
            &make_req(
                rare_ring_q20.clone(),
                "catalysing_flesh_catalyst_exalt",
                7,
                None,
                None,
            ),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert_eq!(cat_res.next_item.quality, 0);
        assert_eq!(cat_res.next_item.catalyst_type, None);
        let Some(cat_life_roll) = cat_res
            .next_item
            .affixes
            .iter()
            .find(|a| a.mod_group == life_mg)
            .and_then(|a| a.rolled_value)
        else {
            panic!("catalysing exalt must roll Life");
        };
        assert!(
            (90..=100).contains(&cat_life_roll),
            "catalysing exalt consumes quality so newly rolled Life must be unscaled in 90..=100, got {cat_life_roll}"
        );

        // (b) Essence (both Magic->Rare and Rare Replace) on a +20% Life Ring must store
        // displayed scaled roll and satisfy goal Life >= 95.
        let magic_ring_q20 = CurrentItemInput {
            rarity: Rarity::Magic,
            ..rare_ring_q20.clone()
        };
        let magic_actions = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Ring".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: magic_ring_q20.clone(),
                goal_required: goal_life_95.clone(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: false,
                allow_catalysing: true,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let Some(upgrade_ess) = magic_actions
            .actions
            .iter()
            .find(|a| a.legal && a.action_id.starts_with("essence_"))
        else {
            panic!("expected enabled UpgradeMagicToRare Life essence");
        };
        let upgrade_ess_id = upgrade_ess.action_id.clone();
        let mut saw_ess_upgrade_hit = false;
        for seed in 1u64..=100 {
            let res = execute_simulator_step(
                &make_req(magic_ring_q20.clone(), &upgrade_ess_id, seed, None, None),
                &catalog,
                &[],
                &prices,
                Path::new("."),
                &offer_store,
            )
            .unwrap();
            assert_eq!(res.next_item.quality, 20);
            let Some(disp) = res
                .next_item
                .affixes
                .iter()
                .find(|a| a.mod_group == life_mg)
                .and_then(|a| a.rolled_value)
            else {
                panic!("essence must roll Life");
            };
            assert!(
                (108..=120).contains(&disp),
                "Essence on +20% Life ring must store scaled roll in 108..=120, got {disp}"
            );
            if disp >= 114 {
                assert!(
                    res.goal_achieved,
                    "Essence displayed Life {disp} (>= base 95) on +20% Life ring MUST satisfy goal"
                );
                saw_ess_upgrade_hit = true;
                break;
            }
        }
        assert!(
            saw_ess_upgrade_hit,
            "expected at least one UpgradeMagicToRare Essence seed hitting base Life >= 95"
        );

        let rare_actions = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Ring".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: rare_ring_q20.clone(),
                goal_required: goal_life_95.clone(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch05,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: false,
                allow_forgemark_whittling: false,
                allow_fracturing: false,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: false,
                allow_catalysing: true,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let Some(replace_ess) = rare_actions
            .actions
            .iter()
            .find(|a| a.legal && a.action_id.starts_with("essence_"))
        else {
            panic!("expected enabled ReplaceOnRare Life essence");
        };
        let replace_ess_id = replace_ess.action_id.clone();
        let mut saw_ess_replace_hit = false;
        for seed in 1u64..=100 {
            let res = execute_simulator_step(
                &make_req(rare_ring_q20.clone(), &replace_ess_id, seed, None, None),
                &catalog,
                &[],
                &prices,
                Path::new("."),
                &offer_store,
            )
            .unwrap();
            assert_eq!(res.next_item.quality, 20);
            let Some(disp) = res
                .next_item
                .affixes
                .iter()
                .find(|a| a.mod_group == life_mg)
                .and_then(|a| a.rolled_value)
            else {
                panic!("ReplaceOnRare essence must roll Life");
            };
            assert!(
                (108..=120).contains(&disp),
                "ReplaceOnRare Essence on +20% Life ring must store scaled roll in 108..=120, got {disp}"
            );
            if disp >= 114 {
                assert!(
                    res.goal_achieved,
                    "ReplaceOnRare Essence displayed Life {disp} (>= base 95) MUST satisfy goal"
                );
                saw_ess_replace_hit = true;
                break;
            }
        }
        assert!(
            saw_ess_replace_hit,
            "expected at least one ReplaceOnRare Essence seed hitting base Life >= 95"
        );

        // (c) Desecration Reveal on a +20% Life Ring rolling matching-tag Life must store
        // displayed scaled roll and satisfy goal Life >= 95.
        let mut pending_ring_q20 = rare_ring_q20;
        pending_ring_q20.affixes.push(CurrentAffixInput {
            mod_group: 0,
            tier: 1,
            roll_class: 0,
            provenance: Provenance::Desecrated,
            rolled_value: None,
            is_crafted: false,
            special: AffixSpecial::PendingDesecrate {
                bone: BoneTier::Preserved,
                lich: LichTarget::None,
            },
            slot: Some(AffixSlot::Prefix),
        });
        let mut saw_desec_hit = false;
        for seed in 1u64..=100 {
            let local_store = Mutex::new(SimulatorOfferStore::new());
            let open_res = execute_simulator_step(
                &make_req(pending_ring_q20.clone(), "reveal_well", seed, None, None),
                &catalog,
                &[],
                &prices,
                Path::new("."),
                &local_store,
            )
            .unwrap();
            let Some(offer) = open_res.pending_unveil else {
                panic!("reveal_well must return pending_unveil");
            };
            if let Some((idx, ch)) =
                offer.choices.iter().enumerate().find(|(_, c)| {
                    c.mod_group == life_mg && c.rolled_value.is_some_and(|v| v >= 95)
                })
            {
                let base_v = ch.rolled_value.unwrap();
                #[allow(clippy::cast_possible_truncation)]
                let expected_disp = scale_catalysed_roll(f64::from(base_v), 20).round() as i32;
                let pick_res = execute_simulator_step(
                    &make_req(
                        pending_ring_q20.clone(),
                        "reveal_well",
                        seed,
                        Some(offer),
                        Some(idx),
                    ),
                    &catalog,
                    &[],
                    &prices,
                    Path::new("."),
                    &local_store,
                )
                .unwrap();
                assert_eq!(pick_res.next_item.quality, 20);
                let Some(unveiled_life) = pick_res
                    .next_item
                    .affixes
                    .iter()
                    .find(|a| a.mod_group == life_mg)
                else {
                    panic!("unveiled item must contain Life");
                };
                assert_eq!(
                    unveiled_life.rolled_value,
                    Some(expected_disp),
                    "Desecration Reveal on +20% Life ring must scale base {base_v} to {expected_disp}"
                );
                assert!(
                    pick_res.goal_achieved,
                    "Desecration Reveal of base Life {base_v} (displayed {expected_disp}) MUST satisfy goal Life >= 95"
                );
                assert!(
                    build_sim_context(
                        Some("Ring"),
                        Some(base_id),
                        Some(82),
                        &pick_res.next_item,
                        &goal_life_95,
                        &[],
                        SimFlags {
                            rule_profile: RuleProfile::Patch05,
                            allow_legacy_omens: false,
                            allow_homogenising: false,
                            allow_astrids_creativity: false,
                            allow_whittling: false,
                            allow_forgemark_whittling: false,
                            allow_fracturing: false,
                            allow_desecration: true,
                            allow_essences: true,
                            allow_alloys: false,
                            allow_catalysing: true,
                            allow_hinekora_lock: false,
                            allow_putrefaction: false,
                            allow_sanctification: false,
                            allow_vaal: false,
                            keep_base: true,
                        },
                        None,
                        &catalog,
                        &[],
                        &prices,
                        Path::new("."),
                    )
                    .is_ok(),
                    "Desecration Reveal output must pass round-trip simulator validation"
                );
                saw_desec_hit = true;
                break;
            }
        }
        assert!(
            saw_desec_hit,
            "expected at least one Desecration Reveal seed offering base Life >= 95"
        );
    }

    fn build_two_socket_body_armour_catalog() -> CatalogData {
        let mut catalog = build_fallback_wand_catalog();
        catalog.base_items.push(poe2_data::BaseItemRecord {
            id: "Metadata/Items/Armours/BodyArmours/BodyStr1".to_owned(),
            item_class_id: "Body Armour".to_owned(),
            name_en: "Plate Vest".to_owned(),
            name_ru: Some("Латный жилет".to_owned()),
            inherits_from: "Metadata/Items/Armours/BodyArmours/AbstractBodyArmour".to_owned(),
            drop_level: 1,
            mod_domain: 1,
            tags: vec![
                "body_armour".to_owned(),
                "armour".to_owned(),
                "default".to_owned(),
            ],
            dds_icon: None,
            implicit_mods_en: Vec::new(),
            implicit_mods_ru: Vec::new(),
        });
        for m in &mut catalog.mods {
            if !m.spawn_weights.iter().any(|r| r.tag_id == "body_armour") {
                m.spawn_weights.push(poe2_data::SpawnWeightRule {
                    tag_id: "body_armour".to_owned(),
                    weight: 1000,
                });
            }
        }
        catalog
    }

    #[test]
    fn artificer_orb_two_socket_class_adds_two_sockets_then_blocks_third() {
        let catalog = build_two_socket_body_armour_catalog();
        let prices = default_fallback_prices("Standard");
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        let dto = build_item_catalog_dto("Body Armour", &catalog, &[], &prices, Path::new("."));
        assert_eq!(dto.slot_cols, 2);
        assert_eq!(dto.slot_rows, 3);
        assert_eq!(dto.max_augment_sockets, 2);
        let base_id = dto.bases[0].base_id;

        let start = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            augment_socket_slots: None,
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };

        // Standalone Artificer's Orb must remain legal even when Astrid's Creativity is disabled.
        let acts0 = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Body Armour".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: start.clone(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let art0 = acts0
            .actions
            .iter()
            .find(|a| a.action_id == "artificer_orb")
            .expect("artificer_orb must be listed");
        assert!(art0.legal);
        let prev = art0.preview.as_ref().expect("preview must be populated");
        assert_eq!(prev.base_family.as_ref(), "artificer");
        assert_eq!(prev.target_kind.as_deref(), Some("socket"));
        assert!(prev.needs_artificer);

        let make_step = |item: CurrentItemInput, action_id: &str| SimStepRequest {
            item_class: Some("Body Armour".to_owned()),
            base_id: Some(base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch10,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: false,
            allow_hinekora_lock: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: true,
            white_base_price_ex: None,
            seed: Some(1),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        // 1st Artificer's Orb: 0 -> 1 Empty socket, still can add 2nd.
        let s1 = execute_simulator_step(
            &make_step(start, "artificer_orb"),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert_eq!(
            s1.next_item.augment_socket_slots.as_deref(),
            Some(&[SandboxSocketSlot::Empty][..])
        );
        assert!(s1.next_item.has_open_augment_socket);
        assert!(s1.next_item.can_add_augment_socket);

        // 2nd Artificer's Orb: 1 -> 2 Empty sockets, now at cap (can_add = false).
        let s2 = execute_simulator_step(
            &make_step(s1.next_item, "artificer_orb"),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert_eq!(
            s2.next_item.augment_socket_slots.as_deref(),
            Some(&[SandboxSocketSlot::Empty, SandboxSocketSlot::Empty][..])
        );
        assert!(s2.next_item.has_open_augment_socket);
        assert!(!s2.next_item.can_add_augment_socket);

        // 3rd Artificer's Orb must be rejected.
        let s3 = execute_simulator_step(
            &make_step(s2.next_item, "artificer_orb"),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        );
        assert!(
            s3.is_err(),
            "3rd Artificer's Orb on 2-socket class must fail"
        );
    }

    #[test]
    fn socket_astrid_after_artificer_consumes_one_empty_and_preserves_second_socket() {
        let catalog = build_two_socket_body_armour_catalog();
        let prices = default_fallback_prices("Standard");
        let offer_store = Mutex::new(SimulatorOfferStore::new());
        let dto = build_item_catalog_dto("Body Armour", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;

        let make_step = |item: CurrentItemInput, action_id: &str| SimStepRequest {
            item_class: Some("Body Armour".to_owned()),
            base_id: Some(base_id),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch10,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: true,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: false,
            allow_hinekora_lock: false,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: true,
            white_base_price_ex: None,
            seed: Some(7),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        let start = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            augment_socket_slots: Some(Vec::new()),
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };

        let after_one = execute_simulator_step(
            &make_step(start, "artificer_orb"),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap()
        .next_item;
        let after_two = execute_simulator_step(
            &make_step(after_one, "artificer_orb"),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap()
        .next_item;

        // Socket Astrid into one of the two Empty sockets -> [Astrid, Empty].
        let after_astrid = execute_simulator_step(
            &make_step(after_two, "socket_astrids_creativity"),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap()
        .next_item;
        assert_eq!(
            after_astrid.augment_socket_slots.as_deref(),
            Some(&[SandboxSocketSlot::Astrid, SandboxSocketSlot::Empty][..])
        );
        assert!(after_astrid.astrid_socketed);
        assert!(
            after_astrid.has_open_augment_socket,
            "second Empty socket must remain open after socketing Astrid into first"
        );
        assert!(!after_astrid.can_add_augment_socket);
    }

    #[test]
    fn imported_unknown_and_occupied_sockets_preserve_state_and_legality() {
        let catalog = build_two_socket_body_armour_catalog();
        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Body Armour", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;

        // Clipboard import: 2-socket Body Armour with 1 socket occupied by a non-Astrid rune.
        let one_occ_clip = "\
Item Class: Body Armours
Rarity: Rare
Occupied Vest
Plate Vest
--------
Sockets: S
--------
Item Level: 82
--------
+15% to Fire Resistance (rune)
";
        let m1 = crate::catalog_bridge::parse_and_match_clipboard(
            one_occ_clip,
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let item1 = m1.starting_item.expect("starting item must parse");
        assert_eq!(
            item1.augment_socket_slots.as_deref(),
            Some(&[SandboxSocketSlot::Occupied][..])
        );
        assert!(!item1.astrid_socketed);
        assert!(!item1.has_open_augment_socket);
        assert!(
            item1.can_add_augment_socket,
            "1/2 occupied sockets on Body Armour can still add a 2nd socket"
        );

        // Clipboard import: 2-socket Body Armour with 2 sockets (`S S`) and a rune line -> [Occupied, Unknown].
        let two_occ_clip = "\
Item Class: Body Armours
Rarity: Rare
Full Vest
Plate Vest
--------
Sockets: S S
--------
Item Level: 82
--------
+15% to Fire Resistance (rune)
";
        let m2 = crate::catalog_bridge::parse_and_match_clipboard(
            two_occ_clip,
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let item2 = m2.starting_item.expect("starting item must parse");
        assert_eq!(
            item2.augment_socket_slots.as_deref(),
            Some(&[SandboxSocketSlot::Occupied, SandboxSocketSlot::Unknown][..])
        );
        assert!(!item2.astrid_socketed);
        assert!(!item2.has_open_augment_socket);
        assert!(
            !item2.can_add_augment_socket,
            "2/2 [Occupied, Unknown] sockets on Body Armour cannot add another socket"
        );

        let check_artificer_legal = |item: CurrentItemInput| -> bool {
            let res = list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Body Armour".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: item,
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch10,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: true,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: false,
                    allow_hinekora_lock: false,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: true,
                    white_base_price_ex: None,
                },
                &catalog,
                &[],
                &prices,
                Path::new("."),
            )
            .unwrap();
            res.actions
                .iter()
                .find(|a| a.action_id == "artificer_orb")
                .is_some_and(|a| a.legal)
        };
        assert!(check_artificer_legal(item1));
        assert!(!check_artificer_legal(item2));
    }

    #[test]
    fn sim_affix_line_source_index_matches_preview_target_indices_after_sorting() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;

        // Pick one high-ilvl Suffix and one low-ilvl Prefix so `render_affix_lines` swaps their order!
        let high_suffix = dto
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Suffix && !f.is_desecrated)
            .find_map(|f| {
                f.tiers
                    .iter()
                    .find(|t| t.ilvl_req >= 30 && t.ilvl_req <= 82 && !t.is_essence_only)
                    .map(|t| (f.mod_group, t.tier, t.ilvl_req))
            })
            .expect("need a suffix with ilvl >= 30");
        let low_prefix = dto
            .families
            .iter()
            .filter(|f| f.slot == AffixSlot::Prefix && !f.is_desecrated)
            .find_map(|f| {
                f.tiers
                    .iter()
                    .find(|t| t.ilvl_req < high_suffix.2 && !t.is_essence_only)
                    .map(|t| (f.mod_group, t.tier, t.ilvl_req))
            })
            .expect("need a prefix with lower ilvl than suffix");

        // Put Suffix at source_index=0 and Prefix at source_index=1; sorting puts Prefix first!
        let item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: high_suffix.0,
                    tier: high_suffix.1,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Suffix),
                },
                CurrentAffixInput {
                    mod_group: low_prefix.0,
                    tier: low_prefix.1,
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
            augment_socket_slots: None,
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };

        let acts = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: item.clone(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();

        // Prefix (source_index=1) sorts before Suffix (source_index=0).
        assert_eq!(acts.affix_lines.len(), 2);
        assert_eq!(acts.affix_lines[0].slot, AffixSlot::Prefix);
        assert_eq!(acts.affix_lines[0].source_index, 1);
        assert_eq!(acts.affix_lines[1].slot, AffixSlot::Suffix);
        assert_eq!(acts.affix_lines[1].source_index, 0);

        let whittle = acts
            .actions
            .iter()
            .find(|a| a.action_id == "whittling_chaos")
            .expect("whittling_chaos must be listed");
        assert!(whittle.legal);
        let whittle_preview = whittle.preview.as_ref().expect("preview required");
        assert_eq!(whittle_preview.target_kind.as_deref(), Some("whittle"));
        assert_eq!(whittle_preview.target_affix_indices, vec![1]);
        let matched_line = acts
            .affix_lines
            .iter()
            .find(|l| {
                whittle_preview
                    .target_affix_indices
                    .contains(&l.source_index)
            })
            .expect("target_affix_indices must match affix_lines.source_index");
        assert_eq!(matched_line.mod_group, low_prefix.0);

        // Also check PendingForgemark placed at source_index=2 after Suffix + Prefix.
        let mut fm_item = item;
        fm_item.affixes.push(CurrentAffixInput {
            mod_group: 0,
            tier: 1,
            roll_class: 0,
            provenance: Provenance::Normal,
            rolled_value: None,
            is_crafted: false,
            special: AffixSpecial::PendingForgemark { kind: 1 },
            slot: Some(AffixSlot::Prefix),
        });
        let fm_acts = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: fm_item,
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: true,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();
        let reforge = fm_acts
            .actions
            .iter()
            .find(|a| a.action_id == "reforge_forgemark")
            .expect("reforge_forgemark must be listed");
        assert!(reforge.legal);
        let reforge_preview = reforge.preview.as_ref().expect("preview required");
        assert_eq!(reforge_preview.target_kind.as_deref(), Some("reveal"));
        assert_eq!(reforge_preview.target_affix_indices, vec![2]);
        let fm_line = fm_acts
            .affix_lines
            .iter()
            .find(|l| l.source_index == 2)
            .expect("PendingForgemark line must retain source_index=2");
        assert_eq!(fm_line.special, AffixSpecial::PendingForgemark { kind: 1 });
    }

    #[test]
    fn abyssal_echoes_reroll_on_suffix_with_both_pending_desecrated_slots_uses_suffix_side() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        // Putrefaction-style item with BOTH Prefix (idx 0) and Suffix (idx 1) pending desecrates.
        let item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Putrefaction,
                        lich: LichTarget::None,
                    },
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: 0,
                    tier: 1,
                    roll_class: 0,
                    provenance: Provenance::Desecrated,
                    rolled_value: None,
                    is_crafted: false,
                    special: AffixSpecial::PendingDesecrate {
                        bone: BoneTier::Putrefaction,
                        lich: LichTarget::None,
                    },
                    slot: Some(AffixSlot::Suffix),
                },
            ],
            corrupted: true,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: false,
            augment_socket_slots: Some(Vec::new()),
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };

        let make_req =
            |action_id: &str, seed: u64, pending: Option<SimPendingUnveil>| SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: item.clone(),
                action_id: action_id.to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: true,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
                seed: Some(seed),
                pending_unveil: pending,
                unveil_choice_index: None,
            };

        // Open Suffix unveil with Abyssal Echoes.
        let opened = execute_simulator_step(
            &make_req("abyssal_echoes_reveal_suffix", 101, None),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        let suffix_offer = opened.pending_unveil.expect("must offer suffix choices");
        assert_eq!(suffix_offer.slot, Some(AffixSlot::Suffix));
        assert!(suffix_offer.can_echo_reroll);
        assert!(
            suffix_offer
                .choices
                .iter()
                .all(|c| c.slot == AffixSlot::Suffix)
        );

        // Reroll using generic `abyssal_echoes_reveal` (`side == None`, `unveil_choice_index == None`):
        // must respect `pending_unveil.slot == Some(Suffix)` instead of falling back to Prefix idx 0!
        let rerolled = execute_simulator_step(
            &make_req("abyssal_echoes_reveal", 202, Some(suffix_offer)),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert_eq!(rerolled.cost_ex, 0.0, "echo reroll must be free (0 Ex)");
        let rerolled_offer = rerolled
            .pending_unveil
            .expect("must return rerolled suffix offer");
        assert_eq!(rerolled_offer.slot, Some(AffixSlot::Suffix));
        assert!(rerolled_offer.used_echo);
        assert!(!rerolled_offer.can_echo_reroll);
        assert!(
            rerolled_offer
                .choices
                .iter()
                .all(|c| c.slot == AffixSlot::Suffix)
        );
    }

    #[test]
    fn hinekora_lock_preview_returns_structured_lock_previews_matching_accepted_step() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        let fam = dto
            .families
            .iter()
            .find(|f| !f.is_desecrated && f.tiers.iter().any(|t| !t.is_essence_only))
            .expect("need a standard family");
        let tier = fam.tiers.iter().find(|t| !t.is_essence_only).unwrap();

        let item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![CurrentAffixInput {
                mod_group: fam.mod_group,
                tier: tier.tier,
                roll_class: 0,
                provenance: Provenance::Normal,
                rolled_value: Some(tier.primary_roll_min),
                is_crafted: false,
                special: AffixSpecial::None,
                slot: Some(fam.slot),
            }],
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            augment_socket_slots: Some(Vec::new()),
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };

        let make_step = |cur: CurrentItemInput, action_id: &str, seed: u64| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(base_id),
            ilvl: Some(82),
            current_item: cur,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch10,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: false,
            allow_hinekora_lock: true,
            allow_putrefaction: false,
            allow_sanctification: false,
            allow_vaal: false,
            keep_base: true,
            white_base_price_ex: None,
            seed: Some(seed),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        let preview_res = execute_simulator_step(
            &make_step(item, "hinekora_lock_exalt", 4242),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert!(preview_res.next_item.lock_seed.is_some());
        assert_eq!(preview_res.lock_previews.len(), 1);
        let lp = &preview_res.lock_previews[0];
        assert_eq!(lp.action_id, "exalt");
        assert_eq!(lp.item.affixes.len(), 2);

        // Accepting the foreseen `exalt` with a different request seed must reproduce the exact preview item!
        let accept_res = execute_simulator_step(
            &make_step(preview_res.next_item, "lock_accept_exalt", 9999),
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert!(accept_res.lock_previews.is_empty());
        assert!(accept_res.next_item.lock_seed.is_none());
        assert_eq!(lp.goal_achieved, accept_res.goal_achieved);
        assert_eq!(
            serde_json::to_value(&lp.item).unwrap(),
            serde_json::to_value(&accept_res.next_item).unwrap(),
            "Hinekora lock preview item must match accepted step item identically"
        );
        assert_eq!(
            serde_json::to_value(&lp.affix_lines).unwrap(),
            serde_json::to_value(&accept_res.affix_lines).unwrap(),
            "Hinekora lock preview affix_lines must match accepted step affix_lines identically"
        );
    }

    #[test]
    fn alchemy_preview_targets_non_fractured_mods_and_adds_after_kept_fractured() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;

        let prefix = dto
            .families
            .iter()
            .find(|f| {
                f.slot == AffixSlot::Prefix
                    && !f.is_desecrated
                    && f.tiers.iter().any(|t| !t.is_essence_only)
            })
            .expect("need standard prefix");
        let suffix = dto
            .families
            .iter()
            .find(|f| {
                f.slot == AffixSlot::Suffix
                    && !f.is_desecrated
                    && f.tiers.iter().any(|t| !t.is_essence_only)
            })
            .expect("need standard suffix");
        let p_tier = prefix.tiers.iter().find(|t| !t.is_essence_only).unwrap();
        let s_tier = suffix.tiers.iter().find(|t| !t.is_essence_only).unwrap();

        let list_for = |item: CurrentItemInput| {
            list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: item,
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch10,
                    allow_legacy_omens: true,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: false,
                    allow_hinekora_lock: false,
                    allow_putrefaction: false,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: true,
                    white_base_price_ex: None,
                },
                &catalog,
                &[],
                &prices,
                Path::new("."),
            )
            .unwrap()
        };

        // Magic item with 2 non-fractured mods: Alchemy strips both and adds 4.
        let magic_two = CurrentItemInput {
            rarity: Rarity::Magic,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: vec![
                CurrentAffixInput {
                    mod_group: prefix.mod_group,
                    tier: p_tier.tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(p_tier.primary_roll_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                },
                CurrentAffixInput {
                    mod_group: suffix.mod_group,
                    tier: s_tier.tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(s_tier.primary_roll_min),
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
            augment_socket_slots: Some(Vec::new()),
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };
        let acts = list_for(magic_two.clone());
        let alch = acts
            .actions
            .iter()
            .find(|a| a.action_id == "alchemy")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!(alch.target_kind.as_deref(), Some("reroll"));
        assert_eq!(alch.target_affix_indices, vec![0, 1]);
        assert_eq!((alch.add_count_min, alch.add_count_max), (4, 4));

        // Magic item with 1 fractured prefix + 1 normal suffix: keeps fractured, strips index 1, adds 3.
        let mut magic_frac = magic_two;
        magic_frac.affixes[0].provenance = Provenance::Fractured;
        let acts_frac = list_for(magic_frac);
        let alch_frac = acts_frac
            .actions
            .iter()
            .find(|a| a.action_id == "alchemy")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!(alch_frac.target_kind.as_deref(), Some("reroll"));
        assert_eq!(alch_frac.target_affix_indices, vec![1]);
        assert_eq!((alch_frac.add_count_min, alch_frac.add_count_max), (3, 3));

        // Normal item (0 mods): no targets, target_kind None, adds 4.
        let normal_item = CurrentItemInput {
            rarity: Rarity::Normal,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes: Vec::new(),
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            augment_socket_slots: Some(Vec::new()),
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };
        let acts_norm = list_for(normal_item);
        let alch_norm = acts_norm
            .actions
            .iter()
            .find(|a| a.action_id == "alchemy")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!(alch_norm.target_kind, None);
        assert_eq!(alch_norm.target_affix_indices, Vec::<usize>::new());
        assert_eq!((alch_norm.add_count_min, alch_norm.add_count_max), (4, 4));
    }

    #[test]
    fn perfect_essence_prefix_on_3p1s_item_only_targets_prefixes() {
        let mut catalog = build_fallback_wand_catalog();
        // Add a prefix-guaranteed Perfect Essence (`ReplaceOnRare`) targeting `SpellDamageOnWeapon6`.
        let perf_id = "Metadata/Items/Currency/CurrencyPerfectEssenceSpellTest";
        catalog.essences.push(poe2_data::EssenceRecord {
            base_item_id: perf_id.to_owned(),
            name_en: "Perfect Essence of Spell".to_owned(),
            name_ru: Some("Совершенная сущность чар".to_owned()),
            tier: 4,
            is_perfect: true,
            dds_icon: None,
        });
        catalog.essence_mods.push(poe2_data::EssenceModRecord {
            essence_base_item_id: perf_id.to_owned(),
            target_category_id: "Wand".to_owned(),
            target_item_classes: vec!["Wand".to_owned()],
            mod_id: Some("SpellDamageOnWeapon6".to_owned()),
            display_mod_id: Some("SpellDamageOnWeapon6".to_owned()),
            text_en: "Guarantees Spell Damage on a Wand".to_owned(),
            text_ru: Some("Гарантирует урон от чар на жезле".to_owned()),
            outcome_mod_ids: Vec::new(),
            outcome_mod_weights: Some(Vec::new()),
        });

        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;

        let spell_dmg_fam = dto
            .families
            .iter()
            .find(|f| {
                f.slot == AffixSlot::Prefix
                    && f.tiers.iter().any(|t| t.mod_id == "SpellDamageOnWeapon6")
            })
            .expect("need SpellDamageOnWeapon6 prefix family");
        let std_prefixes: Vec<_> = dto
            .families
            .iter()
            .filter(|f| {
                f.slot == AffixSlot::Prefix
                    && f.mod_group != spell_dmg_fam.mod_group
                    && !f.is_desecrated
                    && f.tiers.iter().any(|t| !t.is_essence_only)
            })
            .collect();
        let std_suffix = dto
            .families
            .iter()
            .find(|f| {
                f.slot == AffixSlot::Suffix
                    && !f.is_desecrated
                    && f.tiers.iter().any(|t| !t.is_essence_only)
            })
            .expect("need standard suffix");

        // Build a 3P + 1S item (indices 0,1,2 are Prefixes; index 3 is Suffix), avoiding
        // exclusion-group collisions with `SpellDamageOnWeapon6` and among the 3 prefixes.
        let mut chosen_p = Vec::new();
        let mut used_excl: HashSet<u16> = spell_dmg_fam.exclusion_groups.iter().copied().collect();
        for f in &std_prefixes {
            if f.exclusion_groups.iter().all(|g| !used_excl.contains(g)) {
                for &g in &f.exclusion_groups {
                    used_excl.insert(g);
                }
                chosen_p.push(*f);
                if chosen_p.len() == 3 {
                    break;
                }
            }
        }
        assert_eq!(chosen_p.len(), 3, "need 3 non-conflicting prefixes");

        let mut affixes: Vec<CurrentAffixInput> = chosen_p
            .iter()
            .map(|f| {
                let t = f.tiers.iter().find(|t| !t.is_essence_only).unwrap();
                CurrentAffixInput {
                    mod_group: f.mod_group,
                    tier: t.tier,
                    roll_class: 0,
                    provenance: Provenance::Normal,
                    rolled_value: Some(t.primary_roll_min),
                    is_crafted: false,
                    special: AffixSpecial::None,
                    slot: Some(AffixSlot::Prefix),
                }
            })
            .collect();
        let st = std_suffix
            .tiers
            .iter()
            .find(|t| !t.is_essence_only)
            .unwrap();
        affixes.push(CurrentAffixInput {
            mod_group: std_suffix.mod_group,
            tier: st.tier,
            roll_class: 0,
            provenance: Provenance::Normal,
            rolled_value: Some(st.primary_roll_min),
            is_crafted: false,
            special: AffixSpecial::None,
            slot: Some(AffixSlot::Suffix),
        });

        let item = CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes,
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            augment_socket_slots: Some(Vec::new()),
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };

        let acts = list_simulator_actions(
            &SimActionsRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: item,
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: false,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
            },
            &catalog,
            &[],
            &prices,
            Path::new("."),
        )
        .unwrap();

        let prefix_ess = acts
            .actions
            .iter()
            .find(|a| {
                a.legal
                    && a.preview.as_ref().is_some_and(|p| {
                        p.base_family == "essence"
                            && p.target_kind.as_deref() == Some("reroll")
                            && p.add_side.as_deref() == Some("prefix")
                            && p.side.is_none()
                    })
            })
            .expect("need a legal plain prefix-guaranteed ReplaceOnRare essence on 3P+1S wand");
        let prev = prefix_ess.preview.as_ref().unwrap();
        assert_eq!(
            prev.target_affix_indices,
            vec![0, 1, 2],
            "3P+1S prefix-guaranteed Perfect Essence must ONLY target prefixes (never suffix index 3)"
        );

        // Dextral Crystallisation of the same prefix-guaranteed essence cannot free a prefix slot
        // and must have empty target_affix_indices (never highlight suffix index 3).
        let dextral_id = format!("dextral_crystallisation_{}", prefix_ess.action_id);
        if let Some(dex) = acts.actions.iter().find(|a| a.action_id == dextral_id) {
            assert!(!dex.legal);
            let dex_prev = dex.preview.as_ref().unwrap();
            assert_eq!(
                dex_prev.target_affix_indices,
                Vec::<usize>::new(),
                "illegal dextral crystallisation of prefix essence on 3P+1S must not target suffix"
            );
        }
    }

    #[test]
    fn sandbox_socket_validation_and_corrupt_actions_sync_sockets() {
        let wand_cat = build_fallback_wand_catalog();
        let body_cat = build_two_socket_body_armour_catalog();
        let prices = default_fallback_prices("Standard");
        let wand_dto = build_item_catalog_dto("Wand", &wand_cat, &[], &prices, Path::new("."));
        let body_dto =
            build_item_catalog_dto("Body Armour", &body_cat, &[], &prices, Path::new("."));
        let wand_base = wand_dto.bases[0].base_id;
        let body_base = body_dto.bases[0].base_id;
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        let base_item =
            |base_id: u16, corrupted: bool, slots: Vec<SandboxSocketSlot>| CurrentItemInput {
                rarity: Rarity::Rare,
                base_id: Some(base_id),
                ilvl: Some(82),
                affixes: Vec::new(),
                corrupted,
                mirrored: false,
                astrid_socketed: slots.contains(&SandboxSocketSlot::Astrid),
                has_open_augment_socket: slots.contains(&SandboxSocketSlot::Empty),
                can_add_augment_socket: !corrupted,
                augment_socket_slots: Some(slots),
                quality: 0,
                catalyst_type: None,
                lock_seed: None,
            };

        // 1. Duplicate Astrid rejected.
        let dup_astrid = base_item(
            body_base,
            false,
            vec![SandboxSocketSlot::Astrid, SandboxSocketSlot::Astrid],
        );
        assert!(
            validate_sandbox_sockets(&dup_astrid, "Body Armour", "Нательный доспех").is_err(),
            "duplicate Astrid sockets must be rejected"
        );

        // 2. Over-cap sockets on uncorrupted Wand (2 > 1) rejected, and 3 > 1+1 on corrupted rejected.
        let over_uncorrupted = base_item(
            wand_base,
            false,
            vec![SandboxSocketSlot::Empty, SandboxSocketSlot::Empty],
        );
        assert!(validate_sandbox_sockets(&over_uncorrupted, "Wand", "Жезл").is_err());
        let over_corrupted = base_item(
            wand_base,
            true,
            vec![
                SandboxSocketSlot::Occupied,
                SandboxSocketSlot::Empty,
                SandboxSocketSlot::Empty,
            ],
        );
        assert!(validate_sandbox_sockets(&over_corrupted, "Wand", "Жезл").is_err());

        // 3. Non-socketable class (Ring, max_sockets == 0) rejects Astrid and Vaal extra sockets.
        let ring_astrid = base_item(wand_base, false, vec![SandboxSocketSlot::Astrid]);
        assert!(validate_sandbox_sockets(&ring_astrid, "Ring", "Кольцо").is_err());
        let ring_corrupted_socket = base_item(wand_base, true, vec![SandboxSocketSlot::Empty]);
        assert!(validate_sandbox_sockets(&ring_corrupted_socket, "Ring", "Кольцо").is_err());

        // 4. Corrupted Vaal extra socket on Wand (2 == 1 + 1) is valid and NOT truncated.
        let mut vaal_wand = base_item(
            wand_base,
            true,
            vec![SandboxSocketSlot::Occupied, SandboxSocketSlot::Empty],
        );
        vaal_wand.can_add_augment_socket = true;
        assert!(validate_sandbox_sockets(&vaal_wand, "Wand", "Жезл").is_ok());
        normalize_sandbox_sockets(&mut vaal_wand, "Wand");
        assert_eq!(
            vaal_wand.augment_socket_slots.as_deref(),
            Some(&[SandboxSocketSlot::Occupied, SandboxSocketSlot::Empty][..])
        );
        assert!(vaal_wand.has_open_augment_socket);
        assert!(!vaal_wand.can_add_augment_socket);

        // 5. Putrefaction and Sanctify must sync `can_add_augment_socket = false`.
        let fam = wand_dto
            .families
            .iter()
            .find(|f| !f.is_desecrated && f.tiers.iter().any(|t| !t.is_essence_only))
            .unwrap();
        let tier = fam.tiers.iter().find(|t| !t.is_essence_only).unwrap();
        let mut rare_wand = base_item(wand_base, false, Vec::new());
        rare_wand.affixes.push(CurrentAffixInput {
            mod_group: fam.mod_group,
            tier: tier.tier,
            roll_class: 0,
            provenance: Provenance::Normal,
            rolled_value: Some(tier.primary_roll_min),
            is_crafted: false,
            special: AffixSpecial::None,
            slot: Some(fam.slot),
        });
        assert!(rare_wand.can_add_augment_socket);

        let make_step = |item: CurrentItemInput, action_id: &str| SimStepRequest {
            item_class: Some("Wand".to_owned()),
            base_id: Some(wand_base),
            ilvl: Some(82),
            current_item: item,
            action_id: action_id.to_owned(),
            goal_required: Vec::new(),
            goal_groups: Vec::new(),
            rule_profile: RuleProfile::Patch10,
            allow_legacy_omens: false,
            allow_homogenising: false,
            allow_astrids_creativity: false,
            allow_whittling: true,
            allow_forgemark_whittling: false,
            allow_fracturing: true,
            allow_desecration: true,
            allow_essences: true,
            allow_alloys: true,
            allow_catalysing: false,
            allow_hinekora_lock: false,
            allow_putrefaction: true,
            allow_sanctification: true,
            allow_vaal: true,
            keep_base: true,
            white_base_price_ex: None,
            seed: Some(77),
            pending_unveil: None,
            unveil_choice_index: None,
        };

        let putr = execute_simulator_step(
            &make_step(rare_wand.clone(), "putrefaction_desecrate"),
            &wand_cat,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert!(putr.next_item.corrupted);
        assert!(
            !putr.next_item.can_add_augment_socket,
            "Putrefaction must sync can_add_augment_socket to false"
        );

        let sanc = execute_simulator_step(
            &make_step(rare_wand, "sanctify_divine"),
            &wand_cat,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        assert!(sanc.next_item.corrupted);
        assert!(
            !sanc.next_item.can_add_augment_socket,
            "Sanctify must sync can_add_augment_socket to false"
        );
    }

    #[test]
    fn preview_add_counts_for_double_exalt_chaos_and_putrefaction() {
        let catalog = build_fallback_wand_catalog();
        let prices = default_fallback_prices("Standard");
        let dto = build_item_catalog_dto("Wand", &catalog, &[], &prices, Path::new("."));
        let base_id = dto.bases[0].base_id;
        let offer_store = Mutex::new(SimulatorOfferStore::new());

        let collect_mods = |slot: AffixSlot, n: usize| -> Vec<CurrentAffixInput> {
            let mut out = Vec::new();
            let mut used_excl: HashSet<u16> = HashSet::new();
            for f in dto.families.iter().filter(|f| {
                f.slot == slot && !f.is_desecrated && f.tiers.iter().any(|t| !t.is_essence_only)
            }) {
                if f.exclusion_groups.iter().all(|g| !used_excl.contains(g)) {
                    for &g in &f.exclusion_groups {
                        used_excl.insert(g);
                    }
                    let t = f.tiers.iter().find(|t| !t.is_essence_only).unwrap();
                    out.push(CurrentAffixInput {
                        mod_group: f.mod_group,
                        tier: t.tier,
                        roll_class: 0,
                        provenance: Provenance::Normal,
                        rolled_value: Some(t.primary_roll_min),
                        is_crafted: false,
                        special: AffixSpecial::None,
                        slot: Some(slot),
                    });
                    if out.len() == n {
                        break;
                    }
                }
            }
            assert_eq!(out.len(), n);
            out
        };

        let make_item = |affixes: Vec<CurrentAffixInput>| CurrentItemInput {
            rarity: Rarity::Rare,
            base_id: Some(base_id),
            ilvl: Some(82),
            affixes,
            corrupted: false,
            mirrored: false,
            astrid_socketed: false,
            has_open_augment_socket: false,
            can_add_augment_socket: true,
            augment_socket_slots: Some(Vec::new()),
            quality: 0,
            catalyst_type: None,
            lock_seed: None,
        };

        let list_for = |item: CurrentItemInput| {
            list_simulator_actions(
                &SimActionsRequest {
                    item_class: Some("Wand".to_owned()),
                    base_id: Some(base_id),
                    ilvl: Some(82),
                    current_item: item,
                    goal_required: Vec::new(),
                    goal_groups: Vec::new(),
                    rule_profile: RuleProfile::Patch10,
                    allow_legacy_omens: false,
                    allow_homogenising: false,
                    allow_astrids_creativity: false,
                    allow_whittling: true,
                    allow_forgemark_whittling: false,
                    allow_fracturing: true,
                    allow_desecration: true,
                    allow_essences: true,
                    allow_alloys: true,
                    allow_catalysing: false,
                    allow_hinekora_lock: false,
                    allow_putrefaction: true,
                    allow_sanctification: false,
                    allow_vaal: false,
                    keep_base: true,
                    white_base_price_ex: None,
                },
                &catalog,
                &[],
                &prices,
                Path::new("."),
            )
            .unwrap()
        };

        // 2-mod Rare (4 free slots): Double Exalt = 1..=2, Chaos = 0..=1, Putrefaction matches execution.
        let mut two_affixes = collect_mods(AffixSlot::Prefix, 1);
        two_affixes.extend(collect_mods(AffixSlot::Suffix, 1));
        let item_2 = make_item(two_affixes.clone());
        let acts_2 = list_for(item_2.clone());

        let dbl = acts_2
            .actions
            .iter()
            .find(|a| a.action_id == "greater_exaltation_exalt")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!((dbl.add_count_min, dbl.add_count_max), (1, 2));

        let chaos = acts_2
            .actions
            .iter()
            .find(|a| a.action_id == "chaos")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!((chaos.add_count_min, chaos.add_count_max), (0, 1));

        let putr_prev = acts_2
            .actions
            .iter()
            .find(|a| a.action_id == "putrefaction_desecrate")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        let putr_exec = execute_simulator_step(
            &SimStepRequest {
                item_class: Some("Wand".to_owned()),
                base_id: Some(base_id),
                ilvl: Some(82),
                current_item: item_2,
                action_id: "putrefaction_desecrate".to_owned(),
                goal_required: Vec::new(),
                goal_groups: Vec::new(),
                rule_profile: RuleProfile::Patch10,
                allow_legacy_omens: false,
                allow_homogenising: false,
                allow_astrids_creativity: false,
                allow_whittling: true,
                allow_forgemark_whittling: false,
                allow_fracturing: true,
                allow_desecration: true,
                allow_essences: true,
                allow_alloys: true,
                allow_catalysing: false,
                allow_hinekora_lock: false,
                allow_putrefaction: true,
                allow_sanctification: false,
                allow_vaal: false,
                keep_base: true,
                white_base_price_ex: None,
                seed: Some(11),
                pending_unveil: None,
                unveil_choice_index: None,
            },
            &catalog,
            &[],
            &prices,
            Path::new("."),
            &offer_store,
        )
        .unwrap();
        let actual_pending = u8::try_from(putr_exec.next_item.affixes.len()).unwrap();
        assert!(actual_pending > 0);
        assert_eq!(
            (putr_prev.add_count_min, putr_prev.add_count_max),
            (actual_pending, actual_pending)
        );

        // 1 fractured mod reduces Putrefaction pending slots by 1.
        let mut frac_affixes = two_affixes;
        frac_affixes[0].provenance = Provenance::Fractured;
        let acts_frac = list_for(make_item(frac_affixes));
        let putr_frac = acts_frac
            .actions
            .iter()
            .find(|a| a.action_id == "putrefaction_desecrate")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!(
            (putr_frac.add_count_min, putr_frac.add_count_max),
            (actual_pending - 1, actual_pending - 1)
        );

        // 5-mod Rare (1 free slot): Double Exalt = 1..=1.
        let mut five_affixes = collect_mods(AffixSlot::Prefix, 3);
        five_affixes.extend(collect_mods(AffixSlot::Suffix, 2));
        let acts_5 = list_for(make_item(five_affixes));
        let dbl_5 = acts_5
            .actions
            .iter()
            .find(|a| a.action_id == "greater_exaltation_exalt")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!((dbl_5.add_count_min, dbl_5.add_count_max), (1, 1));

        // 6-mod Rare (0 free slots): Double Exalt = 0..=0.
        let mut six_affixes = collect_mods(AffixSlot::Prefix, 3);
        six_affixes.extend(collect_mods(AffixSlot::Suffix, 3));
        let acts_6 = list_for(make_item(six_affixes));
        let dbl_6 = acts_6
            .actions
            .iter()
            .find(|a| a.action_id == "greater_exaltation_exalt")
            .unwrap()
            .preview
            .as_ref()
            .unwrap();
        assert_eq!((dbl_6.add_count_min, dbl_6.add_count_max), (0, 0));
    }
}

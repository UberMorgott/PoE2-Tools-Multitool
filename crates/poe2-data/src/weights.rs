use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dat64::{CatalogData, ModRecord};
use crate::error::{DataError, Result};

/// Provenance confidence level for a mod spawn weight.
#[derive(Copy, Clone, Eq, PartialEq, Debug, Serialize, Deserialize)]
pub enum WeightConfidence {
    Exact,
    CommunityMeasured,
    CalibratedEstimate,
    ManualOverride,
}

impl WeightConfidence {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::CommunityMeasured => "community_measured",
            Self::CalibratedEstimate => "calibrated_estimate",
            Self::ManualOverride => "manual_override",
        }
    }

    #[must_use]
    pub fn from_db_str(s: &str) -> Self {
        match s {
            "exact" => Self::Exact,
            "community_measured" => Self::CommunityMeasured,
            "manual_override" => Self::ManualOverride,
            _ => Self::CalibratedEstimate,
        }
    }
}

/// Single versioned spawn-weight entry scoped to `(mod_id, base_tag)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightEntry {
    pub mod_id: String,
    pub base_tag: String,
    pub weight: f64,
    pub source: String,
    pub patch: String,
    pub confidence: WeightConfidence,
    pub manual_override: bool,
}

impl WeightEntry {
    /// Validates finite non-negative weight and non-empty keys.
    ///
    /// # Errors
    /// Returns [`DataError::Validation`] if keys are empty or `weight` is negative/non-finite.
    pub fn validate(&self) -> Result<()> {
        if self.mod_id.is_empty() || self.base_tag.is_empty() {
            return Err(DataError::Validation(
                "weight entry requires non-empty mod_id and base_tag".to_owned(),
            ));
        }
        if !self.weight.is_finite() || self.weight < 0.0 {
            return Err(DataError::Validation(format!(
                "invalid weight {} for ({}, {})",
                self.weight, self.mod_id, self.base_tag
            )));
        }
        Ok(())
    }
}

/// Versioned community weight overlay bundle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightOverlay {
    pub source: String,
    pub patch: String,
    pub entries: Vec<WeightEntry>,
}

impl WeightOverlay {
    /// Deserializes and validates a JSON weight overlay (community entries must have
    /// `manual_override == false`).
    ///
    /// # Errors
    /// Returns an error on JSON parse failure or invalid weight entries.
    pub fn from_json_str(json: &str) -> Result<Self> {
        let overlay: Self = serde_json::from_str(json)?;
        overlay.validate()?;
        Ok(overlay)
    }

    /// Validates all entries in this community overlay.
    ///
    /// # Errors
    /// Returns [`DataError::Validation`] if any entry is invalid or marked `manual_override = true`.
    pub fn validate(&self) -> Result<()> {
        if self.source.is_empty() || self.patch.is_empty() {
            return Err(DataError::Validation(
                "weight overlay requires non-empty source and patch".to_owned(),
            ));
        }
        for entry in &self.entries {
            entry.validate()?;
            if entry.manual_override {
                return Err(DataError::Validation(format!(
                    "community weight overlay cannot contain manual_override=true entry ({}, {})",
                    entry.mod_id, entry.base_tag
                )));
            }
        }
        Ok(())
    }

    /// Serializes this overlay to pretty JSON.
    ///
    /// # Errors
    /// Returns [`DataError::Json`] if serialization fails.
    pub fn to_json_string(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)?)
    }
}

/// Resolved effective spawn eligibility and weight for a mod on a specific item base.
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvedWeight {
    /// Confirmed numerical weight (manual override, community overlay, or explicit non-binary weight).
    Known {
        weight: f64,
        source: String,
        patch: String,
        confidence: WeightConfidence,
        manual_override: bool,
    },
    /// Explicitly forbidden on this base by a `weight == 0` client spawn-weight rule
    /// (e.g. `no_lightning_spell_mods` on Bone Wand).
    Forbidden { matched_tag: String },
    /// Eligible on this base according to client `.datc64` availability (`1` or stripped `-1`),
    /// but the true numerical server weight is unknown (requires community overlay or manual entry).
    EligibleUnknownWeight { matched_tag: String },
    /// No rule matched this item's tag set.
    Missing,
}

impl ResolvedWeight {
    #[must_use]
    pub const fn weight_or_zero(&self) -> f64 {
        match self {
            Self::Known { weight, .. } => *weight,
            Self::Forbidden { .. } | Self::EligibleUnknownWeight { .. } | Self::Missing => 0.0,
        }
    }

    #[must_use]
    pub const fn is_eligible(&self) -> bool {
        match self {
            Self::Known { weight, .. } => *weight > 0.0,
            Self::EligibleUnknownWeight { .. } => true,
            Self::Forbidden { .. } | Self::Missing => false,
        }
    }
}

/// Resolves the effective spawn eligibility & weight for `mod_rec` on an item with ordered
/// `base_tags`, following exact priority:
/// 1. Client `.datc64` `spawn_weights` forbidding rules (`weight == 0` -> `Forbidden`) in rule order.
/// 2. User manual override (`manual_override == true`) on any matching tag.
/// 3. Community overlay weight on matching tag.
/// 4. Client `.datc64` positive rule (`weight > 1` -> `Known`, `weight == 1 || weight == -1` ->
///    `EligibleUnknownWeight` because `PoE` 2 scrubs server weights to binary availability flags).
#[must_use]
pub fn resolve_effective_weight(
    mod_rec: &ModRecord,
    base_tags: &[String],
    overlay_entries: &[WeightEntry],
) -> ResolvedWeight {
    let mut manual_by_tag: HashMap<&str, &WeightEntry> = HashMap::new();
    let mut community_by_tag: HashMap<&str, &WeightEntry> = HashMap::new();
    for entry in overlay_entries {
        if entry.mod_id != mod_rec.id {
            continue;
        }
        if entry.manual_override {
            manual_by_tag.insert(entry.base_tag.as_str(), entry);
        } else {
            community_by_tag.insert(entry.base_tag.as_str(), entry);
        }
    }

    // 1. Evaluate client spawn_weights in rule order first so base-specific bans (`weight == 0`,
    // including mods removed from a class pool in a newer game patch like PoE 2 1.0) are never
    // resurrected by stale manual overrides.
    let base_tag_set: HashSet<&str> = base_tags.iter().map(String::as_str).collect();
    let matched_client_rule = mod_rec
        .spawn_weights
        .iter()
        .find(|rule| base_tag_set.contains(rule.tag_id.as_str()) || rule.tag_id == "default");

    if let Some(rule) = matched_client_rule
        && rule.weight == 0
    {
        return ResolvedWeight::Forbidden {
            matched_tag: rule.tag_id.clone(),
        };
    }

    // 2. Explicit user manual override wins across matching tags in item tag order for eligible mods.
    for tag in base_tags {
        if let Some(entry) = manual_by_tag.get(tag.as_str()) {
            return ResolvedWeight::Known {
                weight: entry.weight,
                source: entry.source.clone(),
                patch: entry.patch.clone(),
                confidence: WeightConfidence::ManualOverride,
                manual_override: true,
            };
        }
    }

    // 3. Community overlay (only after confirming client rules do not forbid this mod on this base).
    for tag in base_tags {
        if let Some(entry) = community_by_tag.get(tag.as_str()) {
            return ResolvedWeight::Known {
                weight: entry.weight,
                source: entry.source.clone(),
                patch: entry.patch.clone(),
                confidence: entry.confidence,
                manual_override: false,
            };
        }
    }

    // 4. Client `.datc64` availability vs numerical weight.
    if let Some(rule) = matched_client_rule {
        if rule.weight > 1 {
            return ResolvedWeight::Known {
                weight: f64::from(rule.weight),
                source: "client_dat64".to_owned(),
                patch: "live".to_owned(),
                confidence: WeightConfidence::Exact,
                manual_override: false,
            };
        }
        return ResolvedWeight::EligibleUnknownWeight {
            matched_tag: rule.tag_id.clone(),
        };
    }

    ResolvedWeight::Missing
}

pub const WEIGHT_PACK_VERSION: u32 = 1;

const fn default_weight_pack_version() -> u32 {
    WEIGHT_PACK_VERSION
}

fn default_community_pack_source() -> String {
    "community_pack".to_owned()
}

const fn default_community_confidence() -> WeightConfidence {
    WeightConfidence::CommunityMeasured
}

/// Single entry inside a portable JSON [`WeightPackDto`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightPackEntryDto {
    pub mod_id: String,
    pub base_tag: String,
    pub weight: f64,
    #[serde(default = "default_community_confidence")]
    pub confidence: WeightConfidence,
}

/// Portable JSON weight-pack payload for `GET /api/weights/export` and `POST /api/weights/import`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeightPackDto {
    #[serde(default = "default_weight_pack_version")]
    pub version: u32,
    pub patch: String,
    #[serde(default = "default_community_pack_source")]
    pub source: String,
    pub entries: Vec<WeightPackEntryDto>,
}

impl WeightPackDto {
    /// Builds an exportable weight pack from persisted SQLite entries, deduplicating
    /// `(mod_id, base_tag)` with manual overrides taking precedence over community entries.
    #[must_use]
    pub fn from_persisted_entries(patch: &str, entries: &[WeightEntry]) -> Self {
        let mut by_key: std::collections::BTreeMap<(String, String), WeightPackEntryDto> =
            std::collections::BTreeMap::new();
        for e in entries {
            if !e.manual_override {
                by_key.insert(
                    (e.mod_id.clone(), e.base_tag.clone()),
                    WeightPackEntryDto {
                        mod_id: e.mod_id.clone(),
                        base_tag: e.base_tag.clone(),
                        weight: e.weight,
                        confidence: e.confidence,
                    },
                );
            }
        }
        for e in entries {
            if e.manual_override {
                by_key.insert(
                    (e.mod_id.clone(), e.base_tag.clone()),
                    WeightPackEntryDto {
                        mod_id: e.mod_id.clone(),
                        base_tag: e.base_tag.clone(),
                        weight: e.weight,
                        confidence: WeightConfidence::CommunityMeasured,
                    },
                );
            }
        }
        Self {
            version: WEIGHT_PACK_VERSION,
            patch: patch.to_owned(),
            source: "community_pack".to_owned(),
            entries: by_key.into_values().collect(),
        }
    }

    /// Validates this imported pack (schema version, finite non-negative weights, no duplicate
    /// `(mod_id, base_tag)` keys) and converts it into a [`WeightOverlay`] with server-enforced
    /// `source = "community_pack"` and `manual_override = false`.
    ///
    /// # Errors
    /// Returns [`DataError::Validation`] if the pack is malformed, empty, or contains duplicates.
    pub fn to_community_overlay(&self) -> Result<WeightOverlay> {
        if self.version != WEIGHT_PACK_VERSION {
            return Err(DataError::Validation(format!(
                "unsupported weight pack version {} (expected {WEIGHT_PACK_VERSION})",
                self.version
            )));
        }
        let patch = self.patch.trim();
        if patch.is_empty() {
            return Err(DataError::Validation(
                "weight pack requires a non-empty patch".to_owned(),
            ));
        }
        if self.entries.is_empty() {
            return Err(DataError::Validation(
                "weight pack contains no entries".to_owned(),
            ));
        }
        let mut seen: HashSet<(&str, &str)> = HashSet::with_capacity(self.entries.len());
        let mut out = Vec::with_capacity(self.entries.len());
        for item in &self.entries {
            let mod_id = item.mod_id.trim();
            let base_tag = item.base_tag.trim();
            if mod_id.is_empty() || base_tag.is_empty() {
                return Err(DataError::Validation(
                    "weight pack entry requires non-empty mod_id and base_tag".to_owned(),
                ));
            }
            if !item.weight.is_finite() || item.weight < 0.0 {
                return Err(DataError::Validation(format!(
                    "invalid weight {} for ({mod_id}, {base_tag})",
                    item.weight
                )));
            }
            if !seen.insert((mod_id, base_tag)) {
                return Err(DataError::Validation(format!(
                    "duplicate weight pack entry ({mod_id}, {base_tag})"
                )));
            }
            let conf = match item.confidence {
                WeightConfidence::ManualOverride => WeightConfidence::CommunityMeasured,
                other => other,
            };
            out.push(WeightEntry {
                mod_id: mod_id.to_owned(),
                base_tag: base_tag.to_owned(),
                weight: item.weight,
                source: "community_pack".to_owned(),
                patch: patch.to_owned(),
                confidence: conf,
                manual_override: false,
            });
        }
        let overlay = WeightOverlay {
            source: "community_pack".to_owned(),
            patch: patch.to_owned(),
            entries: out,
        };
        overlay.validate()?;
        Ok(overlay)
    }
}

/// Returns `true` when every stat-bearing mod in `series` has a strictly negative primary stat
/// (`max <= 0 && min < 0`), indicating a reduction series where more-negative values are stronger.
#[must_use]
pub fn is_negative_primary_series(series: &[&ModRecord]) -> bool {
    let mut saw_stat = false;
    for m in series {
        if let Some(s0) = m.stats.first() {
            saw_stat = true;
            if !(s0.max <= 0 && s0.min < 0) {
                return false;
            }
        }
    }
    saw_stat
}

fn is_min_max_stat_pair(m: &ModRecord) -> bool {
    m.stats.len() >= 2
        && m.stats[0].stat_id.contains("minimum")
        && m.stats[1].stat_id.contains("maximum")
}

fn compare_mod_stats_best_first(a: &ModRecord, b: &ModRecord, negative_primary: bool) -> Ordering {
    if is_min_max_stat_pair(a) && is_min_max_stat_pair(b) {
        let a_sum_max = i64::from(a.stats[0].max) + i64::from(a.stats[1].max);
        let b_sum_max = i64::from(b.stats[0].max) + i64::from(b.stats[1].max);
        let a_sum_min = i64::from(a.stats[0].min) + i64::from(a.stats[1].min);
        let b_sum_min = i64::from(b.stats[0].min) + i64::from(b.stats[1].min);
        let ord = b_sum_max
            .cmp(&a_sum_max)
            .then_with(|| b_sum_min.cmp(&a_sum_min))
            .then_with(|| b.stats[1].max.cmp(&a.stats[1].max))
            .then_with(|| b.stats[0].max.cmp(&a.stats[0].max));
        if ord != Ordering::Equal {
            return ord;
        }
    }

    let max_len = a.stats.len().max(b.stats.len());
    for i in 0..max_len {
        let a_st = a.stats.get(i);
        let b_st = b.stats.get(i);
        let (a_min, a_max) = a_st.map_or((0, 0), |s| (s.min, s.max));
        let (b_min, b_max) = b_st.map_or((0, 0), |s| (s.min, s.max));

        let neg = if i == 0 {
            negative_primary
        } else {
            a_st.is_some_and(|s| s.max <= 0 && s.min < 0)
                && b_st.is_some_and(|s| s.max <= 0 && s.min < 0)
        };

        let ord = if neg {
            // More negative reduction magnitude is stronger (e.g. -60..-56 beats -40..-36).
            a_min.cmp(&b_min).then_with(|| a_max.cmp(&b_max))
        } else {
            b_max.cmp(&a_max).then_with(|| b_min.cmp(&a_min))
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

/// Compares two mods within the same family best-first (`Ordering::Less` means `a` is stronger /
/// higher tier than `b`) without blind global `abs()`.
///
/// - Compares sign-aware stat strength first (`negative_primary = true` ranks larger reduction
///   magnitude first; min+max pairs compare combined `stats[0] + stats[1]`; otherwise higher
///   `max`/`min` wins across primary and secondary stats) so higher-level lower-roll Essence/Alloy
///   mods never outrank a stronger natural tier.
/// - Breaks ties by higher `level`, then deterministic `mod_id`.
#[must_use]
pub fn compare_mod_tier_strength(a: &ModRecord, b: &ModRecord, negative_primary: bool) -> Ordering {
    compare_mod_stats_best_first(a, b, negative_primary)
        .then_with(|| b.level.cmp(&a.level))
        .then_with(|| a.id.cmp(&b.id))
}

/// Sorts a family's mods best-first (`T1` at index `0`) using [`compare_mod_tier_strength`] with
/// series-level negative-sign detection via [`is_negative_primary_series`].
pub fn sort_series_best_first(series: &mut [&ModRecord]) {
    let negative_primary = is_negative_primary_series(series);
    series.sort_by(|a, b| compare_mod_tier_strength(a, b, negative_primary));
}

/// Principled `PoE` 2 family & tier rarity curve estimator used ONLY for mods whose live client
/// `.datc64` weight was scrubbed to binary availability (`EligibleUnknownWeight`) and which have
/// neither a manual override nor a community-pack entry.
///
/// `all_mods_in_family` is ranked strongest-first (`T1` = index `0`, lowest tier = last index)
/// via [`compare_mod_tier_strength`] so rarer top tiers receive lower spawn weight than common low tiers.
#[must_use]
pub fn calibrated_tier_weight(mod_record: &ModRecord, all_mods_in_family: &[&ModRecord]) -> f64 {
    if mod_record.is_essence_only {
        return 0.0;
    }

    let is_desecrated =
        mod_record.domain == 28 || mod_record.tags.iter().any(|t| t == "desecrated");

    // Classify family rarity bracket `(t1_weight, lowest_tier_weight)` from primary stat IDs / tags.
    let (t1_w, low_w, single_uses_t1) = classify_family_weight_curve(mod_record, is_desecrated);

    let total = all_mods_in_family.len();
    if total <= 1 {
        return if single_uses_t1 {
            t1_w
        } else {
            round_weight_step(f64::midpoint(t1_w, low_w))
        };
    }

    // Determine strongest-first rank of `mod_record` within `all_mods_in_family`.
    let negative_primary = is_negative_primary_series(all_mods_in_family);
    let mut rank = 0usize;
    for m in all_mods_in_family {
        if m.id == mod_record.id {
            continue;
        }
        if compare_mod_tier_strength(m, mod_record, negative_primary).is_lt() {
            rank += 1;
        }
    }

    let frac = (rank.min(total - 1) as f64) / ((total - 1) as f64);
    let raw = t1_w + (low_w - t1_w) * frac.powf(0.85);
    round_weight_step(raw)
}

fn round_weight_step(raw: f64) -> f64 {
    ((raw / 5.0).round() * 5.0).max(25.0)
}

fn classify_family_weight_curve(mod_record: &ModRecord, is_desecrated: bool) -> (f64, f64, bool) {
    let first_stat = mod_record
        .stats
        .first()
        .map_or("", |s| s.stat_id.as_str())
        .to_ascii_lowercase();
    let has_tag = |needle: &str| mod_record.tags.iter().any(|t| t == needle);

    // +Level of Spell / Projectile / Melee / Minion / All Skills (rarest chase mods in PoE 2).
    if first_stat.contains("gem_level") || first_stat.contains("skill_level") || has_tag("gem") {
        return if is_desecrated {
            (100.0, 200.0, true)
        } else {
            (50.0, 150.0, true)
        };
    }

    // Gain % of Damage as Extra Elemental / Chaos / Physical.
    if first_stat.contains("gain_as_")
        || first_stat.contains("as_extra_")
        || first_stat.contains("extra_lightning")
        || first_stat.contains("extra_cold")
        || first_stat.contains("extra_fire")
        || first_stat.contains("extra_chaos")
    {
        return (200.0, 400.0, true);
    }

    if is_desecrated {
        if first_stat.contains("speed")
            || first_stat.contains("critical")
            || first_stat.contains("damage")
            || has_tag("damage")
            || has_tag("critical")
            || has_tag("speed")
        {
            return (250.0, 420.0, false);
        }
        return (300.0, 500.0, false);
    }

    // Movement Speed & Spirit (high-demand chase mods on Boots / Amulets / Body Armour / Sceptres).
    if first_stat.contains("movement_velocity") || first_stat.contains("spirit") {
        return (200.0, 500.0, true);
    }

    // Cast Speed, Attack Speed, Critical Strike Chance / Bonus.
    if first_stat.contains("cast_speed")
        || first_stat.contains("attack_speed")
        || first_stat.contains("critical_strike")
        || has_tag("speed")
        || has_tag("critical")
    {
        return (250.0, 600.0, false);
    }

    // Offensive damage mods (Spell, Physical, Elemental, Chaos, Minion, Flat Added Damage).
    if first_stat.contains("_damage") || first_stat.contains("damage_+") || has_tag("damage") {
        return (300.0, 800.0, false);
    }

    // Core defensive / resource / resistance / attribute pools.
    if first_stat.contains("maximum_life")
        || first_stat.contains("maximum_mana")
        || first_stat.contains("energy_shield")
        || first_stat.contains("evasion")
        || first_stat.contains("physical_damage_reduction_rating")
        || first_stat.contains("armour")
        || first_stat.contains("resistance")
        || first_stat.contains("additional_intelligence")
        || first_stat.contains("additional_strength")
        || first_stat.contains("additional_dexterity")
        || first_stat.contains("all_attributes")
        || first_stat.contains("regeneration")
        || has_tag("life")
        || has_tag("mana")
        || has_tag("defences")
        || has_tag("elemental")
        || has_tag("attribute")
    {
        return (700.0, 1200.0, false);
    }

    // General utility (accuracy, stun, leech, light radius, requirements, etc.).
    (400.0, 900.0, false)
}

/// Perturbs ONLY the target mod subset's weights by `delta_pct` (e.g. `+15.0` or `-15.0`)
/// while holding non-target pool weights fixed so normalized hit probabilities actually shift.
/// Returns a fresh vector without mutating inputs or persisted storage.
///
/// # Errors
/// Returns [`DataError::Validation`] if `delta_pct` is non-finite, below `-100.0`, or if any
/// perturbed weight overflows `f64`.
pub fn perturb_subset(
    entries: &[WeightEntry],
    target_mod_ids: &[&str],
    delta_pct: f64,
) -> Result<Vec<WeightEntry>> {
    if !delta_pct.is_finite() || delta_pct < -100.0 {
        return Err(DataError::Validation(format!(
            "invalid perturbation percentage {delta_pct} (must be finite and >= -100)"
        )));
    }
    let scale = (1.0 + delta_pct / 100.0).max(0.0);
    let targets: HashSet<&str> = target_mod_ids.iter().copied().collect();

    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut cloned = entry.clone();
        if targets.contains(cloned.mod_id.as_str()) {
            let scaled = cloned.weight * scale;
            if !scaled.is_finite() || scaled < 0.0 {
                return Err(DataError::Validation(format!(
                    "perturbed weight overflow for ({}, {})",
                    cloned.mod_id, cloned.base_tag
                )));
            }
            cloned.weight = scaled;
        }
        out.push(cloned);
    }
    Ok(out)
}

/// Public Craft of Exile `PoE` 2 modifier weight dataset (covers all item classes in 1 request).
pub const CRAFT_OF_EXILE_POE2_URL: &str =
    "https://www.craftofexile.com/json/poe2/main/poec_data.json";

/// Key `poe2db.tw` class pages (`(url_slug, canonical_base_tag)`) supplying fresh `PoE` 2 `1.0`
/// `ModsView` weights (including the 4-way Shield split and new 1.0 caster mods).
pub const POE2DB_WEIGHT_PAGES: &[(&str, &str)] = &[
    ("Wands", "wand"),
    ("Staves", "staff"),
    ("Foci", "focus"),
    ("Bows", "bow"),
    ("Crossbows", "crossbow"),
    ("Quivers", "quiver"),
    ("Rings", "ring"),
    ("Amulets", "amulet"),
    ("Belts", "belt"),
    ("Tower_Shields", "str_shield"),
    ("Crest_Shields", "str_int_shield"),
    ("Targes", "str_dex_shield"),
    ("Bucklers", "dex_shield"),
    ("Sceptres", "sceptre"),
    ("Spears", "spear"),
    ("Quarterstaves", "warstaff"),
    ("Body_Armours", "body_armour"),
    ("Helmets", "helmet"),
    ("Gloves", "gloves"),
    ("Boots", "boots"),
];

/// Maps a Craft of Exile `name_base` string (e.g. `"Chaos Wand"`, `"Shield (STR/INT)"`,
/// `"Body Armour (INT)"`) to the canonical `PoE` 2 client `base_tag`.
fn coe_base_name_to_tag(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    let tag = match lower.as_str() {
        "wand" | "chaos wand" | "fire wand" | "ice wand" | "lightning wand" | "physical wand" => {
            "wand"
        }
        "staff" | "chaos staff" | "fire staff" | "ice staff" | "lightning staff"
        | "physical staff" => "staff",
        "warstaff" | "quarterstaff" => "warstaff",
        "focus" => "focus",
        "sceptre" => "sceptre",
        "bow" => "bow",
        "crossbow" => "crossbow",
        "quiver" => "quiver",
        "ring" => "ring",
        "amulet" => "amulet",
        "belt" => "belt",
        "spear" => "spear",
        "dagger" => "dagger",
        "claw" => "claw",
        "flail" => "flail",
        "shield (str)" | "tower shield" => "str_shield",
        "shield (dex)" | "buckler" => "dex_shield",
        "shield (str/dex)" | "targe" => "str_dex_shield",
        "shield (str/int)" | "crest shield" => "str_int_shield",
        // Attribute tags such as str_armour are shared across equipment slots.
        "body armour (str)"
        | "body armour (dex)"
        | "body armour (int)"
        | "body armour (str/dex)"
        | "body armour (str/int)"
        | "body armour (dex/int)" => "body_armour",
        "helmet (str)" | "helmet (dex)" | "helmet (int)" | "helmet (str/dex)"
        | "helmet (str/int)" | "helmet (dex/int)" => "helmet",
        "gloves (str)" | "gloves (dex)" | "gloves (int)" | "gloves (str/dex)"
        | "gloves (str/int)" | "gloves (dex/int)" => "gloves",
        "boots (str)" | "boots (dex)" | "boots (int)" | "boots (str/dex)" | "boots (str/int)"
        | "boots (dex/int)" => "boots",
        _ => return None,
    };
    Some(tag)
}

fn base_tag_sets<'a>(catalog: &'a CatalogData, tag: &str) -> Vec<&'a [String]> {
    catalog
        .base_items
        .iter()
        .filter(|b| b.tags.iter().any(|t| t == tag))
        .map(|b| b.tags.as_slice())
        .collect()
}

fn mod_allows_base_tag(m: &ModRecord, tag: &str, bases: &[&[String]]) -> bool {
    // Parent tags may grant access, but an earlier rule can forbid the concrete base.
    let eligible = |tags: &[String]| {
        m.spawn_weights
            .iter()
            .find(|rule| {
                rule.tag_id == "default" || rule.tag_id == tag || tags.contains(&rule.tag_id)
            })
            .is_some_and(|rule| rule.weight != 0)
    };
    if bases.is_empty() {
        eligible(&[])
    } else {
        bases.iter().any(|tags| eligible(tags))
    }
}

fn json_i32(value: &Value) -> Option<i32> {
    value
        .as_i64()
        .and_then(|n| i32::try_from(n).ok())
        .or_else(|| value.as_str()?.parse().ok())
}

const DOMAIN_ITEM: i32 = 1;
const DOMAIN_UNVEILED: i32 = 28;

type ModsByTier<'a> = HashMap<(i32, i32, i32), Vec<&'a ModRecord>>;

fn index_community_mods(catalog: &CatalogData) -> ModsByTier<'_> {
    let mut index = ModsByTier::new();
    for m in &catalog.mods {
        if matches!(m.domain, DOMAIN_ITEM | DOMAIN_UNVEILED)
            && matches!(m.generation_type, 1 | 2)
            && !m.is_essence_only
        {
            index
                .entry((m.domain, m.generation_type, m.level))
                .or_default()
                .push(m);
        }
    }
    index
}

fn unique_community_mod<'a>(
    candidates: &[&'a ModRecord],
    base_tag: &str,
    bases: &[&[String]],
    name: &str,
    families: &[String],
) -> Option<&'a ModRecord> {
    if name.is_empty() && families.is_empty() {
        return None;
    }
    let mut matches = candidates.iter().copied().filter(|m| {
        // A hybrid sharing one family with a single-stat mod is a different modifier.
        let has_family = |list: &[String], fam: &str| {
            list.iter()
                .any(|s| s.trim().eq_ignore_ascii_case(fam.trim()))
        };
        (name.is_empty() || m.name_en.eq_ignore_ascii_case(name))
            && (families.is_empty()
                || (families.iter().all(|fam| has_family(&m.families, fam))
                    && m.families.iter().all(|fam| has_family(families, fam))))
            && mod_allows_base_tag(m, base_tag, bases)
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn measured_weight(value: &Value) -> Option<f64> {
    let weight = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    (weight.is_finite() && weight > 1.0).then_some(weight)
}

fn measured_entry(
    m: &ModRecord,
    base_tag: &str,
    weight: f64,
    source: &str,
    patch: &str,
) -> WeightEntry {
    WeightEntry {
        mod_id: m.id.clone(),
        base_tag: base_tag.to_owned(),
        weight,
        source: source.to_owned(),
        patch: patch.to_owned(),
        confidence: WeightConfidence::CommunityMeasured,
        manual_override: false,
    }
}

fn consistent_entries(entries: impl IntoIterator<Item = WeightEntry>) -> Vec<WeightEntry> {
    let mut map: BTreeMap<(String, String), Option<WeightEntry>> = BTreeMap::new();
    for entry in entries {
        if entry.manual_override || !entry.weight.is_finite() || entry.weight <= 1.0 {
            continue;
        }
        // Keep a tombstone so a third row cannot resurrect a conflicting pair.
        map.entry((entry.mod_id.clone(), entry.base_tag.clone()))
            .and_modify(|prev| {
                if prev
                    .as_ref()
                    .is_some_and(|e| e.weight.to_bits() != entry.weight.to_bits())
                {
                    *prev = None;
                }
            })
            .or_insert(Some(entry));
    }
    map.into_values().flatten().collect()
}

/// Parses Craft of Exile's `poec_data.json` (with optional `poecd=` JS prefix) and maps all
/// non-sentinel (`weighting > 1`) tier weights onto matching `ModRecord`s in `catalog`.
///
/// Only emits entries whose `(mod_id, base_tag)` is permitted by client `spawn_weights`, with
/// `manual_override = false` and `WeightConfidence::CommunityMeasured`.
/// Retains all observations until [`build_merged_community_weight_overlay`] resolves conflicts.
///
/// # Errors
/// Returns [`DataError::Json`] or [`DataError::Validation`] if the payload is not valid `CoE` JSON.
pub fn parse_craft_of_exile_weights(body: &str, catalog: &CatalogData) -> Result<Vec<WeightEntry>> {
    let trimmed = body.trim();
    let json_str = trimmed.strip_prefix("poecd=").unwrap_or(trimmed);
    let root: Value = serde_json::from_str(json_str)?;
    let Some(tiers) = root.get("tiers").and_then(Value::as_object) else {
        return Err(DataError::Validation(
            "Craft of Exile JSON missing tiers object".to_owned(),
        ));
    };

    let mut base_tags = HashMap::new();
    for row in root["bases"]["seq"].as_array().into_iter().flatten() {
        if let Some(id) = row["id_base"].as_str()
            && let Some(tag) = row["name_base"].as_str().and_then(coe_base_name_to_tag)
        {
            base_tags.insert(id, (tag, base_tag_sets(catalog, tag)));
        }
    }

    let index = index_community_mods(catalog);
    let mut entries = Vec::new();
    for modifier in root["modifiers"]["seq"].as_array().into_iter().flatten() {
        // Craft of Exile mgroups: Base = 1, Desecrated = 10, Essence = 13.
        let domain = match json_i32(&modifier["id_mgroup"]) {
            Some(1) => DOMAIN_ITEM,
            Some(10) => DOMAIN_UNVEILED,
            _ => continue,
        };
        let gen_type = match modifier["affix"].as_str() {
            Some("prefix") => 1,
            Some("suffix") => 2,
            _ => continue,
        };
        let Some(by_base) = modifier["id_modifier"]
            .as_str()
            .and_then(|id| tiers.get(id))
            .and_then(Value::as_object)
        else {
            continue;
        };
        let Some(groups) = modifier["modgroups"]
            .as_str()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        else {
            continue;
        };
        for (base_id, tier) in by_base {
            let Some((tag, bases)) = base_tags.get(base_id.as_str()) else {
                continue;
            };
            let rows = tier
                .as_array()
                .map_or_else(|| std::slice::from_ref(tier), Vec::as_slice);
            for row in rows {
                if let Some(level) = json_i32(&row["ilvl"])
                    && let Some(weight) = measured_weight(&row["weighting"])
                    && let Some(candidates) = index.get(&(domain, gen_type, level))
                    && let Some(m) = unique_community_mod(candidates, tag, bases, "", &groups)
                {
                    entries.push(measured_entry(m, tag, weight, "craftofexile", "poe2-live"));
                }
            }
        }
    }
    Ok(entries)
}

fn parse_mods_view(html: &str) -> Option<Value> {
    let (_, rest) = html.split_once("new ModsView(")?;
    Value::deserialize(&mut serde_json::Deserializer::from_str(rest)).ok()
}

/// Parses a `poe2db.tw/us/<Class>` HTML page's embedded `new ModsView({...});` JSON payload and
/// extracts all `DropChance > 1` weights for `normal` and `desecrated` modifiers matching
/// `catalog` on `base_tag`. Merge all observations before applying them.
#[must_use]
pub fn parse_poe2db_mods_view_weights(
    html: &str,
    catalog: &CatalogData,
    base_tag: &str,
) -> Vec<WeightEntry> {
    let Some(root) = parse_mods_view(html) else {
        return Vec::new();
    };

    let index = index_community_mods(catalog);
    let bases = base_tag_sets(catalog, base_tag);
    let mut entries = Vec::new();
    for (section, domain) in [("normal", DOMAIN_ITEM), ("desecrated", DOMAIN_UNVEILED)] {
        for row in root[section].as_array().into_iter().flatten() {
            let Some(weight) = measured_weight(&row["DropChance"]) else {
                continue;
            };
            let Some(gen_type) = json_i32(&row["ModGenerationTypeID"]) else {
                continue;
            };
            let Some(level) = json_i32(&row["Level"]) else {
                continue;
            };
            let Some(candidates) = index.get(&(domain, gen_type, level)) else {
                continue;
            };
            let name = row["Name"].as_str().unwrap_or_default().trim();
            let families = match row.get("ModFamilyList") {
                None => Vec::new(),
                Some(value) => {
                    let Ok(families) = Vec::<String>::deserialize(value) else {
                        continue;
                    };
                    families
                }
            };
            if let Some(m) = unique_community_mod(candidates, base_tag, &bases, name, &families) {
                entries.push(measured_entry(m, base_tag, weight, "poe2db", "1.0"));
            }
        }
    }
    entries
}

/// Merges Craft of Exile and `PoE2DB` measurements, omitting conflicting keys.
#[must_use]
pub fn build_merged_community_weight_overlay(
    coe_entries: Vec<WeightEntry>,
    poe2db_entries: Vec<WeightEntry>,
    source: &str,
    patch: &str,
) -> WeightOverlay {
    WeightOverlay {
        source: source.to_owned(),
        patch: patch.to_owned(),
        entries: consistent_entries(poe2db_entries.into_iter().chain(coe_entries)),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::dat64::SpawnWeightRule;

    fn sample_mod(id: &str, sw: Vec<(&str, i32)>) -> ModRecord {
        ModRecord {
            id: id.to_owned(),
            name_en: id.to_owned(),
            name_ru: None,
            domain: 1,
            generation_type: 1,
            level: 81,
            families: vec![],
            tags: vec![],
            stats: vec![],
            spawn_weights: sw
                .into_iter()
                .map(|(t, w)| SpawnWeightRule {
                    tag_id: t.to_owned(),
                    weight: w,
                })
                .collect(),
            is_essence_only: false,
            spawn_level_override: 0,
        }
    }

    #[test]
    fn resolution_honors_bans_before_community_and_separates_availability_from_weights() {
        // PoE 2 live binary availability: `wand = 1, default = 0`.
        let avail_mod = sample_mod("IncreasedMana1", vec![("wand", 1), ("default", 0)]);
        let wand_tags = vec!["wand".to_owned(), "default".to_owned()];

        assert_eq!(
            resolve_effective_weight(&avail_mod, &wand_tags, &[]),
            ResolvedWeight::EligibleUnknownWeight {
                matched_tag: "wand".to_owned()
            }
        );

        // Base-specific ban (`no_lightning_spell_mods = 0`) MUST NOT be overridden by a generic
        // community overlay on `wand`.
        let banned_mod = sample_mod(
            "LightningDamagePrefixOnWeapon8",
            vec![("no_lightning_spell_mods", 0), ("wand", 1), ("default", 0)],
        );
        let bone_wand_tags = vec![
            "no_lightning_spell_mods".to_owned(),
            "wand".to_owned(),
            "default".to_owned(),
        ];
        let community = WeightEntry {
            mod_id: "LightningDamagePrefixOnWeapon8".to_owned(),
            base_tag: "wand".to_owned(),
            weight: 400.0,
            source: "community".to_owned(),
            patch: "0.4".to_owned(),
            confidence: WeightConfidence::CommunityMeasured,
            manual_override: false,
        };
        assert_eq!(
            resolve_effective_weight(
                &banned_mod,
                &bone_wand_tags,
                std::slice::from_ref(&community)
            ),
            ResolvedWeight::Forbidden {
                matched_tag: "no_lightning_spell_mods".to_owned()
            }
        );
        // Same mod on Attuned Wand (no ban tag) DOES receive community weight!
        assert_eq!(
            resolve_effective_weight(&banned_mod, &wand_tags, &[community]).weight_or_zero(),
            400.0
        );
    }

    #[test]
    fn manual_override_wins_and_perturbation_rejects_overflow() {
        let m = sample_mod("SpellDamageOnWeapon8_", vec![("wand", 1), ("default", 0)]);
        let tags = vec!["wand".to_owned(), "default".to_owned()];
        let manual_zero = WeightEntry {
            mod_id: "SpellDamageOnWeapon8_".to_owned(),
            base_tag: "wand".to_owned(),
            weight: 0.0,
            source: "user".to_owned(),
            patch: "0.4".to_owned(),
            confidence: WeightConfidence::ManualOverride,
            manual_override: true,
        };
        assert!(matches!(
            resolve_effective_weight(&m, &tags, &[manual_zero]),
            ResolvedWeight::Known {
                weight,
                manual_override: true,
                ..
            } if weight == 0.0
        ));

        let huge = vec![WeightEntry {
            mod_id: "Huge".to_owned(),
            base_tag: "wand".to_owned(),
            weight: f64::MAX,
            source: "cal".to_owned(),
            patch: "0.4".to_owned(),
            confidence: WeightConfidence::CalibratedEstimate,
            manual_override: false,
        }];
        assert!(perturb_subset(&huge, &["Huge"], 100.0).is_err());
    }

    #[test]
    fn subset_perturbation_shifts_normalized_probability() {
        let entries = vec![
            WeightEntry {
                mod_id: "TargetMod".to_owned(),
                base_tag: "wand".to_owned(),
                weight: 100.0,
                source: "cal".to_owned(),
                patch: "0.4".to_owned(),
                confidence: WeightConfidence::CalibratedEstimate,
                manual_override: false,
            },
            WeightEntry {
                mod_id: "OtherMod".to_owned(),
                base_tag: "wand".to_owned(),
                weight: 900.0,
                source: "cal".to_owned(),
                patch: "0.4".to_owned(),
                confidence: WeightConfidence::CalibratedEstimate,
                manual_override: false,
            },
        ];

        let plus20 = perturb_subset(&entries, &["TargetMod"], 20.0).unwrap();
        let p_base = entries[0].weight / (entries[0].weight + entries[1].weight);
        let p_plus = plus20[0].weight / (plus20[0].weight + plus20[1].weight);
        assert!((p_base - 0.1).abs() < 1e-12);
        assert!(p_plus > p_base);
    }

    #[test]
    fn calibrated_tier_weight_curves_differentiate_rarity_and_tiers() {
        let mut gem_t1 = sample_mod("GlobalLightningSpellGemsLevelWeapon5", vec![("wand", 1)]);
        gem_t1.level = 81;
        gem_t1.tags = vec!["caster".to_owned(), "gem".to_owned()];
        gem_t1.stats = vec![crate::dat64::ModStatBound {
            stat_id: "lightning_spell_skill_gem_level_+".to_owned(),
            min: 5,
            max: 5,
        }];
        let mut gem_t5 = sample_mod("GlobalLightningSpellGemsLevelWeapon1", vec![("wand", 1)]);
        gem_t5.level = 1;
        gem_t5.tags = vec!["caster".to_owned(), "gem".to_owned()];
        gem_t5.stats = vec![crate::dat64::ModStatBound {
            stat_id: "lightning_spell_skill_gem_level_+".to_owned(),
            min: 1,
            max: 1,
        }];

        let mut life_t1 = sample_mod("IncreasedLife10", vec![("ring", 1)]);
        life_t1.level = 80;
        life_t1.tags = vec!["life".to_owned()];
        life_t1.stats = vec![crate::dat64::ModStatBound {
            stat_id: "base_maximum_life".to_owned(),
            min: 120,
            max: 139,
        }];
        let mut life_t8 = sample_mod("IncreasedLife1", vec![("ring", 1)]);
        life_t8.level = 1;
        life_t8.tags = vec!["life".to_owned()];
        life_t8.stats = vec![crate::dat64::ModStatBound {
            stat_id: "base_maximum_life".to_owned(),
            min: 10,
            max: 19,
        }];

        let gem_fam = [&gem_t1, &gem_t5];
        let life_fam = [&life_t1, &life_t8];
        let w_gem_t1 = calibrated_tier_weight(&gem_t1, &gem_fam);
        let w_gem_t5 = calibrated_tier_weight(&gem_t5, &gem_fam);
        let w_life_t1 = calibrated_tier_weight(&life_t1, &life_fam);
        let w_life_t8 = calibrated_tier_weight(&life_t8, &life_fam);

        assert!(
            w_gem_t1 < w_gem_t5,
            "T1 gem ({w_gem_t1}) < low tier ({w_gem_t5})"
        );
        assert!((50.0..=150.0).contains(&w_gem_t1));
        assert!(
            w_life_t1 < w_life_t8,
            "T1 life ({w_life_t1}) < low tier ({w_life_t8})"
        );
        assert!(
            w_life_t1 > w_gem_t1,
            "life ({w_life_t1}) more common than +skills ({w_gem_t1})"
        );
    }

    #[test]
    fn weight_pack_dto_validates_duplicates_and_enforces_community_pack_source() {
        let pack = WeightPackDto {
            version: WEIGHT_PACK_VERSION,
            patch: "0.4".to_owned(),
            source: "attacker_spoof".to_owned(),
            entries: vec![WeightPackEntryDto {
                mod_id: "SpellDamageOnWeapon8_".to_owned(),
                base_tag: "wand".to_owned(),
                weight: 310.0,
                confidence: WeightConfidence::ManualOverride,
            }],
        };
        let overlay = pack.to_community_overlay().unwrap();
        assert_eq!(overlay.source, "community_pack");
        assert_eq!(overlay.entries[0].source, "community_pack");
        assert!(!overlay.entries[0].manual_override);
        assert_eq!(
            overlay.entries[0].confidence,
            WeightConfidence::CommunityMeasured
        );

        let dup = WeightPackDto {
            version: WEIGHT_PACK_VERSION,
            patch: "0.4".to_owned(),
            source: "community_pack".to_owned(),
            entries: vec![
                WeightPackEntryDto {
                    mod_id: "M1".to_owned(),
                    base_tag: "wand".to_owned(),
                    weight: 100.0,
                    confidence: WeightConfidence::CommunityMeasured,
                },
                WeightPackEntryDto {
                    mod_id: "M1".to_owned(),
                    base_tag: "wand".to_owned(),
                    weight: 200.0,
                    confidence: WeightConfidence::CommunityMeasured,
                },
            ],
        };
        assert!(dup.to_community_overlay().is_err());
    }

    fn weight_catalog() -> CatalogData {
        let mut cast_t1 = sample_mod("CastSpeed1", vec![("wand", 1)]);
        cast_t1.generation_type = 2;
        cast_t1.level = 1;
        cast_t1.name_en = "of Talent".to_owned();
        cast_t1.families = vec!["IncreasedCastSpeed".to_owned()];

        let mut banned_mod = sample_mod("BannedFireMod", vec![("wand", 0), ("default", 1)]);
        banned_mod.generation_type = 1;
        banned_mod.level = 10;
        banned_mod.name_en = "Ember".to_owned();
        banned_mod.families = vec!["FireDamage".to_owned()];

        CatalogData {
            schema_revision: crate::dat64::SCHEMA_REVISION.to_owned(),
            tags: Vec::new(),
            item_classes: Vec::new(),
            base_items: Vec::new(),
            mods: vec![cast_t1, banned_mod],
            currencies: Vec::new(),
            essences: Vec::new(),
            essence_mods: Vec::new(),
            omens: Vec::new(),
            tiered_currencies: Vec::new(),
            mod_descriptions: BTreeMap::new(),
        }
    }

    #[test]
    fn parses_craft_of_exile_and_poe2db_community_weights_respecting_client_bans() {
        let catalog = weight_catalog();
        let coe_raw = r#"poecd={
            "bases":{"seq":[{"id_base":"18","name_base":"Wand"}]},
            "modifiers":{"seq":[
                {"id_modifier":"101","id_mgroup":"1","affix":"suffix","modgroups":"[\"IncreasedCastSpeed\"]"},
                {"id_modifier":"102","id_mgroup":"1","affix":"prefix","modgroups":"[\"FireDamage\"]"}
            ]},
            "tiers":{
                "101":{"18":[{"ilvl":"1","weighting":"750"}]},
                "102":{"18":[{"ilvl":"10","weighting":"500"}]}
            }
        }"#;
        let coe_entries = parse_craft_of_exile_weights(coe_raw, &catalog).unwrap();
        assert_eq!(coe_entries.len(), 1, "banned mod must not be emitted");
        assert_eq!(coe_entries[0].mod_id, "CastSpeed1");
        assert_eq!(coe_entries[0].base_tag, "wand");
        assert!((coe_entries[0].weight - 750.0).abs() < 1e-9);
        assert!(!coe_entries[0].manual_override);

        let poe2db_html = r#"<html><script>new ModsView({"normal":[{"Name":"of Talent","Level":"1","ModGenerationTypeID":"2","ModFamilyList":["IncreasedCastSpeed"],"DropChance":"1000"}]});</script></html>"#;
        let db_entries = parse_poe2db_mods_view_weights(poe2db_html, &catalog, "wand");
        assert_eq!(db_entries.len(), 1);
        assert!((db_entries[0].weight - 1000.0).abs() < 1e-9);
        // A malformed remote level must not wrap to level 1.
        let bad_level = poe2db_html.replace(r#""Level":"1""#, r#""Level":4294967297"#);
        assert_eq!(
            parse_poe2db_mods_view_weights(&bad_level, &catalog, "wand"),
            []
        );

        let merged = build_merged_community_weight_overlay(
            coe_entries,
            db_entries.clone(),
            "poe2db+craftofexile",
            "1.0",
        );
        assert_eq!(
            merged.entries,
            [],
            "conflicting sources must not win by order"
        );
        let equal = build_merged_community_weight_overlay(
            db_entries.clone(),
            db_entries.clone(),
            "poe2db",
            "1.0",
        );
        assert_eq!(equal.entries, db_entries);
    }

    #[test]
    fn community_weights_require_unique_matches_in_the_right_domain() {
        let mut catalog = weight_catalog();
        for domain in [25, 28] {
            let mut variant = catalog.mods[0].clone();
            variant.domain = domain;
            variant.id = format!("CastSpeedDomain{domain}");
            catalog.mods.push(variant);
        }
        let coe = r#"{
            "bases":{"seq":[{"id_base":"18","name_base":"Wand"}]},
            "modifiers":{"seq":[
                {"id_modifier":"1","id_mgroup":10,"affix":"suffix","modgroups":"[\"IncreasedCastSpeed\"]"},
                {"id_modifier":"2","id_mgroup":"13","affix":"suffix","modgroups":"[\"IncreasedCastSpeed\"]"},
                {"id_modifier":"3","affix":"suffix","modgroups":"[\"IncreasedCastSpeed\"]"}
            ]},
            "tiers":{
                "1":{"18":{"ilvl":1,"weighting":100}},
                "2":{"18":{"ilvl":1,"weighting":200}},
                "3":{"18":{"ilvl":1,"weighting":300}}
            }
        }"#;
        let html = r#"new ModsView({"desecrated":[
            {"Name":"of Talent","Level":1,"ModGenerationTypeID":2,"DropChance":100}
        ]});"#;
        let from_coe = parse_craft_of_exile_weights(coe, &catalog).unwrap();
        let from_db = parse_poe2db_mods_view_weights(html, &catalog, "wand");
        for entries in [&from_coe, &from_db] {
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0].mod_id, "CastSpeedDomain28");
        }
        let mut duplicate = catalog.mods[3].clone();
        duplicate.id = "OtherCastSpeed".to_owned();
        catalog.mods.push(duplicate);
        assert_eq!(parse_craft_of_exile_weights(coe, &catalog).unwrap(), []);
        assert_eq!(parse_poe2db_mods_view_weights(html, &catalog, "wand"), []);
    }

    #[test]
    fn hybrid_weights_require_all_families_and_slot_specific_tags() {
        let mut hybrid = sample_mod("SpellDamageAndMana", vec![("wand", 1)]);
        hybrid.families = vec!["SpellDamage".to_owned(), "Mana".to_owned()];
        let pure = vec!["SpellDamage".to_owned()];
        let both = vec![" mana ".to_owned(), "SPELLDAMAGE".to_owned()];
        assert_eq!(
            unique_community_mod(&[&hybrid], "wand", &[], "", &pure),
            None
        );
        assert_eq!(
            unique_community_mod(&[&hybrid], "wand", &[], "", &both),
            Some(&hybrid)
        );
        hybrid.families = pure;
        assert_eq!(
            unique_community_mod(&[&hybrid], "wand", &[], "", &both),
            None
        );
        let inherited = sample_mod("Inherited", vec![("blocked", 0), ("armour", 1)]);
        let allowed = ["helmet".into(), "armour".into()];
        let blocked = ["blocked".into(), "helmet".into(), "armour".into()];
        assert!(mod_allows_base_tag(&inherited, "helmet", &[&allowed]));
        assert!(!mod_allows_base_tag(&inherited, "helmet", &[&blocked]));
        assert_eq!(
            coe_base_name_to_tag("Body Armour (STR)"),
            Some("body_armour")
        );
        assert_eq!(coe_base_name_to_tag("Helmet (STR)"), Some("helmet"));
        assert_eq!(coe_base_name_to_tag("One Hand Mace"), None);
    }

    #[test]
    fn conflicting_community_weights_stay_rejected_after_another_duplicate() {
        let html = r#"new ModsView({"normal":[
            {"Name":"of Talent","Level":1,"ModGenerationTypeID":2,"DropChance":100},
            {"Name":"of Talent","Level":1,"ModGenerationTypeID":2,"DropChance":200},
            {"Name":"of Talent","Level":1,"ModGenerationTypeID":2,"DropChance":100}
        ]});"#;
        let mut observations = parse_poe2db_mods_view_weights(html, &weight_catalog(), "wand");
        assert_eq!(observations.len(), 3);
        assert_eq!(
            build_merged_community_weight_overlay(
                Vec::new(),
                observations.clone(),
                "poe2db",
                "1.0"
            )
            .entries,
            []
        );
        let other_source = observations.split_off(2);
        assert_eq!(
            build_merged_community_weight_overlay(observations, other_source, "both", "1.0")
                .entries,
            []
        );
    }

    #[test]
    fn sign_aware_tier_ordering_ranks_negative_and_min_max_series_accurately() {
        // Negative reduction series: T1 (`-25..-23`, lvl 81) must be stronger & rarer than T6 (`-7..-5`, lvl 1),
        // and even at equal level `-60..-56` must beat `-40..-36`.
        let mut charm_t1 = sample_mod("BeltReducedCharmChargesUsed6", vec![("belt", 1)]);
        charm_t1.level = 81;
        charm_t1.stats = vec![crate::dat64::ModStatBound {
            stat_id: "charm_charges_used_+%".to_owned(),
            min: -25,
            max: -23,
        }];
        let mut charm_t6 = sample_mod("BeltReducedCharmChargesUsed1", vec![("belt", 1)]);
        charm_t6.level = 1;
        charm_t6.stats = vec![crate::dat64::ModStatBound {
            stat_id: "charm_charges_used_+%".to_owned(),
            min: -7,
            max: -5,
        }];
        let mut charm_series = vec![&charm_t6, &charm_t1];
        sort_series_best_first(&mut charm_series);
        assert_eq!(charm_series[0].id, "BeltReducedCharmChargesUsed6");
        assert_eq!(charm_series[1].id, "BeltReducedCharmChargesUsed1");

        let w_t1 = calibrated_tier_weight(&charm_t1, &charm_series);
        let w_t6 = calibrated_tier_weight(&charm_t6, &charm_series);
        assert!(
            w_t1 < w_t6,
            "negative T1 ({w_t1}) must be rarer than low tier ({w_t6})"
        );

        // Equal-level negative series.
        let mut bleed_hi = sample_mod("ReducedBleedHigh", vec![("ring", 1)]);
        bleed_hi.level = 1;
        bleed_hi.stats = vec![crate::dat64::ModStatBound {
            stat_id: "self_bleed_duration_+%".to_owned(),
            min: -60,
            max: -56,
        }];
        let mut bleed_lo = sample_mod("ReducedBleedLow", vec![("ring", 1)]);
        bleed_lo.level = 1;
        bleed_lo.stats = vec![crate::dat64::ModStatBound {
            stat_id: "self_bleed_duration_+%".to_owned(),
            min: -40,
            max: -36,
        }];
        let mut bleed_series = vec![&bleed_lo, &bleed_hi];
        sort_series_best_first(&mut bleed_series);
        assert_eq!(bleed_series[0].id, "ReducedBleedHigh");

        // Mixed positive/negative series must NOT blindly use `abs()` (so +10 beats -30).
        let mut pos_mod = sample_mod("PosMod", vec![("ring", 1)]);
        pos_mod.level = 1;
        pos_mod.stats = vec![crate::dat64::ModStatBound {
            stat_id: "some_stat".to_owned(),
            min: 5,
            max: 10,
        }];
        let mut neg_mod = sample_mod("NegMod", vec![("ring", 1)]);
        neg_mod.level = 1;
        neg_mod.stats = vec![crate::dat64::ModStatBound {
            stat_id: "some_stat".to_owned(),
            min: -30,
            max: -20,
        }];
        let mut mixed = vec![&neg_mod, &pos_mod];
        assert!(!is_negative_primary_series(&mixed));
        sort_series_best_first(&mut mixed);
        assert_eq!(mixed[0].id, "PosMod");

        // Min+max pair with identical `stats[0]` (`1..1`) uses `stats[0].max + stats[1].max`.
        let mut light_lo = sample_mod("AddedLightningA", vec![("ring", 1)]);
        light_lo.level = 46;
        light_lo.stats = vec![
            crate::dat64::ModStatBound {
                stat_id: "attack_minimum_added_lightning_damage".to_owned(),
                min: 1,
                max: 1,
            },
            crate::dat64::ModStatBound {
                stat_id: "attack_maximum_added_lightning_damage".to_owned(),
                min: 28,
                max: 32,
            },
        ];
        let mut light_hi = sample_mod("AddedLightningB", vec![("ring", 1)]);
        light_hi.level = 46;
        light_hi.stats = vec![
            crate::dat64::ModStatBound {
                stat_id: "attack_minimum_added_lightning_damage".to_owned(),
                min: 1,
                max: 1,
            },
            crate::dat64::ModStatBound {
                stat_id: "attack_maximum_added_lightning_damage".to_owned(),
                min: 40,
                max: 50,
            },
        ];
        let mut light_series = vec![&light_lo, &light_hi];
        sort_series_best_first(&mut light_series);
        assert_eq!(light_series[0].id, "AddedLightningB");
    }

    #[test]
    fn stat_strength_outranks_higher_level_weaker_essence_tier() {
        // Stronger natural tier (+3 at lvl 60) must outrank higher-level weaker Essence (+2 at lvl 72).
        let mut nat_spell3 = sample_mod("GlobalSpellGemsLevelWeaponPrefix3", vec![("wand", 1)]);
        nat_spell3.level = 60;
        nat_spell3.stats = vec![crate::dat64::ModStatBound {
            stat_id: "spell_skill_gem_level_+".to_owned(),
            min: 3,
            max: 3,
        }];
        let mut ess_spell2 = sample_mod("EssenceSpellSkillLevel1HPrefix1", vec![("wand", 0)]);
        ess_spell2.level = 72;
        ess_spell2.is_essence_only = true;
        ess_spell2.stats = vec![crate::dat64::ModStatBound {
            stat_id: "spell_skill_gem_level_+".to_owned(),
            min: 2,
            max: 2,
        }];
        let mut spell_series = vec![&ess_spell2, &nat_spell3];
        sort_series_best_first(&mut spell_series);
        assert_eq!(spell_series[0].id, "GlobalSpellGemsLevelWeaponPrefix3");
    }
}

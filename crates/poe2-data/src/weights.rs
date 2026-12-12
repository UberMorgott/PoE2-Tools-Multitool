use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::dat64::ModRecord;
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
/// 1. User manual override (`manual_override == true`) on any matching tag.
/// 2. Client `.datc64` `spawn_weights` forbidding rules (`weight == 0` -> `Forbidden`) evaluated
///    in rule order BEFORE any generic community overlay so base-specific bans are never bypassed.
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

/// Principled `PoE` 2 family & tier rarity curve estimator used ONLY for mods whose live client
/// `.datc64` weight was scrubbed to binary availability (`EligibleUnknownWeight`) and which have
/// neither a manual override nor a community-pack entry.
///
/// `all_mods_in_family` is sorted strongest-first (`T1` = index `0`, lowest tier = last index)
/// so rarer top tiers receive lower spawn weight than common low tiers.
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
    let mut rank = 0usize;
    let target_max = mod_record.stats.first().map_or(0, |s| s.max);
    for m in all_mods_in_family {
        if m.id == mod_record.id {
            continue;
        }
        let m_max = m.stats.first().map_or(0, |s| s.max);
        let stronger = m_max > target_max
            || (m_max == target_max && m.level > mod_record.level)
            || (m_max == target_max && m.level == mod_record.level && m.id < mod_record.id);
        if stronger {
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
}

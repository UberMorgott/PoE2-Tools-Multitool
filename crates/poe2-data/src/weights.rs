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

    // 1. Explicit user manual override wins across matching tags in item tag order.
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

    // 2. Evaluate client spawn_weights in rule order to honor base-specific bans (`weight == 0`).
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
}

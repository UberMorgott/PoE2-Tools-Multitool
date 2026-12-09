use serde::{Deserialize, Serialize};

use crate::item::{AffixDef, AffixSpecial, ItemKey};

/// Condition matching a single affix on an item.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct ModRequirement {
    pub mod_group: u16,
    /// Minimum (best) acceptable tier (inclusive).
    pub min_tier: u8,
    /// Maximum (worst) acceptable tier (inclusive).
    pub max_tier: u8,
    /// Minimum acceptable discrete roll class (inclusive).
    pub min_roll_class: u8,
    /// Maximum acceptable discrete roll class (inclusive; use `u8::MAX` for unbounded upper roll).
    pub max_roll_class: u8,
}

impl ModRequirement {
    #[must_use]
    pub const fn matches(self, affix: &AffixDef) -> bool {
        matches!(affix.special, AffixSpecial::None)
            && affix.mod_group == self.mod_group
            && affix.tier >= self.min_tier
            && affix.tier <= self.max_tier
            && affix.roll_class >= self.min_roll_class
            && affix.roll_class <= self.max_roll_class
    }
}

/// `K-of-N` group requirement: at least `required_count` distinct requirements in `requirements`
/// must be matched by distinct affix slots on the item.
#[derive(Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct AffixGroupReq {
    pub required_count: u8,
    pub requirements: Vec<ModRequirement>,
}

/// Complete crafting goal specification.
#[derive(Clone, Eq, PartialEq, Hash, Debug, Default, Serialize, Deserialize)]
pub struct GoalSpec {
    pub required: Vec<ModRequirement>,
    pub groups: Vec<AffixGroupReq>,
    pub allowed_bases: Vec<u16>,
}

impl GoalSpec {
    /// Checks whether `base_id` is permitted (empty `allowed_bases` permits any base).
    #[must_use]
    pub fn is_base_allowed(&self, base_id: u16) -> bool {
        self.allowed_bases.is_empty() || self.allowed_bases.contains(&base_id)
    }

    /// Zero-allocation goal check on an [`ItemKey`] against the affix catalog.
    ///
    /// Within each `K-of-N` group, performs exact bipartite matching via 64-mask DP over the
    /// item's `<= 6` affix slots so overlapping requirements never suffer greedy false negatives.
    #[must_use]
    pub fn is_satisfied(&self, key: ItemKey, affixes: &[AffixDef]) -> bool {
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

        // 1. All required conditions must match at least one present affix.
        for req in &self.required {
            if !present.iter().any(|a| req.matches(a)) {
                return false;
            }
        }

        // 2. Each K-of-N group must match >= required_count distinct requirements onto distinct slots.
        for group in &self.groups {
            let need = usize::from(group.required_count);
            if need == 0 {
                continue;
            }
            if need > present_count || need > group.requirements.len() {
                return false;
            }

            // Bit `m` of `reachable` indicates whether slot subset `m` (`0..64`) is matchable.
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
            if best < need {
                return false;
            }
        }

        true
    }

    /// Checks both `allowed_bases` and affix requirements with zero heap allocations.
    #[must_use]
    pub fn is_satisfied_with_base(&self, key: ItemKey, base_id: u16, affixes: &[AffixDef]) -> bool {
        self.is_base_allowed(base_id) && self.is_satisfied(key, affixes)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::item::{AffixId, AffixSlot, ItemFlags, Provenance, Rarity};

    fn def(id: u32, slot: AffixSlot, group: u16, tier: u8, roll_class: u8) -> AffixDef {
        AffixDef {
            id: AffixId::new(id).unwrap(),
            slot,
            mod_group: group,
            tier,
            roll_class,
            ilvl: 82,
            tag_mask: 0,
            provenance: Provenance::Normal,
            locked: false,
            is_crafted: false,
            special: AffixSpecial::None,
        }
    }

    #[test]
    fn goal_required_and_roll_class() {
        let affixes = [
            AffixDef::EMPTY,
            def(1, AffixSlot::Prefix, 10, 1, 2),
            def(2, AffixSlot::Prefix, 10, 1, 0),
            def(3, AffixSlot::Suffix, 20, 2, 1),
        ];

        let goal = GoalSpec {
            required: vec![
                ModRequirement {
                    mod_group: 10,
                    min_tier: 1,
                    max_tier: 2,
                    min_roll_class: 2,
                    max_roll_class: 3,
                },
                ModRequirement {
                    mod_group: 20,
                    min_tier: 1,
                    max_tier: 3,
                    min_roll_class: 1,
                    max_roll_class: u8::MAX,
                },
            ],
            groups: vec![],
            allowed_bases: vec![101, 102],
        };

        let good = ItemKey::new(
            [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::new(3).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        let low_roll = ItemKey::new(
            [AffixId::new(2).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::new(3).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );

        assert!(goal.is_satisfied_with_base(good, 101, &affixes));
        assert!(!goal.is_satisfied_with_base(good, 999, &affixes));
        assert!(!goal.is_satisfied(low_roll, &affixes));
    }

    #[test]
    fn goal_k_of_n_exact_bipartite_handles_overlapping_requirements() {
        // Two slots with same mod_group 10: slot A has tier 1 (matches both reqs),
        // slot B has tier 2 (matches only broad req). Greedy matching req0 -> A fails req1!
        let affixes = [
            AffixDef::EMPTY,
            def(1, AffixSlot::Prefix, 10, 1, 0),
            def(2, AffixSlot::Prefix, 10, 2, 0),
            def(3, AffixSlot::Suffix, 30, 1, 0),
        ];

        let goal = GoalSpec {
            required: vec![],
            groups: vec![AffixGroupReq {
                required_count: 2,
                requirements: vec![
                    ModRequirement {
                        mod_group: 10,
                        min_tier: 1,
                        max_tier: 2,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                    ModRequirement {
                        mod_group: 10,
                        min_tier: 1,
                        max_tier: 1,
                        min_roll_class: 0,
                        max_roll_class: u8::MAX,
                    },
                ],
            }],
            allowed_bases: vec![],
        };

        let key_both = ItemKey::new(
            [
                AffixId::new(1).unwrap(),
                AffixId::new(2).unwrap(),
                AffixId::EMPTY,
            ],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        assert!(goal.is_satisfied(key_both, &affixes));

        // Only one affix (id=1) cannot satisfy 2 distinct slots!
        let key_single = ItemKey::new(
            [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::new(3).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        assert!(!goal.is_satisfied(key_single, &affixes));
    }
}

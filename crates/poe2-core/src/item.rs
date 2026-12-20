use serde::{Deserialize, Deserializer, Serialize, de};

/// 20-bit interned affix identifier (`0` = empty slot, `1..=0xF_FFFF` = valid affix).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Default, Serialize)]
pub struct AffixId(u32);

impl<'de> Deserialize<'de> for AffixId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = u32::deserialize(deserializer)?;
        Self::new(raw).ok_or_else(|| {
            de::Error::custom(format_args!(
                "AffixId {raw:#x} exceeds 20-bit limit ({:#x})",
                Self::MAX_RAW
            ))
        })
    }
}

impl AffixId {
    /// Sentinel representing an unoccupied affix slot.
    pub const EMPTY: Self = Self(0);
    /// Maximum representable 20-bit affix identifier.
    pub const MAX_RAW: u32 = 0xF_FFFF;

    /// Constructs a checked `AffixId`, returning `None` if `raw > 0xF_FFFF`.
    #[must_use]
    pub const fn new(raw: u32) -> Option<Self> {
        if raw <= Self::MAX_RAW {
            Some(Self(raw))
        } else {
            None
        }
    }

    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }

    #[must_use]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// Interned currency identifier.
#[derive(
    Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Default, Serialize, Deserialize,
)]
pub struct CurrencyId(pub u16);

impl CurrencyId {
    #[must_use]
    pub const fn as_usize(self) -> usize {
        self.0 as usize
    }
}

/// Prefix or suffix slot on an item.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum AffixSlot {
    Prefix,
    Suffix,
}

/// Origin / lock provenance of an affix.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub enum Provenance {
    Normal,
    Essence,
    Fractured,
    Desecrated,
}

/// Item rarity stored in bits `0..2` of [`ItemFlags`].
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default, Serialize, Deserialize)]
#[repr(u8)]
pub enum Rarity {
    #[default]
    Normal = 0,
    Magic = 1,
    Rare = 2,
    Unique = 3,
}

impl Rarity {
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            0 => Self::Normal,
            1 => Self::Magic,
            2 => Self::Rare,
            _ => Self::Unique,
        }
    }
}

/// Augment socket state packed into bits `6..=7` of [`ItemFlags`].
#[derive(Copy, Clone, Eq, PartialEq, Hash, Default, Debug, Serialize, Deserialize)]
#[repr(u8)]
pub enum AugmentSocketState {
    /// No usable augment socket yet, but can add one via `Artificer's Orb` (if uncorrupted).
    #[default]
    CanAddSocket = 0,
    /// `Astrid's Creativity` rune is already socketed (`+1` max crafted/alloy modifier; `PoE` 2 `0.5.3`).
    AstridSocketed = 1,
    /// Has an empty augment socket or replaceable (non-socket-bound) augment (`0` `Artificer's Orb` cost).
    UsableSocket = 2,
    /// No usable socket and cannot add another socket (e.g. corrupted or full of socket-bound augments).
    CannotSocket = 3,
}

impl AugmentSocketState {
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 0b11 {
            0 => Self::CanAddSocket,
            1 => Self::AstridSocketed,
            2 => Self::UsableSocket,
            _ => Self::CannotSocket,
        }
    }
}

/// 8-bit item metadata packed into bits `120..128` of [`ItemKey`].
#[derive(
    Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Default, Serialize, Deserialize,
)]
pub struct ItemFlags(u8);

impl ItemFlags {
    pub const RARITY_MASK: u8 = 0b0000_0011;
    pub const CORRUPTED: u8 = 1 << 2;
    pub const MIRRORED: u8 = 1 << 3;
    pub const HAS_UNREVEALED_DESECRATED: u8 = 1 << 4;
    pub const HAS_FRACTURED: u8 = 1 << 5;
    /// 2-bit [`AugmentSocketState`] mask in bits `6..=7`.
    pub const AUGMENT_SOCKET_MASK: u8 = 0b1100_0000;
    /// Socketed `Astrid's Creativity` rune (`+1` max crafted/alloy modifier; `PoE` 2 `0.5.3`).
    pub const ASTRID_SOCKETED: u8 = (AugmentSocketState::AstridSocketed as u8) << 6;
    /// Item already has a usable Augment Socket (empty or replaceable augment; `0` `Artificer's Orb` cost).
    pub const HAS_OPEN_AUGMENT_SOCKET: u8 = (AugmentSocketState::UsableSocket as u8) << 6;
    /// Item has no usable Augment Socket and cannot add one (`SocketAstridsCreativity` illegal).
    pub const CANNOT_SOCKET_ASTRID: u8 = (AugmentSocketState::CannotSocket as u8) << 6;

    #[must_use]
    pub const fn from_raw(raw: u8) -> Self {
        Self(raw)
    }

    #[must_use]
    pub const fn raw(self) -> u8 {
        self.0
    }

    #[must_use]
    pub const fn with_rarity(rarity: Rarity) -> Self {
        Self(rarity as u8)
    }

    #[must_use]
    pub const fn rarity(self) -> Rarity {
        Rarity::from_bits(self.0)
    }

    #[must_use]
    pub const fn set_rarity(self, rarity: Rarity) -> Self {
        Self((self.0 & !Self::RARITY_MASK) | (rarity as u8))
    }

    #[must_use]
    pub const fn is_corrupted(self) -> bool {
        (self.0 & Self::CORRUPTED) != 0
    }

    #[must_use]
    pub const fn is_mirrored(self) -> bool {
        (self.0 & Self::MIRRORED) != 0
    }

    #[must_use]
    pub const fn has_unrevealed_desecrated(self) -> bool {
        (self.0 & Self::HAS_UNREVEALED_DESECRATED) != 0
    }

    #[must_use]
    pub const fn has_fractured(self) -> bool {
        (self.0 & Self::HAS_FRACTURED) != 0
    }

    #[must_use]
    pub const fn augment_socket_state(self) -> AugmentSocketState {
        AugmentSocketState::from_bits(self.0 >> 6)
    }

    #[must_use]
    pub const fn with_augment_socket_state(self, state: AugmentSocketState) -> Self {
        Self((self.0 & !Self::AUGMENT_SOCKET_MASK) | ((state as u8) << 6))
    }

    #[must_use]
    pub const fn is_astrid_socketed(self) -> bool {
        matches!(
            self.augment_socket_state(),
            AugmentSocketState::AstridSocketed
        )
    }

    #[must_use]
    pub const fn with_astrid_socketed(self, enabled: bool) -> Self {
        if enabled {
            self.with_augment_socket_state(AugmentSocketState::AstridSocketed)
        } else if self.is_astrid_socketed() {
            self.with_augment_socket_state(AugmentSocketState::CanAddSocket)
        } else {
            self
        }
    }

    #[must_use]
    pub const fn has_open_augment_socket(self) -> bool {
        matches!(
            self.augment_socket_state(),
            AugmentSocketState::UsableSocket
        )
    }

    #[must_use]
    pub const fn has_usable_augment_socket(self) -> bool {
        self.has_open_augment_socket()
    }

    #[must_use]
    pub const fn can_add_augment_socket(self) -> bool {
        !self.is_corrupted()
            && matches!(
                self.augment_socket_state(),
                AugmentSocketState::CanAddSocket
            )
    }

    #[must_use]
    pub const fn with_open_augment_socket(self, enabled: bool) -> Self {
        if enabled {
            self.with_augment_socket_state(AugmentSocketState::UsableSocket)
        } else if self.has_open_augment_socket() {
            self.with_augment_socket_state(AugmentSocketState::CanAddSocket)
        } else {
            self
        }
    }

    #[must_use]
    pub const fn with_flag(self, flag: u8, enabled: bool) -> Self {
        if enabled {
            Self(self.0 | flag)
        } else {
            Self(self.0 & !flag)
        }
    }
}

/// Crafting ruleset profile (`Patch10` = `PoE` 2 `1.0` live Steam rules, `Patch05` = legacy `0.5`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Default, Debug, Serialize, Deserialize)]
pub enum RuleProfile {
    /// `PoE` 2 `0.5` (legacy): Single Crafted Modifier cap (1), unrevealed Desecrated counts toward
    /// Fracturing Orb's 4-mod minimum while excluded from targets (`3 + Pending = 1/3`).
    Patch05,
    /// `PoE` 2 `1.0` (current): Single Crafted Modifier cap (1), Fracturing Orb requires `>= 4`
    /// fracturable (non-desecrated) modifiers.
    #[default]
    Patch10,
}

impl RuleProfile {
    /// Maximum number of crafted (Essence / Alloy) modifiers allowed on an item.
    #[must_use]
    pub const fn max_crafted_mods(self) -> usize {
        match self {
            Self::Patch05 | Self::Patch10 => 1,
        }
    }

    /// Maximum number of crafted (Essence / Alloy) modifiers allowed on an item, accounting for
    /// a socketed `Astrid's Creativity` rune (`+1` crafted modifier cap).
    #[must_use]
    pub const fn max_crafted_mods_for_item(self, has_astrid: bool) -> usize {
        self.max_crafted_mods() + if has_astrid { 1 } else { 0 }
    }

    /// Whether unrevealed/desecrated modifiers count toward Fracturing Orb's 4-mod minimum
    /// while remaining excluded as fracture targets (`true` in `Patch05`, `false` in `Patch10`).
    #[must_use]
    pub const fn desecrated_counts_for_fracture_min(self) -> bool {
        match self {
            Self::Patch05 => true,
            Self::Patch10 => false,
        }
    }
}

/// Abyssal Bone tier used for Phase 1 Desecration.
#[derive(
    Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Default, Debug, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum BoneTier {
    /// Gnawed Jawbone / Rib / Collarbone (`item_ilvl <= 64`).
    Gnawed = 0,
    /// Preserved Jawbone / Rib / Collarbone (any ilvl).
    #[default]
    Preserved = 1,
    /// Ancient Jawbone / Rib / Collarbone (`min_mod_level = 40` with family-exception rule).
    Ancient = 2,
    /// `Omen of Putrefaction`: replaces all non-fractured mods with up to 6 unrevealed normal-pool
    /// modifiers (no Ancient floor, no Desecration-exclusive/Lich mods) and corrupts the item.
    Putrefaction = 3,
}

impl BoneTier {
    /// Maximum allowed item level for this bone (`Some(64)` for `Gnawed`, `None` otherwise).
    #[must_use]
    pub const fn max_item_ilvl(self) -> Option<u8> {
        match self {
            Self::Gnawed => Some(64),
            Self::Preserved | Self::Ancient | Self::Putrefaction => None,
        }
    }

    /// Minimum modifier level enforced at the Well of Souls (`40` for `Ancient`, `0` otherwise).
    #[must_use]
    pub const fn min_mod_level(self) -> u8 {
        match self {
            Self::Ancient => 40,
            Self::Gnawed | Self::Preserved | Self::Putrefaction => 0,
        }
    }
}

/// Abyssal Lich sub-pool guaranteed (`>= 1` of 3 Well of Souls choices) by Lich Omens.
#[derive(
    Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Default, Debug, Serialize, Deserialize,
)]
#[repr(u8)]
pub enum LichTarget {
    #[default]
    None = 0,
    /// `Omen of the Sovereign` (Ulaman mod pool).
    Ulaman = 1,
    /// `Omen of the Liege` (Amanamu mod pool).
    Amanamu = 2,
    /// `Omen of the Blackblooded` (Kurgal mod pool).
    Kurgal = 3,
}

/// Special placeholder role carried by an interned `AffixId` inside `ItemKey(u128)` slots.
#[derive(Copy, Clone, Eq, PartialEq, Hash, Default, Debug, Serialize, Deserialize)]
pub enum AffixSpecial {
    #[default]
    None,
    /// Unrevealed Desecrated modifier occupying a real Prefix/Suffix slot prior to Well of Souls.
    PendingDesecrate { bone: BoneTier, lich: LichTarget },
    /// `Mark of the Abyssal Lord` placed by `Essence of the Abyss` (deterministically replaced by a Bone).
    MarkOfAbyssalLord,
    /// Unrevealed Forgemark placeholder (`domain=29` `ReforgedPrefix`/`ReforgedSuffix`, `ilvl = 1`,
    /// `Provenance::Normal`, NOT yet fractured). `kind`: `0` = Forgemark, `1` = Greater, `2` = Perfect.
    PendingForgemark { kind: u8 },
}

/// Compact static metadata for a single interned affix (indexed by `AffixId::as_usize()`).
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Serialize, Deserialize)]
pub struct AffixDef {
    pub id: AffixId,
    pub slot: AffixSlot,
    pub mod_group: u16,
    /// Tier number (`1` = highest/best tier in `PoE` 2 `0.2+`).
    pub tier: u8,
    /// Discrete roll bucket (`0` = lowest roll class, higher = better roll).
    pub roll_class: u8,
    /// Minimum item level required to roll this tier (used by Omen of Whittling).
    pub ilvl: u8,
    /// Bitmask of mod tags (used by Homogenising & Catalysing Exaltation).
    pub tag_mask: u64,
    pub provenance: Provenance,
    pub locked: bool,
    /// Independent Crafted (Essence / Alloy) flag, orthogonal to `locked`/`fractured`.
    #[serde(default)]
    pub is_crafted: bool,
    /// Special placeholder identity (`PendingDesecrate` or `MarkOfAbyssalLord`), if any.
    #[serde(default)]
    pub special: AffixSpecial,
}

impl AffixDef {
    /// Sentinel empty affix definition for index `0`.
    pub const EMPTY: Self = Self {
        id: AffixId::EMPTY,
        slot: AffixSlot::Prefix,
        mod_group: 0,
        tier: 0,
        roll_class: 0,
        ilvl: 0,
        tag_mask: 0,
        provenance: Provenance::Normal,
        locked: false,
        is_crafted: false,
        special: AffixSpecial::None,
    };

    /// Returns `true` if this affix cannot be removed by Chaos/Annul/Whittling.
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.locked || matches!(self.provenance, Provenance::Fractured)
    }

    /// Returns `true` if this slot holds an unrevealed Desecrated modifier.
    #[must_use]
    pub const fn is_pending_desecrate(&self) -> bool {
        matches!(self.special, AffixSpecial::PendingDesecrate { .. })
    }

    /// Returns `true` if this slot holds `Mark of the Abyssal Lord`.
    #[must_use]
    pub const fn is_mark_of_abyssal_lord(&self) -> bool {
        matches!(self.special, AffixSpecial::MarkOfAbyssalLord)
    }

    /// Returns `true` if this slot holds an unrevealed Forgemark (`PendingForgemark`).
    #[must_use]
    pub const fn is_pending_forgemark(&self) -> bool {
        matches!(self.special, AffixSpecial::PendingForgemark { .. })
    }

    /// Returns `true` if this slot occupies the item's Desecrated cap (revealed OR unrevealed).
    #[must_use]
    pub const fn is_desecrated(&self) -> bool {
        matches!(self.provenance, Provenance::Desecrated) || self.is_pending_desecrate()
    }

    /// Returns `true` if this slot occupies the item's Crafted (Essence / Alloy) cap.
    #[must_use]
    pub const fn counts_as_crafted(&self) -> bool {
        self.is_crafted || matches!(self.provenance, Provenance::Essence)
    }

    /// Returns `true` if this affix is an eligible Fracturing Orb target (non-desecrated, non-pending-forgemark).
    #[must_use]
    pub const fn is_fracturable(&self) -> bool {
        !self.is_desecrated() && !self.is_pending_forgemark()
    }
}

/// Branchless 3-element sorting network placing non-zero 20-bit IDs ascending first and `0` last.
///
/// Uses `wrapping_sub(1)` so `0 -> u32::MAX` while `1..=0xF_FFFF` maps monotonically to `0..=0xF_FFFE`.
#[inline]
const fn sort3_nonzero_first(a: AffixId, b: AffixId, c: AffixId) -> [AffixId; 3] {
    #[inline]
    const fn cas(x: u32, y: u32) -> (u32, u32) {
        if x.wrapping_sub(1) <= y.wrapping_sub(1) {
            (x, y)
        } else {
            (y, x)
        }
    }

    let (x0, x1) = cas(a.0, b.0);
    let (x1, x2) = cas(x1, c.0);
    let (x0, x1) = cas(x0, x1);
    [AffixId(x0), AffixId(x1), AffixId(x2)]
}

/// Canonical bit-packed item state key:
/// - bits `0..60`: 3 sorted 20-bit prefix [`AffixId`]s (non-zero ascending first, `0` last)
/// - bits `60..120`: 3 sorted 20-bit suffix [`AffixId`]s (non-zero ascending first, `0` last)
/// - bits `120..128`: 8-bit [`ItemFlags`]
#[derive(Copy, Clone, Eq, PartialEq, Hash, Ord, PartialOrd, Debug, Default, Serialize)]
pub struct ItemKey(u128);

impl<'de> Deserialize<'de> for ItemKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = u128::deserialize(deserializer)?;
        let candidate = Self(raw);
        let canonical = Self::new(
            candidate.prefixes(),
            candidate.suffixes(),
            candidate.flags(),
        );
        if canonical.0 != raw {
            return Err(de::Error::custom(
                "non-canonical ItemKey (affix slots must be sorted with empty slots last)",
            ));
        }
        Ok(canonical)
    }
}

impl ItemKey {
    const SLOT_MASK: u128 = 0xF_FFFF;

    /// Packs prefixes, suffixes, and flags into a canonical `ItemKey`.
    #[must_use]
    pub const fn new(prefixes: [AffixId; 3], suffixes: [AffixId; 3], flags: ItemFlags) -> Self {
        let p = sort3_nonzero_first(prefixes[0], prefixes[1], prefixes[2]);
        let s = sort3_nonzero_first(suffixes[0], suffixes[1], suffixes[2]);

        let raw = ((p[0].0 as u128) & Self::SLOT_MASK)
            | (((p[1].0 as u128) & Self::SLOT_MASK) << 20)
            | (((p[2].0 as u128) & Self::SLOT_MASK) << 40)
            | (((s[0].0 as u128) & Self::SLOT_MASK) << 60)
            | (((s[1].0 as u128) & Self::SLOT_MASK) << 80)
            | (((s[2].0 as u128) & Self::SLOT_MASK) << 100)
            | ((flags.raw() as u128) << 120);
        Self(raw)
    }

    #[must_use]
    pub const fn raw(self) -> u128 {
        self.0
    }

    #[must_use]
    pub const fn prefixes(self) -> [AffixId; 3] {
        [
            AffixId((self.0 & Self::SLOT_MASK) as u32),
            AffixId(((self.0 >> 20) & Self::SLOT_MASK) as u32),
            AffixId(((self.0 >> 40) & Self::SLOT_MASK) as u32),
        ]
    }

    #[must_use]
    pub const fn suffixes(self) -> [AffixId; 3] {
        [
            AffixId(((self.0 >> 60) & Self::SLOT_MASK) as u32),
            AffixId(((self.0 >> 80) & Self::SLOT_MASK) as u32),
            AffixId(((self.0 >> 100) & Self::SLOT_MASK) as u32),
        ]
    }

    #[must_use]
    pub const fn prefix_count(self) -> usize {
        let p = self.prefixes();
        ((!p[0].is_empty()) as usize)
            + ((!p[1].is_empty()) as usize)
            + ((!p[2].is_empty()) as usize)
    }

    #[must_use]
    pub const fn suffix_count(self) -> usize {
        let s = self.suffixes();
        ((!s[0].is_empty()) as usize)
            + ((!s[1].is_empty()) as usize)
            + ((!s[2].is_empty()) as usize)
    }

    #[must_use]
    pub const fn total_affix_count(self) -> usize {
        self.prefix_count() + self.suffix_count()
    }

    #[must_use]
    pub const fn flags(self) -> ItemFlags {
        ItemFlags::from_raw((self.0 >> 120) as u8)
    }

    #[must_use]
    pub const fn with_flags(self, flags: ItemFlags) -> Self {
        let cleared = self.0 & !(0xFFu128 << 120);
        Self(cleared | ((flags.raw() as u128) << 120))
    }

    #[must_use]
    pub const fn augment_socket_state(self) -> AugmentSocketState {
        self.flags().augment_socket_state()
    }

    #[must_use]
    pub const fn with_augment_socket_state(self, state: AugmentSocketState) -> Self {
        self.with_flags(self.flags().with_augment_socket_state(state))
    }

    #[must_use]
    pub const fn is_astrid_socketed(self) -> bool {
        self.flags().is_astrid_socketed()
    }

    #[must_use]
    pub const fn with_astrid_socketed(self, enabled: bool) -> Self {
        self.with_flags(self.flags().with_astrid_socketed(enabled))
    }

    #[must_use]
    pub const fn has_open_augment_socket(self) -> bool {
        self.flags().has_open_augment_socket()
    }

    #[must_use]
    pub const fn has_usable_augment_socket(self) -> bool {
        self.flags().has_usable_augment_socket()
    }

    #[must_use]
    pub const fn can_add_augment_socket(self) -> bool {
        self.flags().can_add_augment_socket()
    }

    #[must_use]
    pub const fn with_open_augment_socket(self, enabled: bool) -> Self {
        self.with_flags(self.flags().with_open_augment_socket(enabled))
    }

    /// Returns a new `ItemKey` with `id` inserted into `slot`, or `None` if `id` is empty
    /// or all 3 slots on that side are already occupied.
    #[must_use]
    pub const fn with_added_affix(self, slot: AffixSlot, id: AffixId) -> Option<Self> {
        if id.is_empty() {
            return None;
        }
        let mut p = self.prefixes();
        let mut s = self.suffixes();
        match slot {
            AffixSlot::Prefix => {
                if !p[2].is_empty() {
                    return None;
                }
                p[2] = id;
            }
            AffixSlot::Suffix => {
                if !s[2].is_empty() {
                    return None;
                }
                s[2] = id;
            }
        }
        Some(Self::new(p, s, self.flags()))
    }

    /// Removes the affix at canonical `index` (`0..3`) on `slot`, returning `None` if out of
    /// bounds or already empty.
    #[must_use]
    pub const fn with_removed_slot(self, slot: AffixSlot, index: usize) -> Option<Self> {
        if index >= 3 {
            return None;
        }
        let mut p = self.prefixes();
        let mut s = self.suffixes();
        match slot {
            AffixSlot::Prefix => {
                if p[index].is_empty() {
                    return None;
                }
                p[index] = AffixId::EMPTY;
            }
            AffixSlot::Suffix => {
                if s[index].is_empty() {
                    return None;
                }
                s[index] = AffixId::EMPTY;
            }
        }
        Some(Self::new(p, s, self.flags()))
    }

    /// Returns all non-locked affixes tied for the lowest `ilvl` (Omen of Whittling targets).
    /// Zero heap allocations.
    #[must_use]
    pub fn whittling_candidates(self, affixes: &[AffixDef]) -> ([AffixId; 6], usize) {
        self.whittling_candidates_on_side(affixes, None)
    }

    /// Returns all non-locked affixes on `side` (`None` = both sides, `Some(Prefix)` = Sinistral,
    /// `Some(Suffix)` = Dextral) tied for the lowest `ilvl`.
    /// Zero heap allocations.
    #[must_use]
    pub fn whittling_candidates_on_side(
        self,
        affixes: &[AffixDef],
        side: Option<AffixSlot>,
    ) -> ([AffixId; 6], usize) {
        let mut out = [AffixId::EMPTY; 6];
        let mut count = 0usize;
        let mut min_ilvl = u8::MAX;

        let p = self.prefixes();
        let s = self.suffixes();
        let (all, len) = match side {
            None => ([p[0], p[1], p[2], s[0], s[1], s[2]], 6usize),
            Some(AffixSlot::Prefix) => (
                [
                    p[0],
                    p[1],
                    p[2],
                    AffixId::EMPTY,
                    AffixId::EMPTY,
                    AffixId::EMPTY,
                ],
                3usize,
            ),
            Some(AffixSlot::Suffix) => (
                [
                    s[0],
                    s[1],
                    s[2],
                    AffixId::EMPTY,
                    AffixId::EMPTY,
                    AffixId::EMPTY,
                ],
                3usize,
            ),
        };

        for &id in &all[..len] {
            if id.is_empty() {
                continue;
            }
            let Some(def) = affixes.get(id.as_usize()) else {
                continue;
            };
            if def.is_locked() {
                continue;
            }
            if count == 0 || def.ilvl < min_ilvl {
                min_ilvl = def.ilvl;
                out[0] = id;
                count = 1;
            } else if def.ilvl == min_ilvl {
                out[count] = id;
                count += 1;
            }
        }

        (out, count)
    }

    /// Bitwise OR of `tag_mask` across all present affixes (for Homogenising Exaltation).
    /// Zero heap allocations.
    #[must_use]
    pub fn combined_tag_mask(self, affixes: &[AffixDef]) -> u64 {
        let p = self.prefixes();
        let s = self.suffixes();
        let all = [p[0], p[1], p[2], s[0], s[1], s[2]];
        let mut mask = 0u64;
        for id in all {
            if id.is_empty() {
                continue;
            }
            if let Some(def) = affixes.get(id.as_usize()) {
                mask |= def.tag_mask;
            }
        }
        mask
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn mk_affix(
        id: u32,
        slot: AffixSlot,
        ilvl: u8,
        tag_mask: u64,
        provenance: Provenance,
    ) -> AffixDef {
        AffixDef {
            id: AffixId::new(id).unwrap(),
            slot,
            mod_group: id as u16,
            tier: 1,
            roll_class: 0,
            ilvl,
            tag_mask,
            provenance,
            locked: false,
            is_crafted: matches!(provenance, Provenance::Essence),
            special: AffixSpecial::None,
        }
    }

    #[test]
    fn affix_id_bounds_checked() {
        assert_eq!(AffixId::new(0), Some(AffixId::EMPTY));
        assert_eq!(AffixId::new(0xF_FFFF).map(AffixId::raw), Some(0xF_FFFF));
        assert_eq!(AffixId::new(0x10_0000), None);
        assert_eq!(AffixId::new(u32::MAX), None);
    }

    #[test]
    fn item_key_sorting_invariance_and_packing() {
        let a = AffixId::new(42).unwrap();
        let b = AffixId::new(0xF_FFFF).unwrap();
        let c = AffixId::new(7).unwrap();
        let s1 = AffixId::new(500).unwrap();
        let s2 = AffixId::new(12).unwrap();
        let flags = ItemFlags::with_rarity(Rarity::Rare)
            .with_flag(ItemFlags::CORRUPTED, true)
            .with_flag(ItemFlags::HAS_UNREVEALED_DESECRATED, true);

        let k1 = ItemKey::new([a, b, c], [s1, AffixId::EMPTY, s2], flags);
        let k2 = ItemKey::new([b, c, a], [AffixId::EMPTY, s2, s1], flags);
        let k3 = ItemKey::new([c, a, b], [s2, s1, AffixId::EMPTY], flags);

        assert_eq!(k1, k2);
        assert_eq!(k2, k3);
        assert_eq!(k1.prefixes(), [c, a, b]);
        assert_eq!(k1.suffixes(), [s2, s1, AffixId::EMPTY]);
        assert_eq!(k1.prefix_count(), 3);
        assert_eq!(k1.suffix_count(), 2);
        assert_eq!(k1.flags(), flags);
        assert_eq!(k1.flags().rarity(), Rarity::Rare);
        assert!(k1.flags().is_corrupted());
        assert!(!k1.flags().is_mirrored());
        assert!(k1.flags().has_unrevealed_desecrated());
        assert!(!k1.is_astrid_socketed());

        let k_astrid = k1.with_astrid_socketed(true);
        assert!(k_astrid.is_astrid_socketed());
        assert!(k_astrid.flags().is_astrid_socketed());
        assert_eq!(
            k_astrid.augment_socket_state(),
            AugmentSocketState::AstridSocketed
        );
        assert!(!k_astrid.has_usable_augment_socket());
        assert_eq!(k_astrid.prefixes(), k1.prefixes());
        assert_eq!(k_astrid.suffixes(), k1.suffixes());
        assert_eq!(k_astrid.with_astrid_socketed(false), k1);

        let k_usable = k1.with_open_augment_socket(true);
        assert!(k_usable.has_usable_augment_socket());
        assert!(!k_usable.is_astrid_socketed());
        assert_eq!(
            k_usable.with_astrid_socketed(true).augment_socket_state(),
            AugmentSocketState::AstridSocketed
        );
        let k_cannot = k1.with_augment_socket_state(AugmentSocketState::CannotSocket);
        assert_eq!(
            k_cannot.augment_socket_state(),
            AugmentSocketState::CannotSocket
        );
        assert!(!k_cannot.is_astrid_socketed());
        assert!(!k_cannot.has_usable_augment_socket());
        assert!(!k_cannot.can_add_augment_socket());
        assert_eq!(std::mem::size_of::<ItemKey>(), 16);
        assert_eq!(RuleProfile::Patch05.max_crafted_mods_for_item(false), 1);
        assert_eq!(RuleProfile::Patch05.max_crafted_mods_for_item(true), 2);
        assert_eq!(RuleProfile::Patch10.max_crafted_mods_for_item(false), 1);
        assert_eq!(RuleProfile::Patch10.max_crafted_mods_for_item(true), 2);
    }

    #[test]
    fn add_and_remove_affix_slots() {
        let flags = ItemFlags::with_rarity(Rarity::Rare);
        let k0 = ItemKey::new([AffixId::EMPTY; 3], [AffixId::EMPTY; 3], flags);
        let id1 = AffixId::new(10).unwrap();
        let id2 = AffixId::new(5).unwrap();
        let id3 = AffixId::new(20).unwrap();
        let id4 = AffixId::new(30).unwrap();

        assert_eq!(k0.with_added_affix(AffixSlot::Prefix, AffixId::EMPTY), None);
        let k1 = k0.with_added_affix(AffixSlot::Prefix, id1).unwrap();
        let k2 = k1.with_added_affix(AffixSlot::Prefix, id2).unwrap();
        let k3 = k2.with_added_affix(AffixSlot::Prefix, id3).unwrap();
        assert_eq!(k3.prefixes(), [id2, id1, id3]);
        assert_eq!(k3.with_added_affix(AffixSlot::Prefix, id4), None);

        let removed = k3.with_removed_slot(AffixSlot::Prefix, 1).unwrap();
        assert_eq!(removed.prefixes(), [id2, id3, AffixId::EMPTY]);
        assert_eq!(removed.with_removed_slot(AffixSlot::Prefix, 2), None);
        assert_eq!(removed.with_removed_slot(AffixSlot::Prefix, 3), None);
    }

    #[test]
    fn whittling_candidates_preserves_ties_and_skips_fractured() {
        let affixes = [
            AffixDef::EMPTY,
            mk_affix(1, AffixSlot::Prefix, 20, 0b0001, Provenance::Fractured),
            mk_affix(2, AffixSlot::Prefix, 45, 0b0010, Provenance::Normal),
            mk_affix(3, AffixSlot::Suffix, 45, 0b0100, Provenance::Essence),
            mk_affix(4, AffixSlot::Suffix, 75, 0b1000, Provenance::Normal),
        ];

        let key = ItemKey::new(
            [
                AffixId::new(1).unwrap(),
                AffixId::new(2).unwrap(),
                AffixId::EMPTY,
            ],
            [
                AffixId::new(3).unwrap(),
                AffixId::new(4).unwrap(),
                AffixId::EMPTY,
            ],
            ItemFlags::with_rarity(Rarity::Rare).with_flag(ItemFlags::HAS_FRACTURED, true),
        );

        let (cands, count) = key.whittling_candidates(&affixes);
        assert_eq!(count, 2);
        assert_eq!(
            &cands[..count],
            &[AffixId::new(2).unwrap(), AffixId::new(3).unwrap()]
        );
        let (p_cands, p_count) =
            key.whittling_candidates_on_side(&affixes, Some(AffixSlot::Prefix));
        assert_eq!(p_count, 1);
        assert_eq!(p_cands[0], AffixId::new(2).unwrap());
        let (s_cands, s_count) =
            key.whittling_candidates_on_side(&affixes, Some(AffixSlot::Suffix));
        assert_eq!(s_count, 1);
        assert_eq!(s_cands[0], AffixId::new(3).unwrap());
        assert_eq!(key.combined_tag_mask(&affixes), 0b1111);
    }

    #[test]
    fn serde_deserialize_rejects_invalid_affix_id_and_non_canonical_item_key() {
        use serde::Deserialize;
        use serde::de::value::{Error as DeError, U32Deserializer, U128Deserializer};

        let ok_id = AffixId::deserialize(U32Deserializer::<DeError>::new(0xF_FFFF));
        assert_eq!(ok_id, Ok(AffixId::new(0xF_FFFF).unwrap()));

        let bad_id = AffixId::deserialize(U32Deserializer::<DeError>::new(0x10_0000));
        assert!(bad_id.is_err());

        // Non-canonical raw key: slot 0 empty, slot 1 = 1 (should have sorted to [1, 0, 0]).
        let bad_key = ItemKey::deserialize(U128Deserializer::<DeError>::new(1u128 << 20));
        assert!(bad_key.is_err());

        let valid_key = ItemKey::new(
            [AffixId::new(1).unwrap(), AffixId::EMPTY, AffixId::EMPTY],
            [AffixId::EMPTY; 3],
            ItemFlags::with_rarity(Rarity::Rare),
        );
        let ok_key = ItemKey::deserialize(U128Deserializer::<DeError>::new(valid_key.raw()));
        assert_eq!(ok_key, Ok(valid_key));
    }
}

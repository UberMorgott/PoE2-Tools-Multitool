#![forbid(unsafe_code)]

pub mod clipboard;
pub mod goal;
pub mod item;

pub use clipboard::{
    ClipboardParseError, ModLineKind, ParsedClipboardItem, ParsedModLine, parse_clipboard_item,
};
pub use goal::{AffixGroupReq, GoalSpec, ModRequirement};
pub use item::{
    AffixDef, AffixId, AffixSlot, AffixSpecial, BoneTier, CurrencyId, ItemFlags, ItemKey,
    LichTarget, Provenance, Rarity, RuleProfile,
};

#![forbid(unsafe_code)]

pub mod clipboard;
pub mod goal;
pub mod item;
pub mod market;
pub mod vision;

pub use clipboard::{
    ClipboardParseError, ModLineKind, ParsedClipboardItem, ParsedModLine,
    is_astrids_creativity_rune_line, is_socket_bound_line, parse_clipboard_item,
};
pub use goal::{AffixGroupReq, GoalSpec, ModRequirement};
pub use item::{
    AffixDef, AffixId, AffixSlot, AffixSpecial, AugmentSocketState, BoneTier, CatalystKind,
    CurrencyId, ItemFlags, ItemKey, LichTarget, Provenance, Rarity, RuleProfile,
    catalysing_target_qualities, catalyst_extra_units, catalyst_weight_multiplier,
    parse_max_quality_bonus_from_implicit_mods,
};
pub use market::{
    CatalogIconEntry, DisplayCurrency, ItemSlotSize, PriceBook, PriceConfidence, PriceQuote,
};
pub use vision::{FrameSnapshot, GameLanguage, OcrLine, OverlayAnnotation, Rect, ScreenRect};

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
    AffixDef, AffixId, AffixSlot, AffixSpecial, AugmentSocketState, BoneTier, CurrencyId,
    ItemFlags, ItemKey, LichTarget, Provenance, Rarity, RuleProfile,
};
pub use market::{
    CatalogIconEntry, DisplayCurrency, ItemSlotSize, PriceBook, PriceConfidence, PriceQuote,
};
pub use vision::{FrameSnapshot, GameLanguage, OcrLine, OverlayAnnotation, Rect, ScreenRect};

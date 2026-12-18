//! Zero-I/O market quote, display currency, icon catalog, and price-book contracts shared across
//! Crafter (`poe2-app`) and Helper overlay modules.

use serde::{Deserialize, Serialize};

/// Preferred currency unit for displaying evaluated item values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum DisplayCurrency {
    /// Dynamically selects Divine / Chaos / Exalted from live exchange rates (highest to lowest).
    #[default]
    Auto,
    Exalted,
    Chaos,
    Divine,
}

/// Grid footprint of an inventory / Ritual item in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemSlotSize {
    pub cols: u8,
    pub rows: u8,
}

impl ItemSlotSize {
    pub const ONE_BY_ONE: Self = Self { cols: 1, rows: 1 };
}

/// Catalog entry describing a priced item and its CDN art icon for visual matching.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogIconEntry {
    pub canonical_id: String,
    pub name: String,
    pub category: String,
    pub slot_size: ItemSlotSize,
    pub image_url: String,
    pub is_unique: bool,
    /// `true` when multiple distinct priced items share the exact same icon art (e.g. Chaos / Greater / Perfect).
    pub icon_ambiguous: bool,
}

/// Reliability tier for a market price quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PriceConfidence {
    Unknown,
    Suspect,
    LowVol,
    Solid,
}

/// Evaluated market quote produced from one or more independent price feeds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceQuote {
    pub chaos_or_exalt_value: f64,
    pub divine_value: Option<f64>,
    pub confidence: PriceConfidence,
    pub sources: Vec<String>,
    pub note: Option<String>,
    /// Exact unrounded `(min_ex, max_ex)` source spread when feeds diverge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diverging_range_ex: Option<(f64, f64)>,
}

/// Read-only market lookup keyed by canonical item id or display name.
pub trait PriceBook {
    fn lookup(&self, key: &str) -> Option<PriceQuote>;

    /// Current Exalted-per-Divine exchange rate, if known.
    fn divine_rate_ex(&self) -> Option<f64> {
        None
    }

    /// Current Exalted-per-Chaos exchange rate, if known.
    fn chaos_rate_ex(&self) -> Option<f64> {
        None
    }

    /// Active league name for the loaded market snapshot, if known.
    fn league_name(&self) -> Option<&str> {
        None
    }

    /// Fuzzy/normalized lookup for OCR-recognized item names across languages.
    fn lookup_fuzzy(&self, text: &str) -> Option<(String, PriceQuote)> {
        self.lookup(text).map(|q| (text.to_owned(), q))
    }

    /// Returns `true` when the underlying market snapshot has exceeded its freshness window.
    fn is_stale(&self) -> bool {
        false
    }

    /// Returns `true` when independent multi-source cross-checking (e.g. `poe2scout`) is available.
    fn scout_available(&self) -> bool {
        true
    }

    /// Returns `true` when the catalog icon art for `canonical_id` is ambiguous/shared across
    /// distinct items (e.g. tiered currency orbs, Uncut Gems, or colliding CDN icons).
    fn is_icon_ambiguous(&self, _canonical_id: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::DisplayCurrency;

    #[test]
    fn display_currency_defaults_to_auto() {
        assert_eq!(DisplayCurrency::default(), DisplayCurrency::Auto);
    }
}

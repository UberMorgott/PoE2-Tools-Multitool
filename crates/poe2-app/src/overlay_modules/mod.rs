//! Single-shot overlay analyzer modules (Expedition Runeshape, Ritual Favours) and shared badge
//! formatting / legend helpers.

#[forbid(unsafe_code)]
pub mod essence;
pub mod expedition;
pub mod ritual;
#[forbid(unsafe_code)]
pub mod stash;

use poe2_core::{
    DisplayCurrency, FrameSnapshot, GameLanguage, OverlayAnnotation, PriceBook, PriceConfidence,
    Rect,
};
use poe2_vision::NormalizedView;

use crate::settings::MultitoolSettings;

/// Compact localized Russian legend explaining overlay badge symbols.
pub const LEGEND_TEXT_RU: &str = "★ лучший · ~ мало сделок · ⚠ разброс · ? нет цены";
/// Legacy English legend constant kept for reference; overlay legend always renders in Russian.
pub const LEGEND_TEXT_EN: &str = "★ best · ~ low vol · ⚠ spread · ? unknown";

/// Common interface implemented by single-shot overlay analyzer modules (Expedition, Ritual,
/// and Stage 5 Essence/Vaal).
pub trait OverlayModule {
    /// Stable module identifier (e.g. `"expedition"`, `"ritual"`).
    fn id(&self) -> &'static str;

    /// Analyzes a single captured frame against `prices` and emits screen-aligned annotations.
    fn analyze(&self, frame: &FrameSnapshot, prices: &dyn PriceBook) -> Vec<OverlayAnnotation>;
}

/// Per-scan display & localization options derived from [`MultitoolSettings`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OverlayScanConfig {
    pub language: GameLanguage,
    pub display_currency: DisplayCurrency,
    pub show_unknown_badges: bool,
    pub show_legend: bool,
    pub min_display_ex: f64,
}

impl Default for OverlayScanConfig {
    fn default() -> Self {
        Self {
            language: GameLanguage::Auto,
            display_currency: DisplayCurrency::Auto,
            show_unknown_badges: true,
            show_legend: false,
            min_display_ex: 0.0,
        }
    }
}

impl OverlayScanConfig {
    /// Projects runtime [`MultitoolSettings`] into a lightweight scan configuration.
    #[must_use]
    pub fn from_settings(settings: &MultitoolSettings) -> Self {
        Self {
            language: GameLanguage::from_code(&settings.language),
            display_currency: settings.display_currency,
            show_unknown_badges: settings.overlay.show_unknown_badges,
            show_legend: settings.overlay.show_legend,
            min_display_ex: settings.overlay.min_display_ex,
        }
    }
}

/// Returns the Russian legend pill text regardless of OCR [`GameLanguage`].
#[must_use]
pub const fn legend_text(_language: GameLanguage) -> &'static str {
    LEGEND_TEXT_RU
}

/// Builds a compact neutral legend pill positioned below `anchor_bottom_y` in 1440p coordinates
/// and mapped to client pixel space via `view`.
#[must_use]
pub fn build_legend_annotation(
    anchor_x: u32,
    anchor_bottom_y: u32,
    min_width: u32,
    frame_w: u32,
    frame_h: u32,
    language: GameLanguage,
    view: &NormalizedView,
) -> OverlayAnnotation {
    let text = legend_text(language);
    let legend_h = 26u32.min(frame_h.max(1));
    let est_w = u32::try_from(text.chars().count())
        .unwrap_or(u32::MAX)
        .saturating_mul(9)
        .saturating_add(24);
    let max_w = frame_w.saturating_sub(8).max(1);
    let width = min_width.max(est_w).min(max_w).max(1);
    let x = anchor_x.min(frame_w.saturating_sub(width));
    let y = anchor_bottom_y
        .saturating_add(6)
        .min(frame_h.saturating_sub(legend_h));
    OverlayAnnotation {
        rect: view.to_client_rect(Rect {
            x,
            y,
            width,
            height: legend_h,
        }),
        badge_text: text.to_owned(),
        highlight_rank: None,
        confidence: PriceConfidence::Unknown,
        tooltip_lines: vec!["Overlay legend".to_owned()],
        is_slot: false,
    }
}

/// Formats a compact numeric value with up to 1 decimal place (omitting trailing `.0`).
fn format_compact_num(val: f64, one_decimal_below: f64) -> String {
    if val >= one_decimal_below {
        format!("{val:.0}")
    } else {
        let rounded = (val * 10.0).round() / 10.0;
        if (rounded - rounded.round()).abs() < 1e-6 {
            format!("{rounded:.0}")
        } else {
            format!("{rounded:.1}")
        }
    }
}

/// Formats a Divine amount: 2 trimmed decimals below `1.0` (e.g. `0.42`, `0.5`), 1 decimal for
/// `[1.0, 100.0)` (e.g. `1.5`), and whole integers at `>= 100.0`.
fn format_divine_num(val: f64) -> String {
    if val >= 100.0 {
        format!("{val:.0}")
    } else if val >= 1.0 {
        format_compact_num(val, 100.0)
    } else {
        let rounded = (val * 100.0).round() / 100.0;
        if (rounded - rounded.round()).abs() < 1e-6 {
            format!("{rounded:.0}")
        } else {
            let formatted = format!("{rounded:.2}");
            formatted
                .trim_end_matches('0')
                .trim_end_matches('.')
                .to_owned()
        }
    }
}

/// Selects the display currency from a live-rate ladder sorted descending by value in Exalted.
///
/// Always includes `(Exalted, 1.0, "Ex")`, plus `(Chaos, c, "Ch")` and `(Divine, d, "Div")`
/// whenever their rates are finite and positive. Picks the highest-value currency where
/// `total_ex >= rate_in_ex`; if `total_ex` is below every rate, picks the lowest-value currency.
#[must_use]
pub fn select_dynamic_currency(
    total_ex: f64,
    divine_rate_ex: Option<f64>,
    chaos_rate_ex: Option<f64>,
) -> (DisplayCurrency, f64, &'static str) {
    let mut ladder = [(DisplayCurrency::Exalted, 1.0, "Ex"); 3];
    let mut len = 1usize;

    if let Some(rate) = chaos_rate_ex
        && rate.is_finite()
        && rate > 0.0
    {
        ladder[len] = (DisplayCurrency::Chaos, rate, "Ch");
        len += 1;
    }
    if let Some(rate) = divine_rate_ex
        && rate.is_finite()
        && rate > 0.0
    {
        ladder[len] = (DisplayCurrency::Divine, rate, "Div");
        len += 1;
    }

    let active = &mut ladder[..len];
    active.sort_by(|a, b| b.1.total_cmp(&a.1));

    for &entry in active.iter() {
        if total_ex >= entry.1 {
            return entry;
        }
    }
    active
        .last()
        .copied()
        .unwrap_or((DisplayCurrency::Exalted, 1.0, "Ex"))
}

fn format_unit_or_total(
    total: f64,
    unit: f64,
    qty: u32,
    show_stack_breakdown: bool,
    one_decimal_below: f64,
    suffix: &str,
) -> String {
    // Omit `qty×unit` breakdown when `unit` would round to `0` (`< 0.05`); show stack total instead.
    if show_stack_breakdown && qty > 1 && unit >= 0.05 {
        return format!(
            "{qty}×{} {suffix}",
            format_compact_num(unit, one_decimal_below)
        );
    }
    if total > 0.0 && total < 0.05 {
        return format!("<0.1 {suffix}");
    }
    format!("{} {suffix}", format_compact_num(total, one_decimal_below))
}

fn format_exalted_fallback(
    total_ex: f64,
    unit_ex: f64,
    qty: u32,
    show_stack_breakdown: bool,
) -> String {
    format_unit_or_total(total_ex, unit_ex, qty, show_stack_breakdown, 10.0, "Ex")
}

/// Formats a clean overlay price badge according to `display_currency`:
/// - `DisplayCurrency::Auto`: dynamically picks `Div` / `Ch` / `Ex` from live rates via
///   [`select_dynamic_currency`] using `total_ex`.
/// - `DisplayCurrency::Exalted`: shows `Div` when `total_ex >= 0.95 * divine_rate_ex`, else `Ex`.
/// - `DisplayCurrency::Chaos`: converts via `chaos_rate_ex` (`Ch`), falling back to `Ex` if unavailable.
/// - `DisplayCurrency::Divine`: shows `Div` when `total_ex / divine_rate_ex >= 0.05` (e.g. `0.42 Div`
///   / `1.5 Div`), falling back to `Ex` if `divine_rate_ex` is unavailable or below `0.05 Div`.
#[must_use]
pub fn format_price_badge(
    total_ex: f64,
    unit_ex: f64,
    qty: u32,
    display_currency: DisplayCurrency,
    divine_rate_ex: Option<f64>,
    chaos_rate_ex: Option<f64>,
    show_stack_breakdown: bool,
) -> String {
    match display_currency {
        DisplayCurrency::Auto => {
            let (chosen, rate, suffix) =
                select_dynamic_currency(total_ex, divine_rate_ex, chaos_rate_ex);
            let one_decimal_below = if chosen == DisplayCurrency::Divine {
                100.0
            } else {
                10.0
            };
            format_unit_or_total(
                total_ex / rate,
                unit_ex / rate,
                qty,
                show_stack_breakdown,
                one_decimal_below,
                suffix,
            )
        }
        DisplayCurrency::Exalted => {
            if let Some(rate) = divine_rate_ex
                && rate.is_finite()
                && rate > 0.0
                && total_ex >= rate * 0.95
            {
                let div = total_ex / rate;
                return format!("{} Div", format_compact_num(div, 100.0));
            }
            format_exalted_fallback(total_ex, unit_ex, qty, show_stack_breakdown)
        }
        DisplayCurrency::Chaos => {
            if let Some(rate) = chaos_rate_ex
                && rate.is_finite()
                && rate > 0.0
            {
                let total_ch = total_ex / rate;
                let unit_ch = unit_ex / rate;
                return format_unit_or_total(
                    total_ch,
                    unit_ch,
                    qty,
                    show_stack_breakdown,
                    10.0,
                    "Ch",
                );
            }
            format_exalted_fallback(total_ex, unit_ex, qty, show_stack_breakdown)
        }
        DisplayCurrency::Divine => {
            if let Some(rate) = divine_rate_ex
                && rate.is_finite()
                && rate > 0.0
            {
                let div = total_ex / rate;
                if div >= 0.05 {
                    return format!("{} Div", format_divine_num(div));
                }
            }
            format_exalted_fallback(total_ex, unit_ex, qty, show_stack_breakdown)
        }
    }
}

fn format_range_bound(val: f64, one_decimal_below: f64) -> String {
    if val > 0.0 && val < 0.05 {
        "<0.1".to_owned()
    } else {
        format_compact_num(val, one_decimal_below)
    }
}

fn format_scaled_range(min_val: f64, max_val: f64, one_decimal_below: f64, unit: &str) -> String {
    let min_s = format_range_bound(min_val, one_decimal_below);
    let max_s = format_range_bound(max_val, one_decimal_below);
    if min_s == max_s {
        format!("{min_s} {unit}")
    } else {
        format!("{min_s}\u{2013}{max_s} {unit}")
    }
}

fn format_divine_range(min_div: f64, max_div: f64) -> String {
    let min_s = format_divine_num(min_div);
    let max_s = format_divine_num(max_div);
    if min_s == max_s {
        format!("{min_s} Div")
    } else {
        format!("{min_s}\u{2013}{max_s} Div")
    }
}

/// Parses `"diverging: <min>–<max> Ex"` (en-dash or ASCII hyphen) from a `PriceQuote::note`.
fn parse_diverging_range_ex(note: &str) -> Option<(f64, f64)> {
    let idx = note.find("diverging:")?;
    let after = note[idx + "diverging:".len()..].trim_start();
    let range_part = after.split(" Ex").next()?.trim();
    let (min_raw, max_raw) = range_part
        .split_once('\u{2013}')
        .or_else(|| range_part.split_once('-'))?;
    let min_ex = min_raw.trim().parse::<f64>().ok()?;
    let max_ex = max_raw.trim().parse::<f64>().ok()?;
    if min_ex.is_finite() && max_ex.is_finite() && min_ex > 0.0 && max_ex >= min_ex {
        Some((min_ex, max_ex))
    } else {
        None
    }
}

/// Resolves the exact `(min_ex, max_ex)` diverging spread for a quote, preferring the structured
/// unrounded `diverging_range_ex` field and falling back to parsing `note` for legacy cached JSON.
pub(crate) fn resolve_diverging_range_ex(
    diverging_range_ex: Option<(f64, f64)>,
    note: Option<&str>,
) -> Option<(f64, f64)> {
    if let Some((min_ex, max_ex)) = diverging_range_ex
        && min_ex.is_finite()
        && max_ex.is_finite()
        && min_ex > 0.0
        && max_ex >= min_ex
    {
        return Some((min_ex, max_ex));
    }
    note.and_then(parse_diverging_range_ex)
}

fn format_suspect_range_bounds(
    bounds: (f64, f64),
    qty: u32,
    display_currency: DisplayCurrency,
    divine_rate_ex: Option<f64>,
    chaos_rate_ex: Option<f64>,
) -> Option<String> {
    if qty == 0 {
        return None;
    }
    let (unit_min_ex, unit_max_ex) = bounds;
    let scale = f64::from(qty);
    let min_ex = unit_min_ex * scale;
    let max_ex = unit_max_ex * scale;
    if !min_ex.is_finite() || !max_ex.is_finite() || min_ex <= 0.0 || max_ex < min_ex {
        return None;
    }

    let formatted = match display_currency {
        DisplayCurrency::Auto => {
            let (chosen, rate, suffix) =
                select_dynamic_currency(max_ex, divine_rate_ex, chaos_rate_ex);
            let one_decimal_below = if chosen == DisplayCurrency::Divine {
                100.0
            } else {
                10.0
            };
            format_scaled_range(min_ex / rate, max_ex / rate, one_decimal_below, suffix)
        }
        DisplayCurrency::Exalted => {
            if let Some(rate) = divine_rate_ex
                && rate.is_finite()
                && rate > 0.0
                && max_ex >= rate * 0.95
                && min_ex / rate >= 0.1
            {
                format_scaled_range(min_ex / rate, max_ex / rate, 100.0, "Div")
            } else {
                format_scaled_range(min_ex, max_ex, 10.0, "Ex")
            }
        }
        DisplayCurrency::Chaos => {
            if let Some(rate) = chaos_rate_ex
                && rate.is_finite()
                && rate > 0.0
            {
                format_scaled_range(min_ex / rate, max_ex / rate, 10.0, "Ch")
            } else {
                format_scaled_range(min_ex, max_ex, 10.0, "Ex")
            }
        }
        DisplayCurrency::Divine => {
            if let Some(rate) = divine_rate_ex
                && rate.is_finite()
                && rate > 0.0
                && min_ex / rate >= 0.05
            {
                format_divine_range(min_ex / rate, max_ex / rate)
            } else {
                format_scaled_range(min_ex, max_ex, 10.0, "Ex")
            }
        }
    };
    Some(formatted)
}

/// Formats a compact `<min>–<max> <unit>` range from a `PriceQuote::note` containing
/// `"diverging: <min>–<max> Ex"`, multiplied by `qty` and converted to `display_currency`.
#[must_use]
pub fn format_suspect_range(
    note: Option<&str>,
    qty: u32,
    display_currency: DisplayCurrency,
    divine_rate_ex: Option<f64>,
    chaos_rate_ex: Option<f64>,
) -> Option<String> {
    let bounds = parse_diverging_range_ex(note?)?;
    format_suspect_range_bounds(bounds, qty, display_currency, divine_rate_ex, chaos_rate_ex)
}

/// Prefixes a formatted price badge with status symbols so confidence/rank colors are
/// self-explanatory. Enforces the Solid-only `★` guard and hides fabricated midpoints for
/// `PriceConfidence::Suspect` (displaying `"⚠ разброс"` when no explicit range is available).
#[must_use]
pub fn decorate_price_badge(
    price: &str,
    confidence: PriceConfidence,
    highlight_rank: Option<u8>,
    _language: GameLanguage,
) -> String {
    if confidence == PriceConfidence::Unknown {
        return "?".to_owned();
    }
    if confidence == PriceConfidence::Suspect {
        return "⚠ разброс".to_owned();
    }
    if highlight_rank == Some(1) && confidence == PriceConfidence::Solid {
        return format!("★ {price}");
    }
    match confidence {
        PriceConfidence::LowVol => format!("~{price}"),
        PriceConfidence::Solid => price.to_owned(),
        PriceConfidence::Suspect | PriceConfidence::Unknown => unreachable!(),
    }
}

/// Decorates a quote price badge, preferring structured `diverging_range_ex` over `note`
/// parsing when formatting `PriceConfidence::Suspect` ranges.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decorate_quote_badge(
    price: &str,
    confidence: PriceConfidence,
    diverging_range_ex: Option<(f64, f64)>,
    note: Option<&str>,
    qty: u32,
    cfg: OverlayScanConfig,
    divine_rate_ex: Option<f64>,
    chaos_rate_ex: Option<f64>,
) -> String {
    if confidence == PriceConfidence::Suspect
        && let Some(bounds) = resolve_diverging_range_ex(diverging_range_ex, note)
        && let Some(range) = format_suspect_range_bounds(
            bounds,
            qty,
            cfg.display_currency,
            divine_rate_ex,
            chaos_rate_ex,
        )
    {
        return format!("⚠ {range}");
    }
    decorate_price_badge(price, confidence, None, cfg.language)
}

/// Decorates a quote price badge, rendering `"⚠ <min>–<max> <unit>"` for
/// `PriceConfidence::Suspect` when `note` contains a diverging price range (falling back to
/// `"⚠ разброс"` / `"⚠ spread"` only when no range is present).
#[must_use]
pub fn decorate_suspect_or_price_badge(
    price: &str,
    confidence: PriceConfidence,
    note: Option<&str>,
    qty: u32,
    cfg: OverlayScanConfig,
    divine_rate_ex: Option<f64>,
    chaos_rate_ex: Option<f64>,
) -> String {
    decorate_quote_badge(
        price,
        confidence,
        None,
        note,
        qty,
        cfg,
        divine_rate_ex,
        chaos_rate_ex,
    )
}

#[cfg(test)]
mod tests {
    use poe2_core::{DisplayCurrency, GameLanguage, PriceConfidence};

    use super::{
        LEGEND_TEXT_RU, OverlayScanConfig, decorate_price_badge, decorate_suspect_or_price_badge,
        format_price_badge, format_suspect_range, legend_text, select_dynamic_currency,
    };

    #[test]
    fn badge_decoration_matches_confidence_and_best_rank() {
        assert_eq!(
            decorate_price_badge("50 Ex", PriceConfidence::Solid, Some(1), GameLanguage::En),
            "★ 50 Ex"
        );
        assert_eq!(
            decorate_price_badge("50 Ex", PriceConfidence::LowVol, Some(1), GameLanguage::En),
            "~50 Ex"
        );
        assert_eq!(
            decorate_price_badge("12 Ex", PriceConfidence::LowVol, None, GameLanguage::Ru),
            "~12 Ex"
        );
        assert_eq!(
            decorate_price_badge("501 Ex", PriceConfidence::Suspect, None, GameLanguage::En),
            "⚠ разброс"
        );
        assert_eq!(
            decorate_price_badge(
                "501 Ex",
                PriceConfidence::Suspect,
                Some(1),
                GameLanguage::Ru
            ),
            "⚠ разброс"
        );
        assert_eq!(
            decorate_price_badge("12 Ex", PriceConfidence::Solid, None, GameLanguage::En),
            "12 Ex"
        );
        assert_eq!(
            decorate_price_badge("12 Ex", PriceConfidence::Unknown, None, GameLanguage::En),
            "?"
        );
    }

    #[test]
    fn format_price_badge_never_renders_zero_for_positive_tiny_prices() {
        // Single tiny positive item -> `<0.1 Ex` / `<0.1 Ch`.
        assert_eq!(
            format_price_badge(
                0.02,
                0.02,
                1,
                DisplayCurrency::Exalted,
                Some(150.0),
                Some(3.0),
                false
            ),
            "<0.1 Ex"
        );
        assert_eq!(
            format_price_badge(
                0.06,
                0.06,
                1,
                DisplayCurrency::Chaos,
                Some(150.0),
                Some(3.0),
                false
            ),
            "<0.1 Ch"
        );
        // Stack where unit rounds to 0 (`20 × 0.02 Ex = 0.4 Ex`) omits `20×0 Ex` and shows stack total.
        assert_eq!(
            format_price_badge(
                0.4,
                0.02,
                20,
                DisplayCurrency::Exalted,
                Some(150.0),
                Some(3.0),
                true
            ),
            "0.4 Ex"
        );
        // Stack where both unit and total are `< 0.05` shows `<0.1 Ex`.
        assert_eq!(
            format_price_badge(
                0.04,
                0.002,
                20,
                DisplayCurrency::Exalted,
                Some(150.0),
                Some(3.0),
                true
            ),
            "<0.1 Ex"
        );
        // Chaos stack where unit_ch < 0.05 omits `20×0 Ch` and shows stack total.
        assert_eq!(
            format_price_badge(
                1.2,
                0.06,
                20,
                DisplayCurrency::Chaos,
                Some(150.0),
                Some(3.0),
                true
            ),
            "0.4 Ch"
        );
    }

    #[test]
    fn format_price_badge_supports_exalted_and_chaos_modes() {
        let cases = [
            (
                145.0,
                145.0,
                1,
                DisplayCurrency::Exalted,
                Some(150.0),
                Some(3.0),
                false,
                "1 Div",
            ),
            (
                225.0,
                225.0,
                1,
                DisplayCurrency::Exalted,
                Some(150.0),
                Some(3.0),
                false,
                "1.5 Div",
            ),
            (
                45.0,
                15.0,
                3,
                DisplayCurrency::Exalted,
                Some(150.0),
                Some(3.0),
                true,
                "3×15 Ex",
            ),
            (
                30.0,
                30.0,
                1,
                DisplayCurrency::Chaos,
                Some(150.0),
                Some(3.0),
                false,
                "10 Ch",
            ),
            (
                45.0,
                15.0,
                3,
                DisplayCurrency::Chaos,
                Some(150.0),
                Some(3.0),
                true,
                "3×5 Ch",
            ),
            (
                30.0,
                30.0,
                1,
                DisplayCurrency::Chaos,
                Some(150.0),
                None,
                false,
                "30 Ex",
            ),
        ];
        for (total, unit, qty, cur, div, chaos, stack, expected) in cases {
            assert_eq!(
                format_price_badge(total, unit, qty, cur, div, chaos, stack),
                expected
            );
        }
    }

    #[test]
    fn format_price_badge_supports_divine_mode_and_fallbacks() {
        let cases = [
            (63.0, Some(150.0), "0.42 Div"),
            (225.0, Some(150.0), "1.5 Div"),
            (6.0, Some(150.0), "6 Ex"),
            (63.0, None, "63 Ex"),
        ];
        for (total, div, expected) in cases {
            assert_eq!(
                format_price_badge(
                    total,
                    total,
                    1,
                    DisplayCurrency::Divine,
                    div,
                    Some(3.0),
                    false
                ),
                expected
            );
        }
    }

    #[test]
    fn legend_text_always_uses_russian_regardless_of_ocr_language() {
        assert_eq!(legend_text(GameLanguage::Ru), LEGEND_TEXT_RU);
        assert_eq!(legend_text(GameLanguage::En), LEGEND_TEXT_RU);
        assert_eq!(legend_text(GameLanguage::Auto), LEGEND_TEXT_RU);
    }

    #[test]
    fn suspect_range_parses_scales_converts_and_falls_back_cleanly() {
        let note = "diverging: 0.90\u{2013}1.80 Ex (source divergence 2.00x; poe.ninja=0.90, poe2scout=1.80)";
        let chaos_cfg = OverlayScanConfig {
            language: GameLanguage::Ru,
            display_currency: DisplayCurrency::Chaos,
            ..OverlayScanConfig::default()
        };
        assert_eq!(
            decorate_suspect_or_price_badge(
                "0.4 Ch",
                PriceConfidence::Suspect,
                Some(note),
                1,
                chaos_cfg,
                Some(150.0),
                Some(3.0),
            ),
            "⚠ 0.3\u{2013}0.6 Ch"
        );

        let ex_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Exalted,
            ..OverlayScanConfig::default()
        };
        assert_eq!(
            decorate_suspect_or_price_badge(
                "6.5 Ex",
                PriceConfidence::Suspect,
                Some("diverging: 2.0\u{2013}4.5 Ex (source divergence 2.25x)"),
                2,
                ex_cfg,
                Some(150.0),
                Some(3.0),
            ),
            "⚠ 4\u{2013}9 Ex"
        );

        let div_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Divine,
            ..OverlayScanConfig::default()
        };
        assert_eq!(
            decorate_suspect_or_price_badge(
                "0.15 Div",
                PriceConfidence::Suspect,
                Some("diverging: 15.0\u{2013}30.0 Ex (source divergence 2.00x)"),
                1,
                div_cfg,
                Some(150.0),
                Some(3.0),
            ),
            "⚠ 0.1\u{2013}0.2 Div"
        );
        // Sub-0.05 Div range falls back to Ex.
        assert_eq!(
            format_suspect_range(
                Some("diverging: 1.0\u{2013}4.0 Ex (source divergence 4.00x)"),
                1,
                DisplayCurrency::Divine,
                Some(150.0),
                Some(3.0),
            ),
            Some("1\u{2013}4 Ex".to_owned())
        );

        // Missing or unparsable note falls back to localized blank spread label.
        assert_eq!(
            decorate_suspect_or_price_badge(
                "50 Ex",
                PriceConfidence::Suspect,
                None,
                1,
                chaos_cfg,
                Some(150.0),
                Some(3.0),
            ),
            "⚠ разброс"
        );
        assert_eq!(
            decorate_suspect_or_price_badge(
                "50 Ex",
                PriceConfidence::Suspect,
                Some("unstructured note"),
                1,
                ex_cfg,
                Some(150.0),
                Some(3.0),
            ),
            "⚠ разброс"
        );
    }

    #[test]
    fn auto_dynamic_currency_ladder_handles_normal_and_flipped_economies() {
        // Normal economy: Div=265 Ex, Ch=14 Ex -> ladder [Div(265), Ch(14), Ex(1)].
        assert_eq!(
            select_dynamic_currency(300.0, Some(265.0), Some(14.0)),
            (DisplayCurrency::Divine, 265.0, "Div")
        );
        assert_eq!(
            select_dynamic_currency(20.0, Some(265.0), Some(14.0)),
            (DisplayCurrency::Chaos, 14.0, "Ch")
        );
        assert_eq!(
            select_dynamic_currency(5.9, Some(265.0), Some(14.0)),
            (DisplayCurrency::Exalted, 1.0, "Ex")
        );
        assert_eq!(
            select_dynamic_currency(0.8, Some(265.0), Some(14.0)),
            (DisplayCurrency::Exalted, 1.0, "Ex")
        );

        for (total_ex, expected) in [
            (300.0, "1.1 Div"),
            (20.0, "1.4 Ch"),
            (5.9, "5.9 Ex"),
            (0.8, "0.8 Ex"),
        ] {
            assert_eq!(
                format_price_badge(
                    total_ex,
                    total_ex,
                    1,
                    DisplayCurrency::Auto,
                    Some(265.0),
                    Some(14.0),
                    false
                ),
                expected
            );
        }

        // Flipped economy (Ex > Chaos): Div=100 Ex, Ch=0.5 Ex -> ladder [Div(100), Ex(1), Ch(0.5)].
        assert_eq!(
            select_dynamic_currency(150.0, Some(100.0), Some(0.5)),
            (DisplayCurrency::Divine, 100.0, "Div")
        );
        assert_eq!(
            select_dynamic_currency(3.0, Some(100.0), Some(0.5)),
            (DisplayCurrency::Exalted, 1.0, "Ex")
        );
        assert_eq!(
            select_dynamic_currency(0.6, Some(100.0), Some(0.5)),
            (DisplayCurrency::Chaos, 0.5, "Ch")
        );
        assert_eq!(
            select_dynamic_currency(0.2, Some(100.0), Some(0.5)),
            (DisplayCurrency::Chaos, 0.5, "Ch")
        );

        for (total_ex, expected) in [
            (150.0, "1.5 Div"),
            (3.0, "3 Ex"),
            (0.6, "1.2 Ch"),
            (0.2, "0.4 Ch"),
        ] {
            assert_eq!(
                format_price_badge(
                    total_ex,
                    total_ex,
                    1,
                    DisplayCurrency::Auto,
                    Some(100.0),
                    Some(0.5),
                    false
                ),
                expected
            );
        }

        // Stack breakdown under Auto converts both total & unit in the chosen currency.
        assert_eq!(
            format_price_badge(
                45.0,
                15.0,
                3,
                DisplayCurrency::Auto,
                Some(265.0),
                Some(14.0),
                true
            ),
            "3×1.1 Ch"
        );
    }

    #[test]
    fn suspect_range_under_auto_uses_max_bound_currency() {
        let auto_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Auto,
            ..OverlayScanConfig::default()
        };
        assert_eq!(
            decorate_suspect_or_price_badge(
                "6.5 Ex",
                PriceConfidence::Suspect,
                Some("diverging: 4.0\u{2013}9.0 Ex (source divergence 2.25x)"),
                1,
                auto_cfg,
                Some(265.0),
                Some(14.0),
            ),
            "⚠ 4\u{2013}9 Ex"
        );
        assert_eq!(
            decorate_suspect_or_price_badge(
                "2.1 Ch",
                PriceConfidence::Suspect,
                Some("diverging: 20.0\u{2013}40.0 Ex (source divergence 2.00x)"),
                1,
                auto_cfg,
                Some(265.0),
                Some(14.0),
            ),
            "⚠ 1.4\u{2013}2.9 Ch"
        );
    }
}

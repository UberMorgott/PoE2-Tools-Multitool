//! Expedition Runeshape single-shot analyzer.

use std::sync::Mutex;

use poe2_core::{
    FrameSnapshot, GameLanguage, OcrLine, OverlayAnnotation, PriceBook, PriceConfidence,
    PriceQuote, Rect,
};
use poe2_vision::expedition::{RuneshapePanel, locate_runeshape_panel, parse_runeshape_line};
use poe2_vision::game_view::{NormalizedView, normalize_to_1440, resize_region_bilinear};
use poe2_vision::win_ocr::OcrEngineHandle;

use crate::overlay_modules::{
    OverlayModule, OverlayScanConfig, build_legend_annotation, decorate_price_badge,
    decorate_quote_badge, format_price_badge,
};

/// Maximum number of unmatched Runeshape row strips re-OCR'd at 2× native resolution per scan.
const MAX_PASS2_STRIPS: usize = 6;

/// Single-shot Expedition Runeshape panel detector, `WinRT` OCR reader, and fuzzy pricer.
#[derive(Debug)]
pub struct ExpeditionModule {
    default_config: OverlayScanConfig,
    ocr_engines: Mutex<Vec<(GameLanguage, OcrEngineHandle)>>,
}

impl Default for ExpeditionModule {
    fn default() -> Self {
        Self::with_config(OverlayScanConfig::default())
    }
}

impl ExpeditionModule {
    /// Creates an [`ExpeditionModule`] configured for `language` and display filters.
    #[must_use]
    pub const fn new(
        language: GameLanguage,
        show_unknown_badges: bool,
        min_display_ex: f64,
    ) -> Self {
        Self::with_config(OverlayScanConfig {
            language,
            display_currency: poe2_core::DisplayCurrency::Exalted,
            show_unknown_badges,
            show_legend: false,
            min_display_ex,
        })
    }

    /// Creates an [`ExpeditionModule`] with full [`OverlayScanConfig`] defaults.
    #[must_use]
    pub const fn with_config(default_config: OverlayScanConfig) -> Self {
        Self {
            default_config,
            ocr_engines: Mutex::new(Vec::new()),
        }
    }

    /// Clears all cached `WinRT` OCR engine handles (e.g. after installing a new language pack).
    pub fn clear_ocr_cache(&self) {
        let mut guard = self
            .ocr_engines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.clear();
    }

    /// Lazily resolves and caches the `WinRT` OCR engine handle for `language`.
    ///
    /// Never caches an `Auto` fallback handle under a missing `language` key: if `language` is
    /// not installed, returns `Auto` transiently so installing the language pack later takes
    /// effect immediately without poisoning the cache.
    fn get_or_init_ocr(&self, language: GameLanguage) -> Option<OcrEngineHandle> {
        {
            let guard = self
                .ocr_engines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((_, handle)) = guard.iter().find(|(lang, _)| *lang == language) {
                return Some(handle.clone());
            }
        }
        if let Ok(handle) = OcrEngineHandle::new(language) {
            let mut guard = self
                .ocr_engines
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !guard.iter().any(|(lang, _)| *lang == language) {
                guard.push((language, handle.clone()));
            }
            return Some(handle);
        }
        if language == GameLanguage::Auto {
            return None;
        }
        OcrEngineHandle::new(GameLanguage::Auto).ok()
    }

    /// Resolves and caches an exact `WinRT` OCR engine handle for `language` without silently
    /// substituting `Auto` if the language pack is not installed.
    fn get_exact_ocr(&self, language: GameLanguage) -> Option<OcrEngineHandle> {
        let mut guard = self
            .ocr_engines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, handle)) = guard.iter().find(|(lang, _)| *lang == language) {
            return Some(handle.clone());
        }
        let handle = OcrEngineHandle::new(language).ok()?;
        guard.push((language, handle.clone()));
        Some(handle)
    }

    /// Returns the resolved OCR language tag once initialized (or attempts initialization).
    #[must_use]
    pub fn resolved_ocr_tag(&self) -> String {
        self.get_or_init_ocr(self.default_config.language)
            .map_or_else(|| "unavailable".to_owned(), |h| h.resolved_tag().to_owned())
    }

    /// Runs single-shot Expedition analysis using a per-scan [`OverlayScanConfig`].
    #[must_use]
    pub fn analyze_with_config(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        cfg: OverlayScanConfig,
    ) -> Vec<OverlayAnnotation> {
        self.analyze_with_config_and_bounds(frame, prices, cfg).0
    }

    /// Runs single-shot Expedition analysis using a per-scan [`OverlayScanConfig`], also returning
    /// the detected Runeshape panel bounds in client coordinates even if OCR yields 0 annotations
    /// so downstream stash fallback can exclude the open Runeshape book.
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn analyze_with_config_and_bounds(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        cfg: OverlayScanConfig,
    ) -> (Vec<OverlayAnnotation>, Option<Rect>) {
        if !frame.is_valid() || frame.width < 320 || frame.height < 240 {
            return (Vec::new(), None);
        }

        let (view, norm) = normalize_to_1440(frame);
        let Some(panel) = locate_runeshape_panel(&norm) else {
            return (Vec::new(), None);
        };
        let panel_client = Some(view.to_client_rect(panel.panel_rect));

        let Some(engine) = self.get_or_init_ocr(cfg.language) else {
            return (Vec::new(), panel_client);
        };
        let Ok(pass1_lines) = engine.recognize_lines(&norm, panel.text_list_rect) else {
            return (Vec::new(), panel_client);
        };

        let mut resolved = resolve_runeshape_rows(
            &panel,
            pass1_lines,
            prices,
            norm.width,
            norm.height,
            |_row_idx, strip_1440| ocr_strip_2x(&engine, frame, &view, strip_1440),
        );

        let primary_priced = count_priced_rows(&resolved, prices);
        if primary_priced == 0
            && let Some(fb_lang) = fallback_ocr_language(cfg.language, engine.resolved_tag())
            && let Some(fb_engine) = self.get_exact_ocr(fb_lang)
            && !fb_engine
                .resolved_tag()
                .eq_ignore_ascii_case(engine.resolved_tag())
            && let Ok(fb_pass1_lines) = fb_engine.recognize_lines(&norm, panel.text_list_rect)
        {
            let fb_resolved = resolve_runeshape_rows(
                &panel,
                fb_pass1_lines,
                prices,
                norm.width,
                norm.height,
                |_row_idx, strip_1440| ocr_strip_2x(&fb_engine, frame, &view, strip_1440),
            );
            let fb_priced = count_priced_rows(&fb_resolved, prices);
            if fb_priced > primary_priced
                || (fb_priced == 0 && resolved.is_empty() && !fb_resolved.is_empty())
            {
                resolved = fb_resolved;
            }
        }

        let annotations = build_annotations_from_rows(
            &panel,
            resolved,
            &view,
            norm.width,
            norm.height,
            prices,
            cfg,
        );
        (annotations, panel_client)
    }
}

fn fallback_ocr_language(requested: GameLanguage, resolved_tag: &str) -> Option<GameLanguage> {
    let tag_lower = resolved_tag.to_ascii_lowercase();
    match requested {
        GameLanguage::En => Some(GameLanguage::Ru),
        GameLanguage::Ru => Some(GameLanguage::En),
        GameLanguage::Auto => {
            if tag_lower.starts_with("en") {
                Some(GameLanguage::Ru)
            } else if tag_lower.starts_with("ru") {
                Some(GameLanguage::En)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn count_priced_rows(rows: &[ResolvedRow], prices: &dyn PriceBook) -> usize {
    rows.iter()
        .filter(|row| match row {
            ResolvedRow::ExactUnknownQty { .. } => true,
            ResolvedRow::Parsed { item_name, .. } => prices
                .lookup_fuzzy(item_name)
                .is_some_and(|(_, q)| is_valid_quote(&q)),
            ResolvedRow::UnpricedReward { .. } => false,
        })
        .count()
}

#[derive(Debug, Clone, PartialEq)]
enum ResolvedRow {
    Parsed {
        qty: u32,
        item_name: String,
        rect: Rect,
    },
    ExactUnknownQty {
        item_name: String,
        rect: Rect,
        quote: PriceQuote,
    },
    UnpricedReward {
        item_name: String,
        rect: Rect,
    },
}

fn match_row_index(row_rects: &[Rect], line_rect: Rect) -> Option<usize> {
    let center_y = line_rect.y.saturating_add(line_rect.height / 2);
    if let Some(idx) = row_rects
        .iter()
        .position(|r| center_y >= r.y && center_y <= r.y.saturating_add(r.height))
    {
        return Some(idx);
    }
    row_rects
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            center_y >= r.y.saturating_sub(4)
                && center_y <= r.y.saturating_add(r.height).saturating_add(4)
        })
        .min_by_key(|(_, r)| {
            let bottom = r.y.saturating_add(r.height);
            if center_y < r.y {
                r.y - center_y
            } else {
                center_y.saturating_sub(bottom)
            }
        })
        .map(|(idx, _)| idx)
}

fn strip_text_rect_1440(panel: &RuneshapePanel, row: Rect, frame_w: u32, frame_h: u32) -> Rect {
    let x = panel.text_list_rect.x.min(frame_w);
    let right = panel
        .text_list_rect
        .x
        .saturating_add(panel.text_list_rect.width)
        .min(frame_w);
    let y = row.y.min(frame_h);
    let bottom = row.y.saturating_add(row.height).min(frame_h);
    Rect {
        x,
        y,
        width: right.saturating_sub(x),
        height: bottom.saturating_sub(y),
    }
}

/// Crops `strip_1440` from the native client `frame`, upscales 2× bilinearly, runs `WinRT` OCR,
/// and maps resulting line boxes back to 1440p coordinates.
fn ocr_strip_2x(
    engine: &OcrEngineHandle,
    frame: &FrameSnapshot,
    view: &NormalizedView,
    strip_1440: Rect,
) -> Vec<OcrLine> {
    let strip_native = view.to_client_rect(strip_1440);
    if strip_native.width < 16 || strip_native.height < 12 {
        return Vec::new();
    }
    let up_w = strip_native.width.saturating_mul(2);
    let up_h = strip_native.height.saturating_mul(2);
    let upscaled = resize_region_bilinear(
        frame,
        strip_native.x,
        strip_native.y,
        strip_native.width,
        strip_native.height,
        up_w,
        up_h,
    );
    let up_rect = Rect {
        x: 0,
        y: 0,
        width: up_w,
        height: up_h,
    };
    let Ok(up_lines) = engine.recognize_lines(&upscaled, up_rect) else {
        return Vec::new();
    };
    up_lines
        .into_iter()
        .map(|line| {
            let native_line = Rect {
                x: strip_native.x.saturating_add(line.rect.x / 2),
                y: strip_native.y.saturating_add(line.rect.y / 2),
                width: line.rect.width.div_ceil(2).max(1),
                height: line.rect.height.div_ceil(2).max(1),
            };
            OcrLine {
                text: line.text,
                rect: view.to_ref_rect(native_line),
            }
        })
        .collect()
}

fn clean_exact_name_candidate(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '•' | '·' | '-' | '—' | '*' | ':' | '|'))
        .trim();
    if trimmed.chars().count() < 2 || !trimmed.chars().any(char::is_alphabetic) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn is_valid_quote(quote: &PriceQuote) -> bool {
    quote.confidence != PriceConfidence::Unknown
        && quote.chaos_or_exalt_value.is_finite()
        && quote.chaos_or_exalt_value > 0.0
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ParsedCandidateRank {
    /// Syntactically parsed `Nx <text>` that did not resolve in `prices` (e.g. OCR noise `"1x II"`).
    Unpriced = 0,
    /// Known non-market reward label (e.g. `"Random Currency"` / `"Случайная валюта"`).
    KnownRewardPattern = 1,
    /// Resolves via `prices.lookup_fuzzy()` to a valid non-Unknown quote.
    PricedFuzzy = 2,
    /// Resolves via exact `prices.lookup()` to a valid non-Unknown quote.
    PricedExact = 3,
}

const UNIQUE_CATEGORY_REWARDS: &[&str] = &[
    "unique helmet",
    "unique gloves",
    "unique boots",
    "unique body armour",
    "unique weapon",
    "unique ring",
    "unique amulet",
    "unique belt",
    "unique shield",
    "unique quiver",
    "unique focus",
    "unique flask",
    "unique charm",
    "unique jewel",
    "уникальный шлем",
    "уникальные перчатки",
    "уникальные сапоги",
    "уникальный нательный доспех",
    "уникальный доспех",
    "уникальное оружие",
    "уникальное кольцо",
    "уникальный амулет",
    "уникальный пояс",
    "уникальный щит",
    "уникальный колчан",
    "уникальный фокус",
    "уникальный флакон",
    "уникальный оберег",
    "уникальный самоцвет",
];

const NON_MARKET_EXACT_REWARDS: &[&str] = &[
    "verisium pile",
    "залежи веризия",
    "куча веризия",
    "currency",
    "random currency",
    "валюта",
    "случайная валюта",
];

const RANDOM_REWARD_WORDS: &[&str] = &[
    "currency", "unique", "rune", "essence", "omen", "jewel", "flask", "charm", "weapon", "armour",
    "helmet", "gloves", "boots", "ring", "amulet", "belt", "shield", "quiver", "focus", "gem",
    "waystone", "tablet", "fragment",
];

fn is_known_reward_pattern(name: &str) -> bool {
    let lower = name.trim().to_lowercase();
    lower.starts_with("random ")
        || lower.contains("currency")
        || lower.starts_with("случайн")
        || lower.contains("валют")
}

fn is_known_non_market_runeshape_reward(line: &str) -> bool {
    let lower = line.trim().to_lowercase();
    if lower.is_empty() || lower.starts_with("skill level") || lower.starts_with("level ") {
        return false;
    }
    if let Some(rest) = lower
        .strip_prefix("skill:")
        .or_else(|| lower.strip_prefix("умение:"))
        .or_else(|| lower.strip_prefix("support:"))
        .or_else(|| lower.strip_prefix("поддержка:"))
    {
        return rest.trim().chars().any(char::is_alphabetic);
    }
    if NON_MARKET_EXACT_REWARDS.contains(&lower.as_str())
        || UNIQUE_CATEGORY_REWARDS.contains(&lower.as_str())
    {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("random ") {
        let rest = rest.trim();
        return RANDOM_REWARD_WORDS
            .iter()
            .any(|&w| rest == w || rest.strip_prefix(w).is_some_and(|s| s.starts_with(' ')));
    }
    false
}

fn find_non_market_reward(lines: &[OcrLine]) -> Option<(String, Rect)> {
    for line in lines {
        let Some(candidate) = clean_exact_name_candidate(&line.text) else {
            continue;
        };
        if is_known_non_market_runeshape_reward(&candidate) {
            return Some((candidate, line.rect));
        }
    }
    None
}

fn rank_parsed_candidate(item_name: &str, prices: &dyn PriceBook) -> ParsedCandidateRank {
    if prices.lookup(item_name).is_some_and(|q| is_valid_quote(&q)) {
        ParsedCandidateRank::PricedExact
    } else if prices
        .lookup_fuzzy(item_name)
        .is_some_and(|(_, q)| is_valid_quote(&q))
    {
        ParsedCandidateRank::PricedFuzzy
    } else if is_known_reward_pattern(item_name) {
        ParsedCandidateRank::KnownRewardPattern
    } else {
        ParsedCandidateRank::Unpriced
    }
}

fn best_parsed_candidate(
    candidates: &[(u32, String, Rect)],
    prices: &dyn PriceBook,
) -> Option<(ParsedCandidateRank, u32, String, Rect)> {
    let mut best: Option<(ParsedCandidateRank, u32, String, Rect)> = None;
    for (qty, name, rect) in candidates {
        let rank = rank_parsed_candidate(name, prices);
        if best
            .as_ref()
            .is_none_or(|(best_rank, _, _, _)| rank > *best_rank)
        {
            best = Some((rank, *qty, name.clone(), *rect));
        }
    }
    best
}

fn find_exact_priced_quote(
    lines: &[OcrLine],
    prices: &dyn PriceBook,
) -> Option<(String, Rect, PriceQuote)> {
    for line in lines {
        let Some(candidate) = clean_exact_name_candidate(&line.text) else {
            continue;
        };
        if let Some(quote) = prices.lookup(&candidate)
            && is_valid_quote(&quote)
        {
            return Some((candidate, line.rect, quote));
        }
    }
    None
}

fn select_row_after_pass2(
    best_p1: Option<(ParsedCandidateRank, u32, String, Rect)>,
    unparsed_p1: &[OcrLine],
    pass2_lines: &[OcrLine],
    prices: &dyn PriceBook,
) -> Option<ResolvedRow> {
    let parsed_p2: Vec<(u32, String, Rect)> = pass2_lines
        .iter()
        .filter_map(|line| {
            parse_runeshape_line(&line.text).map(|(qty, name)| (qty, name, line.rect))
        })
        .collect();
    let best_p2 = best_parsed_candidate(&parsed_p2, prices);

    // 1. Prefer any Pass-2 parsed line that resolves to a valid price.
    if let Some((rank, qty, item_name, rect)) = &best_p2
        && *rank >= ParsedCandidateRank::PricedFuzzy
    {
        return Some(ResolvedRow::Parsed {
            qty: *qty,
            item_name: item_name.clone(),
            rect: *rect,
        });
    }

    // 2. Preserve exact `prices.lookup()` fallback strictly ABOVE unresolvable parsed noise
    //    (e.g. noisy Pass-2 `"1x II"` must NEVER overwrite a valid Pass-1 exact item name).
    if let Some((item_name, rect, quote)) = find_exact_priced_quote(pass2_lines, prices)
        .or_else(|| find_exact_priced_quote(unparsed_p1, prices))
    {
        return Some(ResolvedRow::ExactUnknownQty {
            item_name,
            rect,
            quote,
        });
    }

    // 3. Known non-market Runeshape reward patterns (either parsed with qty like `"1x Random Currency"`
    //    or unparsed like `"Skill: ..."`, `"Support: ..."`, `"Verisium Pile"`, `"Unique Helmet"`),
    //    checked on Pass-2 first then Pass-1 (crucial for rows beyond `MAX_PASS2_STRIPS`),
    //    strictly above unpriced parsed OCR noise (e.g. `"1x II"`).
    let best_remaining_parsed = match (best_p2, best_p1) {
        (Some(p2), Some(p1)) if p2.0 >= p1.0 => Some(p2),
        (Some(_) | None, Some(p1)) => Some(p1),
        (Some(p2), None) => Some(p2),
        (None, None) => None,
    };
    if let Some((rank, qty, item_name, rect)) = &best_remaining_parsed
        && *rank >= ParsedCandidateRank::KnownRewardPattern
    {
        return Some(ResolvedRow::Parsed {
            qty: *qty,
            item_name: item_name.clone(),
            rect: *rect,
        });
    }
    if let Some((item_name, rect)) =
        find_non_market_reward(pass2_lines).or_else(|| find_non_market_reward(unparsed_p1))
    {
        return Some(ResolvedRow::UnpricedReward { item_name, rect });
    }

    // 4. Fall back to any remaining unpriced parsed `Nx <item>` candidate (e.g. partial price book).
    best_remaining_parsed.map(|(_, qty, item_name, rect)| ResolvedRow::Parsed {
        qty,
        item_name,
        rect,
    })
}

fn resolve_runeshape_rows<F>(
    panel: &RuneshapePanel,
    pass1_lines: Vec<OcrLine>,
    prices: &dyn PriceBook,
    frame_w: u32,
    frame_h: u32,
    mut run_pass2: F,
) -> Vec<ResolvedRow>
where
    F: FnMut(usize, Rect) -> Vec<OcrLine>,
{
    let num_rows = panel.row_rects.len();
    let mut row_parsed_p1: Vec<Vec<(u32, String, Rect)>> = vec![Vec::new(); num_rows];
    let mut row_unparsed_p1: Vec<Vec<OcrLine>> = vec![Vec::new(); num_rows];
    let mut orphan_parsed: Vec<(u32, String, Rect)> = Vec::new();

    for line in pass1_lines {
        let row_idx = match_row_index(&panel.row_rects, line.rect);
        if let Some((qty, item_name)) = parse_runeshape_line(&line.text) {
            if let Some(idx) = row_idx {
                row_parsed_p1[idx].push((qty, item_name, line.rect));
            } else {
                orphan_parsed.push((qty, item_name, line.rect));
            }
        } else if let Some(idx) = row_idx {
            row_unparsed_p1[idx].push(line);
        }
    }

    let mut resolved = Vec::with_capacity(num_rows + orphan_parsed.len());
    let mut pass2_budget = MAX_PASS2_STRIPS;

    for (idx, &row) in panel.row_rects.iter().enumerate() {
        let best_p1 = best_parsed_candidate(&row_parsed_p1[idx], prices);
        if let Some((rank, qty, item_name, rect)) = &best_p1
            && *rank >= ParsedCandidateRank::PricedFuzzy
        {
            resolved.push(ResolvedRow::Parsed {
                qty: *qty,
                item_name: item_name.clone(),
                rect: *rect,
            });
            continue;
        }

        let pass2_lines = if pass2_budget > 0 {
            pass2_budget -= 1;
            let strip_1440 = strip_text_rect_1440(panel, row, frame_w, frame_h);
            run_pass2(idx, strip_1440)
        } else {
            Vec::new()
        };

        if let Some(winner) =
            select_row_after_pass2(best_p1, &row_unparsed_p1[idx], &pass2_lines, prices)
        {
            resolved.push(winner);
        }
    }

    for (qty, item_name, rect) in orphan_parsed {
        let orphan_cy = rect.y.saturating_add(rect.height / 2);
        let duplicate = resolved.iter().any(|r| {
            let r_rect = match r {
                ResolvedRow::Parsed { rect, .. }
                | ResolvedRow::ExactUnknownQty { rect, .. }
                | ResolvedRow::UnpricedReward { rect, .. } => *rect,
            };
            let r_cy = r_rect.y.saturating_add(r_rect.height / 2);
            orphan_cy.abs_diff(r_cy) <= 16
        });
        if !duplicate {
            resolved.push(ResolvedRow::Parsed {
                qty,
                item_name,
                rect,
            });
        }
    }

    resolved
}

#[allow(clippy::too_many_lines)]
fn build_annotations_from_rows(
    panel: &RuneshapePanel,
    rows: Vec<ResolvedRow>,
    view: &NormalizedView,
    norm_w: u32,
    norm_h: u32,
    prices: &dyn PriceBook,
    cfg: OverlayScanConfig,
) -> Vec<OverlayAnnotation> {
    let div_rate = prices.divine_rate_ex();
    let chaos_rate = prices.chaos_rate_ex();
    let mut annotations = Vec::with_capacity(rows.len() + 1);
    let mut best_known: Option<(usize, f64, String)> = None;
    let mut lowest_badge_bottom = panel.panel_rect.y.saturating_add(panel.panel_rect.height);

    for row in rows {
        match row {
            ResolvedRow::Parsed {
                qty,
                item_name,
                rect,
            } => {
                let badge_1440 = badge_rect_for_row(panel, rect, norm_w, norm_h);
                lowest_badge_bottom =
                    lowest_badge_bottom.max(badge_1440.y.saturating_add(badge_1440.height));
                let client_rect = view.to_client_rect(badge_1440);

                if let Some((canonical_id, quote)) = prices.lookup_fuzzy(&item_name)
                    && quote.confidence != PriceConfidence::Unknown
                    && quote.chaos_or_exalt_value.is_finite()
                    && quote.chaos_or_exalt_value > 0.0
                {
                    let unit_ex = quote.chaos_or_exalt_value;
                    let total_ex = unit_ex * f64::from(qty);
                    if total_ex < cfg.min_display_ex {
                        continue;
                    }

                    let raw_price = format_price_badge(
                        total_ex,
                        unit_ex,
                        qty,
                        cfg.display_currency,
                        div_rate,
                        chaos_rate,
                        false,
                    );
                    let badge_text = decorate_quote_badge(
                        &raw_price,
                        quote.confidence,
                        quote.diverging_range_ex,
                        quote.note.as_deref(),
                        qty,
                        cfg,
                        div_rate,
                        chaos_rate,
                    );
                    let mut tooltip_lines = vec![
                        format!("{qty}x {item_name} ({canonical_id})"),
                        format!("Total: {total_ex:.1} Ex"),
                    ];
                    if let Some(note) = quote.note {
                        tooltip_lines.push(note);
                    }

                    let idx = annotations.len();
                    annotations.push(OverlayAnnotation {
                        rect: client_rect,
                        badge_text,
                        highlight_rank: None,
                        confidence: quote.confidence,
                        tooltip_lines,
                        is_slot: false,
                    });

                    // Only Solid quotes may win `*BEST*` (`LowVol`/`Suspect`/`Unknown` never win `★`).
                    if quote.confidence == PriceConfidence::Solid
                        && best_known
                            .as_ref()
                            .is_none_or(|(_, best_val, _)| total_ex > *best_val)
                    {
                        best_known = Some((idx, total_ex, raw_price));
                    }
                } else if cfg.show_unknown_badges {
                    annotations.push(OverlayAnnotation {
                        rect: client_rect,
                        badge_text: "?".to_owned(),
                        highlight_rank: None,
                        confidence: PriceConfidence::Unknown,
                        tooltip_lines: vec![format!("{qty}x {item_name} (unpriced)")],
                        is_slot: false,
                    });
                }
            }
            ResolvedRow::ExactUnknownQty {
                item_name,
                rect,
                quote,
            } => {
                let unit_ex = quote.chaos_or_exalt_value;
                if unit_ex < cfg.min_display_ex {
                    continue;
                }
                let badge_1440 = badge_rect_for_row(panel, rect, norm_w, norm_h);
                lowest_badge_bottom =
                    lowest_badge_bottom.max(badge_1440.y.saturating_add(badge_1440.height));
                let client_rect = view.to_client_rect(badge_1440);

                let unit_price = format_price_badge(
                    unit_ex,
                    unit_ex,
                    1,
                    cfg.display_currency,
                    div_rate,
                    chaos_rate,
                    false,
                );
                let decorated = decorate_quote_badge(
                    &unit_price,
                    quote.confidence,
                    quote.diverging_range_ex,
                    quote.note.as_deref(),
                    1,
                    cfg,
                    div_rate,
                    chaos_rate,
                );
                let badge_text = format!("{decorated} \u{00d7}?");
                let mut tooltip_lines = vec![
                    format!("{item_name} (?x)"),
                    format!("{unit_ex:.1} Ex — цена за 1 шт., кол-во не распознано"),
                ];
                if let Some(note) = quote.note {
                    tooltip_lines.push(note);
                }
                // Unknown quantity rows NEVER substitute `1x` and NEVER compete for `★ BEST`.
                annotations.push(OverlayAnnotation {
                    rect: client_rect,
                    badge_text,
                    highlight_rank: None,
                    confidence: quote.confidence,
                    tooltip_lines,
                    is_slot: false,
                });
            }
            ResolvedRow::UnpricedReward { item_name, rect } => {
                if cfg.show_unknown_badges {
                    let badge_1440 = badge_rect_for_row(panel, rect, norm_w, norm_h);
                    lowest_badge_bottom =
                        lowest_badge_bottom.max(badge_1440.y.saturating_add(badge_1440.height));
                    let client_rect = view.to_client_rect(badge_1440);
                    annotations.push(OverlayAnnotation {
                        rect: client_rect,
                        badge_text: "?".to_owned(),
                        highlight_rank: None,
                        confidence: PriceConfidence::Unknown,
                        tooltip_lines: vec![format!("{item_name} (нет рыночной цены)")],
                        is_slot: false,
                    });
                }
            }
        }
    }

    if let Some((best_idx, _, best_price)) = best_known {
        annotations[best_idx].highlight_rank = Some(1);
        annotations[best_idx].badge_text = decorate_price_badge(
            &best_price,
            annotations[best_idx].confidence,
            Some(1),
            cfg.language,
        );
    }

    if cfg.show_legend && !annotations.is_empty() {
        annotations.push(build_legend_annotation(
            panel.panel_rect.x,
            lowest_badge_bottom,
            panel.panel_rect.width,
            norm_w,
            norm_h,
            cfg.language,
            view,
        ));
    }

    annotations
}

/// Computes a clean right-side badge rectangle in 1440p coordinates aligned with `line_rect`.
fn badge_rect_for_row(panel: &RuneshapePanel, line_rect: Rect, frame_w: u32, frame_h: u32) -> Rect {
    let line_center_y = line_rect.y.saturating_add(line_rect.height / 2);
    let matched_row = match_row_index(&panel.row_rects, line_rect).map(|idx| &panel.row_rects[idx]);

    let badge_w = 132u32.min(frame_w.max(1));
    let (badge_h, raw_y) = if let Some(row) = matched_row {
        let h = row.height.saturating_sub(8).clamp(24, 34);
        // Tall rows (e.g. 2-line 6-rune strips) center on the OCR text line rather than the box midpoint.
        let center_y = if row.height > 80 {
            line_center_y
        } else {
            row.y.saturating_add(row.height / 2)
        };
        let min_y = row.y;
        let max_y = row
            .y
            .saturating_add(row.height)
            .saturating_sub(h)
            .max(min_y);
        (h, center_y.saturating_sub(h / 2).clamp(min_y, max_y))
    } else {
        let h = line_rect.height.clamp(24, 34);
        (h, line_center_y.saturating_sub(h / 2))
    };

    let preferred_x = panel
        .panel_rect
        .x
        .saturating_add(panel.panel_rect.width)
        .saturating_add(8);
    let x = if preferred_x.saturating_add(badge_w) <= frame_w {
        preferred_x
    } else {
        panel
            .panel_rect
            .x
            .saturating_add(panel.panel_rect.width)
            .saturating_sub(badge_w + 10)
            .min(frame_w.saturating_sub(badge_w))
    };
    let y = raw_y.min(frame_h.saturating_sub(badge_h));

    Rect {
        x,
        y,
        width: badge_w,
        height: badge_h.min(frame_h),
    }
}

impl OverlayModule for ExpeditionModule {
    fn id(&self) -> &'static str {
        "expedition"
    }

    fn analyze(&self, frame: &FrameSnapshot, prices: &dyn PriceBook) -> Vec<OverlayAnnotation> {
        self.analyze_with_config(frame, prices, self.default_config)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use poe2_core::{
        DisplayCurrency, FrameSnapshot, GameLanguage, OcrLine, PriceConfidence, PriceQuote, Rect,
    };
    use poe2_market::LivePriceBook;
    use poe2_vision::expedition::RuneshapePanel;
    use poe2_vision::game_view::NormalizedView;
    use poe2_vision::win_ocr::available_ocr_languages;

    use super::{
        ExpeditionModule, MAX_PASS2_STRIPS, ResolvedRow, badge_rect_for_row,
        build_annotations_from_rows, resolve_runeshape_rows,
    };
    use crate::overlay_modules::{
        LEGEND_TEXT_EN, LEGEND_TEXT_RU, OverlayModule, OverlayScanConfig,
    };

    fn fixture_path(rel: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join(rel)
    }

    fn load_image_snapshot(path: &Path) -> FrameSnapshot {
        let img = image::open(path).expect("open fixture image");
        let rgba = img.to_rgba8();
        FrameSnapshot {
            width: rgba.width(),
            height: rgba.height(),
            rgba: rgba.into_raw(),
        }
    }

    fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1_700_000_000, |d| d.as_secs())
    }

    fn mock_quote(price_ex: f64, div_rate: f64, confidence: PriceConfidence) -> PriceQuote {
        PriceQuote {
            chaos_or_exalt_value: price_ex,
            divine_value: Some(price_ex / div_rate),
            confidence,
            sources: vec!["mock".to_owned()],
            note: None,
            diverging_range_ex: None,
        }
    }

    fn has_en_ocr() -> bool {
        available_ocr_languages()
            .iter()
            .any(|t| t.to_ascii_lowercase().starts_with("en"))
    }

    #[test]
    fn tall_row_centers_badge_on_text_line_and_clamps_inside_row() {
        let tall_row = Rect {
            x: 100,
            y: 300,
            width: 500,
            height: 120,
        };
        let short_row = Rect {
            x: 100,
            y: 160,
            width: 500,
            height: 56,
        };
        let panel = RuneshapePanel {
            panel_rect: Rect {
                x: 80,
                y: 120,
                width: 540,
                height: 600,
            },
            text_list_rect: Rect {
                x: 240,
                y: 150,
                width: 360,
                height: 500,
            },
            row_rects: vec![short_row, tall_row],
        };

        // Tall row (>80px): OCR line near top should center on line (y=328), not row midpoint (360).
        let tall_line = Rect {
            x: 260,
            y: 315,
            width: 200,
            height: 26,
        };
        let tall_badge = badge_rect_for_row(&panel, tall_line, 2560, 1440);
        assert_eq!(tall_badge.y + tall_badge.height / 2, 328);
        assert!(tall_badge.y >= tall_row.y);
        assert!(tall_badge.y + tall_badge.height <= tall_row.y + tall_row.height);

        // Tall row with OCR line hugging top edge clamps inside row.
        let edge_line = Rect {
            x: 260,
            y: 298,
            width: 200,
            height: 16,
        };
        let clamped_badge = badge_rect_for_row(&panel, edge_line, 2560, 1440);
        assert_eq!(clamped_badge.y, tall_row.y);

        // Normal row (<=80px): centers on row midpoint (160 + 28 = 188).
        let short_line = Rect {
            x: 260,
            y: 165,
            width: 200,
            height: 20,
        };
        let short_badge = badge_rect_for_row(&panel, short_line, 2560, 1440);
        assert_eq!(short_badge.y + short_badge.height / 2, 188);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn expedition_module_end_to_end_on_real_fixture() {
        if !has_en_ocr() {
            return;
        }

        let frame = load_image_snapshot(&fixture_path("en/expedition_runeshape_sample.jpg"));

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (id, name, price) in [
            (
                "warding-rune-of-protection",
                "Warding Rune of Protection",
                50.0,
            ),
            ("greater-inspiration-rune", "Greater Inspiration Rune", 12.0),
            ("exalted", "Exalted Orb", 1.0),
            ("chaos", "Chaos Orb", 4.0),
        ] {
            quotes.insert(
                id.to_owned(),
                mock_quote(price, 150.0, PriceConfidence::Solid),
            );
            names.insert(id.to_owned(), name.to_owned());
        }
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        let module = ExpeditionModule::new(GameLanguage::En, true, 0.0);
        let annotations = module.analyze(&frame, &book);

        assert!(
            annotations.len() >= 6,
            "expected >= 6 parsed Runeshape item annotations, got {annotations:?}"
        );

        for ann in &annotations {
            assert!(
                ann.rect.width > 0 && ann.rect.height > 0,
                "empty rect: {ann:?}"
            );
            assert!(
                ann.rect.x + ann.rect.width <= frame.width
                    && ann.rect.y + ann.rect.height <= frame.height,
                "out-of-bounds annotation {:?} for {}x{}",
                ann.rect,
                frame.width,
                frame.height
            );
        }

        let highlighted: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(
            highlighted.len(),
            1,
            "expected exactly one #1 pick: {annotations:?}"
        );
        assert_eq!(highlighted[0].badge_text, "★ 50 Ex");
        assert!(
            highlighted[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("Warding Rune")),
            "expected Warding Rune to be highlighted, got {:?}",
            highlighted[0]
        );
        assert!(
            annotations.iter().any(|a| a.badge_text == "12 Ex"),
            "expected Greater Inspiration Rune (12 Ex) in {annotations:?}"
        );
        assert!(
            annotations.iter().any(|a| a.badge_text == "1 Ex"),
            "expected Exalted Orb (1 Ex) in {annotations:?}"
        );
        assert!(
            !annotations.iter().any(|a| {
                a.badge_text.contains("TestLeague")
                    || a.badge_text.contains("1 Div")
                    || a.badge_text.starts_with("No market items")
            }),
            "extra top/empty status banners must not be emitted: {annotations:?}"
        );
        assert!(
            !annotations
                .iter()
                .any(|a| a.badge_text == LEGEND_TEXT_EN || a.badge_text == LEGEND_TEXT_RU),
            "legend pill must be suppressed by default (show_legend=false): {annotations:?}"
        );

        // Verify DisplayCurrency::Chaos and explicit show_legend=true toggle.
        let chaos_anns = module.analyze_with_config(
            &frame,
            &book,
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Chaos,
                show_unknown_badges: true,
                show_legend: true,
                min_display_ex: 0.0,
            },
        );
        assert!(
            chaos_anns.iter().any(|a| a.badge_text == "★ 12 Ch"),
            "expected Chaos currency conversion for Warding Rune (50/4=12.5 -> 12 Ch) in {chaos_anns:?}"
        );
        assert!(
            chaos_anns.iter().any(|a| a.badge_text == "3 Ch"),
            "expected Chaos currency conversion for Greater Inspiration Rune (12/4=3 Ch) in {chaos_anns:?}"
        );
        assert!(
            chaos_anns.iter().any(|a| a.badge_text == LEGEND_TEXT_RU),
            "expected RU legend pill when show_legend=true in {chaos_anns:?}"
        );
    }

    #[test]
    fn expedition_suspect_loses_best_to_solid() {
        if !has_en_ocr() {
            return;
        }

        let frame = load_image_snapshot(&fixture_path("en/expedition_runeshape_sample.jpg"));

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        let mut suspect_quote = mock_quote(501.0, 1000.0, PriceConfidence::Suspect);
        suspect_quote.note =
            Some("diverging: 4.0\u{2013}9.0 Ex (source divergence 2.25x)".to_owned());
        quotes.insert("warding-rune-of-protection".to_owned(), suspect_quote);
        names.insert(
            "warding-rune-of-protection".to_owned(),
            "Warding Rune of Protection".to_owned(),
        );
        quotes.insert(
            "greater-inspiration-rune".to_owned(),
            mock_quote(30.0, 1000.0, PriceConfidence::Solid),
        );
        names.insert(
            "greater-inspiration-rune".to_owned(),
            "Greater Inspiration Rune".to_owned(),
        );

        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            1000.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        let module = ExpeditionModule::new(GameLanguage::En, true, 0.0);
        let annotations = module.analyze(&frame, &book);

        let suspect = annotations
            .iter()
            .find(|a| a.badge_text == "⚠ 4\u{2013}9 Ex")
            .expect("suspect ⚠ 4–9 Ex range badge present");
        assert!(!suspect.badge_text.contains("501"));
        assert_eq!(suspect.confidence, PriceConfidence::Suspect);
        assert_eq!(
            suspect.highlight_rank, None,
            "Suspect item must never win *BEST*"
        );

        let best: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(
            best.len(),
            1,
            "expected exactly one *BEST*: {annotations:?}"
        );
        assert_eq!(best[0].badge_text, "★ 30 Ex");
        assert_eq!(best[0].confidence, PriceConfidence::Solid);
    }

    #[test]
    fn expedition_low_vol_cannot_win_best_over_solid() {
        if !has_en_ocr() {
            return;
        }

        let frame = load_image_snapshot(&fixture_path("en/expedition_runeshape_sample.jpg"));

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "warding-rune-of-protection".to_owned(),
            mock_quote(501.0, 1000.0, PriceConfidence::LowVol),
        );
        names.insert(
            "warding-rune-of-protection".to_owned(),
            "Warding Rune of Protection".to_owned(),
        );
        quotes.insert(
            "greater-inspiration-rune".to_owned(),
            mock_quote(30.0, 1000.0, PriceConfidence::Solid),
        );
        names.insert(
            "greater-inspiration-rune".to_owned(),
            "Greater Inspiration Rune".to_owned(),
        );

        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            1000.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        let module = ExpeditionModule::new(GameLanguage::En, true, 0.0);
        let annotations = module.analyze(&frame, &book);

        let low_vol = annotations
            .iter()
            .find(|a| a.badge_text == "~501 Ex")
            .expect("LowVol ~501 Ex badge present");
        assert_eq!(low_vol.confidence, PriceConfidence::LowVol);
        assert_eq!(
            low_vol.highlight_rank, None,
            "LowVol item must never win *BEST*"
        );

        let best: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(best.len(), 1);
        assert_eq!(best[0].badge_text, "★ 30 Ex");
        assert_eq!(best[0].confidence, PriceConfidence::Solid);
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn pass2_selection_cap_tall_dedup_and_pass1_preservation() {
        // 8 row strips: row 0 is a tall 2-line strip (height 120), rows 1..8 are standard 54px.
        let mut row_rects = vec![Rect {
            x: 60,
            y: 160,
            width: 680,
            height: 120,
        }];
        for idx in 0..8u32 {
            row_rects.push(Rect {
                x: 60,
                y: 290 + idx * 64,
                width: 680,
                height: 54,
            });
        }
        let panel = RuneshapePanel {
            panel_rect: Rect {
                x: 40,
                y: 100,
                width: 720,
                height: 820,
            },
            text_list_rect: Rect {
                x: 260,
                y: 150,
                width: 480,
                height: 750,
            },
            row_rects: row_rects.clone(),
        };

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (id, name, price) in [
            (
                "perfect-orb-of-augmentation",
                "Perfect Orb of Augmentation",
                8.5,
            ),
            ("chaos", "Chaos Orb", 4.0),
            ("exalted", "Exalted Orb", 1.0),
        ] {
            quotes.insert(
                id.to_owned(),
                mock_quote(price, 150.0, PriceConfidence::Solid),
            );
            names.insert(id.to_owned(), name.to_owned());
        }
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        // Pass-1 lines:
        // - Row 0 (tall 120px): 2 lines — rune noise + parsed "2x Exalted Orb" + duplicate parsed
        //   line -> must NOT trigger Pass-2 and must emit only 1 row.
        // - Row 1: dropped "1x " -> "Perfect Orb of Augmentation" (Pass-2 will return mangled text;
        //   preserved Pass-1 exact name MUST rescue it as ExactUnknownQty!).
        // - Row 2: dropped "3x " -> "Chaos Orb" (Pass-2 succeeds and reads "3x Chaos Orb"!).
        // - Rows 3..=8 (6 more unmatched rows): Pass-2 must cap at MAX_PASS2_STRIPS (6 total:
        //   rows 1, 2, 3, 4, 5, 6), leaving rows 7 and 8 without Pass-2 calls.
        let pass1_lines = vec![
            OcrLine {
                text: "II III".to_owned(),
                rect: Rect {
                    x: 270,
                    y: 170,
                    width: 100,
                    height: 22,
                },
            },
            OcrLine {
                text: "2x Exalted Orb".to_owned(),
                rect: Rect {
                    x: 270,
                    y: 230,
                    width: 200,
                    height: 24,
                },
            },
            OcrLine {
                text: "2x Exalted Orb".to_owned(),
                rect: Rect {
                    x: 270,
                    y: 256,
                    width: 200,
                    height: 20,
                },
            },
            OcrLine {
                text: "Perfect Orb of Augmentation".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[1].y + 12,
                    width: 260,
                    height: 24,
                },
            },
            OcrLine {
                text: "Chaos Orb".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[2].y + 12,
                    width: 140,
                    height: 24,
                },
            },
            // Row 8 (past MAX_PASS2_STRIPS cap): Pass-1 exact text still preserved for ×? fallback!
            OcrLine {
                text: "Exalted Orb".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[8].y + 12,
                    width: 140,
                    height: 24,
                },
            },
        ];

        let mut pass2_called_rows = Vec::new();
        let resolved = resolve_runeshape_rows(
            &panel,
            pass1_lines,
            &book,
            2560,
            1440,
            |row_idx, strip_rect| {
                pass2_called_rows.push(row_idx);
                assert_eq!(strip_rect.x, panel.text_list_rect.x);
                assert_eq!(strip_rect.y, row_rects[row_idx].y);
                match row_idx {
                    // Mangled OCR text on Row 1 -> must fall back to preserved Pass-1 exact name!
                    1 => vec![OcrLine {
                        text: "Pcrtect Orb of Auqmentatlon".to_owned(),
                        rect: Rect {
                            x: 270,
                            y: row_rects[1].y + 12,
                            width: 260,
                            height: 24,
                        },
                    }],
                    // Clean Pass-2 recovery on Row 2!
                    2 => vec![OcrLine {
                        text: "3x Chaos Orb".to_owned(),
                        rect: Rect {
                            x: 270,
                            y: row_rects[2].y + 12,
                            width: 160,
                            height: 24,
                        },
                    }],
                    _ => Vec::new(),
                }
            },
        );

        assert_eq!(pass2_called_rows.len(), MAX_PASS2_STRIPS);
        assert_eq!(pass2_called_rows, vec![1, 2, 3, 4, 5, 6]);
        assert!(
            !pass2_called_rows.contains(&0),
            "already-parsed tall strip 0 must not re-run Pass-2"
        );

        assert_eq!(resolved.len(), 4, "resolved={resolved:?}");
        assert!(matches!(
            &resolved[0],
            ResolvedRow::Parsed { qty: 2, item_name, .. } if item_name == "Exalted Orb"
        ));
        assert!(matches!(
            &resolved[1],
            ResolvedRow::ExactUnknownQty { item_name, .. } if item_name == "Perfect Orb of Augmentation"
        ));
        assert!(matches!(
            &resolved[2],
            ResolvedRow::Parsed { qty: 3, item_name, .. } if item_name == "Chaos Orb"
        ));
        assert!(matches!(
            &resolved[3],
            ResolvedRow::ExactUnknownQty { item_name, .. } if item_name == "Exalted Orb"
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn exact_unknown_qty_emits_unit_times_question_no_fuzzy_no_best_no_1x() {
        let row_rects: Vec<Rect> = (0..4u32)
            .map(|i| Rect {
                x: 60,
                y: 200 + i * 64,
                width: 680,
                height: 54,
            })
            .collect();
        let panel = RuneshapePanel {
            panel_rect: Rect {
                x: 40,
                y: 120,
                width: 720,
                height: 400,
            },
            text_list_rect: Rect {
                x: 260,
                y: 190,
                width: 480,
                height: 280,
            },
            row_rects: row_rects.clone(),
        };

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        // Expensive Solid item (500 Ex unit) whose quantity prefix is dropped: MUST NOT win ★ BEST!
        quotes.insert(
            "perfect-orb-of-augmentation".to_owned(),
            mock_quote(500.0, 1000.0, PriceConfidence::Solid),
        );
        names.insert(
            "perfect-orb-of-augmentation".to_owned(),
            "Perfect Orb of Augmentation".to_owned(),
        );
        // LowVol item (8.5 Ex unit) whose quantity prefix is dropped -> "~8.5 Ex ×?".
        quotes.insert(
            "orb-of-annulment".to_owned(),
            mock_quote(8.5, 1000.0, PriceConfidence::LowVol),
        );
        names.insert("orb-of-annulment".to_owned(), "Orb of Annulment".to_owned());
        // Normal parsed Solid item (30 Ex) -> MUST win ★ BEST over the 500 Ex ×? row!
        quotes.insert(
            "greater-inspiration-rune".to_owned(),
            mock_quote(30.0, 1000.0, PriceConfidence::Solid),
        );
        names.insert(
            "greater-inspiration-rune".to_owned(),
            "Greater Inspiration Rune".to_owned(),
        );
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            1000.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        let pass1_lines = vec![
            OcrLine {
                text: "Perfect Orb of Augmentation".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[0].y + 12,
                    width: 260,
                    height: 24,
                },
            },
            OcrLine {
                text: "Orb of Annulment".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[1].y + 12,
                    width: 200,
                    height: 24,
                },
            },
            // Fuzzy-only typo ("Perfect Orb of Augmentaton"): MUST NOT match exact fallback!
            OcrLine {
                text: "Perfect Orb of Augmentaton".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[2].y + 12,
                    width: 260,
                    height: 24,
                },
            },
            OcrLine {
                text: "1x Greater Inspiration Rune".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[3].y + 12,
                    width: 260,
                    height: 24,
                },
            },
        ];

        let resolved =
            resolve_runeshape_rows(&panel, pass1_lines, &book, 2560, 1440, |_, _| Vec::new());
        assert_eq!(
            resolved.len(),
            3,
            "fuzzy-only typo row must be dropped: {resolved:?}"
        );

        let view = NormalizedView::from_dimensions(2560, 1440);
        let cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges: true,
            show_legend: false,
            min_display_ex: 0.0,
        };
        let anns = build_annotations_from_rows(&panel, resolved, &view, 2560, 1440, &book, cfg);
        assert_eq!(anns.len(), 3, "anns={anns:?}");

        let aug = &anns[0];
        assert_eq!(aug.badge_text, "500 Ex \u{00d7}?");
        assert_eq!(
            aug.highlight_rank, None,
            "×? row must NEVER participate in ★ BEST ranking"
        );
        assert!(
            aug.tooltip_lines
                .iter()
                .any(|l| l.contains("цена за 1 шт., кол-во не распознано")),
            "expected unit-price unknown-qty tooltip: {:?}",
            aug.tooltip_lines
        );
        assert!(
            !aug.tooltip_lines.iter().any(|l| l.contains("1x")),
            "must never substitute 1x: {:?}",
            aug.tooltip_lines
        );

        let annul = &anns[1];
        assert_eq!(annul.badge_text, "~8.5 Ex \u{00d7}?");
        assert_eq!(annul.highlight_rank, None);

        let best = &anns[2];
        assert_eq!(best.badge_text, "★ 30 Ex");
        assert_eq!(best.highlight_rank, Some(1));
    }

    #[test]
    fn ocr_strip_2x_recovers_row_and_maps_rect_back_into_row_on_real_fixture() {
        if !has_en_ocr() {
            return;
        }
        let frame = load_image_snapshot(&fixture_path("en/expedition_runeshape_sample.jpg"));
        let (view, norm) = poe2_vision::game_view::normalize_to_1440(&frame);
        let panel = poe2_vision::expedition::locate_runeshape_panel(&norm)
            .expect("panel detected on expedition_runeshape_sample.jpg");
        let engine = poe2_vision::win_ocr::OcrEngineHandle::new(GameLanguage::En).unwrap();

        let mut recovered = 0usize;
        for (idx, &row) in panel.row_rects.iter().enumerate() {
            let strip = super::strip_text_rect_1440(&panel, row, norm.width, norm.height);
            let lines = super::ocr_strip_2x(&engine, &frame, &view, strip);
            for line in &lines {
                if poe2_vision::expedition::parse_runeshape_line(&line.text).is_some() {
                    assert_eq!(
                        super::match_row_index(&panel.row_rects, line.rect),
                        Some(idx),
                        "mapped Pass-2 rect {:?} must land back in row {idx} ({row:?})",
                        line.rect
                    );
                    recovered += 1;
                    break;
                }
            }
        }
        assert!(
            recovered >= 6,
            "expected >= 6 rows recovered via 2x native strip OCR, got {recovered}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn parsed_ocr_noise_never_blocks_priced_reward_or_overwrites_pass1_exact_fallback() {
        let row_rects: Vec<Rect> = (0..3u32)
            .map(|i| Rect {
                x: 60,
                y: 200 + i * 70,
                width: 680,
                height: 56,
            })
            .collect();
        let panel = RuneshapePanel {
            panel_rect: Rect {
                x: 40,
                y: 120,
                width: 720,
                height: 360,
            },
            text_list_rect: Rect {
                x: 260,
                y: 190,
                width: 480,
                height: 240,
            },
            row_rects: row_rects.clone(),
        };

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (id, name, price) in [
            ("exalted", "Exalted Orb", 1.0),
            (
                "perfect-orb-of-augmentation",
                "Perfect Orb of Augmentation",
                15.0,
            ),
            ("chaos", "Chaos Orb", 4.0),
        ] {
            quotes.insert(
                id.to_owned(),
                mock_quote(price, 150.0, PriceConfidence::Solid),
            );
            names.insert(id.to_owned(), name.to_owned());
        }
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        // Row 0: Pass-1 contains parsed noise "1x II" BEFORE valid "2x Exalted Orb" -> picks 2x Exalted Orb.
        // Row 1: Pass-1 contains exact "Perfect Orb of Augmentation"; Pass-2 emits noisy "1x II" -> keeps Pass-1 ×? fallback.
        // Row 2: Pass-1 contains only noisy "1x II"; Pass-2 emits noisy "1x II" before "3x Chaos Orb" -> picks 3x Chaos Orb.
        let pass1_lines = vec![
            OcrLine {
                text: "1x II".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[0].y + 8,
                    width: 60,
                    height: 20,
                },
            },
            OcrLine {
                text: "2x Exalted Orb".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[0].y + 28,
                    width: 180,
                    height: 22,
                },
            },
            OcrLine {
                text: "Perfect Orb of Augmentation".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[1].y + 14,
                    width: 260,
                    height: 24,
                },
            },
            OcrLine {
                text: "1x II".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[2].y + 14,
                    width: 60,
                    height: 20,
                },
            },
        ];

        let resolved =
            resolve_runeshape_rows(&panel, pass1_lines, &book, 2560, 1440, |row_idx, _| {
                match row_idx {
                    1 => vec![OcrLine {
                        text: "1x II".to_owned(),
                        rect: Rect {
                            x: 270,
                            y: row_rects[1].y + 14,
                            width: 60,
                            height: 20,
                        },
                    }],
                    2 => vec![
                        OcrLine {
                            text: "1x II".to_owned(),
                            rect: Rect {
                                x: 270,
                                y: row_rects[2].y + 8,
                                width: 60,
                                height: 20,
                            },
                        },
                        OcrLine {
                            text: "3x Chaos Orb".to_owned(),
                            rect: Rect {
                                x: 270,
                                y: row_rects[2].y + 28,
                                width: 160,
                                height: 22,
                            },
                        },
                    ],
                    _ => Vec::new(),
                }
            });

        assert_eq!(resolved.len(), 3, "resolved={resolved:?}");
        assert!(matches!(
            &resolved[0],
            ResolvedRow::Parsed { qty: 2, item_name, .. } if item_name == "Exalted Orb"
        ));
        assert!(matches!(
            &resolved[1],
            ResolvedRow::ExactUnknownQty { item_name, .. } if item_name == "Perfect Orb of Augmentation"
        ));
        assert!(matches!(
            &resolved[2],
            ResolvedRow::Parsed { qty: 3, item_name, .. } if item_name == "Chaos Orb"
        ));
    }

    #[test]
    fn fallback_ocr_language_swaps_en_and_ru_cleanly() {
        use super::fallback_ocr_language;

        assert_eq!(
            fallback_ocr_language(GameLanguage::En, "en-US"),
            Some(GameLanguage::Ru)
        );
        assert_eq!(
            fallback_ocr_language(GameLanguage::Ru, "ru-RU"),
            Some(GameLanguage::En)
        );
        assert_eq!(
            fallback_ocr_language(GameLanguage::Auto, "en-US"),
            Some(GameLanguage::Ru)
        );
        assert_eq!(
            fallback_ocr_language(GameLanguage::Auto, "ru-RU"),
            Some(GameLanguage::En)
        );
        assert_eq!(fallback_ocr_language(GameLanguage::Auto, "de-DE"), None);
        assert_eq!(fallback_ocr_language(GameLanguage::De, "de-DE"), None);
    }

    #[test]
    fn resolves_and_prices_russian_parenthesized_runeshape_rows() {
        let mk_rect = |x, y, width, height| Rect {
            x,
            y,
            width,
            height,
        };
        let row_rects = vec![
            mk_rect(98, 203, 656, 98),
            mk_rect(98, 311, 656, 52),
            mk_rect(98, 374, 656, 52),
            mk_rect(98, 437, 656, 52),
        ];
        let panel = RuneshapePanel {
            panel_rect: mk_rect(77, 101, 706, 868),
            text_list_rect: mk_rect(98, 171, 664, 322),
            row_rects,
        };

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (cid, en, price) in [
            (
                "countess-seskes-rune-of-archery",
                "Countess Seske's Rune of Archery",
                35.4,
            ),
            (
                "perfect-orb-of-transmutation",
                "Perfect Orb of Transmutation",
                27.8,
            ),
            (
                "perfect-orb-of-augmentation",
                "Perfect Orb of Augmentation",
                58.8,
            ),
            ("masterwork-rune", "Masterwork Rune", 113.6),
        ] {
            quotes.insert(
                cid.to_owned(),
                mock_quote(price, 300.0, PriceConfidence::Solid),
            );
            names.insert(cid.to_owned(), en.to_owned());
        }
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            300.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        let pass1_lines: Vec<OcrLine> = [
            (
                "Руна меткости графини Сеске (1)",
                mk_rect(369, 270, 346, 23),
            ),
            (
                "Совершенная сфера превращения (1)",
                mk_rect(350, 329, 365, 23),
            ),
            ("Совершенная сфера усиления (1)", mk_rect(367, 391, 348, 24)),
            ("Мастерская руна (1)", mk_rect(506, 454, 209, 24)),
        ]
        .into_iter()
        .map(|(text, rect)| OcrLine {
            text: text.to_owned(),
            rect,
        })
        .collect();

        let resolved = resolve_runeshape_rows(&panel, pass1_lines, &book, 2560, 1440, |_, _| {
            panic!("all 4 Russian rows must price on Pass 1 without Pass 2")
        });
        assert_eq!(resolved.len(), 4);
        assert_eq!(super::count_priced_rows(&resolved, &book), 4);

        let view = NormalizedView::from_dimensions(2560, 1440);
        let cfg = OverlayScanConfig {
            language: GameLanguage::Ru,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges: true,
            show_legend: false,
            min_display_ex: 0.0,
        };
        let anns = build_annotations_from_rows(&panel, resolved, &view, 2560, 1440, &book, cfg);
        assert_eq!(anns.len(), 4);
        assert!(anns.iter().all(|a| a.confidence == PriceConfidence::Solid));
        assert_eq!(anns[3].highlight_rank, Some(1));
        assert!(anns[3].tooltip_lines[0].contains("masterwork-rune"));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn non_market_runeshape_rows_emit_unknown_badges_and_respect_toggle() {
        let row_labels = [
            "Verisium Pile",
            "Support: Scouring Flame",
            "Support: Runeforged Blades",
            "Skill: Verisium Manifestations",
            "Skill: Powered by Verisium",
            "Skill: Remnants of Kalguur",
            "Skill: Grim Pillars",
            "Skill: Bitter Dead",
        ];
        let row_rects: Vec<Rect> = (0..row_labels.len() as u32)
            .map(|i| Rect {
                x: 60,
                y: 180 + i * 64,
                width: 680,
                height: 54,
            })
            .collect();
        let panel = RuneshapePanel {
            panel_rect: Rect {
                x: 40,
                y: 100,
                width: 720,
                height: 660,
            },
            text_list_rect: Rect {
                x: 260,
                y: 170,
                width: 480,
                height: 540,
            },
            row_rects: row_rects.clone(),
        };
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            BTreeMap::new(),
            BTreeMap::new(),
            Vec::new(),
        );
        let pass1_lines: Vec<OcrLine> = row_labels
            .iter()
            .enumerate()
            .map(|(i, text)| OcrLine {
                text: (*text).to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rects[i].y + 12,
                    width: 320,
                    height: 24,
                },
            })
            .collect();

        let resolved =
            resolve_runeshape_rows(&panel, pass1_lines, &book, 2560, 1440, |_, _| Vec::new());
        assert_eq!(resolved.len(), 8, "all 8 non-market rows must resolve");
        assert_eq!(super::count_priced_rows(&resolved, &book), 0);
        assert!(
            resolved
                .iter()
                .all(|r| matches!(r, ResolvedRow::UnpricedReward { .. }))
        );

        let view = NormalizedView::from_dimensions(2560, 1440);
        let with_unknown = build_annotations_from_rows(
            &panel,
            resolved.clone(),
            &view,
            2560,
            1440,
            &book,
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges: true,
                show_legend: true,
                min_display_ex: 0.0,
            },
        );
        let question_anns: Vec<_> = with_unknown
            .iter()
            .filter(|a| a.badge_text == "?")
            .collect();
        assert_eq!(question_anns.len(), 8, "anns={with_unknown:?}");
        assert!(question_anns.iter().all(|a| {
            a.confidence == PriceConfidence::Unknown
                && a.highlight_rank.is_none()
                && a.tooltip_lines
                    .iter()
                    .any(|l| l.contains("(нет рыночной цены)"))
        }));
        assert!(
            with_unknown.iter().any(|a| a.badge_text == LEGEND_TEXT_RU),
            "legend pill must appear when show_legend=true: {with_unknown:?}"
        );

        let without_unknown = build_annotations_from_rows(
            &panel,
            resolved,
            &view,
            2560,
            1440,
            &book,
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges: false,
                show_legend: true,
                min_display_ex: 0.0,
            },
        );
        assert!(
            without_unknown.is_empty(),
            "show_unknown_badges=false must emit 0 annotations (including no legend): {without_unknown:?}"
        );
    }

    #[test]
    fn reward_pattern_and_non_market_matchers_handle_cyrillic_and_reject_noise() {
        assert!(super::is_known_reward_pattern("Случайная Валюта"));
        assert!(super::is_known_reward_pattern("Random Currency"));

        assert!(super::is_known_non_market_runeshape_reward(
            "Случайная Валюта"
        ));
        assert!(super::is_known_non_market_runeshape_reward(
            "Skill: Verisium Manifestations"
        ));
        assert!(super::is_known_non_market_runeshape_reward(
            "Умение: Проявления веризия"
        ));
        assert!(super::is_known_non_market_runeshape_reward(
            "Support: Scouring Flame"
        ));
        assert!(super::is_known_non_market_runeshape_reward(
            "Поддержка: Опаляющее пламя"
        ));
        assert!(super::is_known_non_market_runeshape_reward("Verisium Pile"));
        assert!(super::is_known_non_market_runeshape_reward(
            "Залежи веризия"
        ));
        assert!(super::is_known_non_market_runeshape_reward("Куча веризия"));
        assert!(super::is_known_non_market_runeshape_reward("Unique Helmet"));
        assert!(super::is_known_non_market_runeshape_reward(
            "Уникальный шлем"
        ));

        // Must reject arbitrary OCR noise/typos, false substring matches, and skill level headers.
        assert!(!super::is_known_non_market_runeshape_reward(
            "Perfect Orb of Augmentaton"
        ));
        assert!(!super::is_known_non_market_runeshape_reward(
            "Skill Level 20: Lightning Arrow"
        ));
        assert!(!super::is_known_non_market_runeshape_reward("Level 19"));
        assert!(!super::is_known_non_market_runeshape_reward("Skill: "));
        assert!(!super::is_known_non_market_runeshape_reward("Уникальный"));
        assert!(!super::is_known_non_market_runeshape_reward("Concurrency"));
        assert!(!super::is_known_non_market_runeshape_reward(
            "Уникальный 123"
        ));
        assert!(!super::is_known_non_market_runeshape_reward(
            "Уникальный мусор"
        ));
    }

    #[test]
    fn pass2_priced_row_overrides_pass1_non_market_currency_label() {
        let row_rect = Rect {
            x: 60,
            y: 200,
            width: 680,
            height: 54,
        };
        let panel = RuneshapePanel {
            panel_rect: Rect {
                x: 40,
                y: 120,
                width: 720,
                height: 220,
            },
            text_list_rect: Rect {
                x: 260,
                y: 180,
                width: 480,
                height: 120,
            },
            row_rects: vec![row_rect],
        };
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "exalted".to_owned(),
            mock_quote(1.0, 150.0, PriceConfidence::Solid),
        );
        names.insert("exalted".to_owned(), "Exalted Orb".to_owned());
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true);

        let pass1_lines = vec![OcrLine {
            text: "Currency".to_owned(),
            rect: Rect {
                x: 270,
                y: row_rect.y + 12,
                width: 140,
                height: 24,
            },
        }];

        let mut pass2_called = false;
        let resolved = resolve_runeshape_rows(&panel, pass1_lines, &book, 2560, 1440, |_, _| {
            pass2_called = true;
            vec![OcrLine {
                text: "2x Exalted Orb".to_owned(),
                rect: Rect {
                    x: 270,
                    y: row_rect.y + 12,
                    width: 180,
                    height: 24,
                },
            }]
        });

        assert!(
            pass2_called,
            "Pass-2 must still run when Pass-1 only matched a non-market label"
        );
        assert_eq!(resolved.len(), 1, "resolved={resolved:?}");
        assert!(matches!(
            &resolved[0],
            ResolvedRow::Parsed { qty: 2, item_name, .. } if item_name == "Exalted Orb"
        ));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn expedition_bounds_exclude_specialty_tab_while_preserving_inventory() {
        use poe2_core::ItemSlotSize;
        use poe2_vision::game_view::normalize_to_1440;
        use poe2_vision::ritual::{IconTemplate, PreparedIcon, PreparedIconBank};
        use poe2_vision::stash::{StashPanelKind, detect_stash_panels};

        use crate::overlay_modules::stash::StashModule;

        let synth_orb = |gold: bool, side: u32| -> FrameSnapshot {
            let mut rgba = vec![0u8; (side as usize) * (side as usize) * 4];
            let c = (side as f32) * 0.5;
            let r = (side as f32) * 0.42;
            for y in 0..side {
                for x in 0..side {
                    let dx = ((x as f32) - c) / r;
                    let dy = ((y as f32) - c) / r;
                    let d = (dx * dx + dy * dy).sqrt();
                    if d > 1.0 {
                        continue;
                    }
                    let t = 1.0 - d;
                    let px = if gold {
                        let ridge = if dx.abs() < 0.16 { 60.0 } else { 0.0 };
                        [
                            (185.0 * t + 50.0 + ridge).min(255.0) as u8,
                            (140.0 * t + 35.0 + ridge * 0.6).min(255.0) as u8,
                            (35.0 * t + 10.0).min(255.0) as u8,
                            255,
                        ]
                    } else {
                        let ring = if (d - 0.52).abs() < 0.16 { 80.0 } else { 0.0 };
                        [
                            (60.0 * t + 30.0 + ring).min(255.0) as u8,
                            (145.0 * t + 45.0 + ring).min(255.0) as u8,
                            (215.0 * t + 40.0).min(255.0) as u8,
                            255,
                        ]
                    };
                    let off = ((y as usize) * (side as usize) + (x as usize)) * 4;
                    rgba[off..off + 4].copy_from_slice(&px);
                }
            }
            FrameSnapshot {
                width: side,
                height: side,
                rgba,
            }
        };
        let blit = |frame: &mut FrameSnapshot, icon: &FrameSnapshot, ox: u32, oy: u32| {
            let stride = (frame.width as usize) * 4;
            for y in 0..icon.height {
                for x in 0..icon.width {
                    let soff = ((y as usize) * (icon.width as usize) + (x as usize)) * 4;
                    if icon.rgba[soff + 3] >= 128 {
                        let doff = ((oy + y) as usize) * stride + ((ox + x) as usize) * 4;
                        frame.rgba[doff..doff + 4].copy_from_slice(&icon.rgba[soff..soff + 4]);
                    }
                }
            }
        };
        let draw_box = |frame: &mut FrameSnapshot, x: u32, y: u32, side: u32| {
            let stride = (frame.width as usize) * 4;
            for py in y..(y + side) {
                for px in x..(x + side) {
                    let border = px == x || px == x + side - 1 || py == y || py == y + side - 1;
                    let color = if border {
                        [72, 64, 54, 255]
                    } else {
                        [10, 10, 12, 255]
                    };
                    let off = (py as usize) * stride + (px as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&color);
                }
            }
        };
        let draw_inv_grid = |frame: &mut FrameSnapshot, ox: u32, oy: u32, cell: f64| {
            let gw = (cell * 12.0).round() as u32;
            let gh = (cell * 5.0).round() as u32;
            let stride = (frame.width as usize) * 4;
            for y in oy..(oy + gh) {
                for x in ox..(ox + gw) {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[10, 10, 12, 255]);
                }
            }
            for c in 0..=12u32 {
                let lx = ox + (f64::from(c) * cell).round() as u32;
                for y in oy..=(oy + gh) {
                    let off = (y as usize) * stride + (lx as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[64, 58, 50, 255]);
                }
            }
            for r in 0..=5u32 {
                let ly = oy + (f64::from(r) * cell).round() as u32;
                for x in ox..=(ox + gw) {
                    let off = (ly as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[64, 58, 50, 255]);
                }
            }
        };

        let (_, mut frame) = normalize_to_1440(&load_image_snapshot(&fixture_path(
            "en/expedition_runeshape_sample.jpg",
        )));
        let base_panel = poe2_vision::expedition::locate_runeshape_panel(&frame)
            .expect("base Runeshape panel must detect")
            .panel_rect;

        // Paint 3 framed 68x68 specialty-like slots inside the lower empty parchment of the
        // Expedition panel and blit a priced icon into the first left-side slot.
        let left_icon = synth_orb(true, 68);
        let inv_icon = synth_orb(false, 68);
        let box_y = base_panel.y + base_panel.height - 130;
        for i in 0..3u32 {
            draw_box(&mut frame, base_panel.x + 80 + i * 110, box_y, 68);
        }
        blit(&mut frame, &left_icon, base_panel.x + 80, box_y);

        // Paint a canonical right-side 12x5 player Inventory grid and blit a distinct priced icon.
        let inv_x = 1660u32;
        let inv_y = 720u32;
        draw_inv_grid(&mut frame, inv_x, inv_y, 70.18);
        blit(&mut frame, &inv_icon, inv_x + 1, inv_y + 1);

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "test-left-orb".to_owned(),
            mock_quote(25.0, 150.0, PriceConfidence::Solid),
        );
        names.insert("test-left-orb".to_owned(), "Test Left Orb".to_owned());
        quotes.insert(
            "test-inv-orb".to_owned(),
            mock_quote(50.0, 150.0, PriceConfidence::Solid),
        );
        names.insert("test-inv-orb".to_owned(), "Test Inv Orb".to_owned());
        let book = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            quotes,
            names,
            Vec::new(),
        );
        let bank = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "test-left-orb".to_owned(),
                    name: "Test Left Orb".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: left_icon,
                })
                .unwrap()
                .with_is_stackable(true),
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "test-inv-orb".to_owned(),
                    name: "Test Inv Orb".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: inv_icon,
                })
                .unwrap()
                .with_is_stackable(true),
            ],
            true,
        );

        let cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges: false,
            show_legend: false,
            min_display_ex: 0.0,
        };
        let module = ExpeditionModule::new(GameLanguage::En, false, 0.0);
        let (exp_anns, panel_client) = module.analyze_with_config_and_bounds(&frame, &book, cfg);
        assert!(
            exp_anns.is_empty(),
            "unrelated book + show_unknown_badges=false yields 0 Expedition annotations"
        );
        let panel_rect = panel_client.expect("Runeshape panel bounds must still be returned");

        // Positive control WITHOUT exclusion: StashModule detects SpecialtyTab + Inventory and
        // emits BOTH the left-side SpecialtyTab badge ("25 Ex") and right-side Inventory badge ("50 Ex").
        let panels_unexcluded = detect_stash_panels(&frame, &[]);
        assert!(
            panels_unexcluded
                .iter()
                .any(|p| p.kind == StashPanelKind::SpecialtyTab),
            "positive control must detect left-side SpecialtyTab without exclusion: {panels_unexcluded:?}"
        );
        assert!(
            panels_unexcluded
                .iter()
                .any(|p| p.kind == StashPanelKind::Inventory),
            "positive control must detect right-side Inventory: {panels_unexcluded:?}"
        );
        let stash = StashModule::default();
        let (unexcluded_anns, _) = stash.analyze_with_config(&frame, &book, &bank, cfg, &[]);
        assert!(
            unexcluded_anns
                .iter()
                .any(|a| a.rect.x < frame.width / 2 && a.badge_text == "25 Ex"),
            "positive control must emit left-side SpecialtyTab badge when unexcluded: {unexcluded_anns:?}"
        );
        assert!(
            unexcluded_anns
                .iter()
                .any(|a| a.rect.x >= frame.width / 2 && a.badge_text == "50 Ex"),
            "positive control must emit right-side Inventory badge when unexcluded: {unexcluded_anns:?}"
        );

        // WITH exclusion (&[panel_rect]): suppresses ONLY the left-side SpecialtyTab badge while
        // preserving the right-side Inventory badge.
        let panels_excluded = detect_stash_panels(&frame, &[panel_rect]);
        assert!(
            panels_excluded
                .iter()
                .all(|p| p.kind != StashPanelKind::SpecialtyTab),
            "excluded Expedition panel must suppress SpecialtyTab: {panels_excluded:?}"
        );
        assert!(
            panels_excluded
                .iter()
                .any(|p| p.kind == StashPanelKind::Inventory),
            "excluded Expedition panel must preserve right-side Inventory: {panels_excluded:?}"
        );
        let (excluded_anns, _) =
            stash.analyze_with_config(&frame, &book, &bank, cfg, &[panel_rect]);
        assert!(
            excluded_anns.iter().all(|a| a.rect.x >= frame.width / 2),
            "left-side SpecialtyTab badge must be suppressed when excluded: {excluded_anns:?}"
        );
        assert_eq!(
            excluded_anns.len(),
            1,
            "expected only the right-side Inventory badge: {excluded_anns:?}"
        );
        assert_eq!(excluded_anns[0].badge_text, "50 Ex");

        // End-to-end through OverlayRuntime with the same non-empty LivePriceBook + PreparedIconBank:
        // Expedition returns ([], Some(panel_rect)), stash fallback excludes panel_rect and returns
        // ONLY the right-side Inventory badge.
        let rt = crate::overlay_runtime::OverlayRuntime::new(Path::new("data_test_unused"));
        let epoch = rt.begin_refresh_epoch();
        assert!(rt.commit_if_current(epoch, book, bank));
        let mut settings = crate::MultitoolSettings::default();
        settings.modules.expedition = true;
        settings.modules.ritual = false;
        settings.modules.essence_vaal = false;
        settings.modules.stash_pricer = true;
        settings.overlay.show_unknown_badges = false;
        let result = rt
            .analyze_frame(&frame, &settings)
            .expect("OverlayRuntime must fall through to right-side Inventory");
        assert_eq!(result.module_id, "stash");
        assert_eq!(result.annotations.len(), 1, "anns={:?}", result.annotations);
        assert!(result.annotations[0].rect.x >= frame.width / 2);
        assert_eq!(result.annotations[0].badge_text, "50 Ex");
    }

    #[cfg(windows)]
    #[test]
    fn ocr_cache_never_poisons_missing_language_and_clears() {
        let module = ExpeditionModule::default();

        // Caching Auto succeeds and clear_ocr_cache removes it.
        let auto = module.get_or_init_ocr(GameLanguage::Auto);
        assert!(auto.is_some());
        assert_eq!(module.ocr_engines.lock().unwrap().len(), 1);
        module.clear_ocr_cache();
        assert!(module.ocr_engines.lock().unwrap().is_empty());

        // Requesting an uninstalled language falls back to Auto transiently without caching under
        // the missing language key.
        let installed = poe2_vision::available_ocr_languages();
        let candidates = [
            GameLanguage::Th,
            GameLanguage::Ko,
            GameLanguage::Ja,
            GameLanguage::ZhTw,
            GameLanguage::Pt,
            GameLanguage::Es,
            GameLanguage::Fr,
            GameLanguage::De,
            GameLanguage::Ru,
            GameLanguage::En,
        ];
        if let Some(&missing) = candidates
            .iter()
            .find(|&&lang| !poe2_vision::ocr_language_available(&installed, lang))
        {
            let fallback = module.get_or_init_ocr(missing);
            assert!(fallback.is_some(), "expected Auto fallback for {missing:?}");
            assert!(
                !module
                    .ocr_engines
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(lang, _)| *lang == missing),
                "missing language {missing:?} must not be cached under its own key"
            );
        }
    }
}

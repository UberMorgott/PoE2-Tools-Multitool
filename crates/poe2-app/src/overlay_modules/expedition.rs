//! Expedition Runeshape single-shot analyzer.

use std::sync::Mutex;

use poe2_core::{FrameSnapshot, GameLanguage, OverlayAnnotation, PriceBook, PriceConfidence, Rect};
use poe2_vision::expedition::{RuneshapePanel, locate_runeshape_panel, parse_runeshape_line};
use poe2_vision::game_view::normalize_to_1440;
use poe2_vision::win_ocr::OcrEngineHandle;

use crate::overlay_modules::{
    OverlayModule, OverlayScanConfig, build_legend_annotation, decorate_price_badge,
    decorate_suspect_or_price_badge, format_price_badge,
};

/// Single-shot Expedition Runeshape panel detector, `WinRT` OCR reader, and fuzzy pricer.
#[derive(Debug)]
pub struct ExpeditionModule {
    default_config: OverlayScanConfig,
    ocr_engine: Mutex<Option<(GameLanguage, OcrEngineHandle)>>,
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
            show_legend: true,
            min_display_ex,
        })
    }

    /// Creates an [`ExpeditionModule`] with full [`OverlayScanConfig`] defaults.
    #[must_use]
    pub const fn with_config(default_config: OverlayScanConfig) -> Self {
        Self {
            default_config,
            ocr_engine: Mutex::new(None),
        }
    }

    /// Lazily resolves and caches the `WinRT` OCR engine handle for `language` (falling back to
    /// `Auto` if the requested pack is absent).
    fn get_or_init_ocr(&self, language: GameLanguage) -> Option<OcrEngineHandle> {
        let mut guard = self
            .ocr_engine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_lang, handle)) = guard.as_ref()
            && *cached_lang == language
        {
            return Some(handle.clone());
        }
        let handle = OcrEngineHandle::new(language)
            .or_else(|_| OcrEngineHandle::new(GameLanguage::Auto))
            .ok()?;
        *guard = Some((language, handle.clone()));
        Some(handle)
    }

    /// Returns the resolved OCR language tag once initialized (or attempts initialization).
    #[must_use]
    pub fn resolved_ocr_tag(&self) -> String {
        self.get_or_init_ocr(self.default_config.language)
            .map_or_else(|| "unavailable".to_owned(), |h| h.resolved_tag().to_owned())
    }

    /// Runs single-shot Expedition analysis using a per-scan [`OverlayScanConfig`].
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn analyze_with_config(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        cfg: OverlayScanConfig,
    ) -> Vec<OverlayAnnotation> {
        if !frame.is_valid() || frame.width < 320 || frame.height < 240 {
            return Vec::new();
        }

        let (view, norm) = normalize_to_1440(frame);
        let Some(panel) = locate_runeshape_panel(&norm) else {
            return Vec::new();
        };

        let Some(engine) = self.get_or_init_ocr(cfg.language) else {
            return Vec::new();
        };
        let Ok(lines) = engine.recognize_lines(&norm, panel.text_list_rect) else {
            return Vec::new();
        };

        let div_rate = prices.divine_rate_ex();
        let chaos_rate = prices.chaos_rate_ex();
        let mut annotations = Vec::with_capacity(lines.len() + 2);
        let mut best_known: Option<(usize, f64, String)> = None;
        let mut non_market_rows = 0usize;
        let mut lowest_badge_bottom = panel.panel_rect.y.saturating_add(panel.panel_rect.height);

        for line in lines {
            let Some((qty, item_name)) = parse_runeshape_line(&line.text) else {
                if !line.text.trim().is_empty() {
                    non_market_rows += 1;
                }
                continue;
            };

            let badge_1440 = badge_rect_for_row(&panel, line.rect, norm.width, norm.height);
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
                let badge_text = decorate_suspect_or_price_badge(
                    &raw_price,
                    quote.confidence,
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
                });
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
        } else if annotations.is_empty() && cfg.show_unknown_badges {
            // Confirm visually that the Runeshape panel was detected even when all rows are
            // random-category drops (e.g. `Unique Helmet`, `Unique Boots`) without market prices.
            let count = non_market_rows.max(panel.row_rects.len());
            let banner_w = 270u32.min(norm.width.max(1));
            let banner_h = 30u32.min(norm.height.max(1));
            let banner_x = panel
                .panel_rect
                .x
                .saturating_add(panel.panel_rect.width)
                .saturating_add(8);
            let x = if banner_x.saturating_add(banner_w) <= norm.width {
                banner_x
            } else {
                panel
                    .panel_rect
                    .x
                    .saturating_add(16)
                    .min(norm.width.saturating_sub(banner_w))
            };
            let y = panel
                .text_list_rect
                .y
                .saturating_add(4)
                .min(norm.height.saturating_sub(banner_h));
            lowest_badge_bottom = lowest_badge_bottom.max(y.saturating_add(banner_h));
            annotations.push(OverlayAnnotation {
                rect: view.to_client_rect(Rect {
                    x,
                    y,
                    width: banner_w,
                    height: banner_h,
                }),
                badge_text: format!("No market items ({count})"),
                highlight_rank: None,
                confidence: PriceConfidence::Unknown,
                tooltip_lines: vec![
                    "Runeshape panel detected, but rows are random categories (no fixed price)."
                        .to_owned(),
                ],
            });
        }

        let header_text = build_expedition_header_text(prices);
        let header_rect_1440 = header_pill_rect(&panel, &header_text, norm.width, norm.height);
        annotations.push(OverlayAnnotation {
            rect: view.to_client_rect(header_rect_1440),
            badge_text: header_text,
            highlight_rank: None,
            confidence: PriceConfidence::Unknown,
            tooltip_lines: vec!["Expedition Runeshape status".to_owned()],
        });

        if cfg.show_legend && !annotations.is_empty() {
            annotations.push(build_legend_annotation(
                panel.panel_rect.x,
                lowest_badge_bottom,
                panel.panel_rect.width,
                norm.width,
                norm.height,
                cfg.language,
                &view,
            ));
        }

        annotations
    }
}

/// Computes a clean right-side badge rectangle in 1440p coordinates aligned with `line_rect`.
fn badge_rect_for_row(panel: &RuneshapePanel, line_rect: Rect, frame_w: u32, frame_h: u32) -> Rect {
    let line_center_y = line_rect.y.saturating_add(line_rect.height / 2);
    let matched_row = panel.row_rects.iter().find(|r| {
        line_center_y >= r.y.saturating_sub(4)
            && line_center_y <= r.y.saturating_add(r.height).saturating_add(4)
    });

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

/// Formats the compact single-line Expedition header showing league, Divine scale, and badge legend.
fn build_expedition_header_text(prices: &dyn PriceBook) -> String {
    let mut parts = Vec::with_capacity(5);
    if let Some(league) = prices.league_name() {
        parts.push(league.to_owned());
    }
    if let Some(div) = prices
        .divine_rate_ex()
        .filter(|r| r.is_finite() && *r > 0.0)
    {
        parts.push(format!("1 Div ≈ {div:.0} Ex"));
    }
    parts.push("★ best".to_owned());
    parts.push("⚠ unstable".to_owned());
    if prices.is_stale() {
        parts.push("stale".to_owned());
    }
    parts.join(" · ")
}

/// Computes the compact header pill rectangle directly above `panel.panel_rect` (clamped to `y >= 4`).
fn header_pill_rect(panel: &RuneshapePanel, header_text: &str, frame_w: u32, frame_h: u32) -> Rect {
    let header_h = 28u32.min(frame_h.max(1));
    let est_w = u32::try_from(header_text.chars().count())
        .unwrap_or(u32::MAX)
        .saturating_mul(9)
        .saturating_add(24);
    let max_w = frame_w.saturating_sub(8).max(1);
    let width = panel.panel_rect.width.max(est_w).min(max_w).max(1);
    let x = panel.panel_rect.x.min(frame_w.saturating_sub(width));
    let y = panel
        .panel_rect
        .y
        .saturating_sub(header_h + 8)
        .max(4)
        .min(frame_h.saturating_sub(header_h));
    Rect {
        x,
        y,
        width,
        height: header_h,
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
        DisplayCurrency, FrameSnapshot, GameLanguage, PriceBook, PriceConfidence, PriceQuote, Rect,
    };
    use poe2_market::LivePriceBook;
    use poe2_vision::expedition::RuneshapePanel;
    use poe2_vision::win_ocr::available_ocr_languages;

    use super::{
        ExpeditionModule, badge_rect_for_row, build_expedition_header_text, header_pill_rect,
    };
    use crate::overlay_modules::{
        LEGEND_TEXT_EN, LEGEND_TEXT_RU, OverlayModule, OverlayScanConfig,
    };

    struct StubBook {
        league: Option<&'static str>,
        div: Option<f64>,
        stale: bool,
    }

    impl PriceBook for StubBook {
        fn lookup(&self, _key: &str) -> Option<PriceQuote> {
            None
        }

        fn divine_rate_ex(&self) -> Option<f64> {
            self.div
        }

        fn league_name(&self) -> Option<&str> {
            self.league
        }

        fn is_stale(&self) -> bool {
            self.stale
        }
    }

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
    fn expedition_header_text_and_rect_clamping() {
        let fresh = StubBook {
            league: Some("Conquerors of Wraeclast"),
            div: Some(152.4),
            stale: false,
        };
        assert_eq!(
            build_expedition_header_text(&fresh),
            "Conquerors of Wraeclast · 1 Div ≈ 152 Ex · ★ best · ⚠ unstable"
        );

        let no_div_stale = StubBook {
            league: Some("Standard"),
            div: None,
            stale: true,
        };
        assert_eq!(
            build_expedition_header_text(&no_div_stale),
            "Standard · ★ best · ⚠ unstable · stale"
        );

        let top_panel = RuneshapePanel {
            panel_rect: Rect {
                x: 80,
                y: 10,
                width: 400,
                height: 600,
            },
            text_list_rect: Rect {
                x: 200,
                y: 60,
                width: 260,
                height: 500,
            },
            row_rects: Vec::new(),
        };
        let text = build_expedition_header_text(&fresh);
        let rect = header_pill_rect(&top_panel, &text, 2560, 1440);
        assert!(rect.y >= 4);
        assert!(rect.width >= top_panel.panel_rect.width);
        assert!(rect.x + rect.width <= 2560);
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
            annotations.len() >= 8,
            "expected >= 8 parsed Runeshape annotations (including header + legend), got {annotations:?}"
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
            annotations
                .iter()
                .any(|a| a.badge_text == "TestLeague · 1 Div ≈ 150 Ex · ★ best · ⚠ unstable"),
            "expected Expedition header pill in {annotations:?}"
        );
        assert!(
            annotations.iter().any(|a| a.badge_text == LEGEND_TEXT_EN),
            "expected EN legend pill when show_legend=true in {annotations:?}"
        );

        // Verify DisplayCurrency::Chaos and show_legend=false toggle.
        let chaos_anns = module.analyze_with_config(
            &frame,
            &book,
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Chaos,
                show_unknown_badges: true,
                show_legend: false,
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
            !chaos_anns
                .iter()
                .any(|a| a.badge_text == LEGEND_TEXT_EN || a.badge_text == LEGEND_TEXT_RU),
            "legend pill must be suppressed when show_legend=false"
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
}

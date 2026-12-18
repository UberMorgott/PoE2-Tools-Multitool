//! Ritual Favours grid single-shot analyzer.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use poe2_core::{
    CatalogIconEntry, DisplayCurrency, FrameSnapshot, GameLanguage, ItemSlotSize,
    OverlayAnnotation, PriceBook, PriceConfidence, Rect,
};
use poe2_vision::game_view::{crop_rgba, normalize_to_1440};
use poe2_vision::ritual::{
    DetectedSlot, IconMatch, IconMatchConfig, IconTemplate, PreparedIcon, RITUAL_GRID_COLS,
    RITUAL_GRID_ROWS, VisualConfidence, detect_occupied_slots, locate_ritual_grid,
    match_slot_icon_in_frame,
};
use poe2_vision::win_ocr::{StackRead, read_stack_status};

use crate::overlay_modules::{
    OverlayModule, OverlayScanConfig, build_legend_annotation, decorate_price_badge,
    decorate_suspect_or_price_badge, format_price_badge,
};

/// Prepared Ritual icon templates plus sibling-name metadata for shared-art icons.
#[derive(Debug, Default, Clone)]
pub struct RitualIconBank {
    pub templates: Vec<PreparedIcon>,
    /// Maps `canonical_id` -> sorted display names of distinct items sharing identical icon art.
    pub shared_icon_names: HashMap<String, Vec<String>>,
}

/// Single-shot Ritual Favours grid detector, icon matcher, stack reader, and pricer.
#[derive(Debug, Clone)]
pub struct RitualModule {
    icon_bank: Arc<RitualIconBank>,
    match_config: IconMatchConfig,
    default_config: OverlayScanConfig,
}

impl Default for RitualModule {
    fn default() -> Self {
        Self::with_icon_bank(RitualIconBank::default(), true, 0.0)
    }
}

impl RitualModule {
    /// Creates a [`RitualModule`] with a fixed [`RitualIconBank`] (useful for tests/CLI and
    /// callers supplying per-scan icon banks via [`Self::analyze_with_config`]).
    #[must_use]
    pub fn with_icon_bank(
        icon_bank: RitualIconBank,
        show_unknown_badges: bool,
        min_display_ex: f64,
    ) -> Self {
        Self {
            icon_bank: Arc::new(icon_bank),
            match_config: IconMatchConfig::default(),
            default_config: OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges,
                show_legend: false,
                min_display_ex,
            },
        }
    }

    /// Creates a [`RitualModule`] with a fixed slice of [`PreparedIcon`] templates (useful for tests).
    #[cfg(test)]
    #[must_use]
    pub fn with_templates(
        templates: Vec<PreparedIcon>,
        show_unknown_badges: bool,
        min_display_ex: f64,
    ) -> Self {
        Self::with_icon_bank(
            RitualIconBank {
                templates,
                shared_icon_names: HashMap::new(),
            },
            show_unknown_badges,
            min_display_ex,
        )
    }

    /// Analyzes a single-shot frame using the module's stored icon bank and default config,
    /// returning the detected 12×10 Ritual grid rect in client coordinates.
    #[must_use]
    pub fn analyze_with_grid(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
    ) -> (Vec<OverlayAnnotation>, Option<Rect>) {
        self.analyze_with_config(frame, prices, &self.icon_bank, self.default_config)
    }

    /// Analyzes a single-shot frame against an atomically paired `(prices, icon_bank)` snapshot and
    /// per-scan [`OverlayScanConfig`], returning annotations and the detected 12×10 Ritual grid
    /// rect in client coordinates.
    #[allow(clippy::too_many_lines)]
    #[must_use]
    pub fn analyze_with_config(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        icon_bank: &RitualIconBank,
        cfg: OverlayScanConfig,
    ) -> (Vec<OverlayAnnotation>, Option<Rect>) {
        if !frame.is_valid() || frame.width < 320 || frame.height < 240 {
            return (Vec::new(), None);
        }

        let (view, norm) = normalize_to_1440(frame);
        let Some(grid) = locate_ritual_grid(&norm) else {
            return (Vec::new(), None);
        };

        let slots = detect_occupied_slots(&norm, &grid);
        if slots.is_empty() {
            return (Vec::new(), None);
        }

        let mut acc = RitualScanAccumulator {
            prices,
            icon_bank,
            cfg,
            div_rate: prices.divine_rate_ex(),
            chaos_rate: prices.chaos_rate_ex(),
            annotations: Vec::with_capacity(slots.len() + 1),
            best_known: None,
        };

        // Pass 1: run direct template matching on every visible slot.
        let mut slot_matches: Vec<Option<IconMatch>> = vec![None; slots.len()];
        let mut slot_crops: Vec<Option<FrameSnapshot>> = vec![None; slots.len()];
        let mut consumed = vec![false; slots.len()];

        for (idx, slot) in slots.iter().enumerate() {
            if slot.occluded {
                consumed[idx] = true;
                continue;
            }
            let Some(crop) = crop_rgba(&norm, slot.rect) else {
                consumed[idx] = true;
                continue;
            };
            slot_matches[idx] = match_slot_icon_in_frame(
                &norm,
                slot.rect,
                slot.slot_size(),
                &icon_bank.templates,
                &self.match_config,
            );
            slot_crops[idx] = Some(crop);
        }

        // Pass 2: merge unmatched `2x3` slots with an adjacent unmatched `2x1` strip (either one
        // `2x1` slot or two adjacent `1x1` slots directly above or below) into a `2x4` candidate
        // (e.g. tall bows whose thin tip cell separates across a horizontal grid seam).
        let has_2x4_templates = icon_bank
            .templates
            .iter()
            .any(|t| t.slot_size == ItemSlotSize { cols: 2, rows: 4 });
        if has_2x4_templates {
            for (idx, slot) in slots.iter().enumerate() {
                if consumed[idx] || slot_matches[idx].is_some() || slot.cols != 2 || slot.rows != 3
                {
                    continue;
                }
                let mut best_merge: Option<(DetectedSlot, [usize; 2], usize, IconMatch)> = None;
                let candidate_strips = [
                    slot.row.checked_sub(1).map(|r| (r, r)),
                    (slot.row.saturating_add(3) < RITUAL_GRID_ROWS)
                        .then_some((slot.row + 3, slot.row)),
                ];
                for (strip_row, merged_row) in candidate_strips.into_iter().flatten() {
                    let Some((strip_idxs, strip_len)) = find_unmatched_2x1_strip(
                        &slots,
                        &slot_matches,
                        &consumed,
                        slot.col,
                        strip_row,
                    ) else {
                        continue;
                    };
                    let mut merged_rect = slot.rect;
                    for &c_idx in &strip_idxs[..strip_len] {
                        merged_rect = rect_union(merged_rect, slots[c_idx].rect);
                    }
                    let merged_slot = DetectedSlot {
                        col: slot.col,
                        row: merged_row,
                        cols: 2,
                        rows: 4,
                        rect: merged_rect,
                        occluded: false,
                    };
                    if let Some(m) = match_slot_icon_in_frame(
                        &norm,
                        merged_slot.rect,
                        merged_slot.slot_size(),
                        &icon_bank.templates,
                        &self.match_config,
                    ) && best_merge
                        .as_ref()
                        .is_none_or(|(_, _, _, prev)| m.score > prev.score)
                    {
                        best_merge = Some((merged_slot, strip_idxs, strip_len, m));
                    }
                }

                if let Some((merged_slot, strip_idxs, strip_len, m)) = best_merge {
                    consumed[idx] = true;
                    for &c_idx in &strip_idxs[..strip_len] {
                        consumed[c_idx] = true;
                    }
                    acc.emit_slot(
                        view.to_client_rect(merged_slot.rect),
                        merged_slot.slot_size(),
                        StackRead::NoDigits,
                        Some(m),
                    );
                }
            }
        }

        // Pass 3: emit all remaining unconsumed slots (with 2x1 -> two 1x1 split fallback).
        for (idx, slot) in slots.iter().enumerate() {
            if consumed[idx] {
                continue;
            }
            let Some(crop) = slot_crops[idx].as_ref() else {
                continue;
            };
            let slot_size = slot.slot_size();
            let matched = slot_matches[idx].take();

            // When a detected `2x1` slot fails to match any `2x1` template (e.g. two adjacent
            // 1x1 items merged across a shared tint/seam), split into `(col, row)` and
            // `(col + 1, row)` and evaluate each `1x1` cell independently.
            if matched.is_none()
                && slot.cols == 2
                && slot.rows == 1
                && slot.col + 1 < RITUAL_GRID_COLS
            {
                let sub_cells = [slot.col, slot.col + 1].map(|sub_col| {
                    let sub_rect = grid.cell_rect(sub_col, slot.row);
                    let sub_crop = crop_rgba(&norm, sub_rect);
                    let sub_match = sub_crop.as_ref().and_then(|_| {
                        match_slot_icon_in_frame(
                            &norm,
                            sub_rect,
                            ItemSlotSize::ONE_BY_ONE,
                            &icon_bank.templates,
                            &self.match_config,
                        )
                    });
                    (sub_rect, sub_crop, sub_match)
                });
                if sub_cells.iter().any(|(_, _, m)| m.is_some()) {
                    for (sub_rect, sub_crop, sub_match) in sub_cells {
                        let sub_stack = sub_crop.as_ref().map_or(StackRead::NoDigits, |c| {
                            read_stack_status(&c.rgba, c.width, c.height)
                        });
                        acc.emit_slot(
                            view.to_client_rect(sub_rect),
                            ItemSlotSize::ONE_BY_ONE,
                            sub_stack,
                            sub_match,
                        );
                    }
                    continue;
                }
            }

            let stack_read = if slot_size == ItemSlotSize::ONE_BY_ONE {
                read_stack_status(&crop.rgba, crop.width, crop.height)
            } else {
                StackRead::NoDigits
            };
            acc.emit_slot(
                view.to_client_rect(slot.rect),
                slot_size,
                stack_read,
                matched,
            );
        }

        let mut annotations = acc.annotations;
        let best_known = acc.best_known;

        if let Some((best_idx, _, best_price, best_conf)) = &best_known {
            annotations[*best_idx].highlight_rank = Some(1);
            annotations[*best_idx].badge_text =
                decorate_price_badge(best_price, *best_conf, Some(1), cfg.language);
        }

        if cfg.show_legend && !annotations.is_empty() {
            annotations.push(build_legend_annotation(
                grid.bounds.x,
                grid.bounds.y.saturating_add(grid.bounds.height),
                grid.bounds.width.min(560),
                norm.width,
                norm.height,
                cfg.language,
                &view,
            ));
        }

        (annotations, Some(view.to_client_rect(grid.bounds)))
    }
}

fn rect_union(a: Rect, b: Rect) -> Rect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = a.x.saturating_add(a.width).max(b.x.saturating_add(b.width));
    let y1 =
        a.y.saturating_add(a.height)
            .max(b.y.saturating_add(b.height));
    Rect {
        x: x0,
        y: y0,
        width: x1.saturating_sub(x0).max(1),
        height: y1.saturating_sub(y0).max(1),
    }
}

/// Finds unmatched, non-occluded, unconsumed slot indices covering `(col..col+2, strip_row)`:
/// either a single `2x1` slot or two adjacent `1x1` slots.
fn find_unmatched_2x1_strip(
    slots: &[DetectedSlot],
    matches: &[Option<IconMatch>],
    consumed: &[bool],
    col: u8,
    strip_row: u8,
) -> Option<([usize; 2], usize)> {
    if let Some(single) = slots.iter().enumerate().find_map(|(idx, s)| {
        (!s.occluded
            && !consumed[idx]
            && matches[idx].is_none()
            && s.col == col
            && s.row == strip_row
            && s.cols == 2
            && s.rows == 1)
            .then_some(idx)
    }) {
        return Some(([single, single], 1));
    }
    let left = slots.iter().enumerate().find_map(|(idx, s)| {
        (!s.occluded
            && !consumed[idx]
            && matches[idx].is_none()
            && s.col == col
            && s.row == strip_row
            && s.cols == 1
            && s.rows == 1)
            .then_some(idx)
    })?;
    let right = slots.iter().enumerate().find_map(|(idx, s)| {
        (!s.occluded
            && !consumed[idx]
            && matches[idx].is_none()
            && s.col == col + 1
            && s.row == strip_row
            && s.cols == 1
            && s.rows == 1)
            .then_some(idx)
    })?;
    Some(([left, right], 2))
}

struct RitualScanAccumulator<'a> {
    prices: &'a dyn PriceBook,
    icon_bank: &'a RitualIconBank,
    cfg: OverlayScanConfig,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
    annotations: Vec<OverlayAnnotation>,
    best_known: Option<(usize, f64, String, PriceConfidence)>,
}

impl RitualScanAccumulator<'_> {
    #[allow(clippy::too_many_lines)]
    fn emit_slot(
        &mut self,
        client_rect: Rect,
        slot_size: ItemSlotSize,
        stack_read: StackRead,
        matched: Option<IconMatch>,
    ) {
        let stack_uncertain = stack_read == StackRead::Uncertain;
        let stack_size = match stack_read {
            StackRead::Known(n) => n,
            StackRead::NoDigits | StackRead::Uncertain => 1,
        };

        if let Some(icon) = &matched
            && (icon.icon_ambiguous || self.prices.is_icon_ambiguous(&icon.canonical_id))
        {
            if self.cfg.show_unknown_badges {
                let detail = self
                    .icon_bank
                    .shared_icon_names
                    .get(&icon.canonical_id)
                    .filter(|names| !names.is_empty())
                    .map_or_else(
                        || format!("Shared icon art ({}); cannot distinguish tier", icon.name),
                        |names| format!("Shared icon: {}", names.join(" / ")),
                    );
                self.annotations.push(OverlayAnnotation {
                    rect: client_rect,
                    badge_text: "?".to_owned(),
                    highlight_rank: None,
                    confidence: PriceConfidence::Unknown,
                    tooltip_lines: vec![detail],
                });
            }
            return;
        }

        if let Some(icon) = matched
            && let Some(quote) = self
                .prices
                .lookup(&icon.canonical_id)
                .or_else(|| self.prices.lookup(&icon.name))
            && quote.confidence != PriceConfidence::Unknown
            && quote.chaos_or_exalt_value.is_finite()
            && quote.chaos_or_exalt_value > 0.0
        {
            let unit_ex = quote.chaos_or_exalt_value;
            // Never fabricate a stack total when stack digits are unreadable; price per unit.
            let total_ex = if stack_uncertain {
                unit_ex
            } else {
                unit_ex * f64::from(stack_size)
            };
            if total_ex < self.cfg.min_display_ex {
                return;
            }

            // Downgrade `VisualConfidence::Medium` and unreadable stacks to at most `LowVol`
            // (never `Solid`, never eligible for `★` best pick).
            let mut effective_confidence = match icon.visual_confidence {
                VisualConfidence::High => quote.confidence,
                VisualConfidence::Medium => quote.confidence.min(PriceConfidence::LowVol),
            };
            if stack_uncertain {
                effective_confidence = effective_confidence.min(PriceConfidence::LowVol);
            }

            let raw_price = format_price_badge(
                total_ex,
                unit_ex,
                stack_size,
                self.cfg.display_currency,
                self.div_rate,
                self.chaos_rate,
                !stack_uncertain,
            );
            let mut badge_text = decorate_suspect_or_price_badge(
                &raw_price,
                effective_confidence,
                quote.note.as_deref(),
                stack_size,
                self.cfg,
                self.div_rate,
                self.chaos_rate,
            );
            if stack_uncertain {
                badge_text.push_str(" ×?");
            }

            let mut tooltip_lines = vec![
                if stack_uncertain {
                    format!("?x {}", icon.name)
                } else if stack_size > 1 {
                    format!("{stack_size}x {}", icon.name)
                } else {
                    icon.name.clone()
                },
                if stack_uncertain {
                    format!(
                        "Unit: {unit_ex:.1} Ex (stack unreadable; match {:.2}, {:?})",
                        icon.score, icon.visual_confidence
                    )
                } else {
                    format!(
                        "Total: {total_ex:.1} Ex (match {:.2}, {:?})",
                        icon.score, icon.visual_confidence
                    )
                },
            ];
            if stack_uncertain {
                tooltip_lines.push("Stack count unreadable".to_owned());
            }
            if icon.visual_confidence == VisualConfidence::Medium {
                tooltip_lines.push("Medium visual confidence".to_owned());
            }
            if let Some(note) = quote.note {
                tooltip_lines.push(note);
            }

            let idx = self.annotations.len();
            self.annotations.push(OverlayAnnotation {
                rect: client_rect,
                badge_text,
                highlight_rank: None,
                confidence: effective_confidence,
                tooltip_lines,
            });

            // Only high-confidence non-ambiguous visual matches with Solid quotes and known
            // stack counts win `*BEST*`.
            if !stack_uncertain
                && icon.visual_confidence == VisualConfidence::High
                && effective_confidence == PriceConfidence::Solid
                && self
                    .best_known
                    .as_ref()
                    .is_none_or(|(_, best_val, _, _)| total_ex > *best_val)
            {
                self.best_known = Some((idx, total_ex, raw_price, effective_confidence));
            }
        } else if self.cfg.show_unknown_badges {
            let reason = if stack_uncertain {
                "Stack count unreadable".to_owned()
            } else {
                format!(
                    "Unmatched {}x{} item (stack {stack_size})",
                    slot_size.cols, slot_size.rows
                )
            };
            self.annotations.push(OverlayAnnotation {
                rect: client_rect,
                badge_text: "?".to_owned(),
                highlight_rank: None,
                confidence: PriceConfidence::Unknown,
                tooltip_lines: vec![reason],
            });
        }
    }
}

/// Decodes cached PNG and WebP icon files into [`PreparedIcon`] templates ready for [`match_slot_icon_in_frame`].
#[must_use]
pub fn prepare_icons_from_paths(
    catalog: &[CatalogIconEntry],
    cached_paths: &[(String, PathBuf)],
) -> Vec<PreparedIcon> {
    let by_id: HashMap<&str, &CatalogIconEntry> = catalog
        .iter()
        .map(|entry| (entry.canonical_id.as_str(), entry))
        .collect();

    let mut prepared = Vec::with_capacity(cached_paths.len());
    for (canonical_id, path) in cached_paths {
        let Some(entry) = by_id.get(canonical_id.as_str()) else {
            continue;
        };
        let Ok(template) =
            IconTemplate::from_path(&entry.canonical_id, &entry.name, entry.slot_size, path)
        else {
            continue;
        };
        if let Some(icon) = PreparedIcon::prepare(&template) {
            prepared.push(icon.with_icon_ambiguous(entry.icon_ambiguous));
        }
    }
    prepared
}

impl OverlayModule for RitualModule {
    fn id(&self) -> &'static str {
        "ritual"
    }

    fn analyze(&self, frame: &FrameSnapshot, prices: &dyn PriceBook) -> Vec<OverlayAnnotation> {
        self.analyze_with_grid(frame, prices).0
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use poe2_core::{
        CatalogIconEntry, DisplayCurrency, FrameSnapshot, GameLanguage, ItemSlotSize, PriceBook,
        PriceConfidence, PriceQuote, Rect,
    };
    use poe2_market::LivePriceBook;
    use poe2_vision::game_view::{crop_rgba, normalize_to_1440};
    use poe2_vision::ritual::{
        IconMatchConfig, IconTemplate, PreparedIcon, VisualConfidence, detect_occupied_slots,
        locate_ritual_grid, match_slot_icon,
    };
    use poe2_vision::win_ocr::{StackRead, read_stack_status};

    use super::{RitualIconBank, RitualModule, prepare_icons_from_paths};
    use crate::overlay_modules::{
        LEGEND_TEXT_EN, LEGEND_TEXT_RU, OverlayModule, OverlayScanConfig,
    };
    use crate::overlay_runtime::collect_shared_icon_names;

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

    fn unique_temp_path(stem: &str, ext: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!(
            "poe2_craft_ritual_{stem}_{}_{nonce}.{ext}",
            std::process::id()
        ))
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

    fn build_test_book(
        items: &[(&str, &str, f64, PriceConfidence)],
        div_rate: f64,
    ) -> LivePriceBook {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for &(id, name, price, conf) in items {
            quotes.insert(id.to_owned(), mock_quote(price, div_rate, conf));
            names.insert(id.to_owned(), name.to_owned());
        }
        LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            div_rate,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true)
    }

    fn catalog_entry(
        id: &str,
        name: &str,
        slot_size: ItemSlotSize,
        image_url: &str,
    ) -> CatalogIconEntry {
        CatalogIconEntry {
            canonical_id: id.to_owned(),
            name: name.to_owned(),
            category: "Currency".to_owned(),
            slot_size,
            image_url: image_url.to_owned(),
            is_unique: false,
            icon_ambiguous: false,
        }
    }

    fn save_snapshot_png(snap: &FrameSnapshot, stem: &str) -> PathBuf {
        let path = unique_temp_path(stem, "png");
        image::RgbaImage::from_raw(snap.width, snap.height, snap.rgba.clone())
            .expect("valid rgba")
            .save(&path)
            .expect("save png");
        path
    }

    fn paint_unreadable_stack_blob(frame: &mut FrameSnapshot, rect: Rect) {
        let w = frame.width as usize;
        for dy in 2..20u32 {
            for dx in 2..22u32 {
                let x = (rect.x + dx) as usize;
                let y = (rect.y + dy) as usize;
                let off = (y * w + x) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[8, 8, 8, 255]);
            }
        }
        for dy in 4..16u32 {
            for dx in 5..14u32 {
                let x = (rect.x + dx) as usize;
                let y = (rect.y + dy) as usize;
                let off = (y * w + x) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[245, 245, 245, 255]);
            }
        }
    }

    #[test]
    fn ritual_module_end_to_end_on_real_fixture() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let fresh_single_source = LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            BTreeMap::new(),
            BTreeMap::new(),
            Vec::new(),
        );

        let module = RitualModule::default();
        let annotations = module.analyze(&frame, &fresh_single_source);

        assert_eq!(
            annotations.len(),
            8,
            "expected ONLY 8 slot annotations (no header pill, no legend by default), got {annotations:?}"
        );
        let unknown_slots = annotations.iter().filter(|a| a.badge_text == "?").count();
        assert_eq!(
            unknown_slots, 8,
            "expected 8 detected Ritual slots with `?` badges, got {annotations:?}"
        );
        assert!(
            !annotations
                .iter()
                .any(|a| a.badge_text.starts_with("Ritual:")),
            "top Ritual status header must not be emitted: {annotations:?}"
        );
        assert!(
            !annotations
                .iter()
                .any(|a| a.badge_text == LEGEND_TEXT_EN || a.badge_text == LEGEND_TEXT_RU),
            "legend pill must be suppressed when show_legend=false"
        );

        // Verify Russian legend pill is emitted regardless of EN/RU OCR language when show_legend=true.
        let (en_legend_anns, _) = module.analyze_with_config(
            &frame,
            &fresh_single_source,
            &RitualIconBank::default(),
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges: true,
                show_legend: true,
                min_display_ex: 0.0,
            },
        );
        assert!(
            en_legend_anns
                .iter()
                .any(|a| a.badge_text == LEGEND_TEXT_RU)
        );
        assert!(
            !en_legend_anns
                .iter()
                .any(|a| a.badge_text.starts_with("Ritual:"))
        );

        let (ru_anns, _) = module.analyze_with_config(
            &frame,
            &fresh_single_source,
            &RitualIconBank::default(),
            OverlayScanConfig {
                language: GameLanguage::Ru,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges: true,
                show_legend: true,
                min_display_ex: 0.0,
            },
        );
        assert!(ru_anns.iter().any(|a| a.badge_text == LEGEND_TEXT_RU));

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
    }

    #[test]
    fn ritual_low_vol_cannot_win_best_over_solid() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_view, norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let visible_slots: Vec<_> = detect_occupied_slots(&norm, &grid)
            .into_iter()
            .filter(|s| !s.occluded)
            .collect();
        assert!(visible_slots.len() >= 2, "need >= 2 visible slots");

        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "lowvol-ritual-item".to_owned(),
                name: "Expensive LowVol Item".to_owned(),
                slot_size: visible_slots[0].slot_size(),
                image: crop_rgba(&norm, visible_slots[0].rect).expect("crop lowvol slot"),
            })
            .expect("prepare lowvol template"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "solid-ritual-item".to_owned(),
                name: "Solid Ritual Item".to_owned(),
                slot_size: visible_slots[1].slot_size(),
                image: crop_rgba(&norm, visible_slots[1].rect).expect("crop solid slot"),
            })
            .expect("prepare solid template"),
        ];

        let book = build_test_book(
            &[
                (
                    "lowvol-ritual-item",
                    "Expensive LowVol Item",
                    501.0,
                    PriceConfidence::LowVol,
                ),
                (
                    "solid-ritual-item",
                    "Solid Ritual Item",
                    30.0,
                    PriceConfidence::Solid,
                ),
            ],
            1000.0,
        );

        let annotations = RitualModule::with_templates(templates, true, 0.0).analyze(&frame, &book);

        let low_vol = annotations
            .iter()
            .find(|a| {
                a.tooltip_lines
                    .iter()
                    .any(|l| l.contains("Expensive LowVol Item"))
            })
            .expect("matched LowVol ritual item");
        assert_eq!(low_vol.confidence, PriceConfidence::LowVol);
        assert_eq!(low_vol.highlight_rank, None);
        assert!(low_vol.badge_text.starts_with('~'));

        let best: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(best.len(), 1);
        assert_eq!(best[0].confidence, PriceConfidence::Solid);
        assert!(best[0].badge_text.starts_with("★ "));
        assert!(
            best[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("Solid Ritual Item"))
        );
    }

    #[test]
    fn ritual_real_icon_matching_e2e_and_suspect_loses_best_to_solid() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_view, norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let visible_slots: Vec<_> = detect_occupied_slots(&norm, &grid)
            .into_iter()
            .filter(|s| !s.occluded)
            .collect();
        assert!(visible_slots.len() >= 2, "need >= 2 visible slots");

        let slot_suspect = visible_slots[0];
        let slot_solid = visible_slots[1];
        let crop_suspect = crop_rgba(&norm, slot_suspect.rect).expect("crop suspect slot");
        let crop_solid = crop_rgba(&norm, slot_solid.rect).expect("crop solid slot");

        let png_path = unique_temp_path("ritual_icon_solid", "png");
        image::RgbaImage::from_raw(crop_solid.width, crop_solid.height, crop_solid.rgba)
            .expect("rgba image")
            .save(&png_path)
            .expect("write solid png template");

        let catalog = vec![CatalogIconEntry {
            canonical_id: "solid-ritual-item".to_owned(),
            name: "Solid Ritual Item".to_owned(),
            category: "Ritual".to_owned(),
            slot_size: slot_solid.slot_size(),
            image_url: "https://web.poecdn.com/gen/image/test/solid.png".to_owned(),
            is_unique: false,
            icon_ambiguous: false,
        }];
        let mut templates = prepare_icons_from_paths(
            &catalog,
            &[("solid-ritual-item".to_owned(), png_path.clone())],
        );
        let _ = fs::remove_file(&png_path);
        assert_eq!(templates.len(), 1);

        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "suspect-ritual-item".to_owned(),
                name: "Suspect Ritual Item".to_owned(),
                slot_size: slot_suspect.slot_size(),
                image: crop_suspect,
            })
            .expect("prepare suspect template"),
        );

        let book = build_test_book(
            &[
                (
                    "suspect-ritual-item",
                    "Suspect Ritual Item",
                    501.0,
                    PriceConfidence::Suspect,
                ),
                (
                    "solid-ritual-item",
                    "Solid Ritual Item",
                    30.0,
                    PriceConfidence::Solid,
                ),
            ],
            1000.0,
        );

        let annotations = RitualModule::with_templates(templates, true, 0.0).analyze(&frame, &book);

        let suspect_ann = annotations
            .iter()
            .find(|a| {
                a.tooltip_lines
                    .iter()
                    .any(|l| l.contains("Suspect Ritual Item"))
            })
            .expect("matched suspect ritual item");
        assert_eq!(suspect_ann.confidence, PriceConfidence::Suspect);
        assert_eq!(suspect_ann.highlight_rank, None);
        assert_eq!(suspect_ann.badge_text, "⚠ разброс");
        assert!(!suspect_ann.badge_text.contains("501"));

        let solid_ann = annotations
            .iter()
            .find(|a| {
                a.tooltip_lines
                    .iter()
                    .any(|l| l.contains("Solid Ritual Item"))
            })
            .expect("matched solid ritual item");
        assert_eq!(solid_ann.confidence, PriceConfidence::Solid);
        assert_eq!(solid_ann.highlight_rank, Some(1));
        assert!(solid_ann.badge_text.starts_with("★ "));

        assert!(
            !annotations
                .iter()
                .any(|a| a.badge_text.starts_with("Ritual:")),
            "top Ritual status header must not be emitted"
        );
    }

    #[test]
    fn ritual_uncertain_stack_excluded_from_best() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_view, mut norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let one_by_one: Vec<_> = detect_occupied_slots(&norm, &grid)
            .into_iter()
            .filter(|s| !s.occluded && s.slot_size() == ItemSlotSize::ONE_BY_ONE)
            .collect();
        assert!(one_by_one.len() >= 2, "need >= 2 1x1 slots");

        let uncertain_slot = one_by_one[0];
        let clean_slot = one_by_one[1];
        let crop_uncertain_clean = crop_rgba(&norm, uncertain_slot.rect).expect("crop slot 0");
        let crop_clean = crop_rgba(&norm, clean_slot.rect).expect("crop slot 1");

        paint_unreadable_stack_blob(&mut norm, uncertain_slot.rect);
        let modified_crop = crop_rgba(&norm, uncertain_slot.rect).expect("modified crop");
        assert_eq!(
            read_stack_status(
                &modified_crop.rgba,
                modified_crop.width,
                modified_crop.height
            ),
            StackRead::Uncertain
        );

        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "uncertain-stack-item".to_owned(),
                name: "Expensive Uncertain Stack".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: crop_uncertain_clean,
            })
            .expect("prepare uncertain template"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "clean-stack-item".to_owned(),
                name: "Clean Solid Item".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: crop_clean,
            })
            .expect("prepare clean template"),
        ];

        let book = build_test_book(
            &[
                (
                    "uncertain-stack-item",
                    "Expensive Uncertain Stack",
                    1.5,
                    PriceConfidence::Solid,
                ),
                (
                    "clean-stack-item",
                    "Clean Solid Item",
                    30.0,
                    PriceConfidence::Solid,
                ),
                ("chaos", "Chaos Orb", 3.0, PriceConfidence::Solid),
            ],
            1000.0,
        );

        let icon_bank = RitualIconBank {
            templates,
            shared_icon_names: std::collections::HashMap::new(),
        };
        let (annotations, _) = RitualModule::default().analyze_with_config(
            &norm,
            &book,
            &icon_bank,
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Chaos,
                show_unknown_badges: true,
                show_legend: true,
                min_display_ex: 0.0,
            },
        );

        // Matched uncertain stack must still show unit price with `×?`, capped to LowVol, never ★!
        let unreadable = annotations
            .iter()
            .find(|a| {
                a.tooltip_lines
                    .iter()
                    .any(|l| l.contains("Expensive Uncertain Stack"))
            })
            .expect("expected priced uncertain-stack annotation");
        assert_eq!(unreadable.badge_text, "~0.5 Ch ×?");
        assert_eq!(unreadable.confidence, PriceConfidence::LowVol);
        assert_eq!(unreadable.highlight_rank, None);
        assert!(
            unreadable
                .tooltip_lines
                .iter()
                .any(|l| l == "Stack count unreadable")
        );

        let best: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(best.len(), 1);
        assert!(
            best[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("Clean Solid Item"))
        );
    }

    fn paint_merged_2x1_pair(
        norm: &mut FrameSnapshot,
        left_src: &FrameSnapshot,
        right_src: &FrameSnapshot,
        dst_left: Rect,
        dst_right: Rect,
    ) {
        let stride = (norm.width as usize) * 4;
        for (src, dst) in [(left_src, dst_left), (right_src, dst_right)] {
            let copy_w = src.width.min(dst.width) as usize;
            let copy_h = src.height.min(dst.height) as usize;
            for dy in 0..copy_h {
                for dx in 0..copy_w {
                    let s_off = (dy * src.width as usize + dx) * 4;
                    let d_off = (dst.y as usize + dy) * stride + (dst.x as usize + dx) * 4;
                    norm.rgba[d_off..d_off + 4].copy_from_slice(&src.rgba[s_off..s_off + 4]);
                }
            }
        }
        // Disrupt the 1px vertical separator between (6, 5) and (7, 5) with high-variance artwork
        // crossing the boundary so `detect_occupied_slots` merges them into a single 2x1 slot.
        let seam_x = dst_left.x + dst_left.width;
        for dy in 6..dst_left.height.saturating_sub(6) {
            let wave = if (dy / 4) % 2 == 0 { 160u8 } else { 24u8 };
            for x in seam_x.saturating_sub(3)..=(seam_x + 3) {
                let off = (dst_left.y + dy) as usize * stride + x as usize * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[wave, wave.saturating_sub(12), 80, 255]);
            }
        }
    }

    #[test]
    fn ritual_2x1_unmatched_fallback_splits_into_two_independent_1x1_cells() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_, mut norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");

        // Grab two distinct real 1x1 item crops from (2, 5) and (2, 6) and merge them into (6..8, 5).
        let left_src = crop_rgba(&norm, grid.cell_rect(2, 5)).expect("crop (2,5)");
        let right_src = crop_rgba(&norm, grid.cell_rect(2, 6)).expect("crop (2,6)");
        let dst_left = grid.cell_rect(6, 5);
        let dst_right = grid.cell_rect(7, 5);
        paint_merged_2x1_pair(&mut norm, &left_src, &right_src, dst_left, dst_right);

        let detected = detect_occupied_slots(&norm, &grid);
        assert!(
            detected.iter().any(|s| !s.occluded
                && s.col == 6
                && s.row == 5
                && s.cols == 2
                && s.rows == 1),
            "expected synthetic merged 2x1 slot at (6,5), got {detected:?}"
        );

        let left_crop_merged = crop_rgba(&norm, dst_left).expect("crop merged left");
        let right_crop_merged = crop_rgba(&norm, dst_right).expect("crop merged right");
        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "split-left-orb".to_owned(),
                name: "Split Left Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: left_crop_merged,
            })
            .expect("prepare left 1x1 template"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "split-right-orb".to_owned(),
                name: "Split Right Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: right_crop_merged,
            })
            .expect("prepare right 1x1 template"),
        ];

        let book = build_test_book(
            &[
                (
                    "split-left-orb",
                    "Split Left Orb",
                    12.0,
                    PriceConfidence::Solid,
                ),
                (
                    "split-right-orb",
                    "Split Right Orb",
                    45.0,
                    PriceConfidence::Solid,
                ),
            ],
            1000.0,
        );

        let annotations = RitualModule::with_templates(templates, true, 0.0).analyze(&norm, &book);

        let left_ann = annotations
            .iter()
            .find(|a| {
                a.rect == dst_left && a.tooltip_lines.iter().any(|l| l.contains("Split Left Orb"))
            })
            .expect("expected independent 1x1 annotation for left sub-cell (6,5)");
        assert_eq!(left_ann.badge_text, "12 Ex");
        assert_eq!(left_ann.confidence, PriceConfidence::Solid);

        let right_ann = annotations
            .iter()
            .find(|a| {
                a.rect == dst_right
                    && a.tooltip_lines
                        .iter()
                        .any(|l| l.contains("Split Right Orb"))
            })
            .expect("expected independent 1x1 annotation for right sub-cell (7,5)");
        assert_eq!(right_ann.badge_text, "★ 45 Ex");
        assert_eq!(right_ann.confidence, PriceConfidence::Solid);
        assert_eq!(right_ann.highlight_rank, Some(1));
    }

    #[test]
    fn ritual_shared_icon_ambiguity_renders_unknown_and_excluded_from_best() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_, norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let one_by_one: Vec<_> = detect_occupied_slots(&norm, &grid)
            .into_iter()
            .filter(|s| !s.occluded && s.slot_size() == ItemSlotSize::ONE_BY_ONE)
            .collect();
        assert!(one_by_one.len() >= 2, "need >= 2 1x1 slots");

        let ambig_png = save_snapshot_png(
            &crop_rgba(&norm, one_by_one[0].rect).expect("crop ambiguous slot"),
            "shared_chaos",
        );
        let solid_png = save_snapshot_png(
            &crop_rgba(&norm, one_by_one[1].rect).expect("crop solid slot"),
            "unique_divine",
        );

        let shared_url = "https://web.poecdn.com/gen/image/test/chaos-orb.png";
        let solid_url = "https://web.poecdn.com/gen/image/test/solid-orb.png";
        let s1 = ItemSlotSize::ONE_BY_ONE;
        let icons = vec![
            catalog_entry("chaos-orb", "Chaos Orb", s1, shared_url),
            catalog_entry("greater-chaos-orb", "Greater Chaos Orb", s1, shared_url),
            catalog_entry("perfect-chaos-orb", "Perfect Chaos Orb", s1, shared_url),
            catalog_entry("solid-ritual-orb", "Solid Ritual Orb", s1, solid_url),
        ];
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (id, name, price) in [
            ("chaos-orb", "Chaos Orb", 4.0),
            ("greater-chaos-orb", "Greater Chaos Orb", 42.0),
            ("perfect-chaos-orb", "Perfect Chaos Orb", 398.0),
            ("solid-ritual-orb", "Solid Ritual Orb", 30.0),
        ] {
            quotes.insert(
                id.to_owned(),
                mock_quote(price, 1000.0, PriceConfidence::Solid),
            );
            names.insert(id.to_owned(), name.to_owned());
        }
        let book = LivePriceBook::new("TestLeague", now_unix_secs(), 1000.0, quotes, names, icons)
            .with_scout_available(true);

        let templates = prepare_icons_from_paths(
            &book.icons,
            &[
                ("perfect-chaos-orb".to_owned(), ambig_png.clone()),
                ("solid-ritual-orb".to_owned(), solid_png.clone()),
            ],
        );
        let _ = fs::remove_file(&ambig_png);
        let _ = fs::remove_file(&solid_png);
        assert!(
            templates
                .iter()
                .find(|t| t.canonical_id == "perfect-chaos-orb")
                .expect("perfect chaos template")
                .icon_ambiguous
        );

        let icon_bank = RitualIconBank {
            templates,
            shared_icon_names: collect_shared_icon_names(&book),
        };
        let annotations = RitualModule::with_icon_bank(icon_bank, true, 0.0).analyze(&frame, &book);

        let shared_ann = annotations
            .iter()
            .find(|a| {
                a.tooltip_lines
                    .iter()
                    .any(|l| l.starts_with("Shared icon:"))
            })
            .expect("expected shared-icon `?` annotation");
        assert_eq!(shared_ann.badge_text, "?");
        assert_eq!(shared_ann.confidence, PriceConfidence::Unknown);
        assert_eq!(shared_ann.highlight_rank, None);
        assert_eq!(
            shared_ann.tooltip_lines[0],
            "Shared icon: Chaos Orb / Greater Chaos Orb / Perfect Chaos Orb"
        );
        assert!(!annotations.iter().any(|a| a.badge_text.contains("398")));

        let best: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(best.len(), 1);
        assert!(
            best[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("Solid Ritual Orb"))
        );
    }

    #[test]
    fn ritual_live_book_ambiguity_blocks_stale_non_ambiguous_template() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_, norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let one_by_one: Vec<_> = detect_occupied_slots(&norm, &grid)
            .into_iter()
            .filter(|s| !s.occluded && s.slot_size() == ItemSlotSize::ONE_BY_ONE)
            .collect();
        assert!(one_by_one.len() >= 2, "need >= 2 1x1 slots");

        let stale_perfect_chaos = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "perfect-chaos-orb".to_owned(),
            name: "Perfect Chaos Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: crop_rgba(&norm, one_by_one[0].rect).expect("crop slot 0"),
        })
        .expect("prepare stale chaos template")
        .with_icon_ambiguous(false);

        let solid_orb = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "solid-ritual-orb".to_owned(),
            name: "Solid Ritual Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: crop_rgba(&norm, one_by_one[1].rect).expect("crop slot 1"),
        })
        .expect("prepare solid template");

        let s1 = ItemSlotSize::ONE_BY_ONE;
        let icons = vec![
            catalog_entry(
                "perfect-chaos-orb",
                "Perfect Chaos Orb",
                s1,
                "https://assets.poe.ninja/chaos.webp",
            ),
            catalog_entry(
                "solid-ritual-orb",
                "Solid Ritual Orb",
                s1,
                "https://assets.poe.ninja/solid.webp",
            ),
        ];
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for (id, name, price) in [
            ("perfect-chaos-orb", "Perfect Chaos Orb", 398.0),
            ("solid-ritual-orb", "Solid Ritual Orb", 30.0),
        ] {
            quotes.insert(
                id.to_owned(),
                mock_quote(price, 1000.0, PriceConfidence::Solid),
            );
            names.insert(id.to_owned(), name.to_owned());
        }
        let book = LivePriceBook::new("TestLeague", now_unix_secs(), 1000.0, quotes, names, icons)
            .with_scout_available(true);
        assert!(book.is_icon_ambiguous("perfect-chaos-orb"));
        assert!(!book.is_icon_ambiguous("solid-ritual-orb"));

        let annotations =
            RitualModule::with_templates(vec![stale_perfect_chaos, solid_orb], true, 0.0)
                .analyze(&frame, &book);

        let blocked = annotations
            .iter()
            .find(|a| {
                a.tooltip_lines
                    .iter()
                    .any(|l| l.contains("Shared icon art (Perfect Chaos Orb)"))
            })
            .expect("expected live ambiguity check to emit `?`");
        assert_eq!(blocked.badge_text, "?");
        assert_eq!(blocked.confidence, PriceConfidence::Unknown);
        assert_eq!(blocked.highlight_rank, None);
        assert!(!annotations.iter().any(|a| a.badge_text.contains("398")));

        let best: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(best.len(), 1);
        assert!(
            best[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("Solid Ritual Orb"))
        );
    }

    #[test]
    fn ritual_medium_visual_confidence_downgraded_and_excluded_from_best() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_, norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let one_by_one: Vec<_> = detect_occupied_slots(&norm, &grid)
            .into_iter()
            .filter(|s| !s.occluded && s.slot_size() == ItemSlotSize::ONE_BY_ONE)
            .collect();
        assert!(one_by_one.len() >= 2, "need >= 2 1x1 slots");

        let crop_med_orig = crop_rgba(&norm, one_by_one[0].rect).expect("crop medium slot");
        let crop_high = crop_rgba(&norm, one_by_one[1].rect).expect("crop high slot");

        let (w, h) = (crop_med_orig.width as usize, crop_med_orig.height as usize);
        let mut degraded_rgba = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let src = (y * w + x) * 4;
                let dst = src;
                let band = if (y / 9) % 2 == 0 { 35u8 } else { 0u8 };
                degraded_rgba[dst] = crop_med_orig.rgba[src]
                    .saturating_add(36)
                    .saturating_add(band);
                degraded_rgba[dst + 1] = crop_med_orig.rgba[src + 1]
                    .saturating_sub(24)
                    .saturating_add(band);
                degraded_rgba[dst + 2] = crop_med_orig.rgba[src + 2]
                    .saturating_add(36)
                    .saturating_add(band / 2);
                degraded_rgba[dst + 3] = crop_med_orig.rgba[src + 3];
            }
        }

        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "medium-match-item".to_owned(),
                name: "Expensive Medium Match".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: FrameSnapshot {
                    width: crop_med_orig.width,
                    height: crop_med_orig.height,
                    rgba: degraded_rgba,
                },
            })
            .expect("prepare medium template"),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "high-match-item".to_owned(),
                name: "Clean High Match".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: crop_high,
            })
            .expect("prepare high template"),
        ];

        let direct = match_slot_icon(
            &crop_med_orig,
            ItemSlotSize::ONE_BY_ONE,
            &templates,
            &IconMatchConfig::default(),
        )
        .expect("degraded template must match in Medium band");
        assert_eq!(direct.canonical_id, "medium-match-item");
        assert_eq!(direct.visual_confidence, VisualConfidence::Medium);

        let book = build_test_book(
            &[
                (
                    "medium-match-item",
                    "Expensive Medium Match",
                    200.0,
                    PriceConfidence::Solid,
                ),
                (
                    "high-match-item",
                    "Clean High Match",
                    30.0,
                    PriceConfidence::Solid,
                ),
            ],
            1000.0,
        );
        let annotations = RitualModule::with_templates(templates, true, 0.0).analyze(&frame, &book);

        let med_ann = annotations
            .iter()
            .find(|a| {
                a.tooltip_lines
                    .iter()
                    .any(|l| l.contains("Expensive Medium Match"))
            })
            .expect("expected priced Medium match annotation");
        assert_eq!(med_ann.confidence, PriceConfidence::LowVol);
        assert_eq!(med_ann.highlight_rank, None);
        assert!(med_ann.badge_text.starts_with('~'));

        let best: Vec<_> = annotations
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(best.len(), 1);
        assert!(
            best[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("Clean High Match"))
        );
        assert_eq!(best[0].confidence, PriceConfidence::Solid);
    }

    #[test]
    fn ritual_independent_negative_test_rejects_real_mismatched_icons() {
        let ritual_frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let expedition_frame =
            load_image_snapshot(&fixture_path("en/expedition_runeshape_sample.jpg"));
        let (_, ritual_norm) = normalize_to_1440(&ritual_frame);
        let (_, exp_norm) = normalize_to_1440(&expedition_frame);

        let mismatched_specs = [
            (
                "wrong-1x1-a",
                "Wrong 1x1 A",
                ItemSlotSize::ONE_BY_ONE,
                (420, 420, 70, 70),
            ),
            (
                "wrong-1x1-b",
                "Wrong 1x1 B",
                ItemSlotSize::ONE_BY_ONE,
                (920, 620, 70, 70),
            ),
            (
                "wrong-2x3",
                "Wrong 2x3",
                ItemSlotSize { cols: 2, rows: 3 },
                (520, 500, 140, 210),
            ),
            (
                "wrong-2x4",
                "Wrong 2x4",
                ItemSlotSize { cols: 2, rows: 4 },
                (680, 460, 140, 280),
            ),
        ];
        let mut templates = Vec::new();
        let mut book_items = Vec::new();
        for (id, name, slot_size, (x, y, width, height)) in mismatched_specs {
            let crop = crop_rgba(
                &exp_norm,
                Rect {
                    x,
                    y,
                    width,
                    height,
                },
            )
            .expect("crop expedition sample");
            if let Some(prep) = PreparedIcon::prepare(&IconTemplate {
                canonical_id: id.to_owned(),
                name: name.to_owned(),
                slot_size,
                image: crop,
            }) {
                templates.push(prep);
                book_items.push((id, name, 250.0, PriceConfidence::Solid));
            }
        }
        assert!(templates.len() >= 3);

        let book = build_test_book(&book_items, 1000.0);
        let annotations =
            RitualModule::with_templates(templates, true, 0.0).analyze(&ritual_frame, &book);

        assert_eq!(annotations.len(), 8);
        assert_eq!(
            annotations.iter().filter(|a| a.badge_text == "?").count(),
            8
        );
        assert!(annotations.iter().all(|a| a.highlight_rank.is_none()));
        assert!(
            !annotations
                .iter()
                .any(|a| a.badge_text.starts_with("Ritual:"))
        );

        let grid = locate_ritual_grid(&ritual_norm).expect("grid");
        let slots = detect_occupied_slots(&ritual_norm, &grid);
        let cfg = IconMatchConfig::default();
        for (cols, rows) in [(2u8, 3u8), (2, 4)] {
            let slot_size = ItemSlotSize { cols, rows };
            let crops: Vec<_> = slots
                .iter()
                .filter(|s| !s.occluded && s.slot_size() == slot_size)
                .map(|s| crop_rgba(&ritual_norm, s.rect).expect("crop slot"))
                .collect();
            assert_eq!(crops.len(), 2);
            let prep = |id: &str, img: &FrameSnapshot| {
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: id.to_owned(),
                    name: id.to_owned(),
                    slot_size,
                    image: img.clone(),
                })
                .expect("prepare slot template")
            };
            assert!(match_slot_icon(&crops[0], slot_size, &[prep("b", &crops[1])], &cfg).is_none());
            assert!(match_slot_icon(&crops[1], slot_size, &[prep("a", &crops[0])], &cfg).is_none());
        }
    }

    #[test]
    fn ritual_2x3_plus_2x1_above_merges_into_matched_2x4_bow_on_bow_fixture() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_bow_sample.jpg"));
        let (view, norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid on bow sample");
        let slots = detect_occupied_slots(&norm, &grid);

        let (bow_body, top_rect, top_slot_count) = slots
            .iter()
            .filter(|s| !s.occluded && s.cols == 2 && s.rows == 3 && s.row > 0)
            .find_map(|body| {
                let top_row = body.row - 1;
                if let Some(single) = slots.iter().find(|s| {
                    !s.occluded
                        && s.col == body.col
                        && s.row == top_row
                        && s.cols == 2
                        && s.rows == 1
                }) {
                    return Some((*body, single.rect, 1usize));
                }
                let left = slots.iter().find(|s| {
                    !s.occluded
                        && s.col == body.col
                        && s.row == top_row
                        && s.cols == 1
                        && s.rows == 1
                })?;
                let right = slots.iter().find(|s| {
                    !s.occluded
                        && s.col == body.col + 1
                        && s.row == top_row
                        && s.cols == 1
                        && s.rows == 1
                })?;
                Some((*body, super::rect_union(left.rect, right.rect), 2usize))
            })
            .unwrap_or_else(|| {
                panic!(
                    "expected 2x3 slot directly below 2x1 (or two 1x1) strip on bow fixture; slots={slots:?}"
                )
            });

        let merged_rect = super::rect_union(bow_body.rect, top_rect);
        let bow_crop = crop_rgba(&norm, merged_rect).expect("crop merged 2x4 bow");
        let bow_template = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "widowhail".to_owned(),
            name: "Widowhail".to_owned(),
            slot_size: ItemSlotSize { cols: 2, rows: 4 },
            image: bow_crop,
        })
        .expect("prepare 2x4 bow template");

        let book = build_test_book(
            &[("widowhail", "Widowhail", 120.0, PriceConfidence::Solid)],
            265.0,
        );

        let without_template = RitualModule::default().analyze(&frame, &book);
        let with_template =
            RitualModule::with_templates(vec![bow_template], true, 0.0).analyze(&frame, &book);

        assert_eq!(
            with_template.len() + top_slot_count,
            without_template.len(),
            "expected strip ({top_slot_count} slot(s)) + 2x3 to merge into 1 2x4 bow annotation: with={with_template:?}"
        );
        let bow_ann = with_template
            .iter()
            .find(|a| a.tooltip_lines.iter().any(|l| l.contains("Widowhail")))
            .expect("expected matched 2x4 Widowhail bow annotation");
        assert_eq!(bow_ann.rect, view.to_client_rect(merged_rect));
        assert_eq!(bow_ann.badge_text, "★ 120 Ex");
        assert_eq!(bow_ann.highlight_rank, Some(1));
        assert_eq!(bow_ann.confidence, PriceConfidence::Solid);
    }

    #[test]
    fn ritual_2x3_plus_two_1x1_above_merges_into_matched_2x4_bow() {
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_, mut norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let orig_slots = detect_occupied_slots(&norm, &grid);

        // Take a real 2x4 slot crop and paint it into an empty 2x4 region `(6..8, 4..8)`, then
        // draw crisp 1px dark gridlines separating `(6,4)` + `(7,4)` as two `1x1` cells above
        // the `(6..8, 5..8)` `2x3` body — reproducing the exact bow tip seam split.
        let src_2x4 = orig_slots
            .iter()
            .find(|s| !s.occluded && s.cols == 2 && s.rows == 4)
            .expect("source 2x4 slot in ritual_favours_sample.jpg");
        let src_crop = crop_rgba(&norm, src_2x4.rect).expect("crop source 2x4");

        let dst_rect = grid.span_rect(6, 4, 2, 4);
        let stride = (norm.width as usize) * 4;
        let copy_w = src_crop.width.min(dst_rect.width) as usize;
        let copy_h = src_crop.height.min(dst_rect.height) as usize;
        for row_y in 0..copy_h {
            for col_x in 0..copy_w {
                let s_off = (row_y * src_crop.width as usize + col_x) * 4;
                let d_off =
                    (dst_rect.y as usize + row_y) * stride + (dst_rect.x as usize + col_x) * 4;
                norm.rgba[d_off..d_off + 4].copy_from_slice(&src_crop.rgba[s_off..s_off + 4]);
            }
        }
        // Carve horizontal separator below row 4 and vertical separator between col 6 and col 7 in row 4.
        let top_left = grid.cell_rect(6, 4);
        let sep_y = top_left.y + top_left.height;
        for y in sep_y.saturating_sub(1)..=(sep_y + 1) {
            for x in dst_rect.x..(dst_rect.x + dst_rect.width) {
                let off = y as usize * stride + x as usize * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[6, 6, 8, 255]);
            }
        }
        let sep_x = top_left.x + top_left.width;
        for y in top_left.y..(top_left.y + top_left.height) {
            for x in sep_x.saturating_sub(1)..=(sep_x + 1) {
                let off = y as usize * stride + x as usize * 4;
                norm.rgba[off..off + 4].copy_from_slice(&[6, 6, 8, 255]);
            }
        }

        let detected = detect_occupied_slots(&norm, &grid);
        assert!(
            detected.iter().any(|s| !s.occluded
                && s.col == 6
                && s.row == 5
                && s.cols == 2
                && s.rows == 3)
                && detected.iter().any(|s| !s.occluded
                    && s.col == 6
                    && s.row == 4
                    && s.cols == 1
                    && s.rows == 1)
                && detected.iter().any(|s| !s.occluded
                    && s.col == 7
                    && s.row == 4
                    && s.cols == 1
                    && s.rows == 1),
            "expected split 2x3 + two 1x1 above at (6..8, 4..8), got {detected:?}"
        );

        let bow_template = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "split-bow-2x4".to_owned(),
            name: "Split Bow 2x4".to_owned(),
            slot_size: ItemSlotSize { cols: 2, rows: 4 },
            image: crop_rgba(&norm, dst_rect).expect("crop split 2x4"),
        })
        .expect("prepare 2x4 bow template");
        let book = build_test_book(
            &[(
                "split-bow-2x4",
                "Split Bow 2x4",
                180.0,
                PriceConfidence::Solid,
            )],
            265.0,
        );

        let without_template = RitualModule::default().analyze(&norm, &book);
        let with_template =
            RitualModule::with_templates(vec![bow_template], true, 0.0).analyze(&norm, &book);

        // Consuming 3 constituent slots (2x3 + two 1x1) into 1 merged 2x4 reduces total count by 2.
        assert_eq!(
            with_template.len() + 2,
            without_template.len(),
            "expected 3 split slots to merge into 1 2x4 bow annotation: with={with_template:?}"
        );
        let bow_ann = with_template
            .iter()
            .find(|a| {
                a.rect == dst_rect && a.tooltip_lines.iter().any(|l| l.contains("Split Bow 2x4"))
            })
            .expect("expected merged 2x4 bow annotation at dst_rect");
        assert_eq!(bow_ann.badge_text, "★ 180 Ex");
        assert_eq!(bow_ann.highlight_rank, Some(1));
        assert_eq!(bow_ann.confidence, PriceConfidence::Solid);
    }
}

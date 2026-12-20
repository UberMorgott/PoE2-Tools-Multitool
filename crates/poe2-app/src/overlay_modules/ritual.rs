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
    IconMatch, IconMatchConfig, IconTemplate, PreparedIcon, PreparedIconBank, RITUAL_GRID_COLS,
    RITUAL_GRID_ROWS, VisualConfidence, analyze_ritual_grid, locate_ritual_grid,
    segment_and_match_ritual_slots_with_analysis, segment_and_match_ritual_slots_with_bank,
};
use poe2_vision::stash::resolve_tiered_1x1_match;
use poe2_vision::win_ocr::{StackOcrReading, StackRead, read_stack_count_detailed};

use crate::overlay_modules::{
    OverlayModule, OverlayScanConfig, build_legend_annotation, decorate_price_badge,
    decorate_quote_badge, format_price_badge, resolve_diverging_range_ex,
};

/// Minimum stack-digit OCR confidence required before [`StackRead::Known`] enforces `1x1`-only DP.
const MIN_STACK_OCR_CONFIDENCE: f32 = 0.72;

#[inline]
fn gate_stack_reading(reading: &StackOcrReading) -> StackRead {
    match reading.status {
        StackRead::Known(_) if reading.confidence < MIN_STACK_OCR_CONFIDENCE => {
            StackRead::Uncertain
        }
        other => other,
    }
}

/// Prepared Ritual icon templates plus sibling-name metadata for shared-art icons.
#[derive(Debug, Clone)]
pub struct RitualIconBank {
    pub templates: Vec<PreparedIcon>,
    /// Maps `canonical_id` -> sorted display names of distinct items sharing identical icon art.
    pub shared_icon_names: HashMap<String, Vec<String>>,
    /// `true` iff every `1x1` non-unique market `omen-of-*` icon is loaded into `templates`.
    /// Defaults to `true` for standalone test banks; set explicitly by `overlay_runtime`.
    pub omens_complete: bool,
}

impl Default for RitualIconBank {
    fn default() -> Self {
        Self {
            templates: Vec::new(),
            shared_icon_names: HashMap::new(),
            omens_complete: true,
        }
    }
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
                omens_complete: true,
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
    #[must_use]
    pub fn analyze_with_config(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        icon_bank: &RitualIconBank,
        cfg: OverlayScanConfig,
    ) -> (Vec<OverlayAnnotation>, Option<Rect>) {
        self.analyze_impl(
            frame,
            prices,
            &icon_bank.templates,
            None,
            &icon_bank.shared_icon_names,
            icon_bank.omens_complete,
            cfg,
        )
    }

    /// Analyzes a single-shot frame against a pre-indexed [`PreparedIconBank`] snapshot so the
    /// Omen doppelgänger index is never rebuilt per scan.
    #[must_use]
    pub fn analyze_with_prepared_bank(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        bank: &PreparedIconBank,
        shared_icon_names: &HashMap<String, Vec<String>>,
        cfg: OverlayScanConfig,
    ) -> (Vec<OverlayAnnotation>, Option<Rect>) {
        self.analyze_impl(
            frame,
            prices,
            bank.templates(),
            Some(bank),
            shared_icon_names,
            bank.omens_complete(),
            cfg,
        )
    }

    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    fn analyze_impl(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        templates: &[PreparedIcon],
        preindexed_bank: Option<&PreparedIconBank>,
        shared_icon_names: &HashMap<String, Vec<String>>,
        omens_complete: bool,
        cfg: OverlayScanConfig,
    ) -> (Vec<OverlayAnnotation>, Option<Rect>) {
        if !frame.is_valid() || frame.width < 320 || frame.height < 240 {
            return (Vec::new(), None);
        }

        let (view, norm) = normalize_to_1440(frame);
        let Some(grid) = locate_ritual_grid(&norm) else {
            return (Vec::new(), None);
        };

        let analysis = analyze_ritual_grid(&norm, &grid);
        if !analysis.has_occupied_cells() {
            return (Vec::new(), None);
        }

        // Read stack counts from the original-resolution frame (avoiding norm_1440 subpixel phase
        // drops on thin `"1"` digits) only on occupied non-occluded cells so `StackRead::Known(_)`
        // enforces `1x1` tiling inside the profile DP without wasting OCR on empty cells.
        let mut cell_stacks =
            [[StackRead::NoDigits; RITUAL_GRID_ROWS as usize]; RITUAL_GRID_COLS as usize];
        for r in 0..RITUAL_GRID_ROWS {
            for c in 0..RITUAL_GRID_COLS {
                let cu = usize::from(c);
                let ru = usize::from(r);
                if analysis.occupied[cu][ru]
                    && !analysis.occluded[cu][ru]
                    && let Some(crop) = crop_rgba(frame, view.to_client_rect(grid.cell_rect(c, r)))
                {
                    let reading = read_stack_count_detailed(&crop.rgba, crop.width, crop.height);
                    cell_stacks[cu][ru] = gate_stack_reading(&reading);
                }
            }
        }

        let tiled_slots = if let Some(bank) = preindexed_bank {
            segment_and_match_ritual_slots_with_bank(
                &norm,
                &grid,
                &analysis,
                bank,
                &self.match_config,
                &cell_stacks,
            )
        } else {
            segment_and_match_ritual_slots_with_analysis(
                &norm,
                &grid,
                &analysis,
                templates,
                &self.match_config,
                &cell_stacks,
            )
        };

        let mut acc = RitualScanAccumulator {
            prices,
            templates,
            shared_icon_names,
            omens_complete,
            cfg,
            div_rate: prices.divine_rate_ex(),
            chaos_rate: prices.chaos_rate_ex(),
            annotations: Vec::with_capacity(tiled_slots.len() + 1),
            best_known: None,
        };

        for tiled in tiled_slots {
            let client_rect = view.to_client_rect(tiled.slot.rect);
            let slot_size = tiled.slot.slot_size();
            let mut icon_match = tiled.icon_match;
            let mut tier_resolved = false;
            if slot_size == ItemSlotSize::ONE_BY_ONE
                && tiled.ambiguous_omen_ids.is_empty()
                && let Some(ref m) = icon_match
                && (m.icon_ambiguous || prices.is_icon_ambiguous(&m.canonical_id))
                && let Some(orig_crop) = crop_rgba(frame, client_rect)
                && let Some(resolved) = resolve_tiered_1x1_match(
                    &orig_crop,
                    m,
                    templates,
                    self.match_config.one_by_one.high_score,
                    self.match_config.one_by_one.high_runner_up_margin,
                )
            {
                icon_match = Some(IconMatch {
                    canonical_id: resolved.canonical_id.clone(),
                    name: resolved.name.clone(),
                    score: m.score,
                    runner_up_margin: m.runner_up_margin,
                    effective_margin: m.effective_margin,
                    visual_confidence: VisualConfidence::High,
                    icon_ambiguous: false,
                });
                tier_resolved = true;
            }
            acc.emit_slot_with_tier(
                client_rect,
                slot_size,
                tiled.stack,
                icon_match,
                &tiled.ambiguous_omen_ids,
                tier_resolved,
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

struct RitualScanAccumulator<'a> {
    prices: &'a dyn PriceBook,
    templates: &'a [PreparedIcon],
    shared_icon_names: &'a HashMap<String, Vec<String>>,
    omens_complete: bool,
    cfg: OverlayScanConfig,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
    annotations: Vec<OverlayAnnotation>,
    best_known: Option<(usize, f64, String, PriceConfidence)>,
}

/// Minimum high-value Exalted threshold to emit an incomplete-quote ambiguous Omen warning badge.
const AMBIGUOUS_OMEN_WARNING_MIN_EX: f64 = 30.0;

impl RitualScanAccumulator<'_> {
    fn format_single_bound(&self, bound_ex: f64) -> String {
        format_price_badge(
            bound_ex,
            bound_ex,
            1,
            self.cfg.display_currency,
            self.div_rate,
            self.chaos_rate,
            false,
        )
    }

    #[allow(clippy::too_many_lines)]
    fn emit_ambiguous_omen_slot(
        &mut self,
        client_rect: Rect,
        stack_read: StackRead,
        ambiguous_omen_ids: &[String],
    ) {
        let stack_uncertain = stack_read == StackRead::Uncertain;
        let stack_size = match stack_read {
            StackRead::Known(n) => n,
            StackRead::NoDigits | StackRead::Uncertain => 1,
        };
        let scale = if stack_uncertain {
            1.0
        } else {
            f64::from(stack_size)
        };

        let mut min_ex = f64::INFINITY;
        let mut max_ex = 0.0f64;
        let mut known_count = 0usize;
        let mut incomplete = false;
        let mut candidate_names = Vec::with_capacity(ambiguous_omen_ids.len());

        for cid in ambiguous_omen_ids {
            let display_name = self
                .templates
                .iter()
                .find(|t| t.canonical_id == *cid)
                .map_or(cid.as_str(), |t| t.name.as_str());
            candidate_names.push(display_name.to_owned());

            if self.prices.is_icon_ambiguous(cid) {
                incomplete = true;
                continue;
            }
            let Some(quote) = self
                .prices
                .lookup(cid)
                .or_else(|| self.prices.lookup(display_name))
            else {
                incomplete = true;
                continue;
            };
            match quote.confidence {
                PriceConfidence::Solid | PriceConfidence::LowVol => {
                    if quote.chaos_or_exalt_value.is_finite() && quote.chaos_or_exalt_value > 0.0 {
                        let val = quote.chaos_or_exalt_value * scale;
                        min_ex = min_ex.min(val);
                        max_ex = max_ex.max(val);
                        known_count += 1;
                    } else {
                        incomplete = true;
                    }
                }
                PriceConfidence::Suspect => {
                    // Never trust a Suspect midpoint as a solid bound; accept only an explicit
                    // conservative diverging `[min, max]` range from the quote.
                    if let Some((lo, hi)) =
                        resolve_diverging_range_ex(quote.diverging_range_ex, quote.note.as_deref())
                    {
                        min_ex = min_ex.min(lo * scale);
                        max_ex = max_ex.max(hi * scale);
                        known_count += 1;
                    } else {
                        incomplete = true;
                    }
                }
                PriceConfidence::Unknown => {
                    incomplete = true;
                }
            }
        }

        let suffix = if stack_uncertain { "×?" } else { "" };

        if incomplete {
            if known_count > 0
                && max_ex >= AMBIGUOUS_OMEN_WARNING_MIN_EX
                && max_ex >= self.cfg.min_display_ex
            {
                let max_str = self.format_single_bound(max_ex);
                let badge_text = format!("⚠ ?\n\u{2013}{max_str}{suffix}");
                let mut tooltip_lines = vec![
                    format!("Ambiguous Omen: {}", candidate_names.join(" / ")),
                    format!("Up to {max_str} (incomplete quotes)"),
                ];
                if stack_uncertain {
                    tooltip_lines.push("Stack count unreadable".to_owned());
                }
                self.annotations.push(OverlayAnnotation {
                    rect: client_rect,
                    badge_text,
                    highlight_rank: None,
                    confidence: PriceConfidence::Suspect,
                    tooltip_lines,
                    is_slot: true,
                });
                return;
            }
        } else if known_count > 0 && min_ex.is_finite() && max_ex >= self.cfg.min_display_ex {
            let min_str = self.format_single_bound(min_ex);
            let max_str = self.format_single_bound(max_ex);
            let badge_text = format!("⚠ {min_str}\n\u{2013}{max_str}{suffix}");
            let mut tooltip_lines = vec![
                format!("Ambiguous Omen: {}", candidate_names.join(" / ")),
                format!("Range: {min_str} \u{2013} {max_str}"),
            ];
            if stack_uncertain {
                tooltip_lines.push("Stack count unreadable".to_owned());
            }
            self.annotations.push(OverlayAnnotation {
                rect: client_rect,
                badge_text,
                highlight_rank: None,
                confidence: PriceConfidence::Suspect,
                tooltip_lines,
                is_slot: true,
            });
            return;
        }

        if self.cfg.show_unknown_badges {
            self.annotations.push(OverlayAnnotation {
                rect: client_rect,
                badge_text: "?".to_owned(),
                highlight_rank: None,
                confidence: PriceConfidence::Unknown,
                tooltip_lines: vec![format!("Ambiguous Omen: {}", candidate_names.join(" / "))],
                is_slot: true,
            });
        }
    }

    fn emit_incomplete_omen_cache_warning(&mut self, client_rect: Rect, matched_label: &str) {
        self.annotations.push(OverlayAnnotation {
            rect: client_rect,
            badge_text: "⚠ ?".to_owned(),
            highlight_rank: None,
            confidence: PriceConfidence::Suspect,
            tooltip_lines: vec![
                format!("Omen candidate ({matched_label})"),
                "Omen icon cache is still loading — hiding single-Omen price to prevent misidentification"
                    .to_owned(),
            ],
            is_slot: true,
        });
    }

    #[cfg(test)]
    fn emit_slot(
        &mut self,
        client_rect: Rect,
        slot_size: ItemSlotSize,
        stack_read: StackRead,
        matched: Option<IconMatch>,
        ambiguous_omen_ids: &[String],
    ) {
        self.emit_slot_with_tier(
            client_rect,
            slot_size,
            stack_read,
            matched,
            ambiguous_omen_ids,
            false,
        );
    }

    #[allow(clippy::too_many_lines)]
    fn emit_slot_with_tier(
        &mut self,
        client_rect: Rect,
        slot_size: ItemSlotSize,
        stack_read: StackRead,
        matched: Option<IconMatch>,
        ambiguous_omen_ids: &[String],
        tier_resolved: bool,
    ) {
        if !ambiguous_omen_ids.is_empty() {
            if !self.omens_complete {
                self.emit_incomplete_omen_cache_warning(
                    client_rect,
                    &ambiguous_omen_ids.join(" / "),
                );
                return;
            }
            self.emit_ambiguous_omen_slot(client_rect, stack_read, ambiguous_omen_ids);
            return;
        }
        let stack_uncertain = stack_read == StackRead::Uncertain;
        let stack_size = match stack_read {
            StackRead::Known(n) => n,
            StackRead::NoDigits | StackRead::Uncertain => 1,
        };

        // Guard against partial Omen icon cache: if any market Omen template is not loaded yet,
        // an unloaded high-value Omen (e.g. Sinistral Erasure) can false-match a cheap loaded Omen.
        if !self.omens_complete
            && slot_size == ItemSlotSize::ONE_BY_ONE
            && let Some(icon) = &matched
            && icon.canonical_id.starts_with("omen-of-")
            && !self
                .templates
                .iter()
                .any(|t| t.canonical_id == icon.canonical_id && t.is_unique)
        {
            self.emit_incomplete_omen_cache_warning(client_rect, &icon.name);
            return;
        }

        if !tier_resolved
            && let Some(icon) = &matched
            && (icon.icon_ambiguous || self.prices.is_icon_ambiguous(&icon.canonical_id))
        {
            if self.cfg.show_unknown_badges {
                let detail = self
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
                    is_slot: true,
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
            let mut badge_text = decorate_quote_badge(
                &raw_price,
                effective_confidence,
                quote.diverging_range_ex,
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
                is_slot: true,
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
                is_slot: true,
            });
        }
    }
}

/// Decodes cached PNG and WebP icon files into [`PreparedIcon`] templates ready for
/// [`poe2_vision::ritual::segment_and_match_ritual_slots`].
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
            let is_stackable = !entry.is_unique && entry.slot_size == ItemSlotSize::ONE_BY_ONE;
            prepared.push(
                icon.with_icon_ambiguous(entry.icon_ambiguous)
                    .with_is_unique(entry.is_unique)
                    .with_is_stackable(is_stackable),
            );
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
        IconMatch, IconMatchConfig, IconTemplate, PreparedIcon, VisualConfidence,
        analyze_ritual_grid, detect_occupied_slots, locate_ritual_grid, match_slot_icon,
        segment_and_match_ritual_slots_with_analysis,
    };
    use poe2_vision::win_ocr::{StackOcrReading, StackRead, read_stack_status};

    use super::{RitualIconBank, RitualModule, gate_stack_reading, prepare_icons_from_paths};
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
            diverging_range_ex: None,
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
    #[allow(clippy::too_many_lines)]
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
            omens_complete: true,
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
            omens_complete: true,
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

        let (bow_body, top_slot_count) = slots
            .iter()
            .filter(|s| !s.occluded && s.cols == 2 && s.rows == 3 && s.row > 0)
            .find_map(|body| {
                let top_row = body.row - 1;
                if slots.iter().any(|s| {
                    !s.occluded
                        && s.col == body.col
                        && s.row == top_row
                        && s.cols == 2
                        && s.rows == 1
                }) {
                    return Some((*body, 1usize));
                }
                let has_left = slots.iter().any(|s| {
                    !s.occluded
                        && s.col == body.col
                        && s.row == top_row
                        && s.cols == 1
                        && s.rows == 1
                });
                let has_right = slots.iter().any(|s| {
                    !s.occluded
                        && s.col == body.col + 1
                        && s.row == top_row
                        && s.cols == 1
                        && s.rows == 1
                });
                (has_left && has_right).then_some((*body, 2usize))
            })
            .unwrap_or_else(|| {
                panic!(
                    "expected 2x3 slot directly below 2x1 (or two 1x1) strip on bow fixture; slots={slots:?}"
                )
            });

        let merged_rect = grid.span_rect(bow_body.col, bow_body.row - 1, 2, 4);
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
    #[allow(clippy::too_many_lines)]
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
        assert!(
            bow_ann.badge_text == "180 Ex" || bow_ann.badge_text == "★ 180 Ex",
            "unexpected merged bow badge: {}",
            bow_ann.badge_text
        );
        assert_eq!(bow_ann.confidence, PriceConfidence::Solid);
        let best_picks: Vec<_> = with_template
            .iter()
            .filter(|a| a.highlight_rank == Some(1))
            .collect();
        assert_eq!(best_picks.len(), 1);
        assert_eq!(best_picks[0].badge_text, "★ 180 Ex");
        assert!(
            best_picks[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("Split Bow 2x4"))
        );
    }

    #[test]
    fn ritual_module_produces_non_overlapping_annotations_across_all_six_fixtures() {
        let fixtures = [
            "en/ritual_favours_sample.jpg",
            "en/ritual_favours_inventory_open_sample.jpg",
            "en/ritual_favours_full_col0_sample.jpg",
            "en/ritual_favours_bow_sample.jpg",
            "en/ritual_favours_blue_adjacent_1.jpg",
            "en/ritual_favours_blue_adjacent_2.jpg",
        ];
        let empty_book = build_test_book(&[], 265.0);
        let module = RitualModule::default();

        for fixture in fixtures {
            let frame = load_image_snapshot(&fixture_path(fixture));
            let (anns, grid_rect) = module.analyze_with_grid(&frame, &empty_book);
            assert!(grid_rect.is_some(), "{fixture}: expected detected grid");
            assert!(
                !anns.is_empty(),
                "{fixture}: expected non-empty slot annotations"
            );
            // Verify zero overlapping slot bounding boxes (ignoring 1px rounding borders).
            for (i, a) in anns.iter().enumerate() {
                for b in anns.iter().skip(i + 1) {
                    let overlap_x = (a.rect.x + a.rect.width)
                        .min(b.rect.x + b.rect.width)
                        .saturating_sub(a.rect.x.max(b.rect.x));
                    let overlap_y = (a.rect.y + a.rect.height)
                        .min(b.rect.y + b.rect.height)
                        .saturating_sub(a.rect.y.max(b.rect.y));
                    assert!(
                        overlap_x <= 2 || overlap_y <= 2,
                        "{fixture}: overlapping annotations {:?} and {:?}",
                        a.rect,
                        b.rect
                    );
                }
            }
        }
    }

    #[test]
    fn low_confidence_known_stack_downgrades_to_uncertain_and_allows_multi_cell_dp() {
        let low_conf = StackOcrReading {
            status: StackRead::Known(1),
            count: Some(1),
            raw_text: "1".to_owned(),
            is_approximate: false,
            confidence: 0.53,
        };
        let high_conf = StackOcrReading {
            status: StackRead::Known(1),
            count: Some(1),
            raw_text: "1".to_owned(),
            is_approximate: false,
            confidence: 0.78,
        };
        let no_digits = StackOcrReading {
            status: StackRead::NoDigits,
            count: None,
            raw_text: String::new(),
            is_approximate: false,
            confidence: 0.0,
        };

        assert_eq!(gate_stack_reading(&low_conf), StackRead::Uncertain);
        assert_eq!(gate_stack_reading(&high_conf), StackRead::Known(1));
        assert_eq!(gate_stack_reading(&no_digits), StackRead::NoDigits);

        // Verify a gated 0.53 Known(1) reading on a 2x3 item's top-left cell does NOT reject the 2x3 match.
        let frame = load_image_snapshot(&fixture_path("en/ritual_favours_sample.jpg"));
        let (_, norm) = normalize_to_1440(&frame);
        let grid = locate_ritual_grid(&norm).expect("locate ritual grid");
        let analysis = analyze_ritual_grid(&norm, &grid);

        let armour_rect = grid.span_rect(0, 0, 2, 3);
        let armour_tmpl = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "waveshaper-2x3".to_owned(),
            name: "Waveshaper 2x3".to_owned(),
            slot_size: ItemSlotSize { cols: 2, rows: 3 },
            image: crop_rgba(&norm, armour_rect).expect("crop 2x3 armour"),
        })
        .expect("prepare 2x3 template");

        let mut cell_stacks = [[StackRead::NoDigits; 10]; 12];
        cell_stacks[0][0] = gate_stack_reading(&low_conf);
        let tiled = segment_and_match_ritual_slots_with_analysis(
            &norm,
            &grid,
            &analysis,
            &[armour_tmpl],
            &IconMatchConfig::default(),
            &cell_stacks,
        );
        assert!(
            tiled.iter().any(|t| t.slot.col == 0
                && t.slot.row == 0
                && t.slot.cols == 2
                && t.slot.rows == 3
                && t.icon_match
                    .as_ref()
                    .is_some_and(|m| m.canonical_id == "waveshaper-2x3")),
            "low-confidence 0.53 Known(1) must downgrade to Uncertain and allow 2x3 match: {tiled:?}"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn ambiguous_omen_price_range_warning_badges_and_best_exclusion() {
        use super::RitualScanAccumulator;

        let slot_rect = Rect {
            x: 410,
            y: 355,
            width: 70,
            height: 70,
        };
        let other_rect = Rect {
            x: 480,
            y: 355,
            width: 70,
            height: 70,
        };
        let icon_bank = RitualIconBank::default();

        // 1. Mixed-unit wide spread: 0.6 Ex vs 2.8 Div (div_rate = 100 Ex), show_unknown_badges=false
        // -> must emit "⚠ 0.6 Ex\n–2.8 Div", Suspect confidence, highlight_rank None, excluded from best_known!
        let book_mixed = build_test_book(
            &[
                (
                    "omen-of-sinistral-exaltation",
                    "Omen of Sinistral Exaltation",
                    0.6,
                    PriceConfidence::Solid,
                ),
                (
                    "omen-of-sinistral-erasure",
                    "Omen of Sinistral Erasure",
                    280.0,
                    PriceConfidence::Solid,
                ),
                ("solid-orb", "Solid Orb", 40.0, PriceConfidence::Solid),
            ],
            100.0,
        );
        let cfg_hide_unknown = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges: false,
            show_legend: false,
            min_display_ex: 1.0,
        };
        let mut acc = RitualScanAccumulator {
            prices: &book_mixed,
            templates: &icon_bank.templates,
            shared_icon_names: &icon_bank.shared_icon_names,
            omens_complete: icon_bank.omens_complete,
            cfg: cfg_hide_unknown,
            div_rate: book_mixed.divine_rate_ex(),
            chaos_rate: book_mixed.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        let ambig_ids = vec![
            "omen-of-sinistral-erasure".to_owned(),
            "omen-of-sinistral-exaltation".to_owned(),
        ];
        acc.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            None,
            &ambig_ids,
        );
        acc.emit_slot(
            other_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            Some(IconMatch {
                canonical_id: "solid-orb".to_owned(),
                name: "Solid Orb".to_owned(),
                score: 0.92,
                runner_up_margin: 0.25,
                effective_margin: 0.25,
                visual_confidence: VisualConfidence::High,
                icon_ambiguous: false,
            }),
            &[],
        );
        assert_eq!(acc.annotations.len(), 2);
        assert_eq!(acc.annotations[0].badge_text, "⚠ 0.6 Ex\n\u{2013}2.8 Div");
        assert_eq!(acc.annotations[0].confidence, PriceConfidence::Suspect);
        assert_eq!(acc.annotations[0].highlight_rank, None);
        // best_known must be index 1 (Solid Orb, 40 Ex), NEVER the ambiguous 2.8 Div Omen!
        assert_eq!(acc.best_known.as_ref().map(|b| b.0), Some(1));

        // 2. Same-tier expensive Divine twins (3.2 Div vs 3.3 Div, ratio < 3.0, min_ex >= 30.0)
        // -> emits "⚠ 3.2 Div\n–3.3 Div" with Suspect confidence, never mislabeled or hidden.
        let book_same_tier = build_test_book(
            &[
                (
                    "omen-of-sinistral-annulment",
                    "Omen of Sinistral Annulment",
                    320.0,
                    PriceConfidence::Solid,
                ),
                (
                    "omen-of-sinistral-erasure",
                    "Omen of Sinistral Erasure",
                    330.0,
                    PriceConfidence::Solid,
                ),
            ],
            100.0,
        );
        let mut acc_same = RitualScanAccumulator {
            prices: &book_same_tier,
            templates: &icon_bank.templates,
            shared_icon_names: &icon_bank.shared_icon_names,
            omens_complete: icon_bank.omens_complete,
            cfg: cfg_hide_unknown,
            div_rate: book_same_tier.divine_rate_ex(),
            chaos_rate: book_same_tier.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_same.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            None,
            &[
                "omen-of-sinistral-annulment".to_owned(),
                "omen-of-sinistral-erasure".to_owned(),
            ],
        );
        assert_eq!(acc_same.annotations.len(), 1);
        assert_eq!(
            acc_same.annotations[0].badge_text,
            "⚠ 3.2 Div\n\u{2013}3.3 Div"
        );
        assert_eq!(acc_same.annotations[0].confidence, PriceConfidence::Suspect);
        assert!(acc_same.best_known.is_none());

        // 3. Cheap twins (< 30.0 Ex) with known quotes still show their explicit price range
        // instead of hiding behind "?", while twins with 0 known quotes fall back to "?" / hidden.
        let book_cheap = build_test_book(
            &[
                (
                    "omen-of-cheap-a",
                    "Omen Cheap A",
                    1.0,
                    PriceConfidence::Solid,
                ),
                (
                    "omen-of-cheap-b",
                    "Omen Cheap B",
                    8.0,
                    PriceConfidence::Solid,
                ),
            ],
            100.0,
        );
        let cfg_show_unknown = OverlayScanConfig {
            show_unknown_badges: true,
            ..cfg_hide_unknown
        };
        let mut acc_cheap_show = RitualScanAccumulator {
            prices: &book_cheap,
            templates: &icon_bank.templates,
            shared_icon_names: &icon_bank.shared_icon_names,
            omens_complete: icon_bank.omens_complete,
            cfg: cfg_show_unknown,
            div_rate: book_cheap.divine_rate_ex(),
            chaos_rate: book_cheap.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_cheap_show.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            None,
            &["omen-of-cheap-a".to_owned(), "omen-of-cheap-b".to_owned()],
        );
        assert_eq!(acc_cheap_show.annotations.len(), 1);
        assert_eq!(
            acc_cheap_show.annotations[0].badge_text,
            "⚠ 1 Ex\n\u{2013}8 Ex"
        );
        assert_eq!(
            acc_cheap_show.annotations[0].confidence,
            PriceConfidence::Suspect
        );

        let mut acc_unpriced_show = RitualScanAccumulator {
            prices: &book_cheap,
            templates: &icon_bank.templates,
            shared_icon_names: &icon_bank.shared_icon_names,
            omens_complete: icon_bank.omens_complete,
            cfg: cfg_show_unknown,
            div_rate: book_cheap.divine_rate_ex(),
            chaos_rate: book_cheap.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_unpriced_show.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            None,
            &[
                "omen-of-unpriced-a".to_owned(),
                "omen-of-unpriced-b".to_owned(),
            ],
        );
        assert_eq!(acc_unpriced_show.annotations.len(), 1);
        assert_eq!(acc_unpriced_show.annotations[0].badge_text, "?");
        assert_eq!(
            acc_unpriced_show.annotations[0].confidence,
            PriceConfidence::Unknown
        );

        let mut acc_unpriced_hide = RitualScanAccumulator {
            prices: &book_cheap,
            templates: &icon_bank.templates,
            shared_icon_names: &icon_bank.shared_icon_names,
            omens_complete: icon_bank.omens_complete,
            cfg: cfg_hide_unknown,
            div_rate: book_cheap.divine_rate_ex(),
            chaos_rate: book_cheap.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_unpriced_hide.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            None,
            &[
                "omen-of-unpriced-a".to_owned(),
                "omen-of-unpriced-b".to_owned(),
            ],
        );
        assert_eq!(acc_unpriced_hide.annotations.len(), 0);

        // 4. Incomplete-quote high-value twin (one missing / one Suspect without range + one 2.8 Div Solid)
        // -> emits "⚠ ?\n–2.8 Div" instead of hiding, and NEVER trusts Suspect midpoint without range!
        let book_incomplete = build_test_book(
            &[
                (
                    "omen-of-erasure",
                    "Omen of Erasure",
                    280.0,
                    PriceConfidence::Solid,
                ),
                (
                    "omen-of-suspect-no-range",
                    "Omen Suspect",
                    500.0,
                    PriceConfidence::Suspect,
                ),
                ("omen-of-cheap", "Omen Cheap", 1.0, PriceConfidence::Solid),
            ],
            100.0,
        );
        let mut acc_inc = RitualScanAccumulator {
            prices: &book_incomplete,
            templates: &icon_bank.templates,
            shared_icon_names: &icon_bank.shared_icon_names,
            omens_complete: icon_bank.omens_complete,
            cfg: cfg_hide_unknown,
            div_rate: book_incomplete.divine_rate_ex(),
            chaos_rate: book_incomplete.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_inc.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::Uncertain,
            None,
            &[
                "omen-of-erasure".to_owned(),
                "omen-of-missing-quote".to_owned(),
            ],
        );
        assert_eq!(acc_inc.annotations.len(), 1);
        assert_eq!(acc_inc.annotations[0].badge_text, "⚠ ?\n\u{2013}2.8 Div×?");
        assert_eq!(acc_inc.annotations[0].confidence, PriceConfidence::Suspect);

        // Suspect quote without a diverging range must NOT trigger a 500 Ex warning via its midpoint.
        let mut acc_suspect_mid = RitualScanAccumulator {
            prices: &book_incomplete,
            templates: &icon_bank.templates,
            shared_icon_names: &icon_bank.shared_icon_names,
            omens_complete: icon_bank.omens_complete,
            cfg: cfg_show_unknown,
            div_rate: book_incomplete.divine_rate_ex(),
            chaos_rate: book_incomplete.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_suspect_mid.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            None,
            &[
                "omen-of-cheap".to_owned(),
                "omen-of-suspect-no-range".to_owned(),
            ],
        );
        assert_eq!(acc_suspect_mid.annotations.len(), 1);
        assert_eq!(acc_suspect_mid.annotations[0].badge_text, "?");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn partial_omen_cache_guards_single_omen_match_and_allows_when_complete() {
        use super::RitualScanAccumulator;

        let slot_rect = Rect {
            x: 410,
            y: 355,
            width: 70,
            height: 70,
        };
        let other_rect = Rect {
            x: 480,
            y: 355,
            width: 70,
            height: 70,
        };
        let book = build_test_book(
            &[
                (
                    "omen-of-resurgence",
                    "Omen of Resurgence",
                    5.48,
                    PriceConfidence::Solid,
                ),
                ("divine", "Divine Orb", 150.0, PriceConfidence::Solid),
            ],
            150.0,
        );
        let resurgence_match = IconMatch {
            canonical_id: "omen-of-resurgence".to_owned(),
            name: "Omen of Resurgence".to_owned(),
            score: 0.910,
            runner_up_margin: 0.104,
            effective_margin: 0.104,
            visual_confidence: VisualConfidence::High,
            icon_ambiguous: false,
        };
        let divine_match = IconMatch {
            canonical_id: "divine".to_owned(),
            name: "Divine Orb".to_owned(),
            score: 0.94,
            runner_up_margin: 0.20,
            effective_margin: 0.20,
            visual_confidence: VisualConfidence::High,
            icon_ambiguous: false,
        };
        let cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges: false,
            show_legend: false,
            min_display_ex: 1.0,
        };

        // 1. With omens_complete = false: matched omen-of-resurgence MUST emit "⚠ ?" (Suspect),
        //    never "5.5 Ex", never compete for best_known, even when show_unknown_badges = false.
        let incomplete_bank = RitualIconBank {
            omens_complete: false,
            ..RitualIconBank::default()
        };
        let mut acc_incomplete = RitualScanAccumulator {
            prices: &book,
            templates: &incomplete_bank.templates,
            shared_icon_names: &incomplete_bank.shared_icon_names,
            omens_complete: incomplete_bank.omens_complete,
            cfg,
            div_rate: book.divine_rate_ex(),
            chaos_rate: book.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_incomplete.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            Some(resurgence_match.clone()),
            &[],
        );
        assert_eq!(acc_incomplete.annotations.len(), 1);
        assert_eq!(acc_incomplete.annotations[0].badge_text, "⚠ ?");
        assert_eq!(
            acc_incomplete.annotations[0].confidence,
            PriceConfidence::Suspect
        );
        assert_eq!(acc_incomplete.annotations[0].highlight_rank, None);
        assert!(
            acc_incomplete.annotations[0]
                .tooltip_lines
                .iter()
                .any(|l| l.contains("loading"))
        );
        assert!(acc_incomplete.best_known.is_none());

        // Non-omen items still price normally and win best_known while Omens are loading.
        acc_incomplete.emit_slot(
            other_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            Some(divine_match),
            &[],
        );
        assert_eq!(acc_incomplete.annotations.len(), 2);
        assert_eq!(acc_incomplete.annotations[1].badge_text, "1 Div");
        assert_eq!(acc_incomplete.best_known.as_ref().map(|b| b.0), Some(1));

        // 2. With omens_complete = true: matched omen-of-resurgence prices normally and joins best_known.
        let complete_bank = RitualIconBank {
            omens_complete: true,
            ..RitualIconBank::default()
        };
        let mut acc_complete = RitualScanAccumulator {
            prices: &book,
            templates: &complete_bank.templates,
            shared_icon_names: &complete_bank.shared_icon_names,
            omens_complete: complete_bank.omens_complete,
            cfg,
            div_rate: book.divine_rate_ex(),
            chaos_rate: book.chaos_rate_ex(),
            annotations: Vec::new(),
            best_known: None,
        };
        acc_complete.emit_slot(
            slot_rect,
            ItemSlotSize::ONE_BY_ONE,
            StackRead::NoDigits,
            Some(resurgence_match),
            &[],
        );
        assert_eq!(acc_complete.annotations.len(), 1);
        assert_eq!(acc_complete.annotations[0].badge_text, "5.5 Ex");
        assert_eq!(
            acc_complete.annotations[0].confidence,
            PriceConfidence::Solid
        );
        assert_eq!(acc_complete.best_known.as_ref().map(|b| b.0), Some(0));
    }
}

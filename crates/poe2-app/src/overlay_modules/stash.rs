//! Any-Tab Stash, Quad Stash, Inventory, Merchant/Trade, and Specialty Tab single-shot pricer
//! with dual per-unit / hold-modifier stack-total overlay annotation output.

use poe2_core::{FrameSnapshot, OverlayAnnotation, PriceBook, PriceConfidence, Rect};
use poe2_vision::ritual::{IconMatchConfig, PreparedIcon, PreparedIconBank};
use poe2_vision::stash::{
    StashItemPolicy, StashMatchKind, StashScanConfig, StashSlotMatch, default_stash_item_policy,
    scan_stash_frame,
};
use poe2_vision::win_ocr::{StackOcrReading, StackRead};

use crate::overlay_modules::{
    OverlayScanConfig, decorate_quote_badge, format_price_badge, resolve_diverging_range_ex,
};

/// Minimum stack-digit OCR confidence required to trust [`StackRead::Known`].
const MIN_STACK_OCR_CONFIDENCE: f32 = 0.72;

#[inline]
fn gate_stack_reading(reading: &StackOcrReading) -> (StackRead, bool) {
    match reading.status {
        StackRead::Known(0) => (StackRead::Uncertain, false),
        StackRead::Known(_) if reading.confidence < MIN_STACK_OCR_CONFIDENCE => {
            (StackRead::Uncertain, false)
        }
        StackRead::Known(n) => (StackRead::Known(n), reading.is_approximate),
        other => (other, false),
    }
}

/// Single-shot Any-Tab Stash/Inventory/Merchant/Specialty pricer producing both default per-unit
/// badges and optional hold-modifier stack-total badges.
#[derive(Debug, Clone, Default)]
pub struct StashModule {
    match_config: IconMatchConfig,
}

impl StashModule {
    /// Creates a [`StashModule`] with custom template-matching thresholds.
    #[must_use]
    pub const fn with_match_config(match_config: IconMatchConfig) -> Self {
        Self { match_config }
    }

    /// Scans `frame` for open stash/inventory/merchant/specialty panels, prices confirmed
    /// stackables and uniques against `prices`, and returns `(unit_annotations, stack_annotations)`.
    ///
    /// `stack_annotations` is `Some(...)` ONLY when at least one emitted slot's badge differs
    /// between per-unit mode and stack-total mode. Unknown/rare/ambiguous items emit zero `?`
    /// badges regardless of `cfg.show_unknown_badges`.
    #[must_use]
    pub fn analyze_with_config(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        bank: &PreparedIconBank,
        cfg: OverlayScanConfig,
        exclude_rects: &[Rect],
    ) -> (Vec<OverlayAnnotation>, Option<Vec<OverlayAnnotation>>) {
        self.analyze_with_scan_options(frame, prices, bank, cfg, exclude_rects, false)
    }

    /// Scans `frame` with explicit `inventory_only` mode (used alongside Ritual so only the
    /// right-side 12×5 player Inventory is scanned, eliminating phantom map/action-bar panels).
    #[must_use]
    pub fn analyze_with_scan_options(
        &self,
        frame: &FrameSnapshot,
        prices: &dyn PriceBook,
        bank: &PreparedIconBank,
        cfg: OverlayScanConfig,
        exclude_rects: &[Rect],
        inventory_only: bool,
    ) -> (Vec<OverlayAnnotation>, Option<Vec<OverlayAnnotation>>) {
        if !frame.is_valid() || frame.width < 320 || frame.height < 240 || bank.is_empty() {
            return (Vec::new(), None);
        }

        let scan_cfg = StashScanConfig {
            exclude_rects: exclude_rects.to_vec(),
            match_config: self.match_config,
            inventory_only,
        };
        let policy = |icon: &PreparedIcon| -> StashItemPolicy { default_stash_item_policy(icon) };
        let scan = scan_stash_frame(frame, bank, policy, &scan_cfg);
        Self::build_slot_annotations(&scan.slots, prices, bank, cfg)
    }

    /// Formats matched stash/inventory slots into `(unit_annotations, stack_annotations)`.
    #[must_use]
    pub fn build_slot_annotations(
        slots: &[StashSlotMatch],
        prices: &dyn PriceBook,
        bank: &PreparedIconBank,
        cfg: OverlayScanConfig,
    ) -> (Vec<OverlayAnnotation>, Option<Vec<OverlayAnnotation>>) {
        let mut acc = StashPricerAcc {
            prices,
            bank,
            cfg,
            div_rate: prices.divine_rate_ex(),
            chaos_rate: prices.chaos_rate_ex(),
            unit: Vec::with_capacity(slots.len()),
            stack: Vec::with_capacity(slots.len()),
            any_stack_diff: false,
        };

        for slot in slots {
            acc.emit_slot(slot);
        }

        if acc.any_stack_diff {
            (acc.unit, Some(acc.stack))
        } else {
            (acc.unit, None)
        }
    }
}

struct StashPricerAcc<'a> {
    prices: &'a dyn PriceBook,
    bank: &'a PreparedIconBank,
    cfg: OverlayScanConfig,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
    unit: Vec<OverlayAnnotation>,
    stack: Vec<OverlayAnnotation>,
    any_stack_diff: bool,
}

impl StashPricerAcc<'_> {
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

    fn format_omen_range(
        &self,
        min_ex: f64,
        max_ex: f64,
        incomplete: bool,
        is_approximate: bool,
    ) -> String {
        let approx = if is_approximate { "≈" } else { "" };
        if incomplete || !min_ex.is_finite() {
            let max_s = self.format_single_bound(max_ex);
            format!("{approx}⚠ ?\n\u{2013}{max_s}")
        } else {
            let min_s = self.format_single_bound(min_ex);
            let max_s = self.format_single_bound(max_ex);
            if min_s == max_s {
                format!("{approx}⚠ {min_s}")
            } else {
                format!("{approx}⚠ {min_s}\n\u{2013}{max_s}")
            }
        }
    }

    fn emit_slot(&mut self, slot: &StashSlotMatch) {
        let (stack_read, is_approximate) = if slot.is_stackable {
            gate_stack_reading(&slot.stack)
        } else {
            (StackRead::NoDigits, false)
        };

        match &slot.match_kind {
            StashMatchKind::Single(cid) => {
                self.emit_single_slot(slot, cid, stack_read, is_approximate);
            }
            StashMatchKind::AmbiguousOmens(omen_ids) => {
                self.emit_ambiguous_omen_slot(slot, omen_ids, stack_read, is_approximate);
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn emit_single_slot(
        &mut self,
        slot: &StashSlotMatch,
        cid: &str,
        stack_read: StackRead,
        is_approximate: bool,
    ) {
        let tmpl = self.bank.templates().iter().find(|t| t.canonical_id == cid);

        // Guard against partial Omen icon cache: never misprice an unloaded high-value Omen.
        let is_non_unique_omen =
            !slot.is_unique && cid.starts_with("omen-of-") && !tmpl.is_some_and(|t| t.is_unique);
        if is_non_unique_omen && !self.bank.omens_complete() {
            return;
        }

        // Suppress shared/ambiguous icon art completely (zero `?` badges in Stash mode), unless
        // tiered Roman numeral OCR already resolved this slot to a unique sibling tier.
        if !slot.tier_resolved
            && (self.prices.is_icon_ambiguous(cid) || tmpl.is_some_and(|t| t.icon_ambiguous))
        {
            return;
        }

        let Some(quote) = self
            .prices
            .lookup(cid)
            .or_else(|| tmpl.and_then(|t| self.prices.lookup(&t.name)))
        else {
            return;
        };
        if quote.confidence == PriceConfidence::Unknown {
            return;
        }

        let suspect_bounds = (quote.confidence == PriceConfidence::Suspect)
            .then(|| resolve_diverging_range_ex(quote.diverging_range_ex, quote.note.as_deref()))
            .flatten();
        let unit_ex = if quote.chaos_or_exalt_value.is_finite() && quote.chaos_or_exalt_value > 0.0
        {
            quote.chaos_or_exalt_value
        } else if let Some((_, hi)) = suspect_bounds {
            hi
        } else {
            return;
        };

        // Apply `min_display_ex` to known stack value in BOTH modes (and to unit value when
        // quantity is unknown/unreadable) so cheap currency in a valuable stack stays visible.
        let filter_ex = match stack_read {
            StackRead::Known(qty) if slot.is_stackable => unit_ex * f64::from(qty),
            _ => unit_ex,
        };
        if filter_ex < self.cfg.min_display_ex {
            return;
        }

        let raw_unit = format_price_badge(
            unit_ex,
            unit_ex,
            1,
            self.cfg.display_currency,
            self.div_rate,
            self.chaos_rate,
            false,
        );
        let unit_badge = decorate_quote_badge(
            &raw_unit,
            quote.confidence,
            quote.diverging_range_ex,
            quote.note.as_deref(),
            1,
            self.cfg,
            self.div_rate,
            self.chaos_rate,
        );

        let stack_badge = if slot.is_stackable {
            match stack_read {
                StackRead::Known(qty) if qty > 1 || is_approximate => {
                    let total_ex = unit_ex * f64::from(qty);
                    let raw_total = format_price_badge(
                        total_ex,
                        unit_ex,
                        qty,
                        self.cfg.display_currency,
                        self.div_rate,
                        self.chaos_rate,
                        false,
                    );
                    let decorated = decorate_quote_badge(
                        &raw_total,
                        quote.confidence,
                        quote.diverging_range_ex,
                        quote.note.as_deref(),
                        qty,
                        self.cfg,
                        self.div_rate,
                        self.chaos_rate,
                    );
                    if is_approximate {
                        format!("≈{decorated}")
                    } else {
                        decorated
                    }
                }
                StackRead::Uncertain => format!("{unit_badge} \u{00d7}?"),
                StackRead::Known(_) | StackRead::NoDigits => unit_badge.clone(),
            }
        } else {
            unit_badge.clone()
        };

        let display_name = tmpl.map_or(cid, |t| t.name.as_str());
        let mut unit_tooltip = vec![
            display_name.to_owned(),
            format!("Unit: {unit_ex:.2} Ex (match {:.2})", slot.score),
        ];
        if let Some(note) = &quote.note {
            unit_tooltip.push(note.clone());
        }

        let stack_tooltip = match stack_read {
            StackRead::Known(qty) if slot.is_stackable && qty > 1 => {
                let prefix = if is_approximate { "≈" } else { "" };
                let total_ex = unit_ex * f64::from(qty);
                let mut lines = vec![
                    format!("{prefix}{qty}x {display_name}"),
                    format!("Total: {prefix}{total_ex:.2} Ex ({unit_ex:.2} Ex/ea)"),
                ];
                if let Some(note) = &quote.note {
                    lines.push(note.clone());
                }
                lines
            }
            StackRead::Uncertain if slot.is_stackable => {
                let mut lines = unit_tooltip.clone();
                lines.push("Stack count unreadable".to_owned());
                lines
            }
            _ => unit_tooltip.clone(),
        };

        if stack_badge != unit_badge {
            self.any_stack_diff = true;
        }

        self.unit.push(OverlayAnnotation {
            rect: slot.rect,
            badge_text: unit_badge,
            highlight_rank: None,
            confidence: quote.confidence,
            tooltip_lines: unit_tooltip,
            is_slot: true,
        });
        self.stack.push(OverlayAnnotation {
            rect: slot.rect,
            badge_text: stack_badge,
            highlight_rank: None,
            confidence: quote.confidence,
            tooltip_lines: stack_tooltip,
            is_slot: true,
        });
    }

    #[allow(clippy::too_many_lines)]
    fn emit_ambiguous_omen_slot(
        &mut self,
        slot: &StashSlotMatch,
        omen_ids: &[String],
        stack_read: StackRead,
        is_approximate: bool,
    ) {
        if omen_ids.is_empty() || !self.bank.omens_complete() {
            return;
        }

        let mut unit_min_ex = f64::INFINITY;
        let mut unit_max_ex = 0.0f64;
        let mut known_count = 0usize;
        let mut incomplete = false;
        let mut names = Vec::with_capacity(omen_ids.len());

        for cid in omen_ids {
            let tmpl = self
                .bank
                .templates()
                .iter()
                .find(|t| t.canonical_id == *cid);
            let display_name = tmpl.map_or(cid.as_str(), |t| t.name.as_str());
            names.push(display_name.to_owned());

            if self.prices.is_icon_ambiguous(cid) || tmpl.is_some_and(|t| t.icon_ambiguous) {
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
                        unit_min_ex = unit_min_ex.min(quote.chaos_or_exalt_value);
                        unit_max_ex = unit_max_ex.max(quote.chaos_or_exalt_value);
                        known_count += 1;
                    } else {
                        incomplete = true;
                    }
                }
                PriceConfidence::Suspect => {
                    if let Some((lo, hi)) =
                        resolve_diverging_range_ex(quote.diverging_range_ex, quote.note.as_deref())
                    {
                        unit_min_ex = unit_min_ex.min(lo);
                        unit_max_ex = unit_max_ex.max(hi);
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

        if known_count == 0 || !unit_max_ex.is_finite() || unit_max_ex <= 0.0 {
            return;
        }

        let filter_ex = match stack_read {
            StackRead::Known(qty) if slot.is_stackable => unit_max_ex * f64::from(qty),
            _ => unit_max_ex,
        };
        if filter_ex < self.cfg.min_display_ex {
            return;
        }

        let unit_badge = self.format_omen_range(unit_min_ex, unit_max_ex, incomplete, false);
        let stack_badge = if slot.is_stackable {
            match stack_read {
                StackRead::Known(qty) if qty > 1 || is_approximate => {
                    let scale = f64::from(qty);
                    self.format_omen_range(
                        unit_min_ex * scale,
                        unit_max_ex * scale,
                        incomplete,
                        is_approximate,
                    )
                }
                StackRead::Uncertain => format!("{unit_badge} \u{00d7}?"),
                StackRead::Known(_) | StackRead::NoDigits => unit_badge.clone(),
            }
        } else {
            unit_badge.clone()
        };

        if stack_badge != unit_badge {
            self.any_stack_diff = true;
        }

        let base_tooltip = vec![format!("Ambiguous Omen: {}", names.join(" / "))];
        self.unit.push(OverlayAnnotation {
            rect: slot.rect,
            badge_text: unit_badge,
            highlight_rank: None,
            confidence: PriceConfidence::Suspect,
            tooltip_lines: base_tooltip.clone(),
            is_slot: true,
        });
        self.stack.push(OverlayAnnotation {
            rect: slot.rect,
            badge_text: stack_badge,
            highlight_rank: None,
            confidence: PriceConfidence::Suspect,
            tooltip_lines: base_tooltip,
            is_slot: true,
        });
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::{SystemTime, UNIX_EPOCH};

    use poe2_core::{
        DisplayCurrency, FrameSnapshot, GameLanguage, ItemSlotSize, PriceConfidence, PriceQuote,
        Rect,
    };
    use poe2_market::LivePriceBook;
    use poe2_vision::ritual::{IconTemplate, PreparedIcon, PreparedIconBank};
    use poe2_vision::stash::{StashMatchKind, StashPanelKind, StashSlotMatch};
    use poe2_vision::win_ocr::{StackOcrReading, StackRead};

    use super::StashModule;
    use crate::overlay_modules::OverlayScanConfig;

    fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1_700_000_000, |d| d.as_secs())
    }

    fn mk_icon(id: &str, name: &str, is_unique: bool, icon_ambiguous: bool) -> PreparedIcon {
        let mut rgba = vec![0u8; 32 * 32 * 4];
        for y in 4..28 {
            for x in 4..28 {
                let off = (y * 32 + x) * 4;
                rgba[off..off + 4].copy_from_slice(&[
                    u8::try_from((x * 9) % 255).unwrap(),
                    u8::try_from((y * 7) % 255).unwrap(),
                    160,
                    255,
                ]);
            }
        }
        let tmpl = IconTemplate {
            canonical_id: id.to_owned(),
            name: name.to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: FrameSnapshot {
                width: 32,
                height: 32,
                rgba,
            },
        };
        PreparedIcon::prepare(&tmpl)
            .expect("prepare icon")
            .with_is_unique(is_unique)
            .with_is_stackable(!is_unique)
            .with_icon_ambiguous(icon_ambiguous)
    }

    fn mk_quote(
        price_ex: f64,
        confidence: PriceConfidence,
        diverging_range_ex: Option<(f64, f64)>,
    ) -> PriceQuote {
        PriceQuote {
            chaos_or_exalt_value: price_ex,
            divine_value: Some(price_ex / 150.0),
            confidence,
            sources: vec!["poe.ninja".to_owned()],
            note: None,
            diverging_range_ex,
        }
    }

    fn mk_slot(
        match_kind: StashMatchKind,
        is_stackable: bool,
        is_unique: bool,
        stack: StackOcrReading,
    ) -> StashSlotMatch {
        StashSlotMatch {
            rect: Rect {
                x: 100,
                y: 100,
                width: 70,
                height: 70,
            },
            panel_kind: StashPanelKind::RegularStash,
            match_kind,
            is_stackable,
            is_unique,
            stack,
            score: 0.92,
            runner_up_margin: 0.25,
            tier_resolved: false,
        }
    }

    fn known_stack(qty: u32, is_approximate: bool) -> StackOcrReading {
        StackOcrReading {
            status: StackRead::Known(qty),
            count: Some(qty),
            raw_text: qty.to_string(),
            is_approximate,
            confidence: 0.95,
        }
    }

    fn uncertain_stack() -> StackOcrReading {
        StackOcrReading {
            status: StackRead::Uncertain,
            count: None,
            raw_text: String::new(),
            is_approximate: false,
            confidence: 0.4,
        }
    }

    fn no_digits_stack() -> StackOcrReading {
        StackOcrReading {
            status: StackRead::NoDigits,
            count: None,
            raw_text: String::new(),
            is_approximate: false,
            confidence: 0.0,
        }
    }

    fn ex_cfg(min_display_ex: f64) -> OverlayScanConfig {
        OverlayScanConfig {
            language: GameLanguage::Ru,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges: true,
            show_legend: false,
            min_display_ex,
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn unit_vs_stack_total_formatting_covers_known_approx_uncertain_suspect_and_single() {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "annul".to_owned(),
            mk_quote(2.0, PriceConfidence::Solid, None),
        );
        names.insert("annul".to_owned(), "Orb of Annulment".to_owned());
        quotes.insert(
            "chance".to_owned(),
            mk_quote(0.2, PriceConfidence::Solid, None),
        );
        names.insert("chance".to_owned(), "Orb of Chance".to_owned());
        quotes.insert(
            "suspect-orb".to_owned(),
            mk_quote(2.5, PriceConfidence::Suspect, Some((2.0, 3.0))),
        );
        names.insert("suspect-orb".to_owned(), "Suspect Orb".to_owned());
        quotes.insert(
            "headhunter".to_owned(),
            mk_quote(300.0, PriceConfidence::Solid, None),
        );
        names.insert("headhunter".to_owned(), "Headhunter".to_owned());
        quotes.insert(
            "omen-a".to_owned(),
            mk_quote(5.0, PriceConfidence::Solid, None),
        );
        names.insert("omen-a".to_owned(), "Omen A".to_owned());
        quotes.insert(
            "omen-b".to_owned(),
            mk_quote(20.0, PriceConfidence::Solid, None),
        );
        names.insert("omen-b".to_owned(), "Omen B".to_owned());

        let book = LivePriceBook::new("Test", now_unix_secs(), 150.0, quotes, names, Vec::new());
        let bank = PreparedIconBank::new(
            vec![
                mk_icon("annul", "Orb of Annulment", false, false),
                mk_icon("chance", "Orb of Chance", false, false),
                mk_icon("suspect-orb", "Suspect Orb", false, false),
                mk_icon("headhunter", "Headhunter", true, false),
                mk_icon("omen-a", "Omen A", false, false),
                mk_icon("omen-b", "Omen B", false, false),
            ],
            true,
        );

        let slots = vec![
            // 10×2 Ex -> unit "2 Ex", stack "20 Ex" (computed total, NOT "10×2 Ex")
            mk_slot(
                StashMatchKind::Single("annul".to_owned()),
                true,
                false,
                known_stack(10, false),
            ),
            // 1×2 Ex -> unchanged "2 Ex" in both modes
            mk_slot(
                StashMatchKind::Single("annul".to_owned()),
                true,
                false,
                known_stack(1, false),
            ),
            // Uncertain stack on stackable -> "2 Ex ×?"
            mk_slot(
                StashMatchKind::Single("annul".to_owned()),
                true,
                false,
                uncertain_stack(),
            ),
            // 1.2k approximate stack -> "0.2 Ex" / "≈1.6 Div" (1200*0.2=240 Ex >= 0.95*150 => 1.6 Div)
            mk_slot(
                StashMatchKind::Single("chance".to_owned()),
                true,
                false,
                known_stack(1200, true),
            ),
            // Suspect 10× [2, 3] Ex -> "⚠ 2–3 Ex" / "⚠ 20–30 Ex"
            mk_slot(
                StashMatchKind::Single("suspect-orb".to_owned()),
                true,
                false,
                known_stack(10, false),
            ),
            // Unique -> unchanged "2 Div"
            mk_slot(
                StashMatchKind::Single("headhunter".to_owned()),
                false,
                true,
                no_digits_stack(),
            ),
            // AmbiguousOmens 3× [5, 20] Ex -> "⚠ 5 Ex\n–20 Ex" / "⚠ 15 Ex\n–60 Ex"
            mk_slot(
                StashMatchKind::AmbiguousOmens(vec!["omen-a".to_owned(), "omen-b".to_owned()]),
                true,
                false,
                known_stack(3, false),
            ),
        ];

        let (unit, stack_opt) =
            StashModule::build_slot_annotations(&slots, &book, &bank, ex_cfg(0.0));
        let stack = stack_opt.expect("stack annotations emitted when slots differ");
        assert_eq!(unit.len(), 7);
        assert_eq!(stack.len(), 7);
        assert!(unit.iter().all(|a| a.is_slot));
        assert!(stack.iter().all(|a| a.is_slot));

        assert_eq!(unit[0].badge_text, "2 Ex");
        assert_eq!(stack[0].badge_text, "20 Ex");

        assert_eq!(unit[1].badge_text, "2 Ex");
        assert_eq!(stack[1].badge_text, "2 Ex");

        assert_eq!(unit[2].badge_text, "2 Ex");
        assert_eq!(stack[2].badge_text, "2 Ex \u{00d7}?");

        assert_eq!(unit[3].badge_text, "0.2 Ex");
        assert_eq!(stack[3].badge_text, "≈1.6 Div");

        assert_eq!(unit[4].badge_text, "⚠ 2\u{2013}3 Ex");
        assert_eq!(stack[4].badge_text, "⚠ 20\u{2013}30 Ex");

        assert_eq!(unit[5].badge_text, "2 Div");
        assert_eq!(stack[5].badge_text, "2 Div");

        assert_eq!(unit[6].badge_text, "⚠ 5 Ex\n\u{2013}20 Ex");
        assert_eq!(stack[6].badge_text, "⚠ 15 Ex\n\u{2013}60 Ex");
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn min_display_ex_uses_stack_value_and_unknowns_ambiguous_or_incomplete_omens_emit_zero_badges()
    {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "cheap-cur".to_owned(),
            mk_quote(0.5, PriceConfidence::Solid, None),
        );
        names.insert("cheap-cur".to_owned(), "Cheap Orb".to_owned());
        quotes.insert(
            "ambig-orb".to_owned(),
            mk_quote(50.0, PriceConfidence::Solid, None),
        );
        names.insert("ambig-orb".to_owned(), "Ambiguous Orb".to_owned());
        quotes.insert(
            "chaos".to_owned(),
            mk_quote(10.0, PriceConfidence::Solid, None),
        );
        names.insert("chaos".to_owned(), "Chaos Orb".to_owned());
        quotes.insert(
            "omen-of-resurgence".to_owned(),
            mk_quote(5.0, PriceConfidence::Solid, None),
        );
        names.insert(
            "omen-of-resurgence".to_owned(),
            "Omen of Resurgence".to_owned(),
        );
        quotes.insert(
            "unknown-conf".to_owned(),
            mk_quote(10.0, PriceConfidence::Unknown, None),
        );
        names.insert("unknown-conf".to_owned(), "Unknown Conf".to_owned());

        let book = LivePriceBook::new("Test", now_unix_secs(), 150.0, quotes, names, Vec::new());
        let incomplete_bank = PreparedIconBank::new(
            vec![
                mk_icon("cheap-cur", "Cheap Orb", false, false),
                mk_icon("ambig-orb", "Ambiguous Orb", false, true),
                mk_icon("chaos", "Chaos Orb", false, false),
                mk_icon("omen-of-resurgence", "Omen of Resurgence", false, false),
                mk_icon("unknown-conf", "Unknown Conf", false, false),
            ],
            false, // omens_complete = false
        );

        let slots = vec![
            // 0.5 Ex × 20 = 10 Ex >= min_display_ex (5.0) -> MUST stay visible in BOTH modes!
            mk_slot(
                StashMatchKind::Single("cheap-cur".to_owned()),
                true,
                false,
                known_stack(20, false),
            ),
            // 0.5 Ex × 1 = 0.5 Ex < 5.0 -> hidden
            mk_slot(
                StashMatchKind::Single("cheap-cur".to_owned()),
                true,
                false,
                known_stack(1, false),
            ),
            // 0.5 Ex × uncertain -> unit value 0.5 < 5.0 -> hidden
            mk_slot(
                StashMatchKind::Single("cheap-cur".to_owned()),
                true,
                false,
                uncertain_stack(),
            ),
            // Missing quote -> zero `?` badge even with show_unknown_badges = true
            mk_slot(
                StashMatchKind::Single("unpriced-item".to_owned()),
                true,
                false,
                known_stack(5, false),
            ),
            // Unknown confidence -> zero `?` badge
            mk_slot(
                StashMatchKind::Single("unknown-conf".to_owned()),
                true,
                false,
                known_stack(5, false),
            ),
            // icon_ambiguous on template -> zero `?` badge
            mk_slot(
                StashMatchKind::Single("ambig-orb".to_owned()),
                true,
                false,
                known_stack(1, false),
            ),
            // PriceBook::is_icon_ambiguous (tiered Chaos Orb) -> zero `?` badge even with template flag false
            mk_slot(
                StashMatchKind::Single("chaos".to_owned()),
                true,
                false,
                known_stack(10, false),
            ),
            // Omen with omens_complete == false -> suppressed (zero misleading price)
            mk_slot(
                StashMatchKind::Single("omen-of-resurgence".to_owned()),
                true,
                false,
                known_stack(1, false),
            ),
        ];

        let (unit, stack_opt) =
            StashModule::build_slot_annotations(&slots, &book, &incomplete_bank, ex_cfg(5.0));
        assert_eq!(unit.len(), 1);
        assert_eq!(unit[0].badge_text, "0.5 Ex");
        let stack = stack_opt.expect("stack differs for 20x cheap-cur");
        assert_eq!(stack.len(), 1);
        assert_eq!(stack[0].badge_text, "10 Ex");

        // When no slot differs (only 1x items), stack_annotations is None.
        let single_only = vec![mk_slot(
            StashMatchKind::Single("cheap-cur".to_owned()),
            true,
            false,
            known_stack(1, false),
        )];
        let (unit_one, stack_none) =
            StashModule::build_slot_annotations(&single_only, &book, &incomplete_bank, ex_cfg(0.0));
        assert_eq!(unit_one.len(), 1);
        assert!(stack_none.is_none());
    }

    #[test]
    fn tier_resolved_bypasses_icon_ambiguous_guard_while_unresolved_stays_suppressed() {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "chaos".to_owned(),
            mk_quote(10.0, PriceConfidence::Solid, None),
        );
        names.insert("chaos".to_owned(), "Chaos Orb".to_owned());
        quotes.insert(
            "greater-exalted-orb".to_owned(),
            mk_quote(15.0, PriceConfidence::Solid, None),
        );
        names.insert(
            "greater-exalted-orb".to_owned(),
            "Greater Exalted Orb".to_owned(),
        );

        let book = LivePriceBook::new("Test", now_unix_secs(), 150.0, quotes, names, Vec::new());
        let bank = PreparedIconBank::new(
            vec![
                mk_icon("chaos", "Chaos Orb", false, true),
                mk_icon("greater-exalted-orb", "Greater Exalted Orb", false, true),
            ],
            true,
        );

        let unresolved = mk_slot(
            StashMatchKind::Single("chaos".to_owned()),
            true,
            false,
            known_stack(5, false),
        );
        let mut resolved_chaos = mk_slot(
            StashMatchKind::Single("chaos".to_owned()),
            true,
            false,
            known_stack(5, false),
        );
        resolved_chaos.tier_resolved = true;
        let mut resolved_greater = mk_slot(
            StashMatchKind::Single("greater-exalted-orb".to_owned()),
            true,
            false,
            known_stack(2, false),
        );
        resolved_greater.tier_resolved = true;

        let (unit, stack_opt) = StashModule::build_slot_annotations(
            &[unresolved, resolved_chaos, resolved_greater],
            &book,
            &bank,
            ex_cfg(0.0),
        );
        assert_eq!(
            unit.len(),
            2,
            "unresolved ambiguous slot must stay suppressed"
        );
        assert_eq!(unit[0].badge_text, "10 Ex");
        assert_eq!(unit[1].badge_text, "15 Ex");
        let stack = stack_opt.expect("stack totals differ");
        assert_eq!(stack[0].badge_text, "50 Ex");
        assert_eq!(stack[1].badge_text, "30 Ex");
    }
}

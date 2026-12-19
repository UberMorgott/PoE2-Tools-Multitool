//! Essence Monolith + Vaal Orb Advisor single-shot overlay module.

use std::sync::Mutex;

use poe2_core::{
    DisplayCurrency, FrameSnapshot, GameLanguage, OcrLine, OverlayAnnotation, PriceBook,
    PriceConfidence, PriceQuote, Rect,
};
use poe2_vision::essence::{
    CORRUPTED_ESSENCES, EssenceMonolithDetection, EssenceTier, ParsedEssenceLine,
    detect_essence_monolith, is_monolith_anchor_line, next_tier_name,
};
use poe2_vision::game_view::{normalize_to_1440, resize_region_bilinear};
use poe2_vision::win_ocr::OcrEngineHandle;

use crate::overlay_modules::{
    OverlayModule, OverlayScanConfig, build_legend_annotation, decorate_quote_badge,
    format_price_badge,
};

/// Action recommendation for applying a Vaal Orb to an Essence Monolith.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VaalAdvice {
    /// Expected upside strongly favors corrupting the monolith with a Vaal Orb (fresh Solid data).
    Vaal,
    /// Do not Vaal (special/corrupted essence, expensive essence at risk, or weak upgrade payoff).
    Skip,
    /// Mixed/borderline value or low-volume/stale prices — user discretion.
    Risk,
    /// Missing or Suspect (`Unknown`/`Suspect`) prices for Vaal Orb, source essences, or targets.
    Unknown,
}

/// Structured rationale behind a [`VaalDecision`] for currency-aware Russian pill formatting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VaalReasonKind {
    CheapPerfect,
    HighTierUpgrade,
    SpecialOrCorrupted,
    ExpensiveAtRisk,
    WeakUpgrade,
    BorderlineRisk,
    LowConfidencePrices,
    MissingPrices,
}

/// Full Vaal Orb advisory evaluation for a detected Essence Monolith.
#[derive(Debug, Clone, PartialEq)]
pub struct VaalDecision {
    pub advice: VaalAdvice,
    pub reason_kind: VaalReasonKind,
    pub total_ex: f64,
    pub total_min_ex: f64,
    pub total_max_ex: f64,
    pub has_suspect: bool,
    pub has_unknown: bool,
    pub max_single_ex: f64,
    pub vaal_orb_ex: f64,
    pub reason_ru: String,
    pub reason_en: String,
    pub targets: Vec<(String, f64)>,
}

/// Single-shot Essence Monolith OCR detector, live essence pricer, and Vaal Orb advisor.
#[derive(Debug)]
pub struct EssenceModule {
    default_config: OverlayScanConfig,
    ocr_engine: Mutex<Option<(GameLanguage, OcrEngineHandle)>>,
}

impl Default for EssenceModule {
    fn default() -> Self {
        Self::with_config(OverlayScanConfig::default())
    }
}

impl EssenceModule {
    /// Creates an [`EssenceModule`] configured for `language` and display filters.
    #[must_use]
    pub const fn new(
        language: GameLanguage,
        show_unknown_badges: bool,
        min_display_ex: f64,
    ) -> Self {
        Self::with_config(OverlayScanConfig {
            language,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges,
            show_legend: false,
            min_display_ex,
        })
    }

    /// Creates an [`EssenceModule`] with full [`OverlayScanConfig`] defaults.
    #[must_use]
    pub const fn with_config(default_config: OverlayScanConfig) -> Self {
        Self {
            default_config,
            ocr_engine: Mutex::new(None),
        }
    }

    /// Clears any cached `WinRT` OCR engine handle (e.g. after installing a new language pack).
    pub fn clear_ocr_cache(&self) {
        let mut guard = self
            .ocr_engine
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = None;
    }

    /// Lazily resolves and caches the `WinRT` OCR engine handle for `language`.
    ///
    /// Never caches an `Auto` fallback handle under a missing `language` key: if `language` is
    /// not installed, returns `Auto` transiently so installing the language pack later takes
    /// effect immediately without poisoning the cache.
    fn get_or_init_ocr(&self, language: GameLanguage) -> Option<OcrEngineHandle> {
        {
            let guard = self
                .ocr_engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((cached_lang, handle)) = guard.as_ref()
                && *cached_lang == language
            {
                return Some(handle.clone());
            }
        }
        if let Ok(handle) = OcrEngineHandle::new(language) {
            let mut guard = self
                .ocr_engine
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *guard = Some((language, handle.clone()));
            return Some(handle);
        }
        if language == GameLanguage::Auto {
            return None;
        }
        OcrEngineHandle::new(GameLanguage::Auto).ok()
    }

    /// Runs `WinRT` OCR on the playable viewport of a 1440p-normalized frame and detects an
    /// Essence Monolith tooltip if present.
    #[must_use]
    pub fn detect_on_frame(
        &self,
        frame: &FrameSnapshot,
        language: GameLanguage,
    ) -> Option<EssenceMonolithDetection> {
        if !frame.is_valid() || frame.width < 320 || frame.height < 240 {
            return None;
        }
        let (_, norm) = normalize_to_1440(frame);
        let engine = self.get_or_init_ocr(language)?;
        detect_monolith_two_pass(&engine, &norm)
    }

    /// Runs single-shot Essence Monolith analysis using a per-scan [`OverlayScanConfig`].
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
        let Some(engine) = self.get_or_init_ocr(cfg.language) else {
            return Vec::new();
        };
        let Some(detection) = detect_monolith_two_pass(&engine, &norm) else {
            return Vec::new();
        };

        let div_rate = prices.divine_rate_ex();
        let chaos_rate = prices.chaos_rate_ex();
        let mut annotations = Vec::with_capacity(detection.essences.len() + 2);

        let anchor_right = detection
            .anchor_rect
            .x
            .saturating_add(detection.anchor_rect.width);
        let max_row_right = detection
            .essences
            .iter()
            .map(|e| e.bbox.x.saturating_add(e.bbox.width))
            .max()
            .unwrap_or(anchor_right);
        let tooltip_right_x = anchor_right.max(max_row_right);
        let tooltip_left_x = detection
            .essences
            .iter()
            .map(|e| e.bbox.x)
            .min()
            .unwrap_or(detection.anchor_rect.x)
            .min(detection.anchor_rect.x);

        for essence in &detection.essences {
            let badge_1440 = essence_row_badge_rect(
                essence.bbox,
                tooltip_left_x,
                tooltip_right_x,
                norm.width,
                norm.height,
            );
            let client_rect = view.to_client_rect(badge_1440);

            if let Some((canonical_id, quote)) = lookup_essence_quote(prices, essence) {
                let price_ex = quote.chaos_or_exalt_value;
                if price_ex < cfg.min_display_ex {
                    continue;
                }
                let raw_price = format_price_badge(
                    price_ex,
                    price_ex,
                    1,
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
                    1,
                    cfg,
                    div_rate,
                    chaos_rate,
                );
                let mut tooltip_lines = vec![
                    format!("{} ({canonical_id})", essence.canonical_name),
                    format!("Price: {price_ex:.1} Ex"),
                ];
                if let Some(note) = quote.note {
                    tooltip_lines.push(note);
                }
                annotations.push(OverlayAnnotation {
                    rect: client_rect,
                    badge_text,
                    highlight_rank: None,
                    confidence: quote.confidence,
                    tooltip_lines,
                    is_slot: false,
                });
            } else if cfg.show_unknown_badges {
                annotations.push(OverlayAnnotation {
                    rect: client_rect,
                    badge_text: "?".to_owned(),
                    highlight_rank: None,
                    confidence: PriceConfidence::Unknown,
                    tooltip_lines: vec![format!("{} (unpriced)", essence.canonical_name)],
                    is_slot: false,
                });
            }
        }

        let (summary_text, summary_conf, summary_rank, summary_tooltip) = if detection.is_corrupted
        {
            let summary = summarize_monolith(&detection.essences, prices);
            let (text, tooltip) = format_corrupted_summary(&summary, cfg, div_rate, chaos_rate);
            (text, PriceConfidence::Unknown, None, tooltip)
        } else {
            let decision = evaluate_vaal_advice(&detection.essences, prices);
            let text = format_vaal_summary(&decision, cfg, div_rate, chaos_rate);
            let (conf, rank) = match decision.advice {
                VaalAdvice::Vaal => (PriceConfidence::Solid, Some(1)),
                VaalAdvice::Risk => (PriceConfidence::LowVol, None),
                VaalAdvice::Skip => (PriceConfidence::Suspect, None),
                VaalAdvice::Unknown => {
                    if decision.total_max_ex > 0.0 {
                        (PriceConfidence::LowVol, None)
                    } else {
                        (PriceConfidence::Unknown, None)
                    }
                }
            };
            let tooltip = format_vaal_tooltip(&decision);
            (text, conf, rank, tooltip)
        };
        let last_bottom = detection
            .anchor_rect
            .y
            .saturating_add(detection.anchor_rect.height);
        let summary_rect_1440 = summary_pill_rect(
            detection.anchor_rect.x,
            last_bottom,
            detection.anchor_rect.width,
            &summary_text,
            norm.width,
            norm.height,
        );
        annotations.push(OverlayAnnotation {
            rect: view.to_client_rect(summary_rect_1440),
            badge_text: summary_text,
            highlight_rank: summary_rank,
            confidence: summary_conf,
            tooltip_lines: summary_tooltip,
            is_slot: false,
        });

        if cfg.show_legend {
            let legend_anchor_y = summary_rect_1440.y.saturating_add(summary_rect_1440.height);
            annotations.push(build_legend_annotation(
                summary_rect_1440.x,
                legend_anchor_y,
                summary_rect_1440.width,
                norm.width,
                norm.height,
                cfg.language,
                &view,
            ));
        }

        annotations
    }
}

impl OverlayModule for EssenceModule {
    fn id(&self) -> &'static str {
        "essence"
    }

    fn analyze(&self, frame: &FrameSnapshot, prices: &dyn PriceBook) -> Vec<OverlayAnnotation> {
        self.analyze_with_config(frame, prices, self.default_config)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourcePricing {
    AllSolid,
    LowConfidence,
    Unreliable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PriceSpread {
    Exact,
    Suspect,
    Partial,
    SuspectPartial,
}

impl PriceSpread {
    const fn has_suspect(self) -> bool {
        matches!(self, Self::Suspect | Self::SuspectPartial)
    }

    const fn has_unknown(self) -> bool {
        matches!(self, Self::Partial | Self::SuspectPartial)
    }

    const fn mark_suspect(&mut self) {
        *self = match *self {
            Self::Exact | Self::Suspect => Self::Suspect,
            Self::Partial | Self::SuspectPartial => Self::SuspectPartial,
        };
    }

    const fn mark_unknown(&mut self) {
        *self = match *self {
            Self::Exact | Self::Partial => Self::Partial,
            Self::Suspect | Self::SuspectPartial => Self::SuspectPartial,
        };
    }
}

#[derive(Debug, Clone, Copy)]
struct MonolithTotals {
    total_ex: f64,
    total_min_ex: f64,
    total_max_ex: f64,
    max_single_ex: f64,
    has_suspect: bool,
    has_unknown: bool,
}

struct MonolithSummary {
    total_ex: f64,
    total_min_ex: f64,
    total_max_ex: f64,
    max_single_ex: f64,
    has_special_or_corrupted: bool,
    has_perfect: bool,
    has_upgradeable: bool,
    spread: PriceSpread,
    priced_plus_suspect: usize,
    source_pricing: SourcePricing,
    best_upgrade: Option<(String, f64, PriceConfidence)>,
}

impl MonolithSummary {
    const fn totals(&self) -> MonolithTotals {
        MonolithTotals {
            total_ex: self.total_ex,
            total_min_ex: self.total_min_ex,
            total_max_ex: self.total_max_ex,
            max_single_ex: self.max_single_ex,
            has_suspect: self.spread.has_suspect(),
            has_unknown: self.spread.has_unknown(),
        }
    }
}

fn is_illiquid_trash_quote(quote: &PriceQuote) -> bool {
    quote.confidence == PriceConfidence::Unknown
        && quote
            .note
            .as_deref()
            .is_some_and(|note| note.starts_with("illiquid"))
}

fn summarize_monolith(essences: &[ParsedEssenceLine], prices: &dyn PriceBook) -> MonolithSummary {
    let mut out = MonolithSummary {
        total_ex: 0.0,
        total_min_ex: 0.0,
        total_max_ex: 0.0,
        max_single_ex: 0.0,
        has_special_or_corrupted: false,
        has_perfect: false,
        has_upgradeable: false,
        spread: PriceSpread::Exact,
        priced_plus_suspect: 0,
        source_pricing: if essences.is_empty() {
            SourcePricing::Unreliable
        } else {
            SourcePricing::AllSolid
        },
        best_upgrade: None,
    };

    let mut priced_or_illiquid = 0usize;
    for essence in essences {
        match essence.tier {
            EssenceTier::Special | EssenceTier::Corrupted => out.has_special_or_corrupted = true,
            EssenceTier::Perfect => out.has_perfect = true,
            EssenceTier::Lesser | EssenceTier::Normal | EssenceTier::Greater => {
                out.has_upgradeable = true;
            }
        }
        if let Some((_, quote)) = lookup_essence_raw_quote(prices, essence) {
            if is_illiquid_trash_quote(&quote) {
                // `consensus.rs` only marks items `illiquid` when `consensus_price < 10 Ex`:
                // treat as negligible-risk cheap trash rather than aborting the whole verdict.
                priced_or_illiquid += 1;
            } else if quote.confidence == PriceConfidence::Suspect {
                if let Some((min_ex, max_ex)) = super::resolve_diverging_range_ex(
                    quote.diverging_range_ex,
                    quote.note.as_deref(),
                ) {
                    out.spread.mark_suspect();
                    out.priced_plus_suspect += 1;
                    priced_or_illiquid += 1;
                    out.total_min_ex += min_ex;
                    out.total_max_ex += max_ex;
                } else {
                    out.spread.mark_unknown();
                }
                out.source_pricing = SourcePricing::Unreliable;
            } else if quote.confidence == PriceConfidence::Unknown
                || !quote.chaos_or_exalt_value.is_finite()
                || quote.chaos_or_exalt_value <= 0.0
            {
                out.spread.mark_unknown();
                out.source_pricing = SourcePricing::Unreliable;
            } else {
                priced_or_illiquid += 1;
                out.priced_plus_suspect += 1;
                if quote.confidence != PriceConfidence::Solid
                    && out.source_pricing == SourcePricing::AllSolid
                {
                    out.source_pricing = SourcePricing::LowConfidence;
                }
                let val = quote.chaos_or_exalt_value;
                out.total_ex += val;
                out.total_min_ex += val;
                out.total_max_ex += val;
                if val > out.max_single_ex {
                    out.max_single_ex = val;
                }
            }
        } else {
            out.spread.mark_unknown();
            out.source_pricing = SourcePricing::Unreliable;
        }
        if let Some(next_name) = next_tier_name(essence)
            && let Some((next_ex, next_conf)) = lookup_named_quote(prices, &next_name)
            && !matches!(
                next_conf,
                PriceConfidence::Unknown | PriceConfidence::Suspect
            )
            && out
                .best_upgrade
                .as_ref()
                .is_none_or(|(_, cur_best, _)| next_ex > *cur_best)
        {
            out.best_upgrade = Some((next_name, next_ex, next_conf));
        }
    }
    if priced_or_illiquid == 0 {
        out.source_pricing = SourcePricing::Unreliable;
    }
    out
}

fn decide_vaal_with_targets(
    totals: MonolithTotals,
    vaal_orb_ex: f64,
    fresh_solid_inputs: bool,
    raw_targets: Vec<(String, f64, PriceConfidence)>,
    reason_kind: VaalReasonKind,
    reason_ru: &str,
    reason_en: &str,
) -> VaalDecision {
    if raw_targets.is_empty() {
        return VaalDecision::build(
            VaalAdvice::Unknown,
            VaalReasonKind::MissingPrices,
            totals,
            vaal_orb_ex,
            "нет цен целей",
            "no target prices",
            Vec::new(),
        );
    }
    let has_solid_target = raw_targets
        .iter()
        .any(|(_, _, conf)| *conf == PriceConfidence::Solid);
    let targets: Vec<(String, f64)> = raw_targets.into_iter().map(|(n, p, _)| (n, p)).collect();
    if fresh_solid_inputs && has_solid_target {
        VaalDecision::build(
            VaalAdvice::Vaal,
            reason_kind,
            totals,
            vaal_orb_ex,
            reason_ru,
            reason_en,
            targets,
        )
    } else {
        VaalDecision::build(
            VaalAdvice::Risk,
            VaalReasonKind::LowConfidencePrices,
            totals,
            vaal_orb_ex,
            "спорные цены",
            "low-confidence prices",
            targets,
        )
    }
}

fn top_corrupted_targets(prices: &dyn PriceBook) -> Vec<(String, f64, PriceConfidence)> {
    let mut targets: Vec<(String, f64, PriceConfidence)> = CORRUPTED_ESSENCES
        .iter()
        .filter_map(|&name| {
            let (price, conf) = lookup_named_quote(prices, name)?;
            if matches!(conf, PriceConfidence::Unknown | PriceConfidence::Suspect) {
                return None;
            }
            let short = name.strip_prefix("Essence of ").unwrap_or(name).to_owned();
            Some((short, price, conf))
        })
        .collect();
    targets.sort_by(|a, b| b.1.total_cmp(&a.1));
    targets.truncate(2);
    targets
}

impl VaalDecision {
    fn build(
        advice: VaalAdvice,
        reason_kind: VaalReasonKind,
        totals: MonolithTotals,
        vaal_orb_ex: f64,
        reason_ru: &str,
        reason_en: &str,
        targets: Vec<(String, f64)>,
    ) -> Self {
        Self {
            advice,
            reason_kind,
            total_ex: totals.total_ex,
            total_min_ex: totals.total_min_ex,
            total_max_ex: totals.total_max_ex,
            has_suspect: totals.has_suspect,
            has_unknown: totals.has_unknown,
            max_single_ex: totals.max_single_ex,
            vaal_orb_ex,
            reason_ru: reason_ru.to_owned(),
            reason_en: reason_en.to_owned(),
            targets,
        }
    }
}

fn strip_target_conf(
    targets: impl IntoIterator<Item = (String, f64, PriceConfidence)>,
    shorten: bool,
) -> Vec<(String, f64)> {
    targets
        .into_iter()
        .map(|(n, p, _)| {
            (
                if shorten {
                    shorten_essence_label(&n)
                } else {
                    n
                },
                p,
            )
        })
        .collect()
}

/// Evaluates whether the player should Vaal an Essence Monolith given its detected Essences and
/// the live [`PriceBook`].
///
/// Requires fresh `Solid` prices for Vaal Orb, priced source essences (cheap `illiquid` `< 10 Ex`
/// quotes are treated as negligible-risk trash), and at least one `Solid` upgrade/corrupted target
/// before returning [`VaalAdvice::Vaal`]. Never invents a default Vaal Orb price when market data
/// is missing or `Suspect`.
#[must_use]
pub fn evaluate_vaal_advice(
    essences: &[ParsedEssenceLine],
    prices: &dyn PriceBook,
) -> VaalDecision {
    let summary = summarize_monolith(essences, prices);
    let totals = summary.totals();
    let vaal_quote = lookup_named_quote(prices, "Vaal Orb")
        .or_else(|| lookup_named_quote(prices, "vaal"))
        .or_else(|| lookup_named_quote(prices, "vaal-orb"));

    if summary.has_special_or_corrupted {
        return VaalDecision::build(
            VaalAdvice::Skip,
            VaalReasonKind::SpecialOrCorrupted,
            totals,
            vaal_quote
                .filter(|(_, conf)| *conf != PriceConfidence::Suspect)
                .map_or(0.0, |(v, _)| v),
            "особая эссенция",
            "special/corrupted",
            Vec::new(),
        );
    }

    let vaal_is_suspect = matches!(vaal_quote, Some((_, PriceConfidence::Suspect)));
    let Some((vaal_orb_ex, vaal_conf)) = vaal_quote
        .filter(|(_, conf)| !matches!(conf, PriceConfidence::Unknown | PriceConfidence::Suspect))
    else {
        let (reason_ru, reason_en) = if vaal_is_suspect {
            ("спорная цена Сферы ваал", "disputed Vaal Orb price")
        } else {
            ("нет цены Сферы ваал", "no Vaal Orb price")
        };
        return VaalDecision::build(
            VaalAdvice::Unknown,
            VaalReasonKind::MissingPrices,
            totals,
            0.0,
            reason_ru,
            reason_en,
            Vec::new(),
        );
    };

    let mk = |advice, kind, ru, en, targets| {
        VaalDecision::build(advice, kind, totals, vaal_orb_ex, ru, en, targets)
    };
    if summary.source_pricing == SourcePricing::Unreliable {
        if summary.spread.has_suspect()
            || (summary.spread.has_unknown() && summary.priced_plus_suspect > 0)
        {
            return mk(
                VaalAdvice::Risk,
                VaalReasonKind::LowConfidencePrices,
                "спорные цены",
                "diverging or incomplete prices",
                Vec::new(),
            );
        }
        return mk(
            VaalAdvice::Unknown,
            VaalReasonKind::MissingPrices,
            "нет надёжных цен",
            "incomplete prices",
            Vec::new(),
        );
    }

    let vaal_fresh_solid = !prices.is_stale() && vaal_conf == PriceConfidence::Solid;
    evaluate_vaal_with_prices(summary, prices, vaal_orb_ex, vaal_fresh_solid)
}

fn evaluate_vaal_with_prices(
    summary: MonolithSummary,
    prices: &dyn PriceBook,
    vaal_orb_ex: f64,
    vaal_fresh_solid: bool,
) -> VaalDecision {
    let totals = summary.totals();
    let mk = |advice, kind, ru, en, targets| {
        VaalDecision::build(advice, kind, totals, vaal_orb_ex, ru, en, targets)
    };
    let corrupted_targets = top_corrupted_targets(prices);
    let best_upgrade_ex = summary.best_upgrade.as_ref().map_or(0.0, |(_, p, _)| *p);
    let fresh_solid_inputs = vaal_fresh_solid && summary.source_pricing == SourcePricing::AllSolid;
    // Cheap LowVol source essences (< max(4x Vaal, 15 Ex)) still carry negligible downside when
    // Vaal Orb and the target outcome are fresh & Solid.
    let cheap_lowvol_ok = vaal_fresh_solid
        && summary.source_pricing == SourcePricing::LowConfidence
        && summary.total_ex < (vaal_orb_ex * 4.0).max(15.0);

    if summary.max_single_ex >= (vaal_orb_ex * 6.0).max(30.0) {
        return mk(
            VaalAdvice::Skip,
            VaalReasonKind::ExpensiveAtRisk,
            "риск потери дорогой эссенции",
            "too valuable",
            Vec::new(),
        );
    }
    if !summary.has_perfect && best_upgrade_ex < (vaal_orb_ex * 2.5).max(8.0) {
        return mk(
            VaalAdvice::Skip,
            VaalReasonKind::WeakUpgrade,
            "апгрейд дешевле Ваал",
            "low upgrade value",
            strip_target_conf(summary.best_upgrade, false),
        );
    }
    if summary.has_perfect && summary.total_ex < (vaal_orb_ex * 5.0).max(25.0) {
        let has_corrupted_targets = !corrupted_targets.is_empty();
        let raw_targets = if has_corrupted_targets {
            corrupted_targets
        } else {
            summary.best_upgrade.into_iter().collect()
        };
        let allow_vaal = fresh_solid_inputs || (cheap_lowvol_ok && has_corrupted_targets);
        return decide_vaal_with_targets(
            totals,
            vaal_orb_ex,
            allow_vaal,
            raw_targets,
            VaalReasonKind::CheapPerfect,
            "дешёвая Perfect → Corrupted",
            "cheap Perfect → Corrupted",
        );
    }
    if summary.has_upgradeable
        && best_upgrade_ex >= (vaal_orb_ex * 5.0).max(20.0)
        && summary.total_ex < (vaal_orb_ex * 4.0).max(20.0)
    {
        let raw_targets = summary
            .best_upgrade
            .into_iter()
            .map(|(n, p, c)| (shorten_essence_label(&n), p, c))
            .collect();
        let allow_vaal = fresh_solid_inputs || cheap_lowvol_ok;
        return decide_vaal_with_targets(
            totals,
            vaal_orb_ex,
            allow_vaal,
            raw_targets,
            VaalReasonKind::HighTierUpgrade,
            "выгодный апгрейд тира",
            "high tier upgrade",
        );
    }

    let risk_targets = if summary.has_perfect && !corrupted_targets.is_empty() {
        strip_target_conf(corrupted_targets, false)
    } else {
        strip_target_conf(summary.best_upgrade, true)
    };
    mk(
        VaalAdvice::Risk,
        VaalReasonKind::BorderlineRisk,
        "пограничный риск",
        "borderline risk",
        risk_targets,
    )
}

fn shorten_essence_label(name: &str) -> String {
    name.replace("Essence of ", "")
}

fn monolith_scan_rect(frame_w: u32, frame_h: u32) -> Rect {
    // Scan the upper 88% of the screen (full playable viewport above the bottom HUD globes/bar).
    let height = ((u64::from(frame_h) * 88) / 100) as u32;
    Rect {
        x: 0,
        y: 0,
        width: frame_w,
        height: height.max(1).min(frame_h),
    }
}

/// Two-pass Essence Monolith detector: Pass 1 locates the bright italic anchor line on the
/// 1440p-normalized frame, then Pass 2 re-runs `WinRT` OCR on a 2× bilinearly upscaled crop of
/// the tooltip box directly above the anchor so small blue-purple Essence lines are never dropped.
fn detect_monolith_two_pass(
    engine: &OcrEngineHandle,
    norm: &FrameSnapshot,
) -> Option<EssenceMonolithDetection> {
    let scan_rect = monolith_scan_rect(norm.width, norm.height);
    let pass1_lines = engine.recognize_lines(norm, scan_rect).ok()?;
    let pass1_det = detect_essence_monolith(&pass1_lines, norm.width, norm.height);

    let anchor_rect = pass1_det.as_ref().map(|d| d.anchor_rect).or_else(|| {
        pass1_lines
            .iter()
            .filter(|line| is_monolith_anchor_line(&line.text))
            .max_by_key(|line| line.rect.width)
            .map(|line| line.rect)
    })?;

    let left = anchor_rect.x.saturating_sub(60);
    let top = anchor_rect.y.saturating_sub(300);
    let right = anchor_rect
        .x
        .saturating_add(anchor_rect.width)
        .saturating_add(80)
        .min(norm.width);
    let bottom = anchor_rect
        .y
        .saturating_add(anchor_rect.height)
        .saturating_add(16)
        .min(norm.height);
    let crop_w = right.saturating_sub(left);
    let crop_h = bottom.saturating_sub(top);
    if crop_w < 32 || crop_h < 24 {
        return pass1_det;
    }

    let up_w = crop_w.saturating_mul(2);
    let up_h = crop_h.saturating_mul(2);
    let upscaled = resize_region_bilinear(norm, left, top, crop_w, crop_h, up_w, up_h);
    let up_rect = Rect {
        x: 0,
        y: 0,
        width: up_w,
        height: up_h,
    };
    if let Ok(up_lines) = engine.recognize_lines(&upscaled, up_rect) {
        let mapped: Vec<OcrLine> = up_lines
            .into_iter()
            .map(|line| OcrLine {
                text: line.text,
                rect: Rect {
                    x: left.saturating_add(line.rect.x / 2),
                    y: top.saturating_add(line.rect.y / 2),
                    width: line.rect.width.div_ceil(2).max(1),
                    height: line.rect.height.div_ceil(2).max(1),
                },
            })
            .collect();
        if let Some(pass2_det) = detect_essence_monolith(&mapped, norm.width, norm.height) {
            let pass1_count = pass1_det.as_ref().map_or(0, |d| d.essences.len());
            if pass2_det.essences.len() >= pass1_count {
                return Some(pass2_det);
            }
        }
    }

    pass1_det
}

fn lookup_essence_raw_quote(
    prices: &dyn PriceBook,
    essence: &ParsedEssenceLine,
) -> Option<(String, PriceQuote)> {
    prices
        .lookup_fuzzy(&essence.canonical_name)
        .or_else(|| prices.lookup_fuzzy(&essence.raw_name))
}

fn lookup_essence_quote(
    prices: &dyn PriceBook,
    essence: &ParsedEssenceLine,
) -> Option<(String, PriceQuote)> {
    let valid = |(id, q): (String, PriceQuote)| -> Option<(String, PriceQuote)> {
        (q.confidence != PriceConfidence::Unknown
            && q.chaos_or_exalt_value.is_finite()
            && q.chaos_or_exalt_value > 0.0)
            .then_some((id, q))
    };

    prices
        .lookup_fuzzy(&essence.canonical_name)
        .and_then(valid)
        .or_else(|| prices.lookup_fuzzy(&essence.raw_name).and_then(valid))
}

fn lookup_named_quote(prices: &dyn PriceBook, name: &str) -> Option<(f64, PriceConfidence)> {
    let (_, q) = prices.lookup_fuzzy(name)?;
    (q.confidence != PriceConfidence::Unknown
        && q.chaos_or_exalt_value.is_finite()
        && q.chaos_or_exalt_value > 0.0)
        .then_some((q.chaos_or_exalt_value, q.confidence))
}

fn essence_row_badge_rect(
    row_bbox: Rect,
    tooltip_left_x: u32,
    tooltip_right_x: u32,
    frame_w: u32,
    frame_h: u32,
) -> Rect {
    let badge_w = 112u32.min(frame_w.max(1));
    let badge_h = row_bbox.height.clamp(24, 32).min(frame_h.max(1));
    let preferred_x = tooltip_right_x.saturating_add(16);
    let x = if preferred_x.saturating_add(badge_w) <= frame_w {
        preferred_x
    } else {
        tooltip_left_x
            .saturating_sub(badge_w + 12)
            .min(frame_w.saturating_sub(badge_w))
    };
    let center_y = row_bbox.y.saturating_add(row_bbox.height / 2);
    let y = center_y
        .saturating_sub(badge_h / 2)
        .min(frame_h.saturating_sub(badge_h));
    Rect {
        x,
        y,
        width: badge_w,
        height: badge_h,
    }
}

fn summary_pill_rect(
    anchor_x: u32,
    anchor_bottom_y: u32,
    anchor_w: u32,
    text: &str,
    frame_w: u32,
    frame_h: u32,
) -> Rect {
    let pill_h = 32u32.min(frame_h.max(1));
    let est_w = u32::try_from(text.chars().count())
        .unwrap_or(u32::MAX)
        .saturating_mul(10)
        .saturating_add(28);
    let max_w = frame_w.saturating_sub(8).max(1);
    let width = anchor_w.max(est_w).min(max_w).max(1);
    let x = anchor_x.min(frame_w.saturating_sub(width));
    let y = anchor_bottom_y
        .saturating_add(10)
        .min(frame_h.saturating_sub(pill_h));
    Rect {
        x,
        y,
        width,
        height: pill_h,
    }
}

fn format_ex_range(
    min_ex: f64,
    max_ex: f64,
    cfg: OverlayScanConfig,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
) -> String {
    let min_str = format_price_badge(
        min_ex,
        min_ex,
        1,
        cfg.display_currency,
        div_rate,
        chaos_rate,
        false,
    );
    let max_str = format_price_badge(
        max_ex,
        max_ex,
        1,
        cfg.display_currency,
        div_rate,
        chaos_rate,
        false,
    );
    if min_str == max_str {
        return min_str;
    }
    if let (Some((min_num, min_unit)), Some((max_num, max_unit))) =
        (min_str.rsplit_once(' '), max_str.rsplit_once(' '))
        && min_unit == max_unit
    {
        return format!("{min_num}\u{2013}{max_num} {min_unit}");
    }
    format!("{min_str}\u{2013}{max_str}")
}

fn format_monolith_total_badge(
    total_min_ex: f64,
    total_max_ex: f64,
    has_suspect: bool,
    has_unknown: bool,
    cfg: OverlayScanConfig,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
) -> Option<String> {
    if !(total_min_ex.is_finite() && total_max_ex.is_finite() && total_max_ex > 0.0) {
        return None;
    }
    let plus = if has_unknown { "+" } else { "" };
    if has_suspect {
        let range = format_ex_range(total_min_ex, total_max_ex, cfg, div_rate, chaos_rate);
        Some(format!("~{range}{plus}"))
    } else {
        let exact = format_price_badge(
            total_min_ex,
            total_min_ex,
            1,
            cfg.display_currency,
            div_rate,
            chaos_rate,
            false,
        );
        Some(format!("{exact}{plus}"))
    }
}

fn format_monolith_total_tooltip(
    total_min_ex: f64,
    total_max_ex: f64,
    has_suspect: bool,
    has_unknown: bool,
) -> String {
    if !(total_min_ex.is_finite() && total_max_ex.is_finite() && total_max_ex > 0.0) {
        return "?".to_owned();
    }
    let plus = if has_unknown { "+" } else { "" };
    let r_min = (total_min_ex * 10.0).round() / 10.0;
    let r_max = (total_max_ex * 10.0).round() / 10.0;
    if has_suspect {
        format!("~{r_min:.1}\u{2013}{r_max:.1} Ex{plus}")
    } else {
        format!("{r_min:.1} Ex{plus}")
    }
}

fn format_corrupted_summary(
    summary: &MonolithSummary,
    cfg: OverlayScanConfig,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
) -> (String, Vec<String>) {
    let text = if let Some(total_str) = format_monolith_total_badge(
        summary.total_min_ex,
        summary.total_max_ex,
        summary.spread.has_suspect(),
        summary.spread.has_unknown(),
        cfg,
        div_rate,
        chaos_rate,
    ) {
        format!("Итого {total_str} | УЖЕ ОСКВЕРНЁН")
    } else {
        "УЖЕ ОСКВЕРНЁН".to_owned()
    };
    let tooltip_total = format_monolith_total_tooltip(
        summary.total_min_ex,
        summary.total_max_ex,
        summary.spread.has_suspect(),
        summary.spread.has_unknown(),
    );
    let tooltip = vec![
        format!("Монолит: {tooltip_total}"),
        "Монолит уже осквернён".to_owned(),
    ];
    (text, tooltip)
}

fn format_vaal_tooltip(decision: &VaalDecision) -> Vec<String> {
    let monolith = format_monolith_total_tooltip(
        decision.total_min_ex,
        decision.total_max_ex,
        decision.has_suspect,
        decision.has_unknown,
    );
    let header = if decision.vaal_orb_ex > 0.0 {
        format!(
            "Монолит: {monolith} · Сфера ваал: {:.1} Ex",
            decision.vaal_orb_ex
        )
    } else {
        format!("Монолит: {monolith} · Сфера ваал: ?")
    };
    vec![header, decision.reason_ru.clone()]
}

fn format_vaal_summary(
    decision: &VaalDecision,
    cfg: OverlayScanConfig,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
) -> String {
    let fmt_price = |ex: f64| -> String {
        format_price_badge(ex, ex, 1, cfg.display_currency, div_rate, chaos_rate, false)
    };
    let total_opt = format_monolith_total_badge(
        decision.total_min_ex,
        decision.total_max_ex,
        decision.has_suspect,
        decision.has_unknown,
        cfg,
        div_rate,
        chaos_rate,
    );
    let total_str = total_opt.as_deref().unwrap_or("?");
    let vaal_opt = (decision.vaal_orb_ex > 0.0).then(|| fmt_price(decision.vaal_orb_ex));
    let targets_str = format_targets(
        &decision.targets,
        cfg.display_currency,
        div_rate,
        chaos_rate,
    );

    match decision.advice {
        VaalAdvice::Vaal => {
            let vaal = vaal_opt.as_deref().unwrap_or("?");
            if targets_str.is_empty() {
                format!("Итого {total_str} | КИДАЙ ВААЛ ({vaal})")
            } else {
                format!("Итого {total_str} | КИДАЙ ВААЛ ({vaal}) → {targets_str}")
            }
        }
        VaalAdvice::Skip => match decision.reason_kind {
            VaalReasonKind::ExpensiveAtRisk => {
                let max_price = fmt_price(decision.max_single_ex.max(decision.total_ex));
                format!("Итого {total_str} | НЕ ВААЛИТЬ — риск потерять {max_price}")
            }
            VaalReasonKind::SpecialOrCorrupted => {
                format!("Итого {total_str} | НЕ ВААЛИТЬ — особая эссенция")
            }
            VaalReasonKind::WeakUpgrade => {
                let vaal = vaal_opt.as_deref().unwrap_or("?");
                format!("Итого {total_str} | НЕ ВААЛИТЬ — апгрейд дешевле Ваал ({vaal})")
            }
            _ => format!("Итого {total_str} | НЕ ВААЛИТЬ — {}", decision.reason_ru),
        },
        VaalAdvice::Risk => {
            let vaal = vaal_opt.as_deref().unwrap_or("?");
            let prefix = if decision.reason_kind == VaalReasonKind::LowConfidencePrices {
                format!("Итого {total_str} | РИСК — спорные цены (Ваал {vaal})")
            } else {
                format!("Итого {total_str} | РИСК (Ваал {vaal})")
            };
            if targets_str.is_empty() {
                prefix
            } else {
                format!("{prefix} → {targets_str}")
            }
        }
        VaalAdvice::Unknown => {
            if let Some(known_total) = total_opt {
                if let Some(vaal) = vaal_opt {
                    format!("Итого {known_total} | нет цен целей (Ваал {vaal})")
                } else {
                    format!("Итого {known_total} | РИСК — нет цены Ваал")
                }
            } else if let Some(vaal) = vaal_opt {
                format!("Нет цен (Ваал {vaal})")
            } else {
                "Нет цен для расчёта Ваал".to_owned()
            }
        }
    }
}

fn format_targets(
    targets: &[(String, f64)],
    currency: DisplayCurrency,
    div_rate: Option<f64>,
    chaos_rate: Option<f64>,
) -> String {
    if targets.is_empty() {
        return String::new();
    }
    let parts: Vec<String> = targets
        .iter()
        .map(|(name, price_ex)| {
            let p = format_price_badge(
                *price_ex, *price_ex, 1, currency, div_rate, chaos_rate, false,
            );
            format!("{name} {p}")
        })
        .collect();
    parts.join(" / ")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use poe2_core::{
        DisplayCurrency, FrameSnapshot, GameLanguage, PriceConfidence, PriceQuote, Rect,
    };
    use poe2_market::LivePriceBook;
    use poe2_vision::essence::{EssenceTier, ParsedEssenceLine};
    use poe2_vision::win_ocr::available_ocr_languages;

    use super::{EssenceModule, VaalAdvice, evaluate_vaal_advice};
    use crate::overlay_modules::{LEGEND_TEXT_RU, OverlayModule, OverlayScanConfig};

    fn now_unix_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1_700_000_000, |d| d.as_secs())
    }

    fn mock_quote(price_ex: f64, div_rate: f64) -> PriceQuote {
        PriceQuote {
            chaos_or_exalt_value: price_ex,
            divine_value: Some(price_ex / div_rate),
            confidence: PriceConfidence::Solid,
            sources: vec!["mock".to_owned()],
            note: None,
            diverging_range_ex: None,
        }
    }

    fn build_essence_book(entries: &[(&str, &str, f64)]) -> LivePriceBook {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for &(id, name, price) in entries {
            quotes.insert(id.to_owned(), mock_quote(price, 150.0));
            names.insert(id.to_owned(), name.to_owned());
        }
        LivePriceBook::new(
            "TestLeague",
            now_unix_secs(),
            150.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true)
    }

    fn mk_parsed(name: &str, tier: EssenceTier, family: &str) -> ParsedEssenceLine {
        ParsedEssenceLine {
            raw_name: name.to_owned(),
            canonical_name: name.to_owned(),
            tier,
            family: family.to_owned(),
            bbox: Rect {
                x: 400,
                y: 350,
                width: 300,
                height: 24,
            },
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

    fn has_en_ocr() -> bool {
        available_ocr_languages()
            .iter()
            .any(|t| t.to_ascii_lowercase().starts_with("en"))
    }

    #[test]
    fn vaal_advisor_covers_all_five_decision_cases_and_risk() {
        let book = build_essence_book(&[
            ("vaal", "Vaal Orb", 2.0),
            (
                "perfect-essence-of-sorcery",
                "Perfect Essence of Sorcery",
                2.2,
            ),
            (
                "greater-essence-of-sorcery",
                "Greater Essence of Sorcery",
                0.8,
            ),
            (
                "perfect-essence-of-battle",
                "Perfect Essence of Battle",
                85.0,
            ),
            (
                "greater-essence-of-battle",
                "Greater Essence of Battle",
                3.0,
            ),
            ("essence-of-the-abyss", "Essence of the Abyss", 5.0),
            ("essence-of-hysteria", "Essence of Hysteria", 400.0),
            ("essence-of-horror", "Essence of Horror", 105.0),
            ("essence-of-insanity", "Essence of Insanity", 40.0),
            ("essence-of-delirium", "Essence of Delirium", 55.0),
            (
                "perfect-essence-of-body",
                "Perfect Essence of the Body",
                14.0,
            ),
            (
                "perfect-essence-of-flames",
                "Perfect Essence of Flames",
                14.0,
            ),
        ]);

        // 1. Cheap Perfect Sorcery -> Vaal (aiming at Hysteria / Horror)
        let d1 = evaluate_vaal_advice(
            &[mk_parsed(
                "Perfect Essence of Sorcery",
                EssenceTier::Perfect,
                "Sorcery",
            )],
            &book,
        );
        assert_eq!(d1.advice, VaalAdvice::Vaal);
        assert_eq!(d1.targets.len(), 2);
        assert_eq!(d1.targets[0].0, "Hysteria");
        assert_eq!(d1.targets[1].0, "Horror");

        // 2. Expensive Perfect Battle (85 Ex) -> Skip
        let d2 = evaluate_vaal_advice(
            &[mk_parsed(
                "Perfect Essence of Battle",
                EssenceTier::Perfect,
                "Battle",
            )],
            &book,
        );
        assert_eq!(d2.advice, VaalAdvice::Skip);

        // 3. Cheap Greater Battle (3 Ex) -> Perfect Battle (85 Ex) -> Vaal
        let d3 = evaluate_vaal_advice(
            &[mk_parsed(
                "Greater Essence of Battle",
                EssenceTier::Greater,
                "Battle",
            )],
            &book,
        );
        assert_eq!(d3.advice, VaalAdvice::Vaal);
        assert_eq!(d3.targets[0].0, "Perfect Battle");
        assert!((d3.targets[0].1 - 85.0).abs() < 1e-6);

        // 4. Cheap Greater Sorcery -> Perfect Sorcery (2.2 Ex < threshold) -> Skip
        let d4 = evaluate_vaal_advice(
            &[mk_parsed(
                "Greater Essence of Sorcery",
                EssenceTier::Greater,
                "Sorcery",
            )],
            &book,
        );
        assert_eq!(d4.advice, VaalAdvice::Skip);

        // 5. Special Essence of the Abyss -> Skip
        let d5 = evaluate_vaal_advice(
            &[mk_parsed(
                "Essence of the Abyss",
                EssenceTier::Special,
                "the Abyss",
            )],
            &book,
        );
        assert_eq!(d5.advice, VaalAdvice::Skip);

        // 6. Borderline total (28 Ex >= 25 Ex cap, each < 30 Ex) -> Risk
        let d6 = evaluate_vaal_advice(
            &[
                mk_parsed(
                    "Perfect Essence of the Body",
                    EssenceTier::Perfect,
                    "the Body",
                ),
                mk_parsed("Perfect Essence of Flames", EssenceTier::Perfect, "Flames"),
            ],
            &book,
        );
        assert_eq!(d6.advice, VaalAdvice::Risk);
    }

    fn build_essence_book_conf(
        entries: &[(&str, &str, f64, PriceConfidence)],
        fetched_unix_secs: u64,
    ) -> LivePriceBook {
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        for &(id, name, price, confidence) in entries {
            quotes.insert(
                id.to_owned(),
                PriceQuote {
                    confidence,
                    ..mock_quote(price, 150.0)
                },
            );
            names.insert(id.to_owned(), name.to_owned());
        }
        LivePriceBook::new(
            "TestLeague",
            fetched_unix_secs,
            150.0,
            quotes,
            names,
            Vec::new(),
        )
        .with_scout_available(true)
    }

    #[test]
    fn vaal_advisor_returns_unknown_on_empty_book_or_missing_suspect_prices() {
        let now = now_unix_secs();
        let empty_book = build_essence_book_conf(&[], now);
        let perfect_sorcery = vec![mk_parsed(
            "Perfect Essence of Sorcery",
            EssenceTier::Perfect,
            "Sorcery",
        )];

        // Empty price book + 1 Perfect Essence MUST return Unknown (NEVER Vaal / КИДАЙ ВААЛ!).
        let empty_dec = evaluate_vaal_advice(&perfect_sorcery, &empty_book);
        assert_eq!(empty_dec.advice, VaalAdvice::Unknown);
        assert!((empty_dec.vaal_orb_ex - 0.0).abs() < f64::EPSILON);
        let ru_summary = super::format_vaal_summary(
            &empty_dec,
            OverlayScanConfig {
                language: GameLanguage::En,
                ..OverlayScanConfig::default()
            },
            None,
            None,
        );
        assert_eq!(ru_summary, "Нет цен для расчёта Ваал");
        assert!(!ru_summary.contains("КИДАЙ ВААЛ"));
        assert!(!ru_summary.contains('★'));

        // Missing Vaal Orb price even with priced Perfect Essence + Hysteria -> Unknown.
        let no_vaal_book = build_essence_book(&[
            (
                "perfect-essence-of-sorcery",
                "Perfect Essence of Sorcery",
                2.2,
            ),
            ("essence-of-hysteria", "Essence of Hysteria", 400.0),
        ]);
        assert_eq!(
            evaluate_vaal_advice(&perfect_sorcery, &no_vaal_book).advice,
            VaalAdvice::Unknown
        );

        // Suspect source essence -> Unknown (never Vaal).
        let suspect_book = build_essence_book_conf(
            &[
                ("vaal", "Vaal Orb", 2.0, PriceConfidence::Solid),
                (
                    "perfect-essence-of-sorcery",
                    "Perfect Essence of Sorcery",
                    2.2,
                    PriceConfidence::Suspect,
                ),
                (
                    "essence-of-hysteria",
                    "Essence of Hysteria",
                    400.0,
                    PriceConfidence::Solid,
                ),
            ],
            now,
        );
        assert_eq!(
            evaluate_vaal_advice(&perfect_sorcery, &suspect_book).advice,
            VaalAdvice::Unknown
        );

        // Fresh LowVol Vaal Orb -> downgrades Vaal to Risk (never Solid/rank 1 Vaal).
        let lowvol_book = build_essence_book_conf(
            &[
                ("vaal", "Vaal Orb", 2.0, PriceConfidence::LowVol),
                (
                    "perfect-essence-of-sorcery",
                    "Perfect Essence of Sorcery",
                    2.2,
                    PriceConfidence::Solid,
                ),
                (
                    "essence-of-hysteria",
                    "Essence of Hysteria",
                    400.0,
                    PriceConfidence::Solid,
                ),
            ],
            now,
        );
        assert_eq!(
            evaluate_vaal_advice(&perfect_sorcery, &lowvol_book).advice,
            VaalAdvice::Risk
        );

        // Stale book -> never returns Vaal (LivePriceBook downgrades stale quotes -> Unknown).
        let stale_book = build_essence_book_conf(
            &[
                ("vaal", "Vaal Orb", 2.0, PriceConfidence::Solid),
                (
                    "perfect-essence-of-sorcery",
                    "Perfect Essence of Sorcery",
                    2.2,
                    PriceConfidence::Solid,
                ),
                (
                    "essence-of-hysteria",
                    "Essence of Hysteria",
                    400.0,
                    PriceConfidence::Solid,
                ),
            ],
            1000,
        );
        assert_eq!(
            evaluate_vaal_advice(&perfect_sorcery, &stale_book).advice,
            VaalAdvice::Unknown
        );
    }

    #[test]
    fn real_fixture_single_essence_monolith_ocr_and_advice() {
        if !has_en_ocr() {
            return;
        }
        let frame = load_image_snapshot(&fixture_path("en/essence_monolith_sample.jpg"));
        let book = build_essence_book(&[
            ("vaal", "Vaal Orb", 2.0),
            (
                "perfect-essence-of-sorcery",
                "Perfect Essence of Sorcery",
                2.2,
            ),
            ("essence-of-hysteria", "Essence of Hysteria", 400.0),
            ("essence-of-horror", "Essence of Horror", 105.0),
        ]);

        let module = EssenceModule::new(GameLanguage::En, true, 0.0);
        let det = module
            .detect_on_frame(&frame, GameLanguage::En)
            .expect("must detect single Essence monolith on essence_monolith_sample.jpg");
        assert!(!det.is_corrupted);
        let names: Vec<&str> = det
            .essences
            .iter()
            .map(|e| e.canonical_name.as_str())
            .collect();
        assert_eq!(names, vec!["Perfect Essence of Sorcery"]);

        let anns = module.analyze(&frame, &book);
        assert_eq!(
            anns.len(),
            2,
            "expected row + summary (no legend): {anns:?}"
        );
        assert_eq!(anns[0].badge_text, "2.2 Ex");
        assert!(
            anns[1].badge_text.contains("КИДАЙ ВААЛ (2 Ex)")
                && anns[1].badge_text.contains("Hysteria"),
            "unexpected summary badge: {}",
            anns[1].badge_text
        );
        assert_eq!(anns[1].highlight_rank, Some(1));
        assert!(!anns.iter().any(|a| a.badge_text == LEGEND_TEXT_RU));

        let anns_with_legend = module.analyze_with_config(
            &frame,
            &book,
            OverlayScanConfig {
                language: GameLanguage::En,
                display_currency: DisplayCurrency::Exalted,
                show_unknown_badges: true,
                show_legend: true,
                min_display_ex: 0.0,
            },
        );
        assert_eq!(
            anns_with_legend.len(),
            3,
            "expected row + summary + legend: {anns_with_legend:?}"
        );
        assert_eq!(anns_with_legend[2].badge_text, LEGEND_TEXT_RU);

        for ann in &anns_with_legend {
            assert!(ann.rect.width > 0 && ann.rect.height > 0);
            assert!(ann.rect.x + ann.rect.width <= frame.width);
            assert!(ann.rect.y + ann.rect.height <= frame.height);
        }
    }

    #[test]
    fn real_fixture_multi_essence_monolith_ocr_and_advice() {
        if !has_en_ocr() {
            return;
        }
        let frame = load_image_snapshot(&fixture_path("en/essence_monolith_multi_sample.jpg"));
        let book = build_essence_book(&[
            ("vaal", "Vaal Orb", 2.0),
            (
                "greater-essence-of-the-body",
                "Greater Essence of the Body",
                1.5,
            ),
            (
                "greater-essence-of-insulation",
                "Greater Essence of Insulation",
                1.0,
            ),
            (
                "greater-essence-of-flames",
                "Greater Essence of Flames",
                1.2,
            ),
            (
                "perfect-essence-of-insulation",
                "Perfect Essence of Insulation",
                3.0,
            ),
            ("essence-of-hysteria", "Essence of Hysteria", 400.0),
            ("essence-of-horror", "Essence of Horror", 105.0),
        ]);

        let module = EssenceModule::with_config(OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Exalted,
            show_unknown_badges: true,
            show_legend: false,
            min_display_ex: 0.0,
        });
        let det = module
            .detect_on_frame(&frame, GameLanguage::En)
            .expect("must detect multi Essence monolith on essence_monolith_multi_sample.jpg");
        assert!(!det.is_corrupted);
        let names: Vec<&str> = det
            .essences
            .iter()
            .map(|e| e.canonical_name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "Greater Essence of the Body",
                "Greater Essence of Insulation",
                "Greater Essence of Flames",
                "Perfect Essence of Insulation",
            ]
        );

        let anns = module.analyze(&frame, &book);
        assert_eq!(
            anns.len(),
            5,
            "expected 4 essence pills + 1 Vaal summary pill: {anns:?}"
        );
        assert!(
            anns[4].badge_text.contains("КИДАЙ ВААЛ (2 Ex)"),
            "expected Russian VAAL recommendation for cheap 4-essence monolith with Perfect: {}",
            anns[4].badge_text
        );
    }

    #[test]
    fn real_fixture_corrupted_essence_monolith_ocr_and_summary() {
        if !has_en_ocr() {
            return;
        }
        let frame = load_image_snapshot(&fixture_path("en/essence_monolith_corrupted_sample.jpg"));
        let book = build_essence_book(&[
            ("vaal", "Vaal Orb", 2.0),
            (
                "greater-essence-of-the-infinite",
                "Greater Essence of the Infinite",
                1.2,
            ),
            (
                "greater-essence-of-enhancement",
                "Greater Essence of Enhancement",
                1.8,
            ),
            (
                "perfect-essence-of-enhancement",
                "Perfect Essence of Enhancement",
                90.0,
            ),
        ]);

        let module = EssenceModule::new(GameLanguage::En, true, 0.0);
        let det = module.detect_on_frame(&frame, GameLanguage::En).expect(
            "must detect corrupted Essence monolith on essence_monolith_corrupted_sample.jpg",
        );
        assert!(
            det.is_corrupted,
            "expected CORRUPTED marker to be detected on essence_monolith_corrupted_sample.jpg"
        );
        let names: Vec<&str> = det
            .essences
            .iter()
            .map(|e| e.canonical_name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "Greater Essence of the Infinite",
                "Greater Essence of Enhancement",
            ]
        );

        let anns = module.analyze(&frame, &book);
        assert_eq!(
            anns.len(),
            3,
            "expected 2 essence pills + 1 already-corrupted summary pill: {anns:?}"
        );
        let summary = &anns[2];
        assert_eq!(summary.badge_text, "Итого 3 Ex | УЖЕ ОСКВЕРНЁН");
        assert_eq!(summary.confidence, PriceConfidence::Unknown);
        assert_eq!(summary.highlight_rank, None);
        assert!(!summary.badge_text.contains('★'));
        assert!(!summary.badge_text.contains("ВААЛ"));

        let empty_book = build_essence_book(&[]);
        let empty_anns = module.analyze(&frame, &empty_book);
        assert_eq!(empty_anns.len(), 3);
        assert_eq!(empty_anns[2].badge_text, "УЖЕ ОСКВЕРНЁН");
        assert_eq!(empty_anns[2].confidence, PriceConfidence::Unknown);
        assert_eq!(empty_anns[2].highlight_rank, None);
    }

    #[test]
    fn vaal_advisor_allows_mixed_solid_and_illiquid_trash_and_formats_russian_summary() {
        let now = now_unix_secs();
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert(
            "perfect-essence-of-the-mind".to_owned(),
            mock_quote(6.6, 265.0),
        );
        names.insert(
            "perfect-essence-of-the-mind".to_owned(),
            "Perfect Essence of the Mind".to_owned(),
        );
        quotes.insert(
            "greater-essence-of-the-mind".to_owned(),
            PriceQuote {
                chaos_or_exalt_value: 0.0,
                divine_value: None,
                confidence: PriceConfidence::Unknown,
                sources: vec!["poe.ninja".to_owned()],
                note: Some("illiquid market: 3 ex turnover across 1 source(s)".to_owned()),
                diverging_range_ex: None,
            },
        );
        names.insert(
            "greater-essence-of-the-mind".to_owned(),
            "Greater Essence of the Mind".to_owned(),
        );
        quotes.insert("vaal".to_owned(), mock_quote(4.0, 265.0));
        names.insert("vaal".to_owned(), "Vaal Orb".to_owned());
        quotes.insert("essence-of-hysteria".to_owned(), mock_quote(400.0, 265.0));
        names.insert(
            "essence-of-hysteria".to_owned(),
            "Essence of Hysteria".to_owned(),
        );
        quotes.insert("essence-of-horror".to_owned(), mock_quote(105.0, 265.0));
        names.insert(
            "essence-of-horror".to_owned(),
            "Essence of Horror".to_owned(),
        );

        let book = LivePriceBook::new("TestLeague", now, 265.0, quotes, names, Vec::new())
            .with_scout_available(true);

        let monolith = vec![
            mk_parsed(
                "Perfect Essence of the Mind",
                EssenceTier::Perfect,
                "the Mind",
            ),
            mk_parsed(
                "Greater Essence of the Mind",
                EssenceTier::Greater,
                "the Mind",
            ),
        ];

        let dec = evaluate_vaal_advice(&monolith, &book);
        assert_eq!(dec.advice, VaalAdvice::Vaal);
        assert!((dec.total_ex - 6.6).abs() < 1e-6);
        assert!((dec.vaal_orb_ex - 4.0).abs() < 1e-6);

        let en_client_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Auto,
            ..OverlayScanConfig::default()
        };
        let summary = super::format_vaal_summary(&dec, en_client_cfg, Some(265.0), Some(14.0));
        assert_eq!(
            summary,
            "Итого 6.6 Ex | КИДАЙ ВААЛ (4 Ex) → Hysteria 1.5 Div / Horror 7.5 Ch"
        );
    }

    #[test]
    fn vaal_advisor_allows_cheap_lowvol_perfect_and_shows_risk_targets() {
        let now = now_unix_secs();
        let auto_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Auto,
            ..OverlayScanConfig::default()
        };

        // 1. Cheap LowVol Perfect Essence (2.3 Ex) + Solid Vaal (4.4 Ex) + Solid Corrupted targets -> Vaal!
        let perfect_lowvol_book = build_essence_book_conf(
            &[
                ("vaal", "Vaal Orb", 4.4, PriceConfidence::Solid),
                (
                    "perfect-essence-of-the-infinite",
                    "Perfect Essence of the Infinite",
                    2.3,
                    PriceConfidence::LowVol,
                ),
                (
                    "essence-of-hysteria",
                    "Essence of Hysteria",
                    400.0,
                    PriceConfidence::Solid,
                ),
                (
                    "essence-of-horror",
                    "Essence of Horror",
                    105.0,
                    PriceConfidence::Solid,
                ),
            ],
            now,
        );
        let inf_dec = evaluate_vaal_advice(
            &[mk_parsed(
                "Perfect Essence of the Infinite",
                EssenceTier::Perfect,
                "the Infinite",
            )],
            &perfect_lowvol_book,
        );
        assert_eq!(inf_dec.advice, VaalAdvice::Vaal);
        let inf_summary = super::format_vaal_summary(&inf_dec, auto_cfg, Some(265.0), Some(14.0));
        assert!(
            inf_summary.contains("КИДАЙ ВААЛ (4.4 Ex) → Hysteria")
                && inf_summary.contains("Horror"),
            "unexpected cheap LowVol Perfect summary: {inf_summary}"
        );

        // 2. Risk with LowConfidencePrices (e.g. LowVol Vaal Orb) MUST still show `→ targets`.
        let lowvol_vaal_book = build_essence_book_conf(
            &[
                ("vaal", "Vaal Orb", 4.4, PriceConfidence::LowVol),
                (
                    "perfect-essence-of-the-infinite",
                    "Perfect Essence of the Infinite",
                    2.3,
                    PriceConfidence::Solid,
                ),
                (
                    "essence-of-hysteria",
                    "Essence of Hysteria",
                    400.0,
                    PriceConfidence::Solid,
                ),
                (
                    "essence-of-horror",
                    "Essence of Horror",
                    105.0,
                    PriceConfidence::Solid,
                ),
            ],
            now,
        );
        let risk_dec = evaluate_vaal_advice(
            &[mk_parsed(
                "Perfect Essence of the Infinite",
                EssenceTier::Perfect,
                "the Infinite",
            )],
            &lowvol_vaal_book,
        );
        assert_eq!(risk_dec.advice, VaalAdvice::Risk);
        let risk_summary = super::format_vaal_summary(&risk_dec, auto_cfg, Some(265.0), Some(14.0));
        assert!(
            risk_summary.contains("РИСК — спорные цены (Ваал 4.4 Ex) → Hysteria")
                && risk_summary.contains("Horror"),
            "Risk summary must append targets when known: {risk_summary}"
        );
    }

    #[test]
    fn vaal_advisor_allows_cheap_lowvol_three_greater_monolith_upgrade_to_solid_perfect() {
        let now = now_unix_secs();
        let auto_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Auto,
            ..OverlayScanConfig::default()
        };
        let three_greater_book = build_essence_book_conf(
            &[
                ("vaal", "Vaal Orb", 4.4, PriceConfidence::Solid),
                (
                    "greater-essence-of-thawing",
                    "Greater Essence of Thawing",
                    5.1,
                    PriceConfidence::Solid,
                ),
                (
                    "greater-essence-of-the-body",
                    "Greater Essence of the Body",
                    1.4,
                    PriceConfidence::LowVol,
                ),
                (
                    "greater-essence-of-battle",
                    "Greater Essence of Battle",
                    0.3,
                    PriceConfidence::LowVol,
                ),
                (
                    "perfect-essence-of-battle",
                    "Perfect Essence of Battle",
                    85.0,
                    PriceConfidence::Solid,
                ),
            ],
            now,
        );
        let three_greater_monolith = vec![
            mk_parsed(
                "Greater Essence of Thawing",
                EssenceTier::Greater,
                "Thawing",
            ),
            mk_parsed(
                "Greater Essence of the Body",
                EssenceTier::Greater,
                "the Body",
            ),
            mk_parsed("Greater Essence of Battle", EssenceTier::Greater, "Battle"),
        ];
        let upgrade_dec = evaluate_vaal_advice(&three_greater_monolith, &three_greater_book);
        assert_eq!(upgrade_dec.advice, VaalAdvice::Vaal);
        assert!(
            upgrade_dec
                .targets
                .iter()
                .any(|(name, _)| name.contains("Battle")),
            "expected Battle target, got {:?}",
            upgrade_dec.targets
        );
        let upgrade_summary =
            super::format_vaal_summary(&upgrade_dec, auto_cfg, Some(265.0), Some(14.0));
        assert!(
            upgrade_summary.contains("КИДАЙ ВААЛ (4.4 Ex) → Perfect Battle"),
            "unexpected 3-greater summary: {upgrade_summary}"
        );
    }

    #[test]
    fn real_fixture_three_greater_essence_monolith_two_pass_ocr_recovers_all_three_lines() {
        if !has_en_ocr() {
            return;
        }
        let frame = load_image_snapshot(&fixture_path(
            "en/essence_monolith_three_greater_sample.jpg",
        ));
        let module = EssenceModule::new(GameLanguage::En, true, 0.0);
        let det = module.detect_on_frame(&frame, GameLanguage::En).expect(
            "must detect 3-greater Essence monolith on essence_monolith_three_greater_sample.jpg",
        );
        assert!(!det.is_corrupted);
        let names: Vec<&str> = det
            .essences
            .iter()
            .map(|e| e.canonical_name.as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "Greater Essence of Thawing",
                "Greater Essence of the Body",
                "Greater Essence of Battle",
            ]
        );
    }

    fn suspect_quote_with_range(midpoint_ex: f64, min_ex: f64, max_ex: f64) -> PriceQuote {
        PriceQuote {
            chaos_or_exalt_value: midpoint_ex,
            divine_value: Some(midpoint_ex / 265.0),
            confidence: PriceConfidence::Suspect,
            sources: vec!["poe.ninja".to_owned(), "poe2scout".to_owned()],
            note: Some(format!(
                "diverging: {min_ex:.1}\u{2013}{max_ex:.1} Ex (source divergence)"
            )),
            diverging_range_ex: Some((min_ex, max_ex)),
        }
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn suspect_monolith_shows_range_risk_never_no_prices_or_vaal() {
        let now = now_unix_secs();
        let auto_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Auto,
            ..OverlayScanConfig::default()
        };

        // 1. Single Suspect Perfect Essence of the Infinite (1.84–4.44 Ex) + Solid Vaal (4.1 Ex)
        //    + Solid Hysteria/Horror: MUST show range + РИСК (never "Нет цен", never "КИДАЙ ВААЛ").
        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert("vaal".to_owned(), mock_quote(4.1, 265.0));
        names.insert("vaal".to_owned(), "Vaal Orb".to_owned());
        quotes.insert(
            "perfect-essence-of-the-infinite".to_owned(),
            suspect_quote_with_range(3.15, 1.84, 4.44),
        );
        names.insert(
            "perfect-essence-of-the-infinite".to_owned(),
            "Perfect Essence of the Infinite".to_owned(),
        );
        quotes.insert("essence-of-hysteria".to_owned(), mock_quote(400.0, 265.0));
        names.insert(
            "essence-of-hysteria".to_owned(),
            "Essence of Hysteria".to_owned(),
        );
        quotes.insert("essence-of-horror".to_owned(), mock_quote(105.0, 265.0));
        names.insert(
            "essence-of-horror".to_owned(),
            "Essence of Horror".to_owned(),
        );
        // Solid essence with fractional tail (1.04 Ex) to verify summation in Ex before rounding.
        quotes.insert(
            "greater-essence-of-sorcery".to_owned(),
            mock_quote(1.04, 265.0),
        );
        names.insert(
            "greater-essence-of-sorcery".to_owned(),
            "Greater Essence of Sorcery".to_owned(),
        );
        quotes.insert(
            "perfect-essence-of-sorcery".to_owned(),
            suspect_quote_with_range(1.54, 1.04, 2.04),
        );
        names.insert(
            "perfect-essence-of-sorcery".to_owned(),
            "Perfect Essence of Sorcery".to_owned(),
        );
        // Very cheap Suspect Perfect Essence (0.20–0.50 Ex) to ensure cheap_lowvol_ok never fires.
        quotes.insert(
            "perfect-essence-of-flames".to_owned(),
            suspect_quote_with_range(0.35, 0.20, 0.50),
        );
        names.insert(
            "perfect-essence-of-flames".to_owned(),
            "Perfect Essence of Flames".to_owned(),
        );
        // Solid 7.0 Ex essence to test mixed-unit Auto range (8.84 Ex – 11.44 Ex / 8 Ex – 1.5 Ch).
        quotes.insert(
            "greater-essence-of-battle".to_owned(),
            mock_quote(10.0, 265.0),
        );
        names.insert(
            "greater-essence-of-battle".to_owned(),
            "Greater Essence of Battle".to_owned(),
        );
        let book = LivePriceBook::new("TestLeague", now, 265.0, quotes, names, Vec::new())
            .with_scout_available(true);

        let single_inf = vec![mk_parsed(
            "Perfect Essence of the Infinite",
            EssenceTier::Perfect,
            "the Infinite",
        )];
        let dec = evaluate_vaal_advice(&single_inf, &book);
        assert_eq!(dec.advice, VaalAdvice::Risk);
        assert!(dec.has_suspect);
        assert!(!dec.has_unknown);
        let summary = super::format_vaal_summary(&dec, auto_cfg, Some(265.0), Some(14.0));
        assert_eq!(
            summary,
            "Итого ~1.8\u{2013}4.4 Ex | РИСК — спорные цены (Ваал 4.1 Ex)"
        );
        assert!(!summary.contains("Нет цен"));
        assert!(!summary.contains("КИДАЙ ВААЛ"));
        let tooltip = super::format_vaal_tooltip(&dec);
        assert_eq!(
            tooltip[0],
            "Монолит: ~1.8\u{2013}4.4 Ex · Сфера ваал: 4.1 Ex"
        );

        // 2. Suspect + Solid sums in Ex BEFORE rounding (1.04 + 1.04 = 2.08 -> 2.1,
        //    1.04 + 2.04 = 3.08 -> 3.1; rounding first would falsely yield 2–3 Ex).
        let solid_plus_suspect = vec![
            mk_parsed(
                "Greater Essence of Sorcery",
                EssenceTier::Greater,
                "Sorcery",
            ),
            mk_parsed(
                "Perfect Essence of Sorcery",
                EssenceTier::Perfect,
                "Sorcery",
            ),
        ];
        let dec_combo = evaluate_vaal_advice(&solid_plus_suspect, &book);
        assert_eq!(dec_combo.advice, VaalAdvice::Risk);
        assert!((dec_combo.total_min_ex - 2.08).abs() < 1e-9);
        assert!((dec_combo.total_max_ex - 3.08).abs() < 1e-9);
        assert_eq!(
            super::format_vaal_summary(&dec_combo, auto_cfg, Some(265.0), Some(14.0)),
            "Итого ~2.1\u{2013}3.1 Ex | РИСК — спорные цены (Ваал 4.1 Ex)"
        );

        // Mixed-unit Auto formatting: Solid 10.0 Ex + Suspect 1.84–4.44 Ex => 11.84 Ex – 14.44 Ex
        // With chaos_rate = 14.0: min = "12 Ex", max = "1 Ch" -> "~12 Ex–1 Ch".
        let mixed_units = vec![
            mk_parsed("Greater Essence of Battle", EssenceTier::Greater, "Battle"),
            mk_parsed(
                "Perfect Essence of the Infinite",
                EssenceTier::Perfect,
                "the Infinite",
            ),
        ];
        let dec_mixed = evaluate_vaal_advice(&mixed_units, &book);
        assert_eq!(
            super::format_vaal_summary(&dec_mixed, auto_cfg, Some(265.0), Some(14.0)),
            "Итого ~12 Ex\u{2013}1 Ch | РИСК — спорные цены (Ваал 4.1 Ex)"
        );

        // 3. Suspect + Unknown combination: shows range with '+' and РИСК (never "Нет цен").
        let suspect_plus_unknown = vec![
            mk_parsed(
                "Perfect Essence of the Infinite",
                EssenceTier::Perfect,
                "the Infinite",
            ),
            mk_parsed(
                "Greater Essence of Mystery",
                EssenceTier::Greater,
                "Mystery",
            ),
        ];
        let dec_partial = evaluate_vaal_advice(&suspect_plus_unknown, &book);
        assert_eq!(dec_partial.advice, VaalAdvice::Risk);
        assert!(dec_partial.has_suspect);
        assert!(dec_partial.has_unknown);
        let partial_summary =
            super::format_vaal_summary(&dec_partial, auto_cfg, Some(265.0), Some(14.0));
        assert_eq!(
            partial_summary,
            "Итого ~1.8\u{2013}4.4 Ex+ | РИСК — спорные цены (Ваал 4.1 Ex)"
        );
        assert!(!partial_summary.contains("Нет цен"));
        assert!(!partial_summary.contains("КИДАЙ ВААЛ"));

        // 3b. Solid + Unknown combination: shows known sum with '+' and РИСК (never "Нет цен").
        let solid_plus_unknown = vec![
            mk_parsed("Greater Essence of Battle", EssenceTier::Greater, "Battle"),
            mk_parsed(
                "Greater Essence of Mystery",
                EssenceTier::Greater,
                "Mystery",
            ),
        ];
        let dec_solid_partial = evaluate_vaal_advice(&solid_plus_unknown, &book);
        assert_eq!(dec_solid_partial.advice, VaalAdvice::Risk);
        assert!(!dec_solid_partial.has_suspect);
        assert!(dec_solid_partial.has_unknown);
        assert_eq!(
            super::format_vaal_summary(&dec_solid_partial, auto_cfg, Some(265.0), Some(14.0)),
            "Итого 10 Ex+ | РИСК — спорные цены (Ваал 4.1 Ex)"
        );

        // 4. Suspect on CORRUPTED monolith -> "Итого ~1.8–4.4 Ex | УЖЕ ОСКВЕРНЁН".
        let corrupted_summary = super::summarize_monolith(&single_inf, &book);
        let (corrupted_text, corrupted_tooltip) =
            super::format_corrupted_summary(&corrupted_summary, auto_cfg, Some(265.0), Some(14.0));
        assert_eq!(corrupted_text, "Итого ~1.8\u{2013}4.4 Ex | УЖЕ ОСКВЕРНЁН");
        assert_eq!(corrupted_tooltip[0], "Монолит: ~1.8\u{2013}4.4 Ex");

        // 5. Very cheap Suspect Perfect Essence MUST NOT trigger cheap_lowvol_ok -> КИДАЙ ВААЛ.
        let cheap_suspect = vec![mk_parsed(
            "Perfect Essence of Flames",
            EssenceTier::Perfect,
            "Flames",
        )];
        let dec_cheap = evaluate_vaal_advice(&cheap_suspect, &book);
        assert_eq!(dec_cheap.advice, VaalAdvice::Risk);
        let cheap_summary =
            super::format_vaal_summary(&dec_cheap, auto_cfg, Some(265.0), Some(14.0));
        assert!(!cheap_summary.contains("КИДАЙ ВААЛ"));
        assert!(cheap_summary.contains("РИСК — спорные цены"));
    }

    #[test]
    fn missing_or_suspect_vaal_orb_preserves_solid_and_suspect_monolith_totals() {
        let now = now_unix_secs();
        let auto_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Auto,
            ..OverlayScanConfig::default()
        };

        let solid_monolith = vec![mk_parsed(
            "Perfect Essence of Sorcery",
            EssenceTier::Perfect,
            "Sorcery",
        )];
        let suspect_monolith = vec![mk_parsed(
            "Perfect Essence of the Infinite",
            EssenceTier::Perfect,
            "the Infinite",
        )];

        // 1. Missing Vaal Orb price on Solid (5.1 Ex) and Suspect (1.84–4.44 Ex) monoliths.
        let mut no_vaal_quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        no_vaal_quotes.insert(
            "perfect-essence-of-sorcery".to_owned(),
            mock_quote(5.1, 265.0),
        );
        names.insert(
            "perfect-essence-of-sorcery".to_owned(),
            "Perfect Essence of Sorcery".to_owned(),
        );
        no_vaal_quotes.insert(
            "perfect-essence-of-the-infinite".to_owned(),
            suspect_quote_with_range(3.15, 1.84, 4.44),
        );
        names.insert(
            "perfect-essence-of-the-infinite".to_owned(),
            "Perfect Essence of the Infinite".to_owned(),
        );
        let no_vaal_book = LivePriceBook::new(
            "TestLeague",
            now,
            265.0,
            no_vaal_quotes.clone(),
            names.clone(),
            Vec::new(),
        )
        .with_scout_available(true);

        let dec_solid_no_vaal = evaluate_vaal_advice(&solid_monolith, &no_vaal_book);
        assert_eq!(dec_solid_no_vaal.advice, VaalAdvice::Unknown);
        assert_eq!(
            super::format_vaal_summary(&dec_solid_no_vaal, auto_cfg, Some(265.0), Some(14.0)),
            "Итого 5.1 Ex | РИСК — нет цены Ваал"
        );
        let tip_solid = super::format_vaal_tooltip(&dec_solid_no_vaal);
        assert_eq!(tip_solid[0], "Монолит: 5.1 Ex · Сфера ваал: ?");
        assert_eq!(tip_solid[1], "нет цены Сферы ваал");

        let dec_suspect_no_vaal = evaluate_vaal_advice(&suspect_monolith, &no_vaal_book);
        assert_eq!(dec_suspect_no_vaal.advice, VaalAdvice::Unknown);
        assert_eq!(
            super::format_vaal_summary(&dec_suspect_no_vaal, auto_cfg, Some(265.0), Some(14.0)),
            "Итого ~1.8\u{2013}4.4 Ex | РИСК — нет цены Ваал"
        );

        // 2. Suspect Vaal Orb price on Solid and Suspect monoliths.
        let mut suspect_vaal_quotes = no_vaal_quotes;
        suspect_vaal_quotes.insert("vaal".to_owned(), suspect_quote_with_range(3.5, 2.0, 5.0));
        let mut suspect_vaal_names = names;
        suspect_vaal_names.insert("vaal".to_owned(), "Vaal Orb".to_owned());
        let suspect_vaal_book = LivePriceBook::new(
            "TestLeague",
            now,
            265.0,
            suspect_vaal_quotes,
            suspect_vaal_names,
            Vec::new(),
        )
        .with_scout_available(true);

        let dec_solid_suspect_vaal = evaluate_vaal_advice(&solid_monolith, &suspect_vaal_book);
        assert_eq!(dec_solid_suspect_vaal.advice, VaalAdvice::Unknown);
        assert_eq!(
            super::format_vaal_summary(&dec_solid_suspect_vaal, auto_cfg, Some(265.0), Some(14.0)),
            "Итого 5.1 Ex | РИСК — нет цены Ваал"
        );
        let tip_suspect_vaal = super::format_vaal_tooltip(&dec_solid_suspect_vaal);
        assert_eq!(tip_suspect_vaal[0], "Монолит: 5.1 Ex · Сфера ваал: ?");
        assert_eq!(tip_suspect_vaal[1], "спорная цена Сферы ваал");

        let dec_suspect_suspect_vaal = evaluate_vaal_advice(&suspect_monolith, &suspect_vaal_book);
        assert_eq!(dec_suspect_suspect_vaal.advice, VaalAdvice::Unknown);
        assert_eq!(
            super::format_vaal_summary(
                &dec_suspect_suspect_vaal,
                auto_cfg,
                Some(265.0),
                Some(14.0)
            ),
            "Итого ~1.8\u{2013}4.4 Ex | РИСК — нет цены Ваал"
        );
    }

    #[test]
    fn unrounded_diverging_range_avoids_note_rounding_sum_drift() {
        let now = now_unix_secs();
        let auto_cfg = OverlayScanConfig {
            language: GameLanguage::En,
            display_currency: DisplayCurrency::Auto,
            ..OverlayScanConfig::default()
        };

        let mut quotes = BTreeMap::new();
        let mut names = BTreeMap::new();
        quotes.insert("vaal".to_owned(), mock_quote(4.1, 265.0));
        names.insert("vaal".to_owned(), "Vaal Orb".to_owned());
        // Rounded note says "1.0–4.0 Ex", exact diverging_range_ex carries (1.04, 4.04).
        quotes.insert(
            "perfect-essence-of-the-infinite".to_owned(),
            PriceQuote {
                chaos_or_exalt_value: 2.54,
                divine_value: Some(2.54 / 265.0),
                confidence: PriceConfidence::Suspect,
                sources: vec!["poe.ninja".to_owned(), "poe2scout".to_owned()],
                note: Some(
                    "diverging: 1.0\u{2013}4.0 Ex (source divergence 3.88x; poe.ninja=1.0, poe2scout=4.0)"
                        .to_owned(),
                ),
                diverging_range_ex: Some((1.04, 4.04)),
            },
        );
        names.insert(
            "perfect-essence-of-the-infinite".to_owned(),
            "Perfect Essence of the Infinite".to_owned(),
        );
        quotes.insert(
            "greater-essence-of-sorcery".to_owned(),
            mock_quote(1.04, 265.0),
        );
        names.insert(
            "greater-essence-of-sorcery".to_owned(),
            "Greater Essence of Sorcery".to_owned(),
        );
        let book = LivePriceBook::new("TestLeague", now, 265.0, quotes, names, Vec::new())
            .with_scout_available(true);

        let monolith = vec![
            mk_parsed(
                "Perfect Essence of the Infinite",
                EssenceTier::Perfect,
                "the Infinite",
            ),
            mk_parsed(
                "Greater Essence of Sorcery",
                EssenceTier::Greater,
                "Sorcery",
            ),
        ];
        let dec = evaluate_vaal_advice(&monolith, &book);
        assert_eq!(dec.advice, VaalAdvice::Risk);
        assert!((dec.total_min_ex - 2.08).abs() < 1e-9);
        assert!((dec.total_max_ex - 5.08).abs() < 1e-9);
        assert_eq!(
            super::format_vaal_summary(&dec, auto_cfg, Some(265.0), Some(14.0)),
            "Итого ~2.1\u{2013}5.1 Ex | РИСК — спорные цены (Ваал 4.1 Ex)"
        );
    }

    #[cfg(windows)]
    #[test]
    fn ocr_cache_never_poisons_missing_language_and_clears() {
        let module = EssenceModule::default();

        let auto = module.get_or_init_ocr(GameLanguage::Auto);
        assert!(auto.is_some());
        assert!(module.ocr_engine.lock().unwrap().is_some());
        module.clear_ocr_cache();
        assert!(module.ocr_engine.lock().unwrap().is_none());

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
            let cached_lang = module
                .ocr_engine
                .lock()
                .unwrap()
                .as_ref()
                .map(|(lang, _)| *lang);
            assert_ne!(
                cached_lang,
                Some(missing),
                "missing language {missing:?} must not be cached under its own key"
            );
        }
    }
}

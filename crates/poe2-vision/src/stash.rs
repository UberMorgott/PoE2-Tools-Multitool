//! Any-Tab Stash, Quad Stash, Inventory, Merchant/Trade, and Specialty Tab panel detector,
//! parallel zero-noise icon matcher, and original-resolution stack OCR pipeline.

use poe2_core::{FrameSnapshot, ItemSlotSize, Rect};
use rayon::prelude::*;

use crate::game_view::{NormalizedView, crop_rgba, normalize_to_1440};
use crate::ritual::{
    ALL_SLOT_SIZES, GridMaps, IconMatch, IconMatchConfig, NOMINAL_CELL_PX_1440, PreparedIcon,
    PreparedIconBank, SlotMatchOutcome, SlotTint, TieredCurrencyInfo, TieredItemFamily,
    VisualConfidence, compute_cell_stats, compute_grid_maps, estimate_empty_reference, frame_px,
    match_slot_icon_in_frame_with_bank_outcome, patch_l1_diff, score_seam_line,
};
use crate::win_ocr::{
    StackOcrReading, StackRead, TierNumeralMode, TierNumeralRead, pixel_luma,
    read_stack_count_detailed, read_tier_numeral_with_mode,
};

/// Structural panel category detected on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StashPanelKind {
    /// Standard 12×12 stash tab (~70.18px pitch at 1440p).
    RegularStash,
    /// Quad 24×24 stash tab (~35.09px pitch at 1440p).
    QuadStash,
    /// Player 12×5 inventory grid on the right side of the screen.
    Inventory,
    /// General rectangular trade, merchant, or vendor grid (`5..=24` × `4..=24`).
    TradeOrMerchant,
    /// Irregular specialty tab (Currency, Essence, Delirium, Socketables) composed of framed `1x1` slots.
    SpecialtyTab,
    /// Centered `REWARD — Select One Reward` popup with `2..=8` horizontal framed item slots.
    RewardModal,
}

/// Detected stash, inventory, merchant, specialty, or reward-modal panel in client pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DetectedPanel {
    pub kind: StashPanelKind,
    pub rect_client: Rect,
    /// Grid column count (`0` for irregular [`StashPanelKind::SpecialtyTab`] and [`StashPanelKind::RewardModal`]).
    pub cols: u8,
    /// Grid row count (`0` for irregular [`StashPanelKind::SpecialtyTab`] and [`StashPanelKind::RewardModal`]).
    pub rows: u8,
    /// Cell width in client pixels.
    pub cell_w: f64,
    /// Cell height in client pixels.
    pub cell_h: f64,
}

/// Identification outcome for an accepted stash/inventory slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StashMatchKind {
    /// Confidently identified single canonical item ID.
    Single(String),
    /// Multiple direct Omen shape-doppelgänger canonical IDs when color tie-break could not safely pick one.
    AmbiguousOmens(Vec<String>),
}

/// Confirmed high-confidence item detected inside a stash, inventory, merchant, or specialty panel.
#[derive(Debug, Clone, PartialEq)]
pub struct StashSlotMatch {
    /// Bounding rectangle in original client pixel coordinates.
    pub rect: Rect,
    pub panel_kind: StashPanelKind,
    pub match_kind: StashMatchKind,
    pub is_stackable: bool,
    pub is_unique: bool,
    pub stack: StackOcrReading,
    pub score: f32,
    pub runner_up_margin: f32,
    /// `true` when shared-art tiered currency / Uncut Gem ambiguity was resolved via
    /// bottom-right Roman tier numeral OCR (`read_tier_numeral_with_mode`).
    pub tier_resolved: bool,
}

/// Aggregate result of [`scan_stash_frame`].
#[derive(Debug, Clone, PartialEq)]
pub struct StashScanResult {
    pub panels: Vec<DetectedPanel>,
    pub slots: Vec<StashSlotMatch>,
}

/// Configuration for [`scan_stash_frame`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct StashScanConfig {
    /// Client-coordinate regions to skip (e.g. an already-detected Ritual Favours grid).
    pub exclude_rects: Vec<Rect>,
    /// Template matching thresholds (only [`VisualConfidence::High`] matches are emitted).
    pub match_config: IconMatchConfig,
    /// When `true`, detect ONLY the player's right-side 12×5 [`StashPanelKind::Inventory`] grid
    /// (zero `RegularStash`, `QuadStash`, `TradeOrMerchant`, `SpecialtyTab`, or `RewardModal` panels).
    pub inventory_only: bool,
}

/// Whitelist classification for a matched template in [`scan_stash_frame`].
///
/// Negative base-art competitors can remain in [`PreparedIconBank`] to suppress false positives
/// on rare/magic items and then be silently rejected via `allowed: false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StashItemPolicy {
    pub allowed: bool,
    pub is_stackable: bool,
    pub is_unique: bool,
}

impl StashItemPolicy {
    /// Allows a stackable currency/consumable item (triggers original-resolution stack OCR).
    #[must_use]
    pub const fn allow_stackable() -> Self {
        Self {
            allowed: true,
            is_stackable: true,
            is_unique: false,
        }
    }

    /// Allows a Unique item (skips stack OCR).
    #[must_use]
    pub const fn allow_unique() -> Self {
        Self {
            allowed: true,
            is_stackable: false,
            is_unique: true,
        }
    }

    /// Silently rejects a negative/base-art competitor or non-whitelisted item.
    #[must_use]
    pub const fn reject() -> Self {
        Self {
            allowed: false,
            is_stackable: false,
            is_unique: false,
        }
    }
}

/// Default whitelist policy derived directly from [`PreparedIcon`] metadata (`is_stackable || is_unique`).
#[must_use]
pub const fn default_stash_item_policy(icon: &PreparedIcon) -> StashItemPolicy {
    StashItemPolicy {
        allowed: icon.is_stackable || icon.is_unique,
        is_stackable: icon.is_stackable,
        is_unique: icon.is_unique,
    }
}

// ============================================================================
// 1. Structural Multi-Panel Detector (12x12, 24x24 Quad, 12x5 Inv, Merchant, Specialty)
// ============================================================================

const QUAD_CELL_PX_1440: f64 = NOMINAL_CELL_PX_1440 * 0.5;
const MIN_GENERAL_COLS: u8 = 5;
const MAX_GENERAL_COLS: u8 = 24;
const MIN_GENERAL_ROWS: u8 = 4;
const MAX_GENERAL_ROWS: u8 = 24;
/// Vertical ceiling at 1440p above the bottom action bar / flasks / tribute HUD.
const BOTTOM_HUD_Y_1440: usize = 1180;

/// Resolves a high-score `1x1` shared-art match for tiered currency orbs (`Transmutation`,
/// `Augmentation`, `Regal`, `Exalted`, `Chaos`) or Uncut Gems (`Support` `I`..`V`, `Skill`
/// `I`..`XX`, `Spirit` `IV`..`XX`) by reading the bottom-right Roman tier numeral on the
/// original-resolution crop (`orig_crop`).
///
/// Fails closed (`None`) if visual score/margin is below the high thresholds, if any same-art
/// template in `templates` lies outside the same family, if `read_tier_numeral_with_mode` returns
/// [`TierNumeralRead::Uncertain`] or an unmapped tier, or if the target tier with matching art is
/// not uniquely present in `templates`.
#[must_use]
pub fn resolve_tiered_1x1_match<'a>(
    orig_crop: &FrameSnapshot,
    matched: &IconMatch,
    templates: &'a [PreparedIcon],
    min_high_score: f32,
    min_high_margin: f32,
) -> Option<&'a PreparedIcon> {
    if matched.score < min_high_score || matched.effective_margin < min_high_margin {
        return None;
    }

    let winner = templates.iter().find(|t| {
        t.slot_size == ItemSlotSize::ONE_BY_ONE && t.canonical_id == matched.canonical_id
    })?;
    let family = winner.tiered_info()?.family;

    // Ensure every same-art 1x1 template in the bank belongs to this same tiered family so no
    // unrelated shared-art doppelgänger can slip through.
    for other in templates {
        if other.slot_size == ItemSlotSize::ONE_BY_ONE
            && winner.has_same_art(other)
            && other.tiered_info()?.family != family
        {
            return None;
        }
    }

    let mode = match family {
        TieredItemFamily::UncutSkillGem | TieredItemFamily::UncutSpiritGem => {
            TierNumeralMode::Extended
        }
        TieredItemFamily::UncutSupportGem
        | TieredItemFamily::Transmutation
        | TieredItemFamily::Augmentation
        | TieredItemFamily::Regal
        | TieredItemFamily::Exalted
        | TieredItemFamily::Chaos => TierNumeralMode::Short,
    };

    let target_tier = match (family, read_tier_numeral_with_mode(orig_crop, mode)) {
        (TieredItemFamily::UncutSupportGem, TierNumeralRead::Roman(n @ 1..=5))
        | (TieredItemFamily::UncutSkillGem, TierNumeralRead::Roman(n @ 1..=20))
        | (TieredItemFamily::UncutSpiritGem, TierNumeralRead::Roman(n @ 4..=20)) => n,
        (
            TieredItemFamily::UncutSupportGem
            | TieredItemFamily::UncutSkillGem
            | TieredItemFamily::UncutSpiritGem,
            _,
        ) => return None,
        (_, TierNumeralRead::None) => 0,
        (_, TierNumeralRead::Roman(2)) => 2,
        (_, TierNumeralRead::Roman(3)) => 3,
        (_, TierNumeralRead::Roman(_) | TierNumeralRead::Uncertain) => return None,
    };

    let target = TieredCurrencyInfo {
        family,
        tier: target_tier,
    };
    let mut exact: Option<&'a PreparedIcon> = None;
    for tmpl in templates {
        if tmpl.slot_size == ItemSlotSize::ONE_BY_ONE
            && tmpl.tiered_info() == Some(target)
            && winner.has_same_art(tmpl)
        {
            if exact.is_some() {
                return None;
            }
            exact = Some(tmpl);
        }
    }
    exact
}

#[derive(Debug, Clone)]
struct DetectedPanelInternal {
    panel: DetectedPanel,
    ref_origin_x: f64,
    ref_origin_y: f64,
    ref_cell_w: f64,
    ref_cell_h: f64,
    ref_bounds: Rect,
    /// Individual framed `1x1` slot rectangles (in 1440p coords) for [`StashPanelKind::SpecialtyTab`]
    /// and [`StashPanelKind::RewardModal`].
    irregular_slots: Vec<Rect>,
}

impl DetectedPanelInternal {
    #[inline]
    fn span_ref_rect(&self, col: u8, row: u8, cols: u8, rows: u8) -> Rect {
        let x0 = (self.ref_origin_x + f64::from(col) * self.ref_cell_w)
            .round()
            .max(0.0) as u32;
        let y0 = (self.ref_origin_y + f64::from(row) * self.ref_cell_h)
            .round()
            .max(0.0) as u32;
        let x1 = (self.ref_origin_x + f64::from(col.saturating_add(cols)) * self.ref_cell_w)
            .round()
            .max(0.0) as u32;
        let y1 = (self.ref_origin_y + f64::from(row.saturating_add(rows)) * self.ref_cell_h)
            .round()
            .max(0.0) as u32;
        Rect {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0).max(1),
            height: y1.saturating_sub(y0).max(1),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct GridScore {
    score: f64,
    contrast_ratio: f64,
    v_active: usize,
    h_active: usize,
}

#[inline]
fn rect_intersection_area(a: Rect, b: Rect) -> u64 {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = a.x.saturating_add(a.width).min(b.x.saturating_add(b.width));
    let y1 =
        a.y.saturating_add(a.height)
            .min(b.y.saturating_add(b.height));
    if x1 <= x0 || y1 <= y0 {
        0
    } else {
        u64::from(x1 - x0) * u64::from(y1 - y0)
    }
}

#[inline]
fn rects_overlap_significantly(a: Rect, b: Rect) -> bool {
    let inter = rect_intersection_area(a, b);
    if inter == 0 {
        return false;
    }
    let area_a = u64::from(a.width) * u64::from(a.height);
    let area_b = u64::from(b.width) * u64::from(b.height);
    let min_area = area_a.min(area_b).max(1);
    inter * 5 >= min_area
}

#[inline]
fn overlaps_any(rect: Rect, blocked: &[Rect]) -> bool {
    blocked
        .iter()
        .any(|&b| rects_overlap_significantly(rect, b))
}

#[inline]
fn make_ref_rect(ox: f64, oy: f64, cols: u8, rows: u8, cell_w: f64, cell_h: f64) -> Rect {
    Rect {
        x: ox.round().max(0.0) as u32,
        y: oy.round().max(0.0) as u32,
        width: (cell_w * f64::from(cols)).round().max(1.0) as u32,
        height: (cell_h * f64::from(rows)).round().max(1.0) as u32,
    }
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn score_regular_grid(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    cols: u8,
    rows: u8,
    cell_w: f64,
    cell_h: f64,
    slack: usize,
) -> Option<GridScore> {
    let grid_w = (cell_w * f64::from(cols)).round() as usize;
    let grid_h = (cell_h * f64::from(rows)).round() as usize;
    let x0 = ox.round().max(0.0) as usize;
    let y0 = oy.round().max(0.0) as usize;
    let x1 = x0 + grid_w;
    let y1 = y0 + grid_h;
    if grid_w < 64
        || grid_h < 64
        || x1 + slack >= maps.w
        || y1 + slack >= maps.h
        || x0 < slack
        || y0 < slack
    {
        return None;
    }

    let grid_dark = maps.dark_frac(x0, y0, x1, y1);
    if grid_dark < 0.10 {
        return None;
    }

    let active_thresh = if cell_w < 44.0 || cell_h < 44.0 {
        1.15
    } else {
        1.40
    };

    let mut v_on = 0.0f64;
    let mut v_active = 0usize;
    for k in 0..=usize::from(cols) {
        let lx = (ox + (k as f64) * cell_w).round() as usize;
        let mut best = 0u32;
        for dx in lx.saturating_sub(slack)..=(lx + slack).min(maps.w - 1) {
            best = best.max(maps.v_seg(dx, y0, y1));
        }
        let per_px = f64::from(best) / (grid_h as f64);
        if per_px >= active_thresh {
            v_active += 1;
        }
        let weight = if k == 0 || k == usize::from(cols) {
            0.75
        } else {
            1.0
        };
        v_on += per_px * weight;
    }

    let mut h_on = 0.0f64;
    let mut h_active = 0usize;
    let mut best_ly = Vec::with_capacity(usize::from(rows) + 1);
    let outer_h_slack = slack.max(6);
    for k in 0..=usize::from(rows) {
        let ly = (oy + (k as f64) * cell_h).round() as usize;
        let mut best = 0u32;
        let mut peak_row = ly;
        let (dy_lo, dy_hi) = if k == 0 {
            (
                ly.saturating_sub(outer_h_slack),
                (ly + slack).min(maps.h - 1),
            )
        } else if k == usize::from(rows) {
            (
                ly.saturating_sub(slack),
                (ly + outer_h_slack).min(maps.h - 1),
            )
        } else {
            (ly.saturating_sub(slack), (ly + slack).min(maps.h - 1))
        };
        for dy in dy_lo..=dy_hi {
            let seg = maps.h_seg(dy, x0, x1);
            if seg > best {
                best = seg;
                peak_row = dy;
            }
        }
        best_ly.push(peak_row);
        let per_px = f64::from(best) / (grid_w as f64);
        if per_px >= active_thresh {
            h_active += 1;
        }
        let weight = if k == 0 || k == usize::from(rows) {
            0.75
        } else {
            1.0
        };
        h_on += per_px * weight;
    }

    // Verify outer columns contain actual horizontal gridlines (rejects bezel shift) and outer
    // rows contain actual vertical gridlines (rejects partial overlap with taller non-grid UI).
    let col0_x1 = ((ox + cell_w).round() as usize).min(x1);
    let col_last_x0 = ((ox + f64::from(cols - 1) * cell_w).round() as usize).max(x0);
    let col0_h = mean_h_across_rows(maps, &best_ly, x0, col0_x1);
    let col_last_h = mean_h_across_rows(maps, &best_ly, col_last_x0, x1);
    if col0_h.min(col_last_h) < 1.8 {
        return None;
    }

    let row0_y1 = ((oy + cell_h).round() as usize).min(y1);
    let row_last_y0 = ((oy + f64::from(rows - 1) * cell_h).round() as usize).max(y0);
    let min_v_row_lines = ((usize::from(cols.saturating_sub(1)) * 4).div_ceil(10)).max(2);
    let band_slack = slack.max(1);
    if count_active_v_in_band(
        maps,
        ox,
        cols,
        cell_w,
        y0,
        row0_y1,
        band_slack,
        active_thresh,
    ) < min_v_row_lines
        || count_active_v_in_band(
            maps,
            ox,
            cols,
            cell_w,
            row_last_y0,
            y1,
            band_slack,
            active_thresh,
        ) < min_v_row_lines
    {
        return None;
    }

    let mut v_off = 0.0f64;
    for k in 0..usize::from(cols) {
        let mx = (ox + ((k as f64) + 0.5) * cell_w).round() as usize;
        v_off += f64::from(maps.v_seg(mx, y0, y1)) / (grid_h as f64);
    }
    let mut h_off = 0.0f64;
    for k in 0..usize::from(rows) {
        let my = (oy + ((k as f64) + 0.5) * cell_h).round() as usize;
        h_off += f64::from(maps.h_seg(my, x0, x1)) / (grid_w as f64);
    }

    let v_weight_sum = f64::from(cols - 1) + 1.5;
    let h_weight_sum = f64::from(rows - 1) + 1.5;
    let mean_on = (v_on + h_on) / (v_weight_sum + h_weight_sum);
    let mean_off = (v_off + h_off) / f64::from(cols + rows);
    let contrast_ratio = mean_on / (mean_off + 0.55);

    let periodicity =
        (v_active as f64 / f64::from(cols + 1)) * (h_active as f64 / f64::from(rows + 1));
    let score = (mean_on - mean_off * 0.80).max(0.0) * periodicity * (0.55 + 0.45 * grid_dark);

    Some(GridScore {
        score,
        contrast_ratio,
        v_active,
        h_active,
    })
}

#[inline]
fn mean_h_across_rows(maps: &GridMaps, rows_y: &[usize], cx0: usize, cx1: usize) -> f64 {
    if cx1 <= cx0 || rows_y.is_empty() {
        return 0.0;
    }
    let cw = (cx1 - cx0) as f64;
    let sum: f64 = rows_y
        .iter()
        .map(|&ly| f64::from(maps.h_seg(ly, cx0, cx1)) / cw)
        .sum();
    sum / (rows_y.len() as f64)
}

#[allow(clippy::too_many_arguments)]
fn count_active_v_in_band(
    maps: &GridMaps,
    ox: f64,
    cols: u8,
    cell_w: f64,
    y0: usize,
    y1: usize,
    slack: usize,
    thresh: f64,
) -> usize {
    if y1 <= y0 + 2 {
        return 0;
    }
    let band_h = (y1 - y0) as f64;
    let mut active = 0usize;
    for k in 1..usize::from(cols) {
        let lx = (ox + (k as f64) * cell_w).round() as usize;
        let mut best = 0u32;
        for dx in lx.saturating_sub(slack)..=(lx + slack).min(maps.w - 1) {
            best = best.max(maps.v_seg(dx, y0, y1));
        }
        if f64::from(best) / band_h >= thresh {
            active += 1;
        }
    }
    active
}

/// Verifies that every single row strip of a candidate grid has internal vertical gridline support,
/// preventing grids from extending into empty floor, title bars, or non-grid UI panels.
#[allow(clippy::too_many_arguments)]
fn all_rows_have_grid_support(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    cols: u8,
    rows: u8,
    cell_w: f64,
    cell_h: f64,
    thresh: f64,
) -> bool {
    let min_active = ((usize::from(cols.saturating_sub(1)) * 4).div_ceil(10)).max(2);
    for r in 0..usize::from(rows) {
        let ry0 = (oy + (r as f64) * cell_h).round().max(0.0) as usize;
        let ry1 = (oy + ((r + 1) as f64) * cell_h)
            .round()
            .min((maps.h - 1) as f64) as usize;
        // Trim a small vertical inset so an adjacent row's shifted outer bezel (up to 6px) cannot
        // bleed vertical edge energy into an empty phantom row (e.g. 12x11 vendor -> 12x12 stash).
        let inset = (ry1.saturating_sub(ry0) / 10).min(6);
        if count_active_v_in_band(
            maps,
            ox,
            cols,
            cell_w,
            ry0.saturating_add(inset),
            ry1.saturating_sub(inset),
            1,
            thresh,
        ) < min_active
        {
            return false;
        }
    }
    true
}

/// Verifies that every single column strip of a candidate grid has internal horizontal gridline
/// support, preventing separated sub-grids (e.g. Rune/Socketables tabs) from masquerading as a
/// contiguous rectangular merchant/trade grid.
#[allow(clippy::too_many_arguments)]
fn all_cols_have_grid_support(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    cols: u8,
    rows: u8,
    cell_w: f64,
    cell_h: f64,
    thresh: f64,
) -> bool {
    let min_active = ((usize::from(rows.saturating_sub(1)) * 5).div_ceil(10)).max(2);
    for c in 0..usize::from(cols) {
        let cx0 = (ox + (c as f64) * cell_w).round().max(0.0) as usize;
        let cx1 = (ox + ((c + 1) as f64) * cell_w)
            .round()
            .min((maps.w - 1) as f64) as usize;
        if cx1 <= cx0 + 2 {
            return false;
        }
        let band_w = (cx1 - cx0) as f64;
        let mut active = 0usize;
        for r in 1..usize::from(rows) {
            let ly = (oy + (r as f64) * cell_h).round() as usize;
            let mut best = 0u32;
            for dy in ly.saturating_sub(1)..=(ly + 1).min(maps.h - 1) {
                best = best.max(maps.h_seg(dy, cx0, cx1));
            }
            if f64::from(best) / band_w >= thresh {
                active += 1;
            }
        }
        if active < min_active {
            return false;
        }
    }
    true
}

/// Checks whether another grid row continues immediately above or below `(ox, oy, cols, rows)`.
#[allow(clippy::too_many_arguments)]
fn has_continuing_row(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    cols: u8,
    rows: u8,
    cell_w: f64,
    cell_h: f64,
    below: bool,
) -> bool {
    let slack = 2usize;
    let x0 = ox.round().max(0.0) as usize;
    let grid_w = (cell_w * f64::from(cols)).round() as usize;
    let x1 = x0 + grid_w;
    if x1 + slack >= maps.w {
        return false;
    }

    let (y_edge, y_start, y_end) = if below {
        let y1 = (oy + f64::from(rows) * cell_h).round() as usize;
        let y_next = (oy + f64::from(rows + 1) * cell_h).round() as usize;
        if y_next + slack >= maps.h || y_next <= y1 + 4 {
            return false;
        }
        (y_next, y1, y_next)
    } else {
        if oy < cell_h + (slack as f64) {
            return false;
        }
        let y0 = oy.round() as usize;
        let y_prev = (oy - cell_h).round() as usize;
        if y0 <= y_prev + 4 {
            return false;
        }
        (y_prev, y_prev, y0)
    };

    if maps.dark_frac(x0, y_start, x1, y_end) < 0.25 {
        return false;
    }

    let mut h_best = 0u32;
    for dy in y_edge.saturating_sub(slack)..=(y_edge + slack).min(maps.h - 1) {
        h_best = h_best.max(maps.h_seg(dy, x0, x1));
    }
    if f64::from(h_best) / (grid_w.max(1) as f64) < 3.5 {
        return false;
    }

    let mut v_active = 0usize;
    for k in 1..usize::from(cols) {
        let lx = (ox + (k as f64) * cell_w).round() as usize;
        let mut best = 0u32;
        for dx in lx.saturating_sub(slack)..=(lx + slack).min(maps.w - 1) {
            best = best.max(maps.v_seg(dx, y_start, y_end));
        }
        if f64::from(best) / cell_h >= 3.5 {
            v_active += 1;
        }
    }
    v_active * 2 >= usize::from(cols)
}

/// Checks whether a candidate `~842x842` stash square is a 24×24 Quad Stash vs 12×12 Regular Stash
/// by comparing internal even-line, odd-line, and quarter-cell ridge periodicity.
#[allow(clippy::similar_names)]
fn classify_12_vs_24_periodicity(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    total_w: f64,
    total_h: f64,
) -> Option<StashPanelKind> {
    let x0 = ox.round().max(0.0) as usize;
    let y0 = oy.round().max(0.0) as usize;
    let gw = total_w.round() as usize;
    let gh = total_h.round() as usize;
    let x1 = x0 + gw;
    let y1 = y0 + gh;
    if x0 < 2 || y0 < 2 || x1 + 2 >= maps.w || y1 + 2 >= maps.h {
        return None;
    }

    let cw24 = total_w / 24.0;
    let ch24 = total_h / 24.0;
    let slack = 1usize;

    let mut even_sum = 0.0f64;
    let mut odd_sum = 0.0f64;
    let mut odd_v_active = 0usize;
    let mut odd_h_active = 0usize;

    for k in 0..=24usize {
        let lx = (ox + (k as f64) * cw24).round() as usize;
        let mut best_v = 0u32;
        for dx in lx.saturating_sub(slack)..=(lx + slack).min(maps.w - 1) {
            best_v = best_v.max(maps.v_seg(dx, y0, y1));
        }
        let v_per_px = f64::from(best_v) / (gh as f64);

        let ly = (oy + (k as f64) * ch24).round() as usize;
        let mut best_h = 0u32;
        for dy in ly.saturating_sub(slack)..=(ly + slack).min(maps.h - 1) {
            best_h = best_h.max(maps.h_seg(dy, x0, x1));
        }
        let h_per_px = f64::from(best_h) / (gw as f64);

        if k % 2 == 0 {
            even_sum += v_per_px + h_per_px;
        } else {
            odd_sum += v_per_px + h_per_px;
            if v_per_px >= 1.15 {
                odd_v_active += 1;
            }
            if h_per_px >= 1.15 {
                odd_h_active += 1;
            }
        }
    }

    let mut qtr_sum = 0.0f64;
    for k in 0..24usize {
        let mx = (ox + ((k as f64) + 0.5) * cw24).round() as usize;
        let my = (oy + ((k as f64) + 0.5) * ch24).round() as usize;
        qtr_sum += f64::from(maps.v_seg(mx, y0, y1)) / (gh as f64);
        qtr_sum += f64::from(maps.h_seg(my, x0, x1)) / (gw as f64);
    }

    let even_mean = even_sum / 26.0;
    let odd_mean = odd_sum / 24.0;
    let qtr_mean = qtr_sum / 48.0;

    if odd_mean >= 0.45 * even_mean
        && odd_mean >= 1.55 * (qtr_mean + 0.35)
        && odd_v_active >= 7
        && odd_h_active >= 7
    {
        Some(StashPanelKind::QuadStash)
    } else if even_mean >= 1.65 * (odd_mean + 0.35) {
        Some(StashPanelKind::RegularStash)
    } else {
        None
    }
}

/// Refines origin and cell pitch for a `(cols, rows)` regular grid around coarse seed `(sx, sy)`.
#[allow(clippy::too_many_arguments, clippy::similar_names)]
fn refine_regular_grid(
    maps: &GridMaps,
    sx: usize,
    sy: usize,
    cols: u8,
    rows: u8,
    nom_pitch: f64,
    x_min: usize,
    x_max: usize,
    y_min: usize,
    y_max: usize,
) -> Option<(f64, f64, f64, f64, GridScore)> {
    let mut local_x = sx as f64;
    let mut local_y = sy as f64;
    let mut local_best = -1.0f64;

    let x_lo = sx.saturating_sub(8).max(x_min);
    let x_hi = (sx + 8).min(x_max);
    let y_lo = sy.saturating_sub(8).max(y_min);
    let y_hi = (sy + 8).min(y_max);

    for ry in y_lo..=y_hi {
        for rx in x_lo..=x_hi {
            if let Some(gs) = score_regular_grid(
                maps, rx as f64, ry as f64, cols, rows, nom_pitch, nom_pitch, 1,
            ) && gs.score > local_best
            {
                local_best = gs.score;
                local_x = rx as f64;
                local_y = ry as f64;
            }
        }
    }
    if local_best <= 0.0 {
        return None;
    }

    // Joint 2D ±2px origin snap at 0px slack so a 1px Stage-1 tie in Y cannot block X refinement
    // on sharp 1px gridlines (and vice versa).
    let mut best_gs: Option<GridScore> = None;
    let mut best_ox = local_x;
    let mut best_oy = local_y;
    let mut best_cw = nom_pitch;
    let mut best_ch = nom_pitch;

    for dy in -2..=2 {
        let oy = local_y + f64::from(dy);
        for dx in -2..=2 {
            let ox = local_x + f64::from(dx);
            if let Some(gs) = score_regular_grid(maps, ox, oy, cols, rows, nom_pitch, nom_pitch, 0)
                && best_gs.is_none_or(|cur| gs.score > cur.score)
            {
                best_gs = Some(gs);
                best_ox = ox;
                best_oy = oy;
            }
        }
    }
    let snapped_x = best_ox;
    let snapped_y = best_oy;

    let step = if nom_pitch < 45.0 { 0.1 } else { 0.2 };
    for ci in -8..=8 {
        let cw = nom_pitch + f64::from(ci) * step;
        for oi in -2..=2 {
            let ox = snapped_x + f64::from(oi);
            if let Some(gs) = score_regular_grid(maps, ox, best_oy, cols, rows, cw, best_ch, 0)
                && best_gs.is_none_or(|cur| gs.score > cur.score)
            {
                best_gs = Some(gs);
                best_ox = ox;
                best_cw = cw;
            }
        }
    }
    for ci in -8..=8 {
        let ch = nom_pitch + f64::from(ci) * step;
        for oi in -2..=2 {
            let oy = snapped_y + f64::from(oi);
            if let Some(gs) = score_regular_grid(maps, best_ox, oy, cols, rows, best_cw, ch, 0)
                && best_gs.is_none_or(|cur| gs.score > cur.score)
            {
                best_gs = Some(gs);
                best_oy = oy;
                best_ch = ch;
            }
        }
    }

    best_gs.map(|gs| (best_ox, best_oy, best_cw, best_ch, gs))
}

fn collect_non_overlapping_seeds(
    mut peaks: Vec<(f64, usize, usize)>,
    min_dist: usize,
    limit: usize,
) -> Vec<(usize, usize)> {
    peaks.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let mut seeds: Vec<(usize, usize)> = Vec::new();
    for &(_, px, py) in &peaks {
        if seeds
            .iter()
            .all(|&(sx, sy)| sx.abs_diff(px) > min_dist || sy.abs_diff(py) > min_dist)
        {
            seeds.push((px, py));
            if seeds.len() >= limit {
                break;
            }
        }
    }
    seeds
}

/// Detects canonical 12×12 Regular Stash and 24×24 Quad Stash panels, strictly disambiguated
/// by internal even/odd/quarter gridline periodicity.
#[allow(clippy::too_many_lines)]
fn detect_stash_12_or_24(
    maps: &GridMaps,
    view: &NormalizedView,
    blocked: &[Rect],
) -> Vec<DetectedPanelInternal> {
    let nom_box = (NOMINAL_CELL_PX_1440 * 12.0).round() as usize;
    if maps.w <= nom_box + 8 || maps.h <= nom_box + 8 {
        return Vec::new();
    }

    let x_min = 4usize;
    // PoE 2 Stash / Quad Stash panels sit on the left half of the viewport (never overlapping
    // the right-side Equipment Paperdoll + Inventory column).
    let x_max = (maps.w / 2).min(maps.w.saturating_sub(nom_box + 4));
    let y_min = 60usize.min(maps.h.saturating_sub(nom_box + 4));
    let y_max = maps.h.saturating_sub(nom_box + 4);

    // Search both 12x12 (~70.18px) and 24x24 (~35.09px) seeds over the ~842x842 outer box.
    let mut peaks_12 = Vec::new();
    let mut peaks_24 = Vec::new();
    let mut y = y_min;
    while y <= y_max {
        let mut x = x_min;
        while x <= x_max {
            let cand_rect = Rect {
                x: x as u32,
                y: y as u32,
                width: nom_box as u32,
                height: nom_box as u32,
            };
            if !overlaps_any(cand_rect, blocked) {
                if let Some(gs) = score_regular_grid(
                    maps,
                    x as f64,
                    y as f64,
                    12,
                    12,
                    NOMINAL_CELL_PX_1440,
                    NOMINAL_CELL_PX_1440,
                    3,
                ) && gs.v_active >= 8
                    && gs.h_active >= 8
                    && gs.score > 0.6
                {
                    peaks_12.push((gs.score, x, y));
                }
                if let Some(gs) = score_regular_grid(
                    maps,
                    x as f64,
                    y as f64,
                    24,
                    24,
                    QUAD_CELL_PX_1440,
                    QUAD_CELL_PX_1440,
                    3,
                ) && gs.v_active >= 16
                    && gs.h_active >= 16
                    && gs.score > 0.6
                {
                    peaks_24.push((gs.score, x, y));
                }
            }
            x += 6;
        }
        y += 6;
    }

    let seeds_24 = collect_non_overlapping_seeds(peaks_24, 29, 5);
    let seeds_12 = collect_non_overlapping_seeds(peaks_12, 60, 5);

    let mut out: Vec<DetectedPanelInternal> = Vec::new();
    let mut cands_24: Vec<(usize, bool, bool, f64, DetectedPanelInternal)> = Vec::new();
    for (sx, sy) in seeds_24 {
        if let Some((ox24, oy24, cw24, ch24, gs24)) = refine_regular_grid(
            maps,
            sx,
            sy,
            24,
            24,
            QUAD_CELL_PX_1440,
            x_min,
            x_max,
            y_min,
            y_max,
        ) && gs24.score >= 1.6
            && gs24.contrast_ratio >= 1.55
            && gs24.v_active >= 17
            && gs24.h_active >= 17
            && all_rows_have_grid_support(maps, ox24, oy24, 24, 24, cw24, ch24, 2.0)
            && classify_12_vs_24_periodicity(maps, ox24, oy24, cw24 * 24.0, ch24 * 24.0)
                == Some(StashPanelKind::QuadStash)
        {
            let ref_bounds = make_ref_rect(ox24, oy24, 24, 24, cw24, ch24);
            if !overlaps_any(ref_bounds, blocked) {
                let has_above = has_continuing_row(maps, ox24, oy24, 24, 24, cw24, ch24, false);
                let has_below = has_continuing_row(maps, ox24, oy24, 24, 24, cw24, ch24, true);
                let outer_rows = usize::from(has_above) + usize::from(has_below);
                let missing_cols =
                    !all_cols_have_grid_support(maps, ox24, oy24, 24, 24, cw24, ch24, 2.0);
                let rect_client = view.to_client_rect(ref_bounds);
                cands_24.push((
                    outer_rows,
                    has_above,
                    missing_cols,
                    gs24.score,
                    DetectedPanelInternal {
                        panel: DetectedPanel {
                            kind: StashPanelKind::QuadStash,
                            rect_client,
                            cols: 24,
                            rows: 24,
                            cell_w: cw24 * view.scale,
                            cell_h: ch24 * view.scale,
                        },
                        ref_origin_x: ox24,
                        ref_origin_y: oy24,
                        ref_cell_w: cw24,
                        ref_cell_h: ch24,
                        ref_bounds,
                        irregular_slots: Vec::new(),
                    },
                ));
            }
        }
    }
    // Prefer candidates with no continuing grid rows outside their top/bottom edges and full
    // per-column internal horizontal grid support so a row- or column-shifted interior seed
    // cannot suppress the true outer grid boundary (while keeping fully-filled opaque columns
    // detectable via soft ranking rather than hard rejection).
    cands_24.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| b.3.total_cmp(&a.3))
    });
    for (_, _, _, _, cand) in cands_24 {
        if out
            .iter()
            .all(|p| !rects_overlap_significantly(p.ref_bounds, cand.ref_bounds))
        {
            out.push(cand);
        }
    }

    let mut cands_12: Vec<(usize, bool, bool, f64, DetectedPanelInternal)> = Vec::new();
    for (sx, sy) in seeds_12 {
        if let Some((ox12, oy12, cw12, ch12, gs12)) = refine_regular_grid(
            maps,
            sx,
            sy,
            12,
            12,
            NOMINAL_CELL_PX_1440,
            x_min,
            x_max,
            y_min,
            y_max,
        ) && gs12.score >= 1.8
            && gs12.contrast_ratio >= 1.65
            && gs12.v_active >= 10
            && gs12.h_active >= 10
            && all_rows_have_grid_support(maps, ox12, oy12, 12, 12, cw12, ch12, 3.0)
            && classify_12_vs_24_periodicity(maps, ox12, oy12, cw12 * 12.0, ch12 * 12.0)
                == Some(StashPanelKind::RegularStash)
        {
            let ref_bounds = make_ref_rect(ox12, oy12, 12, 12, cw12, ch12);
            if !overlaps_any(ref_bounds, blocked) {
                let has_above = has_continuing_row(maps, ox12, oy12, 12, 12, cw12, ch12, false);
                let has_below = has_continuing_row(maps, ox12, oy12, 12, 12, cw12, ch12, true);
                let outer_rows = usize::from(has_above) + usize::from(has_below);
                let missing_cols =
                    !all_cols_have_grid_support(maps, ox12, oy12, 12, 12, cw12, ch12, 3.0);
                let rect_client = view.to_client_rect(ref_bounds);
                cands_12.push((
                    outer_rows,
                    has_above,
                    missing_cols,
                    gs12.score,
                    DetectedPanelInternal {
                        panel: DetectedPanel {
                            kind: StashPanelKind::RegularStash,
                            rect_client,
                            cols: 12,
                            rows: 12,
                            cell_w: cw12 * view.scale,
                            cell_h: ch12 * view.scale,
                        },
                        ref_origin_x: ox12,
                        ref_origin_y: oy12,
                        ref_cell_w: cw12,
                        ref_cell_h: ch12,
                        ref_bounds,
                        irregular_slots: Vec::new(),
                    },
                ));
            }
        }
    }
    cands_12.sort_unstable_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| b.3.total_cmp(&a.3))
    });
    for (_, _, _, _, cand) in cands_12 {
        if out
            .iter()
            .all(|p| !rects_overlap_significantly(p.ref_bounds, cand.ref_bounds))
        {
            out.push(cand);
        }
    }

    out
}

/// Detects the 12×5 player Inventory grid in the right half of a 1440p-normalized frame.
fn detect_inventory_12x5(
    maps: &GridMaps,
    view: &NormalizedView,
    blocked: &[Rect],
) -> Option<DetectedPanelInternal> {
    let nom_w = (NOMINAL_CELL_PX_1440 * 12.0).round() as usize;
    let nom_h = (NOMINAL_CELL_PX_1440 * 5.0).round() as usize;
    if maps.w <= nom_w + 8 || maps.h <= nom_h + 8 {
        return None;
    }

    let x_min = (maps.w / 2).saturating_sub(140).max(4);
    let x_max = maps.w.saturating_sub(nom_w + 4);
    let y_min = 480usize.min(maps.h.saturating_sub(nom_h + 4));
    let y_max = maps
        .h
        .saturating_sub(nom_h + 4)
        .min(BOTTOM_HUD_Y_1440.saturating_sub(nom_h));
    if x_min > x_max || y_min > y_max {
        return None;
    }

    let mut peaks = Vec::new();
    let mut y = y_min;
    while y <= y_max {
        let mut x = x_min;
        while x <= x_max {
            let cand_rect = Rect {
                x: x as u32,
                y: y as u32,
                width: nom_w as u32,
                height: nom_h as u32,
            };
            if !overlaps_any(cand_rect, blocked)
                && let Some(gs) = score_regular_grid(
                    maps,
                    x as f64,
                    y as f64,
                    12,
                    5,
                    NOMINAL_CELL_PX_1440,
                    NOMINAL_CELL_PX_1440,
                    2,
                )
                && gs.v_active >= 7
                && gs.h_active >= 4
                && gs.score > 0.5
            {
                peaks.push((gs.score, x, y));
            }
            x += 4;
        }
        y += 4;
    }

    let seeds = collect_non_overlapping_seeds(peaks, 40, 4);
    let mut best: Option<(f64, f64, f64, f64, GridScore)> = None;
    for (sx, sy) in seeds {
        if let Some((ox, oy, cw, ch, gs)) = refine_regular_grid(
            maps,
            sx,
            sy,
            12,
            5,
            NOMINAL_CELL_PX_1440,
            x_min,
            x_max,
            y_min,
            y_max,
        ) {
            let ref_bounds = make_ref_rect(ox, oy, 12, 5, cw, ch);
            if (ref_bounds.y.saturating_add(ref_bounds.height) as usize) > BOTTOM_HUD_Y_1440
                || overlaps_any(ref_bounds, blocked)
                || has_continuing_row(maps, ox, oy, 12, 5, cw, ch, true)
                || has_continuing_row(maps, ox, oy, 12, 5, cw, ch, false)
            {
                continue;
            }
            if gs.score >= 1.5
                && gs.contrast_ratio >= 1.55
                && gs.v_active >= 7
                && gs.h_active >= 4
                && best.is_none_or(|b| gs.score > b.4.score)
            {
                best = Some((ox, oy, cw, ch, gs));
            }
        }
    }

    let (ox, oy, cw, ch, _) = best?;
    let ref_bounds = make_ref_rect(ox, oy, 12, 5, cw, ch);
    let rect_client = view.to_client_rect(ref_bounds);
    Some(DetectedPanelInternal {
        panel: DetectedPanel {
            kind: StashPanelKind::Inventory,
            rect_client,
            cols: 12,
            rows: 5,
            cell_w: cw * view.scale,
            cell_h: ch * view.scale,
        },
        ref_origin_x: ox,
        ref_origin_y: oy,
        ref_cell_w: cw,
        ref_cell_h: ch,
        ref_bounds,
        irregular_slots: Vec::new(),
    })
}

/// Checks whether an additional column strip at `(x0..x1, y0..y1)` belongs to an expanding grid.
fn can_expand_col(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    new_col_idx: i32,
    rows: u8,
    cell_w: f64,
    cell_h: f64,
) -> bool {
    let slack = 2usize;
    let strip_x0 = (ox + f64::from(new_col_idx) * cell_w).round();
    let strip_x1 = (ox + f64::from(new_col_idx + 1) * cell_w).round();
    if strip_x0 < (slack as f64) || strip_x1 + (slack as f64) >= (maps.w as f64) {
        return false;
    }
    let sx0 = strip_x0 as usize;
    let sx1 = strip_x1 as usize;
    let y0 = oy.round().max(0.0) as usize;
    let y1 = (oy + f64::from(rows) * cell_h).round() as usize;
    if y1 + slack >= maps.h || sx1 <= sx0 + 8 || y1 <= y0 + 8 {
        return false;
    }
    if maps.dark_frac(sx0, y0, sx1, y1) < 0.10 {
        return false;
    }
    let outer_x = if new_col_idx < 0 { sx0 } else { sx1 };
    let mut v_best = 0u32;
    for dx in outer_x.saturating_sub(slack)..=(outer_x + slack).min(maps.w - 1) {
        v_best = v_best.max(maps.v_seg(dx, y0, y1));
    }
    let v_per_px = f64::from(v_best) / ((y1 - y0) as f64);
    let mid_x = sx0.midpoint(sx1);
    let v_mid = f64::from(maps.v_seg(mid_x, y0, y1)) / ((y1 - y0) as f64);
    if v_per_px < 1.8 || v_per_px < 1.45 * (v_mid + 0.4) {
        return false;
    }

    let mut h_sum = 0.0f64;
    for r in 0..=usize::from(rows) {
        let ly = (oy + (r as f64) * cell_h).round() as usize;
        let mut h_best = 0u32;
        for dy in ly.saturating_sub(slack)..=(ly + slack).min(maps.h - 1) {
            h_best = h_best.max(maps.h_seg(dy, sx0, sx1));
        }
        h_sum += f64::from(h_best) / ((sx1 - sx0) as f64);
    }
    (h_sum / f64::from(rows + 1)) >= 1.6
}

/// Checks whether an additional row strip belongs to an expanding grid.
fn can_expand_row(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    cols: u8,
    new_row_idx: i32,
    cell_w: f64,
    cell_h: f64,
) -> bool {
    let slack = 2usize;
    let strip_y0 = (oy + f64::from(new_row_idx) * cell_h).round();
    let strip_y1 = (oy + f64::from(new_row_idx + 1) * cell_h).round();
    if strip_y0 < (slack as f64) || strip_y1 + (slack as f64) >= (maps.h as f64) {
        return false;
    }
    let sy0 = strip_y0 as usize;
    let sy1 = strip_y1 as usize;
    let x0 = ox.round().max(0.0) as usize;
    let x1 = (ox + f64::from(cols) * cell_w).round() as usize;
    if sy1 > BOTTOM_HUD_Y_1440 || x1 + slack >= maps.w || x1 <= x0 + 8 || sy1 <= sy0 + 8 {
        return false;
    }
    if maps.dark_frac(x0, sy0, x1, sy1) < 0.10 {
        return false;
    }
    let outer_y = if new_row_idx < 0 { sy0 } else { sy1 };
    let (dy_lo, dy_hi) = if new_row_idx < 0 {
        (outer_y.saturating_sub(6), (outer_y + slack).min(maps.h - 1))
    } else {
        (outer_y.saturating_sub(slack), (outer_y + 6).min(maps.h - 1))
    };
    let mut h_best = 0u32;
    for dy in dy_lo..=dy_hi {
        h_best = h_best.max(maps.h_seg(dy, x0, x1));
    }
    let h_per_px = f64::from(h_best) / ((x1 - x0) as f64);
    let mid_y = sy0.midpoint(sy1);
    let h_mid = f64::from(maps.h_seg(mid_y, x0, x1)) / ((x1 - x0) as f64);
    if h_per_px < 1.8 || h_per_px < 1.45 * (h_mid + 0.4) {
        return false;
    }

    // Require active internal vertical dividers (matching `all_rows_have_grid_support`) so outer
    // window frame walls or a shifted adjacent bezel cannot pull the grid into non-grid chrome.
    let min_internal_v = ((usize::from(cols.saturating_sub(1)) * 4).div_ceil(10)).max(2);
    let inset = (sy1.saturating_sub(sy0) / 10).min(6);
    count_active_v_in_band(
        maps,
        ox,
        cols,
        cell_w,
        sy0.saturating_add(inset),
        sy1.saturating_sub(inset),
        slack,
        4.5,
    ) >= min_internal_v
}

/// Detects general rectangular trade/merchant grids (`5..=24` × `4..=24`) outside `blocked`.
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn detect_general_merchant_grids(
    maps: &GridMaps,
    view: &NormalizedView,
    blocked: &[Rect],
) -> Vec<DetectedPanelInternal> {
    let seed_w = (NOMINAL_CELL_PX_1440 * f64::from(MIN_GENERAL_COLS)).round() as usize;
    let seed_h = (NOMINAL_CELL_PX_1440 * f64::from(MIN_GENERAL_ROWS)).round() as usize;
    if maps.w <= seed_w + 16 || maps.h <= seed_h + 16 {
        return Vec::new();
    }

    let x_min = 4usize;
    let x_max = maps.w.saturating_sub(seed_w + 4);
    let y_limit = maps.h.min(BOTTOM_HUD_Y_1440);
    if y_limit <= seed_h + 16 {
        return Vec::new();
    }
    let y_min = 60usize.min(y_limit.saturating_sub(seed_h + 4));
    let y_max = y_limit.saturating_sub(seed_h + 4);

    let mut peaks = Vec::new();
    let mut y = y_min;
    while y <= y_max {
        let mut x = x_min;
        while x <= x_max {
            let seed_rect = Rect {
                x: x as u32,
                y: y as u32,
                width: seed_w as u32,
                height: seed_h as u32,
            };
            if !overlaps_any(seed_rect, blocked)
                && let Some(gs) = score_regular_grid(
                    maps,
                    x as f64,
                    y as f64,
                    MIN_GENERAL_COLS,
                    MIN_GENERAL_ROWS,
                    NOMINAL_CELL_PX_1440,
                    NOMINAL_CELL_PX_1440,
                    4,
                )
                && gs.v_active >= usize::from(MIN_GENERAL_COLS)
                && gs.h_active >= usize::from(MIN_GENERAL_ROWS)
                && gs.contrast_ratio >= 1.65
                && gs.score >= 1.8
            {
                peaks.push((gs.score, x, y));
            }
            x += 8;
        }
        y += 8;
    }

    let seeds = collect_non_overlapping_seeds(peaks, 120, 6);
    let mut out: Vec<DetectedPanelInternal> = Vec::new();
    let mut running_blocked: Vec<Rect> = blocked.to_vec();

    for (sx, sy) in seeds {
        let Some((mut ox, mut oy, mut cw, mut ch, mut gs)) = refine_regular_grid(
            maps,
            sx,
            sy,
            MIN_GENERAL_COLS,
            MIN_GENERAL_ROWS,
            NOMINAL_CELL_PX_1440,
            x_min,
            x_max,
            y_min,
            y_max,
        ) else {
            continue;
        };

        let mut cols = MIN_GENERAL_COLS;
        let mut rows = MIN_GENERAL_ROWS;

        // Expand outward greedily while gridlines continue and never intrude into blocked rects.
        // Re-refine pitch/origin after each expansion wave so a small 5x4 seed's sub-pixel pitch
        // drift (e.g. near a shifted outer bezel) cannot stall expansion halfway through a 12x11+ grid.
        let mut refined_ok = true;
        loop {
            let mut wave_grew = false;
            loop {
                let mut grew = false;
                if cols < MAX_GENERAL_COLS
                    && can_expand_col(maps, ox, oy, -1, rows, cw, ch)
                    && !overlaps_any(
                        make_ref_rect(ox - cw, oy, cols + 1, rows, cw, ch),
                        &running_blocked,
                    )
                {
                    ox -= cw;
                    cols += 1;
                    grew = true;
                }
                if cols < MAX_GENERAL_COLS
                    && can_expand_col(maps, ox, oy, i32::from(cols), rows, cw, ch)
                    && !overlaps_any(
                        make_ref_rect(ox, oy, cols + 1, rows, cw, ch),
                        &running_blocked,
                    )
                {
                    cols += 1;
                    grew = true;
                }
                if rows < MAX_GENERAL_ROWS
                    && can_expand_row(maps, ox, oy, cols, -1, cw, ch)
                    && !overlaps_any(
                        make_ref_rect(ox, oy - ch, cols, rows + 1, cw, ch),
                        &running_blocked,
                    )
                {
                    oy -= ch;
                    rows += 1;
                    grew = true;
                }
                if rows < MAX_GENERAL_ROWS
                    && can_expand_row(maps, ox, oy, cols, i32::from(rows), cw, ch)
                    && !overlaps_any(
                        make_ref_rect(ox, oy, cols, rows + 1, cw, ch),
                        &running_blocked,
                    )
                {
                    rows += 1;
                    grew = true;
                }
                if grew {
                    wave_grew = true;
                } else {
                    break;
                }
            }

            if !wave_grew {
                break;
            }
            let max_x_exp = maps
                .w
                .saturating_sub((cw * f64::from(cols)).round() as usize + 4);
            let max_y_exp = y_limit.saturating_sub((ch * f64::from(rows)).round() as usize + 4);
            let Some((rox, roy, rcw, rch, rgs)) = refine_regular_grid(
                maps,
                ox.round().max(0.0) as usize,
                oy.round().max(0.0) as usize,
                cols,
                rows,
                NOMINAL_CELL_PX_1440,
                4,
                max_x_exp.max(4),
                4,
                max_y_exp.max(4),
            ) else {
                refined_ok = false;
                break;
            };
            ox = rox;
            oy = roy;
            cw = rcw;
            ch = rch;
            gs = rgs;
        }
        if !refined_ok {
            continue;
        }
        let (rox, roy, rcw, rch) = (ox, oy, cw, ch);

        let ref_bounds = make_ref_rect(rox, roy, cols, rows, rcw, rch);
        let gx0 = ref_bounds.x as usize;
        let gy0 = ref_bounds.y as usize;
        let gx1 = (ref_bounds.x + ref_bounds.width) as usize;
        let gy1 = (ref_bounds.y + ref_bounds.height) as usize;
        if gy1 > BOTTOM_HUD_Y_1440
            || gx1 >= maps.w
            || gy1 >= maps.h
            || maps.dark_frac(gx0, gy0, gx1, gy1) < 0.30
        {
            continue;
        }

        let min_v_act = usize::from(cols);
        let min_h_act = usize::from(rows);
        if gs.score < 3.5
            || gs.contrast_ratio < 2.2
            || gs.v_active < min_v_act
            || gs.h_active < min_h_act
            || !all_rows_have_grid_support(maps, rox, roy, cols, rows, rcw, rch, 4.5)
            || !all_cols_have_grid_support(maps, rox, roy, cols, rows, rcw, rch, 4.5)
        {
            continue;
        }

        if overlaps_any(ref_bounds, &running_blocked) {
            continue;
        }

        let kind = if cols == 12 && rows == 12 {
            StashPanelKind::RegularStash
        } else if cols == 12 && rows == 5 && rox >= (maps.w as f64) * 0.45 {
            StashPanelKind::Inventory
        } else {
            StashPanelKind::TradeOrMerchant
        };

        running_blocked.push(ref_bounds);
        out.push(DetectedPanelInternal {
            panel: DetectedPanel {
                kind,
                rect_client: view.to_client_rect(ref_bounds),
                cols,
                rows,
                cell_w: rcw * view.scale,
                cell_h: rch * view.scale,
            },
            ref_origin_x: rox,
            ref_origin_y: roy,
            ref_cell_w: rcw,
            ref_cell_h: rch,
            ref_bounds,
            irregular_slots: Vec::new(),
        });
    }

    out
}

/// Checks whether a framed specialty-tab `1x1` box contains a real occupied item (colored or
/// bright monochrome/metallic) rather than an empty dark interior or a faint placeholder silhouette.
///
/// Rejects dark empty placeholders that have both `< 4%` center-inset pixels with `luma >= 95`
/// and `StackRead::NoDigits` (never rejecting `Known`/`Uncertain` stacks or bright items).
fn has_non_empty_specialty_item(
    raw_frame: &FrameSnapshot,
    view: &NormalizedView,
    frame: &FrameSnapshot,
    rect: Rect,
) -> bool {
    let inset = (rect.width.min(rect.height) / 8).clamp(4, 9);
    let x0 = rect.x.saturating_add(inset);
    let y0 = rect.y.saturating_add(inset);
    let x1 = rect.x.saturating_add(rect.width).saturating_sub(inset);
    let y1 = rect.y.saturating_add(rect.height).saturating_sub(inset);
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return false;
    }

    let mut total = 0u32;
    let mut sum_chroma = 0.0f64;
    let mut sum_luma = 0.0f64;
    let mut max_chroma = 0u8;
    let mut saturated_px = 0u32;
    let mut vivid_bright_px = 0u32;
    let mut bright_px = 0u32;

    for y in y0..y1 {
        for x in x0..x1 {
            let px = frame_px(frame, x, y);
            let cmax = px[0].max(px[1]).max(px[2]);
            let cmin = px[0].min(px[1]).min(px[2]);
            let chroma = cmax - cmin;
            let luma = pixel_luma(px);
            total += 1;
            sum_chroma += f64::from(chroma);
            sum_luma += f64::from(luma);
            max_chroma = max_chroma.max(chroma);
            if chroma >= 28 && luma >= 38.0 {
                saturated_px += 1;
            }
            if chroma >= 20 && luma >= 115.0 {
                vivid_bright_px += 1;
            }
            if luma >= 95.0 {
                bright_px += 1;
            }
        }
    }

    if total == 0 {
        return false;
    }
    let mean_chroma = sum_chroma / f64::from(total);
    let mean_luma = sum_luma / f64::from(total);
    let sat_frac = f64::from(saturated_px) / f64::from(total);
    let bright_frac = f64::from(bright_px) / f64::from(total);

    let has_brightness = mean_luma >= 20.5 || bright_px >= 20;
    let has_color =
        mean_chroma >= 9.0 || (max_chroma >= 32 && sat_frac >= 0.03) || vivid_bright_px >= 12;
    let has_bright_monochrome = mean_luma >= 20.5 && bright_frac >= 0.10;
    if !((has_brightness && has_color) || has_bright_monochrome) {
        return false;
    }

    if bright_frac < 0.04 {
        let outer_client = view.to_client_rect(rect);
        let (primary_crop, _) = specialty_inner_crops(rect);
        let inner_client = view.to_client_rect(primary_crop);
        let has_stack_signal = |r: Rect| {
            crop_rgba(raw_frame, r).is_some_and(|crop| {
                !matches!(
                    read_stack_count_detailed(&crop.rgba, crop.width, crop.height).status,
                    StackRead::NoDigits
                )
            })
        };
        if !has_stack_signal(outer_client)
            && (inner_client == outer_client || !has_stack_signal(inner_client))
        {
            return false;
        }
    }

    true
}

/// Detects irregular specialty-tab framed `1x1` slots (Currency, Essence, Delirium, Omen, Abyss,
/// Socketables/Runes) in the left stash pane when no regular stash grid covers the left panel.
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn detect_specialty_tab(
    raw_frame: &FrameSnapshot,
    norm_1440: &FrameSnapshot,
    maps: &GridMaps,
    view: &NormalizedView,
    blocked: &[Rect],
) -> Option<DetectedPanelInternal> {
    let search_x_max = (maps.w / 2).min(940);
    let search_y_min = 120usize;
    let search_y_max = maps.h.saturating_sub(110).min(BOTTOM_HUD_Y_1440);
    if search_x_max <= 66 || search_y_max <= search_y_min + 84 {
        return None;
    }

    let mut raw_boxes: Vec<(f64, usize, usize, usize)> = Vec::new();
    let mut y = search_y_min;
    while y + 54 < search_y_max {
        let mut x = 8usize;
        while x + 54 < search_x_max {
            // Fast top-left corner ridge prefilter before testing candidate square sizes.
            let top_probe = maps.h_seg(y, x, x + 42);
            let left_probe = maps.v_seg(x, y, y + 42);
            if top_probe < 42 * 2 || left_probe < 42 * 2 {
                x += 2;
                continue;
            }

            let mut best_for_corner: Option<(f64, usize)> = None;
            let mut s = 54usize;
            while s <= 82 {
                if x + s + 2 >= search_x_max || y + s + 2 >= search_y_max {
                    break;
                }
                let sf = s as f64;
                let top = f64::from(maps.h_seg(y, x, x + s)) / sf;
                let bot = f64::from(maps.h_seg(y + s, x, x + s)) / sf;
                let left = f64::from(maps.v_seg(x, y, y + s)) / sf;
                let right = f64::from(maps.v_seg(x + s, y, y + s)) / sf;

                let min_side = top.min(bot).min(left).min(right);
                let mean_side = (top + bot + left + right) * 0.25;
                if min_side >= 3.0 && mean_side >= 4.2 {
                    let mid_h =
                        f64::from(maps.h_seg(y + s / 2, x + 4, x + s - 4)) / ((s - 8) as f64);
                    let mid_v =
                        f64::from(maps.v_seg(x + s / 2, y + 4, y + s - 4)) / ((s - 8) as f64);
                    let mid_mean = f64::midpoint(mid_h, mid_v);
                    let interior_dark = maps.dark_frac(x + 3, y + 3, x + s - 3, y + s - 3);
                    if interior_dark >= 0.15 && mean_side >= 1.65 * (mid_mean + 0.5) {
                        let score = (mean_side - mid_mean * 0.7) * (0.6 + 0.4 * interior_dark);
                        if best_for_corner.is_none_or(|(bs, _)| score > bs) {
                            best_for_corner = Some((score, s));
                        }
                    }
                }
                s += 2;
            }

            if let Some((mut best_sc, mut best_s)) = best_for_corner {
                // Fine ±1px refinement around the detected box corner and side length.
                let mut best_x = x;
                let mut best_y = y;
                for dy in -1isize..=1 {
                    let ry = y.saturating_add_signed(dy).max(2);
                    for dx in -1isize..=1 {
                        let rx = x.saturating_add_signed(dx).max(2);
                        for ds in -1isize..=1 {
                            let rs = best_s.saturating_add_signed(ds).clamp(54, 82);
                            if rx + rs + 2 >= search_x_max || ry + rs + 2 >= search_y_max {
                                continue;
                            }
                            let sf = rs as f64;
                            let top = f64::from(maps.h_seg(ry, rx, rx + rs)) / sf;
                            let bot = f64::from(maps.h_seg(ry + rs, rx, rx + rs)) / sf;
                            let left = f64::from(maps.v_seg(rx, ry, ry + rs)) / sf;
                            let right = f64::from(maps.v_seg(rx + rs, ry, ry + rs)) / sf;
                            let min_side = top.min(bot).min(left).min(right);
                            let mean_side = (top + bot + left + right) * 0.25;
                            if min_side >= 3.0 && mean_side >= 4.2 {
                                let mid_h = f64::from(maps.h_seg(ry + rs / 2, rx + 4, rx + rs - 4))
                                    / ((rs - 8) as f64);
                                let mid_v = f64::from(maps.v_seg(rx + rs / 2, ry + 4, ry + rs - 4))
                                    / ((rs - 8) as f64);
                                let mid_mean = f64::midpoint(mid_h, mid_v);
                                let interior_dark =
                                    maps.dark_frac(rx + 3, ry + 3, rx + rs - 3, ry + rs - 3);
                                if interior_dark >= 0.15 && mean_side >= 1.65 * (mid_mean + 0.5) {
                                    let score =
                                        (mean_side - mid_mean * 0.7) * (0.6 + 0.4 * interior_dark);
                                    if score > best_sc {
                                        best_sc = score;
                                        best_x = rx;
                                        best_y = ry;
                                        best_s = rs;
                                    }
                                }
                            }
                        }
                    }
                }

                let rect = Rect {
                    x: best_x as u32,
                    y: best_y as u32,
                    width: best_s as u32,
                    height: best_s as u32,
                };
                if !overlaps_any(rect, blocked) {
                    raw_boxes.push((best_sc, best_x, best_y, best_s));
                }
            }
            x += 2;
        }
        y += 2;
    }

    if raw_boxes.len() < 3 {
        return None;
    }

    // Non-maximum suppression: keep highest-scoring non-overlapping square boxes.
    raw_boxes.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let mut kept: Vec<(f64, Rect)> = Vec::new();
    for &(sc, bx, by, bs) in &raw_boxes {
        let cand = Rect {
            x: bx as u32,
            y: by as u32,
            width: bs as u32,
            height: bs as u32,
        };
        if kept
            .iter()
            .all(|&(_, other)| !rects_overlap_significantly(cand, other))
        {
            kept.push((sc, cand));
        }
    }

    if kept.len() < 3 {
        return None;
    }

    // Select the highest-quality cluster of consistent square box sizes (within ±12%), weighting
    // by total ridge score and standard framed slot size (~66..=82px) so decorative ~54px
    // background squares never beat real framed item slots while genuine ~56..64px Rune slots
    // still win cleanly when they are the framed slots.
    let mut best_cluster: Vec<Rect> = Vec::new();
    let mut best_cluster_weight = -1.0f64;
    for &(_, anchor) in &kept {
        let s0 = f64::from(anchor.width);
        let tol = (s0 * 0.12).max(4.0);
        let mut cluster: Vec<Rect> = Vec::new();
        let mut weight = 0.0f64;
        for &(sc, r) in &kept {
            if (f64::from(r.width) - s0).abs() <= tol {
                let size_pref = if (66..=82).contains(&r.width) {
                    1.35
                } else {
                    1.0
                };
                weight += sc * size_pref;
                cluster.push(r);
            }
        }
        if cluster.len() >= 3 && weight > best_cluster_weight {
            best_cluster_weight = weight;
            best_cluster = cluster;
        }
    }

    if best_cluster.len() < 3 {
        return None;
    }

    let mut sizes: Vec<u32> = best_cluster.iter().map(|r| r.width).collect();
    sizes.sort_unstable();
    let median_side = f64::from(sizes[sizes.len() / 2]);

    let min_x = best_cluster.iter().map(|r| r.x).min().unwrap_or(0);
    let min_y = best_cluster.iter().map(|r| r.y).min().unwrap_or(0);
    let max_x = best_cluster
        .iter()
        .map(|r| r.x.saturating_add(r.width))
        .max()
        .unwrap_or(min_x + 1);
    let max_y = best_cluster
        .iter()
        .map(|r| r.y.saturating_add(r.height))
        .max()
        .unwrap_or(min_y + 1);
    let panel_ref_bounds = Rect {
        x: min_x,
        y: min_y,
        width: max_x.saturating_sub(min_x).max(1),
        height: max_y.saturating_sub(min_y).max(1),
    };
    if overlaps_any(panel_ref_bounds, blocked) {
        return None;
    }

    // Keep only framed boxes that contain non-empty item content (colored or bright monochrome,
    // rejecting faint grey or dark no-digits placeholder silhouettes).
    let mut occupied_slots: Vec<Rect> = best_cluster
        .into_iter()
        .filter(|&r| has_non_empty_specialty_item(raw_frame, view, norm_1440, r))
        .collect();
    occupied_slots.sort_unstable_by_key(|r| (r.y, r.x));

    Some(DetectedPanelInternal {
        panel: DetectedPanel {
            kind: StashPanelKind::SpecialtyTab,
            rect_client: view.to_client_rect(panel_ref_bounds),
            cols: 0,
            rows: 0,
            cell_w: median_side * view.scale,
            cell_h: median_side * view.scale,
        },
        ref_origin_x: f64::from(min_x),
        ref_origin_y: f64::from(min_y),
        ref_cell_w: median_side,
        ref_cell_h: median_side,
        ref_bounds: panel_ref_bounds,
        irregular_slots: occupied_slots,
    })
}

fn has_strong_grid_perimeter(
    maps: &GridMaps,
    ox: f64,
    oy: f64,
    cols: usize,
    rows: usize,
    cw: f64,
    ch: f64,
) -> bool {
    let x0 = ox.round().max(0.0) as usize;
    let x1 = (ox + (cols as f64) * cw).round().min((maps.w - 1) as f64) as usize;
    let y0 = oy.round().max(0.0) as usize;
    let y1 = (oy + (rows as f64) * ch).round().min((maps.h - 1) as f64) as usize;
    if x1 <= x0 + 8 || y1 <= y0 + 8 {
        return false;
    }
    let outer_h = |lo: usize, hi: usize| -> f64 {
        (lo..=hi)
            .map(|dy| maps.h_seg(dy, x0, x1))
            .max()
            .map_or(0.0, f64::from)
            / ((x1 - x0) as f64)
    };
    let outer_v = |lx: usize| -> f64 {
        (lx.saturating_sub(1)..=(lx + 1).min(maps.w - 1))
            .map(|dx| maps.v_seg(dx, y0, y1))
            .max()
            .map_or(0.0, f64::from)
            / ((y1 - y0) as f64)
    };
    outer_h(y0.saturating_sub(6), (y0 + 1).min(maps.h - 1)) >= 3.0
        && outer_h(y1.saturating_sub(1), (y1 + 6).min(maps.h - 1)) >= 3.0
        && outer_v(x0) >= 3.0
        && outer_v(x1) >= 3.0
}

/// Returns `true` when a detected `TradeOrMerchant` panel is a genuinely dense, contiguous
/// regular lattice (uniform cell spacing, strong 4-sided outer perimeter, row/col interior border
/// continuity, and continuous borders across internal grid junctions), distinguishing true regular
/// trade/merchant grids (even with multi-cell items) from sparse or spaced-frame specialty tabs
/// (Omen, Abyss, Delirium, Runes).
fn is_dense_regular_grid(maps: &GridMaps, p: &DetectedPanelInternal) -> bool {
    let (cols, rows) = (usize::from(p.panel.cols), usize::from(p.panel.rows));
    let (cw, ch, ox, oy) = (p.ref_cell_w, p.ref_cell_h, p.ref_origin_x, p.ref_origin_y);
    if cols < usize::from(MIN_GENERAL_COLS)
        || rows < usize::from(MIN_GENERAL_ROWS)
        || !(64.0..=76.0).contains(&cw)
        || !(64.0..=76.0).contains(&ch)
        || (cw - ch).abs() > 4.0
    {
        return false;
    }

    let Some(gs) = score_regular_grid(maps, ox, oy, p.panel.cols, p.panel.rows, cw, ch, 1) else {
        return false;
    };
    if gs.contrast_ratio < 2.2
        || gs.v_active < cols
        || gs.h_active < rows
        || !has_strong_grid_perimeter(maps, ox, oy, cols, rows, cw, ch)
    {
        return false;
    }

    // 1. Internal vertical border continuity (>= 60% overall, per-row floor tolerant of multi-cell
    //    items masking internal seams inside their spanned rectangle).
    let min_vert_per_row = ((cols - 1) * 4).div_ceil(10).max(2);
    let mut vert_active = 0usize;
    for r in 0..rows {
        let ry0 = (oy + (r as f64) * ch).round().max(0.0) as usize;
        let ry1 = (oy + ((r + 1) as f64) * ch)
            .round()
            .min((maps.h - 1) as f64) as usize;
        let row_active = count_active_v_in_band(maps, ox, p.panel.cols, cw, ry0, ry1, 1, 3.5);
        if row_active < min_vert_per_row {
            return false;
        }
        vert_active += row_active;
    }
    if vert_active * 100 < rows * (cols - 1) * 60 {
        return false;
    }

    // 2. Internal horizontal border continuity (>= 60% overall, per-col floor tolerant of 1x3/2x3
    //    multi-cell items masking internal seams inside their spanned columns).
    let min_horiz_per_col = ((rows - 1) * 4).div_ceil(10).max(1);
    let mut horiz_active = 0usize;
    for c in 0..cols {
        let cx0 = (ox + (c as f64) * cw).round().max(0.0) as usize;
        let cx1 = (ox + ((c + 1) as f64) * cw)
            .round()
            .min((maps.w - 1) as f64) as usize;
        if cx1 <= cx0 + 2 {
            return false;
        }
        let band_w = (cx1 - cx0) as f64;
        let col_active = (1..rows)
            .filter(|&r| {
                let ly = (oy + (r as f64) * ch).round() as usize;
                let best = (ly.saturating_sub(1)..=(ly + 1).min(maps.h - 1))
                    .map(|dy| maps.h_seg(dy, cx0, cx1))
                    .max()
                    .unwrap_or(0);
                f64::from(best) / band_w >= 3.5
            })
            .count();
        if col_active < min_horiz_per_col {
            return false;
        }
        horiz_active += col_active;
    }
    if horiz_active * 100 < cols * (rows - 1) * 60 {
        return false;
    }

    // 3. Internal lattice junctions must stay continuous on ALL 4 arms (up, down, left, right)
    //    across at least 55% of internal corners (tolerant of multi-cell item interior occlusion
    //    while still rejecting spaced-out specialty frames such as 60x60 Rune boxes with 10px
    //    gaps on a 70px pitch).
    let total_junctions = (cols - 1) * (rows - 1);
    let mut continuous_junctions = 0usize;
    for r in 1..rows {
        let ly = (oy + (r as f64) * ch).round() as usize;
        if ly < 9 || ly + 10 >= maps.h {
            continue;
        }
        for c in 1..cols {
            let lx = (ox + (c as f64) * cw).round() as usize;
            if lx < 9 || lx + 10 >= maps.w {
                continue;
            }
            let mut arm_up = 0u32;
            let mut arm_down = 0u32;
            for dx in lx.saturating_sub(1)..=(lx + 1).min(maps.w - 1) {
                arm_up = arm_up.max(maps.v_seg(dx, ly - 9, ly - 1));
                arm_down = arm_down.max(maps.v_seg(dx, ly + 1, ly + 9));
            }
            let mut arm_left = 0u32;
            let mut arm_right = 0u32;
            for dy in ly.saturating_sub(1)..=(ly + 1).min(maps.h - 1) {
                arm_left = arm_left.max(maps.h_seg(dy, lx - 9, lx - 1));
                arm_right = arm_right.max(maps.h_seg(dy, lx + 1, lx + 9));
            }
            if f64::from(arm_up) / 8.0 >= 3.0
                && f64::from(arm_down) / 8.0 >= 3.0
                && f64::from(arm_left) / 8.0 >= 3.0
                && f64::from(arm_right) / 8.0 >= 3.0
            {
                continuous_junctions += 1;
            }
        }
    }
    continuous_junctions * 100 >= total_junctions * 55
}

const REWARD_MIN_SIDE_1440: usize = 94;
const REWARD_MAX_SIDE_1440: usize = 142;
const REWARD_MAX_ASPECT_DIFF_1440: usize = 8;
const REWARD_MIN_SLOTS: usize = 2;
const REWARD_MAX_SLOTS: usize = 8;

/// Scores a single candidate ornate square framed slot for [`StashPanelKind::RewardModal`] on
/// `maps`, returning `(score, mean_side_ridge)` when 4-side ridges and interior contrast qualify.
#[inline]
fn score_reward_box(maps: &GridMaps, x: usize, y: usize, w: usize, h: usize) -> Option<(f64, f64)> {
    // Inset along each side to avoid ornate corner finials while measuring straight frame ridges.
    const CORNER_INSET: usize = 8;
    if !(REWARD_MIN_SIDE_1440..=REWARD_MAX_SIDE_1440).contains(&w)
        || !(REWARD_MIN_SIDE_1440..=REWARD_MAX_SIDE_1440).contains(&h)
        || w.abs_diff(h) > REWARD_MAX_ASPECT_DIFF_1440
        || x < 2
        || y < 2
        || x + w + 2 >= maps.w
        || y + h + 2 >= maps.h
    {
        return None;
    }

    let span_w = (w - CORNER_INSET * 2) as f64;
    let span_h = (h - CORNER_INSET * 2) as f64;
    let top = f64::from(maps.h_seg(y, x + CORNER_INSET, x + w - CORNER_INSET)) / span_w;
    let bot = f64::from(maps.h_seg(y + h, x + CORNER_INSET, x + w - CORNER_INSET)) / span_w;
    let left = f64::from(maps.v_seg(x, y + CORNER_INSET, y + h - CORNER_INSET)) / span_h;
    let right = f64::from(maps.v_seg(x + w, y + CORNER_INSET, y + h - CORNER_INSET)) / span_h;

    let min_side = top.min(bot).min(left).min(right);
    let mean_side = (top + bot + left + right) * 0.25;
    if min_side < 2.5 || mean_side < 3.8 {
        return None;
    }

    let mid_h = f64::from(maps.h_seg(y + h / 2, x + 10, x + w - 10)) / ((w - 20) as f64);
    let mid_v = f64::from(maps.v_seg(x + w / 2, y + 10, y + h - 10)) / ((h - 20) as f64);
    let mid_mean = f64::midpoint(mid_h, mid_v);
    let interior_dark = maps.dark_frac(x + 4, y + 4, x + w - 4, y + h - 4);
    if interior_dark < 0.12 || mean_side < 1.65 * (mid_mean + 0.5) {
        return None;
    }

    let score = (mean_side - mid_mean * 0.65) * (0.65 + 0.35 * interior_dark);
    Some((score, mean_side))
}

/// Returns `true` when a [`StashPanelKind::RewardModal`] slot interior contains non-empty item
/// activity (bright or chromatic pixels), rejecting completely empty dark boxes in a
/// color-independent way.
fn has_reward_slot_content(norm_1440: &FrameSnapshot, rect: Rect) -> bool {
    let inset = (rect.width.min(rect.height) / 10).clamp(6, 12);
    let x0 = rect.x.saturating_add(inset);
    let y0 = rect.y.saturating_add(inset);
    let x1 = rect.x.saturating_add(rect.width).saturating_sub(inset);
    let y1 = rect.y.saturating_add(rect.height).saturating_sub(inset);
    if x1 <= x0 + 4 || y1 <= y0 + 4 {
        return false;
    }

    let mut total = 0u32;
    let mut sum_luma = 0.0f64;
    let mut bright_px = 0u32;
    let mut sat_px = 0u32;
    for y in y0..y1 {
        for x in x0..x1 {
            let px = frame_px(norm_1440, x, y);
            let chroma = px[0].max(px[1]).max(px[2]) - px[0].min(px[1]).min(px[2]);
            let luma = pixel_luma(px);
            total += 1;
            sum_luma += f64::from(luma);
            if luma >= 75.0 {
                bright_px += 1;
            }
            if chroma >= 24 && luma >= 35.0 {
                sat_px += 1;
            }
        }
    }
    if total == 0 {
        return false;
    }
    let total_f = f64::from(total);
    sum_luma / total_f >= 22.0
        || f64::from(bright_px) / total_f >= 0.02
        || f64::from(sat_px) / total_f >= 0.02
}

/// Verifies positive structural modal header chrome (language-independent EN/RU): requires BOTH a
/// horizontal modal separator/frame ridge across `row_left..row_right` (real 1440p modal ~24.9/px)
/// AND visible bright header plaque/title contrast inside `(modal_left..modal_right,
/// modal_top..hdr_bottom)` (real ~5.4% / 11k px; flat black = 0).
fn has_reward_header_chrome(
    maps: &GridMaps,
    norm_1440: &FrameSnapshot,
    modal_x: (usize, usize),
    row_x: (usize, usize),
    hdr_y: (usize, usize),
) -> bool {
    let (modal_left, modal_right) = modal_x;
    let (row_left, row_right) = row_x;
    let (modal_top, hdr_bottom) = hdr_y;
    let row_w = (row_right - row_left) as f64;
    let max_hdr_ridge = (modal_top..hdr_bottom)
        .map(|y| f64::from(maps.h_seg(y, row_left, row_right)) / row_w)
        .fold(0.0f64, f64::max);
    if max_hdr_ridge < 3.5 {
        return false;
    }

    let hdr_total = (modal_right - modal_left).saturating_mul(hdr_bottom.saturating_sub(modal_top));
    if hdr_total == 0 {
        return false;
    }
    let mut hdr_bright_px = 0usize;
    for y in modal_top..hdr_bottom {
        for x in modal_left..modal_right {
            if pixel_luma(frame_px(norm_1440, x as u32, y as u32)) >= 85.0 {
                hdr_bright_px += 1;
            }
        }
    }
    hdr_bright_px >= 200 && (hdr_bright_px as f64) / (hdr_total as f64) >= 0.012
}

/// Verifies the dark modal surround (inter-slot gaps, left/right margins, bottom skirt, and
/// `"Select One Reward"` / `"REWARD"` header band above), positive structural modal header chrome
/// (horizontal separator/frame ridge + bright banner/text contrast), and non-empty slot content.
/// Returns the mean backdrop darkness on success, or `None` if the row lacks a real modal frame.
fn verify_reward_modal_backdrop(
    maps: &GridMaps,
    norm_1440: &FrameSnapshot,
    slots: &[Rect],
    median_s: f64,
    blocked: &[Rect],
) -> Option<f64> {
    let n = slots.len();
    if !(REWARD_MIN_SLOTS..=REWARD_MAX_SLOTS).contains(&n) {
        return None;
    }
    let strict_two = n == 2;

    let row_left = slots.iter().map(|r| r.x as usize).min()?;
    let row_top = slots.iter().map(|r| r.y as usize).min()?;
    let row_right = slots
        .iter()
        .map(|r| (r.x as usize).saturating_add(r.width as usize))
        .max()?;
    let row_bottom = slots
        .iter()
        .map(|r| (r.y as usize).saturating_add(r.height as usize))
        .max()?;

    let margin_w = (median_s * 0.45).round() as usize;
    let skirt_h = (median_s * 0.35).round() as usize;
    let lower_header_h = (median_s * 0.50).round() as usize;
    let full_header_h = (median_s * 1.40).round() as usize;
    let pad = 4usize;

    if row_left < margin_w + pad
        || row_right + margin_w + pad >= maps.w
        || row_top < full_header_h + pad
        || row_bottom + skirt_h + pad >= maps.h
    {
        return None;
    }

    let modal_left = row_left - margin_w;
    let modal_right = row_right + margin_w;
    let modal_top = row_top - full_header_h;
    let modal_bottom = row_bottom + skirt_h;
    let modal_rect = Rect {
        x: modal_left as u32,
        y: modal_top as u32,
        width: (modal_right - modal_left) as u32,
        height: (modal_bottom - modal_top) as u32,
    };
    if overlaps_any(modal_rect, blocked) {
        return None;
    }

    // 1. Inter-slot gaps must be solid dark modal interior.
    let min_gap_dark = if strict_two { 0.80 } else { 0.68 };
    let mut gap_sum = 0.0f64;
    for pair in slots.windows(2) {
        let gap_left = (pair[0].x as usize) + (pair[0].width as usize) + pad;
        let gap_right = (pair[1].x as usize).saturating_sub(pad);
        let gap_top = row_top + pad;
        let gap_bottom = row_bottom.saturating_sub(pad);
        if gap_right <= gap_left + 6 || gap_bottom <= gap_top + 16 {
            return None;
        }
        let d = maps.dark_frac(gap_left, gap_top, gap_right, gap_bottom);
        if d < min_gap_dark {
            return None;
        }
        gap_sum += d;
    }
    let gap_mean = gap_sum / ((n - 1) as f64);

    // 2. Left and right modal margins flanking the outer slots.
    let min_margin_dark = if strict_two { 0.78 } else { 0.65 };
    let left_dark = maps.dark_frac(modal_left, row_top, row_left - pad, row_bottom);
    let right_dark = maps.dark_frac(row_right + pad, row_top, modal_right, row_bottom);
    if left_dark < min_margin_dark || right_dark < min_margin_dark {
        return None;
    }
    if strict_two && (left_dark - right_dark).abs() > 0.16 {
        return None;
    }

    // 3. Bottom dark skirt below the slot row.
    let min_skirt_dark = if strict_two { 0.78 } else { 0.65 };
    let skirt_dark = maps.dark_frac(modal_left, row_bottom + pad, modal_right, modal_bottom);
    if skirt_dark < min_skirt_dark {
        return None;
    }

    // 4. Header band above the slot row: immediate dark strip above slot tops plus the broader
    //    `Select One Reward` / `REWARD` header backdrop (allowing centered gold title text).
    let lower_hdr_dark = maps.dark_frac(
        modal_left,
        row_top - lower_header_h,
        modal_right,
        row_top - pad,
    );
    let full_hdr_dark = maps.dark_frac(modal_left, modal_top, modal_right, row_top - pad);
    let (min_lower_hdr, min_full_hdr) = if strict_two {
        (0.75, 0.66)
    } else {
        (0.62, 0.54)
    };
    if lower_hdr_dark < min_lower_hdr || full_hdr_dark < min_full_hdr {
        return None;
    }

    // 5. Positive structural modal header chrome (language-independent EN/RU).
    if !has_reward_header_chrome(
        maps,
        norm_1440,
        (modal_left, modal_right),
        (row_left, row_right),
        (modal_top, row_top - pad),
    ) {
        return None;
    }

    // 6. Require at least one slot with non-empty interior item activity (rejects empty black
    //    decoys while remaining item-color-independent).
    if !slots.iter().any(|&r| has_reward_slot_content(norm_1440, r)) {
        return None;
    }

    Some((gap_mean + left_dark + right_dark + skirt_dark + lower_hdr_dark + full_hdr_dark) / 6.0)
}

/// Fixed-capacity stack monotonic deque for O(1) amortized sliding-window maximum queries
/// (window width <= 10 < 64, strictly non-decreasing query starts/ends, zero heap allocation).
struct SlidingMax64 {
    buf: [usize; 64],
    head: usize,
    tail: usize,
    cursor: usize,
}

impl SlidingMax64 {
    #[inline]
    const fn new() -> Self {
        Self {
            buf: [0; 64],
            head: 0,
            tail: 0,
            cursor: 0,
        }
    }

    #[inline]
    fn query(&mut self, data: &[u32], start: usize, end: usize) -> (usize, u32) {
        if self.cursor < start {
            self.head = 0;
            self.tail = 0;
            self.cursor = start;
        } else {
            while self.head < self.tail && self.buf[self.head & 63] < start {
                self.head += 1;
            }
        }
        while self.cursor <= end {
            let v = data[self.cursor];
            while self.head < self.tail && data[self.buf[(self.tail - 1) & 63]] < v {
                self.tail -= 1;
            }
            self.buf[self.tail & 63] = self.cursor;
            self.tail += 1;
            self.cursor += 1;
        }
        let idx = self.buf[self.head & 63];
        (idx, data[idx])
    }
}

/// Detects a centered `PoE` 2 `REWARD — Select One Reward` modal popup (`2..=8` horizontally
/// aligned ornate square framed slots over a dark modal backdrop with header band).
#[allow(clippy::too_many_lines, clippy::similar_names)]
fn detect_reward_modal(
    maps: &GridMaps,
    norm_1440: &FrameSnapshot,
    view: &NormalizedView,
    blocked: &[Rect],
) -> Option<DetectedPanelInternal> {
    const PROBE_SPAN: usize = 78;
    const MIN_PROBE_RIDGE: u32 = (PROBE_SPAN as u32) * 2;
    // Five disjoint <=10px right-wall bands spanning `REWARD_MIN_SIDE_1440..=REWARD_MAX_SIDE_1440`
    // so any inner vertical line >=10px inside the real border lives in a separate band.
    const WIDTH_BANDS: [(usize, usize); 5] =
        [(94, 103), (104, 113), (114, 123), (124, 133), (134, 142)];

    let search_y_min = (maps.h * 25 / 100).max(8);
    let search_y_max = (maps.h * 80 / 100).min(maps.h.saturating_sub(8));
    let search_x_min = 8usize;
    let search_x_max = maps.w.saturating_sub(8);
    if search_x_max <= search_x_min + REWARD_MIN_SIDE_1440 + 4
        || search_y_max <= search_y_min + REWARD_MIN_SIDE_1440 + 4
    {
        return None;
    }

    let y_end = search_y_max.saturating_sub(REWARD_MIN_SIDE_1440 + 2);
    let row_count = y_end.saturating_sub(search_y_min).div_ceil(2);
    let mut raw_boxes: Vec<(f64, f64, Rect)> = (0..row_count)
        .into_par_iter()
        .with_min_len(16)
        .fold(
            || (vec![0u32; maps.w], Vec::<(f64, f64, Rect)>::new()),
            |(mut v_probe, mut local_boxes), row_idx| {
                let y = search_y_min + row_idx * 2;
                if maps.h_seg(y, search_x_min, search_x_max) < MIN_PROBE_RIDGE
                    && maps.h_seg(y + 1, search_x_min, search_x_max) < MIN_PROBE_RIDGE
                {
                    return (v_probe, local_boxes);
                }

                // Contiguous L1-friendly vertical probe slice for `y + 8 .. y + 86`.
                let v_top = &maps.v_col[(y + 8) * maps.w..];
                let v_bot = &maps.v_col[(y + 8 + PROBE_SPAN) * maps.w..];
                for col in search_x_min..search_x_max {
                    v_probe[col] = v_bot[col] - v_top[col];
                }

                let mut band_max = [const { SlidingMax64::new() }; WIDTH_BANDS.len()];

                let mut x = search_x_min;
                while x + REWARD_MIN_SIDE_1440 + 2 < search_x_max {
                    // Fast 2-parity top-left corner ridge prefilter (safe for both 1px synthetic
                    // and multi-pixel ornate borders).
                    let left0 = v_probe[x];
                    let left1 = v_probe[x + 1];
                    let left_p = left0.max(left1);
                    if left_p < MIN_PROBE_RIDGE {
                        x += 2;
                        continue;
                    }
                    let top0 = maps.h_seg(y, x + 8, x + 8 + PROBE_SPAN);
                    let top1 = maps.h_seg(y + 1, x + 8, x + 8 + PROBE_SPAN);
                    let top_p = top0.max(top1);
                    if top_p < MIN_PROBE_RIDGE {
                        x += 2;
                        continue;
                    }
                    let ry0 = if top1 > top0 { y + 1 } else { y };
                    let rx0 = if left1 > left0 { x + 1 } else { x };

                    if blocked.iter().any(|b| {
                        rx0 >= b.x as usize
                            && ry0 >= b.y as usize
                            && rx0 + REWARD_MIN_SIDE_1440 <= (b.x.saturating_add(b.width)) as usize
                            && ry0 + REWARD_MIN_SIDE_1440 <= (b.y.saturating_add(b.height)) as usize
                    }) {
                        x += 2;
                        continue;
                    }

                    let max_w = REWARD_MAX_SIDE_1440.min(search_x_max.saturating_sub(rx0 + 3));
                    let max_h = REWARD_MAX_SIDE_1440.min(search_y_max.saturating_sub(ry0 + 3));
                    if max_w < REWARD_MIN_SIDE_1440 || max_h < REWARD_MIN_SIDE_1440 {
                        x += 2;
                        continue;
                    }

                    // O(1)-amortized right-wall peak lookup across five disjoint <=10px bands in
                    // L1-cached `v_probe`; keep every passing band peak without suppressing others.
                    let mut w_cands = [(0usize, 0u32); WIDTH_BANDS.len()];
                    let mut w_cand_len = 0usize;
                    for (band_idx, &(lo, hi)) in WIDTH_BANDS.iter().enumerate() {
                        if max_w < lo {
                            break;
                        }
                        let (col, right_p) =
                            band_max[band_idx].query(&v_probe, rx0 + lo, rx0 + hi.min(max_w));
                        if right_p >= MIN_PROBE_RIDGE {
                            let cw = col - rx0;
                            if w_cand_len == 0 || w_cands[w_cand_len - 1].0 != cw {
                                w_cands[w_cand_len] = (cw, right_p);
                                w_cand_len += 1;
                            }
                        }
                    }
                    if w_cand_len == 0 {
                        x += 2;
                        continue;
                    }

                    let mut best_refined: Option<(f64, f64, Rect)> = None;
                    for &(cw, right_p) in &w_cands[..w_cand_len] {
                        let h_lo = cw
                            .saturating_sub(REWARD_MAX_ASPECT_DIFF_1440)
                            .max(REWARD_MIN_SIDE_1440);
                        let h_hi = (cw + REWARD_MAX_ASPECT_DIFF_1440).min(max_h);
                        if h_hi < h_lo {
                            continue;
                        }

                        // O(1) darkness precheck before the 17-row bottom-wall scan to skip bright
                        // world textures early.
                        let approx_h = cw.min(max_h);
                        if maps.dark_frac(rx0 + 4, ry0 + 4, rx0 + cw - 4, ry0 + approx_h - 4) < 0.08
                        {
                            continue;
                        }

                        // Independent bottom-wall peak lookup within `|h - cw| <= 8` (catches
                        // rectangular `120x118/119/121/122` boxes on the first pass).
                        let mut best_h = h_lo;
                        let mut best_bot = 0u32;
                        for th in h_lo..=h_hi {
                            let hb = maps.h_seg(ry0 + th, rx0 + 8, rx0 + 8 + PROBE_SPAN);
                            if hb > best_bot {
                                best_bot = hb;
                                best_h = th;
                            }
                        }
                        if best_bot < MIN_PROBE_RIDGE {
                            continue;
                        }

                        // Cheap interior-contrast precheck before refinement/scoring to reject
                        // high-frequency dark noise in O(1).
                        let mid_v_p = v_probe[rx0 + cw / 2];
                        let mid_h_p = maps.h_seg(ry0 + best_h / 2, rx0 + 8, rx0 + 8 + PROBE_SPAN);
                        if (top_p + left_p + right_p + best_bot).saturating_mul(10)
                            < (mid_v_p + mid_h_p).saturating_mul(24)
                        {
                            continue;
                        }

                        let coarse_rect = Rect {
                            x: rx0 as u32,
                            y: ry0 as u32,
                            width: cw as u32,
                            height: best_h as u32,
                        };
                        if overlaps_any(coarse_rect, blocked) {
                            continue;
                        }

                        // Full-span ±1px corner / ±2px wall peak refinement.
                        let ry_hi = (ry0 + 1).min(search_y_max.saturating_sub(best_h + 2));
                        let best_ry = (ry0.saturating_sub(1)..=ry_hi)
                            .max_by_key(|&ty| maps.h_seg(ty, rx0 + 8, rx0 + cw - 8))
                            .unwrap_or(ry0);
                        let rx_hi = (rx0 + 1).min(search_x_max.saturating_sub(cw + 2));
                        let best_rx = (rx0.saturating_sub(1)..=rx_hi)
                            .max_by_key(|&tx| maps.v_seg(tx, best_ry + 8, best_ry + best_h - 8))
                            .unwrap_or(rx0);

                        let ref_w_lo = cw.saturating_sub(2).max(REWARD_MIN_SIDE_1440);
                        let ref_w_hi = (cw + 2)
                            .min(REWARD_MAX_SIDE_1440)
                            .min(search_x_max.saturating_sub(best_rx + 3));
                        let ref_w = (ref_w_lo..=ref_w_hi)
                            .max_by_key(|&tw| {
                                maps.v_seg(best_rx + tw, best_ry + 8, best_ry + best_h - 8)
                            })
                            .unwrap_or(cw);

                        let ref_h_lo = best_h.saturating_sub(2).max(REWARD_MIN_SIDE_1440);
                        let ref_h_hi = (best_h + 2)
                            .min(REWARD_MAX_SIDE_1440)
                            .min(search_y_max.saturating_sub(best_ry + 3));
                        let ref_h = (ref_h_lo..=ref_h_hi)
                            .max_by_key(|&th| {
                                maps.h_seg(best_ry + th, best_rx + 8, best_rx + ref_w - 8)
                            })
                            .unwrap_or(best_h);

                        for &(tx, ty, tw, th) in
                            &[(best_rx, best_ry, ref_w, ref_h), (rx0, ry0, cw, best_h)]
                        {
                            if let Some((sc, mean_side)) = score_reward_box(maps, tx, ty, tw, th) {
                                let r = Rect {
                                    x: tx as u32,
                                    y: ty as u32,
                                    width: tw as u32,
                                    height: th as u32,
                                };
                                if !overlaps_any(r, blocked)
                                    && best_refined.is_none_or(|(bs, _, _)| sc > bs)
                                {
                                    best_refined = Some((sc, mean_side, r));
                                }
                            }
                        }
                    }
                    if let Some(entry) = best_refined {
                        local_boxes.push(entry);
                    }
                    x += 2;
                }
                (v_probe, local_boxes)
            },
        )
        .map(|(_, local_boxes)| local_boxes)
        .reduce(Vec::new, |mut acc, mut part| {
            acc.append(&mut part);
            acc
        });

    if raw_boxes.len() < REWARD_MIN_SLOTS {
        return None;
    }

    // Non-maximum suppression: keep highest-scoring non-overlapping square boxes (deterministic
    // tie-breaking across parallel row chunks).
    raw_boxes.sort_unstable_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.2.x.cmp(&b.2.x))
            .then_with(|| a.2.y.cmp(&b.2.y))
            .then_with(|| a.2.width.cmp(&b.2.width))
            .then_with(|| a.2.height.cmp(&b.2.height))
    });
    let mut kept: Vec<(f64, f64, Rect)> = Vec::new();
    for &(sc, mean_side, rect) in &raw_boxes {
        if kept
            .iter()
            .all(|&(_, _, other)| !rects_overlap_significantly(rect, other))
        {
            kept.push((sc, mean_side, rect));
        }
    }
    if kept.len() < REWARD_MIN_SLOTS {
        return None;
    }

    // Sort kept boxes left-to-right to build uniform-pitch horizontal rows.
    kept.sort_unstable_by_key(|&(_, _, r)| (r.x, r.y));
    let center_x = |r: Rect| f64::from(r.x) + f64::from(r.width) * 0.5;
    let center_y = |r: Rect| f64::from(r.y) + f64::from(r.height) * 0.5;
    let zero_rect = Rect {
        x: 0,
        y: 0,
        width: 0,
        height: 0,
    };

    let mut best_row: Option<(f64, [Rect; REWARD_MAX_SLOTS], usize, f64, f64)> = None;
    for i in 0..kept.len() {
        let (sc_i, ms_i, ri) = kept[i];
        let cxi = center_x(ri);
        let cyi = center_y(ri);
        let wi = f64::from(ri.width);
        let hi = f64::from(ri.height);

        for j in (i + 1)..kept.len() {
            let (sc_j, ms_j, rj) = kept[j];
            let cxj = center_x(rj);
            let cyj = center_y(rj);
            let wj = f64::from(rj.width);
            let hj = f64::from(rj.height);

            if ri.y.abs_diff(rj.y) > 6 || (cyi - cyj).abs() > 6.0 {
                continue;
            }
            if (wi - wj).abs() > 0.08 * wi.max(wj) || (hi - hj).abs() > 0.08 * hi.max(hj) {
                continue;
            }
            let s_pair = (wi + hi + wj + hj) * 0.25;
            let pitch0 = cxj - cxi;
            if pitch0 < 1.35 * s_pair || pitch0 > 2.05 * s_pair {
                continue;
            }

            let mut run = [(0.0f64, 0.0f64, zero_rect); REWARD_MAX_SLOTS];
            run[0] = (sc_i, ms_i, ri);
            run[1] = (sc_j, ms_j, rj);
            let mut run_len = 2usize;
            let mut sum_w = wi + wj;
            let mut sum_h = hi + hj;
            let mut last_idx = j;

            // Widen preliminary extension tolerance to 18% (covers full ±8% pair spread so an
            // early short/long interval such as `[180, 199, 190, ...]` never truncates the row);
            // strict `<= 8%` max-deviation-from-mean is enforced on the completed row below.
            while run_len < REWARD_MAX_SLOTS {
                let first_cx = center_x(run[0].2);
                let last_cx = center_x(run[run_len - 1].2);
                let mean_pitch = (last_cx - first_cx) / ((run_len - 1) as f64);
                let expected_cx = last_cx + mean_pitch;
                let mean_w = sum_w / (run_len as f64);
                let mean_h = sum_h / (run_len as f64);

                let mut next_pick: Option<(usize, f64)> = None;
                for (k, &(_, _, rk)) in kept.iter().enumerate().skip(last_idx + 1) {
                    let cxk = center_x(rk);
                    let dx_err = (cxk - expected_cx).abs();
                    if dx_err > 0.18 * mean_pitch {
                        continue;
                    }
                    let cyk = center_y(rk);
                    if rk.y.abs_diff(ri.y) > 6 || (cyk - cyi).abs() > 6.0 {
                        continue;
                    }
                    let wk = f64::from(rk.width);
                    let hk = f64::from(rk.height);
                    if (wk - mean_w).abs() > 0.08 * mean_w || (hk - mean_h).abs() > 0.08 * mean_h {
                        continue;
                    }
                    if next_pick.is_none_or(|(_, best_err)| dx_err < best_err) {
                        next_pick = Some((k, dx_err));
                    }
                }

                let Some((k, _)) = next_pick else {
                    break;
                };
                run[run_len] = kept[k];
                run_len += 1;
                sum_w += f64::from(kept[k].2.width);
                sum_h += f64::from(kept[k].2.height);
                last_idx = k;
            }

            // If greedy 18% extension picked up a trailing outlier that violates the strict 8%
            // uniform-pitch rule, trim from the tail so valid shorter prefixes are preserved.
            let mut slots = [zero_rect; REWARD_MAX_SLOTS];
            for idx in 0..run_len {
                slots[idx] = run[idx].2;
            }
            let mut pitches = [0.0f64; REWARD_MAX_SLOTS - 1];
            let mut n = run_len;
            while n >= REWARD_MIN_SLOTS {
                let mut sum_p = 0.0f64;
                for idx in 0..(n - 1) {
                    let p = center_x(slots[idx + 1]) - center_x(slots[idx]);
                    pitches[idx] = p;
                    sum_p += p;
                }
                let mean_p = sum_p / ((n - 1) as f64);
                let uniform = n < 3
                    || pitches[..(n - 1)]
                        .iter()
                        .all(|&p| (p - mean_p).abs() <= 0.08 * mean_p);
                if uniform {
                    break;
                }
                n -= 1;
            }
            if n < REWARD_MIN_SLOTS {
                continue;
            }

            let row_slots = &slots[..n];
            let min_y = row_slots.iter().map(|r| r.y).min().unwrap_or(0);
            let max_y = row_slots.iter().map(|r| r.y).max().unwrap_or(0);
            if max_y.saturating_sub(min_y) > 6 {
                continue;
            }

            let mut ws = [0u32; REWARD_MAX_SLOTS];
            let mut hs = [0u32; REWARD_MAX_SLOTS];
            for idx in 0..n {
                ws[idx] = row_slots[idx].width;
                hs[idx] = row_slots[idx].height;
            }
            ws[..n].sort_unstable();
            hs[..n].sort_unstable();
            let median_w = f64::from(ws[n / 2]);
            let median_h = f64::from(hs[n / 2]);
            let median_s = f64::midpoint(median_w, median_h);

            let mean_pitch = pitches[..(n - 1)].iter().sum::<f64>() / ((n - 1) as f64);
            if mean_pitch < 1.35 * median_s || mean_pitch > 2.05 * median_s {
                continue;
            }

            // Horizontal row centering guard (tighter for `n == 2` to avoid 2-button HUD decoys).
            let row_x0 = f64::from(row_slots[0].x);
            let row_x1 = f64::from(row_slots[n - 1].x.saturating_add(row_slots[n - 1].width));
            let row_cx = f64::midpoint(row_x0, row_x1);
            let max_center_off = (if n == 2 { 0.14 } else { 0.22 }) * (maps.w as f64);
            if (row_cx - (maps.w as f64) * 0.5).abs() > max_center_off {
                continue;
            }

            // Extra symmetry & ridge floor for `n == 2`.
            if n == 2
                && (row_slots[0].width.abs_diff(row_slots[1].width) > 4
                    || row_slots[0].height.abs_diff(row_slots[1].height) > 4
                    || row_slots[0].y.abs_diff(row_slots[1].y) > 3
                    || run[0].1.min(run[1].1) < 4.5)
            {
                continue;
            }

            let Some(backdrop_dark) =
                verify_reward_modal_backdrop(maps, norm_1440, row_slots, median_s, blocked)
            else {
                continue;
            };

            let total_box_score: f64 = run[..n].iter().map(|&(sc, _, _)| sc).sum();
            let row_score = total_box_score * (0.5 + 0.5 * backdrop_dark);
            let replace = match &best_row {
                None => true,
                Some((best_sc, _, best_len, _, _)) => {
                    n > *best_len || (n == *best_len && row_score > *best_sc)
                }
            };
            if replace {
                best_row = Some((row_score, slots, n, median_w, median_h));
            }
        }
    }

    let (_, best_slots_arr, best_len, median_w, median_h) = best_row?;
    let slots = best_slots_arr[..best_len].to_vec();
    let min_x = slots.iter().map(|r| r.x).min().unwrap_or(0);
    let min_y = slots.iter().map(|r| r.y).min().unwrap_or(0);
    let max_x = slots
        .iter()
        .map(|r| r.x.saturating_add(r.width))
        .max()
        .unwrap_or(min_x + 1);
    let max_y = slots
        .iter()
        .map(|r| r.y.saturating_add(r.height))
        .max()
        .unwrap_or(min_y + 1);
    let panel_ref_bounds = Rect {
        x: min_x,
        y: min_y,
        width: max_x.saturating_sub(min_x).max(1),
        height: max_y.saturating_sub(min_y).max(1),
    };
    if overlaps_any(panel_ref_bounds, blocked) {
        return None;
    }

    Some(DetectedPanelInternal {
        panel: DetectedPanel {
            kind: StashPanelKind::RewardModal,
            rect_client: view.to_client_rect(panel_ref_bounds),
            cols: 0,
            rows: 0,
            cell_w: median_w * view.scale,
            cell_h: median_h * view.scale,
        },
        ref_origin_x: f64::from(min_x),
        ref_origin_y: f64::from(min_y),
        ref_cell_w: median_w,
        ref_cell_h: median_h,
        ref_bounds: panel_ref_bounds,
        irregular_slots: slots,
    })
}

fn detect_panels_internal(
    frame: &FrameSnapshot,
    exclude_rects: &[Rect],
    inventory_only: bool,
) -> Option<(NormalizedView, FrameSnapshot, Vec<DetectedPanelInternal>)> {
    if !frame.is_valid() || frame.width < 320 || frame.height < 240 {
        return None;
    }

    let (view, norm_1440) = normalize_to_1440(frame);
    if !norm_1440.is_valid() || norm_1440.width < 600 || norm_1440.height < 600 {
        return None;
    }

    let maps = compute_grid_maps(&norm_1440);
    let mut blocked: Vec<Rect> = exclude_rects
        .iter()
        .map(|&r| view.to_ref_rect(r))
        .filter(|r| r.width > 0 && r.height > 0)
        .collect();

    let mut panels: Vec<DetectedPanelInternal> = Vec::new();

    // 1. Canonical 12x5 Inventory on the right half first so the Equipment Paperdoll above it
    //    cannot steal the Inventory column as a taller grid.
    if let Some(inv) = detect_inventory_12x5(&maps, &view, &blocked) {
        blocked.push(inv.ref_bounds);
        panels.push(inv);
    }

    if inventory_only {
        return Some((view, norm_1440, panels));
    }

    // 2. Canonical 12x12 Regular Stash & 24x24 Quad Stash on the left half (disambiguated by periodicity).
    for p in detect_stash_12_or_24(&maps, &view, &blocked) {
        blocked.push(p.ref_bounds);
        panels.push(p);
    }

    // Snapshot canonical + excluded rects BEFORE general merchant grids so a sparse left-pane
    // `TradeOrMerchant` candidate can never suppress a real `SpecialtyTab`.
    let mut canonical_blocked = blocked.clone();

    // 3. General rectangular merchant / trade grids (5..=24 x 4..=24).
    for p in detect_general_merchant_grids(&maps, &view, &blocked) {
        blocked.push(p.ref_bounds);
        panels.push(p);
    }

    // 4. Centered `REWARD — Select One Reward` popup (2..=8 horizontal framed slots), avoiding
    //    any overlap with already-detected canonical panels, merchant grids, or excluded regions.
    //    Exclude only the RewardModal's bounding rect from `SpecialtyTab` (never globally
    //    suppressing a real non-overlapping left-side `SpecialtyTab`).
    if let Some(reward) = detect_reward_modal(&maps, &norm_1440, &view, &blocked) {
        blocked.push(reward.ref_bounds);
        canonical_blocked.push(reward.ref_bounds);
        panels.push(reward);
    }

    // 5. Irregular specialty tab framed 1x1 slots when no canonical stash (12x12/24x24),
    //    genuinely dense contiguous regular TradeOrMerchant grid, or large excluded left panel
    //    (Ritual Favours) covers the left half.
    let left_has_canonical_panel = panels.iter().any(|p| {
        let on_left = (p.ref_bounds.x as usize) < maps.w / 2;
        on_left
            && (matches!(
                p.panel.kind,
                StashPanelKind::RegularStash | StashPanelKind::QuadStash
            ) || (p.panel.kind == StashPanelKind::TradeOrMerchant
                && is_dense_regular_grid(&maps, p)))
    }) || canonical_blocked
        .iter()
        .any(|r| (r.x as usize) < maps.w / 2 && r.width >= 350 && r.height >= 350);
    if !left_has_canonical_panel
        && let Some(spec) =
            detect_specialty_tab(frame, &norm_1440, &maps, &view, &canonical_blocked)
    {
        panels.retain(|p| {
            !(p.panel.kind == StashPanelKind::TradeOrMerchant
                && rects_overlap_significantly(p.ref_bounds, spec.ref_bounds))
        });
        panels.push(spec);
    }

    panels.sort_unstable_by_key(|p| (p.panel.rect_client.x, p.panel.rect_client.y));
    Some((view, norm_1440, panels))
}

/// Structurally detects all open Stash, Quad Stash, Inventory, Merchant/Trade, and Specialty Tab
/// panels in a captured `PoE` 2 client frame, skipping any region overlapping `exclude_rects`.
#[must_use]
pub fn detect_stash_panels(frame: &FrameSnapshot, exclude_rects: &[Rect]) -> Vec<DetectedPanel> {
    detect_panels_internal(frame, exclude_rects, false)
        .map(|(_, _, panels)| panels.into_iter().map(|p| p.panel).collect())
        .unwrap_or_default()
}

// ============================================================================
// 2. Parallel Zero-Noise Slot Matching + Deterministic Overlap Resolution
// ============================================================================

#[derive(Debug, Clone)]
struct RegularMatchCandidate {
    col: u8,
    row: u8,
    w: u8,
    h: u8,
    ref_rect: Rect,
}

#[derive(Debug, Clone)]
struct AcceptedSlot {
    col: u8,
    row: u8,
    w: u8,
    h: u8,
    ref_rect: Rect,
    /// Inner icon rect (in 1440p coords) used for stack OCR (equals `ref_rect` on regular grids,
    /// centered inner crop on ornate `SpecialtyTab` frames).
    ocr_rect: Rect,
    panel_kind: StashPanelKind,
    match_kind: StashMatchKind,
    is_stackable: bool,
    is_unique: bool,
    score: f32,
    runner_up_margin: f32,
    priority: f32,
    tier_resolved: bool,
}

fn empty_stack_reading() -> StackOcrReading {
    StackOcrReading {
        status: StackRead::NoDigits,
        count: None,
        raw_text: String::new(),
        is_approximate: false,
        confidence: 0.0,
    }
}

/// Evaluates a single candidate patch against `bank` using the coarse prefilter + exact matcher,
/// enforcing zero-noise [`VisualConfidence::High`] filtering, `icon_ambiguous` / shared-art
/// rejection (except tiered currency / Uncut Support Gem families cleanly resolved via
/// `read_tier_numeral`), `omens_complete` guard, and caller `item_policy`.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn evaluate_candidate_patch<F>(
    raw_frame: &FrameSnapshot,
    view: &NormalizedView,
    norm_1440: &FrameSnapshot,
    ref_rect: Rect,
    slot_size: ItemSlotSize,
    panel_kind: StashPanelKind,
    col: u8,
    row: u8,
    bank: &PreparedIconBank,
    match_cfg: &IconMatchConfig,
    item_policy: &F,
) -> Option<AcceptedSlot>
where
    F: Fn(&PreparedIcon) -> StashItemPolicy + Sync,
{
    let bucket = bank.bucket_for(slot_size);
    if bucket.is_empty() {
        return None;
    }

    let outcome = match_slot_icon_in_frame_with_bank_outcome(
        norm_1440,
        ref_rect,
        slot_size,
        bank,
        match_cfg,
        SlotTint::Unknown,
    );

    match outcome {
        SlotMatchOutcome::Unmatched => None,
        SlotMatchOutcome::AmbiguousOmens(indices) => {
            if !bank.omens_complete() || indices.is_empty() {
                return None;
            }
            let mut ids = Vec::with_capacity(indices.len());
            let mut any_stackable = false;
            let mut all_unique = true;
            for ti in indices {
                let tmpl = bank.templates().get(ti)?;
                let policy = item_policy(tmpl);
                if !policy.allowed || tmpl.icon_ambiguous {
                    return None;
                }
                any_stackable |= policy.is_stackable;
                all_unique &= policy.is_unique;
                ids.push(tmpl.canonical_id.clone());
            }
            ids.sort_unstable();
            ids.dedup();
            if ids.is_empty() {
                return None;
            }
            Some(AcceptedSlot {
                col,
                row,
                w: slot_size.cols,
                h: slot_size.rows,
                ref_rect,
                ocr_rect: ref_rect,
                panel_kind,
                match_kind: StashMatchKind::AmbiguousOmens(ids),
                is_stackable: any_stackable,
                is_unique: all_unique,
                score: match_cfg.one_by_one.high_score,
                runner_up_margin: 0.0,
                priority: 0.70,
                tier_resolved: false,
            })
        }
        SlotMatchOutcome::Matched(m) => {
            let winner_tmpl = bank
                .templates()
                .iter()
                .find(|t| t.canonical_id == m.canonical_id && t.slot_size == slot_size)?;
            let requires_tier_ocr = slot_size == ItemSlotSize::ONE_BY_ONE
                && (m.icon_ambiguous || winner_tmpl.tiered_info().is_some());
            let (tmpl, tier_resolved) =
                if !requires_tier_ocr && m.visual_confidence == VisualConfidence::High {
                    (winner_tmpl, false)
                } else if slot_size == ItemSlotSize::ONE_BY_ONE
                    && m.score >= match_cfg.one_by_one.high_score
                    && m.effective_margin >= match_cfg.one_by_one.high_runner_up_margin
                {
                    let client_rect = view.to_client_rect(ref_rect);
                    let orig_crop = crop_rgba(raw_frame, client_rect)?;
                    let resolved = resolve_tiered_1x1_match(
                        &orig_crop,
                        &m,
                        bank.templates(),
                        match_cfg.one_by_one.high_score,
                        match_cfg.one_by_one.high_runner_up_margin,
                    )?;
                    (resolved, true)
                } else {
                    return None;
                };

            if !bank.omens_complete() && tmpl.is_omen_template() {
                return None;
            }
            let policy = item_policy(tmpl);
            if !policy.allowed {
                return None;
            }
            let area = f32::from(slot_size.cols) * f32::from(slot_size.rows);
            let priority = area * (m.score + 0.50 * m.effective_margin.clamp(0.0, 0.50));
            Some(AcceptedSlot {
                col,
                row,
                w: slot_size.cols,
                h: slot_size.rows,
                ref_rect,
                ocr_rect: ref_rect,
                panel_kind,
                match_kind: StashMatchKind::Single(tmpl.canonical_id.clone()),
                is_stackable: policy.is_stackable,
                is_unique: policy.is_unique,
                score: m.score,
                runner_up_margin: m.runner_up_margin,
                priority,
                tier_resolved,
            })
        }
    }
}

/// Checks whether a multi-cell candidate crosses an unbroken internal cell separator seam.
fn crosses_hard_internal_seam(
    vert_seams: &[f32],
    horiz_seams: &[f32],
    cols: usize,
    col: u8,
    row: u8,
    w: u8,
    h: u8,
) -> bool {
    const HARD_SEAM_CUTOFF: f32 = 0.82;
    let c0 = usize::from(col);
    let r0 = usize::from(row);
    let wu = usize::from(w);
    let hu = usize::from(h);

    for dc in 0..wu.saturating_sub(1) {
        let mut sum = 0.0f32;
        for dr in 0..hu {
            sum += vert_seams[(r0 + dr) * cols + (c0 + dc)];
        }
        if sum / (hu as f32) >= HARD_SEAM_CUTOFF {
            return true;
        }
    }
    for dr in 0..hu.saturating_sub(1) {
        let mut sum = 0.0f32;
        for dc in 0..wu {
            sum += horiz_seams[(r0 + dr) * cols + (c0 + dc)];
        }
        if sum / (wu as f32) >= HARD_SEAM_CUTOFF {
            return true;
        }
    }
    false
}

fn sort_accepted_slots(accepted: &mut [AcceptedSlot]) {
    accepted.sort_unstable_by(|a, b| {
        b.priority
            .total_cmp(&a.priority)
            .then_with(|| a.row.cmp(&b.row))
            .then_with(|| a.col.cmp(&b.col))
            .then_with(|| b.w.cmp(&a.w))
            .then_with(|| b.h.cmp(&a.h))
            .then_with(|| match (&a.match_kind, &b.match_kind) {
                (StashMatchKind::Single(sa), StashMatchKind::Single(sb)) => sa.cmp(sb),
                (StashMatchKind::Single(_), StashMatchKind::AmbiguousOmens(_)) => {
                    std::cmp::Ordering::Less
                }
                (StashMatchKind::AmbiguousOmens(_), StashMatchKind::Single(_)) => {
                    std::cmp::Ordering::Greater
                }
                (StashMatchKind::AmbiguousOmens(va), StashMatchKind::AmbiguousOmens(vb)) => {
                    va.cmp(vb)
                }
            })
    });
}

/// Scans a regular rectangular grid panel (`12x12`, `24x24`, `12x5`, or `TradeOrMerchant`) in
/// parallel via Rayon and resolves overlapping multi-cell/1x1 matches deterministically.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
fn scan_regular_panel<F>(
    raw_frame: &FrameSnapshot,
    view: &NormalizedView,
    norm_1440: &FrameSnapshot,
    panel: &DetectedPanelInternal,
    bank: &PreparedIconBank,
    match_cfg: &IconMatchConfig,
    item_policy: &F,
) -> Vec<AcceptedSlot>
where
    F: Fn(&PreparedIcon) -> StashItemPolicy + Sync,
{
    let cols = usize::from(panel.panel.cols);
    let rows = usize::from(panel.panel.rows);
    if cols == 0 || rows == 0 {
        return Vec::new();
    }

    let cell_count = cols * rows;
    let stats: Vec<_> = (0..cell_count)
        .into_par_iter()
        .map(|idx| {
            let r = (idx / cols) as u8;
            let c = (idx % cols) as u8;
            compute_cell_stats(norm_1440, panel.span_ref_rect(c, r, 1, 1))
        })
        .collect();

    let (empty_luma, empty_chroma, empty_patch) = estimate_empty_reference(&stats);
    let mut occupied = vec![false; cell_count];
    let mut any_occupied = false;
    for idx in 0..cell_count {
        let s = &stats[idx];
        let patch_diff = patch_l1_diff(&s.patch_rgb, &empty_patch);
        let luma_delta = (s.mean_luma - empty_luma).abs();
        let chroma_delta = s.mean_chroma - empty_chroma;
        let is_occ = patch_diff >= 9.5
            || luma_delta >= 12.0
            || chroma_delta >= 10.0
            || (s.std_luma >= 14.0 && s.edge_energy >= 6.0);
        occupied[idx] = is_occ;
        any_occupied |= is_occ;
    }
    if !any_occupied {
        return Vec::new();
    }

    // Measure internal seams between adjacent occupied cells (scales margin cleanly for Quad cells).
    let seam_margin = (panel.ref_cell_w.min(panel.ref_cell_h) / 8.0)
        .round()
        .clamp(3.0, 8.0) as u32;
    let mut vert_seams = vec![1.0f32; cell_count];
    let mut horiz_seams = vec![1.0f32; cell_count];

    for r in 0..rows {
        for c in 0..cols.saturating_sub(1) {
            let i0 = r * cols + c;
            if occupied[i0] && occupied[i0 + 1] {
                let bx = (panel.ref_origin_x + ((c + 1) as f64) * panel.ref_cell_w).round() as u32;
                let cell = panel.span_ref_rect(c as u8, r as u8, 1, 1);
                let y0 = cell.y.saturating_add(seam_margin);
                let y1 = cell
                    .y
                    .saturating_add(cell.height)
                    .saturating_sub(seam_margin);
                if y1 > y0 && bx >= 6 && bx + 6 < norm_1440.width {
                    vert_seams[i0] = score_seam_line(norm_1440, bx, y0, y1, true);
                }
            }
        }
    }
    for r in 0..rows.saturating_sub(1) {
        for c in 0..cols {
            let i0 = r * cols + c;
            if occupied[i0] && occupied[i0 + cols] {
                let by = (panel.ref_origin_y + ((r + 1) as f64) * panel.ref_cell_h).round() as u32;
                let cell = panel.span_ref_rect(c as u8, r as u8, 1, 1);
                let x0 = cell.x.saturating_add(seam_margin);
                let x1 = cell
                    .x
                    .saturating_add(cell.width)
                    .saturating_sub(seam_margin);
                if x1 > x0 && by >= 6 && by + 6 < norm_1440.height {
                    horiz_seams[i0] = score_seam_line(norm_1440, by, x0, x1, false);
                }
            }
        }
    }

    // Active slot sizes that actually have at least one template in `bank`.
    let active_sizes: Vec<(u8, u8)> = ALL_SLOT_SIZES
        .iter()
        .copied()
        .filter(|&(w, h)| {
            !bank
                .bucket_for(ItemSlotSize { cols: w, rows: h })
                .is_empty()
        })
        .collect();
    if active_sizes.is_empty() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    let mut seam_skipped_tall = Vec::new();
    for r in 0..panel.panel.rows {
        for c in 0..panel.panel.cols {
            if !occupied[usize::from(r) * cols + usize::from(c)] {
                continue;
            }
            for &(w, h) in &active_sizes {
                if c.saturating_add(w) > panel.panel.cols || r.saturating_add(h) > panel.panel.rows
                {
                    continue;
                }
                let mut all_occ = true;
                for dr in 0..h {
                    for dc in 0..w {
                        if !occupied[usize::from(r + dr) * cols + usize::from(c + dc)] {
                            all_occ = false;
                            break;
                        }
                    }
                    if !all_occ {
                        break;
                    }
                }
                if !all_occ {
                    continue;
                }
                if usize::from(w) * usize::from(h) > 1
                    && crosses_hard_internal_seam(&vert_seams, &horiz_seams, cols, c, r, w, h)
                {
                    if matches!((w, h), (1 | 2, 4)) {
                        seam_skipped_tall.push(RegularMatchCandidate {
                            col: c,
                            row: r,
                            w,
                            h,
                            ref_rect: panel.span_ref_rect(c, r, w, h),
                        });
                    }
                    continue;
                }
                candidates.push(RegularMatchCandidate {
                    col: c,
                    row: r,
                    w,
                    h,
                    ref_rect: panel.span_ref_rect(c, r, w, h),
                });
            }
        }
    }

    let mut accepted: Vec<AcceptedSlot> = candidates
        .par_iter()
        .filter_map(|cand| {
            evaluate_candidate_patch(
                raw_frame,
                view,
                norm_1440,
                cand.ref_rect,
                ItemSlotSize {
                    cols: cand.w,
                    rows: cand.h,
                },
                panel.panel.kind,
                cand.col,
                cand.row,
                bank,
                match_cfg,
                item_policy,
            )
        })
        .collect();

    // Deterministic overlap resolution: sort by priority (coverage * confidence), then tie-break
    // deterministically by reading order and canonical ID, and claim grid cells greedily.
    sort_accepted_slots(&mut accepted);

    let mut claimed = vec![false; cell_count];
    let mut resolved = Vec::with_capacity(accepted.len());
    for slot in accepted {
        let mut overlaps = false;
        for dr in 0..slot.h {
            for dc in 0..slot.w {
                if claimed[usize::from(slot.row + dr) * cols + usize::from(slot.col + dc)] {
                    overlaps = true;
                    break;
                }
            }
            if overlaps {
                break;
            }
        }
        if overlaps {
            continue;
        }
        for dr in 0..slot.h {
            for dc in 0..slot.w {
                claimed[usize::from(slot.row + dr) * cols + usize::from(slot.col + dc)] = true;
            }
        }
        resolved.push(slot);
    }

    // Bounded fallback pass for 1x4 / 2x4 unique items (e.g. WAR SPOILS staves whose grid
    // dividers remain visible across red item backgrounds): inspect only seam-skipped 1x4/2x4
    // rects whose cells are all still unclaimed by confirmed normal-pass items.
    let tall_fallback_cands: Vec<RegularMatchCandidate> = seam_skipped_tall
        .into_iter()
        .filter(|cand| {
            for dr in 0..cand.h {
                for dc in 0..cand.w {
                    if claimed[usize::from(cand.row + dr) * cols + usize::from(cand.col + dc)] {
                        return false;
                    }
                }
            }
            true
        })
        .collect();

    if !tall_fallback_cands.is_empty() {
        let mut tall_accepted: Vec<AcceptedSlot> = tall_fallback_cands
            .par_iter()
            .filter_map(|cand| {
                evaluate_candidate_patch(
                    raw_frame,
                    view,
                    norm_1440,
                    cand.ref_rect,
                    ItemSlotSize {
                        cols: cand.w,
                        rows: cand.h,
                    },
                    panel.panel.kind,
                    cand.col,
                    cand.row,
                    bank,
                    match_cfg,
                    item_policy,
                )
                .filter(|slot| {
                    slot.is_unique && matches!(slot.match_kind, StashMatchKind::Single(_))
                })
            })
            .collect();

        sort_accepted_slots(&mut tall_accepted);
        for slot in tall_accepted {
            let mut overlaps = false;
            for dr in 0..slot.h {
                for dc in 0..slot.w {
                    if claimed[usize::from(slot.row + dr) * cols + usize::from(slot.col + dc)] {
                        overlaps = true;
                        break;
                    }
                }
                if overlaps {
                    break;
                }
            }
            if overlaps {
                continue;
            }
            for dr in 0..slot.h {
                for dc in 0..slot.w {
                    claimed[usize::from(slot.row + dr) * cols + usize::from(slot.col + dc)] = true;
                }
            }
            resolved.push(slot);
        }
    }

    resolved.sort_unstable_by_key(|s| (s.row, s.col));
    resolved
}

/// Computes `(primary_crop, fallback_crop)` inside an ornate `SpecialtyTab` outer frame rect:
/// when the outer frame exceeds `72px`, centers a nominal `70px` cell inside it (skipping the
/// `3..5px` ornate border); for `54..=72px` framed slots (e.g. Rune/Socketables slots), tries a
/// `2px` inner crop and the full outer box.
#[inline]
fn specialty_inner_crops(outer: Rect) -> (Rect, Rect) {
    let nominal = NOMINAL_CELL_PX_1440.round() as u32;
    if outer.width > 72 || outer.height > 72 {
        let iw = outer.width.min(nominal);
        let ih = outer.height.min(nominal);
        let dx = outer.width.saturating_sub(iw) / 2;
        let dy = outer.height.saturating_sub(ih) / 2;
        let centered = Rect {
            x: outer.x.saturating_add(dx),
            y: outer.y.saturating_add(dy),
            width: iw,
            height: ih,
        };
        let slight_inset = Rect {
            x: outer.x.saturating_add(2),
            y: outer.y.saturating_add(2),
            width: outer.width.saturating_sub(4).max(1),
            height: outer.height.saturating_sub(4).max(1),
        };
        (centered, slight_inset)
    } else {
        let slight_inset = Rect {
            x: outer.x.saturating_add(2),
            y: outer.y.saturating_add(2),
            width: outer.width.saturating_sub(4).max(1),
            height: outer.height.saturating_sub(4).max(1),
        };
        (slight_inset, outer)
    }
}

/// Computes `(primary_crop, fallback_crop)` for an ornate [`StashPanelKind::RewardModal`] slot.
/// Unlike [`specialty_inner_crops`], does NOT clamp to `70px` so large `94..=142px` modal slots
/// keep their full icon framing; strips only the ~2% frame border ridge (`2..=3px` at 1440p)
/// first and falls back to the full outer frame rect.
#[inline]
fn reward_modal_crops(outer: Rect) -> (Rect, Rect) {
    let inset_x = ((f64::from(outer.width) * 0.018).round() as u32).clamp(2, 3);
    let inset_y = ((f64::from(outer.height) * 0.018).round() as u32).clamp(2, 3);
    let inner = Rect {
        x: outer.x.saturating_add(inset_x),
        y: outer.y.saturating_add(inset_y),
        width: outer.width.saturating_sub(inset_x.saturating_mul(2)).max(1),
        height: outer
            .height
            .saturating_sub(inset_y.saturating_mul(2))
            .max(1),
    };
    (inner, outer)
}

/// Scans irregular framed `1x1` slots inside a [`StashPanelKind::SpecialtyTab`] or
/// [`StashPanelKind::RewardModal`] in parallel, separating the outer frame rect (used for overlay
/// badge placement) from the inner icon crop (used for template matching and stack OCR).
#[allow(clippy::too_many_arguments)]
fn scan_specialty_panel<F>(
    raw_frame: &FrameSnapshot,
    view: &NormalizedView,
    norm_1440: &FrameSnapshot,
    panel: &DetectedPanelInternal,
    bank: &PreparedIconBank,
    match_cfg: &IconMatchConfig,
    item_policy: &F,
) -> Vec<AcceptedSlot>
where
    F: Fn(&PreparedIcon) -> StashItemPolicy + Sync,
{
    if panel.irregular_slots.is_empty() || bank.bucket_for(ItemSlotSize::ONE_BY_ONE).is_empty() {
        return Vec::new();
    }

    let panel_kind = panel.panel.kind;
    let mut resolved: Vec<AcceptedSlot> = panel
        .irregular_slots
        .par_iter()
        .filter_map(|&outer_rect| {
            let (primary_crop, fallback_crop) = if panel_kind == StashPanelKind::RewardModal {
                reward_modal_crops(outer_rect)
            } else {
                specialty_inner_crops(outer_rect)
            };
            let mut best = evaluate_candidate_patch(
                raw_frame,
                view,
                norm_1440,
                primary_crop,
                ItemSlotSize::ONE_BY_ONE,
                panel_kind,
                0,
                0,
                bank,
                match_cfg,
                item_policy,
            );
            if best.is_none() && fallback_crop != primary_crop {
                best = evaluate_candidate_patch(
                    raw_frame,
                    view,
                    norm_1440,
                    fallback_crop,
                    ItemSlotSize::ONE_BY_ONE,
                    panel_kind,
                    0,
                    0,
                    bank,
                    match_cfg,
                    item_policy,
                );
            }
            best.map(|mut slot| {
                slot.ocr_rect = slot.ref_rect;
                slot.ref_rect = outer_rect;
                slot
            })
        })
        .collect();
    resolved.sort_unstable_by_key(|s| (s.ref_rect.y, s.ref_rect.x));
    resolved
}

/// Detects all open stash/inventory/merchant/specialty/reward-modal panels in `frame`, matches
/// whitelisted stackables and uniques at strict [`VisualConfidence::High`] with zero `?` noise,
/// and runs stack-quantity OCR on original-resolution crops for confirmed stackables.
#[must_use]
pub fn scan_stash_frame<F>(
    frame: &FrameSnapshot,
    bank: &PreparedIconBank,
    item_policy: F,
    config: &StashScanConfig,
) -> StashScanResult
where
    F: Fn(&PreparedIcon) -> StashItemPolicy + Sync,
{
    let Some((view, norm_1440, detected)) =
        detect_panels_internal(frame, &config.exclude_rects, config.inventory_only)
    else {
        return StashScanResult {
            panels: Vec::new(),
            slots: Vec::new(),
        };
    };

    let panels: Vec<DetectedPanel> = detected.iter().map(|p| p.panel).collect();
    if bank.is_empty() {
        return StashScanResult {
            panels,
            slots: Vec::new(),
        };
    }

    let mut all_accepted: Vec<AcceptedSlot> = Vec::new();
    for panel in &detected {
        let matched = if matches!(
            panel.panel.kind,
            StashPanelKind::SpecialtyTab | StashPanelKind::RewardModal
        ) {
            scan_specialty_panel(
                frame,
                &view,
                &norm_1440,
                panel,
                bank,
                &config.match_config,
                &item_policy,
            )
        } else {
            scan_regular_panel(
                frame,
                &view,
                &norm_1440,
                panel,
                bank,
                &config.match_config,
                &item_policy,
            )
        };
        all_accepted.extend(matched);
    }

    // Map matched slots back to client coords and run stack OCR on the original-resolution crop
    // for confirmed stackables.
    let slots: Vec<StashSlotMatch> = all_accepted
        .into_par_iter()
        .map(|slot| {
            let client_rect = view.to_client_rect(slot.ref_rect);
            let ocr_client_rect = view.to_client_rect(slot.ocr_rect);
            let stack = if slot.is_stackable {
                let inner = crop_rgba(frame, ocr_client_rect)
                    .map_or_else(empty_stack_reading, |crop| {
                        read_stack_count_detailed(&crop.rgba, crop.width, crop.height)
                    });
                let try_outer = matches!(
                    slot.panel_kind,
                    StashPanelKind::SpecialtyTab | StashPanelKind::RewardModal
                ) && client_rect != ocr_client_rect
                    && (!matches!(inner.status, StackRead::Known(_)) || inner.confidence < 0.72);
                if try_outer {
                    let outer = crop_rgba(frame, client_rect)
                        .map_or_else(empty_stack_reading, |crop| {
                            read_stack_count_detailed(&crop.rgba, crop.width, crop.height)
                        });
                    match (inner.status, outer.status) {
                        (StackRead::Known(_), StackRead::Known(_)) => {
                            if outer.confidence > inner.confidence {
                                outer
                            } else {
                                inner
                            }
                        }
                        (_, StackRead::Known(_)) => outer,
                        _ => inner,
                    }
                } else {
                    inner
                }
            } else {
                empty_stack_reading()
            };
            StashSlotMatch {
                rect: client_rect,
                panel_kind: slot.panel_kind,
                match_kind: slot.match_kind,
                is_stackable: slot.is_stackable,
                is_unique: slot.is_unique,
                stack,
                score: slot.score,
                runner_up_margin: slot.runner_up_margin,
                tier_resolved: slot.tier_resolved,
            }
        })
        .collect();

    StashScanResult { panels, slots }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::cast_possible_wrap,
    clippy::similar_names
)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::ritual::{IconTemplate, locate_ritual_grid};

    fn blank_frame(w: u32, h: u32) -> FrameSnapshot {
        let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _ in 0..(w as usize * h as usize) {
            rgba.extend_from_slice(&[28, 25, 22, 255]);
        }
        FrameSnapshot {
            width: w,
            height: h,
            rgba,
        }
    }

    fn draw_grid(frame: &mut FrameSnapshot, ox: u32, oy: u32, cols: u8, rows: u8, cell: f64) {
        let gw = (cell * f64::from(cols)).round() as u32;
        let gh = (cell * f64::from(rows)).round() as u32;
        let stride = (frame.width as usize) * 4;

        // Fill dark cell interiors.
        for y in oy..(oy + gh).min(frame.height) {
            for x in ox..(ox + gw).min(frame.width) {
                let off = (y as usize) * stride + (x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[10, 10, 12, 255]);
            }
        }
        // Draw thin 1px bright gridlines.
        for c in 0..=u32::from(cols) {
            let lx = ox + (f64::from(c) * cell).round() as u32;
            if lx < frame.width {
                for y in oy..=(oy + gh).min(frame.height - 1) {
                    let off = (y as usize) * stride + (lx as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[64, 58, 50, 255]);
                }
            }
        }
        for r in 0..=u32::from(rows) {
            let ly = oy + (f64::from(r) * cell).round() as u32;
            if ly < frame.height {
                for x in ox..=(ox + gw).min(frame.width - 1) {
                    let off = (ly as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[64, 58, 50, 255]);
                }
            }
        }
    }

    fn draw_framed_rect(frame: &mut FrameSnapshot, x: u32, y: u32, w: u32, h: u32) {
        let stride = (frame.width as usize) * 4;
        for py in y..(y + h).min(frame.height) {
            for px in x..(x + w).min(frame.width) {
                let on_border = px == x || px == x + w - 1 || py == y || py == y + h - 1;
                let color = if on_border {
                    [72, 64, 54, 255]
                } else {
                    [10, 10, 12, 255]
                };
                let off = (py as usize) * stride + (px as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&color);
            }
        }
    }

    fn draw_framed_box(frame: &mut FrameSnapshot, x: u32, y: u32, side: u32) {
        draw_framed_rect(frame, x, y, side, side);
    }

    fn synth_distinct_icon(kind: u8, w: u32, h: u32) -> FrameSnapshot {
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        let cx = (w as f32) * 0.5;
        let cy = (h as f32) * 0.5;
        let rx = (w as f32) * 0.42;
        let ry = (h as f32) * 0.42;

        for y in 0..h {
            for x in 0..w {
                let dx = ((x as f32) - cx) / rx;
                let dy = ((y as f32) - cy) / ry;
                let d = (dx * dx + dy * dy).sqrt();
                if d > 1.0 {
                    continue;
                }
                let t = 1.0 - d;
                let px = match kind {
                    0 => {
                        // Gold Exalted-style orb with vertical ridge
                        let ridge = if dx.abs() < 0.16 { 60.0 } else { 0.0 };
                        [
                            (185.0 * t + 50.0 + ridge).min(255.0) as u8,
                            (140.0 * t + 35.0 + ridge * 0.6).min(255.0) as u8,
                            (35.0 * t + 10.0).min(255.0) as u8,
                            255,
                        ]
                    }
                    1 => {
                        // Blue-silver Divine-style ring
                        let ring = if (d - 0.52).abs() < 0.16 { 80.0 } else { 0.0 };
                        [
                            (60.0 * t + 30.0 + ring).min(255.0) as u8,
                            (145.0 * t + 45.0 + ring).min(255.0) as u8,
                            (215.0 * t + 40.0).min(255.0) as u8,
                            255,
                        ]
                    }
                    2 => {
                        // Crimson-purple diagonal emblem (e.g. Unique armour)
                        let diag = if (dx - dy).abs() < 0.20 { 85.0 } else { 0.0 };
                        [
                            (195.0 * t + 35.0 + diag).min(255.0) as u8,
                            (45.0 * t + 15.0).min(255.0) as u8,
                            (155.0 * t + 30.0 + diag * 0.5).min(255.0) as u8,
                            255,
                        ]
                    }
                    3 => {
                        // Emerald horizontal blade (3x1 unique)
                        let stripe = if dy.abs() < 0.22 { 85.0 } else { 0.0 };
                        [
                            (30.0 * t + 15.0).min(255.0) as u8,
                            (185.0 * t + 45.0 + stripe).min(255.0) as u8,
                            (80.0 * t + 20.0 + stripe * 0.4).min(255.0) as u8,
                            255,
                        ]
                    }
                    _ => {
                        // Unmatched rare/greyish-brown rock pattern
                        let checker = if ((x / 6) + (y / 6)) % 2 == 0 {
                            35.0
                        } else {
                            0.0
                        };
                        [
                            (95.0 * t + 25.0 + checker).min(255.0) as u8,
                            (82.0 * t + 22.0 + checker).min(255.0) as u8,
                            (68.0 * t + 18.0 + checker).min(255.0) as u8,
                            255,
                        ]
                    }
                };
                let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
                rgba[off..off + 4].copy_from_slice(&px);
            }
        }
        FrameSnapshot {
            width: w,
            height: h,
            rgba,
        }
    }

    fn blit_icon(frame: &mut FrameSnapshot, icon: &FrameSnapshot, rect: Rect) {
        let resized = if icon.width > rect.width || icon.height > rect.height {
            crate::game_view::resize_region_box_area(
                icon,
                0,
                0,
                icon.width,
                icon.height,
                rect.width,
                rect.height,
            )
        } else {
            crate::game_view::resize_region_bilinear(
                icon,
                0,
                0,
                icon.width,
                icon.height,
                rect.width,
                rect.height,
            )
        };
        let stride = (frame.width as usize) * 4;
        for y in 0..rect.height {
            let dy = rect.y + y;
            if dy >= frame.height {
                continue;
            }
            for x in 0..rect.width {
                let dx = rect.x + x;
                if dx >= frame.width {
                    continue;
                }
                let soff = ((y as usize) * (resized.width as usize) + (x as usize)) * 4;
                if resized.rgba[soff + 3] >= 128 {
                    let doff = (dy as usize) * stride + (dx as usize) * 4;
                    frame.rgba[doff..doff + 4].copy_from_slice(&resized.rgba[soff..soff + 4]);
                }
            }
        }
    }

    fn draw_stack_digits(frame: &mut FrameSnapshot, rect: Rect, text: &str) {
        const GLYPHS: &[(char, [&str; 12])] = &[
            (
                '0',
                [
                    "..####..", ".##..##.", "##....##", "##....##", "##....##", "##....##",
                    "##....##", "##....##", "##....##", "##....##", ".##..##.", "..####..",
                ],
            ),
            (
                '1',
                [
                    "...##...", "..###...", ".####...", "...##...", "...##...", "...##...",
                    "...##...", "...##...", "...##...", "...##...", ".######.", ".######.",
                ],
            ),
            (
                '2',
                [
                    ".######.", "##....##", "......##", "......##", ".....##.", "....##..",
                    "...##...", "..##....", ".##.....", "##......", "########", "########",
                ],
            ),
            (
                '4',
                [
                    "....###.", "...####.", "..##.##.", ".##..##.", "##...##.", "##...##.",
                    "########", "########", ".....##.", ".....##.", ".....##.", ".....##.",
                ],
            ),
            (
                '5',
                [
                    "########", "########", "##......", "##......", "#######.", "##....##",
                    "......##", "......##", "......##", "##....##", ".######.", "..####..",
                ],
            ),
        ];

        let paint_digits = |buf: &mut [u8], bw: u32, bh: u32, start_x: u32, start_y: u32| {
            let mut cx = start_x;
            for ch in text.chars() {
                let Some((_, rows)) = GLYPHS.iter().find(|(c, _)| *c == ch) else {
                    continue;
                };
                for (ry, row) in rows.iter().enumerate() {
                    for (rx, b) in row.bytes().enumerate() {
                        if b == b'#' {
                            for oy in -1i32..=1 {
                                for ox in -1i32..=1 {
                                    let px = (cx as i32 + rx as i32 + ox).clamp(0, bw as i32 - 1)
                                        as usize;
                                    let py = (start_y as i32 + ry as i32 + oy)
                                        .clamp(0, bh as i32 - 1)
                                        as usize;
                                    let off = (py * (bw as usize) + px) * 4;
                                    buf[off..off + 4].copy_from_slice(&[6, 6, 8, 255]);
                                }
                            }
                        }
                    }
                }
                for (ry, row) in rows.iter().enumerate() {
                    for (rx, b) in row.bytes().enumerate() {
                        if b == b'#' {
                            let px = ((cx as usize) + rx).min(bw as usize - 1);
                            let py = ((start_y as usize) + ry).min(bh as usize - 1);
                            let off = (py * (bw as usize) + px) * 4;
                            buf[off..off + 4].copy_from_slice(&[245, 240, 225, 255]);
                        }
                    }
                }
                cx += 10;
            }
        };

        if rect.width >= 56 && rect.height >= 56 {
            let mut crop = crop_rgba(frame, rect).unwrap();
            paint_digits(&mut crop.rgba, crop.width, crop.height, 4, 4);
            blit_icon(frame, &crop, rect);
        } else {
            // For small Quad cells (<56px), render at 48x48 over cell art (~8.75px tall on 35px
            // cells, matching PoE 2's readable Quad stack font) and Triangle-downscale.
            let existing = crop_rgba(frame, rect).unwrap();
            let mut cell = crate::game_view::resize_region_bilinear(
                &existing,
                0,
                0,
                existing.width,
                existing.height,
                48,
                48,
            );
            paint_digits(&mut cell.rgba, 48, 48, 3, 3);
            let img = image::RgbaImage::from_raw(48, 48, cell.rgba).unwrap();
            let scaled = image::imageops::resize(
                &img,
                rect.width,
                rect.height,
                image::imageops::FilterType::Triangle,
            );
            let snap = FrameSnapshot {
                width: rect.width,
                height: rect.height,
                rgba: scaled.into_raw(),
            };
            blit_icon(frame, &snap, rect);
        }
    }

    fn build_test_bank() -> PreparedIconBank {
        let t_ex = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "exalted-orb".to_owned(),
            name: "Exalted Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: synth_distinct_icon(0, 70, 70),
        })
        .unwrap()
        .with_is_stackable(true);

        let t_div = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "divine-orb".to_owned(),
            name: "Divine Orb".to_owned(),
            slot_size: ItemSlotSize::ONE_BY_ONE,
            image: synth_distinct_icon(1, 70, 70),
        })
        .unwrap()
        .with_is_stackable(true);

        let t_unique_2x3 = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "unique-plate".to_owned(),
            name: "Unique Plate".to_owned(),
            slot_size: ItemSlotSize { cols: 2, rows: 3 },
            image: synth_distinct_icon(2, 140, 210),
        })
        .unwrap()
        .with_is_unique(true);

        let t_unique_3x1 = PreparedIcon::prepare(&IconTemplate {
            canonical_id: "unique-belt-3x1".to_owned(),
            name: "Unique Wide Blade".to_owned(),
            slot_size: ItemSlotSize { cols: 3, rows: 1 },
            image: synth_distinct_icon(3, 210, 70),
        })
        .unwrap()
        .with_is_unique(true);

        PreparedIconBank::new(vec![t_ex, t_div, t_unique_2x3, t_unique_3x1], true)
    }

    #[test]
    fn detects_12x12_regular_stash_and_matches_stackables_and_multicell_uniques() {
        let mut frame = blank_frame(2560, 1440);
        let ox = 40u32;
        let oy = 210u32;
        let cell = NOMINAL_CELL_PX_1440;
        draw_grid(&mut frame, ox, oy, 12, 12, cell);

        // Place 1x1 Divine Orb with stack 24 at (1, 1)
        let div_rect = Rect {
            x: ox + cell.round() as u32,
            y: oy + cell.round() as u32,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(1, 70, 70), div_rect);
        draw_stack_digits(&mut frame, div_rect, "24");

        // Place 2x3 Unique Plate at (4, 2)
        let plate_rect = Rect {
            x: ox + (4.0 * cell).round() as u32,
            y: oy + (2.0 * cell).round() as u32,
            width: (2.0 * cell).round() as u32,
            height: (3.0 * cell).round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(2, 140, 210), plate_rect);

        // Place 3x1 Unique Wide Blade at (6, 8)
        let wide_rect = Rect {
            x: ox + (6.0 * cell).round() as u32,
            y: oy + (8.0 * cell).round() as u32,
            width: (3.0 * cell).round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(3, 210, 70), wide_rect);

        // Place unmatched rare item at (10, 10) -> must produce ZERO false positives!
        let rare_rect = Rect {
            x: ox + (10.0 * cell).round() as u32,
            y: oy + (10.0 * cell).round() as u32,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(99, 70, 70), rare_rect);

        let bank = build_test_bank();
        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );

        assert_eq!(
            res.panels.len(),
            1,
            "expected 1 panel, got {:?}",
            res.panels
        );
        assert_eq!(res.panels[0].kind, StashPanelKind::RegularStash);
        assert_eq!((res.panels[0].cols, res.panels[0].rows), (12, 12));

        assert_eq!(
            res.slots.len(),
            3,
            "expected 3 matched slots, got {:?}",
            res.slots
        );
        let div = res
            .slots
            .iter()
            .find(|s| s.match_kind == StashMatchKind::Single("divine-orb".to_owned()))
            .expect("divine orb");
        assert!(div.is_stackable);
        assert!(!div.is_unique);
        assert_eq!(div.stack.status, StackRead::Known(24));

        let plate = res
            .slots
            .iter()
            .find(|s| s.match_kind == StashMatchKind::Single("unique-plate".to_owned()))
            .expect("unique plate");
        assert!(plate.is_unique);
        assert!(!plate.is_stackable);
        assert_eq!(plate.stack.status, StackRead::NoDigits);

        let wide = res
            .slots
            .iter()
            .find(|s| s.match_kind == StashMatchKind::Single("unique-belt-3x1".to_owned()))
            .expect("3x1 unique");
        assert!(wide.is_unique);
    }

    #[test]
    fn detects_24x24_quad_stash_without_misclassifying_as_12x12() {
        let mut frame = blank_frame(2560, 1440);
        let ox = 40u32;
        let oy = 210u32;
        let qcell = QUAD_CELL_PX_1440;
        draw_grid(&mut frame, ox, oy, 24, 24, qcell);

        // Place Exalted Orb with stack 15 at Quad cell (5, 7)
        let ex_rect = Rect {
            x: ox + (5.0 * qcell).round() as u32,
            y: oy + (7.0 * qcell).round() as u32,
            width: qcell.round() as u32,
            height: qcell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(0, 70, 70), ex_rect);
        draw_stack_digits(&mut frame, ex_rect, "15");

        let bank = build_test_bank();
        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );

        assert_eq!(
            res.panels.len(),
            1,
            "expected 1 Quad panel, got {:?}",
            res.panels
        );
        assert_eq!(
            res.panels[0].kind,
            StashPanelKind::QuadStash,
            "24x24 Quad tab MUST NOT be misclassified as 12x12 RegularStash"
        );
        assert_eq!((res.panels[0].cols, res.panels[0].rows), (24, 24));
        assert_eq!(
            res.slots.len(),
            1,
            "expected 1 matched Quad slot, got {:?}",
            res.slots
        );
        assert_eq!(
            res.slots[0].match_kind,
            StashMatchKind::Single("exalted-orb".to_owned())
        );
        assert_eq!(res.slots[0].panel_kind, StashPanelKind::QuadStash);
        assert_eq!(res.slots[0].stack.status, StackRead::Known(15));
    }

    #[test]
    fn detects_dual_stash_and_inventory_simultaneously() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        draw_grid(&mut frame, 38, 210, 12, 12, cell);
        draw_grid(&mut frame, 1665, 765, 12, 5, cell);

        // One Exalted Orb in Stash, one Divine Orb in Inventory
        let stash_slot = Rect {
            x: 38 + (2.0 * cell).round() as u32,
            y: 210 + (3.0 * cell).round() as u32,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(0, 70, 70), stash_slot);

        let inv_slot = Rect {
            x: 1665 + (4.0 * cell).round() as u32,
            y: 765 + (2.0 * cell).round() as u32,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(1, 70, 70), inv_slot);

        let bank = build_test_bank();
        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );

        assert_eq!(
            res.panels.len(),
            2,
            "expected Stash + Inventory, got {:?}",
            res.panels
        );
        assert!(
            res.panels
                .iter()
                .any(|p| p.kind == StashPanelKind::RegularStash)
        );
        assert!(
            res.panels
                .iter()
                .any(|p| p.kind == StashPanelKind::Inventory)
        );
        assert_eq!(
            res.slots.len(),
            2,
            "expected 2 slots across both panels, got {:?}",
            res.slots
        );
        assert!(res.slots.iter().any(|s| {
            s.panel_kind == StashPanelKind::RegularStash
                && s.match_kind == StashMatchKind::Single("exalted-orb".to_owned())
        }));
        assert!(res.slots.iter().any(|s| {
            s.panel_kind == StashPanelKind::Inventory
                && s.match_kind == StashMatchKind::Single("divine-orb".to_owned())
        }));
    }

    #[test]
    fn rejects_inventory_12x5_in_bottom_hud_skill_bar_zone_and_accepts_valid_position() {
        let cell = NOMINAL_CELL_PX_1440;

        // Synthetic 12x5 grid at y=1068 (bottom_y ≈ 1418, bottom-right skill bar zone): MUST be rejected.
        let mut hud_frame = blank_frame(2560, 1440);
        draw_grid(&mut hud_frame, 1665, 1068, 12, 5, cell);
        let (view, norm_1440) = normalize_to_1440(&hud_frame);
        let maps = compute_grid_maps(&norm_1440);
        assert!(
            detect_inventory_12x5(&maps, &view, &[]).is_none(),
            "12x5 grid extending into bottom HUD (y=1068, bottom_y=1418) must be rejected"
        );
        let hud_panels = detect_stash_panels(&hud_frame, &[]);
        assert!(
            hud_panels
                .iter()
                .all(|p| p.kind != StashPanelKind::Inventory),
            "detect_stash_panels must not emit phantom Inventory in bottom HUD: {hud_panels:?}"
        );

        // Valid 12x5 inventory grid at y=765 (bottom_y ≈ 1115 <= BOTTOM_HUD_Y_1440): MUST be detected.
        let mut valid_frame = blank_frame(2560, 1440);
        draw_grid(&mut valid_frame, 1665, 765, 12, 5, cell);
        let valid_panels = detect_stash_panels(&valid_frame, &[]);
        assert!(
            valid_panels
                .iter()
                .any(|p| p.kind == StashPanelKind::Inventory),
            "valid 12x5 inventory grid at y=765 must be detected: {valid_panels:?}"
        );
    }

    #[test]
    fn detects_specialty_tab_irregular_slots_and_rejects_faint_grey_placeholders() {
        let mut frame = blank_frame(2560, 1440);
        // Irregular Currency-like layout: 5 framed 68x68 boxes in scattered positions.
        let boxes = [
            (120u32, 260u32),
            (240, 260),
            (410, 260),
            (180, 410),
            (350, 410),
        ];
        for &(bx, by) in &boxes {
            draw_framed_box(&mut frame, bx, by, 68);
        }

        // Box 0: occupied Exalted Orb with stack 50
        let r0 = Rect {
            x: 120,
            y: 260,
            width: 68,
            height: 68,
        };
        blit_icon(&mut frame, &synth_distinct_icon(0, 70, 70), r0);
        draw_stack_digits(&mut frame, r0, "50");

        // Box 1: occupied Divine Orb with stack 10
        let r1 = Rect {
            x: 240,
            y: 260,
            width: 68,
            height: 68,
        };
        blit_icon(&mut frame, &synth_distinct_icon(1, 70, 70), r1);
        draw_stack_digits(&mut frame, r1, "10");

        // Box 2: faint greyscale placeholder silhouette of Divine Orb (must be REJECTED!)
        let mut grey_placeholder = synth_distinct_icon(1, 70, 70);
        for px in grey_placeholder.rgba.as_chunks_mut::<4>().0 {
            if px[3] >= 128 {
                let l = (0.299 * f32::from(px[0])
                    + 0.587 * f32::from(px[1])
                    + 0.114 * f32::from(px[2]))
                    * 0.35;
                let g = l as u8;
                *px = [g, g, g, 255];
            }
        }
        blit_icon(
            &mut frame,
            &grey_placeholder,
            Rect {
                x: 410,
                y: 260,
                width: 68,
                height: 68,
            },
        );

        // Box 3: unmatched rare item (must be REJECTED!)
        blit_icon(
            &mut frame,
            &synth_distinct_icon(99, 70, 70),
            Rect {
                x: 180,
                y: 410,
                width: 68,
                height: 68,
            },
        );
        // Box 4: empty dark slot (must be REJECTED!)

        let bank = build_test_bank();
        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );

        assert_eq!(
            res.panels.len(),
            1,
            "expected 1 SpecialtyTab, got {:?}",
            res.panels
        );
        assert_eq!(res.panels[0].kind, StashPanelKind::SpecialtyTab);
        assert_eq!(
            res.slots.len(),
            2,
            "only the 2 occupied currencies should match: {:?}",
            res.slots
        );
        assert!(
            res.slots.iter().any(|s| {
                s.match_kind == StashMatchKind::Single("exalted-orb".to_owned())
                    && s.stack.status == StackRead::Known(50)
            }),
            "expected exalted-orb Known(50), got slots: {:?}",
            res.slots
        );
        assert!(res.slots.iter().any(|s| {
            s.match_kind == StashMatchKind::Single("divine-orb".to_owned())
                && s.stack.status == StackRead::Known(10)
        }));
    }

    #[test]
    fn negative_base_art_competitor_suppresses_false_positive_silently() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        draw_grid(&mut frame, 40, 210, 12, 12, cell);

        // Put a negative base-art item in (0, 0).
        let slot_rect = Rect {
            x: 40,
            y: 210,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        let rare_art = synth_distinct_icon(99, 70, 70);
        blit_icon(&mut frame, &rare_art, slot_rect);

        // Include the base art in the bank as a non-whitelisted negative competitor (`allowed: false`).
        let mut templates = build_test_bank().templates().to_vec();
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "base-rare-ring".to_owned(),
                name: "Iron Ring".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: rare_art,
            })
            .unwrap(),
        );
        let bank = PreparedIconBank::new(templates, true);

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res.panels.len(), 1);
        assert!(
            res.slots.is_empty(),
            "negative base-art competitor must be rejected silently with 0 false positives: {:?}",
            res.slots
        );
    }

    #[test]
    fn real_fixture_ritual_inventory_open_detects_right_inventory_with_ritual_excluded() {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("en")
            .join("ritual_favours_inventory_open_sample.jpg");
        let img = image::open(&path)
            .unwrap_or_else(|e| panic!("failed to open {}: {e}", path.display()))
            .to_rgba8();
        let raw = FrameSnapshot {
            width: img.width(),
            height: img.height(),
            rgba: img.into_raw(),
        };

        let (view, norm) = normalize_to_1440(&raw);
        let ritual_grid = locate_ritual_grid(&norm).expect("must locate Ritual grid");
        let ritual_client = view.to_client_rect(ritual_grid.bounds);

        let panels = detect_stash_panels(&raw, &[ritual_client]);
        let inv = panels
            .iter()
            .find(|p| p.kind == StashPanelKind::Inventory)
            .unwrap_or_else(|| {
                panic!("expected right-side 12x5 Inventory panel, got panels: {panels:?}")
            });

        assert_eq!((inv.cols, inv.rows), (12, 5));
        assert!(
            inv.rect_client.x > raw.width / 2,
            "Inventory must be on the right half: {inv:?}"
        );
        // Ritual rect must NOT be re-detected as another panel.
        assert!(
            panels
                .iter()
                .all(|p| !rects_overlap_significantly(p.rect_client, ritual_client)),
            "excluded Ritual rect must not be re-detected: {panels:?}"
        );
    }

    #[test]
    fn coarse_prefilter_large_bank_and_omens_complete_and_ambiguous_guards() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        draw_grid(&mut frame, 40, 210, 12, 12, cell);

        let ex_icon = synth_distinct_icon(0, 70, 70);
        let div_icon = synth_distinct_icon(1, 70, 70);
        let omen_icon = synth_distinct_icon(2, 70, 70);

        // Place Exalted Orb at (0,0), Divine Orb (shared-art twin) at (1,0), Omen at (2,0).
        for (col, icon) in [(0u32, &ex_icon), (1, &div_icon), (2, &omen_icon)] {
            let rect = Rect {
                x: 40 + (f64::from(col) * cell).round() as u32,
                y: 210,
                width: cell.round() as u32,
                height: cell.round() as u32,
            };
            blit_icon(&mut frame, icon, rect);
        }

        // Build a 64-template 1x1 bank (>48 -> exercises coarse 8x8 prefilter).
        let mut templates = Vec::with_capacity(64);
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "exalted-orb".to_owned(),
                name: "Exalted Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: ex_icon,
            })
            .unwrap()
            .with_is_stackable(true),
        );
        // Two templates with identical Divine art -> shared-art tie must be rejected silently!
        for twin_id in ["divine-twin-a", "divine-twin-b"] {
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: twin_id.to_owned(),
                    name: twin_id.to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: div_icon.clone(),
                })
                .unwrap()
                .with_is_stackable(true),
            );
        }
        // Omen template.
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "omen-of-whittling".to_owned(),
                name: "Omen of Whittling".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: omen_icon,
            })
            .unwrap()
            .with_is_stackable(true),
        );
        // 60 distinct synthetic distractors to exceed SHORTLIST_BYPASS_THRESHOLD (48).
        for k in 0u32..60 {
            let mut img = FrameSnapshot {
                width: 70,
                height: 70,
                rgba: vec![0u8; 70 * 70 * 4],
            };
            let r_base = ((k * 37 + 40) % 180) as u8;
            let g_base = ((k * 73 + 60) % 180) as u8;
            let b_base = ((k * 109 + 80) % 180) as u8;
            for y in 10..60usize {
                for x in 10..60usize {
                    let wave =
                        if ((x + (k as usize * 3)) % 9 < 4) ^ ((y + (k as usize * 5)) % 9 < 4) {
                            55u8
                        } else {
                            0u8
                        };
                    let off = (y * 70 + x) * 4;
                    img.rgba[off..off + 4].copy_from_slice(&[
                        r_base.saturating_add(wave),
                        g_base.saturating_add(wave),
                        b_base.saturating_add(wave),
                        255,
                    ]);
                }
            }
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("distractor-{k}"),
                    name: format!("Distractor {k}"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: img,
                })
                .unwrap()
                .with_is_stackable(true),
            );
        }

        // With `omens_complete = false`, Omen must be suppressed and shared-art Divine rejected,
        // leaving ONLY Exalted Orb found through the coarse prefilter!
        let bank_incomplete = PreparedIconBank::new(templates.clone(), false);
        assert!(bank_incomplete.bucket_for(ItemSlotSize::ONE_BY_ONE).len() > 48);
        let res_inc = scan_stash_frame(
            &frame,
            &bank_incomplete,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res_inc.slots.len(), 1, "got {:?}", res_inc.slots);
        assert_eq!(
            res_inc.slots[0].match_kind,
            StashMatchKind::Single("exalted-orb".to_owned())
        );

        // With `omens_complete = true`, Omen is now allowed too (shared-art Divine still rejected).
        let bank_complete = PreparedIconBank::new(templates, true);
        let res_comp = scan_stash_frame(
            &frame,
            &bank_complete,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res_comp.slots.len(), 2, "got {:?}", res_comp.slots);
        assert!(
            res_comp
                .slots
                .iter()
                .any(|s| s.match_kind == StashMatchKind::Single("omen-of-whittling".to_owned()))
        );
    }

    fn draw_roman_numeral_br(frame: &mut FrameSnapshot, rect: Rect, text: &str, clipped: bool) {
        const I_GLYPH: [&str; 12] = [
            "##", "##", "##", "##", "##", "##", "##", "##", "##", "##", "##", "##",
        ];
        const V_GLYPH: [&str; 12] = [
            "##....##", "##....##", "##....##", ".##..##.", ".##..##.", ".##..##.", "..####..",
            "..####..", "..####..", "...##...", "...##...", "...##...",
        ];
        const X_GLYPH: [&str; 12] = [
            "##....##", "##....##", ".##..##.", "..####..", "...##...", "...##...", "...##...",
            "..####..", ".##..##.", "##....##", "##....##", "##....##",
        ];

        let total_w: u32 = text
            .chars()
            .map(|c| if matches!(c, 'V' | 'X') { 8u32 } else { 2u32 })
            .sum::<u32>()
            + (text.len().saturating_sub(1) as u32) * 2;
        let start_x = if clipped {
            rect.x + rect.width.saturating_sub(total_w.min(rect.width))
        } else {
            rect.x + rect.width.saturating_sub(total_w + 4)
        };
        let start_y = rect.y + rect.height.saturating_sub(15);
        let stride = (frame.width as usize) * 4;

        let mut cx = start_x;
        for ch in text.chars() {
            let (rows, gw): (&[&str], u32) = match ch {
                'V' => (&V_GLYPH, 8),
                'X' => (&X_GLYPH, 8),
                _ => (&I_GLYPH, 2),
            };
            for (ry, row) in rows.iter().enumerate() {
                for (rx, b) in row.bytes().enumerate() {
                    if b == b'#' {
                        for oy in -1i32..=1 {
                            for ox in -1i32..=1 {
                                let px = (cx as i32 + rx as i32 + ox)
                                    .clamp(0, frame.width as i32 - 1)
                                    as usize;
                                let py = (start_y as i32 + ry as i32 + oy)
                                    .clamp(0, frame.height as i32 - 1)
                                    as usize;
                                let off = py * stride + px * 4;
                                frame.rgba[off..off + 4].copy_from_slice(&[6, 6, 8, 255]);
                            }
                        }
                    }
                }
            }
            for (ry, row) in rows.iter().enumerate() {
                for (rx, b) in row.bytes().enumerate() {
                    if b == b'#' {
                        let px = ((cx as usize) + rx).min(frame.width as usize - 1);
                        let py = ((start_y as usize) + ry).min(frame.height as usize - 1);
                        let off = py * stride + px * 4;
                        frame.rgba[off..off + 4].copy_from_slice(&[246, 240, 224, 255]);
                    }
                }
            }
            cx += gw + 2;
        }
    }

    #[test]
    fn inventory_only_detects_only_inventory_ignoring_stash_and_specialty() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        draw_grid(&mut frame, 38, 210, 12, 12, cell);
        draw_grid(&mut frame, 1665, 765, 12, 5, cell);

        let stash_slot = Rect {
            x: 38 + cell.round() as u32,
            y: 210 + cell.round() as u32,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(0, 70, 70), stash_slot);

        let inv_slot = Rect {
            x: 1665 + (2.0 * cell).round() as u32,
            y: 765 + cell.round() as u32,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &synth_distinct_icon(1, 70, 70), inv_slot);

        let bank = build_test_bank();
        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig {
                inventory_only: true,
                ..StashScanConfig::default()
            },
        );

        assert_eq!(
            res.panels.len(),
            1,
            "expected Inventory only: {:?}",
            res.panels
        );
        assert_eq!(res.panels[0].kind, StashPanelKind::Inventory);
        assert_eq!(
            res.slots.len(),
            1,
            "expected 1 Inventory slot: {:?}",
            res.slots
        );
        assert_eq!(res.slots[0].panel_kind, StashPanelKind::Inventory);
        assert_eq!(
            res.slots[0].match_kind,
            StashMatchKind::Single("divine-orb".to_owned())
        );
    }

    #[test]
    fn specialty_tab_centered_inner_crop_and_rune_sized_slots() {
        let bank = build_test_bank();

        // Case A: 78x78 ornate specialty frames with a 4px border around a centered 70x70 icon.
        let mut frame_ornate = blank_frame(2560, 1440);
        let ornate_boxes = [(120u32, 260u32), (240, 260), (360, 260), (240, 380)];
        for &(bx, by) in &ornate_boxes {
            draw_framed_box(&mut frame_ornate, bx, by, 78);
        }
        let inner0 = Rect {
            x: 124,
            y: 264,
            width: 70,
            height: 70,
        };
        blit_icon(&mut frame_ornate, &synth_distinct_icon(0, 70, 70), inner0);
        draw_stack_digits(&mut frame_ornate, inner0, "24");

        let res_ornate = scan_stash_frame(
            &frame_ornate,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res_ornate.panels.len(), 1);
        assert_eq!(res_ornate.panels[0].kind, StashPanelKind::SpecialtyTab);
        assert_eq!(res_ornate.slots.len(), 1, "got {:?}", res_ornate.slots);
        assert_eq!(
            res_ornate.slots[0].match_kind,
            StashMatchKind::Single("exalted-orb".to_owned())
        );
        // Badge rect stays on the outer ornate frame (>= 75px), while stack OCR reads inner 24.
        assert!(res_ornate.slots[0].rect.width >= 75);
        assert_eq!(res_ornate.slots[0].stack.status, StackRead::Known(24));

        // Case B: Smaller 60x60 Rune-sized framed specialty slots.
        let mut frame_runes = blank_frame(2560, 1440);
        let rune_boxes = [(100u32, 260u32), (176, 260), (252, 260), (100, 340)];
        for &(bx, by) in &rune_boxes {
            draw_framed_box(&mut frame_runes, bx, by, 60);
        }
        blit_icon(
            &mut frame_runes,
            &synth_distinct_icon(1, 70, 70),
            Rect {
                x: 102,
                y: 262,
                width: 56,
                height: 56,
            },
        );
        let res_runes = scan_stash_frame(
            &frame_runes,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res_runes.panels.len(), 1);
        assert_eq!(res_runes.panels[0].kind, StashPanelKind::SpecialtyTab);
        assert_eq!(res_runes.slots.len(), 1, "got {:?}", res_runes.slots);
        assert_eq!(
            res_runes.slots[0].match_kind,
            StashMatchKind::Single("divine-orb".to_owned())
        );
    }

    #[test]
    fn tiered_orb_and_uncut_gem_roman_resolution_and_fail_closed_uncertain() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        let ox = 40u32;
        let oy = 210u32;
        draw_grid(&mut frame, ox, oy, 12, 12, cell);

        let ex_art = synth_distinct_icon(0, 70, 70);
        let gem_art = synth_distinct_icon(1, 70, 70);

        // Build shared-art tiered Exalted family (base, Greater II, Perfect III) + Uncut Support Gem (1..5).
        let mut templates = Vec::new();
        for (id, name) in [
            ("exalted", "Exalted Orb"),
            ("greater-exalted-orb", "Greater Exalted Orb"),
            ("perfect-exalted-orb", "Perfect Exalted Orb"),
        ] {
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: id.to_owned(),
                    name: name.to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: ex_art.clone(),
                })
                .unwrap()
                .with_is_stackable(true)
                .with_icon_ambiguous(true),
            );
        }
        for lvl in 1u8..=5 {
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("uncut-support-gem-{lvl}"),
                    name: format!("Uncut Support Gem (Level {lvl})"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: gem_art.clone(),
                })
                .unwrap()
                .with_is_stackable(true)
                .with_icon_ambiguous(true),
            );
        }
        let bank = PreparedIconBank::new(templates, true);

        let slot_at = |col: u32| Rect {
            x: ox + (f64::from(col) * cell).round() as u32,
            y: oy,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };

        // col 0: base Exalted Orb (no numeral) -> "exalted"
        blit_icon(&mut frame, &ex_art, slot_at(0));
        // col 1: Greater Exalted Orb ("II") -> "greater-exalted-orb"
        blit_icon(&mut frame, &ex_art, slot_at(1));
        draw_roman_numeral_br(&mut frame, slot_at(1), "II", false);
        // col 2: Perfect Exalted Orb ("III") -> "perfect-exalted-orb"
        blit_icon(&mut frame, &ex_art, slot_at(2));
        draw_roman_numeral_br(&mut frame, slot_at(2), "III", false);
        // col 3: Uncut Support Gem Level 5 ("V") -> "uncut-support-gem-5"
        blit_icon(&mut frame, &gem_art, slot_at(3));
        draw_roman_numeral_br(&mut frame, slot_at(3), "V", false);
        // col 4: Clipped/uncertain numeral on Exalted Orb -> MUST fail closed (rejected!)
        blit_icon(&mut frame, &ex_art, slot_at(4));
        draw_roman_numeral_br(&mut frame, slot_at(4), "II", true);
        // col 5: Uncut Support Gem with NO numeral -> MUST fail closed (rejected!)
        blit_icon(&mut frame, &gem_art, slot_at(5));

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(
            res.slots.len(),
            4,
            "expected 4 resolved tiered slots: {:?}",
            res.slots
        );
        let ids: Vec<(&str, bool)> = res
            .slots
            .iter()
            .map(|s| match &s.match_kind {
                StashMatchKind::Single(id) => (id.as_str(), s.tier_resolved),
                StashMatchKind::AmbiguousOmens(_) => ("ambig", s.tier_resolved),
            })
            .collect();
        assert_eq!(
            ids,
            vec![
                ("exalted", true),
                ("greater-exalted-orb", true),
                ("perfect-exalted-orb", true),
                ("uncut-support-gem-5", true),
            ]
        );
    }

    #[test]
    fn dense_left_and_right_8x6_trade_grids_are_not_displaced_by_specialty_tab() {
        // Two identical dense 8x6 regular grids with 70px pitch on left (60, 240) and right (1500, 240),
        // each containing a real 2x3 multi-cell item (with opaque slot fill erasing its internal
        // grid seams, just like PoE 2 renders multi-cell items) and a 1x3 multi-cell item.
        let mut frame = blank_frame(2560, 1440);
        let pitch = 70.0;
        draw_grid(&mut frame, 60, 240, 8, 6, pitch);
        draw_grid(&mut frame, 1500, 240, 8, 6, pitch);

        let plate_icon = synth_distinct_icon(2, 140, 210);
        let wand_icon = synth_distinct_icon(3, 70, 210);
        let paint_multicell_item = |frame: &mut FrameSnapshot,
                                    ox: u32,
                                    oy: u32,
                                    col: u32,
                                    row: u32,
                                    w: u32,
                                    h: u32,
                                    icon: &FrameSnapshot| {
            let rect = Rect {
                x: ox + col * 70,
                y: oy + row * 70,
                width: w * 70,
                height: h * 70,
            };
            // Erase internal cell borders with a dark tinted item backdrop inside the outer border.
            let stride = (frame.width as usize) * 4;
            for py in (rect.y + 1)..(rect.y + rect.height - 1) {
                for px in (rect.x + 1)..(rect.x + rect.width - 1) {
                    let off = (py as usize) * stride + (px as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[20, 18, 28, 255]);
                }
            }
            blit_icon(frame, icon, rect);
        };

        for ox in [60u32, 1500u32] {
            paint_multicell_item(&mut frame, ox, 240, 1, 1, 2, 3, &plate_icon);
            paint_multicell_item(&mut frame, ox, 240, 5, 2, 1, 3, &wand_icon);
        }

        let mut templates = build_test_bank().templates().to_vec();
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "unique-wand-1x3".to_owned(),
                name: "Unique Wand".to_owned(),
                slot_size: ItemSlotSize { cols: 1, rows: 3 },
                image: wand_icon,
            })
            .unwrap()
            .with_is_unique(true),
        );
        let bank = PreparedIconBank::new(templates, true);

        let scan = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(
            scan.panels.len(),
            2,
            "expected both 8x6 TradeOrMerchant panels, got {:?}",
            scan.panels
        );
        for p in &scan.panels {
            assert_eq!(
                p.kind,
                StashPanelKind::TradeOrMerchant,
                "dense regular 8x6 grid with 2x3/1x3 items must NEVER be displaced by SpecialtyTab: {:?}",
                scan.panels
            );
            assert_eq!((p.cols, p.rows), (8, 6));
        }

        for (side, is_left) in [("left", true), ("right", false)] {
            let side_slots: Vec<&str> = scan
                .slots
                .iter()
                .filter(|s| (s.rect.x < 1280) == is_left)
                .filter_map(|s| match &s.match_kind {
                    StashMatchKind::Single(id) => Some(id.as_str()),
                    StashMatchKind::AmbiguousOmens(_) => None,
                })
                .collect();
            assert!(
                side_slots.contains(&"unique-plate"),
                "expected 2x3 unique-plate matched on {side} 8x6 grid, got {side_slots:?}"
            );
            assert!(
                side_slots.contains(&"unique-wand-1x3"),
                "expected 1x3 unique-wand-1x3 matched on {side} 8x6 grid, got {side_slots:?}"
            );
        }

        // Sparse spaced-frame Rune/Omen/Abyss specialty layout (e.g. 60x60 boxes spaced at 70px
        // pitch with 10px gaps) must STILL detect as SpecialtyTab, never TradeOrMerchant.
        let mut spaced_runes = blank_frame(2560, 1440);
        for row in 0u32..4 {
            for col in 0u32..5 {
                draw_framed_box(&mut spaced_runes, 80 + col * 70, 240 + row * 70, 60);
            }
        }
        let rune_panels = detect_stash_panels(&spaced_runes, &[]);
        assert_eq!(
            rune_panels.len(),
            1,
            "expected 1 SpecialtyTab for spaced 60x60 Rune layout, got {rune_panels:?}"
        );
        assert_eq!(rune_panels[0].kind, StashPanelKind::SpecialtyTab);
    }

    #[test]
    fn matches_1x4_spear_in_12x12_stash_without_splitting() {
        let mut frame = blank_frame(2560, 1440);
        let ox = 40u32;
        let oy = 210u32;
        let cell = NOMINAL_CELL_PX_1440;
        draw_grid(&mut frame, ox, oy, 12, 12, cell);

        // Synthetic 1x4 Spear (like Daevata's Wind): distinct multi-color tall shaft + spearhead.
        let spear_w = 70u32;
        let spear_h = 280u32;
        let mut spear_rgba = vec![0u8; (spear_w as usize) * (spear_h as usize) * 4];
        for y in 10..(spear_h - 10) {
            for x in 18..(spear_w - 18) {
                let cx = (x as i32) - 35;
                let in_head = y < 86 && cx.abs() <= ((y as i32) / 5).min(14);
                let in_shaft = (86..250).contains(&y) && cx.abs() <= 5;
                let in_pommel = y >= 250 && cx.abs() <= 10;
                if in_head || in_shaft || in_pommel {
                    let off = ((y as usize) * (spear_w as usize) + (x as usize)) * 4;
                    let (r, g, b) = if in_head {
                        (
                            (185 + ((x * 7 + y * 3) % 60)) as u8,
                            (215 + ((y * 5) % 35)) as u8,
                            120,
                        )
                    } else if in_shaft {
                        (
                            (170 + ((y * 9) % 50)) as u8,
                            (105 + ((x * 11) % 45)) as u8,
                            65,
                        )
                    } else {
                        (220, 170, 90)
                    };
                    spear_rgba[off..off + 4].copy_from_slice(&[r, g, b, 255]);
                }
            }
        }
        let spear_icon = FrameSnapshot {
            width: spear_w,
            height: spear_h,
            rgba: spear_rgba,
        };

        // Place the 1x4 Spear at (3, 2) with opaque slot backdrop erasing internal horizontal seams.
        let spear_rect = Rect {
            x: ox + (3.0 * cell).round() as u32,
            y: oy + (2.0 * cell).round() as u32,
            width: cell.round() as u32,
            height: (4.0 * cell).round() as u32,
        };
        let stride = (frame.width as usize) * 4;
        for py in (spear_rect.y + 1)..(spear_rect.y + spear_rect.height - 1) {
            for px in (spear_rect.x + 1)..(spear_rect.x + spear_rect.width - 1) {
                let off = (py as usize) * stride + (px as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[20, 18, 28, 255]);
            }
        }
        blit_icon(&mut frame, &spear_icon, spear_rect);

        // Include competing 1x3 (top 3 cells) and 1x1 (bottom cell) templates alongside the 1x4
        // Spear so we verify the full 1x4 wins instead of splitting into 1x3 + 1x1.
        let top_1x3 = crop_rgba(
            &spear_icon,
            Rect {
                x: 0,
                y: 0,
                width: spear_w,
                height: 210,
            },
        )
        .unwrap();
        let bottom_1x1 = crop_rgba(
            &spear_icon,
            Rect {
                x: 0,
                y: 210,
                width: spear_w,
                height: 70,
            },
        )
        .unwrap();

        let mut templates = build_test_bank().templates().to_vec();
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "daevatas-wind".to_owned(),
                name: "Daevata's Wind".to_owned(),
                slot_size: ItemSlotSize { cols: 1, rows: 4 },
                image: spear_icon,
            })
            .unwrap()
            .with_is_unique(true),
        );
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "competing-1x3-wand".to_owned(),
                name: "Competing 1x3 Wand".to_owned(),
                slot_size: ItemSlotSize { cols: 1, rows: 3 },
                image: top_1x3,
            })
            .unwrap()
            .with_is_unique(true),
        );
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "competing-1x1-orb".to_owned(),
                name: "Competing 1x1 Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: bottom_1x1,
            })
            .unwrap()
            .with_is_stackable(true),
        );
        let bank = PreparedIconBank::new(templates, true);
        assert_eq!(bank.bucket_for(ItemSlotSize { cols: 1, rows: 4 }).len(), 1);

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res.panels.len(), 1);
        assert_eq!(res.panels[0].kind, StashPanelKind::RegularStash);
        assert_eq!(
            res.slots.len(),
            1,
            "1x4 Spear must match as one 1x4 slot instead of splitting into 1x3 + 1x1: {:?}",
            res.slots
        );
        assert_eq!(
            res.slots[0].match_kind,
            StashMatchKind::Single("daevatas-wind".to_owned())
        );
        assert!(res.slots[0].is_unique);
        assert!(
            res.slots[0].rect.height >= 270 && res.slots[0].rect.width <= 76,
            "expected 1x4 bounding rect (~70x281), got {:?}",
            res.slots[0].rect
        );
    }

    #[test]
    fn specialty_tab_recovers_top_left_edge_stack_count_via_outer_frame_fallback() {
        let bank = build_test_bank();
        let mut frame = blank_frame(2560, 1440);
        // Ornate 78x78 Currency Specialty slots: centered inner `ocr_rect` is inset by 4px.
        let ornate_boxes = [(120u32, 260u32), (240, 260), (360, 260), (240, 380)];
        for &(bx, by) in &ornate_boxes {
            draw_framed_box(&mut frame, bx, by, 78);
        }

        let outer = Rect {
            x: 120,
            y: 260,
            width: 78,
            height: 78,
        };
        let inner = Rect {
            x: 124,
            y: 264,
            width: 70,
            height: 70,
        };
        blit_icon(&mut frame, &synth_distinct_icon(0, 70, 70), inner);
        // Place stack digits "40" close to the outer frame's top-left corner (`x=122, y=262`),
        // so the centered inner crop `(124, 264, 70, 70)` clips the top-left of `'4'`.
        draw_stack_digits(
            &mut frame,
            Rect {
                x: outer.x - 2,
                y: outer.y - 2,
                width: outer.width,
                height: outer.height,
            },
            "40",
        );

        let inner_crop = crop_rgba(&frame, inner).unwrap();
        let inner_read =
            read_stack_count_detailed(&inner_crop.rgba, inner_crop.width, inner_crop.height);
        assert_ne!(
            inner_read.status,
            StackRead::Known(40),
            "inner crop should clip top-left of '40' to exercise outer-frame fallback: {inner_read:?}"
        );

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res.panels.len(), 1);
        assert_eq!(res.panels[0].kind, StashPanelKind::SpecialtyTab);
        assert_eq!(res.slots.len(), 1, "got {:?}", res.slots);
        assert_eq!(
            res.slots[0].match_kind,
            StashMatchKind::Single("exalted-orb".to_owned())
        );
        assert_eq!(
            res.slots[0].stack.status,
            StackRead::Known(40),
            "outer-frame OCR fallback must recover Known(40), got {:?}",
            res.slots[0].stack
        );
    }

    #[test]
    fn specialty_tab_rejects_empty_dark_placeholder_rune_slot() {
        let bank = build_test_bank();
        let mut frame = blank_frame(2560, 1440);
        let rune_boxes = [(100u32, 260u32), (176, 260), (252, 260), (100, 340)];
        for &(bx, by) in &rune_boxes {
            draw_framed_box(&mut frame, bx, by, 60);
        }

        // Slot 0: real occupied bright icon.
        blit_icon(
            &mut frame,
            &synth_distinct_icon(1, 70, 70),
            Rect {
                x: 102,
                y: 262,
                width: 56,
                height: 56,
            },
        );

        // Slot 1: dark empty Rune placeholder silhouette — scaled down icon brightness so
        // max luma <= 74 (0% >= 95) while still having mean_luma >= 25 & mean_chroma >= 12
        // and StackRead::NoDigits. Must be rejected (0 false badges!).
        let mut dark_placeholder = synth_distinct_icon(0, 70, 70);
        for px in dark_placeholder.rgba.as_chunks_mut::<4>().0 {
            if px[3] > 0 {
                // Dim to dark warm placeholder (max luma <= 74, noticeable chroma).
                px[0] = ((u16::from(px[0]) * 30) / 100).min(82) as u8;
                px[1] = ((u16::from(px[1]) * 26) / 100).min(68) as u8;
                px[2] = ((u16::from(px[2]) * 20) / 100).min(56) as u8;
                assert!(pixel_luma(*px) <= 74.0);
            }
        }
        let placeholder_rect = Rect {
            x: 178,
            y: 262,
            width: 56,
            height: 56,
        };
        blit_icon(&mut frame, &dark_placeholder, placeholder_rect);

        // Verify placeholder crop indeed reads as StackRead::NoDigits.
        let ph_crop = crop_rgba(&frame, placeholder_rect).unwrap();
        assert_eq!(
            read_stack_count_detailed(&ph_crop.rgba, ph_crop.width, ph_crop.height).status,
            StackRead::NoDigits
        );

        // Slot 2: same dark icon WITH stack digits "12" — must NOT be rejected as empty!
        let dark_with_stack = Rect {
            x: 254,
            y: 262,
            width: 56,
            height: 56,
        };
        blit_icon(&mut frame, &dark_placeholder, dark_with_stack);
        draw_stack_digits(&mut frame, dark_with_stack, "12");

        let view = NormalizedView::from_dimensions(frame.width, frame.height);
        assert!(
            !has_non_empty_specialty_item(
                &frame,
                &view,
                &frame,
                Rect {
                    x: 176,
                    y: 260,
                    width: 60,
                    height: 60,
                }
            ),
            "dark placeholder slot with max luma <= 74 and NoDigits must be rejected"
        );
        assert!(
            has_non_empty_specialty_item(
                &frame,
                &view,
                &frame,
                Rect {
                    x: 252,
                    y: 260,
                    width: 60,
                    height: 60,
                }
            ),
            "dark slot with valid stack digits must NOT be rejected"
        );

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res.panels.len(), 1);
        assert_eq!(res.panels[0].kind, StashPanelKind::SpecialtyTab);
        // Slot 1 (empty dark placeholder with NoDigits) must produce 0 badges!
        assert!(
            res.slots.iter().all(|s| !(s.rect.x >= 170
                && s.rect.x <= 185
                && s.rect.y >= 255
                && s.rect.y <= 270)),
            "empty dark Rune placeholder (max luma <= 74, NoDigits) must never emit a badge, got {:?}",
            res.slots
        );
        // Slot 0 (real occupied slot) must still match cleanly.
        assert!(
            res.slots
                .iter()
                .any(|s| s.match_kind == StashMatchKind::Single("divine-orb".to_owned())),
            "real occupied slot must still match, got {:?}",
            res.slots
        );
    }

    #[test]
    fn specialty_tab_detects_rightmost_currency_column_at_x_767() {
        let bank = build_test_bank();
        let mut frame = blank_frame(2560, 1440);
        // Include standard Currency tab boxes plus the rightmost column at x=767 (75x75, right edge 842).
        let boxes = [
            (120u32, 250u32),
            (240, 250),
            (767, 250),
            (767, 350),
            (767, 450),
            (767, 550),
        ];
        for &(bx, by) in &boxes {
            draw_framed_box(&mut frame, bx, by, 75);
        }

        // Populate two rightmost-column slots at x=767 with distinct icons and stack counts.
        let inner_top = Rect {
            x: 769,
            y: 252,
            width: 70,
            height: 70,
        };
        let inner_second = Rect {
            x: 769,
            y: 352,
            width: 70,
            height: 70,
        };
        blit_icon(&mut frame, &synth_distinct_icon(0, 70, 70), inner_top);
        draw_stack_digits(&mut frame, inner_top, "145");
        blit_icon(&mut frame, &synth_distinct_icon(1, 70, 70), inner_second);
        draw_stack_digits(&mut frame, inner_second, "40");

        // Also draw a right-side 12x5 Inventory grid to verify SpecialtyTab stays on the left half.
        draw_grid(&mut frame, 1665, 765, 12, 5, NOMINAL_CELL_PX_1440);

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        let spec_panels: Vec<_> = res
            .panels
            .iter()
            .filter(|p| p.kind == StashPanelKind::SpecialtyTab)
            .collect();
        assert_eq!(
            spec_panels.len(),
            1,
            "expected 1 SpecialtyTab panel, got {:?}",
            res.panels
        );
        assert!(
            spec_panels[0].rect_client.x + spec_panels[0].rect_client.width <= 940,
            "SpecialtyTab must remain strictly on the left half: {:?}",
            spec_panels[0]
        );

        let right_col_slots: Vec<_> = res
            .slots
            .iter()
            .filter(|s| s.panel_kind == StashPanelKind::SpecialtyTab && s.rect.x >= 764)
            .collect();
        assert_eq!(
            right_col_slots.len(),
            2,
            "expected both rightmost x=767 Currency slots detected, got {:?}",
            res.slots
        );
        assert!(right_col_slots.iter().any(|s| {
            s.match_kind == StashMatchKind::Single("exalted-orb".to_owned())
                && s.stack.status == StackRead::Known(145)
        }));
        assert!(right_col_slots.iter().any(|s| {
            s.match_kind == StashMatchKind::Single("divine-orb".to_owned())
                && s.stack.status == StackRead::Known(40)
        }));
    }

    #[test]
    fn specialty_tab_accepts_bright_monochrome_silver_item_and_rejects_empty_placeholders() {
        let mut frame = blank_frame(2560, 1440);
        let boxes = [(120u32, 260u32), (240, 260), (360, 260), (480, 260)];
        for &(bx, by) in &boxes {
            draw_framed_box(&mut frame, bx, by, 75);
        }

        // Build a bright metallic silver/monochrome 70x70 orb (chroma <= 8, mean_luma ~ 48,
        // bright_frac >= 15% with luma >= 95), mirroring Artificer's Orb.
        let mut silver_rgba = vec![0u8; 70 * 70 * 4];
        for y in 0..70u32 {
            for x in 0..70u32 {
                let dx = (x as f32) - 34.5;
                let dy = (y as f32) - 34.5;
                let r = (dx * dx + dy * dy).sqrt();
                let off = ((y as usize) * 70 + (x as usize)) * 4;
                if r <= 24.0 {
                    let ring = ((r * 0.7).sin() * 25.0) + ((dx - dy) * 1.4);
                    let base = (128.0 - r * 2.2 + ring).clamp(45.0, 215.0) as u8;
                    // Slight warm/cool silver tint with chroma == 8 (< 9.0 threshold).
                    let ch_r = base;
                    let ch_g = base.saturating_sub(3);
                    let ch_b = base.saturating_sub(8);
                    silver_rgba[off..off + 4].copy_from_slice(&[ch_r, ch_g, ch_b, 255]);
                }
            }
        }
        let silver_icon = FrameSnapshot {
            width: 70,
            height: 70,
            rgba: silver_rgba,
        };

        // Box 0: bright monochrome silver item.
        blit_icon(
            &mut frame,
            &silver_icon,
            Rect {
                x: 122,
                y: 262,
                width: 70,
                height: 70,
            },
        );

        // Box 1: left empty dark background (luma ~ 8, bright_frac = 0%).
        // Box 2: dim monochrome placeholder (max luma <= 74, bright_frac = 0%, NoDigits).
        let mut dim_placeholder = silver_icon.clone();
        for px in dim_placeholder.rgba.as_chunks_mut::<4>().0 {
            if px[3] > 0 {
                let v = ((u16::from(px[0]) * 32) / 100).min(72) as u8;
                px[0] = v;
                px[1] = v.saturating_sub(2);
                px[2] = v.saturating_sub(4);
                assert!(pixel_luma(*px) <= 74.0);
            }
        }
        blit_icon(
            &mut frame,
            &dim_placeholder,
            Rect {
                x: 362,
                y: 262,
                width: 70,
                height: 70,
            },
        );

        let view = NormalizedView::from_dimensions(frame.width, frame.height);
        assert!(
            has_non_empty_specialty_item(
                &frame,
                &view,
                &frame,
                Rect {
                    x: 120,
                    y: 260,
                    width: 75,
                    height: 75,
                }
            ),
            "bright monochrome silver item must pass has_non_empty_specialty_item"
        );
        assert!(
            !has_non_empty_specialty_item(
                &frame,
                &view,
                &frame,
                Rect {
                    x: 240,
                    y: 260,
                    width: 75,
                    height: 75,
                }
            ),
            "empty dark specialty slot must be rejected"
        );
        assert!(
            !has_non_empty_specialty_item(
                &frame,
                &view,
                &frame,
                Rect {
                    x: 360,
                    y: 260,
                    width: 75,
                    height: 75,
                }
            ),
            "dim monochrome placeholder (max luma <= 74, 0% bright) must be rejected"
        );

        let mut templates = build_test_bank().templates().to_vec();
        templates.push(
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "artificers".to_owned(),
                name: "Artificer's Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: silver_icon,
            })
            .unwrap()
            .with_is_stackable(true),
        );
        let bank = PreparedIconBank::new(templates, true);

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(res.panels.len(), 1);
        assert_eq!(res.panels[0].kind, StashPanelKind::SpecialtyTab);
        assert_eq!(
            res.slots.len(),
            1,
            "only the bright silver item should match, got {:?}",
            res.slots
        );
        assert_eq!(
            res.slots[0].match_kind,
            StashMatchKind::Single("artificers".to_owned())
        );
    }

    #[test]
    fn detect_stash_12_prefers_unshifted_grid_over_higher_scoring_row_shifted_candidate() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        let ox = 414u32;
        let oy = 205u32;
        let stride = (frame.width as usize) * 4;
        let gw = (cell * 12.0).round() as u32;

        // Draw canonical 12x12 WAR SPOILS grid at (414, 205) with unclamped gridline ridges so
        // row 0's dimmer gridlines + brighter item interiors give the +1-row shifted candidate at
        // (414, 275) a higher raw GridScore than the true (414, 205) boundary.
        draw_grid(&mut frame, ox, oy, 12, 12, cell);
        let row0_bot = oy + cell.round() as u32;
        let grid_bot = oy + (12.0 * cell).round() as u32;
        for c in 0..=12u32 {
            let lx = ox + (f64::from(c) * cell).round() as u32;
            for y in oy..=grid_bot {
                let color = if y < row0_bot {
                    [28u8, 26, 24, 255]
                } else {
                    [44, 40, 36, 255]
                };
                let off = (y as usize) * stride + (lx as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&color);
            }
        }
        for r in 0..=12u32 {
            let ly = oy + (f64::from(r) * cell).round() as u32;
            let color = if r == 0 {
                [28u8, 26, 24, 255]
            } else {
                [44, 40, 36, 255]
            };
            for x in ox..=(ox + gw) {
                let off = (ly as usize) * stride + (x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&color);
            }
        }

        // Give row 0 slightly brighter item interiors (reducing its dark_frac contribution) while
        // keeping its top/vertical gridlines intact so it remains a true continuing grid row.
        let r0_y0 = oy + 10;
        let r0_y1 = row0_bot - 10;
        for c in 0..12u32 {
            let cx0 = ox + (f64::from(c) * cell).round() as u32 + 10;
            let cx1 = ox + (f64::from(c + 1) * cell).round() as u32 - 10;
            for y in r0_y0..r0_y1 {
                for x in cx0..cx1 {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[54, 46, 40, 255]);
                }
            }
        }

        // Add a dark footer strip below row 11 (y = 205 + 12*cell .. 205 + 13*cell) with a bright
        // bottom frame line and 5 internal vertical ticks (enough to pass
        // `all_rows_have_grid_support` for a +1-row shifted candidate at (414, 275) and boost its
        // raw GridScore above (414, 205), while NOT forming a 6+ divider continuing grid row).
        let foot_y0 = grid_bot;
        let foot_y1 = oy + (13.0 * cell).round() as u32;
        for y in (foot_y0 + 1)..foot_y1 {
            for x in ox..(ox + gw) {
                let off = (y as usize) * stride + (x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[8, 8, 10, 255]);
            }
        }
        for x in ox..=(ox + gw) {
            let off = (foot_y1 as usize) * stride + (x as usize) * 4;
            frame.rgba[off..off + 4].copy_from_slice(&[58, 54, 50, 255]);
        }
        for c in [0u32, 1, 2, 3, 4, 5, 12] {
            let lx = ox + (f64::from(c) * cell).round() as u32;
            for y in (foot_y0 + 1)..=foot_y1 {
                let off = (y as usize) * stride + (lx as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[58, 54, 50, 255]);
            }
        }

        let maps = compute_grid_maps(&frame);
        let shifted_oy = f64::from(oy) + cell;
        let true_gs =
            score_regular_grid(&maps, f64::from(ox), f64::from(oy), 12, 12, cell, cell, 0)
                .expect("true (414, 205) score");
        let shifted_gs =
            score_regular_grid(&maps, f64::from(ox), shifted_oy, 12, 12, cell, cell, 0)
                .expect("shifted (414, 275) score");
        assert!(
            shifted_gs.score > true_gs.score,
            "precondition: shifted (414, 275) must outscore true (414, 205) ({:.2} vs {:.2})",
            shifted_gs.score,
            true_gs.score
        );
        assert!(
            has_continuing_row(&maps, f64::from(ox), shifted_oy, 12, 12, cell, cell, false),
            "precondition: shifted (414, 275) must see continuing row 0 above"
        );
        assert!(
            !has_continuing_row(
                &maps,
                f64::from(ox),
                f64::from(oy),
                12,
                12,
                cell,
                cell,
                false
            ) && !has_continuing_row(
                &maps,
                f64::from(ox),
                f64::from(oy),
                12,
                12,
                cell,
                cell,
                true,
            ),
            "precondition: true (414, 205) must have no continuing row above or below"
        );

        let panels = detect_stash_panels(&frame, &[]);
        let regular: Vec<_> = panels
            .iter()
            .filter(|p| p.kind == StashPanelKind::RegularStash)
            .collect();
        assert_eq!(regular.len(), 1, "expected 1 RegularStash, got {panels:?}");
        assert!(
            (regular[0].rect_client.y as i32 - oy as i32).abs() <= 3,
            "must select true unshifted y={oy}, got {:?}",
            regular[0].rect_client
        );
    }

    #[test]
    fn detect_stash_12_prefers_unshifted_grid_over_higher_scoring_col_shifted_candidate() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        let ox = 414u32;
        let oy = 205u32;
        let stride = (frame.width as usize) * 4;
        let gw = (cell * 12.0).round() as u32;
        let gh = (cell * 12.0).round() as u32;

        // Draw canonical 12x12 War Spoils grid at (414, 205).
        draw_grid(&mut frame, ox, oy, 12, 12, cell);

        // Fill col 0 with bright item interiors (reducing dark_frac) while leaving its internal
        // horizontal dividers slightly dimmer so the +1-col shifted candidate at (484, 205) gets
        // a higher raw GridScore than the true (414, 205) boundary.
        let col0_right = ox + cell.round() as u32;
        for r in 0..12u32 {
            let ry0 = oy + (f64::from(r) * cell).round() as u32 + 6;
            let ry1 = oy + (f64::from(r + 1) * cell).round() as u32 - 6;
            for y in ry0..ry1 {
                for x in (ox + 6)..(col0_right - 6) {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[92, 74, 62, 255]);
                }
            }
        }
        // Keep col 0's horizontal gridlines dimmer than empty cols (still >= 3.0 per-px).
        for r in 1..12u32 {
            let ly = oy + (f64::from(r) * cell).round() as u32;
            for x in (ox + 1)..col0_right {
                let off = (ly as usize) * stride + (x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[24, 22, 20, 255]);
            }
        }

        // Paint a dark right bezel/chrome strip at col 12 (x = 414 + 12*cell .. 414 + 13*cell)
        // with a vertical outer line + faint top/bottom chrome edges (so `col_last_h >= 1.8`
        // passes in `score_regular_grid`, while internal rows 1..11 have no horizontal gridlines).
        let right_x0 = ox + gw;
        let right_x1 = ox + (13.0 * cell).round() as u32;
        for y in oy..=(oy + gh) {
            for x in (right_x0 + 1)..right_x1 {
                let off = (y as usize) * stride + (x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[8, 8, 10, 255]);
            }
            let off = (y as usize) * stride + (right_x1 as usize) * 4;
            frame.rgba[off..off + 4].copy_from_slice(&[58, 54, 50, 255]);
        }
        for ly in [oy, oy + gh] {
            for x in (right_x0 + 1)..=right_x1 {
                let off = (ly as usize) * stride + (x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[64, 60, 56, 255]);
            }
        }

        let maps = compute_grid_maps(&frame);
        let shifted_ox = f64::from(ox) + cell;
        let true_gs =
            score_regular_grid(&maps, f64::from(ox), f64::from(oy), 12, 12, cell, cell, 0)
                .expect("true (414, 205) score");
        let shifted_gs =
            score_regular_grid(&maps, shifted_ox, f64::from(oy), 12, 12, cell, cell, 0)
                .expect("shifted (484, 205) score");
        assert!(
            shifted_gs.score > true_gs.score,
            "precondition: shifted (484, 205) must outscore true (414, 205) ({:.2} vs {:.2})",
            shifted_gs.score,
            true_gs.score
        );
        assert!(
            all_cols_have_grid_support(
                &maps,
                f64::from(ox),
                f64::from(oy),
                12,
                12,
                cell,
                cell,
                3.0
            ),
            "precondition: true (414, 205) must have full column support"
        );
        assert!(
            !all_cols_have_grid_support(&maps, shifted_ox, f64::from(oy), 12, 12, cell, cell, 3.0),
            "precondition: shifted (484, 205) must lack internal horizontal support in phantom col 11"
        );

        let panels = detect_stash_panels(&frame, &[]);
        let regular: Vec<_> = panels
            .iter()
            .filter(|p| p.kind == StashPanelKind::RegularStash)
            .collect();
        assert_eq!(regular.len(), 1, "expected 1 RegularStash, got {panels:?}");
        assert!(
            (regular[0].rect_client.x as i32 - ox as i32).abs() <= 3,
            "must select true unshifted x={ox}, got {:?}",
            regular[0].rect_client
        );
    }

    #[test]
    fn detect_stash_12_does_not_reject_grid_with_fully_opaque_column() {
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        let ox = 414u32;
        let oy = 205u32;
        let stride = (frame.width as usize) * 4;
        draw_grid(&mut frame, ox, oy, 12, 12, cell);

        // Cover col 0 with three completely solid 1x4 opaque blocks (erasing 9 of 11 internal
        // horizontal dividers so `all_cols_have_grid_support` is false). The true stash must
        // still be detected because column support is a soft ranking preference, not a hard drop.
        let col0_right = ox + cell.round() as u32;
        for block in 0..3u32 {
            let by0 = oy + (f64::from(block * 4) * cell).round() as u32 + 2;
            let by1 = oy + (f64::from((block + 1) * 4) * cell).round() as u32 - 2;
            for y in by0..by1 {
                for x in (ox + 2)..(col0_right - 2) {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[24, 24, 28, 255]);
                }
            }
        }

        let maps = compute_grid_maps(&frame);
        assert!(
            !all_cols_have_grid_support(
                &maps,
                f64::from(ox),
                f64::from(oy),
                12,
                12,
                cell,
                cell,
                3.0
            ),
            "precondition: fully opaque 3x(1x4) col 0 must fail all_cols_have_grid_support"
        );

        let panels = detect_stash_panels(&frame, &[]);
        let regular: Vec<_> = panels
            .iter()
            .filter(|p| p.kind == StashPanelKind::RegularStash)
            .collect();
        assert_eq!(regular.len(), 1, "expected 1 RegularStash, got {panels:?}");
        assert!(
            (regular[0].rect_client.x as i32 - ox as i32).abs() <= 3,
            "expected x={ox}, got {:?}",
            regular[0].rect_client
        );
    }

    #[test]
    fn collect_non_overlapping_seeds_quad_radius_preserves_30px_adjacent_peaks() {
        // 6px coarse search grid over ~35.09px Quad cells can place adjacent +1-col peaks exactly
        // 30px apart (e.g. 418 vs 448). Using `min_dist = 29` with strict `> min_dist` keeps both.
        let seeds = collect_non_overlapping_seeds(vec![(12.0, 448, 204), (10.0, 418, 204)], 29, 5);
        assert_eq!(seeds, vec![(448, 204), (418, 204)]);
    }

    #[test]
    fn scan_regular_panel_tall_unique_fallback_recovers_seam_crossed_staff_and_protects_confirmed_items()
     {
        // Slender shaft at cell boundaries (so redrawn WAR SPOILS grid dividers keep
        // `score_seam_line >= 0.82`) with ornate wide medallions inside each of the 4 spanned
        // cells for strong multi-cell template coverage.
        let synth_staff = |kind: u8, w: u32, h: u32| -> FrameSnapshot {
            let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
            let cx = (w as f32) * 0.5;
            let cell_h = h / 4;
            let med_half = (w as f32) * 0.28;
            for y in 6..(h - 6) {
                let y_in_cell = y % cell_h;
                let in_medallion = y_in_cell >= 10 && y_in_cell + 10 < cell_h;
                for x in 0..w {
                    let dx = ((x as f32) - cx).abs();
                    let in_shaft = dx <= 1.5;
                    let on_medallion = if kind == 0 {
                        in_medallion && dx <= med_half
                    } else {
                        let lx = ((x as f32) - (w as f32) * 0.16).abs();
                        let rx = ((x as f32) - (w as f32) * 0.84).abs();
                        let diag = ((x as f32) / (w as f32)
                            - ((y_in_cell as f32) / (cell_h as f32)))
                            .abs();
                        in_medallion
                            && (lx <= (w as f32) * 0.10 || rx <= (w as f32) * 0.10 || diag <= 0.08)
                    };
                    if !(on_medallion || in_shaft) {
                        continue;
                    }
                    let px = match kind {
                        0 => {
                            // 1x4 crimson-gold quarterstaff
                            if y < cell_h {
                                [235u8, 185, 65, 255]
                            } else if (y / 10).is_multiple_of(2) {
                                [195, 75, 165, 255]
                            } else {
                                [145, 50, 120, 255]
                            }
                        }
                        _ => {
                            // 2x4 emerald-crimson twin-column staff
                            if y < cell_h {
                                [55u8, 225, 95, 255]
                            } else if y >= 3 * cell_h {
                                [215, 75, 125, 255]
                            } else if (y / 10).is_multiple_of(2) {
                                [55, 195, 85, 255]
                            } else {
                                [165, 65, 115, 255]
                            }
                        }
                    };
                    let off = ((y as usize) * (w as usize) + (x as usize)) * 4;
                    rgba[off..off + 4].copy_from_slice(&px);
                }
            }
            FrameSnapshot {
                width: w,
                height: h,
                rgba,
            }
        };

        let staff_1x4 = synth_staff(0, 70, 280);
        let staff_2x4 = synth_staff(1, 140, 280);
        let orb_1x1 = synth_distinct_icon(0, 70, 70);

        let templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "exalted-orb".to_owned(),
                name: "Exalted Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: orb_1x1.clone(),
            })
            .unwrap()
            .with_is_stackable(true),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "divine-orb".to_owned(),
                name: "Divine Orb".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: synth_distinct_icon(1, 70, 70),
            })
            .unwrap()
            .with_is_stackable(true),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "shyaba-staff".to_owned(),
                name: "Shyaba".to_owned(),
                slot_size: ItemSlotSize { cols: 1, rows: 4 },
                image: staff_1x4.clone(),
            })
            .unwrap()
            .with_is_unique(true),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "pillar-staff".to_owned(),
                name: "Pillar of the Caged God".to_owned(),
                slot_size: ItemSlotSize { cols: 2, rows: 4 },
                image: staff_2x4.clone(),
            })
            .unwrap()
            .with_is_unique(true),
        ];
        let bank = PreparedIconBank::new(templates, true);

        let mut frame = blank_frame(2560, 1440);
        let ox = 120u32;
        let oy = 180u32;
        let cell = NOMINAL_CELL_PX_1440;
        let stride = (frame.width as usize) * 4;
        draw_grid(&mut frame, ox, oy, 12, 12, cell);

        let span_rect = |col: u32, row: u32, w: u32, h: u32| Rect {
            x: ox + (f64::from(col) * cell).round() as u32,
            y: oy + (f64::from(row) * cell).round() as u32,
            width: (f64::from(w) * cell).round() as u32,
            height: (f64::from(h) * cell).round() as u32,
        };
        let fill_red_bg = |f: &mut FrameSnapshot, r: Rect| {
            for y in (r.y + 1)..(r.y + r.height) {
                for x in (r.x + 1)..(r.x + r.width) {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    f.rgba[off..off + 4].copy_from_slice(&[65, 14, 14, 255]);
                }
            }
        };
        let redraw_internal_seams = |f: &mut FrameSnapshot, col: u32, row: u32, w: u32, h: u32| {
            let rect = span_rect(col, row, w, h);
            for dr in 1..h {
                let ly = oy + (f64::from(row + dr) * cell).round() as u32;
                for x in rect.x..=(rect.x + rect.width) {
                    let off = (ly as usize) * stride + (x as usize) * 4;
                    f.rgba[off..off + 4].copy_from_slice(&[98, 88, 78, 255]);
                }
            }
            for dc in 1..w {
                let lx = ox + (f64::from(col + dc) * cell).round() as u32;
                for y in rect.y..=(rect.y + rect.height) {
                    let off = (y as usize) * stride + (lx as usize) * 4;
                    f.rgba[off..off + 4].copy_from_slice(&[98, 88, 78, 255]);
                }
            }
        };

        // 1. 1x4 unique staff at (2, 1) with visible internal horizontal gridlines over red bg.
        let r_1x4 = span_rect(2, 1, 1, 4);
        fill_red_bg(&mut frame, r_1x4);
        blit_icon(&mut frame, &staff_1x4, r_1x4);
        redraw_internal_seams(&mut frame, 2, 1, 1, 4);

        // 2. 2x4 unique staff at (5, 1) with visible internal gridlines over red bg.
        let r_2x4 = span_rect(5, 1, 2, 4);
        fill_red_bg(&mut frame, r_2x4);
        blit_icon(&mut frame, &staff_2x4, r_2x4);
        redraw_internal_seams(&mut frame, 5, 1, 2, 4);

        // 3. Another 1x4 staff at (9, 1) whose top cell (9, 1) holds a confirmed 1x1 Exalted Orb:
        //    the normal pass must lock Exalted Orb and block any fallback 1x4 overlap there.
        let r_blocked = span_rect(9, 1, 1, 4);
        fill_red_bg(&mut frame, r_blocked);
        blit_icon(&mut frame, &staff_1x4, r_blocked);
        blit_icon(&mut frame, &orb_1x1, span_rect(9, 1, 1, 1));
        redraw_internal_seams(&mut frame, 9, 1, 1, 4);

        // Precondition: internal horizontal seams on both staves genuinely exceed the 0.82 cutoff.
        let seam_y = oy + (2.0 * cell).round() as u32;
        assert!(
            score_seam_line(
                &frame,
                seam_y,
                r_1x4.x + 8,
                r_1x4.x + r_1x4.width - 8,
                false
            ) >= 0.82,
            "precondition: 1x4 staff seam must trigger crosses_hard_internal_seam"
        );
        assert!(
            score_seam_line(
                &frame,
                seam_y,
                r_2x4.x + 8,
                r_2x4.x + r_2x4.width - 8,
                false
            ) >= 0.82,
            "precondition: 2x4 staff seam must trigger crosses_hard_internal_seam"
        );

        let res = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert!(
            res.slots
                .iter()
                .any(|s| s.match_kind == StashMatchKind::Single("shyaba-staff".to_owned())),
            "bounded fallback must recover seam-crossed 1x4 unique staff, got {:?}",
            res.slots
        );
        assert!(
            res.slots
                .iter()
                .any(|s| s.match_kind == StashMatchKind::Single("pillar-staff".to_owned())),
            "bounded fallback must recover seam-crossed 2x4 unique staff, got {:?}",
            res.slots
        );
        assert!(
            res.slots
                .iter()
                .any(|s| s.match_kind == StashMatchKind::Single("exalted-orb".to_owned())),
            "confirmed 1x1 orb must remain protected from 1x4 fallback, got {:?}",
            res.slots
        );
        let shyaba_count = res
            .slots
            .iter()
            .filter(|s| s.match_kind == StashMatchKind::Single("shyaba-staff".to_owned()))
            .count();
        assert_eq!(
            shyaba_count, 1,
            "only the unclaimed 1x4 staff should match (never over confirmed 1x1 orb), got {:?}",
            res.slots
        );
    }

    #[test]
    fn detects_12x11_vendor_grid_with_outward_bezel_and_header_chrome_as_dense_merchant() {
        let cell = NOMINAL_CELL_PX_1440;
        let ox = 410u32;
        let oy = 355u32;
        let gw = (cell * 12.0).round() as u32;
        let gh = (cell * 11.0).round() as u32;

        for bezel_shift in [1u32, 3, 5] {
            let mut frame = blank_frame(2560, 1440);
            let stride = (frame.width as usize) * 4;

            // Vendor header + `-1-` tab bar chrome above `oy` with strong outer frame walls.
            for y in (oy - 150)..oy {
                for x in ox..=(ox + gw) {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[14, 14, 16, 255]);
                }
                for &wx in &[ox, ox + gw] {
                    let off = (y as usize) * stride + (wx as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[92, 84, 74, 255]);
                }
            }
            // Horizontal tab-bar divider at `oy - 70` (1 row above grid) to tempt fake upward expansion.
            let tab_y = oy - (cell.round() as u32);
            for x in ox..=(ox + gw) {
                let off = (tab_y as usize) * stride + (x as usize) * 4;
                frame.rgba[off..off + 4].copy_from_slice(&[74, 66, 56, 255]);
            }

            // Fill 12x11 dark interior and draw vertical gridlines across all 11 rows.
            for y in (oy - bezel_shift)..=(oy + gh + bezel_shift) {
                for x in ox..=(ox + gw) {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[10, 10, 12, 255]);
                }
            }
            for c in 0..=12u32 {
                let lx = ox + (f64::from(c) * cell).round() as u32;
                for y in (oy - bezel_shift)..=(oy + gh + bezel_shift) {
                    let off = (y as usize) * stride + (lx as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[68, 62, 54, 255]);
                }
            }
            // Horizontal gridlines with outward shifted outer top/bottom bezels.
            for r in 0..=11u32 {
                let ly = if r == 0 {
                    oy - bezel_shift
                } else if r == 11 {
                    oy + gh + bezel_shift
                } else {
                    oy + (f64::from(r) * cell).round() as u32
                };
                for x in ox..=(ox + gw) {
                    let off = (ly as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[68, 62, 54, 255]);
                }
            }

            assert!(
                locate_ritual_grid(&frame).is_none(),
                "bezel_shift={bezel_shift}: 12x11 vendor grid must not trigger Ritual"
            );
            let panels = detect_stash_panels(&frame, &[]);
            assert_eq!(
                panels.len(),
                1,
                "bezel_shift={bezel_shift}: expected 1 panel, got {panels:?}"
            );
            assert_eq!(
                panels[0].kind,
                StashPanelKind::TradeOrMerchant,
                "bezel_shift={bezel_shift}: expected dense TradeOrMerchant (not SpecialtyTab): {panels:?}"
            );
            assert_eq!(
                (panels[0].cols, panels[0].rows),
                (12, 11),
                "bezel_shift={bezel_shift}: expected exact 12x11 (not 12x13 header leak): {panels:?}"
            );
        }
    }

    #[test]
    fn resolve_tiered_1x1_match_supports_uncut_skill_spirit_and_same_art_guard() {
        let skill_art = synth_distinct_icon(0, 70, 70);
        let spirit_art = synth_distinct_icon(1, 70, 70);
        let alt_art = synth_distinct_icon(2, 70, 70);

        let mut templates = Vec::new();
        for lvl in 1u8..=20 {
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("uncut-skill-gem-{lvl}"),
                    name: format!("Uncut Skill Gem (Level {lvl})"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: skill_art.clone(),
                })
                .unwrap()
                .with_is_stackable(true)
                .with_icon_ambiguous(true),
            );
        }
        for lvl in 4u8..=20 {
            templates.push(
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("uncut-spirit-gem-{lvl}"),
                    name: format!("Uncut Spirit Gem (Level {lvl})"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: spirit_art.clone(),
                })
                .unwrap()
                .with_is_stackable(true)
                .with_icon_ambiguous(true),
            );
        }

        let make_crop = |art: &FrameSnapshot, numeral: Option<&str>| -> FrameSnapshot {
            let mut crop = blank_frame(70, 70);
            let rect = Rect {
                x: 0,
                y: 0,
                width: 70,
                height: 70,
            };
            blit_icon(&mut crop, art, rect);
            if let Some(txt) = numeral {
                draw_roman_numeral_br(&mut crop, rect, txt, false);
            }
            crop
        };
        let high_match = |id: &str, name: &str| IconMatch {
            canonical_id: id.to_owned(),
            name: name.to_owned(),
            score: 0.90,
            runner_up_margin: 0.0,
            effective_margin: 0.25,
            visual_confidence: VisualConfidence::Medium,
            icon_ambiguous: true,
        };

        let skill_m = high_match("uncut-skill-gem-1", "Uncut Skill Gem (Level 1)");
        let spirit_m = high_match("uncut-spirit-gem-4", "Uncut Spirit Gem (Level 4)");

        // Valid Skill Gem levels: I (1), XI (11), XX (20).
        for (txt, expected) in [
            ("I", "uncut-skill-gem-1"),
            ("XI", "uncut-skill-gem-11"),
            ("XX", "uncut-skill-gem-20"),
        ] {
            let crop = make_crop(&skill_art, Some(txt));
            let resolved = resolve_tiered_1x1_match(&crop, &skill_m, &templates, 0.74, 0.10)
                .unwrap_or_else(|| panic!("expected {expected} for Skill numeral {txt}"));
            assert_eq!(resolved.canonical_id, expected);
        }
        // Valid Spirit Gem levels: IV (4), XI (11), XX (20).
        for (txt, expected) in [
            ("IV", "uncut-spirit-gem-4"),
            ("XI", "uncut-spirit-gem-11"),
            ("XX", "uncut-spirit-gem-20"),
        ] {
            let crop = make_crop(&spirit_art, Some(txt));
            let resolved = resolve_tiered_1x1_match(&crop, &spirit_m, &templates, 0.74, 0.10)
                .unwrap_or_else(|| panic!("expected {expected} for Spirit numeral {txt}"));
            assert_eq!(resolved.canonical_id, expected);
        }

        // Out-of-range Spirit Gem (`III` = 3 < 4) and missing numeral on Skill/Spirit -> None.
        assert!(
            resolve_tiered_1x1_match(
                &make_crop(&spirit_art, Some("III")),
                &spirit_m,
                &templates,
                0.74,
                0.10,
            )
            .is_none()
        );
        assert!(
            resolve_tiered_1x1_match(
                &make_crop(&skill_art, None),
                &skill_m,
                &templates,
                0.74,
                0.10,
            )
            .is_none()
        );
        assert!(
            resolve_tiered_1x1_match(
                &make_crop(&spirit_art, None),
                &spirit_m,
                &templates,
                0.74,
                0.10,
            )
            .is_none()
        );

        // `has_same_art` guard: a same-family template with different art must never be picked.
        let mismatched_templates = vec![
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "uncut-skill-gem-1".to_owned(),
                name: "Uncut Skill Gem (Level 1)".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: skill_art.clone(),
            })
            .unwrap()
            .with_icon_ambiguous(true),
            PreparedIcon::prepare(&IconTemplate {
                canonical_id: "uncut-skill-gem-11".to_owned(),
                name: "Uncut Skill Gem (Level 11)".to_owned(),
                slot_size: ItemSlotSize::ONE_BY_ONE,
                image: alt_art,
            })
            .unwrap()
            .with_icon_ambiguous(true),
        ];
        assert!(
            resolve_tiered_1x1_match(
                &make_crop(&skill_art, Some("XI")),
                &skill_m,
                &mismatched_templates,
                0.74,
                0.10,
            )
            .is_none(),
            "same-family template with different art must be rejected"
        );

        // Single-sibling tiered gem with `icon_ambiguous = false` in bank must STILL run tier OCR:
        // matching tier resolves with `tier_resolved = true`, mismatched tier fails closed.
        let mut frame = blank_frame(2560, 1440);
        let cell = NOMINAL_CELL_PX_1440;
        let ox = 40u32;
        let oy = 210u32;
        draw_grid(&mut frame, ox, oy, 12, 12, cell);
        let slot_at = |col: u32| Rect {
            x: ox + (f64::from(col) * cell).round() as u32,
            y: oy,
            width: cell.round() as u32,
            height: cell.round() as u32,
        };
        blit_icon(&mut frame, &skill_art, slot_at(0));
        draw_roman_numeral_br(&mut frame, slot_at(0), "XI", false);
        blit_icon(&mut frame, &skill_art, slot_at(1));
        draw_roman_numeral_br(&mut frame, slot_at(1), "IV", false);

        let single_bank = PreparedIconBank::new(
            vec![
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: "uncut-skill-gem-11".to_owned(),
                    name: "Uncut Skill Gem (Level 11)".to_owned(),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: skill_art,
                })
                .unwrap()
                .with_is_stackable(true)
                .with_icon_ambiguous(false),
            ],
            true,
        );
        let scan = scan_stash_frame(
            &frame,
            &single_bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(
            scan.slots.len(),
            1,
            "mismatched IV gem must fail closed while XI resolves: {:?}",
            scan.slots
        );
        assert_eq!(
            scan.slots[0].match_kind,
            StashMatchKind::Single("uncut-skill-gem-11".to_owned())
        );
        assert!(scan.slots[0].tier_resolved);
    }

    fn synth_reward_modal_custom(
        slot_rects: &[Rect],
        draw_dark_backdrop: bool,
        draw_header: bool,
        fill_slots: bool,
    ) -> FrameSnapshot {
        let w = 2560u32;
        let h = 1440u32;
        let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for _ in 0..((w as usize) * (h as usize)) {
            rgba.extend_from_slice(&[92, 86, 78, 255]);
        }
        let mut frame = FrameSnapshot {
            width: w,
            height: h,
            rgba,
        };
        let stride = (w as usize) * 4;

        let row_x0 = slot_rects.iter().map(|r| r.x).min().unwrap_or(0);
        let row_y = slot_rects.iter().map(|r| r.y).min().unwrap_or(0);
        let row_x1 = slot_rects
            .iter()
            .map(|r| r.x + r.width)
            .max()
            .unwrap_or(row_x0);
        let max_h = slot_rects.iter().map(|r| r.height).max().unwrap_or(120);
        let ref_side = f64::from(max_h);

        if draw_dark_backdrop {
            let margin_w = (ref_side * 0.55).round() as u32;
            let skirt_h = (ref_side * 0.45).round() as u32;
            let header_h = if draw_header {
                (ref_side * 1.55).round() as u32
            } else {
                8
            };
            let mx0 = row_x0.saturating_sub(margin_w);
            let mx1 = (row_x1 + margin_w).min(w);
            let my0 = row_y.saturating_sub(header_h);
            let my1 = (row_y + max_h + skirt_h).min(h);
            for y in my0..my1 {
                for x in mx0..mx1 {
                    let off = (y as usize) * stride + (x as usize) * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[12, 11, 10, 255]);
                }
            }
            if draw_header {
                // Centered gold `REWARD` title plaque + ornate horizontal separator bar matching real PoE 2 chrome.
                let plaque_w = 240u32.min(mx1.saturating_sub(mx0) / 2);
                let px0 = (mx0 + mx1).saturating_sub(plaque_w) / 2;
                let py0 = my0 + 10;
                let py1 = (py0 + 36).min(row_y.saturating_sub(24));
                for y in py0..py1 {
                    for x in px0..(px0 + plaque_w) {
                        let off = (y as usize) * stride + (x as usize) * 4;
                        frame.rgba[off..off + 4].copy_from_slice(&[178, 152, 92, 255]);
                    }
                }
                let sep_y = row_y.saturating_sub((ref_side * 0.42).round() as u32);
                if sep_y > my0 + 4 && sep_y + 4 < row_y {
                    for x in mx0..mx1 {
                        let off = (sep_y as usize) * stride + (x as usize) * 4;
                        frame.rgba[off..off + 4].copy_from_slice(&[96, 82, 58, 255]);
                    }
                }
            }
        }

        let default_icon = synth_distinct_icon(1, 96, 96);
        for &r in slot_rects {
            draw_framed_rect(&mut frame, r.x, r.y, r.width, r.height);
            if fill_slots {
                let inner = Rect {
                    x: r.x + 8,
                    y: r.y + 8,
                    width: r.width.saturating_sub(16).max(1),
                    height: r.height.saturating_sub(16).max(1),
                };
                blit_icon(&mut frame, &default_icon, inner);
            }
        }
        frame
    }

    fn synth_reward_modal_frame(
        n_slots: usize,
        side: u32,
        pitch: u32,
        row_y: u32,
        draw_dark_backdrop: bool,
        draw_header: bool,
    ) -> (FrameSnapshot, Vec<Rect>) {
        let w = 2560u32;
        let total_row_w = ((n_slots as u32) - 1) * pitch + side;
        let row_x0 = (w - total_row_w) / 2;
        let expected: Vec<Rect> = (0..n_slots)
            .map(|idx| Rect {
                x: row_x0 + (idx as u32) * pitch,
                y: row_y,
                width: side,
                height: side,
            })
            .collect();
        let frame = synth_reward_modal_custom(&expected, draw_dark_backdrop, draw_header, true);
        (frame, expected)
    }

    #[test]
    fn detects_synthetic_reward_modal_for_2_3_and_6_slots_and_scans_icons() {
        for n in [2usize, 3, 6] {
            let (frame, expected) = synth_reward_modal_frame(n, 120, 190, 720, true, true);
            let (_, _, panels) = detect_panels_internal(&frame, &[], false)
                .expect("synthetic reward modal frame must analyze");
            assert_eq!(
                panels.len(),
                1,
                "n={n}: expected single RewardModal panel, got {:?}",
                panels.iter().map(|p| p.panel).collect::<Vec<_>>()
            );
            assert_eq!(panels[0].panel.kind, StashPanelKind::RewardModal);
            assert_eq!(panels[0].panel.cols, 0);
            assert_eq!(panels[0].panel.rows, 0);
            assert_eq!(
                panels[0].irregular_slots.len(),
                n,
                "n={n}: expected exact slot count"
            );
            for (got, exp) in panels[0].irregular_slots.iter().zip(&expected) {
                assert!(
                    got.x.abs_diff(exp.x) <= 2
                        && got.y.abs_diff(exp.y) <= 2
                        && got.width.abs_diff(exp.width) <= 2
                        && got.height.abs_diff(exp.height) <= 2,
                    "n={n}: slot mismatch got={got:?} exp={exp:?}"
                );
            }

            // `inventory_only` must never emit `RewardModal`.
            let (_, _, inv_only) = detect_panels_internal(&frame, &[], true).unwrap();
            assert!(
                inv_only.is_empty(),
                "inventory_only must skip RewardModal, got {:?}",
                inv_only.iter().map(|p| p.panel).collect::<Vec<_>>()
            );
        }

        // End-to-end scan on 6-slot modal with 120x120 icons (verifying no 70px clamp and
        // `StashPanelKind::RewardModal` propagation across all 6 slots).
        let (mut frame, expected) = synth_reward_modal_frame(6, 120, 190, 720, true, true);
        let arts: Vec<FrameSnapshot> = (0u8..4).map(|k| synth_distinct_icon(k, 116, 116)).collect();
        let templates: Vec<PreparedIcon> = arts
            .iter()
            .enumerate()
            .map(|(k, art)| {
                PreparedIcon::prepare(&IconTemplate {
                    canonical_id: format!("reward-rune-{k}"),
                    name: format!("Reward Rune {k}"),
                    slot_size: ItemSlotSize::ONE_BY_ONE,
                    image: art.clone(),
                })
                .unwrap()
                .with_is_stackable(true)
            })
            .collect();
        for (idx, &slot_rect) in expected.iter().enumerate() {
            let inner = Rect {
                x: slot_rect.x + 2,
                y: slot_rect.y + 2,
                width: slot_rect.width - 4,
                height: slot_rect.height - 4,
            };
            blit_icon(&mut frame, &arts[idx % arts.len()], inner);
        }
        let bank = PreparedIconBank::new(templates, true);
        let scan = scan_stash_frame(
            &frame,
            &bank,
            default_stash_item_policy,
            &StashScanConfig::default(),
        );
        assert_eq!(scan.panels.len(), 1);
        assert_eq!(scan.panels[0].kind, StashPanelKind::RewardModal);
        assert_eq!(
            scan.slots.len(),
            6,
            "expected 6/6 matched slots: {:?}",
            scan.slots
        );
        for (idx, slot) in scan.slots.iter().enumerate() {
            assert_eq!(slot.panel_kind, StashPanelKind::RewardModal);
            assert_eq!(
                slot.match_kind,
                StashMatchKind::Single(format!("reward-rune-{}", idx % arts.len()))
            );
        }
    }

    #[test]
    fn rejects_reward_modal_decoys_without_dark_header_or_on_bottom_hud() {
        // 1. Two HUD/bottom-bar boxes below the centered mid-screen band -> rejected.
        let (hud_decoy, _) = synth_reward_modal_frame(2, 110, 180, 1220, true, false);
        assert!(
            detect_stash_panels(&hud_decoy, &[])
                .iter()
                .all(|p| p.kind != StashPanelKind::RewardModal),
            "bottom-bar 2-box HUD decoy must not trigger RewardModal"
        );

        // 2. Mid-screen 2-box decoy with dark surround on sides/gap/bottom but NO dark header above.
        let (no_header_decoy, _) = synth_reward_modal_frame(2, 116, 186, 720, true, false);
        assert!(
            detect_stash_panels(&no_header_decoy, &[])
                .iter()
                .all(|p| p.kind != StashPanelKind::RewardModal),
            "2-box decoy without dark modal header must not trigger RewardModal"
        );

        // 3. Mid-screen 2-box decoy on bright background with no dark modal backdrop at all.
        let (bright_decoy, _) = synth_reward_modal_frame(2, 116, 186, 720, false, false);
        assert!(
            detect_stash_panels(&bright_decoy, &[])
                .iter()
                .all(|p| p.kind != StashPanelKind::RewardModal),
            "2-box decoy without dark backdrop must not trigger RewardModal"
        );
    }

    #[test]
    fn real_fixtures_produce_zero_false_reward_modal_panels() {
        let fixtures_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("tests")
            .join("fixtures")
            .join("en");
        let mut fixture_paths: Vec<PathBuf> = std::fs::read_dir(&fixtures_dir)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", fixtures_dir.display()))
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("jpg"))
            })
            .collect();
        fixture_paths.sort();
        assert!(
            fixture_paths.len() >= 14,
            "expected at least 14 real fixtures in {}, found {}",
            fixtures_dir.display(),
            fixture_paths.len()
        );

        for path in fixture_paths {
            let img = image::open(&path)
                .unwrap_or_else(|e| panic!("failed to open {}: {e}", path.display()))
                .to_rgba8();
            let raw = FrameSnapshot {
                width: img.width(),
                height: img.height(),
                rgba: img.into_raw(),
            };
            let panels = detect_stash_panels(&raw, &[]);
            assert!(
                panels.iter().all(|p| p.kind != StashPanelKind::RewardModal),
                "false RewardModal detected on fixture {}: {panels:?}",
                path.display()
            );
        }
    }

    #[test]
    fn dark_frame_with_left_specialty_tab_and_two_empty_center_boxes_keeps_specialty_and_rejects_reward_modal()
     {
        // Codex P2 #3 exact reproduction: 2560x1440 dark frame with 5 filled specialty slots on
        // the left + 2 empty 120x120 boxes at (1125, 720) and (1315, 720).
        let mut frame = FrameSnapshot {
            width: 2560,
            height: 1440,
            rgba: vec![0u8; 2560 * 1440 * 4],
        };
        for px in frame.rgba.as_chunks_mut::<4>().0 {
            *px = [12, 11, 10, 255];
        }

        let icon = synth_distinct_icon(0, 62, 62);
        for idx in 0..5u32 {
            let sx = 120 + idx * 96;
            let sy = 360;
            draw_framed_box(&mut frame, sx, sy, 70);
            blit_icon(
                &mut frame,
                &icon,
                Rect {
                    x: sx + 4,
                    y: sy + 4,
                    width: 62,
                    height: 62,
                },
            );
        }

        draw_framed_box(&mut frame, 1125, 720, 120);
        draw_framed_box(&mut frame, 1315, 720, 120);

        let panels = detect_stash_panels(&frame, &[]);
        assert!(
            panels.iter().all(|p| p.kind != StashPanelKind::RewardModal),
            "plain dark frame with 2 empty boxes must not emit false RewardModal: {panels:?}"
        );
        assert!(
            panels
                .iter()
                .any(|p| p.kind == StashPanelKind::SpecialtyTab),
            "left-side SpecialtyTab must remain detected: {panels:?}"
        );

        // Even WITH a valid modal header, 2 completely empty black boxes must be rejected.
        let empty_slots = [
            Rect {
                x: 1125,
                y: 720,
                width: 120,
                height: 120,
            },
            Rect {
                x: 1315,
                y: 720,
                width: 120,
                height: 120,
            },
        ];
        let empty_modal = synth_reward_modal_custom(&empty_slots, true, true, false);
        assert!(
            detect_stash_panels(&empty_modal, &[])
                .iter()
                .all(|p| p.kind != StashPanelKind::RewardModal),
            "2 completely empty black boxes must not emit RewardModal even with header"
        );

        // A real centered RewardModal must only exclude its own rect, never globally suppress a
        // non-overlapping left-side SpecialtyTab.
        let (mut coex_frame, _) = synth_reward_modal_frame(2, 120, 190, 720, true, true);
        for idx in 0..5u32 {
            let sx = 120 + idx * 96;
            let sy = 360;
            draw_framed_box(&mut coex_frame, sx, sy, 70);
            blit_icon(
                &mut coex_frame,
                &icon,
                Rect {
                    x: sx + 4,
                    y: sy + 4,
                    width: 62,
                    height: 62,
                },
            );
        }
        let coex_panels = detect_stash_panels(&coex_frame, &[]);
        assert!(
            coex_panels
                .iter()
                .any(|p| p.kind == StashPanelKind::RewardModal),
            "expected RewardModal in coexistence frame: {coex_panels:?}"
        );
        assert!(
            coex_panels
                .iter()
                .any(|p| p.kind == StashPanelKind::SpecialtyTab),
            "non-overlapping left SpecialtyTab must not be masked by RewardModal: {coex_panels:?}"
        );
    }

    #[test]
    fn detects_rectangular_reward_modal_frames_across_aspect_variations() {
        for &(w, h) in &[
            (120u32, 118u32),
            (120, 119),
            (120, 120),
            (120, 121),
            (120, 122),
        ] {
            let pitch = 190u32;
            let total_w = 5 * pitch + w;
            let x0 = (2560 - total_w) / 2;
            let expected: Vec<Rect> = (0..6u32)
                .map(|idx| Rect {
                    x: x0 + idx * pitch,
                    y: 720,
                    width: w,
                    height: h,
                })
                .collect();
            let frame = synth_reward_modal_custom(&expected, true, true, true);
            let (_, _, panels) = detect_panels_internal(&frame, &[], false)
                .expect("rectangular reward modal frame must analyze");
            let reward = panels
                .iter()
                .find(|p| p.panel.kind == StashPanelKind::RewardModal)
                .unwrap_or_else(|| {
                    panic!(
                        "size {w}x{h}: expected RewardModal, got {:?}",
                        panels.iter().map(|p| p.panel).collect::<Vec<_>>()
                    )
                });
            assert_eq!(
                reward.irregular_slots.len(),
                6,
                "size {w}x{h}: expected 6/6 slots, got {:?}",
                reward.irregular_slots
            );
            for (got, exp) in reward.irregular_slots.iter().zip(&expected) {
                assert!(
                    got.x.abs_diff(exp.x) <= 2
                        && got.y.abs_diff(exp.y) <= 2
                        && got.width.abs_diff(exp.width) <= 2
                        && got.height.abs_diff(exp.height) <= 2,
                    "size {w}x{h}: slot mismatch got={got:?} exp={exp:?}"
                );
            }
        }
    }

    #[test]
    fn detects_reward_modal_rows_with_first_interval_pitch_jitter() {
        for pitches in [[180u32, 199, 190, 190, 190], [199u32, 180, 190, 190, 190]] {
            let side = 120u32;
            let total_w: u32 = pitches.iter().sum::<u32>() + side;
            let mut cur_x = (2560 - total_w) / 2;
            let mut expected = Vec::with_capacity(6);
            expected.push(Rect {
                x: cur_x,
                y: 720,
                width: side,
                height: side,
            });
            for &p in &pitches {
                cur_x += p;
                expected.push(Rect {
                    x: cur_x,
                    y: 720,
                    width: side,
                    height: side,
                });
            }
            let frame = synth_reward_modal_custom(&expected, true, true, true);
            let (_, _, panels) = detect_panels_internal(&frame, &[], false)
                .expect("jittered reward modal frame must analyze");
            let reward = panels
                .iter()
                .find(|p| p.panel.kind == StashPanelKind::RewardModal)
                .unwrap_or_else(|| {
                    panic!(
                        "pitches {pitches:?}: expected RewardModal, got {:?}",
                        panels.iter().map(|p| p.panel).collect::<Vec<_>>()
                    )
                });
            assert_eq!(
                reward.irregular_slots.len(),
                6,
                "pitches {pitches:?}: expected 6/6 slots (not truncated to 5), got {:?}",
                reward.irregular_slots
            );
        }
    }

    #[test]
    fn detects_reward_modal_frames_with_inner_vertical_decorative_line() {
        for side in [118u32, 120, 124, 125, 126, 130] {
            let (mut frame, expected) = synth_reward_modal_frame(6, side, 190, 720, true, true);
            let stride = (frame.width as usize) * 4;
            for &r in &expected {
                let lx = (r.x + side - 12) as usize;
                for ly in (r.y + 8) as usize..(r.y + 86) as usize {
                    let off = ly * stride + lx * 4;
                    frame.rgba[off..off + 4].copy_from_slice(&[90, 90, 90, 255]);
                }
            }

            let (_, _, panels) = detect_panels_internal(&frame, &[], false)
                .expect("reward modal frame with inner line must analyze");
            let reward = panels
                .iter()
                .find(|p| p.panel.kind == StashPanelKind::RewardModal)
                .unwrap_or_else(|| {
                    panic!(
                        "side={side}: expected RewardModal, got {:?}",
                        panels.iter().map(|p| p.panel).collect::<Vec<_>>()
                    )
                });
            assert_eq!(
                reward.irregular_slots.len(),
                6,
                "side={side}: expected 6/6 slots, got {:?}",
                reward.irregular_slots
            );
            for (got, exp) in reward.irregular_slots.iter().zip(&expected) {
                assert!(
                    got.x.abs_diff(exp.x) <= 2
                        && got.y.abs_diff(exp.y) <= 2
                        && got.width.abs_diff(exp.width) <= 2
                        && got.height.abs_diff(exp.height) <= 2,
                    "side={side}: slot mismatch got={got:?} exp={exp:?}"
                );
            }
        }
    }
}
